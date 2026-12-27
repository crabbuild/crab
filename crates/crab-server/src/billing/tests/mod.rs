use std::{path::PathBuf, sync::Arc};

use axum::{
    body::{Body, Bytes},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream};
use hmac::{Hmac, Mac};
use http_body_util::BodyExt;
use sha2::Sha256;
use sqlx_core::{query::query, query_scalar::query_scalar};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::{
    BillingConfig,
    delivery::{Delivery, METER_REVISION, Surface},
    delivery_coverage::Approval,
    now,
    rating::{GIB, Period},
    stripe::Id,
};

mod activation;
mod capacity;
mod delivery_waiver;
mod egress;
mod import_cutover;
mod inception;
mod ledger_restore;
mod migration;
mod monitoring;
mod restoration;
mod s3_clock;
mod transfer;
mod uploads;

async fn attempts(
    billing: &super::Billing,
    payer: Uuid,
    period: i64,
) -> Vec<crate::cells::billing::payments::Operation> {
    billing
        .cells
        .query::<crate::cells::billing::payments::Attempts>(
            crate::cells::Address::Billing,
            None,
            (payer, period),
        )
        .await
        .unwrap()
        .output
}

async fn age_attempt(billing: &super::Billing, payer: Uuid, period: i64, step: &str, started: i64) {
    let mut attempt = attempts(billing, payer, period)
        .await
        .into_iter()
        .find(|a| a.step == step)
        .unwrap();
    attempt.started = started;
    let allowed = super::write::<crate::cells::billing::payments::Journal>(&billing.cells, attempt)
        .await
        .unwrap()
        .output;
    assert_eq!(allowed, Some(false));
}

