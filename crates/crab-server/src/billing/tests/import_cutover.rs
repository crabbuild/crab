use serde_json::json;

use crate::tests::{git::success as git, git_host::GitHost, http::organizations};

use super::{
    restoration::{billing_harness, publish_file},
    *,
};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires authorized Stripe test credentials"]
async fn managed_import_bills_from_catalog_publication_and_replays_later_writes() {
    let harness = billing_harness().await;
    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = organizations::bootstrap(&harness).await;
    let owner = harness.login().await;
    billing.setup(organization, actor).await.unwrap();
    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let previous =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    billing.fixture_active(organization, previous.start).await;

    let storage = tempfile::tempdir().unwrap();
    let source = storage.path().join("source");
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "--initial-branch=main", "."]).await;
    std::fs::write(source.join("source.txt"), b"verified imported bytes\n").unwrap();
    git(&source, &["add", "source.txt"]).await;
    git(&source, &["commit", "-m", "Original history"]).await;
    let host = GitHost::serve(storage.path()).await;

    let jobs = format!("/api/organizations/{organization}/repositories/imports/git");
    let id = Uuid::now_v7();
    harness.write(reqwest::Method::POST, &jobs, &owner,
        json!({"request_id":id,"source":host.url("source"),"name":"metered-import","visibility":"private"}))
        .await.error_for_status().unwrap();
    let status = format!("{jobs}/{id}");
    let published_job = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let job = harness.json(&status, &owner).await;
            match job["state"].as_str().unwrap() {
                "succeeded" => break job,
                "failed" => panic!("Import failed: {}", job["message"]),
                _ => tokio::time::sleep(std::time::Duration::from_millis(25)).await,
            }
        }
    })
    .await
    .unwrap();
    let published_name = &published_job["repository"];
    let repo = harness
        .server
        .repositories
        .get(&(
            published_name["owner"].as_str().unwrap().to_owned(),
            published_name["name"].as_str().unwrap().to_owned(),
        ))
        .unwrap();
    let id = repo.id;
    let reserved = billing
        .storage_limit(organization)
        .await
        .unwrap()
        .reserved_bytes;
    let catalog = harness.server.catalog().unwrap();
    let record = catalog.current_repository(id).await.unwrap();
    let published = i64::try_from(record.import_published_at_ms.unwrap()).unwrap();
    let h = billing.fixture_header(Inventory::Live(id)).await;
    let (g, a) = h.pair().unwrap();
    let (payload, asset, pending) = (
        g.id,
        a.id,
        g.completed.is_none() && h.origin == Origin::Imported(None),
    );
    assert!(pending);
    publish_file(&harness, &repo, &owner, "after.txt", "Restored write").await;
    billing.capture_assets(&harness.server).await.unwrap();
    billing.capture_payloads(&harness.server).await.unwrap();

    let h = billing.fixture_header(Inventory::Payload(payload)).await;
    let Origin::Imported(Some(availability)) = h.origin else {
        panic!("missing import receipt")
    };
    let (g, _) = h.complete().unwrap();
    let (base, step) = (g.sequence, g.projected.as_ref().unwrap().step);
    assert_eq!((base, step, availability), (0, 1, published));
    let bytes: i64 = billing
        .payload_objects(payload, crate::cells::billing::payload::View::Cut(base))
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.opened == base)
        .map(|r| r.metadata.encoded)
        .sum();
    assert!(bytes > 0);
    assert_eq!(reserved, bytes);
    let digest = billing
        .payload_steps(payload)
        .await
        .into_iter()
        .find(|(s, ok)| *ok && s.step == step)
        .unwrap()
        .0
        .evidence_digest;
    // Place the genuine import publication evidence in an already closed
    // month. The later native push keeps its observed current-month clock.
    let cut = previous.start + 3600;
    let mut header = billing.fixture_header(Inventory::Payload(payload)).await;
    header.origin = Origin::Imported(Some(cut * 1000));
    header.git.as_mut().unwrap().completed = Some((cut + 2) * 1000);
    billing.fixture_save(header).await;
    let approval = json!({"period_start":previous.start,"audit_digest":"a".repeat(64),"scopes":[{
        "repository":id,"ownership_epoch":0,"placement_generation":1,"payload_baseline":payload,
        "asset_baseline":asset,"payload_step":step,"payload_digest":digest,"asset_sequence":0,
        "asset_digest":null,"asset_clocks":[],"retirement":null,"import_committed_at_ms":cut*1000
    }]});
    let mut impossible = approval.clone();
    impossible["scopes"][0]["import_committed_at_ms"] = json!((cut + 2) * 1000 + 1);
    assert_eq!(
        submit_storage_audit(&harness, organization, &impossible).await,
        StatusCode::CONFLICT
    );
    // A manifest accepted before the bounds migration still has to pass
    // the same observation check when the invoice worker sees it.
    use crate::cells::billing::{meter, review};
    let legacy = review::Review {
        organization,
        period: previous.start,
        period_end: previous.end,
        active_start: previous.start,
        active_end: previous.end,
        audit: "a".repeat(64),
        manifest: impossible.clone(),
        approved_ms: previous.end * 1000,
        retry_ms: 0,
        certified: false,
    };
    crate::billing::write::<meter::Import>(&billing.cells, meter::Page::FixtureStorage(legacy))
        .await
        .unwrap();
    assert!(matches!(
        billing.certify_storage_period().await,
        Err(super::super::Error::Reconcile)
    ));
    assert!(
        !billing
            .storage_coverage(organization, previous.start)
            .await
            .unwrap()
            .unwrap()
            .certified
    );
    assert_eq!(
        submit_storage_audit(&harness, organization, &approval).await,
        StatusCode::OK
    );
    let mut alternate = approval.clone();
    alternate["audit_digest"] = json!("b".repeat(64));
    assert_eq!(
        submit_storage_audit(&harness, organization, &alternate).await,
        StatusCode::CONFLICT
    );
    billing.certify_storage_period().await.unwrap();
    assert_eq!(
        submit_storage_audit(&harness, organization, &alternate).await,
        StatusCode::CONFLICT
    );
    let recorded = certificate(billing, organization, previous.start, "retention")
        .await
        .0;
    assert_eq!(
        recorded,
        (i128::from(bytes) * i128::from(previous.end - cut)).to_string()
    );
    harness.close().await;
}
