use serde_json::json;
use tower::ServiceExt as _;

use super::*;

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn private_review_seals_only_the_fenced_checkpoint_and_unblocks_delivery_coverage() {
    let harness = restoration::billing_harness().await;
    let billing = harness.server.billing.as_ref().unwrap();
    let payer = Uuid::now_v7();
    let attempt = Uuid::now_v7();
    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let previous =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    query("INSERT INTO crab_billing_accounts
             (organization,authorizing_actor,setup_attempt,created_at,plan_revision,payment_ready,activated_at)
           VALUES ($1,$2,$3,$4,1,true,$4)")
        .bind(payer).bind(Uuid::now_v7()).bind(Uuid::now_v7()).bind(previous.start)
        .execute(&billing.pool).await.unwrap();
    billing.seed_service(payer).await;
    query("INSERT INTO crab_billing_deliveries
             (attempt,organization,repository,ownership_epoch,period_start,admitted_at,confirmed_bytes,
              checkpointed_at,meter_revision,surface,placement_generation)
           VALUES ($1,$2,$3,1,$4,$4,8192,to_timestamp($4::bigint),$5,'browser',1)")
        .bind(attempt).bind(payer).bind(Uuid::now_v7()).bind(previous.start).bind(METER_REVISION)
        .execute(&billing.pool).await.unwrap();
    billing.seed_attempts().await;
    billing
        .approve_delivery_coverage(
            payer,
            Approval {
                period_start: previous.start,
                audit_digest: "b".repeat(64),
            },
        )
        .await
        .unwrap();
    let private = crate::server::management::router(harness.server.clone(), axum::Router::new());
    let path =
        |org, month| format!("/internal/organizations/{org}/billing/delivery-waiver/{month}");
    let endpoint = path(payer, previous.start);
    let inspect = || async {
        let response = private
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(&endpoint)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_slice::<serde_json::Value>(
            &response.into_body().collect().await.unwrap().to_bytes(),
        )
        .unwrap()
    };
    let review = |org, month, bytes, digest: &str| {
        let body = json!({"attempt":attempt, "confirmed_bytes":bytes, "audit_digest":digest});
        private.clone().oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(path(org, month))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
    };
    let digest = "a".repeat(64);
    assert!(inspect().await.is_null());
    assert_eq!(
        review(payer, previous.start, 8192, &digest)
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    billing.fence_stale_deliveries().await.unwrap();
    billing.certify_delivery_period().await.unwrap();
    assert!(
        !billing
            .delivery_coverage(payer, previous.start)
            .await
            .unwrap()
            .unwrap()
            .certified
    );
    let pending = inspect().await;
    assert_eq!(pending["attempt"], attempt.to_string());
    assert_eq!(pending["confirmed_bytes"], 8192);
    assert!(
        !harness
            .http
            .get(format!("{}{endpoint}", harness.origin))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    for (org, month, bytes) in [
        (Uuid::now_v7(), previous.start, 8192),
        (payer, current.start, 8192),
        (payer, previous.start, 8191),
        (payer, previous.start, 8193),
    ] {
        assert_eq!(
            review(org, month, bytes, &digest).await.unwrap().status(),
            StatusCode::CONFLICT
        );
    }
    assert!(
        review(payer, previous.start, 8192, "bad")
            .await
            .unwrap()
            .status()
            .is_client_error()
    );
    use crate::cells::billing::{meter, usage};
    for (bytes, terminal) in [(8192, true), (8193, false), (8193, true)] {
        assert!(
            !super::super::write::<meter::Checkpoint>(&billing.cells, (attempt, bytes, terminal))
                .await
                .unwrap()
                .output
        );
    }
    let (first, retry) = tokio::join!(
        review(payer, previous.start, 8192, &digest),
        review(payer, previous.start, 8192, &digest)
    );
    for response in [first, retry] {
        assert_eq!(response.unwrap().status(), StatusCode::OK);
    }
    assert!(inspect().await.is_null());
    assert_eq!(
        review(payer, previous.start, 8192, &"c".repeat(64))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert!(
        !super::super::write::<meter::Checkpoint>(&billing.cells, (attempt, 8192, true))
            .await
            .unwrap()
            .output
    );
    billing.certify_delivery_period().await.unwrap();
    let bytes = certificate(billing, payer, previous.start, "delivery")
        .await
        .0;
    let row = billing
        .read::<usage::Attempts>((payer, previous.start, None))
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(row.attempt, attempt);
    assert_eq!(bytes, "8192");
    assert_eq!(row.waiver_digest, Some(digest));
    assert!(row.waived_us.is_some());
    assert_eq!(row.checkpoint_us, row.admitted_at * 1_000_000);
    harness.close().await;
}
