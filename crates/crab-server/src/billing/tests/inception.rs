use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::{
    billing::quantity,
    tests::http::{Harness, organizations},
};

use super::*;

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn mid_month_creation_rates_the_first_native_publication() {
    let root = PathBuf::from(std::env::var_os("CRAB_BILLING_TEST_SECRETS").unwrap());
    let harness = Harness::with_billing(BillingConfig {
        database_url_file: root.join("database-url"),
        stripe_key_file: root.join("stripe-key"),
        stripe_webhook_secret_file: root.join("webhook-secret"),
        stripe_account: std::env::var("CRAB_BILLING_TEST_ACCOUNT").unwrap(),
        public_url: "http://localhost:8788".parse().unwrap(),
    })
    .await;
    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = organizations::bootstrap(&harness).await;
    let owner = harness.login().await;
    billing.setup(organization, actor).await.unwrap();
    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let previous =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    query("UPDATE crab_billing_accounts SET payment_ready=true, activated_at=$2 WHERE organization=$1")
        .bind(organization).bind(previous.start).execute(&billing.pool).await.unwrap();
    billing.seed_service(organization).await;

    let create = format!("/api/organizations/{organization}/repositories/creation");
    let input = json!({"request_id": Uuid::now_v7(), "name": "mid-month", "description": "",
                      "visibility": "private", "add_readme": true});
    let creation: Value = harness
        .write(reqwest::Method::POST, &create, &owner, input.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let repository_id: Uuid = serde_json::from_value(creation["id"].clone()).unwrap();
    let repeated: Value = harness
        .write(reqwest::Method::POST, &create, &owner, input)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(repeated["id"], creation["id"]);
    let repository = harness.server.repositories.by_id(repository_id).unwrap();
    let overview = async || {
        harness
            .http
            .get(format!(
                "{}/api/organizations/{organization}/billing",
                harness.origin
            ))
            .header(axum::http::header::COOKIE, &owner)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    billing.capture_assets(&harness.server).await.unwrap();
    let pending = overview().await;
    assert!(pending["current_usage"]["storage_gib_months"].is_null());
    assert!(pending["current_usage"]["estimate_cents"].is_null());
    let (payload, asset, initial, before_first_write): (Uuid, Uuid, String, bool) = sqlx_core::query_as::query_as(
        "SELECT p.id,a.id,p.root_digest,
                floor(EXTRACT(epoch FROM i.verified_at)*1000)::bigint <= (
                    SELECT MIN(acknowledged_at_ms) FROM crab_billing_git_publications g WHERE g.repository=i.repository)
         FROM crab_billing_repository_inceptions i JOIN crab_billing_payload_baselines p ON p.id=i.payload_baseline
         JOIN crab_billing_asset_baselines a ON a.id=i.asset_baseline
         WHERE i.repository=$1 AND p.source_sequence=0 AND a.head_sequence=0",
    ).bind(repository_id).fetch_one(&billing.pool).await.unwrap();
    assert!(before_first_write);
    billing
        .capture_retained_payloads(&harness.server, &repository, &harness.server.cancellation)
        .await
        .unwrap();
    let (step, digest, encoded): (i64, String, i64) = sqlx_core::query_as::query_as(
        "SELECT s.step,s.evidence_digest,SUM(o.encoded_bytes)::bigint FROM crab_billing_payload_steps s
         JOIN crab_billing_payload_objects o ON o.baseline=s.baseline AND o.capture_sequence=s.step
         WHERE s.baseline=$1 AND s.before_digest=$2 AND s.native_sequence=1 AND s.applied
         GROUP BY s.step,s.evidence_digest",
    ).bind(payload).bind(&initial).fetch_one(&billing.pool).await.unwrap();
    assert_eq!(step, 1);
    assert!(encoded > 0);
    let through = now();
    let recorded_ms: i64 = query_scalar(
        "SELECT provider_last_modified_ms FROM crab_billing_git_activations WHERE repository=$1 AND sequence=1",
    ).bind(repository_id).fetch_one(&billing.pool).await.unwrap();
    let mut tx = billing.pool.begin().await.unwrap();
    query(
        "INSERT INTO crab_billing_deliveries
             (attempt,organization,repository,ownership_epoch,period_start,confirmed_bytes,terminal,
              admitted_at,placement_generation,meter_revision,surface)
           VALUES ($1,$2,$3,0,$4,$5,true,$6,1,$7,'git')",
    )
    .bind(Uuid::now_v7())
    .bind(organization)
    .bind(repository_id)
    .bind(current.start)
    .bind(300_i64 << 30)
    .bind(through)
    .bind(super::super::delivery::METER_REVISION)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let report = overview().await;
    let usage = &report["current_usage"];
    let seconds = usage["observed_through"].as_i64().unwrap() - (recorded_ms / 1000);
    let accumulated = i128::from(encoded) * i128::from(seconds.max(0));
    assert_eq!(
        usage["storage_gib_months"],
        quantity(accumulated, GIB * i128::from(current.end - current.start)).unwrap()
    );
    assert_eq!(usage["download_gib"], "300.000");
    assert_eq!(usage["remaining_download_gib"], "0.000");
    assert_eq!(usage["estimate_cents"], 4300);

    let renamed: Value = harness
        .write(
            reqwest::Method::PUT,
            &format!("/api/repositories/{repository_id}/name"),
            &owner,
            json!({"name":"mid-month-renamed","version":0,"request_id":Uuid::now_v7()}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(renamed["name"], "mid-month-renamed");

    // Keep the real repository and receipt digests. Move the fixture's
    // recorded instants into a completed UTC month to exercise the cutoff.
    let inception = previous.start + (previous.end - previous.start) / 2;
    let published = inception + 3600;
    let mut tx = billing.pool.begin().await.unwrap();
    query("UPDATE crab_billing_repository_inceptions SET verified_at=to_timestamp($2) WHERE repository=$1")
        .bind(repository_id).bind(inception).execute(&mut *tx).await.unwrap();
    query("UPDATE crab_billing_payload_baselines SET completed_at=to_timestamp($2) WHERE id=$1")
        .bind(payload)
        .bind(inception)
        .execute(&mut *tx)
        .await
        .unwrap();
    query("UPDATE crab_billing_asset_baselines SET completed_at=to_timestamp($2) WHERE id=$1")
        .bind(asset)
        .bind(inception)
        .execute(&mut *tx)
        .await
        .unwrap();
    query("UPDATE crab_billing_git_activations SET provider_last_modified_ms=$2,marker_last_modified_ms=$2
             WHERE repository=$1 AND sequence=1")
        .bind(repository_id).bind(published * 1000).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();

    let manifest = json!({"period_start":previous.start,"audit_digest":"a".repeat(64),"scopes":[{
        "repository":repository_id,"ownership_epoch":0,"placement_generation":1,"payload_baseline":payload,
        "asset_baseline":asset,"payload_step":step,"payload_digest":digest,"asset_sequence":0,
        "asset_digest":null,"asset_clocks":[],"retirement":null
    }]});
    let endpoint = format!("/internal/organizations/{organization}/billing/storage-coverage");
    let reply = crate::server::management::router(harness.server.clone(), axum::Router::new())
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(endpoint)
                .header("content-type", "application/json")
                .body(Body::from(manifest.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    billing.certify_storage_period().await.unwrap();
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
        (i128::from(encoded) * i128::from(previous.end - published)).to_string()
    );
    harness.close().await;
}
