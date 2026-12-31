use axum::http::header;
use serde_json::{Value, json};
use sha2::Digest as _;

use crate::{
    repository::Repository,
    tests::http::{Harness, organizations},
};

use super::*;

#[tokio::test]
#[ignore = "requires authorized Stripe test credentials"]
async fn restored_storage_resumes_at_the_catalog_cutover() {
    let harness = billing_harness().await;
    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = organizations::bootstrap(&harness).await;
    let owner = harness.login().await;
    billing.setup(organization, actor).await.unwrap();
    let created: Value = harness
        .write(
            reqwest::Method::POST,
            &format!("/api/organizations/{organization}/repositories/creation"),
            &owner,
            json!({"request_id":Uuid::now_v7(),"name":"restored-storage","description":"",
               "visibility":"private","add_readme":true}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id: Uuid = serde_json::from_value(created["id"].clone()).unwrap();
    let repository = harness.server.repositories.by_id(id).unwrap();
    let note = b"retained through deletion and restoration";
    attach_note(&harness, &repository, &owner, note).await;
    billing.capture_assets(&harness.server).await.unwrap();
    for _ in 0..2 {
        billing
            .capture_retained_payloads(&harness.server, &repository, &harness.server.cancellation)
            .await
            .unwrap();
    }
    let active_cut = async |epoch: i64| {
        let header = billing.fixture_header(Inventory::Epoch(id, epoch, 1)).await;
        let (g, assets) = header.complete().unwrap();
        let position = g.projected.as_ref().unwrap();
        let (p, a, step, root) = (g.id, assets.id, position.step, position.digest.clone());
        let (sequence, digest) = billing
            .read::<crate::cells::billing::assets::Position>(a)
            .await
            .unwrap()
            .unwrap();
        (p, a, step, root, sequence, digest.unwrap())
    };
    let outgoing_epoch = i64::from(repository.ownership_epoch);
    let (old_payload, old_asset, old_step, old_digest, asset_step, asset_digest) =
        active_cut(outgoing_epoch).await;
    assert_eq!((old_step, asset_step), (1, 1));
    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let previous =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    billing.fixture_active(organization, previous.start).await;
    let deletion = format!("/api/repositories/{id}/deletion");
    let operation = Uuid::now_v7();
    harness
        .write(
            reqwest::Method::DELETE,
            &deletion,
            &owner,
            json!({
                "request_id":operation,"version":0,
                "confirmation":format!("{}/{}",repository.config.owner,repository.config.name)
            }),
        )
        .await
        .error_for_status()
        .unwrap();
    billing.capture_assets(&harness.server).await.unwrap();
    billing.capture_payloads(&harness.server).await.unwrap();
    let witnessed = billing
        .fixture_header(Inventory::Payload(old_payload))
        .await
        .sealed;
    assert!(witnessed);
    harness
        .write(
            reqwest::Method::PUT,
            &format!("/api/organizations/{organization}/deleted-repositories/{id}"),
            &owner,
            json!({"deletion_id":operation}),
        )
        .await
        .error_for_status()
        .unwrap();
    let restored = harness.server.repositories.by_id(id).unwrap();
    let incoming_epoch = i64::from(restored.ownership_epoch);
    assert!(incoming_epoch > outgoing_epoch);
    let h = billing
        .fixture_header(Inventory::Epoch(id, incoming_epoch, 1))
        .await;
    assert!(matches!(h.origin, Origin::Restored(_)));
    let (g, a) = h.pair().unwrap();
    let (new_payload, new_asset, initial_git, initial_assets) = (g.id, a.id, g.sequence, a.head.0);
    assert_eq!((initial_git, initial_assets), (1, 1));
    publish_file(&harness, &restored, &owner, "after.txt", "Restored write").await;
    attach_note(&harness, &restored, &owner, b"added after restoration").await;
    billing.capture_assets(&harness.server).await.unwrap();
    billing
        .capture_retained_payloads(&harness.server, &restored, &harness.server.cancellation)
        .await
        .unwrap();
    let (payload, asset, step, root_digest, new_asset_step, new_asset_digest) =
        active_cut(incoming_epoch).await;
    assert_eq!(
        (payload, asset, step, root_digest, new_asset_step),
        (
            new_payload,
            new_asset,
            old_step + 1,
            old_digest.clone(),
            asset_step + 1
        )
    );
    let digest = billing
        .payload_steps(new_payload)
        .await
        .into_iter()
        .find(|(s, ok)| *ok && s.step == step)
        .unwrap()
        .0
        .evidence_digest;
    let clock = billing
        .read::<crate::cells::billing::assets::Clocks>((id, new_asset_step - 1, new_asset_step))
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(clock.digest, new_asset_digest);
    let (asset_clock, asset_observation) = (clock.recorded_at_ms, clock.observed_by_ms);
    use crate::billing::lifecycle::Scope;
    let events = billing
        .lifecycle(Scope::Repository(organization, id))
        .await
        .unwrap();
    let event = |action: &str| {
        events
            .rows
            .iter()
            .find(|r| r.action == action)
            .unwrap()
            .event
    };
    let deleted = event("deleted");
    let resumed = event("restored");
    let bytes: i64 = billing
        .payload_objects(old_payload, crate::cells::billing::payload::View::Captured)
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.metadata.encoded)
        .sum();
    assert!(bytes > 0);

    let retired_at = previous.start + 600;
    let restored_at = previous.start + 1800;
    // Shift the verified lifecycle instants into a completed UTC window. Both
    // object inventories and the catalog event identities are native evidence.
    billing.date_inventory(old_payload, previous.start).await;
    for (event, at) in [(deleted, retired_at), (resumed, restored_at)] {
        let changed = crate::billing::write::<crate::cells::billing::lifecycle::Backdate>(
            &billing.cells,
            (event, at * 1000, 500),
        )
        .await
        .unwrap();
        assert_eq!(changed.output, 1);
    }

    let manifest = json!({"period_start":previous.start,"audit_digest":"a".repeat(64),"scopes":[{
        "repository":id,"ownership_epoch":outgoing_epoch,"placement_generation":1,"payload_baseline":old_payload,
        "asset_baseline":old_asset,"payload_step":old_step,"payload_digest":old_digest,"asset_sequence":asset_step,
        "asset_digest":asset_digest,"asset_clocks":[],"retirement":{"event":deleted,"committed_at_ms":retired_at*1000}
    },{
        "repository":id,"ownership_epoch":incoming_epoch,"placement_generation":1,"payload_baseline":new_payload,
        "asset_baseline":new_asset,"payload_step":step,"payload_digest":digest,"asset_sequence":new_asset_step,
        "asset_digest":new_asset_digest,"asset_clocks":[{
            "sequence":new_asset_step,"receipt_digest":new_asset_digest,"committed_at_ms":asset_clock
        }],"retirement":null,
        "restoration":{"event":resumed,"previous_epoch":outgoing_epoch,"committed_at_ms":restored_at*1000}
    }]});
    for (path, too_late) in [
        (
            "/scopes/0/retirement/committed_at_ms",
            retired_at * 1000 + 501,
        ),
        (
            "/scopes/1/restoration/committed_at_ms",
            restored_at * 1000 + 501,
        ),
        (
            "/scopes/1/asset_clocks/0/committed_at_ms",
            asset_observation + 1,
        ),
    ] {
        let mut impossible = manifest.clone();
        *impossible.pointer_mut(path).unwrap() = json!(too_late);
        assert_eq!(
            submit_storage_audit(&harness, organization, &impossible).await,
            StatusCode::CONFLICT,
            "{path}"
        );
    }
    assert_eq!(
        submit_storage_audit(&harness, organization, &manifest).await,
        StatusCode::OK
    );
    billing.certify_storage_period().await.unwrap();
    let recorded = certificate(billing, organization, previous.start, "retention")
        .await
        .0;
    let retained_seconds = (retired_at - previous.start) + (previous.end - restored_at);
    assert_eq!(
        recorded,
        ((i128::from(bytes) + note.len() as i128) * i128::from(retained_seconds)).to_string()
    );
    verify_stale_placement_is_rejected(&harness, &restored, &owner).await;
    harness.close().await;
}

#[tokio::test]
#[ignore = "requires authorized Stripe test credentials"]
async fn deletion_replays_unprojected_git_and_assets_while_tombstoned() {
    let (harness, owner, organization, id, operation) = delete_with_unprojected_writes().await;
    let billing = harness.server.billing.as_ref().unwrap();
    let cut = async || {
        let h = billing.fixture_header(Inventory::Epoch(id, 0, 1)).await;
        assert!(matches!(h.origin, Origin::Empty(_)));
        let (g, a) = h.complete().unwrap();
        let (sequence, asset) = (g.projected.as_ref().unwrap().sequence, a.id);
        let position = billing
            .read::<crate::cells::billing::assets::Position>(asset)
            .await
            .unwrap()
            .unwrap();
        (sequence, position.0)
    };
    assert_eq!(cut().await, (0, 0));
    let replacement: Value = harness
        .write(
            reqwest::Method::POST,
            &format!("/api/organizations/{organization}/repositories/creation"),
            &owner,
            json!({"request_id":Uuid::now_v7(),"name":"retired-tail","description":"","visibility":"private"}),
        )
        .await.error_for_status().unwrap().json().await.unwrap();
    let restore = format!("/api/organizations/{organization}/deleted-repositories/{id}");
    let blocked = harness
        .write(
            reqwest::Method::PUT,
            &restore,
            &owner,
            json!({"deletion_id":operation}),
        )
        .await;
    assert_eq!(
        blocked.status(),
        StatusCode::CONFLICT,
        "{}",
        blocked.text().await.unwrap()
    );
    let pinned = billing
        .read::<crate::cells::billing::inventory::Lookup>(Inventory::Restoring(
            id,
            organization,
            i64::MAX,
            1,
        ))
        .await
        .unwrap()
        .is_some();
    assert!(pinned);
    billing.capture_assets(&harness.server).await.unwrap();
    assert_eq!(cut().await, (0, 0));
    billing.capture_payloads(&harness.server).await.unwrap();
    assert_eq!(cut().await, (1, 1));
    let h = billing.fixture_header(Inventory::Epoch(id, 0, 1)).await;
    assert!(h.sealed);
    let (git, asset) = cut().await;
    let terminal = (h.retired.unwrap(), git, asset);
    let events = billing
        .lifecycle(crate::billing::lifecycle::Scope::Repository(
            organization,
            id,
        ))
        .await
        .unwrap();
    assert!(
        events
            .rows
            .iter()
            .any(|r| r.action == "deleted" && r.event == terminal.0)
    );
    assert_eq!((terminal.1, terminal.2), (1, 1));

    let replacement_id = replacement["id"].as_str().unwrap();
    harness
        .write(
            reqwest::Method::DELETE,
            &format!("/api/repositories/{replacement_id}/deletion"),
            &owner,
            json!({"request_id":Uuid::now_v7(),"version":0,
                  "confirmation":format!("{}/retired-tail", replacement["owner"].as_str().unwrap())}),
        )
        .await.error_for_status().unwrap();
    harness
        .write(
            reqwest::Method::PUT,
            &format!("/api/organizations/{organization}/deleted-repositories/{id}"),
            &owner,
            json!({"deletion_id":operation}),
        )
        .await
        .error_for_status()
        .unwrap();
    let header = billing.fixture_header(Inventory::Live(id)).await;
    assert!(header.origin == Origin::Restored(terminal.0));
    let (g, a) = header.pair().unwrap();
    let restored = (g.sequence, a.head.0);
    assert_eq!(restored, (1, 1));
    billing.capture_assets(&harness.server).await.unwrap();
    billing.capture_payloads(&harness.server).await.unwrap();
    assert_eq!(cut().await, (1, 1));
    harness.close().await;
}

#[tokio::test]
#[ignore = "requires authorized Stripe test credentials"]
async fn immediate_restore_replays_both_epochs_after_new_writes() {
    let (harness, owner, organization, id, operation) = delete_with_unprojected_writes().await;
    let billing = harness.server.billing.as_ref().unwrap();
    harness
        .write(
            reqwest::Method::PUT,
            &format!("/api/organizations/{organization}/deleted-repositories/{id}"),
            &owner,
            json!({"deletion_id":operation}),
        )
        .await
        .error_for_status()
        .unwrap();
    let restored = harness.server.repositories.by_id(id).unwrap();
    let epoch = i64::from(restored.ownership_epoch);
    let h = billing.fixture_header(Inventory::Epoch(id, epoch, 1)).await;
    assert!(matches!(h.origin, Origin::Restored(_)));
    let (g, a) = h.pair().unwrap();
    let anchor = (
        g.id,
        a.id,
        g.sequence,
        a.head.0,
        g.completed.is_none(),
        a.completed.is_none(),
    );
    assert_eq!((anchor.2, anchor.3, anchor.4, anchor.5), (1, 1, true, true));

    publish_file(&harness, &restored, &owner, "after.txt", "Restored write").await;
    attach_note(
        &harness,
        &restored,
        &owner,
        b"new custody after early restore",
    )
    .await;
    billing.capture_assets(&harness.server).await.unwrap();
    billing.capture_payloads(&harness.server).await.unwrap();
    let sequence = billing
        .read::<crate::cells::billing::assets::Position>(anchor.1)
        .await
        .unwrap()
        .unwrap()
        .0;
    let h = billing.fixture_header(Inventory::Payload(anchor.0)).await;
    let (g, a) = h.complete().unwrap();
    assert_eq!(a.id, anchor.1);
    let old = billing.fixture_header(Inventory::Epoch(id, 0, 1)).await;
    assert!(old.sealed && h.origin == Origin::Restored(old.retired.unwrap()));
    let (prev, asset) = old.complete().unwrap();
    let terminal = billing
        .read::<crate::cells::billing::assets::Position>(asset.id)
        .await
        .unwrap()
        .unwrap();
    let settled = (
        g.sequence,
        a.head.0,
        g.projected.as_ref().unwrap().sequence,
        sequence,
        prev.projected.as_ref().unwrap().sequence,
        terminal.0,
    );
    assert_eq!(settled, (1, 1, 2, 2, 1, 1));
    harness.close().await;
}

async fn delete_with_unprojected_writes() -> (Harness, String, Uuid, Uuid, Uuid) {
    let harness = billing_harness().await;
    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = organizations::bootstrap(&harness).await;
    let owner = harness.login().await;
    billing.setup(organization, actor).await.unwrap();
    billing
        .fixture_active(organization, OffsetDateTime::now_utc().unix_timestamp())
        .await;
    let created: Value = harness
        .write(
            reqwest::Method::POST,
            &format!("/api/organizations/{organization}/repositories/creation"),
            &owner,
            json!({"request_id":Uuid::now_v7(),"name":"retired-tail","description":"",
               "visibility":"private","add_readme":true}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id: Uuid = serde_json::from_value(created["id"].clone()).unwrap();
    let repository = harness.server.repositories.by_id(id).unwrap();
    attach_note(&harness, &repository, &owner, b"unprojected at deletion").await;
    let operation = Uuid::now_v7();
    harness
        .write(
            reqwest::Method::DELETE,
            &format!("/api/repositories/{id}/deletion"),
            &owner,
            json!({"request_id":operation,"version":0,
                "confirmation":format!("{}/{}",repository.config.owner,repository.config.name)}),
        )
        .await
        .error_for_status()
        .unwrap();
    assert!(harness.server.repositories.by_id(id).is_none());
    (harness, owner, organization, id, operation)
}

pub(super) async fn publish_file(
    harness: &Harness,
    repository: &Repository,
    owner: &str,
    path: &str,
    content: &str,
) {
    let branch = "refs/heads/main";
    let head = repository.ref_oid(branch).await.unwrap().unwrap();
    let session = harness.json("/api/session", owner).await;
    let path_hex = crate::api::encode_hex(path.as_bytes());
    let committed = harness
        .http
        .post(format!(
            "{}/api/repos/{}/{}/contents",
            harness.origin, repository.config.owner, repository.config.name
        ))
        .header(header::COOKIE, owner)
        .header(header::ORIGIN, &harness.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .header("x-crab-repository-id", repository.id.to_string())
        .json(
            &json!({"request_id":Uuid::now_v7(),"branch":branch,"expected_head":head,
            "path_hex":path_hex,"content":content,"message":"Publish fixture file"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        committed.status(),
        StatusCode::CREATED,
        "{}",
        committed.text().await.unwrap()
    );
}

pub(super) async fn billing_harness() -> Harness {
    Harness::with_billing(billing_config()).await
}

pub(super) fn billing_config() -> BillingConfig {
    let root = PathBuf::from(std::env::var_os("CRAB_BILLING_TEST_SECRETS").unwrap());
    BillingConfig {
        stripe_key_file: root.join("stripe-key"),
        stripe_webhook_secret_file: root.join("webhook-secret"),
        stripe_account: std::env::var("CRAB_BILLING_TEST_ACCOUNT").unwrap(),
        public_url: "http://localhost:8788".parse().unwrap(),
    }
}

async fn verify_stale_placement_is_rejected(
    harness: &Harness,
    repository: &Repository,
    owner: &str,
) {
    let url = format!(
        "{}/api/repos/{}/{}/blob?rev=refs%2Fheads%2Fmain&path_hex=61667465722e747874",
        harness.origin, repository.config.owner, repository.config.name
    );
    let request = || harness.http.get(&url).header(header::COOKIE, owner).send();
    let body = request()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "Restored write");
    let catalog = harness.server.catalog().unwrap();
    let (mut cached, _) = catalog.load().await.unwrap();
    cached.version += 1;
    cached
        .repositories
        .iter_mut()
        .find(|r| r.id == repository.id)
        .unwrap()
        .placement_generation += 1;
    // Change the local runtime copy only. Native catalog and grants still
    // describe the previous placement under the same name, UUID and epoch.
    harness.server.install_catalog(cached).await.unwrap();
    assert_eq!(request().await.unwrap().status(), StatusCode::NOT_FOUND);
}

pub(super) async fn attach_note(
    harness: &Harness,
    repository: &Repository,
    owner: &str,
    contents: &[u8],
) -> (Uuid, String) {
    let base = format!(
        "{}/api/repos/{}/{}",
        harness.origin, repository.config.owner, repository.config.name
    );
    let session = harness.json("/api/session", owner).await;
    let csrf = session["csrf"].as_str().unwrap();
    let post = |tail| {
        harness
            .http
            .post(format!("{base}/{tail}"))
            .header(header::COOKIE, owner)
            .header(header::ORIGIN, &harness.origin)
            .header("x-csrf-token", csrf)
            .header("x-crab-repository-id", repository.id.to_string())
    };
    let id = Uuid::now_v7();
    let uploaded: Value = post("discussion-attachments")
        .query(&[
            ("id", id.to_string()),
            ("name", "notes.txt".to_owned()),
            ("size", contents.len().to_string()),
            ("sha256", format!("{:x}", Sha256::digest(contents))),
        ])
        .header(header::CONTENT_TYPE, "text/plain")
        .body(contents.to_owned())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let link = uploaded["url"].as_str().unwrap();
    post("issues").json(&json!({"request_id":Uuid::now_v7(),"title":"Retention proof","body":format!("[Note]({link})")}))
        .send().await.unwrap().error_for_status().unwrap();
    (id, link.to_owned())
}
