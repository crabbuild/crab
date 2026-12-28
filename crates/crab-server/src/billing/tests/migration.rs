use super::*;
use crate::cells::Address;

#[tokio::test]
async fn startup_rejects_incomplete_import_even_during_provisioning() {
    use crate::cells::billing::{ledger, payments::Provision};
    let h = crate::tests::http::Harness::new(false).await;
    let cells = h.server.cells().unwrap();
    cells.initialize(Address::Billing).await.unwrap();
    let config = BillingConfig {
        stripe_account: "acct_partial".into(),
        stripe_key_file: PathBuf::new(),
        stripe_webhook_secret_file: PathBuf::new(),
        public_url: "http://localhost:8788".parse().unwrap(),
    };
    super::super::write::<ledger::Begin>(&cells, config.stripe_account.clone())
        .await
        .unwrap();
    assert!(
        super::super::write::<Provision>(&cells, config.stripe_account.clone())
            .await
            .is_err()
    );
    assert!(matches!(
        super::super::Billing::open(&config, cells).await,
        Err(super::super::Error::Config(
            "finish the billing inventory import before starting this server"
        ))
    ));
    h.close().await;
}

#[tokio::test]
#[ignore = "requires authorized Stripe test credentials"]
async fn verified_merchant_and_collection_hold_survive_reopen() {
    let h = restoration::billing_harness().await;
    let cells = h.server.cells().unwrap();
    h.server
        .billing
        .as_ref()
        .unwrap()
        .set_collection_paused(true)
        .await
        .unwrap();
    let mut config = restoration::billing_config();
    let reopened = super::super::Billing::open(&config, cells.clone())
        .await
        .unwrap();
    assert!(reopened.collection_paused().await.unwrap());
    config.stripe_account.push_str("Other");
    assert!(matches!(
        super::super::Billing::open(&config, cells).await,
        Err(super::super::Error::Config(
            "billing Cell belongs to another Stripe account"
        ))
    ));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires authorized Stripe test credentials"]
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
            inventory::{self, Header, Lookup, Update},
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
    let asset = Uuid::now_v7();
    let mut header = Header::new(target, "bucket", "prefix", Origin::Scan);
    header.pin_asset(asset, (0, None), Some("first".into()));
    let open = |header| {
        write::<Update>(
            &cells,
            inventory::Change::Open(Box::new(header), None, vec![]),
        )
    };
    assert!(open(header.clone()).await.unwrap().output);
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
    let outgoing = cells
        .query::<Lookup>(Address::Billing, None, Inventory::Asset(asset))
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(outgoing.retired, Some(event));
    // Neither a late scan nor a new scan may resurrect the outgoing epoch.
    let mut page = header.clone();
    page.asset.as_mut().unwrap().cursor = None;
    assert!(
        !write::<Update>(
            &cells,
            inventory::Change::Open(Box::new(page), Some("first".into()), vec![])
        )
        .await
        .unwrap()
        .output
    );
    assert!(!open(header).await.unwrap().output);
    assert!(
        cells
            .query::<Lookup>(Address::Billing, None, Inventory::Live(target.repository))
            .await
            .unwrap()
            .output
            .is_none()
    );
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
    h.close().await;
}
