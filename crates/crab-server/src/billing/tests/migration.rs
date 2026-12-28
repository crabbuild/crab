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
    billing.set_collection_paused(true).await.unwrap();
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
    billing.set_collection_paused(true).await.unwrap();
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
    // Lose the worker immediately after Cellar confirms Stripe consent.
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
    // A restart must make consent available to activation without repairing SQL.
    assert!(!projected().await.unwrap());
    assert_eq!(
        reopened
            .read::<crate::cells::billing::service::Next>(())
            .await
            .unwrap(),
        Some(payer)
    );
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
async fn imported_activation_preserves_evidence_and_cancellation_across_restart() {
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
    // Lose the cancellation response and reopen from durable Cellar state.
    let deadlines = write::<Cancel>(cells, payer).await.unwrap().output.unwrap();
    let fresh = Arc::new(
        super::super::Billing::open(&restoration::billing_config(), cells.clone())
            .await
            .unwrap(),
    );
    fresh.activate_next(&h.server).await.unwrap();
    let saved = fresh.account(payer).await.unwrap().unwrap();
    assert_eq!(
        (saved.cancellation_at, saved.export_ends_at),
        (Some(deadlines.0), Some(deadlines.1))
    );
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires disposable PostgreSQL with a test merchant"]
async fn imported_meter_certifies_multiple_pages_without_legacy_attempts() {
    use crate::cells::billing::usage;
    let old = restoration::billing_harness().await;
    let pool = &old.server.billing.as_ref().unwrap().pool;
    let payer = Uuid::now_v7();
    let repo = Uuid::now_v7();
    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let month =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    query("INSERT INTO crab_billing_accounts(organization,authorizing_actor,setup_attempt,
            created_at,plan_revision,payment_ready,payment_ready_at,activated_at)
           VALUES ($1,gen_random_uuid(),gen_random_uuid(),$2::bigint-10,1,true,to_timestamp($2::bigint-5),$2)")
        .bind(payer).bind(month.start).execute(pool).await.unwrap();
    query("INSERT INTO crab_billing_deliveries(attempt,organization,repository,ownership_epoch,period_start,
        confirmed_bytes,terminal,checkpointed_at,admitted_at,placement_generation,meter_revision,surface)
        SELECT gen_random_uuid(),$1,$2,1,$3,1,true,to_timestamp($3::bigint+1),$3::bigint+1,1,$4,'browser'
        FROM generate_series(1,129)")
        .bind(payer).bind(repo).bind(month.start).bind(METER_REVISION).execute(pool).await.unwrap();
    query("INSERT INTO crab_billing_native_storage VALUES ($1,$2,'project',1,1,repeat('a',64),$3::bigint+1,14,28,42,$3)")
        .bind(payer).bind(repo).bind(month.start).execute(pool).await.unwrap();
    query("INSERT INTO crab_billing_delivery_coverage(organization,period_start,period_end,
        active_start,active_end,meter_revision,audit_digest) VALUES ($1,$2,$3,$2,$3,$4,repeat('b',64))")
        .bind(payer).bind(month.start).bind(month.end).bind(METER_REVISION).execute(pool).await.unwrap();
    old.close().await;
    let h = restoration::billing_harness().await;
    let billing = h.server.billing.as_ref().unwrap();
    query("DROP TABLE crab_billing_deliveries,crab_billing_native_storage,crab_billing_delivery_coverage,crab_billing_period_sources")
        .execute(&billing.pool).await.unwrap();
    billing.certify_delivery_period().await.unwrap();
    let window = billing
        .delivery_coverage(payer, month.start)
        .await
        .unwrap()
        .unwrap();
    assert!(window.certified);
    assert_eq!(
        certificate(billing, payer, month.start, "delivery").await.0,
        "129"
    );
    let rows = billing
        .read::<usage::History>((payer, month.start, None))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].bytes.as_deref(), Some("129"));
    assert_eq!(rows[0].git_bytes, Some(14));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retention_retry_fences_old_pages_and_merges_shared_objects_across_pages() {
    use crate::{
        billing::{close::retained_total, write},
        cells::{
            Address,
            billing::{
                checkout,
                retention::{Change, Interval, Project},
                review, service,
            },
        },
        tests::http::Harness,
    };
    let h = Harness::new(false).await;
    assert!(h.server.billing.is_none());
    let cells = h.server.cells().unwrap();
    cells.initialize(Address::Billing).await.unwrap();
    let payer = Uuid::now_v7();
    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let month =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    let certificate = |digest: &str| crate::cells::billing::sources::Certificate {
        organization: payer,
        period_start: month.start,
        measured_through: month.end,
        active_start: month.start,
        active_end: month.end,
        quantity: "931".into(),
        evidence_digest: digest.repeat(64),
    };
    let placement = Uuid::now_v7();
    let row = |offset: i64, bytes| Interval {
        repository: Uuid::now_v7(),
        ownership_epoch: 1,
        placement,
        object_digest: "b".repeat(64),
        retained_from: month.start + offset,
        retained_until: Some(month.start + offset + 5),
        encoded_bytes: bytes,
        source_digest: "c".repeat(64),
    };
    write::<crate::cells::billing::payments::BindMerchant>(&cells, "acct_fixture".into())
        .await
        .unwrap();
    let setup = checkout::Setup {
        organization: payer,
        actor: Uuid::now_v7(),
        attempt: Uuid::now_v7(),
        created: month.start,
        customer: Some("cus_fixture".into()),
        session: None,
        ready: true,
    };
    let active = service::Legacy {
        payer,
        paid_ms: Some(month.start * 1000),
        retry_ms: 0,
        activated: Some(month.start),
        cancel: None,
        end: None,
    };
    write::<service::Fixture>(&cells, (setup, active))
        .await
        .unwrap();
    let submit = |audit: String, replace| {
        let body = serde_json::json!({"period_start":month.start,"audit_digest":audit,"scopes":[]});
        write::<review::Submit>(&cells, (payer, month.start, audit, body, replace))
    };
    let lookup = || cells.query::<review::Lookup>(Address::Billing, None, (payer, month.start));
    submit("a".repeat(64), None).await.unwrap().output.unwrap();
    let first = write::<review::Claim>(&cells, Uuid::now_v7())
        .await
        .unwrap()
        .output
        .unwrap();
    write::<Project>(&cells, (first, Change::Append(vec![row(0, 7), row(2, 9)])))
        .await
        .unwrap();
    let staged = retained_total(&cells, payer, month.start, month.end, Some(first.id))
        .await
        .unwrap();
    assert!(!staged.1);
    let prior = lookup().await.unwrap().output.unwrap();
    assert!(
        submit("b".repeat(64), Some(prior.approved_ms - 1))
            .await
            .unwrap()
            .output
            .is_none()
    );
    submit("b".repeat(64), Some(prior.approved_ms))
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(
        !write::<Project>(
            &cells,
            (
                first,
                Change::Certify(certificate("a"), vec![], "{}".into())
            )
        )
        .await
        .unwrap()
        .output
    );
    let next = write::<review::Claim>(&cells, Uuid::now_v7())
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(
        write::<Project>(
            &cells,
            (
                first,
                Change::Certify(certificate("a"), vec![], "{}".into())
            )
        )
        .await
        .is_err()
    );
    assert!(
        write::<Project>(&cells, (next, Change::Clear))
            .await
            .unwrap()
            .output
    );
    let spans = (0..129).map(|offset| row(offset, 7)).collect();
    write::<Project>(&cells, (next, Change::Append(spans)))
        .await
        .unwrap();
    assert_eq!(
        retained_total(&cells, payer, month.start, month.end, None)
            .await
            .unwrap(),
        ("0".into(), true)
    );
    assert!(
        write::<Project>(
            &cells,
            (next, Change::Certify(certificate("d"), vec![], "{}".into()))
        )
        .await
        .unwrap()
        .output
    );
    assert_eq!(
        retained_total(&cells, payer, month.start, month.end, None)
            .await
            .unwrap(),
        ((133 * 7).to_string(), true)
    );
    assert!(lookup().await.unwrap().output.unwrap().certified);
    assert!(
        write::<Project>(&cells, (first, Change::Clear))
            .await
            .is_err()
    );
    assert!(
        !write::<Project>(
            &cells,
            (
                first,
                Change::Certify(certificate("e"), vec![], "{}".into())
            )
        )
        .await
        .unwrap()
        .output
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn collection_drains_before_recovery_and_rejects_a_late_payment_snapshot() {
    use crate::{
        billing::{UsageRow, write},
        cells::billing::{
            checkout,
            collection::{Action, Claim, Due, Hold, Job, SetHold, Update},
            payments::{BindMerchant, Payment, Reconcile, Seal},
            service, settlement,
        },
        tests::http::Harness,
    };
    let h = Harness::new(false).await;
    assert!(h.server.billing.is_none());
    let cells = h.server.cells().unwrap();
    cells.initialize(Address::Billing).await.unwrap();
    let payer = Uuid::now_v7();
    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let month =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    let key = (payer, month.start);
    let customer = "cus_fixture".to_string();
    write::<BindMerchant>(&cells, "acct_fixture".into())
        .await
        .unwrap();
    let setup = checkout::Setup {
        organization: payer,
        actor: Uuid::now_v7(),
        attempt: Uuid::now_v7(),
        created: month.start,
        customer: Some(customer.clone()),
        session: None,
        ready: true,
    };
    let active = service::Legacy {
        payer,
        paid_ms: Some(month.start * 1000),
        retry_ms: 0,
        activated: Some(month.start),
        cancel: None,
        end: None,
    };
    write::<service::Fixture>(&cells, (setup, active))
        .await
        .unwrap();
    let usage = UsageRow {
        period_start: month.start,
        period_end: month.end,
        active_start: month.start,
        active_end: month.end,
        stored_byte_seconds: "0".into(),
        downloaded_bytes: 0,
        measured_through: month.end,
    };
    write::<Seal>(&cells, (payer, customer, "f".repeat(64), usage))
        .await
        .unwrap();
    let token = Uuid::now_v7();
    let claim = |job, id| write::<Claim>(&cells, (job, id));
    assert!(claim(Job::Collect(key), token).await.unwrap().output);
    assert!(
        !claim(Job::Collect(key), Uuid::now_v7())
            .await
            .unwrap()
            .output
    );
    write::<SetHold>(&cells, true).await.unwrap();
    let hold = || cells.query::<Hold>(Address::Billing, None, ());
    assert_eq!(hold().await.unwrap().output, (true, false));
    let recovery = Uuid::now_v7();
    assert!(!claim(Job::Recover(key), recovery).await.unwrap().output);
    assert!(
        write::<Update>(&cells, (token, Action::Retry(key)))
            .await
            .unwrap()
            .output
    );
    assert_eq!(hold().await.unwrap().output, (true, true));
    assert!(claim(Job::Recover(key), recovery).await.unwrap().output);
    let due = || cells.query::<Due>(Address::Billing, None, ());
    assert!(
        write::<Update>(&cells, (recovery, Action::Release))
            .await
            .unwrap()
            .output
    );
    write::<SetHold>(&cells, false).await.unwrap();
    assert_eq!(due().await.unwrap().output, None);
    write::<SetHold>(&cells, true).await.unwrap();
    let recovered = Uuid::now_v7();
    assert!(claim(Job::Recover(key), recovered).await.unwrap().output);
    assert!(
        write::<Update>(&cells, (recovered, Action::Recovered(key)))
            .await
            .unwrap()
            .output
    );
    write::<SetHold>(&cells, false).await.unwrap();
    assert_eq!(due().await.unwrap().output, Some(key));
    write::<SetHold>(&cells, true).await.unwrap();
    let recovery = Uuid::now_v7();
    assert!(claim(Job::Recover(key), recovery).await.unwrap().output);
    let save = |status: &str| {
        write::<Reconcile>(
            &cells,
            Payment {
                payer,
                period: month.start,
                invoice: Some("in_fixture".into()),
                total: 3900,
                status: status.into(),
                next: None,
                issue: None,
                issue_at: 0,
            },
        )
    };
    assert!(save("paid").await.unwrap().output);
    assert!(!save("open").await.unwrap().output);
    assert!(
        write::<Update>(&cells, (recovery, Action::Recovered(key)))
            .await
            .unwrap()
            .output
    );
    write::<SetHold>(&cells, false).await.unwrap();
    assert_eq!(
        cells
            .query::<Due>(Address::Billing, None, ())
            .await
            .unwrap()
            .output,
        None
    );
    let correction = |status: &str| settlement::Adjustment {
        id: "re_fixture".into(),
        invoice: "in_fixture".into(),
        payment: "ip_fixture".into(),
        charge: "ch_fixture".into(),
        kind: "refund".into(),
        amount: 150,
        created: month.end,
        status: status.into(),
        balances: vec![],
    };
    assert!(
        write::<settlement::Apply>(&cells, (0, correction("succeeded")))
            .await
            .unwrap()
            .output
    );
    assert!(
        !write::<settlement::Apply>(&cells, (0, correction("pending")))
            .await
            .unwrap()
            .output
    );
    let credit = |voided| settlement::Credit {
        note: "cn_fixture".into(),
        invoice: "in_fixture".into(),
        amount: 100,
        created: month.end,
        voided,
        links: vec![("re_fixture".into(), 100)],
    };
    for (voided, expected) in [(false, (100, 50)), (true, (0, 150)), (false, (0, 150))] {
        write::<settlement::Note>(&cells, credit(voided))
            .await
            .unwrap();
        let rows = cells
            .query::<settlement::History>(Address::Billing, None, (payer, None, 12))
            .await
            .unwrap()
            .output;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, "paid");
        assert_eq!(
            (rows[0].credited_cents, rows[0].standalone_refund_cents),
            expected
        );
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn custody_fences_shared_claims_and_replays_the_unprojected_audit_page() {
    use crate::{
        billing::write,
        cells::billing::{
            checkout,
            lifecycle::{Advance, Event, Head, List, Replay, Scope},
            physical::{Apply, Balance, Change, Outcome, Phase, SetLimit, Target, Transfer},
            service,
        },
        tests::http::Harness,
    };
    let h = Harness::new(false).await;
    let cells = h.server.cells().unwrap();
    cells.initialize(Address::Billing).await.unwrap();
    let source = Uuid::now_v7();
    let destination = Uuid::now_v7();
    for payer in [source, destination] {
        let setup = checkout::Setup {
            organization: payer,
            actor: Uuid::now_v7(),
            attempt: Uuid::now_v7(),
            created: 1,
            customer: Some(format!("cus_{}", payer.simple())),
            session: None,
            ready: true,
        };
        let active = service::Legacy {
            payer,
            paid_ms: Some(1000),
            retry_ms: 0,
            activated: Some(1),
            cancel: None,
            end: None,
        };
        write::<service::Fixture>(&cells, (setup, active))
            .await
            .unwrap();
    }
    let target = Target {
        organization: source,
        repository: Uuid::now_v7(),
        generation: 1,
        epoch: 1,
    };
    let sibling = Target {
        repository: Uuid::now_v7(),
        ..target
    };
    let reserve = |t| write::<Apply>(&cells, (t, Change::Reserve(vec![("shared".into(), 8)])));
    let balance = |payer| cells.query::<Balance>(Address::Billing, None, payer);
    let batch = Uuid::now_v7();
    for part in 0..2 {
        let stage = Change::Stage {
            batch,
            part,
            objects: vec![("shared".into(), 8)],
        };
        write::<Apply>(&cells, (target, stage)).await.unwrap();
    }
    assert_eq!(balance(source).await.unwrap().output, Some((None, 0)));
    let admit = Change::Admit {
        batch,
        parts: 2,
        protect: false,
    };
    assert_eq!(
        write::<Apply>(&cells, (target, admit))
            .await
            .unwrap()
            .output,
        Outcome::Applied
    );
    assert_eq!(balance(source).await.unwrap().output, Some((None, 8)));
    write::<Apply>(&cells, (target, Change::Collect(vec!["shared".into()])))
        .await
        .unwrap();
    assert_eq!(balance(source).await.unwrap().output, Some((None, 0)));
    let (a, b) = tokio::join!(reserve(target), reserve(sibling));
    assert_eq!(a.unwrap().output, Outcome::Applied);
    assert_eq!(b.unwrap().output, Outcome::Applied);
    assert_eq!(balance(source).await.unwrap().output, Some((None, 8)));
    let event = Uuid::now_v7();
    let transfer = |phase| write::<Transfer>(&cells, (event, target, destination, phase));
    write::<SetLimit>(&cells, (destination, 7)).await.unwrap();
    assert_eq!(
        transfer(Phase::Prepare).await.unwrap().output,
        Outcome::Limit
    );
    assert_eq!(
        balance(destination).await.unwrap().output,
        Some((Some(7), 0))
    );
    assert_eq!(reserve(target).await.unwrap().output, Outcome::Applied);
    write::<SetLimit>(&cells, (destination, 8)).await.unwrap();
    assert_eq!(
        transfer(Phase::Prepare).await.unwrap().output,
        Outcome::Applied
    );
    assert_eq!(reserve(target).await.unwrap().output, Outcome::Conflict);
    let advance = || {
        write::<Advance>(
            &cells,
            (
                source,
                "{}".into(),
                "next".into(),
                vec![Event {
                    action: "transferred_out".into(),
                    event,
                    revision: 1,
                    recorded_ms: 1000,
                    affected: vec![(target.repository, 1)],
                }],
            ),
        )
    };
    let observed = advance().await.unwrap().output.unwrap();
    let candidates = vec![
        (source, target.repository, 1),
        (source, sibling.repository, 1),
    ];
    let departed = cells
        .query::<crate::cells::billing::lifecycle::Departed>(Address::Billing, None, candidates)
        .await
        .unwrap()
        .output;
    assert_eq!(departed, vec![target.repository]);
    assert!(advance().await.unwrap().output.is_none());
    let affected = (2..=141).map(|epoch| (target.repository, epoch)).collect();
    let change = Event {
        action: "deleted".into(),
        event: Uuid::now_v7(),
        revision: 2,
        recorded_ms: 2000,
        affected,
    };
    let second = write::<Advance>(
        &cells,
        (source, "next".into(), "later".into(), vec![change]),
    )
    .await
    .unwrap();
    assert!(second.output.is_some());
    assert_eq!(
        cells
            .query::<Head>(Address::Billing, None, source)
            .await
            .unwrap()
            .output,
        "later"
    );
    let list = |cursor| cells.query::<List>(Address::Billing, None, (Scope::Payer(source), cursor));
    let first = list(None).await.unwrap().output;
    let last = first.rows.last().unwrap();
    let second = list(Some((
        last.repository,
        last.ownership_epoch,
        last.action.clone(),
    )))
    .await
    .unwrap()
    .output;
    assert_eq!(first.cursor, second.cursor);
    let epochs = first
        .rows
        .iter()
        .chain(&second.rows)
        .map(|e| e.ownership_epoch);
    assert!(epochs.eq(1..=141));
    let replay = cells
        .query::<Replay>(Address::Billing, None, (source, "{}".into()))
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(replay.next, "next");
    assert_eq!(replay.events[0].event, event);
    assert_eq!(replay.observed_ms, observed);
    for _ in 0..2 {
        assert_eq!(
            transfer(Phase::Complete).await.unwrap().output,
            Outcome::Applied
        );
    }
    assert_eq!(
        balance(destination).await.unwrap().output,
        Some((Some(8), 8))
    );
    assert_eq!(balance(source).await.unwrap().output, Some((None, 8)));
    assert_eq!(reserve(target).await.unwrap().output, Outcome::Conflict);
    write::<Apply>(&cells, (sibling, Change::Collect(vec!["shared".into()])))
        .await
        .unwrap();
    assert_eq!(balance(source).await.unwrap().output, Some((None, 0)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires disposable PostgreSQL with a test merchant"]
async fn startup_preserves_interrupted_sweep_and_never_reimports_a_released_fence() {
    use crate::cells::billing::{
        history::{Change, Find, Lookup, Update},
        physical::Target,
    };
    let old = restoration::billing_harness().await;
    let pool = &old.server.billing.as_ref().unwrap().pool;
    let repository = Uuid::now_v7();
    let organization = Uuid::now_v7();
    query("INSERT INTO crab_billing_accounts(organization,authorizing_actor,setup_attempt,created_at,plan_revision)
        VALUES($1,$1,$1,0,1)").bind(organization).execute(pool).await.unwrap();
    let entered = "f".repeat(64);
    let plan =
        serde_json::json!({"organization":organization,"epoch":1,"entered":entered}).to_string();
    query("INSERT INTO crab_billing_history_retirements(repository,organization,ownership_epoch,placement_generation,
        before_digest,fence_id,expires_at,keep_last,entered_digest,retired_digest,released_digest,state,
        captures_pruned_at,reclamation,sweep_finished_at)
        VALUES($1,$2,1,1,repeat('a',64),repeat('b',64),100,2,repeat('c',64),repeat('d',64),repeat('e',64),
        'applied',now()-interval '2 days',$3::text::jsonb,now())")
        .bind(repository).bind(organization).bind(plan).execute(pool).await.unwrap();
    old.close().await;
    let harness = restoration::billing_harness().await;
    let billing = harness.server.billing.as_ref().unwrap();
    let row = billing
        .read::<Lookup>((repository, Find::Sweep(1)))
        .await
        .unwrap()
        .unwrap();
    assert!(row.pruned_ms.is_some() && row.finished_ms.is_some());
    assert_eq!(row.retry_ms, 0);
    let scope = Target {
        organization,
        repository,
        epoch: 1,
        generation: 1,
    };
    let release = Change::Release(scope, row.job.before, entered);
    assert!(
        crate::billing::write::<Update>(&billing.cells, (repository, release))
            .await
            .unwrap()
            .output
    );
    let fresh =
        crate::billing::Billing::open(&restoration::billing_config(), billing.cells.clone())
            .await
            .unwrap();
    assert!(
        fresh
            .read::<Lookup>((repository, Find::Busy))
            .await
            .unwrap()
            .is_none()
    );
    let row = fresh
        .read::<Lookup>((repository, Find::Latest))
        .await
        .unwrap()
        .unwrap();
    assert!(row.reclaimed_ms.is_some());
}
