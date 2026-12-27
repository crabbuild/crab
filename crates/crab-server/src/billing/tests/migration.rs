use super::*;
use crate::cells::{Address, billing::ledger};
use tower::ServiceExt;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires disposable PostgreSQL with a test merchant"]
async fn stage_paused_billing_ledger_and_verify_repeated_copy() {
    let h = restoration::billing_harness().await;
    let billing = h.server.billing.as_ref().unwrap();
    let path = "/internal/billing/stage-cellar";
    let management = crate::server::management::router(h.server.clone(), axum::Router::new());
    let stage = || {
        management
            .clone()
            .oneshot(axum::http::Request::post(path).body(Body::empty()).unwrap())
    };
    assert_eq!(stage().await.unwrap().status(), StatusCode::CONFLICT);
    query("UPDATE crab_billing_merchant SET collection_paused=true")
        .execute(&billing.pool)
        .await
        .unwrap();
    query(
        "INSERT INTO crab_billing_webhooks(event,kind,stripe_object)
           SELECT 'evt_'||i,'invoice.paid','in_'||i FROM generate_series(1,260) i",
    )
    .execute(&billing.pool)
    .await
    .unwrap();
    let response = stage().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let first: ledger::Manifest = serde_json::from_slice(&body).unwrap();
    assert_eq!(first.tables, 50);
    assert!(first.rows >= 261);
    let again = billing.stage_cellar().await.unwrap();
    assert!(again.generation > first.generation);
    assert_eq!(again.digest, first.digest);
    query("UPDATE crab_billing_webhooks SET processed=true WHERE event='evt_2'")
        .execute(&billing.pool)
        .await
        .unwrap();
    let changed = billing.stage_cellar().await.unwrap();
    assert_ne!(changed.digest, first.digest);
    assert_eq!(
        billing
            .cells
            .query::<ledger::Current>(Address::Billing, None, ())
            .await
            .unwrap()
            .output,
        Some(changed)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires disposable PostgreSQL with a test merchant"]
async fn signed_checkout_redelivery_keeps_one_completed_event() {
    let h = restoration::billing_harness().await;
    let billing = h.server.billing.as_ref().unwrap();
    let secret =
        std::fs::read_to_string(restoration::billing_config().stripe_webhook_secret_file).unwrap();
    let ts = now();
    let body = serde_json::to_vec(&serde_json::json!({
        "id":"evt_fixture","livemode":false,"type":"checkout.session.completed",
        "created":ts,"data":{"object":{"id":"cs_test_unrelated"}}
    }))
    .unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.trim().as_bytes()).unwrap();
    mac.update(format!("{ts}.").as_bytes());
    mac.update(&body);
    let signature = format!("t={ts},v1={:x}", mac.finalize().into_bytes());
    let send = |header: &str| {
        h.http
            .post(format!("{}/api/billing/stripe/webhook", h.origin))
            .header("stripe-signature", header)
            .body(body.clone())
            .send()
    };
    assert!(send("invalid").await.unwrap().status().is_client_error());
    send(&signature).await.unwrap().error_for_status().unwrap();
    assert_eq!(receipts(billing, "evt_fixture", "", "").await, [false]);
    // No queue table is available even on restart after the import marker.
    query("DROP TABLE crab_billing_webhooks")
        .execute(&billing.pool)
        .await
        .unwrap();
    let worker =
        crate::billing::Billing::open(&restoration::billing_config(), billing.cells.clone())
            .await
            .unwrap();
    worker.consume_event(&h.server).await.unwrap();
    assert_eq!(receipts(billing, "evt_fixture", "", "").await, [true]);
    for _ in 0..2 {
        send(&signature).await.unwrap().error_for_status().unwrap();
        billing.consume_event(&h.server).await.unwrap();
    }
    assert_eq!(receipts(billing, "evt_fixture", "", "").await, [true]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires disposable PostgreSQL with a test merchant"]
async fn restored_postgres_cannot_restart_a_staged_invoice_attempt() {
    use crate::billing::{UsageRow, write};
    use crate::cells::billing::payments::{Journal, Operation, Seal};

    let h = restoration::billing_harness().await;
    let billing = h.server.billing.as_ref().unwrap();
    let payer = Uuid::now_v7();
    query("UPDATE crab_billing_merchant SET collection_paused=true")
        .execute(&billing.pool)
        .await
        .unwrap();
    query("INSERT INTO crab_billing_accounts(organization,authorizing_actor,setup_attempt,created_at,plan_revision)
           VALUES($1,$1,$1,0,1)").bind(payer).execute(&billing.pool).await.unwrap();
    let usage = UsageRow {
        period_start: 0,
        period_end: 1,
        active_start: 0,
        active_end: 1,
        stored_byte_seconds: "9".repeat(38),
        downloaded_bytes: 0,
        measured_through: 1,
    };
    query("INSERT INTO crab_billing_periods(organization,period_start,period_end,active_start,active_end,stored_byte_seconds,downloaded_bytes,measured_through,coverage_digest)
           VALUES($1,0,1,0,1,$2::text::numeric,0,1,repeat('b',64))")
        .bind(payer).bind(&usage.stored_byte_seconds).execute(&billing.pool).await.unwrap();
    query("INSERT INTO crab_billing_invoice_operations(organization,period_start,step,request_digest,started_at)
           VALUES($1,0,'draft',repeat('a',64),NOW()-INTERVAL '2 days')")
        .bind(payer).execute(&billing.pool).await.unwrap();
    billing.stage_cellar().await.unwrap();
    query("DELETE FROM crab_billing_invoice_operations WHERE organization=$1")
        .bind(payer)
        .execute(&billing.pool)
        .await
        .unwrap();
    let seal = |row| {
        write::<Seal>(
            &billing.cells,
            (payer, "cus_test".into(), "b".repeat(64), row),
        )
    };
    let mut stale = usage.clone();
    stale.stored_byte_seconds = "9".repeat(37) + "8";
    assert_eq!(seal(stale).await.unwrap().output, None);
    assert_eq!(
        seal(usage.clone()).await.unwrap().output.as_ref(),
        Some(&usage)
    );
    let mut changed = usage;
    changed.downloaded_bytes = 1;
    assert_eq!(seal(changed).await.unwrap().output, None);
    let dispatch = |digest| {
        write::<Journal>(
            &billing.cells,
            Operation {
                payer,
                period: 0,
                step: "draft".into(),
                digest,
                started: now(),
                receipt: None,
            },
        )
    };
    assert_eq!(dispatch("c".repeat(64)).await.unwrap().output, None);
    assert_eq!(dispatch("a".repeat(64)).await.unwrap().output, Some(false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires disposable PostgreSQL with a test merchant"]
async fn cutover_preserves_history_deadlines_and_spent_egress() {
    use crate::cells::billing::{Window, webhooks::InspectQueue};
    let old = restoration::billing_harness().await;
    let pool = &old.server.billing.as_ref().unwrap().pool;
    let payer = Uuid::now_v7();
    query("INSERT INTO crab_billing_accounts(organization,authorizing_actor,setup_attempt,created_at,plan_revision)
           VALUES($1,$1,$1,0,1)").bind(payer).execute(pool).await.unwrap();
    let epoch = now();
    query(
        "INSERT INTO crab_billing_egress(organization,bytes_per_second,epoch_second,reserved_bytes)
           VALUES($1,12,$2,10)",
    )
    .bind(payer)
    .bind(epoch)
    .execute(pool)
    .await
    .unwrap();
    query("INSERT INTO crab_billing_webhooks(event,kind,stripe_object,processed,received_at,retry_after)
           SELECT 'evt_'||i,'invoice.paid','in_'||i,i<>259,
                    NOW()-interval '20 minutes',NOW()+interval '1 hour' FROM generate_series(1,260) i")
        .execute(pool).await.unwrap();
    let parent = Uuid::now_v7();
    let attempt = Uuid::now_v7();
    let worker = Uuid::now_v7();
    query("INSERT INTO crab_billing_upload_limits VALUES($1,2,1000)")
        .bind(payer)
        .execute(pool)
        .await
        .unwrap();
    query(
        "INSERT INTO crab_billing_multipart(upload,organization,repository,initiated,closing)
           VALUES($1,$2,$2,10,true)",
    )
    .bind(parent)
    .bind(payer)
    .execute(pool)
    .await
    .unwrap();
    query("INSERT INTO crab_billing_uploads(attempt,organization,repository,worker,reserved_bytes,multipart,part_key,stored)
           VALUES($1,$2,$2,$3,90,$4,'part',true)")
        .bind(attempt).bind(payer).bind(worker).bind(parent).execute(pool).await.unwrap();
    query("INSERT INTO crab_billing_upload_recoveries(attempt,organization,repository,worker,reserved_bytes,multipart,part_key,started_at,audit_digest)
           SELECT attempt,organization,repository,worker,reserved_bytes,multipart,part_key,started_at,repeat('a',64)
           FROM crab_billing_uploads WHERE attempt=$1").bind(attempt).execute(pool).await.unwrap();
    old.close().await;

    let h = restoration::billing_harness().await;
    let billing = h.server.billing.as_ref().unwrap();
    let queue = billing
        .cells
        .query::<InspectQueue>(Address::Billing, None, ())
        .await
        .unwrap()
        .output;
    assert!(queue.imported && !queue.due && queue.age_seconds >= 1200);
    assert_eq!(receipts(billing, "evt_259", "", "").await, [false]);
    assert_eq!(receipts(billing, "evt_260", "", "").await, [true]);
    let window = || billing.cells.query::<Window>(Address::Billing, None, payer);
    assert_eq!(window().await.unwrap().output, Some((12, epoch, 10)));
    billing.set_egress_limit(payer, 20).await.unwrap();
    let restarted =
        crate::billing::Billing::open(&restoration::billing_config(), billing.cells.clone())
            .await
            .unwrap();
    assert_eq!(restarted.egress_limit(payer).await.unwrap(), Some(20));
    assert_eq!(window().await.unwrap().output, Some((20, epoch, 10)));
    let status = restarted.upload_limits(payer).await.unwrap().unwrap();
    assert_eq!(
        (
            status.active,
            status.reserved_bytes,
            status.stored_part_bytes
        ),
        (0, 90, 90)
    );
    assert_eq!(
        restarted
            .multipart_sessions(&[parent])
            .await
            .unwrap()
            .get(&parent),
        Some(&true)
    );
    restarted.release_multipart(parent).await.unwrap();
    assert_eq!(
        restarted
            .upload_limits(payer)
            .await
            .unwrap()
            .unwrap()
            .reserved_bytes,
        0
    );
    restarted
        .recover_upload(
            payer,
            crate::billing::uploads::Review {
                worker,
                attempt,
                reserved_bytes: 90,
                multipart: Some(parent),
                audit_digest: "a".repeat(64),
            },
        )
        .await
        .unwrap();
    restarted.pool.close().await;
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires disposable PostgreSQL with a test merchant"]
async fn checkout_cutover_preserves_pending_and_expired_sessions_across_restart() {
    use crate::billing::{Billing, write};
    use crate::cells::billing::checkout::{BySession, Change, Claim};

    let old = restoration::billing_harness().await;
    let pool = &old.server.billing.as_ref().unwrap().pool;
    query("INSERT INTO crab_billing_accounts(organization,authorizing_actor,setup_attempt,
              created_at,plan_revision,stripe_customer,checkout_session,setup_refresh_after)
           SELECT gen_random_uuid(),gen_random_uuid(),gen_random_uuid(),42,1,'cus_'||i,'cs_test_'||i,
              CASE WHEN i=129 THEN NOW() ELSE 'infinity'::timestamptz END FROM generate_series(1,129) i")
        .execute(pool).await.unwrap();
    old.close().await;
    let h = restoration::billing_harness().await;
    let billing = h.server.billing.as_ref().unwrap();
    let cells = &billing.cells;
    let session = "cs_test_129";
    let pending = cells
        .query::<BySession>(Address::Billing, None, session.to_owned())
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(pending.created, 42);
    assert_eq!(pending.customer.as_deref(), Some("cus_129"));
    assert_eq!(
        write::<Claim>(cells, ()).await.unwrap().output.as_deref(),
        Some(session)
    );
    assert_eq!(write::<Claim>(cells, ()).await.unwrap().output, None);
    // Simulate losing the worker after the durable Stripe confirmation and before projection.
    billing
        .checkout()
        .change(
            pending.organization,
            pending.attempt,
            Change::Confirm {
                customer: "cus_129".into(),
                session: session.into(),
            },
        )
        .await
        .unwrap();
    let reopened = Billing::open(&restoration::billing_config(), cells.clone())
        .await
        .unwrap();
    let payer = pending.organization;
    assert!(
        reopened
            .account(payer)
            .await
            .unwrap()
            .unwrap()
            .payment_ready
    );
    let projected = || {
        query_scalar::<_, bool>(
            "SELECT payment_ready FROM crab_billing_accounts WHERE organization=$1",
        )
        .bind(payer)
        .fetch_one(&reopened.pool)
    };
    assert!(!projected().await.unwrap());
    let confirmed = reopened
        .checkout()
        .complete(&h.server, session)
        .await
        .unwrap();
    assert_eq!(confirmed, Some(payer));
    reopened.project_checkout(payer, session).await.unwrap();
    assert!(projected().await.unwrap());
    assert!(
        reopened
            .account(payer)
            .await
            .unwrap()
            .unwrap()
            .payment_ready
    );
    assert!(
        reopened
            .checkout()
            .begin(payer, pending.actor)
            .await
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires disposable PostgreSQL with a test merchant"]
async fn imported_activation_preserves_evidence_and_repairs_an_unprojected_cancellation() {
    use crate::billing::write;
    use crate::cells::billing::service::{Cancel, Inspect, Qualification};
    let old = restoration::billing_harness().await;
    let pool = &old.server.billing.as_ref().unwrap().pool;
    let payer = Uuid::now_v7();
    let actor = Uuid::now_v7();
    let activated = now() - 60;
    let attempt = Uuid::now_v7();
    query(
        "INSERT INTO crab_billing_accounts(organization,authorizing_actor,setup_attempt,
            created_at,plan_revision,payment_ready,payment_ready_at,activated_at)
           VALUES ($1,$2,$3,$4::bigint-10,1,true,to_timestamp($4::bigint-5),$4)",
    )
    .bind(payer)
    .bind(actor)
    .bind(attempt)
    .bind(activated)
    .execute(pool)
    .await
    .unwrap();
    query(
        "INSERT INTO crab_billing_deployments(fingerprint,audit_digest,approved_at)
           VALUES (repeat('a',64),repeat('b',64),to_timestamp($1::bigint-5))",
    )
    .bind(activated)
    .execute(pool)
    .await
    .unwrap();
    query(
        "INSERT INTO crab_billing_activations(organization,setup_attempt,authorizing_actor,
            deployment,activated_at,scopes) VALUES ($1,$2,$3,repeat('a',64),$4,'[]')",
    )
    .bind(payer)
    .bind(attempt)
    .bind(actor)
    .bind(activated)
    .execute(pool)
    .await
    .unwrap();
    old.close().await;
    let h = restoration::billing_harness().await;
    let billing = h.server.billing.as_ref().unwrap();
    let cells = &billing.cells;
    assert_eq!(
        cells
            .query::<Qualification>(Address::Billing, None, "a".repeat(64))
            .await
            .unwrap()
            .output,
        Some("b".repeat(64))
    );
    assert_eq!(
        cells
            .query::<Inspect>(Address::Billing, None, (payer, actor, activated))
            .await
            .unwrap()
            .output
            .as_deref(),
        Some("[]")
    );
    // Lose the response after Cellar commits but before SQL sees the cutoff.
    let deadlines = write::<Cancel>(cells, payer).await.unwrap().output.unwrap();
    let fresh = Arc::new(
        super::super::Billing::open(&restoration::billing_config(), cells.clone())
            .await
            .unwrap(),
    );
    fresh.activate_next(&h.server).await.unwrap();
    let projected = sqlx_core::query_as::query_as::<_, (i64, i64)>(
        "SELECT cancellation_at,export_ends_at FROM crab_billing_accounts WHERE organization=$1",
    )
    .bind(payer)
    .fetch_one(&fresh.pool)
    .await
    .unwrap();
    assert_eq!(projected, deadlines);
    assert_eq!(fresh.schedule_cancellation(payer).await.unwrap(), deadlines);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires disposable PostgreSQL with a test merchant"]
async fn startup_imports_unfinished_draft_and_line_receipts_before_collection() {
    let before = restoration::billing_harness().await;
    let payer = Uuid::now_v7();
    let pool = &before.server.billing.as_ref().unwrap().pool;
    query("INSERT INTO crab_billing_accounts(organization,authorizing_actor,setup_attempt,created_at,plan_revision,stripe_customer)
           VALUES($1,$1,$1,0,1,'cus_test')").bind(payer).execute(pool).await.unwrap();
    query("INSERT INTO crab_billing_periods(organization,period_start,period_end,active_start,active_end,stored_byte_seconds,downloaded_bytes,measured_through,coverage_digest)
           VALUES($1,0,1,0,1,0,0,1,repeat('b',64))")
        .bind(payer).execute(pool).await.unwrap();
    let started = now() - 2 * 86400;
    query("INSERT INTO crab_billing_invoice_operations(organization,period_start,step,request_digest,started_at,stripe_draft,stripe_invoice_item)
           VALUES($1,0,'draft',repeat('a',64),to_timestamp($2::bigint),'in_draft',NULL),
                 ($1,0,'line-team',repeat('c',64),to_timestamp($2::bigint),NULL,'ii_team')")
        .bind(payer).bind(started).execute(pool).await.unwrap();
    before.close().await;
    let after = restoration::billing_harness().await;
    let billing = after.server.billing.as_ref().unwrap();
    query("DELETE FROM crab_billing_invoice_operations WHERE organization=$1")
        .bind(payer)
        .execute(&billing.pool)
        .await
        .unwrap();
    let mut imported = attempts(billing, payer, 0)
        .await
        .into_iter()
        .map(|o| (o.step, o.receipt, o.started))
        .collect::<Vec<_>>();
    imported.sort();
    assert_eq!(
        imported,
        vec![
            ("draft".into(), Some("in_draft".into()), started),
            ("line-team".into(), Some("ii_team".into()), started)
        ]
    );
    assert!(
        billing
            .monitoring_snapshot()
            .await
            .unwrap()
            .unresolved_invoice_age_seconds
            >= 2 * 86400
    );
    after.close().await;
}
