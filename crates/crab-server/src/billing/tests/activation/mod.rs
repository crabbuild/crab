use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::tests::http::{Harness, browser::Browser, organizations};

use super::*;

async fn forwarding(events: &str) -> (Harness, tokio::process::Child, String) {
    let mut config = restoration::billing_config();
    let key = std::fs::read_to_string(&config.stripe_key_file).unwrap();
    assert!(key.starts_with("sk_test_") || key.starts_with("rk_test_"));
    let listen = || {
        let mut command = tokio::process::Command::new("stripe");
        command
            .env("STRIPE_API_KEY", key.trim())
            .args(["listen", "--events-from", "@self", "--events", events])
            .kill_on_drop(true);
        command
    };
    // The CLI uses a stable signing secret across listener restarts. Never
    // write its readiness output or forwarded event payloads to test logs.
    let signing = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        listen().arg("--print-secret").output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        signing.status.success(),
        "Stripe CLI signing configuration unavailable"
    );
    let secret = String::from_utf8(signing.stdout).unwrap();
    let signing_file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(signing_file.path(), secret.trim()).unwrap();
    config.stripe_webhook_secret_file = signing_file.path().to_owned();
    let harness = Harness::with_billing(config).await;
    let listener = listen()
        .arg("--forward-to")
        .arg(format!("{}/api/billing/stripe/webhook", harness.origin))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    (harness, listener, secret)
}

