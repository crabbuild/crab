use axum::{body::to_bytes, http::Request};
use tower::ServiceExt as _;

use crate::metrics::CaptureSource;

use super::*;

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn billing_monitoring_reports_durable_lag_on_private_metrics() {
    let harness = restoration::billing_harness().await;
    let billing = harness.server.billing.as_ref().unwrap();
    let organization = Uuid::now_v7();
    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let previous =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    query(
        "INSERT INTO crab_billing_accounts
           (organization,authorizing_actor,setup_attempt,created_at,plan_revision,payment_ready,activated_at)
         VALUES ($1,$2,$3,$4,1,true,$4)",
    )
    .bind(organization)
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(previous.start)
    .execute(&billing.pool)
    .await
    .unwrap();
    billing.seed_service(organization).await;
    use crate::cells::billing::{meter, sources::Certificate};
    let source = || Certificate {
        organization,
        period_start: previous.start,
        measured_through: previous.end,
        active_start: previous.start,
        active_end: previous.end,
        quantity: "0".into(),
        evidence_digest: "a".repeat(64),
    };
    write::<meter::Import>(
        &billing.cells,
        meter::Page::FixtureSources(vec![
            ("delivery".into(), source(), false, false),
            ("retention".into(), source(), true, false),
        ]),
    )
    .await
    .unwrap();
    let pending = billing
        .pending_period(organization, current.start)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(pending).unwrap()["status"],
        "usage_review"
    );
    // The metrics use Cellar's clock. Even subsecond skew in the database
    // clock can move a just-imported checkpoint across an age boundary.
    let sampled = billing
        .monitoring_snapshot()
        .await
        .unwrap()
        .sampled_at_seconds;
    query(
        "INSERT INTO crab_billing_deliveries
           (attempt,organization,repository,ownership_epoch,period_start,checkpointed_at,incomplete,export)
         VALUES ($1,$3,$4,1,$5,to_timestamp($6::bigint)-interval '45 minutes',true,false),
                ($2,$3,$4,1,$5,to_timestamp($6::bigint)-interval '2 days',true,true)",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(organization)
    .bind(Uuid::now_v7())
    .bind(current.start)
    .bind(sampled)
    .execute(&billing.pool)
    .await
    .unwrap();
    billing.seed_attempts().await;
    use crate::cells::billing::webhooks::{Event, Import};
    let ms = sampled * 1000;
    let event = || Event {
        id: Uuid::now_v7().to_string(),
        kind: "invoice.paid".into(),
        object: "in_fixture".into(),
        created: now(),
    };
    super::super::write::<Import>(
        &billing.cells,
        vec![
            (event(), ms - 1_200_000, ms + 259_200_000, false),
            (event(), ms - 259_200_000, ms, true),
        ],
    )
    .await
    .unwrap();
    query(
        "INSERT INTO crab_billing_periods
           (organization,period_start,period_end,active_start,active_end,stored_byte_seconds,
            downloaded_bytes,measured_through,coverage_digest)
         VALUES ($1,$2,$3,$2,$3,0,0,$3,repeat('b',64))",
    )
    .bind(organization)
    .bind(previous.start)
    .bind(previous.end)
    .execute(&billing.pool)
    .await
    .unwrap();
    use crate::{
        billing::{UsageRow, write},
        cells::billing::payments::{Journal, Operation, Seal},
    };
    let usage = UsageRow {
        period_start: previous.start,
        period_end: previous.end,
        active_start: previous.start,
        active_end: previous.end,
        stored_byte_seconds: "0".to_owned(),
        downloaded_bytes: 0,
        measured_through: previous.end,
    };
    let seal = (organization, "cus_test".to_owned(), "b".repeat(64), usage);
    write::<Seal>(&billing.cells, seal)
        .await
        .unwrap()
        .output
        .unwrap();
    let op = Operation {
        payer: organization,
        period: previous.start,
        step: "draft".into(),
        digest: "c".repeat(64),
        started: sampled - 7200,
        receipt: None,
    };
    write::<Journal>(&billing.cells, op)
        .await
        .unwrap()
        .output
        .unwrap();

    let server = harness.server.clone();
    server.metrics.billing().invoice_mismatch();
    server
        .metrics
        .billing()
        .capture_failure(CaptureSource::Asset);
    let worker = tokio::spawn({
        let server = server.clone();
        async move {
            server
                .billing
                .as_ref()
                .unwrap()
                .run_monitoring(&server)
                .await
        }
    });
    let router = crate::server::management::router(server.clone(), axum::Router::new());
    let scrape = || async {
        let response = router
            .clone()
            .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        String::from_utf8(
            to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    };
    let metrics = tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            let metrics = scrape().await;
            if value(&metrics, "sample_timestamp_seconds") > 0 {
                break metrics;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(value(&metrics, "enabled"), 1);
    assert_eq!(value(&metrics, "delivery_coverage_age_seconds"), 0);
    assert_eq!(
        value(&metrics, "retention_coverage_age_seconds"),
        value(&metrics, "sample_timestamp_seconds") - previous.end
    );
    assert!((2700..2720).contains(&value(&metrics, "stalled_delivery_age_seconds")));
    assert!((1200..1220).contains(&value(&metrics, "pending_webhook_age_seconds")));
    assert!((7200..7220).contains(&value(&metrics, "unresolved_invoice_age_seconds")));
    assert_eq!(value(&metrics, "invoice_mismatches_total"), 1);
    assert_eq!(
        value(&metrics, "storage_capture_failures_total{source=\"asset\"}"),
        1
    );
    assert!(!metrics.contains(&organization.to_string()));

    billing
        .save_payment(organization, previous.start, None, None, 0)
        .await
        .unwrap();
    assert_eq!(
        billing
            .monitoring_snapshot()
            .await
            .unwrap()
            .unresolved_invoice_age_seconds,
        0
    );
    harness.close().await;
    worker.await.unwrap();
}

fn value(metrics: &str, sample: &str) -> i64 {
    let prefix = format!("crab_server_billing_{sample} ");
    metrics
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("missing billing metric {sample}"))
        .parse::<f64>()
        .unwrap() as i64
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn pending_month_survives_a_later_invoice_and_stops_at_cancellation() {
    let harness = restoration::billing_harness().await;
    let billing = harness.server.billing.as_ref().unwrap();
    let payer = Uuid::now_v7();
    let month = |year, month| {
        time::Date::from_calendar_date(year, month, 1)
            .unwrap()
            .midnight()
            .assume_utc()
            .unix_timestamp()
    };
    let feb = month(2024, time::Month::February);
    let mar = month(2024, time::Month::March);
    let apr = month(2024, time::Month::April);
    let may = month(2024, time::Month::May);
    query(
        "INSERT INTO crab_billing_accounts
          (organization,authorizing_actor,setup_attempt,created_at,plan_revision,payment_ready,activated_at,cancellation_at,export_ends_at)
         VALUES ($1,$2,$3,$4,1,true,$4,$5,$6)",
    )
    .bind(payer).bind(Uuid::now_v7()).bind(Uuid::now_v7()).bind(mar - 1).bind(apr)
    .bind(may)
    .execute(&billing.pool).await.unwrap();
    billing.seed_service(payer).await;
    let record = |period, status: &str| {
        super::super::write::<crate::cells::billing::payments::Reconcile>(
            &billing.cells,
            crate::cells::billing::payments::Payment {
                payer,
                period,
                invoice: None,
                total: if status == "paid" { 3900 } else { 0 },
                status: status.into(),
                next: None,
                issue: None,
                issue_at: 0,
            },
        )
    };
    assert!(record(mar, "paid").await.unwrap().output);
    let pending = billing.pending_period(payer, may).await.unwrap();
    assert_eq!(
        serde_json::to_value(pending).unwrap(),
        serde_json::json!({
            "period_start": feb, "period_end": mar, "status": "verifying_usage"
        })
    );
    assert!(record(feb, "no_charge").await.unwrap().output);
    assert!(billing.pending_period(payer, may).await.unwrap().is_none());
    harness.close().await;
}
