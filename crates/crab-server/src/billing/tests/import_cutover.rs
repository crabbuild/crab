use serde_json::json;
use sqlx_core::query_as::query_as;

use crate::tests::{git::success as git, git_host::GitHost, http::organizations};

use super::{
    restoration::{billing_harness, publish_file},
    *,
};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn managed_import_bills_from_catalog_publication_and_replays_later_writes() {
    let harness = billing_harness().await;
    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = organizations::bootstrap(&harness).await;
    let owner = harness.login().await;
    billing.setup(organization, actor).await.unwrap();
    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let previous =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    query(
        "UPDATE crab_billing_accounts SET payment_ready=true,activated_at=$2 WHERE organization=$1",
    )
    .bind(organization)
    .bind(previous.start)
    .execute(&billing.pool)
    .await
    .unwrap();
    billing.seed_service(organization).await;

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
    let (payload, asset, pending): (Uuid, Uuid, bool) = query_as(
        "SELECT p.id,a.id,p.completed_at IS NULL AND i.published_at_ms IS NULL
         FROM crab_billing_repository_imports i JOIN crab_billing_payload_baselines p ON p.id=i.payload_baseline
         JOIN crab_billing_asset_baselines a ON a.id=i.asset_baseline WHERE p.repository=$1",
    ).bind(id).fetch_one(&billing.pool).await.unwrap();
    assert!(pending);
    publish_file(&harness, &repo, &owner, "after.txt", "Restored write").await;
    billing.capture_assets(&harness.server).await.unwrap();
    billing.capture_payloads(&harness.server).await.unwrap();

    let (base, step, availability): (i64, i64, i64) = query_as(
        "SELECT p.source_sequence,p.projected_step,i.published_at_ms
         FROM crab_billing_repository_imports i JOIN crab_billing_payload_baselines p ON p.id=i.payload_baseline
         WHERE p.id=$1 AND p.completed_at IS NOT NULL",
    ).bind(payload).fetch_one(&billing.pool).await.unwrap();
    assert_eq!((base, step, availability), (0, 1, published));
    let bytes: i64 = query_scalar(
        "SELECT SUM(encoded_bytes)::bigint FROM crab_billing_payload_objects
         WHERE baseline=$1 AND capture_sequence=$2",
    )
    .bind(payload)
    .bind(base)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    assert!(bytes > 0);
    assert_eq!(reserved, bytes);
    let digest: String = query_scalar(
        "SELECT evidence_digest FROM crab_billing_payload_steps WHERE baseline=$1 AND step=$2 AND applied",
    ).bind(payload).bind(step).fetch_one(&billing.pool).await.unwrap();

    // Place the genuine import publication evidence in an already closed
    // month. The later native push keeps its observed current-month clock.
    let cut = previous.start + 3600;
    query(
        "UPDATE crab_billing_repository_imports SET published_at_ms=$2 WHERE payload_baseline=$1",
    )
    .bind(payload)
    .bind(cut * 1000)
    .execute(&billing.pool)
    .await
    .unwrap();
    query("UPDATE crab_billing_payload_baselines SET completed_at=to_timestamp($2) WHERE id=$1")
        .bind(payload)
        .bind(cut + 2)
        .execute(&billing.pool)
        .await
        .unwrap();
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
    query(
        "INSERT INTO crab_billing_storage_coverage
           (organization,period_start,period_end,active_start,active_end,audit_digest,manifest)
           VALUES ($1,$2,$3,$2,$3,repeat('a',64),$4::text::jsonb)",
    )
    .bind(organization)
    .bind(previous.start)
    .bind(previous.end)
    .bind(impossible.to_string())
    .execute(&billing.pool)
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
    let recorded: String = query_scalar(
        "SELECT quantity::text FROM crab_billing_period_sources
         WHERE organization=$1 AND period_start=$2 AND source='retention'",
    )
    .bind(organization)
    .bind(previous.start)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    assert_eq!(
        recorded,
        (i128::from(bytes) * i128::from(previous.end - cut)).to_string()
    );
    harness.close().await;
}