async fn forwarded(
    harness: &Harness,
    listener: &mut tokio::process::Child,
    kind: &str,
    object: &str,
) {
    let billing = harness.server.billing.as_ref().unwrap();
    // Require the original Stripe delivery before any locally signed replay.
    tokio::time::timeout(std::time::Duration::from_secs(45), async {
        loop {
            assert!(
                listener.try_wait().unwrap().is_none(),
                "Stripe listener exited"
            );
            if receipts(billing, "", kind, object).await.contains(&false) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Stripe CLI did not deliver {kind}"));
    billing.consume_event(&harness.server).await.unwrap();
}

async fn owner_read(harness: &Harness, path: &str, owner: &str) -> Value {
    let response = harness
        .http
        .get(format!("{}{path}", harness.origin))
        .header(axum::http::header::COOKIE, owner)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        response.headers()[axum::http::header::CACHE_CONTROL],
        "private, no-store"
    );
    response.json::<Value>().await.unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL, Stripe test credentials, Stripe CLI and agent-browser"]
async fn stripe_checkout_activates_after_native_qualification() {
    let (harness, mut listener, secret) = forwarding("checkout.session.completed").await;
    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = organizations::bootstrap(&harness).await;
    let owner = harness.login().await;
    let repository: Value = harness.write(
        reqwest::Method::POST,
        &format!("/api/organizations/{organization}/repositories/creation"),
        &owner,
        json!({"request_id":Uuid::now_v7(),"name":"activation","description":"","visibility":"private"}),
    ).await.error_for_status().unwrap().json().await.unwrap();
    let repository: Uuid = serde_json::from_value(repository["id"].clone()).unwrap();
    let repo = harness.server.repositories.by_id(repository).unwrap();
    let billing_api = format!("/api/organizations/{organization}/billing");
    let overview = || owner_read(&harness, &billing_api, &owner);
    let billing_page = format!(
        "{}/-/organizations/{organization}?tab=billing",
        harness.origin
    );
    let browser = Browser::new("billing-activation");
    browser.run(&["open", &billing_page]).await;
    browser.sign_in().await;
    browser
        .run(&["wait", "--text", "Set up Stripe test billing"])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Set up Stripe test billing",
            "--exact",
        ])
        .await;
    let email = format!("crab-billing-{organization}@example.com");
    enter_test_payment_method(&browser, Some(&email)).await;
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
    let checkout = account.session.as_deref().unwrap();
    submit_test_checkout(&browser, &billing.stripe, checkout).await;
    assert_eq!(account.actor, actor);
    forwarded(
        &harness,
        &mut listener,
        "checkout.session.completed",
        checkout,
    )
    .await;
    listener.kill().await.unwrap();
    assert_eq!(overview().await["status"], "metering_pending");
    replay_stripe_event(
        &harness,
        secret.trim(),
        "checkout.session.completed",
        checkout,
    )
    .await;
    assert_eq!(overview().await["status"], "metering_pending");

    billing.activate_next(&harness.server).await.unwrap();
    assert!(
        billing
            .account(organization)
            .await
            .unwrap()
            .unwrap()
            .activated_at
            .is_none()
    );
    let path = "/internal/billing/deployment";
    assert_eq!(
        harness
            .http
            .get(format!("{}{path}", harness.origin))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let private = crate::server::management::router(harness.server.clone(), axum::Router::new());
    let request = |method, body: Body| {
        private.clone().oneshot(
            axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(body)
                .unwrap(),
        )
    };
    let status = request("GET", Body::empty()).await.unwrap();
    assert_eq!(status.status(), StatusCode::OK);
    let deployment: Value =
        serde_json::from_slice(&status.into_body().collect().await.unwrap().to_bytes()).unwrap();
    for (fingerprint, audit, expected) in [
        (json!("9".repeat(64)), "a".repeat(64), StatusCode::CONFLICT),
        (
            deployment["fingerprint"].clone(),
            "a".repeat(64),
            StatusCode::OK,
        ),
        (
            deployment["fingerprint"].clone(),
            "a".repeat(64),
            StatusCode::OK,
        ),
        (
            deployment["fingerprint"].clone(),
            "b".repeat(64),
            StatusCode::CONFLICT,
        ),
    ] {
        let response = request(
            "PUT",
            Body::from(json!({"fingerprint":fingerprint,"audit_digest":audit}).to_string()),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), expected);
    }
    billing.activate_next(&harness.server).await.unwrap();
    assert!(
        billing
            .account(organization)
            .await
            .unwrap()
            .unwrap()
            .activated_at
            .is_none()
    );

    billing
        .capture_retained_payloads(&harness.server, &repo, &harness.server.cancellation)
        .await
        .unwrap();
    billing.capture_assets(&harness.server).await.unwrap();
    // The first sweep makes the inventory durable. Replay initializes the
    // native Git interval cursor on the next sweep, as it does in production.
    billing
        .capture_retained_payloads(&harness.server, &repo, &harness.server.cancellation)
        .await
        .unwrap();
    let projected: bool = query_scalar(
        "SELECT projected_step IS NOT NULL FROM crab_billing_payload_baselines WHERE repository=$1",
    )
    .bind(repository)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    assert!(projected);
    let shadow = billing
        .observe(
            Delivery::for_repository(&repo).unwrap(),
            Surface::Browser,
            "pre-activation bytes".into_response(),
        )
        .await;
    assert_eq!(shadow.status(), StatusCode::OK);
    // The first unqualified attempt owns the retry window. Wait for Cellar
    // to offer it again without replacing real Stripe consent with fixture data.
    let due = || async {
        tokio::time::timeout(std::time::Duration::from_secs(25), async {
            loop {
                if let Some(payer) = billing
                    .read::<crate::cells::billing::service::Next>(())
                    .await
                    .unwrap()
                {
                    assert_eq!(payer, organization);
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        })
        .await
        .unwrap();
    };
    due().await;
    billing.activate_next(&harness.server).await.unwrap();
    assert!(
        billing
            .account(organization)
            .await
            .unwrap()
            .unwrap()
            .activated_at
            .is_none()
    );
    assert_eq!(
        shadow.into_body().collect().await.unwrap().to_bytes(),
        "pre-activation bytes"
    );
    due().await;
    let settled = billing.deliveries(organization).await;
    assert!(!settled.is_empty() && settled.iter().all(|d| d.terminal));
    let (first, second) = tokio::join!(
        billing.activate_next(&harness.server),
        billing.activate_next(&harness.server)
    );
    first.unwrap();
    second.unwrap();
    let active = overview().await;
    assert_eq!(active["status"], "active");
    let activated_at = active["activated_at"].as_i64().unwrap();
    let evidence = billing
        .cells
        .query::<crate::cells::billing::service::Inspect>(
            crate::cells::Address::Billing,
            None,
            (organization, actor, activated_at),
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let scopes: Value = serde_json::from_str(&evidence).unwrap();
    assert_eq!(scopes[0]["repository"], json!(repository));
    let shadow = billing.deliveries(organization).await;
    assert!(!shadow.is_empty());
    assert!(shadow.iter().all(|d| d.admitted_at < activated_at
        && d.terminal
        && d.checkpoint_us <= activated_at * 1_000_000));
    browser.run(&["open", &billing_page]).await;
    browser
        .run(&["wait", "--text", "Schedule cancellation"])
        .await;
    drop(browser);
    harness.close().await;
}

async fn enter_test_payment_method(browser: &Browser, email: Option<&str>) {
    // The hosted invoice already identifies the customer. Checkout also
    // collects an email and cardholder name when saving the first method.
    for (labels, action, value) in [
        (&["textbox \"Email\""][..], "fill", email),
        (
            &["textbox \"Card number\""],
            "fill",
            Some("4242424242424242"),
        ),
        (&["textbox \"Expiration"], "fill", Some("1230")),
        (&["textbox \"Security code\""], "fill", Some("123")),
        (
            &["textbox \"Name on card\""],
            "fill",
            email.map(|_| "Crab Billing Fixture"),
        ),
        (&["combobox \"Country\""], "select", Some("US")),
        (
            &["textbox \"ZIP", "textbox \"Postal"],
            "fill",
            Some("94103"),
        ),
    ] {
        let Some(value) = value else { continue };
        let reference = hosted_control(browser, labels).await;
        browser.run(&[action, &reference, value]).await;
    }
    browser.run(&["press", "Tab"]).await;
}

async fn hosted_control(browser: &Browser, labels: &[&str]) -> String {
    tokio::time::timeout(std::time::Duration::from_secs(25), async {
        loop {
            let snapshot = browser.run(&["snapshot", "-i"]).await;
            if let Some(reference) = checkout_reference(&snapshot, labels) {
                break reference;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Stripe did not render {labels:?}"))
}

async fn submit_test_checkout(
    browser: &Browser,
    stripe: &super::super::stripe::Stripe,
    checkout: &str,
) {
    let path = format!("checkout/sessions/{checkout}");
    tokio::time::timeout(std::time::Duration::from_secs(45), async {
        loop {
            let state: super::super::stripe::Session = stripe.get(&path).await.unwrap();
            assert!(!state.livemode);
            match state.status.as_str() {
                "complete" => break,
                "open" => {}
                other => panic!("Unexpected test checkout state {other}"),
            }
            // The hosted form can consume the first action while validating
            // its last field. Retry its visible control only on an open session.
            let snapshot = browser.run(&["snapshot", "-i"]).await;
            if let Some(reference) = checkout_reference(&snapshot, &["button \"Save\""]) {
                browser.run(&["focus", &reference]).await;
                browser.run(&["press", "Enter"]).await;
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    })
    .await
    .expect("Hosted Stripe test Checkout did not complete");
}

fn checkout_reference(snapshot: &str, labels: &[&str]) -> Option<String> {
    snapshot.lines().find_map(|line| {
        let (_, tail) = line.split_once("ref=")?;
        (labels.iter().any(|label| line.contains(label)) && !line.contains("disabled"))
            .then(|| format!("@{}", tail.split([']', ' ']).next().unwrap()))
    })
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn activation_waits_for_a_current_owner_and_an_enabled_tenant() {
    let harness = restoration::billing_harness().await;
    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = organizations::bootstrap(&harness).await;
    let cookie = harness.login().await;
    let tenant = Uuid::now_v7();
    let root = format!("/internal/tenants/{tenant}");
    let management = crate::server::management::router(harness.server.clone(), axum::Router::new());
    let change = |method: &'static str, path: String, input: Value| {
        let router = management.clone();
        async move {
            let response = router
                .oneshot(
                    axum::http::Request::builder()
                        .method(method)
                        .uri(path)
                        .header("content-type", "application/json")
                        .body(Body::from(input.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            serde_json::from_slice::<Value>(
                &response.into_body().collect().await.unwrap().to_bytes(),
            )
            .unwrap()
        }
    };
    let created = change(
        "POST",
        root.clone(),
        json!({
            "owner": {"issuer": harness.provider.issuer, "subject": "alice-id"},
            "name": "Managed tenant"
        }),
    )
    .await;
    change(
        "POST",
        format!("{root}/organizations/{organization}"),
        json!({"actor": actor}),
    )
    .await;
    let deployment = billing.deployment(&harness.server).await.unwrap();
    change(
        "PUT",
        "/internal/billing/deployment".into(),
        json!({
            "fingerprint": serde_json::to_value(deployment).unwrap()["fingerprint"],
            "audit_digest": "c".repeat(64)
        }),
    )
    .await;
    query("INSERT INTO crab_billing_accounts
        (organization,authorizing_actor,setup_attempt,created_at,plan_revision,payment_ready,payment_ready_at)
        VALUES ($1,$2,$3,$4,1,true,clock_timestamp())")
        .bind(organization).bind(actor).bind(Uuid::now_v7()).bind(now())
        .execute(&billing.pool).await.unwrap();
    billing.seed_service(organization).await;
    tokio::time::sleep(std::time::Duration::from_millis(1050)).await;
    let activate = || async {
        billing.seed_service(organization).await;
        billing.activate_next(&harness.server).await.unwrap();
        billing
            .account(organization)
            .await
            .unwrap()
            .unwrap()
            .activated_at
    };
    let url = format!(
        "{}/api/organizations/{organization}/billing",
        harness.origin
    );
    let read = || harness.http.get(&url).header("cookie", &cookie).send();
    let mut revision = created["tenant"]["revision"].clone();
    for (enabled, expected) in [(false, StatusCode::NOT_FOUND), (true, StatusCode::OK)] {
        let updated = change(
            "PUT",
            format!("{root}/availability"),
            json!({
                "actor": actor, "enabled": enabled, "expected_revision": revision,
                "reason": "maintenance"
            }),
        )
        .await;
        revision = updated["revision"].clone();
        assert_eq!(read().await.unwrap().status(), expected);
        if !enabled {
            assert!(activate().await.is_none());
        }
    }
    let auth = harness.server.auth.as_ref().unwrap();
    let current = auth.account_state("alice-id").await.unwrap();
    let suspended = auth
        .set_account_suspended([7; 32], "alice-id", current.revision, true)
        .await
        .unwrap();
    assert!(activate().await.is_none());
    // Account reactivation requires acknowledgement of the suspension audit.
    harness.drain_account_audit().await;
    auth.set_account_suspended([7; 32], "alice-id", suspended.revision, false)
        .await
        .unwrap();
    assert!(activate().await.is_some());
    harness.close().await;
}

mod payment;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires authorized Stripe test credentials and agent-browser"]
async fn cellar_checkout_confirms_consent_without_postgres() {
    use crate::{
        billing::{checkout::Checkout, secret, stripe::Stripe, write},
        cells::{
            Address,
            billing::{checkout::ByPayer, payments::BindMerchant},
        },
    };
    let harness = Harness::new(false).await;
    assert!(harness.server.billing.is_none());
    let (organization, actor, _) = organizations::bootstrap(&harness).await;
    let config = restoration::billing_config();
    let stripe = Stripe::new(
        secret(&config.stripe_key_file).await.unwrap(),
        secret(&config.stripe_webhook_secret_file).await.unwrap(),
        config.stripe_account.clone(),
    )
    .unwrap();
    stripe.verify_account().await.unwrap();
    let cells = harness.server.cells().unwrap();
    cells.initialize(Address::Billing).await.unwrap();
    write::<BindMerchant>(&cells, config.stripe_account)
        .await
        .unwrap();
    let checkout = Checkout {
        cells: &cells,
        stripe: &stripe,
    };
    let account = checkout.begin(organization, actor).await.unwrap();
    let (session, url) = checkout
        .session(account, config.public_url.as_str())
        .await
        .unwrap();
    let browser = Browser::new("cellar-consent");
    browser.run(&["open", &url]).await;
    let email = format!("crab-billing-{organization}@example.com");
    enter_test_payment_method(&browser, Some(&email)).await;
    submit_test_checkout(&browser, &stripe, &session).await;
    for _ in 0..2 {
        assert_eq!(
            checkout.complete(&harness.server, &session).await.unwrap(),
            Some(organization)
        );
    }
    let saved = cells
        .query::<ByPayer>(Address::Billing, None, organization)
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(saved.ready);
    assert_eq!(saved.session.as_deref(), Some(session.as_str()));
    let customer: Value = stripe
        .get(&format!("customers/{}", saved.customer.as_ref().unwrap()))
        .await
        .unwrap();
    assert!(
        customer["invoice_settings"]["default_payment_method"]
            .as_str()
            .is_some_and(|id| id.starts_with("pm_"))
    );

    // Move the service fixture back one month. Certify and seal through
    // the production Cellar paths before dropping the first draft reply.
    use crate::billing::{
        Error, close,
        collection::Issuer,
        delivery_coverage,
        invoicing::intent,
        stripe::{Invoice, Page},
    };
    use crate::cells::billing::{
        delivery_review,
        retention::{Change, Project},
        review, service,
        sources::Certificate,
    };
    let current = Period::at(OffsetDateTime::now_utc()).unwrap();
    let prior =
        Period::at(OffsetDateTime::from_unix_timestamp(current.start - 1).unwrap()).unwrap();
    let issuer = Issuer {
        cells: &cells,
        stripe: &stripe,
    };
    let legacy = service::Legacy {
        payer: organization,
        paid_ms: Some(prior.start * 1000),
        retry_ms: 0,
        activated: Some(prior.start),
        cancel: None,
        end: None,
    };
    write::<service::Fixture>(&cells, (saved, legacy))
        .await
        .unwrap();
    assert!(
        write::<delivery_review::Approve>(&cells, (organization, prior.start, "b".repeat(64)))
            .await
            .unwrap()
            .output
    );
    delivery_coverage::certify(&cells).await.unwrap();
    assert!(close::seal(&cells).await.unwrap().is_none());
    let audit = "c".repeat(64);
    let manifest = serde_json::json!({"period_start":prior.start,"audit_digest":audit,"scopes":[]});
    write::<review::Submit>(&cells, (organization, prior.start, audit, manifest, None))
        .await
        .unwrap()
        .output
        .unwrap();
    let writer = write::<review::Claim>(&cells, Uuid::now_v7())
        .await
        .unwrap()
        .output
        .unwrap();
    let storage = Certificate {
        organization,
        period_start: prior.start,
        measured_through: prior.end,
        active_start: prior.start,
        active_end: prior.end,
        quantity: "0".into(),
        evidence_digest: "c".repeat(64),
    };
    assert!(
        write::<Project>(
            &cells,
            (writer, Change::Certify(storage, vec![], "{}".into()))
        )
        .await
        .unwrap()
        .output
    );
    let mut close = close::seal(&cells).await.unwrap().unwrap();
    let attempts = close.load_seal(&cells).await.unwrap();
    stripe.lose_reply_for(format!("{}-draft", intent(organization, prior.start)));
    assert!(matches!(
        issuer.collect(&close, attempts).await,
        Err(Error::LostStripeReply)
    ));
    let attempts = close.load_seal(&cells).await.unwrap();
    let issued = issuer.collect(&close, attempts).await.unwrap();
    assert_eq!(issued.total, crate::billing::rating::TEAM.team_cents);
    let paid: Invoice = stripe
        .post(&format!("invoices/{}/pay", issued.id), None, &[])
        .await
        .unwrap();
    assert_eq!(paid.status, "paid");
    let attempts = close.load_seal(&cells).await.unwrap();
    let replay = issuer.collect(&close, attempts).await.unwrap();
    assert_eq!(replay.id, paid.id);
    assert_eq!(replay.status, "paid");
    let invoices: Page<Invoice> = stripe
        .get(&format!("invoices?customer={}", close.stripe_customer))
        .await
        .unwrap();
    assert_eq!(invoices.data.len(), 1);
    assert!(!invoices.has_more);
}