async fn receipts(billing: &super::Billing, id: &str, kind: &str, object: &str) -> Vec<bool> {
    billing
        .cells
        .query::<crate::cells::billing::webhooks::Receipts>(
            crate::cells::Address::Billing,
            None,
            (id.into(), kind.into(), object.into()),
        )
        .await
        .unwrap()
        .output
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn stripe_test_clock_collects_crab_invoice() {
    let root = PathBuf::from(std::env::var_os("CRAB_BILLING_TEST_SECRETS").unwrap());
    let harness = crate::tests::http::Harness::with_billing(BillingConfig {
        database_url_file: root.join("database-url"),
        stripe_key_file: root.join("stripe-key"),
        stripe_webhook_secret_file: root.join("webhook-secret"),
        stripe_account: std::env::var("CRAB_BILLING_TEST_ACCOUNT").unwrap(),
        public_url: "http://localhost:8788".parse().unwrap(),
    })
    .await;
    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = crate::tests::http::organizations::bootstrap(&harness).await;
    let owner = harness.login().await;
    let now = OffsetDateTime::now_utc();
    let clock: Id = billing
        .stripe
        .post(
            "test_helpers/test_clocks",
            None,
            &[
                ("frozen_time", &now.unix_timestamp().to_string()),
                ("name", "Crab automatic invoice fixture"),
            ],
        )
        .await
        .unwrap();
    let customer: Id = billing
        .stripe
        .post(
            "customers",
            None,
            &[
                ("test_clock", &clock.id),
                ("metadata[crab_organization]", &organization.to_string()),
            ],
        )
        .await
        .unwrap();
    let (_, invoice) =
        issue_team_invoice(&harness, organization, actor, &customer.id, "pm_card_visa").await;
    let invoice_path = format!("invoices/{invoice}");
    let open: super::stripe::Invoice = billing.stripe.get(&invoice_path).await.unwrap();
    assert!(!open.livemode);
    assert_eq!(open.status, "open");
    assert_eq!(open.total, 3900);
    let advance_to = open.next_payment_attempt.unwrap() + 3600;
    let clock_path = format!("test_helpers/test_clocks/{}", clock.id);
    let _: Id = billing
        .stripe
        .post(
            &format!("{clock_path}/advance"),
            None,
            &[("frozen_time", &advance_to.to_string())],
        )
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        loop {
            let clock: serde_json::Value = billing.stripe.get(&clock_path).await.unwrap();
            let invoice: super::stripe::Invoice = billing.stripe.get(&invoice_path).await.unwrap();
            if clock["status"] == "ready" && invoice.status == "paid" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    })
    .await
    .expect("Stripe did not collect the Crab test invoice automatically");
    billing.refresh_invoice(&invoice).await.unwrap();
    let visible: serde_json::Value = harness
        .http
        .get(format!(
            "{}/api/organizations/{organization}/billing/invoices",
            harness.origin
        ))
        .header(axum::http::header::COOKIE, owner)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(visible["items"][0]["status"], "paid");
    assert_eq!(visible["items"][0]["total_cents"], 3900);
    harness.close().await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn expired_draft_attempt_without_a_stripe_match_stays_on_hold() {
    let harness = restoration::billing_harness().await;
    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = crate::tests::http::organizations::bootstrap(&harness).await;
    billing.setup(organization, actor).await.unwrap();
    let customer = billing
        .account(organization)
        .await
        .unwrap()
        .unwrap()
        .stripe_customer
        .unwrap();
    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let period =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    query(
        "UPDATE crab_billing_accounts SET payment_ready=true,activated_at=$2 WHERE organization=$1",
    )
    .bind(organization)
    .bind(period.start)
    .execute(&billing.pool)
    .await
    .unwrap();
    billing.seed_service(organization).await;
    certify_empty_storage(&harness, organization, period).await;
    billing
        .approve_delivery_coverage(
            organization,
            Approval {
                period_start: period.start,
                audit_digest: "a".repeat(64),
            },
        )
        .await
        .unwrap();
    billing.certify_delivery_period().await.unwrap();
    billing.seal_ready_period().await.unwrap();
    // A crash after durable intent but before dispatch leaves no Stripe
    // invoice to find. Age that exact journal entry past the retry window.
    billing
        .stripe
        .interrupt_next_post
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(
        billing.collect_next().await,
        Err(super::Error::LostStripeReply)
    ));
    let started = now() - 2 * 86_400;
    age_attempt(billing, organization, period.start, "draft", started).await;
    query("UPDATE crab_billing_periods SET collection_retry_after=now() WHERE organization=$1 AND period_start=$2")
        .bind(organization).bind(period.start).execute(&billing.pool).await.unwrap();

    let mut owner = billing.pool.begin().await.unwrap();
    query("SELECT 1 FROM crab_billing_periods WHERE organization=$1 AND period_start=$2 FOR NO KEY UPDATE")
        .bind(organization).bind(period.start).fetch_one(&mut *owner).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), billing.collect_next())
        .await
        .unwrap()
        .unwrap();
    owner.rollback().await.unwrap();
    assert!(matches!(
        billing.collect_next().await,
        Err(super::Error::Reconcile)
    ));
    let invoices: super::stripe::Page<super::stripe::Invoice> = billing
        .stripe
        .get(&format!("invoices?customer={customer}"))
        .await
        .unwrap();
    assert!(invoices.data.is_empty());
    let reserved = attempts(billing, organization, period.start)
        .await
        .into_iter()
        .find(|a| a.step == "draft")
        .unwrap();
    assert_eq!((reserved.started, reserved.receipt), (started, None));
    // Other fixtures share this disposable ledger and run the same collector.
    query(
        "UPDATE crab_billing_periods SET collection_retry_after='infinity'
         WHERE organization=$1 AND period_start=$2",
    )
    .bind(organization)
    .bind(period.start)
    .execute(&billing.pool)
    .await
    .unwrap();
    harness.close().await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn retained_payload_baseline_keeps_a_historical_lfs_object_once() {
    exercise_retired_payloads(restoration::billing_harness().await, false, false).await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn retiring_xet_claim_preserves_sibling_capacity_and_download() {
    exercise_retired_payloads(restoration::billing_harness().await, false, true).await;
}

async fn exercise_retired_payloads(
    h: crate::tests::http::Harness,
    versioned: bool,
    replace_catalog: bool,
) {
    use crate::tests::{git, xet};
    use crab_metadata::capsule_protocol::{
        Capsule, CapsuleRefEdit, CapsuleSection, CapsuleSectionKind, CapsuleTransaction,
        CapsuleVisibilityDelta, MAX_HISTORY_CHAIN_BYTES, MAX_HISTORY_CHAIN_SEGMENTS,
        load_history_chain, load_root,
    };
    use crab_metadata::git_visibility::GitVisibilityEdit;
    use crab_read::capsule_protocol::{CapsuleReadLimits, open_view};
    use tokio_util::sync::CancellationToken;

    let (organization, actor, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let owner = h.login().await;
    let billing = h.server.billing.as_ref().unwrap();
    billing.setup(organization, actor).await.unwrap();
    let created: serde_json::Value = h.write(
        reqwest::Method::POST,
        &format!("/api/organizations/{organization}/repositories/creation"),
        &owner,
        serde_json::json!({"request_id": Uuid::now_v7(), "name": "retained-payloads", "description": "", "visibility": "private"}),
    ).await.error_for_status().unwrap().json().await.unwrap();
    let id: Uuid = serde_json::from_value(created["id"].clone()).unwrap();
    let repository = h.server.repositories.by_id(id).unwrap();
    let layout = &repository.layout;
    let lfs = crab_lfs::LfsObjectStore::new(layout.store().clone(), layout.repo_prefix());
    use sha2::Digest as _;
    let body = Bytes::from_static(b"historical Git LFS content");
    let oid: [u8; 32] = Sha256::digest(&body).into();
    lfs.put(&oid, body.clone()).await.unwrap();
    let pointer = crab_git::LfsPointer {
        oid,
        size: body.len() as u64,
        extensions: Vec::new(),
    }
    .serialize();
    let orphan = Bytes::from_static(b"unreferenced upload");
    let orphan_oid: [u8; 32] = Sha256::digest(&orphan).into();
    lfs.put(&orphan_oid, orphan).await.unwrap();
    let live = Bytes::from_static(b"LFS content still reachable from main");
    let live_oid: [u8; 32] = Sha256::digest(&live).into();
    lfs.put(&live_oid, live.clone()).await.unwrap();
    let live_pointer = crab_git::LfsPointer {
        oid: live_oid,
        size: live.len() as u64,
        extensions: Vec::new(),
    }
    .serialize();

    let scratch = tempfile::tempdir().unwrap();
    let input = scratch.path().join("native.bin");
    std::fs::write(&input, b"managed native Xet content".repeat(16_384)).unwrap();
    let stages = scratch.path().join("stage");
    std::fs::create_dir(&stages).unwrap();
    let (native, catalog) = xet::stage_native_file(layout, &input, &stages).await;
    let objects: Vec<_> = catalog
        .xorbs()
        .iter()
        .map(|(hash, entry)| (layout.xorb_path(hash), entry.encoded_size()))
        .chain(
            catalog
                .shards()
                .iter()
                .map(|(hash, entry)| (layout.shard_path(hash), entry.encoded_size())),
        )
        .collect();
    let expected_xet_count = objects.len() as i64;
    let expected_xet_bytes = objects.iter().map(|(_, size)| *size).sum::<u64>() as i64;
    billing
        .reserve_objects(&repository, objects.clone())
        .await
        .unwrap();
    let history = git::history_with_entries(&[
        ("a.lfs", 0o100644, &pointer),
        ("b.lfs", 0o100644, &pointer),
        ("native.bin", 0o100644, &native),
    ]);
    let old = xet::publish_history(layout, "refs/heads/main", history, catalog.clone()).await;
    let cancel = CancellationToken::new();
    let limits = CapsuleReadLimits {
        max_capsule_bytes: crate::integrity::MAX_CONTROL_BYTES,
        max_frontier_bytes: crate::integrity::MAX_CONTROL_BYTES,
    };
    let original = open_view(layout, limits).await.unwrap();
    let original_source = original.capsule_run_pointers().first().unwrap();
    crab_metadata::capsule_protocol::retain_capsule_sources(
        layout,
        "refs/heads/main",
        original.root().root().generation(),
        std::slice::from_ref(original_source),
    )
    .await
    .unwrap();
    let capture_head =
        layout.capsule_source_head_path(blake3::hash(b"refs/heads/main").to_hex().as_ref());
    let checkpoint = async |label: &'static str| {
        let view = open_view(layout, limits).await.unwrap();
        let outcome = crab_remote::checkpoint::publish_capsule_checkpoint_from_view(
            layout,
            &view,
            1,
            crate::integrity::MAX_CONTROL_BYTES,
            &cancel,
        )
        .await
        .unwrap_or_else(|error| panic!("{label} checkpoint: {error:?}"));
        assert!(outcome.published);
    };
    checkpoint("initial").await;
    let reference = "refs/heads/main";
    let replacement = git::history_with_entries(&[("live.lfs", 0o100644, &live_pointer)]);
    let new = replacement.oids[0].clone();
    let base = load_root(layout).await.unwrap();
    let transaction = CapsuleTransaction::new(
        base.record().digest(),
        vec![CapsuleRefEdit::new(
            reference,
            Some(old.clone()),
            Some(new.clone()),
            None,
        )],
    )
    .unwrap();
    let visibility = CapsuleVisibilityDelta::new(std::collections::BTreeMap::from([(
        reference.to_owned(),
        GitVisibilityEdit::from_replacement_objects(Some(old.clone()), new, replacement.object_ids),
    )]))
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        vec![replacement.pack],
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            visibility.encode().unwrap(),
        )],
    )
    .unwrap();
    crab_write::capsule_protocol::publish(layout, base, &transaction, capsule)
        .await
        .unwrap();
    if replace_catalog {
        // Only live.lfs remains visible. An ordinary checkpoint reuses
        // the catalog even after replacing the entire branch history.
        let current = open_view(layout, limits).await.unwrap();
        let publication =
            crab_remote::checkpoint::publish_capsule_checkpoint_with_catalog_from_view(
                layout,
                &current,
                crab_metadata::capsule_protocol::PointerCatalog::new(),
                crate::integrity::MAX_CONTROL_BYTES,
                &cancel,
            )
            .await
            .unwrap();
        assert!(publication.published);
    } else {
        checkpoint("replacement").await;
    }
    let view = open_view(layout, limits).await.unwrap();
    assert_ne!(view.refs()["refs/heads/main"], old);
    let history = load_history_chain(
        layout,
        view.root().root().history().unwrap(),
        MAX_HISTORY_CHAIN_SEGMENTS,
        MAX_HISTORY_CHAIN_BYTES,
    )
    .await
    .unwrap();
    assert!(
        history
            .iter()
            .any(|segment| segment.refs().get("refs/heads/main") == Some(&old))
    );
    assert!(history.len() >= 2);

    let baseline = || {
        sqlx_core::query_as::query_as::<_, (Uuid, i32, bool)>(
            "SELECT id, next_source, completed_at IS NOT NULL
           FROM crab_billing_payload_baselines WHERE repository = $1",
        )
        .bind(id)
        .fetch_one(&billing.pool)
    };
    lfs.delete(&oid).await.unwrap();
    assert!(matches!(
        billing
            .capture_retained_payloads(&h.server, &repository, &cancel)
            .await,
        Err(super::Error::PayloadRead(crab_read::ReadError::Lfs(
            crab_lfs::LfsError::ObjectMissing { .. }
        )))
    ));
    let (capture, cursor, done) = baseline().await.unwrap();
    assert_eq!((cursor, done), (2, false));
    lfs.put(&oid, body.clone()).await.unwrap();
    billing
        .capture_retained_payloads(&h.server, &repository, &cancel)
        .await
        .unwrap();
    assert_eq!(
        baseline().await.unwrap(),
        (capture, (history.len() + 1) as i32, true)
    );
    let usage: Vec<(String, i64, i64)> = sqlx_core::query_as::query_as(
        "SELECT family, count(*), sum(payload_bytes)::bigint
           FROM crab_billing_payload_objects WHERE baseline = $1 GROUP BY family ORDER BY family",
    )
    .bind(capture)
    .fetch_all(&billing.pool)
    .await
    .unwrap();
    let [git, lfs, xet] = usage.as_slice() else {
        panic!("expected Git, Xet, and LFS physical payloads: {usage:?}");
    };
    assert_eq!(git.0, "git");
    assert!(git.1 > 0 && git.2 > 0);
    assert_eq!(lfs, &("lfs".into(), 2, (body.len() + live.len()) as i64));
    assert_eq!(xet, &("xet".into(), expected_xet_count, expected_xet_bytes));
    let key: String = query_scalar(
        "SELECT object_key FROM crab_billing_payload_objects WHERE baseline = $1 AND family = 'lfs' AND payload_bytes=$2",
    ).bind(capture).bind(body.len() as i64).fetch_one(&billing.pool).await.unwrap();
    assert_eq!(
        key,
        crab_lfs::LfsObjectStore::object_path_for_prefix(layout.repo_prefix(), &oid).to_string()
    );

    billing
        .capture_retained_payloads(&h.server, &repository, &cancel)
        .await
        .unwrap();
    billing
        .protect_lfs_uploads(
            &repository,
            &[(oid, body.len() as u64), (live_oid, live.len() as u64)],
        )
        .await
        .unwrap();
    query("UPDATE crab_billing_lfs_upload_protection SET protected_at=statement_timestamp()-interval '2 days'
           WHERE repository=$1")
        .bind(id).execute(&billing.pool).await.unwrap();
    billing
        .expire_aged_lfs_fixture(&h.server, &repository, &cancel)
        .await
        .unwrap();
    let claim_count: i64 =
        query_scalar("SELECT count(*) FROM crab_billing_lfs_upload_protection WHERE repository=$1")
            .bind(id)
            .fetch_one(&billing.pool)
            .await
            .unwrap();
    assert_eq!(claim_count, 0);
    let retained = crab_lfs::LfsObjectStore::new(layout.store().clone(), layout.repo_prefix());
    assert_eq!(retained.get(&oid).await.unwrap(), body);
    assert_eq!(retained.get(&live_oid).await.unwrap(), live);
    use tower::ServiceExt as _;
    let private = crate::server::management::router(h.server.clone(), axum::Router::new());
    let path = format!("/internal/repositories/{id}/history-retirement");
    let before = load_root(layout).await.unwrap();
    let body_json = serde_json::json!({"expected_root": before.record().digest(), "keep_last": 1});
    for _ in 0..2 {
        let response = private
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(&path)
                    .header("content-type", "application/json")
                    .body(Body::from(body_json.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }
    assert_eq!(
        h.http
            .get(format!("{}{path}", h.origin))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    let (fence_id, expires, fenced_digest, retired_digest, released_digest): (
        String,
        i64,
        String,
        String,
        String,
    ) = sqlx_core::query_as::query_as(
        "SELECT fence_id, expires_at, entered_digest, retired_digest, released_digest
         FROM crab_billing_history_retirements WHERE repository = $1",
    )
    .bind(id)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    let observer = super::root_transitions::observer(&h.server, &repository)
        .unwrap()
        .unwrap();
    // Interrupt the queued operation after the first committed CAS. The
    // worker must use the saved plan to finish the exact remaining steps.
    let fence = crab_metadata::capsule_protocol::GcFence::new(&fence_id, expires as u64).unwrap();
    let fenced = crab_write::capsule_protocol::begin_gc_observed(
        layout,
        before,
        fence,
        Some(observer.as_ref()),
    )
    .await
    .unwrap();
    assert_eq!(fenced.record().digest(), fenced_digest);
    let writer = crab_coordination::GcFenceLease::acquire_writer(
        layout.store().inner(),
        layout.repo_prefix(),
        crab_coordination::DEFAULT_GC_FENCE_TTL,
    )
    .await
    .unwrap();

    let interval = || {
        sqlx_core::query_as::query_as::<_, (i64, Option<i64>)>(
            "SELECT opened_sequence, closed_sequence FROM crab_billing_payload_intervals
             WHERE baseline = $1 AND object_key = $2",
        )
        .bind(capture)
        .bind(&key)
        .fetch_one(&billing.pool)
    };
    assert_eq!(interval().await.unwrap(), (0, None));
    for _ in 0..2 {
        billing
            .capture_retained_payloads(&h.server, &repository, &cancel)
            .await
            .unwrap();
        let steps: Vec<(i64, String, bool)> = sqlx_core::query_as::query_as(
            "SELECT step, after_digest, applied FROM crab_billing_payload_steps
             WHERE baseline = $1 AND source = 'root' ORDER BY step",
        )
        .bind(capture)
        .fetch_all(&billing.pool)
        .await
        .unwrap();
        assert_eq!(
            steps,
            [
                (1, fenced_digest.clone(), true),
                (2, retired_digest.clone(), true),
                (3, released_digest.clone(), true),
            ]
        );
        assert_eq!(interval().await.unwrap(), (0, Some(2)));
    }
    let retained_sources = || async {
        crab_metadata::capsule_protocol::load_retained_capsule_sources(
            layout,
            std::slice::from_ref(&capture_head),
        )
        .await
        .unwrap()
    };
    let source_path = layout.capsule_path(original_source.hash());
    assert!(retained_sources().await.paths().contains(&source_path));
    writer.release().await.unwrap();
    billing
        .capture_retained_payloads(&h.server, &repository, &cancel)
        .await
        .unwrap();
    assert!(!retained_sources().await.paths().contains(&source_path));
    layout.store().head(&source_path).await.unwrap();
    let status = private
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri(&path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status.status(), StatusCode::OK);
    let result: serde_json::Value =
        serde_json::from_slice(&status.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(result["latest"]["state"], "applied");
    assert_eq!(result["latest"]["captures_pruned"], true);
    assert_eq!(result["root"], released_digest);
    // Retiring the final reference changes billing eligibility before any
    // provider reclamation. Ref visibility survives the entire fence cycle.
    assert_eq!(view.refs(), open_view(layout, limits).await.unwrap().refs());
    let retained_lfs = crab_lfs::LfsObjectStore::new(layout.store().clone(), layout.repo_prefix());
    assert_eq!(retained_lfs.get(&oid).await.unwrap(), body);

    // Move only the observation date in this historical fixture. The custody
    // and interval evidence still comes from the real native captures above.
    billing.capture_assets(&h.server).await.unwrap();
    let asset: Uuid =
        query_scalar("SELECT id FROM crab_billing_asset_baselines WHERE repository=$1")
            .bind(id)
            .fetch_one(&billing.pool)
            .await
            .unwrap();
    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let prior =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    query("UPDATE crab_billing_accounts SET payment_ready=true, activated_at=$2 WHERE organization=$1")
        .bind(organization).bind(prior.start).execute(&billing.pool).await.unwrap();
    billing.seed_service(organization).await;
    query("UPDATE crab_billing_payload_baselines SET completed_at=to_timestamp($2) WHERE id=$1")
        .bind(capture)
        .bind(prior.start)
        .execute(&billing.pool)
        .await
        .unwrap();
    query("UPDATE crab_billing_asset_baselines SET completed_at=to_timestamp($2) WHERE id=$1")
        .bind(asset)
        .bind(prior.start)
        .execute(&billing.pool)
        .await
        .unwrap();
    let audit = serde_json::json!({
        "period_start":prior.start, "audit_digest":"a".repeat(64),
        "scopes":[{
            "repository":id, "ownership_epoch":repository.ownership_epoch,
            "placement_generation":repository.identity.placement_generation(),
            "payload_baseline":capture, "asset_baseline":asset,
            "payload_step":3, "payload_digest":released_digest,
            "asset_sequence":0, "asset_digest":null, "asset_clocks":[], "retirement":null
        }]
    });
    let endpoint = format!("/internal/organizations/{organization}/billing/storage-coverage");
    let response = private
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(endpoint)
                .header("content-type", "application/json")
                .body(Body::from(audit.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let reply = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(status, StatusCode::OK, "{reply:?}");
    billing.certify_storage_period().await.unwrap();
    assert!(
        billing
            .storage_coverage(organization, prior.start)
            .await
            .unwrap()
            .unwrap()
            .certified
    );
    let encoded: i64 = query_scalar("SELECT SUM(encoded_bytes)::bigint FROM crab_billing_payload_objects WHERE baseline=$1 AND capture_sequence=0")
        .bind(capture).fetch_one(&billing.pool).await.unwrap();
    let retained: String = query_scalar("SELECT quantity::text FROM crab_billing_period_sources WHERE organization=$1 AND period_start=$2 AND source='retention'")
        .bind(organization).bind(prior.start).fetch_one(&billing.pool).await.unwrap();
    assert_eq!(
        retained,
        (i128::from(encoded) * i128::from(prior.end - prior.start)).to_string()
    );
    let token = h.write(reqwest::Method::POST, "/api/git-token", &owner, serde_json::json!({
        "owner": repository.config.owner, "repository": repository.config.name, "access": "write",
    })).await.error_for_status().unwrap().json::<serde_json::Value>().await.unwrap();
    let xet_keys = objects
        .iter()
        .map(|(path, _)| path.to_string())
        .collect::<Vec<_>>();
    let claims = |repo: Uuid| {
        query_scalar::<_, i64>(
        "SELECT count(*) FROM crab_billing_storage_claims WHERE repository=$1 AND object_key=ANY($2)"
    ).bind(repo).bind(&xet_keys).fetch_one(&billing.pool)
    };
    assert_eq!(claims(id).await.unwrap(), expected_xet_count);
    let sibling = if replace_catalog {
        let created: serde_json::Value = h.write(
            reqwest::Method::POST,
            &format!("/api/organizations/{organization}/repositories/creation"),
            &owner,
            serde_json::json!({"request_id": Uuid::now_v7(), "name": "shared-xet", "description": "", "visibility": "private"}),
        ).await.error_for_status().unwrap().json().await.unwrap();
        let other = h
            .server
            .repositories
            .by_id(serde_json::from_value(created["id"].clone()).unwrap())
            .unwrap();
        let balance = billing
            .storage_limit(organization)
            .await
            .unwrap()
            .reserved_bytes;
        billing.reserve_objects(&other, objects).await.unwrap();
        assert_eq!(
            billing
                .storage_limit(organization)
                .await
                .unwrap()
                .reserved_bytes,
            balance
        );
        let commit = xet::publish_history(
            &other.layout,
            "refs/heads/main",
            git::history_with_entries(&[("native.bin", 0o100644, &native)]),
            catalog,
        )
        .await;
        billing
            .capture_retained_payloads(&h.server, &other, &cancel)
            .await
            .unwrap();
        Some((other, commit, balance))
    } else {
        None
    };
    let legacy = retained_lfs.head(&oid).await.unwrap();
    let reserved = || {
        query_scalar::<_,bool>("SELECT EXISTS (SELECT 1 FROM crab_billing_storage_claims WHERE repository=$1 AND object_key=$2)")
        .bind(id).bind(&key).fetch_one(&billing.pool)
    };
    assert!(reserved().await.unwrap());
    let negotiated: serde_json::Value = h.http.post(format!("{}/git/{}/{}.git/info/lfs/objects/batch",
        h.origin, repository.config.owner, repository.config.name,
    )).basic_auth("crab", token["token"].as_str()).json(&serde_json::json!({
        "operation":"upload", "objects":[{"oid":crab_git::lfs_pointer::hex_encode(&oid),"size":body.len()}]
    })).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert!(negotiated["objects"][0].get("actions").is_none());
    assert!(negotiated["objects"][0].get("error").is_none());
    query("UPDATE crab_billing_history_retirements SET captures_pruned_at=clock_timestamp()-interval '2 days'
           WHERE repository=$1 AND state='applied'")
        .bind(id).execute(&billing.pool).await.unwrap();
    assert!(
        billing
            .queue_history_sweep(&h.server, &repository, &cancel)
            .await
            .unwrap()
    );
    billing
        .resume_aged_history_sweep_fixture(&h.server, &repository, &cancel)
        .await
        .unwrap();
    assert_eq!(retained_lfs.get(&oid).await.unwrap(), body);
    if let Some((other, commit, balance)) = sibling {
        assert_eq!(claims(id).await.unwrap(), 0);
        assert_eq!(claims(other.id).await.unwrap(), expected_xet_count);
        assert_eq!(
            billing
                .storage_limit(organization)
                .await
                .unwrap()
                .reserved_bytes,
            balance
        );
        let bytes = h
            .http
            .get(format!(
                "{}/api/repos/{}/{}/crab-content?rev={commit}&path_hex={}",
                h.origin,
                other.config.owner,
                other.config.name,
                crate::api::encode_hex(b"native.bin")
            ))
            .header(reqwest::header::COOKIE, &owner)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(bytes.as_ref(), std::fs::read(&input).unwrap().as_slice());
    } else {
        assert_eq!(claims(id).await.unwrap(), expected_xet_count);
    }
    billing
        .capture_retained_payloads(&h.server, &repository, &cancel)
        .await
        .unwrap();

    let unprotected = query("UPDATE crab_billing_lfs_upload_protection SET protected_at=clock_timestamp()-interval '2 days'
                             WHERE repository=$1 AND object_key=$2")
        .bind(id).bind(&key).execute(&billing.pool).await.unwrap();
    assert_eq!(unprotected.rows_affected(), 1);
    query("UPDATE crab_billing_history_retirements SET reclaim_retry_at='-infinity' WHERE repository=$1")
        .bind(id).execute(&billing.pool).await.unwrap();
    assert!(
        billing
            .queue_history_sweep(&h.server, &repository, &cancel)
            .await
            .unwrap()
    );
    // A real foreign-key refusal rolls back the capacity transaction after
    // provider deletion. The next worker cannot see the key by listing.
    query(
        "CREATE TABLE block_capacity_release (
               organization uuid, object_key text, repository uuid, placement_generation bigint,
               FOREIGN KEY (organization,object_key,repository,placement_generation)
               REFERENCES crab_billing_storage_claims)",
    )
    .execute(&billing.pool)
    .await
    .unwrap();
    let blocked = query(
        "INSERT INTO block_capacity_release
                         SELECT organization,object_key,repository,placement_generation
                         FROM crab_billing_storage_claims WHERE repository=$1 AND object_key=$2",
    )
    .bind(id)
    .bind(&key)
    .execute(&billing.pool)
    .await
    .unwrap();
    assert_eq!(blocked.rows_affected(), 1);
    let before_release = billing
        .storage_limit(organization)
        .await
        .unwrap()
        .reserved_bytes;
    let interrupted = billing
        .resume_aged_history_sweep_fixture(&h.server, &repository, &cancel)
        .await;
    query("DROP TABLE block_capacity_release")
        .execute(&billing.pool)
        .await
        .unwrap();
    assert!(interrupted.is_err());
    assert!(reserved().await.unwrap());
    assert_eq!(
        billing
            .storage_limit(organization)
            .await
            .unwrap()
            .reserved_bytes,
        before_release
    );
    assert!(matches!(
        retained_lfs.get(&oid).await,
        Err(crab_lfs::LfsError::ObjectMissing { .. })
    ));
    assert_eq!(retained_lfs.get(&live_oid).await.unwrap(), live);
    assert!(retained_lfs.get(&orphan_oid).await.is_ok());
    assert!(matches!(
        super::history_retirement::require_idle(&h.server, id).await,
        Err(crate::app::Error::Conflict)
    ));
    let replacement = super::Billing::open(&restoration::billing_config(), billing.cells.clone())
        .await
        .unwrap();
    for _ in 0..2 {
        replacement
            .resume_history_sweep(&h.server, &repository, &cancel)
            .await
            .unwrap();
        assert_eq!(
            replacement
                .storage_limit(organization)
                .await
                .unwrap()
                .reserved_bytes,
            before_release - body.len() as i64
        );
    }
    replacement.pool.close().await;
    super::history_retirement::require_idle(&h.server, id)
        .await
        .unwrap();
    assert!(!reserved().await.unwrap());
    if versioned {
        let recovery = s3_clock::versioned_get(
            layout.store(),
            &retained_lfs.object_path_for(&oid),
            legacy.version.as_deref().unwrap(),
        )
        .await;
        assert_eq!(recovery.bytes().await.unwrap(), body);
    }
    billing
        .capture_retained_payloads(&h.server, &repository, &cancel)
        .await
        .unwrap();
    let after: String = query_scalar("SELECT quantity::text FROM crab_billing_period_sources WHERE organization=$1 AND period_start=$2 AND source='retention'")
        .bind(organization).bind(prior.start).fetch_one(&billing.pool).await.unwrap();
    assert_eq!(retained, after);
    drop(repository);
    h.close().await;
}

async fn submit_storage_audit(
    harness: &crate::tests::http::Harness,
    payer: Uuid,
    manifest: &serde_json::Value,
) -> StatusCode {
    use tower::ServiceExt as _;

    crate::server::management::router(harness.server.clone(), axum::Router::new())
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(format!(
                    "/internal/organizations/{payer}/billing/storage-coverage"
                ))
                .header("content-type", "application/json")
                .body(Body::from(manifest.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

async fn issue_team_invoice(
    harness: &crate::tests::http::Harness,
    organization: Uuid,
    actor: Uuid,
    customer: &str,
    method: &str,
) -> (Period, String) {
    let billing = harness.server.billing.as_ref().unwrap();
    let card: Id = billing
        .stripe
        .post(
            &format!("payment_methods/{method}/attach"),
            None,
            &[("customer", customer)],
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

    // Both workers certify this audited empty service window.
    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let previous =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    query(
        "INSERT INTO crab_billing_accounts (organization, authorizing_actor, setup_attempt,
           created_at, plan_revision, stripe_customer, payment_ready, activated_at)
         VALUES ($1, $2, $3, $4, 1, $5, true, $4)",
    )
    .bind(organization)
    .bind(actor)
    .bind(Uuid::now_v7())
    .bind(previous.start)
    .bind(customer)
    .execute(&billing.pool)
    .await
    .unwrap();
    billing.seed_service(organization).await;
    certify_empty_storage(harness, organization, previous).await;
    billing
        .approve_delivery_coverage(
            organization,
            Approval {
                period_start: previous.start,
                audit_digest: "a".repeat(64),
            },
        )
        .await
        .unwrap();
    billing.certify_delivery_period().await.unwrap();
    billing.seal_ready_period().await.unwrap();
    billing.collect_next().await.unwrap();
    let invoice: String =
        query_scalar("SELECT stripe_invoice FROM crab_billing_periods WHERE organization = $1")
            .bind(organization)
            .fetch_one(&billing.pool)
            .await
            .unwrap();
    (previous, invoice)
}

async fn certify_empty_storage(
    harness: &crate::tests::http::Harness,
    organization: Uuid,
    period: Period,
) {
    let billing = harness.server.billing.as_ref().unwrap();
    let approval = serde_json::from_value(serde_json::json!({
        "period_start": period.start, "audit_digest":"a".repeat(64), "scopes":[],
    }))
    .unwrap();
    billing
        .approve_storage_coverage(&harness.server, organization, approval)
        .await
        .unwrap();
    billing.certify_storage_period().await.unwrap();
    assert!(
        billing
            .storage_coverage(organization, period.start)
            .await
            .unwrap()
            .unwrap()
            .certified
    );
}

async fn certify_storage_fixture(billing: &super::Billing, payer: Uuid, period: Period) {
    let mut scopes = Vec::new();
    for (namespace, payload) in [
        ("fixture/shared", true),
        ("fixture/shared", true),
        ("fixture/other", false),
    ] {
        let repo = Uuid::now_v7();
        let p = Uuid::now_v7();
        let a = Uuid::now_v7();
        let digest = "b".repeat(64);
        let asset_receipt = "c".repeat(64);
        let asset_tip = if payload { 0_i64 } else { 1 };
        query("INSERT INTO crab_billing_payload_baselines
                  (id,repository,organization,ownership_epoch,placement_generation,provider_namespace,prefix,
                   root_digest,view_digest,completed_at,source_sequence,root_record,frontier_digest,projected_sequence,projected_step,projected_root_digest)
               VALUES ($1,$2,$3,1,1,$4,'fixture',$5,$5,to_timestamp($6),0,decode('aa','hex'),$5,0,0,$5)")
            .bind(p).bind(repo).bind(payer).bind(namespace).bind(&digest).bind(period.start)
            .execute(&billing.pool).await.unwrap();
        query("INSERT INTO crab_billing_asset_baselines
                  (id,repository,organization,ownership_epoch,placement_generation,provider_namespace,prefix,head_sequence,completed_at)
               VALUES ($1,$2,$3,1,1,$4,'fixture',0,to_timestamp($5))")
            .bind(a).bind(repo).bind(payer).bind(namespace).bind(period.start).execute(&billing.pool).await.unwrap();
        query("INSERT INTO crab_billing_asset_projections (baseline,sequence,digest) VALUES ($1,$2,$3)")
            .bind(a).bind(asset_tip).bind((!payload).then_some(asset_receipt.as_str())).execute(&billing.pool).await.unwrap();
        let encoded = (1250 * GIB) as i64;
        if payload {
            query("INSERT INTO crab_billing_payload_objects
                      (baseline,capture_sequence,object_key,family,payload_bytes,encoded_bytes,provider_etag,provider_last_modified_ms)
                   VALUES ($1,0,'fixture/object','xet',$2,$2,'immutable',17)")
                .bind(p).bind(encoded).execute(&billing.pool).await.unwrap();
            query(
                "INSERT INTO crab_billing_payload_intervals (baseline,object_key,opened_sequence)
                   VALUES ($1,'fixture/object',0)",
            )
            .bind(p)
            .execute(&billing.pool)
            .await
            .unwrap();
        } else {
            query("INSERT INTO crab_billing_asset_projected_objects
                      (baseline,object_key,sha256,encoded_bytes,provider_etag,provider_last_modified_ms)
                   VALUES ($1,'fixture/object',repeat('d',64),$2,'immutable',17)")
                .bind(a).bind(encoded).execute(&billing.pool).await.unwrap();
            query(
                "INSERT INTO crab_billing_asset_receipts (repository,sequence,digest,receipt)
                   VALUES ($1,1,$2,jsonb_build_object('recorded_at_ms',$3::bigint))",
            )
            .bind(repo)
            .bind(&asset_receipt)
            .bind(period.start * 1000 + 1000)
            .execute(&billing.pool)
            .await
            .unwrap();
            query("INSERT INTO crab_billing_asset_intervals (baseline,reference,object_key,opened_sequence)
                   VALUES ($1,'first','fixture/object',0), ($1,'second','fixture/object',1)")
                .bind(a).execute(&billing.pool).await.unwrap();
        }
        let clocks = if payload {
            vec![]
        } else {
            vec![serde_json::json!({
                "sequence":1,"receipt_digest":asset_receipt,"committed_at_ms":period.start*1000+2000,
            })]
        };
        scopes.push(serde_json::json!({
            "repository":repo,"ownership_epoch":1,"placement_generation":1,
            "payload_baseline":p,"asset_baseline":a,"payload_step":0,"payload_digest":digest,
            "asset_sequence":asset_tip,"asset_digest":(!payload).then_some(asset_receipt),
            "asset_clocks":clocks,"retirement":null,
        }));
    }
    let audit = "a".repeat(64);
    let manifest =
        serde_json::json!({"period_start":period.start,"audit_digest":audit,"scopes":scopes});
    billing
        .save_storage_approval(payer, period, &audit, &manifest.to_string())
        .await
        .unwrap();
    billing.certify_storage_period().await.unwrap();
    let result: String = query_scalar("SELECT quantity::text FROM crab_billing_period_sources WHERE organization=$1 AND period_start=$2 AND source='retention'")
        .bind(payer).bind(period.start).fetch_one(&billing.pool).await.unwrap();
    assert_eq!(
        result,
        (2500 * GIB * i128::from(period.end - period.start)).to_string()
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn stripe_test_checkout_shadow_delivery_and_settled_invoice() {
    let root = PathBuf::from(std::env::var_os("CRAB_BILLING_TEST_SECRETS").unwrap());
    let harness = crate::tests::http::Harness::with_billing(BillingConfig {
        database_url_file: root.join("database-url"),
        stripe_key_file: root.join("stripe-key"),
        stripe_webhook_secret_file: root.join("webhook-secret"),
        stripe_account: std::env::var("CRAB_BILLING_TEST_ACCOUNT").unwrap(),
        public_url: "http://localhost:8788".parse().unwrap(),
    })
    .await;
    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = crate::tests::http::organizations::bootstrap(&harness).await;
    let owner = harness.login().await;
    let checkout = billing.setup(organization, actor).await.unwrap();
    assert_eq!(
        url::Url::parse(&checkout).unwrap().host_str(),
        Some("checkout.stripe.com")
    );
    assert_eq!(billing.setup(organization, actor).await.unwrap(), checkout);
    let account = billing
        .cells
        .query::<crate::cells::billing::checkout::ByPayer>(
            crate::cells::Address::Billing,
            None,
            organization,
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let customer = account.customer.unwrap();
    let session = account.session.unwrap();
    let second_organization = Uuid::now_v7();
    let second_checkout = billing.setup(second_organization, actor).await.unwrap();
    assert_ne!(checkout, second_checkout);
    let second_account = billing.account(second_organization).await.unwrap().unwrap();
    assert_ne!(
        second_account.stripe_customer.as_deref(),
        Some(customer.as_str())
    );
    assert!(billing.require_writable(organization).await.unwrap());
    let expired: super::stripe::Session = billing
        .stripe
        .post(&format!("checkout/sessions/{session}/expire"), None, &[])
        .await
        .unwrap();
    assert_eq!(expired.status, "expired");
    assert_ne!(billing.setup(organization, actor).await.unwrap(), checkout);

    // The Stripe sandbox's reusable test card supplies the off-session method.
    // Backdate service to exercise both source certifications for a past month.
    let payment: Id = billing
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
            &[("invoice_settings[default_payment_method]", &payment.id)],
        )
        .await
        .unwrap();

    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let previous = Period::at(
        OffsetDateTime::from_unix_timestamp(current.start).unwrap() - Duration::seconds(1),
    )
    .unwrap();
    query("UPDATE crab_billing_accounts SET payment_ready = true, activated_at = $2 WHERE organization = $1")
        .bind(organization).bind(previous.start).execute(&billing.pool).await.unwrap();
    billing.seed_service(organization).await;
    let target = Delivery {
        organization,
        repository: Uuid::now_v7(),
        ownership_epoch: 1,
        placement_generation: 1,
        repository_name: "billing-fixture".into(),
    };
    billing
        .observe_native_storage(
            &target,
            1,
            &super::storage::NativeStorage {
                state_digest: "b".repeat(64),
                observed_at: now(),
                git_bytes: 100,
                xet_bytes: 1024,
                lfs_bytes: GIB as u64,
            },
        )
        .await
        .unwrap();
    let repository_id = target.repository;
    assert_git_activation_is_captured(billing, &target).await;
    let preparing = billing
        .observe(
            Delivery {
                repository_name: target.repository_name.clone(),
                ..target
            },
            Surface::Browser,
            (StatusCode::ACCEPTED, "Preparing archive").into_response(),
        )
        .await;
    assert_eq!(preparing.status(), StatusCode::ACCEPTED);
    assert_eq!(
        preparing.into_body().collect().await.unwrap().to_bytes(),
        "Preparing archive"
    );
    let gate = Arc::new(tokio::sync::Notify::new());
    let blocked = Arc::clone(&gate);
    let source = stream::once(async { Ok::<_, std::io::Error>(Bytes::from(vec![7; 4096])) }).chain(
        stream::once(async move {
            blocked.notified().await;
            Ok(Bytes::new())
        }),
    );
    let response = billing
        .observe(
            target,
            Surface::Browser,
            Response::new(Body::from_stream(source)),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let drain =
        tokio::spawn(async move { response.into_body().collect().await.unwrap().to_bytes() });
    tokio::time::timeout(std::time::Duration::from_secs(12), async {
        loop {
            let checkpoint: i64 = query_scalar(
                "SELECT confirmed_bytes FROM crab_billing_deliveries WHERE organization = $1 AND NOT terminal",
            ).bind(organization).fetch_one(&billing.pool).await.unwrap();
            if checkpoint == 4096 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }).await.unwrap();
    gate.notify_one();
    assert_eq!(drain.await.unwrap().len(), 4096);
    let counted: (i64, i64) = sqlx_core::query_as::query_as(
        "SELECT count(*), SUM(confirmed_bytes)::bigint FROM crab_billing_deliveries
         WHERE organization = $1 AND terminal",
    )
    .bind(organization)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    assert_eq!(counted, (1, 4096));
    let breakdown = billing
        .repository_usage(organization, current, None)
        .await
        .unwrap();
    assert_eq!(breakdown.len(), 1);
    assert_eq!(breakdown[0].repository, repository_id);
    assert_eq!(breakdown[0].downloaded_gib.as_deref(), Some("0.000"));
    assert_eq!(breakdown[0].native_lfs_gib.as_deref(), Some("1.000"));
    assert!(
        billing
            .repository_usage(Uuid::now_v7(), current, None)
            .await
            .unwrap()
            .is_empty()
    );

    let owner_billing = || async {
        let response = harness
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
            .unwrap();
        assert_eq!(
            response.headers()[axum::http::header::CACHE_CONTROL],
            "private, no-store"
        );
        response.json::<serde_json::Value>().await.unwrap()
    };
    assert_eq!(
        owner_billing().await["pending_period"],
        serde_json::json!({
            "period_start": previous.start,
            "period_end": previous.end,
            "status": "verifying_usage"
        })
    );
    certify_storage_fixture(billing, organization, previous).await;
    let prior_attempt = Uuid::now_v7();
    query(
        "INSERT INTO crab_billing_deliveries
            (attempt, organization, repository, ownership_epoch, period_start, confirmed_bytes, terminal, admitted_at,
             placement_generation, meter_revision, surface, export)
         VALUES ($1, $2, $3, 1, $4, $5, false, $4, 1, $6, 'browser', false),
                ($7, $2, $3, 1, $4, $5, true, $4, 1, $6, 'catalog_s3', true)",
    )
    .bind(prior_attempt)
    .bind(organization)
    .bind(repository_id)
    .bind(previous.start)
    .bind(3000 * GIB as i64)
    .bind(METER_REVISION)
    .bind(Uuid::now_v7())
    .execute(&billing.pool)
    .await
    .unwrap();

    billing.seal_ready_period().await.unwrap();
    assert!(
        billing
            .invoice_history(organization, None, 5)
            .await
            .unwrap()
            .is_empty()
    );
    use tower::ServiceExt as _;
    let private = crate::server::management::router(harness.server.clone(), axum::Router::new());
    let path = format!("/internal/organizations/{organization}/billing/delivery-coverage");
    for (audit_digest, expected) in [
        ("b", StatusCode::OK),
        ("b", StatusCode::OK),
        ("c", StatusCode::CONFLICT),
    ] {
        let input = serde_json::json!({"period_start": previous.start, "audit_digest": audit_digest.repeat(64)});
        let response = private
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(&path)
                    .header("content-type", "application/json")
                    .body(Body::from(input.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    let status = || billing.delivery_coverage(organization, previous.start);
    billing.certify_delivery_period().await.unwrap();
    assert!(!status().await.unwrap().unwrap().certified);
    query("UPDATE crab_billing_deliveries SET terminal = true WHERE attempt = $1")
        .bind(prior_attempt)
        .execute(&billing.pool)
        .await
        .unwrap();
    billing.certify_delivery_period().await.unwrap();
    assert!(status().await.unwrap().unwrap().certified);
    let status_path = format!("{path}/{}", previous.start);
    let response = private
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri(&status_path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let reported: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(reported["certified"], true);
    assert_eq!(reported["period_start"], previous.start);
    assert!(
        !harness
            .http
            .get(format!("{}{status_path}", harness.origin))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let evidence = || {
        sqlx_core::query_as::query_as::<_, (String, String)>(
            "SELECT quantity::text, evidence_digest FROM crab_billing_period_sources
         WHERE organization = $1 AND period_start = $2 AND source = 'delivery'",
        )
        .bind(organization)
        .bind(previous.start)
        .fetch_one(&billing.pool)
    };
    let recorded = evidence().await.unwrap();
    assert_eq!(recorded.0, (3000 * GIB).to_string());
    assert_ne!(recorded.1, "b".repeat(64));
    billing.certify_delivery_period().await.unwrap();
    assert_eq!(evidence().await.unwrap(), recorded);
    assert!(
        query("UPDATE crab_billing_deliveries SET confirmed_bytes = 0 WHERE attempt = $1")
            .bind(prior_attempt)
            .execute(&billing.pool)
            .await
            .is_err()
    );
    assert!(
        query(
            "INSERT INTO crab_billing_deliveries
        (attempt, organization, repository, ownership_epoch, period_start, admitted_at, terminal)
        VALUES ($1,$2,$3,1,$4,$4,true)"
        )
        .bind(Uuid::now_v7())
        .bind(organization)
        .bind(repository_id)
        .bind(previous.start)
        .execute(&billing.pool)
        .await
        .is_err()
    );
    billing.seal_ready_period().await.unwrap();
    let collection = "/internal/billing/collection";
    assert_eq!(
        harness
            .write(
                reqwest::Method::PUT,
                collection,
                &owner,
                serde_json::json!({"paused": true}),
            )
            .await
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert!(!billing.collection_paused().await.unwrap());
    let change_collection = |paused| {
        private.clone().oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri(collection)
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({"paused": paused}).to_string(),
                ))
                .unwrap(),
        )
    };
    assert_eq!(
        change_collection(true).await.unwrap().status(),
        StatusCode::OK
    );
    let status = private
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri(collection)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status.status(), StatusCode::OK);
    let state: serde_json::Value =
        serde_json::from_slice(&status.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(state["paused"], true);
    let paused = owner_billing().await;
    assert_eq!(paused["collection_paused"], true);
    assert_eq!(paused["pending_period"]["status"], "awaiting_invoice");
    assert!(
        !billing
            .overview(&harness.server, Uuid::now_v7())
            .await
            .unwrap()
            .collection_paused
    );
    billing.collect_next().await.unwrap();
    let held: Option<String> =
        query_scalar("SELECT stripe_invoice FROM crab_billing_periods WHERE organization = $1")
            .bind(organization)
            .fetch_one(&billing.pool)
            .await
            .unwrap();
    assert!(held.is_none());
    assert_eq!(
        change_collection(false).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(owner_billing().await["collection_paused"], false);
    let intent = super::invoicing::intent(organization, previous.start);
    let mut external_invoice = None;
    for step in [
        "draft",
        "line-team",
        "line-storage",
        "line-downloads",
        "finalize",
    ] {
        let worker = super::Billing::open(&restoration::billing_config(), billing.cells.clone())
            .await
            .unwrap();
        worker.stripe.lose_reply_for(format!("{intent}-{step}"));
        assert!(
            matches!(
                worker.collect_next().await,
                Err(super::Error::LostStripeReply)
            ),
            "{step}"
        );
        let pending: Option<String> = query_scalar(
            "SELECT stripe_invoice FROM crab_billing_periods WHERE organization=$1 AND period_start=$2",
        ).bind(organization).bind(previous.start).fetch_one(&worker.pool).await.unwrap();
        assert!(pending.is_none());
        assert_eq!(
            owner_billing().await["pending_period"]["status"],
            "reconciling_invoice",
            "{step}"
        );
        let invoices: super::stripe::Page<super::stripe::Invoice> = worker
            .stripe
            .get(&format!("invoices?customer={customer}&limit=10"))
            .await
            .unwrap();
        let [invoice] = invoices.data.as_slice() else {
            panic!("expected one invoice after losing {step}")
        };
        assert_eq!(
            external_invoice
                .get_or_insert_with(|| invoice.id.clone())
                .as_str(),
            invoice.id.as_str()
        );
        if step != "draft" {
            let latched = attempts(&worker, organization, previous.start)
                .await
                .into_iter()
                .find(|a| a.step == "draft")
                .unwrap()
                .receipt
                .unwrap();
            assert_eq!(latched, invoice.id);
        }
        // Advance only the interrupted operation's replay window. A provider
        // object that proves its outcome can still be adopted after expiry.
        age_attempt(
            &worker,
            organization,
            previous.start,
            step,
            now() - 2 * 86_400,
        )
        .await;
        query("UPDATE crab_billing_periods SET collection_retry_after=NOW() WHERE organization=$1 AND period_start=$2")
            .bind(organization).bind(previous.start).execute(&worker.pool).await.unwrap();
    }
    billing.collect_next().await.unwrap();
    billing.collect_next().await.unwrap();
    let invoice: String =
        query_scalar("SELECT stripe_invoice FROM crab_billing_periods WHERE organization = $1")
            .bind(organization)
            .fetch_one(&billing.pool)
            .await
            .unwrap();
    assert!(invoice.starts_with("in_"));
    assert_eq!(Some(&invoice), external_invoice.as_ref());
    assert!(owner_billing().await["pending_period"].is_null());
    let retrieved: super::stripe::Invoice = billing
        .stripe
        .get(&format!("invoices/{invoice}"))
        .await
        .unwrap();
    assert!(!retrieved.livemode);
    assert_eq!(retrieved.subtotal, 37150);
    assert_eq!(retrieved.lines.data.len(), 3);
    if retrieved.status == "open" {
        let pre_payment: super::credit_notes::CreditNote = billing
            .stripe
            .post(
                "credit_notes",
                Some(&format!("crab-billing-test-credit-pre-{organization}")),
                &[
                    ("invoice", &invoice),
                    ("amount", "100"),
                    ("email_type", "none"),
                ],
            )
            .await
            .unwrap();
        billing.refresh_credit_note(&pre_payment.id).await.unwrap();
        assert_eq!(
            billing
                .overview(&harness.server, organization)
                .await
                .unwrap()
                .invoices[0]
                .credited_cents,
            100
        );
        let _: super::credit_notes::CreditNote = billing
            .stripe
            .post(
                &format!("credit_notes/{}/void", pre_payment.id),
                Some(&format!("crab-billing-test-credit-void-{organization}")),
                &[],
            )
            .await
            .unwrap();
        billing.refresh_invoice(&invoice).await.unwrap();
        assert_eq!(
            billing
                .overview(&harness.server, organization)
                .await
                .unwrap()
                .invoices[0]
                .credited_cents,
            0
        );
        let uncollectible: super::stripe::Invoice = billing
            .stripe
            .post(
                &format!("invoices/{invoice}/mark_uncollectible"),
                Some(&format!("crab-billing-test-uncollectible-{organization}")),
                &[],
            )
            .await
            .unwrap();
        assert_eq!(uncollectible.status, "uncollectible");
        billing.refresh_invoice(&invoice).await.unwrap();
        let paid: super::stripe::Invoice = billing
            .stripe
            .post(
                &format!("invoices/{invoice}/pay"),
                Some(&format!("crab-billing-test-pay-{organization}")),
                &[],
            )
            .await
            .unwrap();
        assert_eq!(paid.status, "paid");
    }
    billing.refresh_invoice(&invoice).await.unwrap();
    let visible: serde_json::Value = harness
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
        .json()
        .await
        .unwrap();
    assert_eq!(visible["invoices"].as_array().unwrap().len(), 1);
    assert_eq!(visible["invoices"][0]["status"], "paid");
    assert_eq!(visible["invoices"][0]["total_cents"], 37150);
    assert_eq!(visible["usage"]["period_start"], previous.start);
    assert_eq!(visible["usage"]["storage_gib_months"], "2500.000");
    assert_eq!(visible["usage"]["download_gib"], "3000.000");
    assert_eq!(visible["usage"]["estimate_cents"], 37150);
    assert_eq!(visible["current_usage"]["download_gib"], "0.000");
    let browser = crate::tests::http::browser::Browser::new("stripe-billing");
    let organization_url = format!("{}/-/organizations/{organization}", harness.origin);
    browser
        .run(&["open", &format!("{organization_url}?tab=billing")])
        .await;
    browser.sign_in().await;
    for text in [
        "Latest verified month",
        "2500.000 GiB-month",
        "$371.50",
        "paid",
    ] {
        browser.run(&["wait", "--text", text]).await;
    }
    browser
        .run(&["open", &format!("{organization_url}?tab=billing-plan")])
        .await;
    browser
        .run(&["wait", "--text", "Accepted rate revision 1."])
        .await;
    drop(browser);
    assert_eq!(
        billing.schedule_cancellation(organization).await.unwrap(),
        (current.end, current.end + 30 * 86_400)
    );
    assert_eq!(
        billing.schedule_cancellation(organization).await.unwrap(),
        (current.end, current.end + 30 * 86_400)
    );
    billing.require_writable(organization).await.unwrap();
    query("UPDATE crab_billing_accounts SET cancellation_at = $2, export_ends_at = $2 + 2592000 WHERE organization = $1")
        .bind(organization)
        .bind(now() - 1)
        .execute(&billing.pool)
        .await
        .unwrap();
    billing.seed_service(organization).await;
    assert!(matches!(
        billing.require_writable(organization).await,
        Err(super::Error::ReadOnly)
    ));
    assert!(
        query("UPDATE crab_billing_periods SET downloaded_bytes = 0 WHERE organization = $1")
            .bind(organization)
            .execute(&billing.pool)
            .await
            .is_err()
    );
    let portal = billing.portal(organization).await.unwrap();
    assert_eq!(
        url::Url::parse(&portal).unwrap().host_str(),
        Some("billing.stripe.com")
    );

    let events: super::stripe::Page<serde_json::Value> = billing
        .stripe
        .get("events?type=invoice.paid&limit=25")
        .await
        .unwrap();
    let event = events
        .data
        .iter()
        .find(|event| event["data"]["object"]["id"].as_str() == Some(&invoice))
        .unwrap();
    let event_id = event["id"].as_str().unwrap();
    let body = serde_json::to_vec(event).unwrap();
    let timestamp = now();
    let secret = std::fs::read_to_string(root.join("webhook-secret")).unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.trim().as_bytes()).unwrap();
    mac.update(format!("{timestamp}.").as_bytes());
    mac.update(&body);
    let signature = format!("t={timestamp},v1={:x}", mac.finalize().into_bytes());
    billing.enqueue(&signature, &body).await.unwrap();
    billing.enqueue(&signature, &body).await.unwrap();
    assert_eq!(receipts(billing, event_id, "", "").await.len(), 1);

    let refund_credit: super::credit_notes::CreditNote = billing
        .stripe
        .post(
            "credit_notes",
            Some(&format!("crab-billing-test-refund-{organization}")),
            &[
                ("invoice", &invoice),
                ("amount", "250"),
                ("refund_amount", "250"),
                ("email_type", "none"),
            ],
        )
        .await
        .unwrap();
    assert_eq!(refund_credit.invoice, invoice);
    let credit_event = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let events: super::stripe::Page<serde_json::Value> = billing
                .stripe
                .get("events?type=credit_note.created&limit=25")
                .await
                .unwrap();
            if let Some(event) = events
                .data
                .into_iter()
                .find(|event| event["data"]["object"]["id"].as_str() == Some(&refund_credit.id))
            {
                break event;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("Stripe did not list the test credit note event");
    let body = serde_json::to_vec(&credit_event).unwrap();
    let timestamp = now();
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.trim().as_bytes()).unwrap();
    mac.update(format!("{timestamp}.").as_bytes());
    mac.update(&body);
    let signature = format!("t={timestamp},v1={:x}", mac.finalize().into_bytes());
    for _ in 0..2 {
        harness
            .http
            .post(format!("{}/api/billing/stripe/webhook", harness.origin))
            .header("Stripe-Signature", &signature)
            .body(body.clone())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
    billing.consume_event(&harness.server).await.unwrap();
    billing.consume_event(&harness.server).await.unwrap();
    let response = harness
        .http
        .get(format!(
            "{}/api/organizations/{organization}/billing/invoices",
            harness.origin
        ))
        .header(axum::http::header::COOKIE, &owner)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        response.headers()[axum::http::header::CACHE_CONTROL],
        "private, no-store"
    );
    let visible: serde_json::Value = response.json().await.unwrap();
    assert_eq!(visible["items"][0]["credited_cents"], 250);
    assert_eq!(visible["items"][0]["total_cents"], 37150);
    assert_eq!(visible["items"][0]["standalone_refund_cents"], 0);
    assert!(
        billing
            .overview(&harness.server, second_organization)
            .await
            .unwrap()
            .invoices
            .is_empty()
    );
    verify_payment_adjustments(
        &harness,
        (organization, &invoice),
        (
            second_organization,
            second_account.stripe_customer.as_deref().unwrap(),
        ),
        previous,
        secret.trim(),
    )
    .await;
    verify_export_rollover(billing, second_organization).await;
    assert!(now() >= current.start);
    harness.close().await;
}

async fn verify_export_rollover(billing: &Arc<super::Billing>, organization: Uuid) {
    let boundary = now() + 4;
    let expiry = boundary + 4;
    let repository = Uuid::now_v7();
    query("UPDATE crab_billing_accounts SET cancellation_at = $2, export_ends_at = $3 WHERE organization = $1")
        .bind(organization).bind(boundary).bind(expiry)
        .execute(&billing.pool).await.unwrap();
    billing.seed_service(organization).await;

    let source = stream::iter([
        Ok::<_, std::io::Error>(Bytes::from_static(b"active")),
        Ok(Bytes::from_static(b"export")),
        Ok(Bytes::from_static(b"past deadline")),
    ]);
    let mut response = billing
        .observe(
            Delivery {
                organization,
                repository,
                ownership_epoch: 1,
                placement_generation: 1,
                repository_name: "export-rollover".into(),
            },
            Surface::Browser,
            Response::new(Body::from_stream(source)),
        )
        .await
        .into_body()
        .into_data_stream();
    assert_eq!(response.next().await.unwrap().unwrap(), "active");
    let wait = |epoch| async move {
        let deadline = OffsetDateTime::from_unix_timestamp(epoch).unwrap();
        let delay =
            std::time::Duration::try_from(deadline - OffsetDateTime::now_utc()).unwrap_or_default();
        tokio::time::sleep(delay + std::time::Duration::from_millis(100)).await;
    };
    let mut close = billing.pool.begin().await.unwrap();
    query("SELECT organization FROM crab_billing_accounts WHERE organization = $1 FOR UPDATE")
        .bind(organization)
        .fetch_one(&mut *close)
        .await
        .unwrap();
    let waiting_repository = Uuid::now_v7();
    let waiting = billing.observe(
        Delivery {
            organization,
            repository: waiting_repository,
            ownership_epoch: 1,
            placement_generation: 1,
            repository_name: "waits-for-period-close".into(),
        },
        Surface::Browser,
        Response::new(Body::from("export after period close")),
    );
    tokio::pin!(waiting);
    tokio::select! {
        _ = &mut waiting => panic!("delivery entered while the payer was fenced"),
        () = wait(boundary) => {}
    }
    close.commit().await.unwrap();
    let waiting = waiting.await;
    let admitted: (bool, bool) = sqlx_core::query_as::query_as(
        "SELECT export, admitted_at >= $2 FROM crab_billing_deliveries WHERE repository = $1",
    )
    .bind(waiting_repository)
    .bind(boundary)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    assert_eq!(admitted, (true, true));
    drop(waiting);
    assert_eq!(response.next().await.unwrap().unwrap(), "export");
    wait(expiry).await;
    assert!(response.next().await.unwrap().is_err());
    let segments: Vec<(bool, i64, bool)> = sqlx_core::query_as::query_as(
        "SELECT export, confirmed_bytes, terminal FROM crab_billing_deliveries
         WHERE repository = $1 ORDER BY admitted_at",
    )
    .bind(repository)
    .fetch_all(&billing.pool)
    .await
    .unwrap();
    assert_eq!(segments, vec![(false, 6, true), (true, 6, true)]);
}

async fn verify_payment_adjustments(
    harness: &crate::tests::http::Harness,
    (organization, invoice): (Uuid, &str),
    (second_organization, customer): (Uuid, &str),
    previous: Period,
    secret: &str,
) {
    let billing = harness.server.billing.as_ref().unwrap();
    let intent = fixture_payment_intent(billing, invoice).await;
    let refund: Id = billing
        .stripe
        .post(
            "refunds",
            Some(&format!("crab-test-standalone-refund-{organization}")),
            &[("payment_intent", &intent), ("amount", "500")],
        )
        .await
        .unwrap();
    // Reconcile before delivery to cover the missing webhook path as well as replay.
    billing.refresh_invoice(invoice).await.unwrap();
    replay_stripe_event(harness, secret, "refund.created", &refund.id).await;
    let invoices = billing
        .invoice_history(organization, None, 1)
        .await
        .unwrap();
    assert_eq!(invoices[0].credited_cents, 250);
    assert_eq!(invoices[0].standalone_refund_cents, 500);

    let payment: Id = billing
        .stripe
        .post(
            "payment_methods/pm_card_createDispute/attach",
            None,
            &[("customer", customer)],
        )
        .await
        .unwrap();
    let _: Id = billing
        .stripe
        .post(
            &format!("customers/{customer}"),
            None,
            &[("invoice_settings[default_payment_method]", &payment.id)],
        )
        .await
        .unwrap();
    query("UPDATE crab_billing_accounts SET payment_ready = true, activated_at = $2 WHERE organization = $1")
        .bind(second_organization).bind(previous.start).execute(&billing.pool).await.unwrap();
    billing.seed_service(second_organization).await;
    certify_empty_storage(harness, second_organization, previous).await;
    billing
        .approve_delivery_coverage(
            second_organization,
            Approval {
                period_start: previous.start,
                audit_digest: "a".repeat(64),
            },
        )
        .await
        .unwrap();
    billing.certify_delivery_period().await.unwrap();
    billing.seal_ready_period().await.unwrap();
    billing.collect_next().await.unwrap();
    let disputed_invoice: String =
        query_scalar("SELECT stripe_invoice FROM crab_billing_periods WHERE organization = $1")
            .bind(second_organization)
            .fetch_one(&billing.pool)
            .await
            .unwrap();
    let status: super::stripe::Invoice = billing
        .stripe
        .get(&format!("invoices/{disputed_invoice}"))
        .await
        .unwrap();
    if status.status != "paid" {
        let paid: super::stripe::Invoice = billing
            .stripe
            .post(
                &format!("invoices/{disputed_invoice}/pay"),
                Some(&format!("crab-test-disputed-payment-{second_organization}")),
                &[],
            )
            .await
            .unwrap();
        assert_eq!(paid.status, "paid");
    }
    let intent = fixture_payment_intent(billing, &disputed_invoice).await;
    let dispute = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let page: super::stripe::Page<Id> = billing
                .stripe
                .get(&format!("disputes?payment_intent={intent}"))
                .await
                .unwrap();
            if let Some(dispute) = page.data.into_iter().next() {
                return dispute;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    })
    .await
    .unwrap();
    replay_stripe_event(harness, secret, "charge.dispute.created", &dispute.id).await;
    billing.refresh_invoice(&disputed_invoice).await.unwrap();
    let invoices = billing
        .invoice_history(second_organization, None, 1)
        .await
        .unwrap();
    assert_eq!(invoices[0].status, "paid");
    assert_eq!(invoices[0].total_cents, 3900);
    assert_eq!(invoices[0].disputed_cents, Some(3900));
    assert!(invoices[0].dispute_status.is_some());
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let recorded: bool = query_scalar(
                "SELECT EXISTS(SELECT 1 FROM crab_billing_dispute_balance_transactions
                 WHERE stripe_dispute = $1)",
            )
            .bind(&dispute.id)
            .fetch_one(&billing.pool)
            .await
            .unwrap();
            if recorded {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            billing
                .refresh_adjustment(
                    super::adjustments::Kind::Dispute,
                    &dispute.id,
                    Some(&disputed_invoice),
                )
                .await
                .unwrap();
        }
    })
    .await
    .expect("Stripe did not record the dispute balance transaction");
    let first_invoice = billing
        .invoice_history(organization, None, 1)
        .await
        .unwrap();
    assert!(first_invoice[0].dispute_status.is_none());
}

async fn fixture_payment_intent(billing: &super::Billing, invoice: &str) -> String {
    let page: super::stripe::Page<serde_json::Value> = billing
        .stripe
        .get(&format!("invoice_payments?invoice={invoice}&status=paid"))
        .await
        .unwrap();
    assert!(!page.has_more);
    assert_eq!(page.data.len(), 1);
    page.data[0]["payment"]["payment_intent"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn replay_stripe_event(
    harness: &crate::tests::http::Harness,
    secret: &str,
    kind: &str,
    id: &str,
) {
    let billing = harness.server.billing.as_ref().unwrap();
    let event = tokio::time::timeout(std::time::Duration::from_secs(45), async {
        loop {
            let page: super::stripe::Page<serde_json::Value> = billing
                .stripe
                .get(&format!("events?type={kind}&limit=30"))
                .await
                .unwrap();
            if let Some(event) = page
                .data
                .into_iter()
                .find(|event| event["data"]["object"]["id"].as_str() == Some(id))
            {
                return event;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Stripe did not return {kind} for the test object"));
    let event_id = event["id"].as_str().unwrap();
    let timestamp = now();
    let body = serde_json::to_vec(&event).unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("{timestamp}.").as_bytes());
    mac.update(&body);
    let signature = format!("t={timestamp},v1={:x}", mac.finalize().into_bytes());
    for _ in 0..2 {
        harness
            .http
            .post(format!("{}/api/billing/stripe/webhook", harness.origin))
            .header("Stripe-Signature", &signature)
            .body(body.clone())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
    billing.consume_event(&harness.server).await.unwrap();
    assert_eq!(receipts(billing, event_id, "", "").await, [true]);
}

async fn assert_git_activation_is_captured(billing: &Arc<super::Billing>, target: &Delivery) {
    use std::collections::BTreeSet;

    use crate::cells::repository::git_publication::{BillingCommit, BillingOwner};
    use crab_metadata::capsule_protocol::{
        Capsule, CapsuleRefEdit, CapsuleRefHead, CapsuleTransaction, CapsuleTransactionRecord,
        CapsuleTransactionStatus, MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
    };
    use crab_storage::{Store, StoreLayout};
    use crab_write::capsule_protocol::{
        ActivationObserver, initialize, materialize_coordinated_repair, open_root,
        prepare_coordinated_publication,
    };
    use object_store::memory::InMemory;
    use sqlx_core::query_as::query_as;

    let repository = target.repository;
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        format!("repositories/{repository}"),
    );
    initialize(&layout, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let base = open_root(&layout).await.unwrap();
    let transaction = CapsuleTransaction::for_plan_attempt(
        base.record().digest(),
        &"2".repeat(64),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("3".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
    let prepared = prepare_coordinated_publication(&layout, base.clone(), &transaction, capsule)
        .await
        .unwrap();
    let descriptor = prepared.descriptor().clone();
    let owner = BillingOwner {
        organization: target.organization,
        ownership_epoch: target.ownership_epoch,
    };
    let observer: &ActivationObserver<'_> = &|frontier| {
        let billing = billing.clone();
        let layout = layout.clone();
        Box::pin(async move {
            let (record, _) = layout
                .store()
                .get_with_etag_bounded(
                    &layout.capsule_transaction_path(frontier.activation),
                    MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
                )
                .await?;
            assert_eq!(
                CapsuleTransactionRecord::decode(&record)?.status(),
                CapsuleTransactionStatus::Preparing
            );
            billing
                .record_git_frontier(repository, owner, 1, frontier)
                .await
                .map_err(|error| crab_write::WriteError::PublicationAuthority(Box::new(error)))
        })
    };
    let outcome =
        materialize_coordinated_repair(&layout, base.clone(), &descriptor, Some(observer))
            .await
            .unwrap();
    let activation = outcome.activation_id();
    assert_ne!(activation, descriptor.activation_id);
    let mut publication = BillingCommit {
        owner,
        placement: 1,
        acknowledged_at_ms: now() * 1000,
        sequence: 1,
        capsule: descriptor,
        activation: Some(activation.to_owned()),
    };
    let canonical_path = layout.capsule_transaction_path(activation);
    let marker_path = layout.capsule_committed_transaction_path(activation);
    let provider = layout.store().head(&canonical_path).await.unwrap();
    let marker = layout.store().head(&marker_path).await.unwrap();
    billing
        .record_git_publication(repository, &layout, &publication)
        .await
        .unwrap();

    let stored: (String, Option<String>, Option<String>, i64, i64) = query_as(
        "SELECT activation, provider_version, provider_etag, provider_last_modified_ms,
            marker_last_modified_ms FROM crab_billing_git_activations
         WHERE repository = $1 AND sequence = 1",
    )
    .bind(repository)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    assert_eq!(
        stored,
        (
            activation.to_owned(),
            provider.version,
            provider.e_tag,
            provider.last_modified.timestamp_millis(),
            marker.last_modified.timestamp_millis()
        )
    );

    let (root, ref_count, head): (Vec<u8>, i32, Vec<u8>) = query_as(
        "SELECT frontier.root_record, frontier.ref_count, head.head_record
         FROM crab_billing_git_frontiers frontier
         JOIN crab_billing_git_frontier_heads head USING (repository, activation)
         WHERE frontier.repository = $1 AND frontier.activation = $2
             AND head.ref_name = 'refs/heads/main'",
    )
    .bind(repository)
    .bind(activation)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    assert_eq!(root.as_slice(), base.record().bytes().as_ref());
    assert_eq!(ref_count, 1);
    let head = CapsuleRefHead::decode(&head).unwrap();
    assert_eq!(head.prepared_activation_id(), Some(activation));
    assert_eq!(head.visible(&BTreeSet::new()).oid(), None);
    let committed = BTreeSet::from([activation.to_owned()]);
    assert_eq!(
        head.visible(&committed).oid(),
        Some("3".repeat(40).as_str())
    );
    assert_eq!(
        head.visible(&committed).transaction_id(),
        Some(publication.capsule.transaction_id.as_str())
    );

    // A recovery retry after pin retirement must still be able to acknowledge
    // the original publication once provider metadata has been reclaimed.
    layout.store().delete(&canonical_path).await.unwrap();
    layout.store().delete(&marker_path).await.unwrap();
    billing
        .record_git_publication(repository, &layout, &publication)
        .await
        .unwrap();
    publication.activation = Some(publication.capsule.activation_id.clone());
    assert!(matches!(
        billing
            .record_git_publication(repository, &layout, &publication)
            .await,
        Err(super::Error::Reconcile)
    ));
    publication.activation = Some(activation.to_owned());
    publication.capsule.run_size += 1;
    assert!(matches!(
        billing
            .record_git_publication(repository, &layout, &publication)
            .await,
        Err(super::Error::Reconcile)
    ));
}
