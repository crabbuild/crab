use std::collections::BTreeMap;

use axum::http::header;
use crab_metadata::capsule_protocol::PackSourceKind;
use crab_read::capsule_protocol::{CapsuleReadLimits, open_view};
use object_store::path::Path;
use serde_json::{Value, json};
use sqlx_core::query_as::query_as;

use crate::{
    repository::Repository,
    tests::http::{Harness, organizations},
};

use super::{
    restoration::{attach_note, billing_harness, publish_file},
    s3_clock::{assert_in_window, sample_clock, versioned_billing_harness, versioned_get},
    *,
};

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn transfer_divides_certified_storage_and_delivery_between_payers() {
    exercise_transfer_close(billing_harness().await, None).await;
}

#[tokio::test]
#[ignore = "requires disposable versioned AWS S3, PostgreSQL, and Stripe test credentials"]
async fn aws_s3_billing_closes_a_shadow_cycle_for_two_payers() {
    let (harness, region) = versioned_billing_harness().await;
    exercise_transfer_close(harness, Some(&region)).await;
}

async fn exercise_transfer_close(harness: Harness, region: Option<&str>) {
    let versioned = region.is_some();
    let billing = harness.server.billing.as_ref().unwrap();
    billing.set_collection_paused(true).await.unwrap();
    let (source, actor, _) = organizations::bootstrap(&harness).await;
    let (destination, same_owner, _) = organizations::bootstrap(&harness).await;
    assert_eq!(actor, same_owner);
    let owner = harness.login().await;
    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let previous =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    let mut customers = Vec::new();
    for payer in [source, destination] {
        billing.setup(payer, actor).await.unwrap();
        let customer = billing
            .account(payer)
            .await
            .unwrap()
            .unwrap()
            .stripe_customer
            .unwrap();
        customers.push((payer, customer));
        query("UPDATE crab_billing_accounts SET payment_ready=true,activated_at=$2 WHERE organization=$1")
            .bind(payer).bind(previous.start).execute(&billing.pool).await.unwrap();
    }
    assert_ne!(customers[0].1, customers[1].1);
    let catalog = harness.server.catalog().unwrap();
    let clock = || sample_clock(catalog.root(), versioned);
    let maintenance = &harness.server.maintenance_admission;
    let permits = u32::try_from(maintenance.available_permits()).unwrap();
    let explicit_publication = maintenance.acquire_many(permits).await.unwrap();
    let created = harness
        .write(
            reqwest::Method::POST,
            &format!("/api/organizations/{source}/repositories/creation"),
            &owner,
            json!({"request_id":Uuid::now_v7(),"name":"transfer-meter","description":"",
                   "visibility":"private","add_readme":true}),
        )
        .await;
    let status = created.status();
    let body = created.text().await.unwrap();
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let created: Value = serde_json::from_str(&body).unwrap();
    let id: Uuid = serde_json::from_value(created["id"].clone()).unwrap();
    let old = harness.server.repositories.by_id(id).unwrap();
    let initial = native_git_inventory(&old, versioned).await;
    assert!(!initial.is_empty());
    let initial_bytes = initial.values().sum::<u64>() as i64;
    assert_eq!(
        billing.storage_limit(source).await.unwrap().reserved_bytes,
        initial_bytes
    );
    let propose = || async {
        let pending: Value = harness
            .write(
                reqwest::Method::POST,
                &format!("/api/repositories/{id}/transfer"),
                &owner,
                json!({"request_id":Uuid::now_v7(),"recipient":{"kind":"organization","id":destination},
                       "version":0,"name":"transfer-meter"}),
            )
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pending["state"], "pending");
        serde_json::from_value::<Uuid>(pending["id"].clone()).unwrap()
    };
    let mut offer = propose().await;
    let revision = catalog.load_snapshot().await.unwrap().0.version;
    billing
        .set_storage_limit(destination, initial_bytes - 1)
        .await
        .unwrap();
    assert!(matches!(
        billing
            .prepare_transfer(&harness.server, &catalog, &old, destination, revision)
            .await,
        Err(crate::billing::Error::StorageLimit)
    ));
    assert_eq!(
        billing
            .storage_limit(destination)
            .await
            .unwrap()
            .reserved_bytes,
        0
    );
    billing
        .set_storage_limit(destination, i64::MAX)
        .await
        .unwrap();
    let before = download(&harness, &owner, &old, "README.md").await;

    let recovery =
        crate::billing::Billing::open(&restoration::billing_config(), billing.cells.clone())
            .await
            .unwrap();
    let (existing, size) = initial.first_key_value().unwrap();
    let late_write = || billing.protect_lfs_uploads(&old, &[([9; 32], 7)]);
    for decline in [true, false] {
        let revision = catalog.load_snapshot().await.unwrap().0.version;
        let prepare =
            || billing.prepare_transfer(&harness.server, &catalog, &old, destination, revision);
        prepare().await.unwrap();
        // A request can have passed admission while this was still the owner.
        // Neither a new upload nor a delayed cleanup may change the pinned set.
        assert!(matches!(
            late_write().await,
            Err(crate::billing::Error::Conflict)
        ));
        assert!(matches!(
            billing
                .release_collected(&old, &[existing.to_string()])
                .await,
            Err(crate::billing::Error::Conflict)
        ));
        assert!(matches!(
            prepare().await,
            Err(crate::billing::Error::Conflict)
        ));
        assert_eq!(
            billing
                .storage_limit(destination)
                .await
                .unwrap()
                .reserved_bytes,
            initial_bytes
        );
        if decline {
            harness
                .write(
                    reqwest::Method::PUT,
                    &format!("/api/repository-transfers/{offer}"),
                    &owner,
                    json!({"decision":"decline"}),
                )
                .await
                .error_for_status()
                .unwrap();
        }
        // Drop the accepting handler before its catalog write. A quiet
        // catalog needs an explicit fence, a declined offer already has one.
        recovery.capture_assets(&harness.server).await.unwrap();
        billing
            .reserve_objects(&old, [(existing.clone(), *size)])
            .await
            .unwrap();
        assert_eq!(
            billing
                .storage_limit(destination)
                .await
                .unwrap()
                .reserved_bytes,
            0
        );
        assert_eq!(
            billing.storage_limit(source).await.unwrap().reserved_bytes,
            initial_bytes
        );
        assert!(matches!(
            catalog
                .decide_transfer(
                    revision,
                    offer,
                    crate::catalog::transfer::Decision::Cancel,
                    now() * 1000
                )
                .await,
            Err(crate::catalog::CatalogError::Conflict)
        ));
        if decline {
            offer = propose().await;
        }
    }
    recovery.pool.close().await;
    let transfer_started = clock().await;
    let accepted: Value = harness
        .write(
            reqwest::Method::PUT,
            &format!("/api/repository-transfers/{offer}"),
            &owner,
            json!({"decision":"accept"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(accepted["state"], "accepted");
    let transfer_finished = clock().await;
    if versioned {
        let (catalog_snapshot, identity) = catalog.load_snapshot().await.unwrap();
        let identity = identity.unwrap();
        let retained = versioned_get(
            &catalog.root().store,
            catalog.fixture_path(),
            identity.version.as_deref().unwrap(),
        )
        .await;
        assert_eq!(retained.meta.e_tag, identity.e_tag);
        assert_in_window(
            retained.meta.last_modified.timestamp_millis(),
            transfer_started,
            transfer_finished,
        );
        let document: crate::catalog::CatalogDocument =
            serde_json::from_slice(&retained.bytes().await.unwrap()).unwrap();
        assert_eq!(document.version, catalog_snapshot.version);
        let record = document
            .repositories
            .iter()
            .find(|record| record.id == id)
            .unwrap();
        assert_eq!(record.organization_id(), Some(destination));
    }
    let received = harness.server.repositories.by_id(id).unwrap();
    assert_eq!(received.owning_organization(), Some(destination));
    assert_eq!(
        billing
            .storage_limit(destination)
            .await
            .unwrap()
            .reserved_bytes,
        initial_bytes
    );
    let after = download(&harness, &owner, &received, "README.md").await;
    assert_eq!(before, after);
    publish_file(&harness, &received, &owner, "after.txt", "Restored write").await;
    let published = download(&harness, &owner, &received, "after.txt").await;
    assert_eq!(published, "Restored write");
    let note = b"attachment in the destination";
    let asset_started = clock().await;
    let (attachment, link) = attach_note(&harness, &received, &owner, note).await;
    let asset_finished = clock().await;
    let attached = harness
        .http
        .get(format!("{}{link}", harness.origin))
        .header(header::COOKIE, &owner)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(attached.as_ref(), note);
    let asset_key = crate::api::discussion_attachments::object_path(&received, attachment);
    let asset_meta = received.store.head(&asset_key).await.unwrap();
    assert_eq!(asset_meta.size, note.len() as u64);
    if let Some(region) = region {
        let retained = versioned_get(
            &received.store,
            &asset_key,
            asset_meta.version.as_deref().unwrap(),
        )
        .await;
        assert_eq!(retained.meta.e_tag, asset_meta.e_tag);
        assert_eq!(retained.bytes().await.unwrap(), attached);
        assert_in_window(
            asset_meta.last_modified.timestamp_millis(),
            asset_started,
            asset_finished,
        );
        let bucket = std::env::var("CRAB_BILLING_TEST_S3_BUCKET").unwrap();
        let unsigned = format!("https://{bucket}.s3.{region}.amazonaws.com/{asset_key}");
        assert_eq!(
            harness.http.get(unsigned).send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    let final_inventory = native_git_inventory(&received, versioned).await;
    assert!(
        initial
            .iter()
            .all(|(key, size)| final_inventory.get(key) == Some(size))
    );
    let original_git = initial.values().sum::<u64>();
    let additional_git = final_inventory.values().sum::<u64>() - original_git;
    assert!(additional_git > 0);
    drop(explicit_publication);

    billing.capture_assets(&harness.server).await.unwrap();
    billing.capture_payloads(&harness.server).await.unwrap();
    assert!(matches!(
        late_write().await,
        Err(crate::billing::Error::Conflict)
    ));
    assert_eq!(
        billing.storage_limit(source).await.unwrap().reserved_bytes,
        0
    );
    assert_eq!(
        billing
            .storage_limit(destination)
            .await
            .unwrap()
            .reserved_bytes,
        (original_git + additional_git + note.len() as u64) as i64
    );
    let (event, out_payload, out_asset, in_payload, in_asset): (Uuid, Uuid, Uuid, Uuid, Uuid) =
        query_as(
            "SELECT event,old_payload,old_asset,new_payload,new_asset
         FROM crab_billing_repository_transfers WHERE repository=$1",
        )
        .bind(id)
        .fetch_one(&billing.pool)
        .await
        .unwrap();
    let retained_asset: (i64, Option<String>, Option<String>) = query_as(
        "SELECT o.encoded_bytes,o.provider_version,o.provider_etag
         FROM crab_billing_asset_intervals i JOIN crab_billing_asset_projected_objects o
           USING (baseline,object_key)
         WHERE i.baseline=$1 AND i.object_key=$2 AND i.closed_sequence IS NULL",
    )
    .bind(in_asset)
    .bind(asset_key.as_ref())
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    assert_eq!(
        retained_asset,
        (note.len() as i64, asset_meta.version, asset_meta.e_tag)
    );
    let amounts: Vec<(Uuid, i64)> = query_as(
        "SELECT organization,SUM(confirmed_bytes)::bigint FROM crab_billing_deliveries
         WHERE repository=$1 AND terminal GROUP BY organization ORDER BY organization",
    )
    .bind(id)
    .fetch_all(&billing.pool)
    .await
    .unwrap();
    let sender_bytes = i64::try_from(before.len()).unwrap();
    let receiver_bytes = i64::try_from(after.len() + published.len() + attached.len()).unwrap();
    let mut expected = vec![(source, sender_bytes), (destination, receiver_bytes)];
    expected.sort_unstable();
    assert_eq!(amounts, expected);

    let latest_asset: (i64, String, i64) = query_as(
        "SELECT sequence,digest,(receipt->>'recorded_at_ms')::bigint
         FROM crab_billing_asset_receipts WHERE repository=$1 ORDER BY sequence DESC LIMIT 1",
    )
    .bind(id)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    assert_in_window(latest_asset.2, asset_started, asset_finished);
    let pos = |baseline| {
        query_as::<_, (i64, String, i64)>(
            "SELECT p.projected_step,s.evidence_digest,p.projected_sequence
         FROM crab_billing_payload_baselines p JOIN crab_billing_payload_steps s
           ON s.baseline=p.id AND s.step=p.projected_step AND s.applied WHERE p.id=$1",
        )
        .bind(baseline)
        .fetch_one(&billing.pool)
    };
    let (old_step, old_digest, old_git) = pos(out_payload).await.unwrap();
    let (new_step, new_digest, new_git) = pos(in_payload).await.unwrap();
    assert_eq!((old_git, new_git, latest_asset.0), (1, 2, 1));
    // Keep real provider and HTTP proof above. Replay those identities and
    // byte counts on a closed fixture calendar without waiting for month-end.
    let first = previous.start + 120;
    let cut = first + 600;
    let second = cut + 120;
    let mut tx = billing.pool.begin().await.unwrap();
    for statement in [
        "UPDATE crab_billing_repository_inceptions SET verified_at=to_timestamp($2) WHERE repository=$1",
        "UPDATE crab_billing_payload_baselines SET completed_at=to_timestamp($2) WHERE repository=$1 AND ownership_epoch=0",
        "UPDATE crab_billing_asset_baselines SET completed_at=to_timestamp($2) WHERE repository=$1 AND ownership_epoch=0",
    ] {
        query(statement)
            .bind(id)
            .bind(previous.start)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    let changed = query(
        "UPDATE crab_billing_git_activations
           SET provider_last_modified_ms=CASE WHEN sequence=1 THEN $2 ELSE $3 END,
               marker_last_modified_ms=CASE WHEN sequence=1 THEN $2 ELSE $3 END
           WHERE repository=$1 AND sequence IN (1,2)",
    )
    .bind(id)
    .bind(first * 1000)
    .bind(second * 1000)
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(changed.rows_affected(), 2);
    query("UPDATE crab_billing_repository_lifecycle SET recorded_at_ms=$2,
             observed_by_ms=$2+CASE WHEN action='transferred_in' THEN 2000 ELSE 1000 END WHERE event=$1")
        .bind(event)
        .bind(cut * 1000)
        .execute(&mut *tx)
        .await
        .unwrap();
    // Terminal live attempts are immutable. Copy their measured payloads
    // through the normal admission trigger into the closed fixture period.
    let replayed = query(
        "INSERT INTO crab_billing_deliveries
          (attempt,organization,repository,ownership_epoch,period_start,confirmed_bytes,terminal,
           admitted_at,checkpointed_at,repository_name,placement_generation,meter_revision,surface)
         SELECT gen_random_uuid(),organization,repository,ownership_epoch,$2,confirmed_bytes,true,
                CASE WHEN organization=$3 THEN $4::bigint ELSE $5::bigint END,
                to_timestamp(CASE WHEN organization=$3 THEN $4::bigint ELSE $5::bigint END),
                repository_name,placement_generation,meter_revision,surface
         FROM crab_billing_deliveries WHERE repository=$1 AND period_start=$6 AND terminal AND NOT export",
    ).bind(id).bind(previous.start).bind(source).bind(first+1).bind(second+1)
      .bind(current.start).execute(&mut *tx).await.unwrap();
    assert_eq!(replayed.rows_affected(), 4);
    tx.commit().await.unwrap();
    let outgoing = json!({
        "repository":id,"ownership_epoch":0,"placement_generation":1,"payload_baseline":out_payload,
        "asset_baseline":out_asset,"payload_step":old_step,"payload_digest":old_digest,"asset_sequence":0,
        "asset_digest":null,"asset_clocks":[],"retirement":{"event":event,"committed_at_ms":cut*1000}
    });
    let incoming = json!({
        "repository":id,"ownership_epoch":received.ownership_epoch,"placement_generation":1,"payload_baseline":in_payload,
        "asset_baseline":in_asset,"payload_step":new_step,"payload_digest":new_digest,"asset_sequence":latest_asset.0,
        "asset_digest":latest_asset.1,"asset_clocks":[{"sequence":latest_asset.0,
            "receipt_digest":latest_asset.1,"committed_at_ms":latest_asset.2}],
        "retirement":null,"transfer":{"event":event,"committed_at_ms":cut*1000}
    });
    let mut after_sender_observed = incoming.clone();
    after_sender_observed["transfer"]["committed_at_ms"] = json!(cut * 1000 + 1001);
    let approval = json!({"period_start":previous.start,"audit_digest":"a".repeat(64),"scopes":[after_sender_observed]});
    assert_eq!(
        submit_storage_audit(&harness, destination, &approval).await,
        StatusCode::CONFLICT
    );
    let source_storage = i128::from(original_git) * i128::from(cut - first);
    let destination_storage = i128::from(original_git) * i128::from(previous.end - cut)
        + i128::from(additional_git) * i128::from(previous.end - second);
    for (payer, scope, byte_seconds) in [
        (source, outgoing, source_storage),
        (destination, incoming, destination_storage),
    ] {
        let approval =
            json!({"period_start":previous.start,"audit_digest":"a".repeat(64),"scopes":[scope]});
        let mut inconsistent = approval.clone();
        if payer == source {
            inconsistent["scopes"][0]["retirement"]["committed_at_ms"] = json!(cut * 1000 + 1001);
        } else {
            // Within the observed window, but the sender's certificate
            // already fixed this event's clock for both billing accounts.
            inconsistent["scopes"][0]["transfer"]["committed_at_ms"] = json!(cut * 1000 + 1);
        }
        assert_eq!(
            submit_storage_audit(&harness, payer, &inconsistent).await,
            StatusCode::CONFLICT
        );
        assert_eq!(
            submit_storage_audit(&harness, payer, &approval).await,
            StatusCode::OK
        );
        billing.certify_storage_period().await.unwrap();
        let rated: String = query_scalar(
            "SELECT quantity::text FROM crab_billing_period_sources
             WHERE organization=$1 AND period_start=$2 AND source='retention'",
        )
        .bind(payer)
        .bind(previous.start)
        .fetch_one(&billing.pool)
        .await
        .unwrap();
        assert_eq!(rated, byte_seconds.to_string());
    }
    for (payer, _) in &customers {
        billing
            .approve_delivery_coverage(
                *payer,
                Approval {
                    period_start: previous.start,
                    audit_digest: "b".repeat(64),
                },
            )
            .await
            .unwrap();
        billing.certify_delivery_period().await.unwrap();
        billing.seal_ready_period().await.unwrap();
    }
    billing.collect_next().await.unwrap();
    for (payer, customer, storage, downloaded) in [
        (source, &customers[0].1, source_storage, sender_bytes),
        (
            destination,
            &customers[1].1,
            destination_storage,
            receiver_bytes,
        ),
    ] {
        let closed: (String, i64, i64, Option<String>) = query_as(
            "SELECT stored_byte_seconds::text,downloaded_bytes,(SELECT count(*)
                FROM crab_billing_invoice_operations WHERE organization=$1 AND period_start=$2),stripe_invoice
             FROM crab_billing_periods WHERE organization=$1 AND period_start=$2 AND coverage_digest IS NOT NULL",
        ).bind(payer).bind(previous.start).fetch_one(&billing.pool).await.unwrap();
        assert_eq!(closed, (storage.to_string(), downloaded, 0, None));
        let before_collection: super::super::stripe::Page<super::super::stripe::Invoice> = billing
            .stripe
            .get(&format!("invoices?customer={customer}&limit=1"))
            .await
            .unwrap();
        assert!(before_collection.data.is_empty());
    }
    let mut invoices = Vec::new();
    for (_, customer) in customers {
        let card: Id = billing
            .stripe
            .post(
                "payment_methods/pm_card_visa/attach",
                None,
                &[("customer", &customer)],
            )
            .await
            .unwrap();
        let _: Id = billing
            .stripe
            .post(
                &format!("customers/{customer}"),
                None,
                &[("invoice_settings[default_payment_method]", &card.id)],
            )
            .await
            .unwrap();
    }
    billing.set_collection_paused(false).await.unwrap();
    for _ in 0..2 {
        billing.collect_next().await.unwrap();
    }
    for payer in [source, destination] {
        let (invoice, customer): (String, String) = query_as(
            "SELECT p.stripe_invoice,a.stripe_customer FROM crab_billing_periods p
             JOIN crab_billing_accounts a USING (organization) WHERE p.organization=$1 AND p.period_start=$2",
        ).bind(payer).bind(previous.start).fetch_one(&billing.pool).await.unwrap();
        let paid: super::super::stripe::Invoice = billing
            .stripe
            .post(
                &format!("invoices/{invoice}/pay"),
                Some(&format!("crab-transfer-fixture-{payer}")),
                &[],
            )
            .await
            .unwrap();
        assert_eq!(paid.customer, customer);
        assert_eq!(paid.status, "paid");
        assert!(!paid.livemode);
        assert_eq!((paid.subtotal, paid.total), (3900, 3900));
        let [line] = paid.lines.data.as_slice() else {
            panic!("one plan line is expected")
        };
        assert_eq!(line.amount, 3900);
        assert_eq!(line.currency, "usd");
        assert_eq!(
            line.metadata.get("crab_line").map(String::as_str),
            Some("team")
        );
        billing.refresh_invoice(&invoice).await.unwrap();
        let response = harness
            .http
            .get(format!(
                "{}/api/organizations/{payer}/billing/invoices",
                harness.origin
            ))
            .header(header::COOKIE, &owner)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        let visible: Value = response.json().await.unwrap();
        assert_eq!(visible["items"].as_array().unwrap().len(), 1);
        assert_eq!(visible["items"][0]["period_start"], previous.start);
        assert_eq!(visible["items"][0]["status"], "paid");
        assert_eq!(visible["items"][0]["total_cents"], 3900);
        invoices.push(invoice);
    }
    assert_ne!(invoices[0], invoices[1]);
    if let Some(region) = region {
        println!(
            "{}",
            json!({"provider":"aws-s3","region":region,
            "shadow_calendar":"translated fixture window","distinct_payers":2,
            "source_delivery_bytes":sender_bytes,"destination_delivery_bytes":receiver_bytes,
            "source_retained_byte_seconds":source_storage.to_string(),
            "destination_retained_byte_seconds":destination_storage.to_string(),
            "verified_asset_bytes":attached.len(),"unsigned_origin_denied":true,
            "paused_close_without_stripe_mutation":true,"settled_sandbox_invoices":2})
        );
    }
    harness.close().await;
}

pub(super) async fn download(
    harness: &Harness,
    owner: &str,
    repository: &Repository,
    path: &str,
) -> Bytes {
    harness
        .http
        .get(format!(
            "{}/api/repos/{}/{}/blob?rev=refs%2Fheads%2Fmain&path_hex={}",
            harness.origin,
            repository.config.owner,
            repository.config.name,
            crate::api::encode_hex(path.as_bytes())
        ))
        .header(header::COOKIE, owner)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap()
}

async fn native_git_inventory(repository: &Repository, versioned: bool) -> BTreeMap<Path, u64> {
    let layout = &repository.layout;
    let view = open_view(
        layout,
        CapsuleReadLimits {
            max_capsule_bytes: crate::integrity::MAX_CONTROL_BYTES,
            max_frontier_bytes: crate::integrity::MAX_CONTROL_BYTES,
        },
    )
    .await
    .unwrap();
    assert!(view.root().root().history().is_none());
    let mut inventory = BTreeMap::new();
    for source in view
        .layered_checkpoint()
        .into_iter()
        .flat_map(|checkpoint| checkpoint.sources())
        .chain(view.capsule_run_sources())
    {
        let path = match source.kind() {
            PackSourceKind::CapsuleRun => layout.capsule_path(source.object_hash()),
            PackSourceKind::PackLayer => layout.capsule_pack_layer_path(source.object_hash()),
        };
        let head = layout.store().head(&path).await.unwrap();
        assert_eq!(head.size, source.object_size());
        if versioned {
            let version =
                versioned_get(layout.store(), &path, head.version.as_deref().unwrap()).await;
            assert_eq!(version.meta.e_tag, head.e_tag);
            assert_eq!(version.bytes().await.unwrap().len() as u64, head.size);
        }
        inventory.insert(path, head.size);
    }
    inventory
}
