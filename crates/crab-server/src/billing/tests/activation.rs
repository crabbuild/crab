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
            let received: bool = query_scalar(
                "SELECT EXISTS(SELECT 1 FROM crab_billing_webhooks
                 WHERE kind=$2 AND stripe_object=$1 AND NOT processed)",
            )
            .bind(object)
            .bind(kind)
            .fetch_one(&billing.pool)
            .await
            .unwrap();
            if received {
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
    let account = billing.account(organization).await.unwrap().unwrap();
    let checkout = account.checkout_session.as_deref().unwrap();
    submit_test_checkout(&browser, billing, checkout).await;
    assert_eq!(account.authorizing_actor, actor);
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
    let reset_schedule = || async {
        query("UPDATE crab_billing_accounts SET activation_retry_after=clock_timestamp() WHERE organization=$1")
            .bind(organization).execute(&billing.pool).await.unwrap();
    };
    reset_schedule().await;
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
    tokio::time::sleep(std::time::Duration::from_millis(1050)).await;
    reset_schedule().await;
    let (first, second) = tokio::join!(
        billing.activate_next(&harness.server),
        billing.activate_next(&harness.server)
    );
    first.unwrap();
    second.unwrap();
    let active = overview().await;
    assert_eq!(active["status"], "active");
    let activated_at = active["activated_at"].as_i64().unwrap();
    let evidence: String = query_scalar(
        "SELECT r.scopes::text FROM crab_billing_activations r
         JOIN crab_billing_accounts a USING(organization)
         JOIN crab_billing_deployments d ON d.fingerprint=r.deployment
         WHERE r.organization=$1 AND r.activated_at=$2 AND r.authorizing_actor=$3
           AND GREATEST(a.payment_ready_at,d.approved_at)<=to_timestamp(r.activated_at)",
    )
    .bind(organization)
    .bind(activated_at)
    .bind(actor)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    let scopes: Value = serde_json::from_str(&evidence).unwrap();
    assert_eq!(scopes[0]["repository"], json!(repository));
    let shadow_before_cutoff: bool = query_scalar(
        "SELECT BOOL_AND(admitted_at<$2 AND terminal AND checkpointed_at<=to_timestamp($2))
         FROM crab_billing_deliveries WHERE organization=$1",
    )
    .bind(organization)
    .bind(activated_at)
    .fetch_one(&billing.pool)
    .await
    .unwrap();
    assert!(shadow_before_cutoff);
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
        let reference = tokio::time::timeout(std::time::Duration::from_secs(25), async {
            loop {
                let snapshot = browser.run(&["snapshot", "-i"]).await;
                if let Some(reference) = checkout_reference(&snapshot, labels) {
                    break reference;
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("Stripe Checkout did not render {labels:?}"));
        browser.run(&[action, &reference, value]).await;
    }
    browser.run(&["press", "Tab"]).await;
}

async fn submit_test_checkout(browser: &Browser, billing: &super::super::Billing, checkout: &str) {
    let path = format!("checkout/sessions/{checkout}");
    tokio::time::timeout(std::time::Duration::from_secs(45), async {
        loop {
            let state: super::super::stripe::Session = billing.stripe.get(&path).await.unwrap();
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
    tokio::time::sleep(std::time::Duration::from_millis(1050)).await;
    let activate = || async {
        query("UPDATE crab_billing_accounts SET activation_retry_after=clock_timestamp() WHERE organization=$1")
            .bind(organization).execute(&billing.pool).await.unwrap();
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

async fn declined_payment(
    harness: &Harness,
    organization: Uuid,
    actor: Uuid,
    method: &str,
) -> (Period, String, String) {
    let billing = harness.server.billing.as_ref().unwrap();
    let customer: Id = billing
        .stripe
        .post(
            "customers",
            None,
            &[("metadata[crab_organization]", &organization.to_string())],
        )
        .await
        .unwrap();
    let (period, invoice) =
        issue_team_invoice(harness, organization, actor, &customer.id, method).await;
    let declined = billing
        .stripe
        .post::<Id>(&format!("invoices/{invoice}/pay"), None, &[])
        .await;
    assert!(matches!(
        declined,
        Err(super::super::Error::StripeStatus(402))
    ));
    (period, invoice, customer.id)
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and authorized Stripe test credentials"]
async fn stripe_invoice_action_survives_misordered_notifications_and_stale_payment_link() {
    let config = restoration::billing_config();
    let secret = std::fs::read_to_string(&config.stripe_webhook_secret_file).unwrap();
    let harness = Harness::with_billing(config).await;
    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = organizations::bootstrap(&harness).await;
    let owner = harness.login().await;
    let (period, invoice, customer) = declined_payment(
        &harness,
        organization,
        actor,
        "pm_card_threeDSecure2Required",
    )
    .await;
    let invoices = format!("/api/organizations/{organization}/billing/invoices");
    let read = || owner_read(&harness, &invoices, &owner);
    // One challenge emits a generic failure as well as the action request.
    // Withhold the specific event until after settlement.
    replay_stripe_event(&harness, secret.trim(), "invoice.payment_failed", &invoice).await;
    assert_eq!(read().await["items"][0]["payment_issue"], "action_required");
    let card: Id = billing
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
            &format!("invoices/{invoice}/pay"),
            None,
            &[("payment_method", &card.id)],
        )
        .await
        .unwrap();
    let stale = harness
        .write(
            reqwest::Method::POST,
            &format!("{invoices}/payment"),
            &owner,
            json!({"period_start": period.start}),
        )
        .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(read().await["items"][0]["status"], "paid");
    replay_stripe_event(
        &harness,
        secret.trim(),
        "invoice.payment_action_required",
        &invoice,
    )
    .await;
    assert!(read().await["items"][0]["payment_issue"].is_null());
    harness.close().await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL, Stripe test credentials, Stripe CLI and agent-browser"]
async fn stripe_hosted_invoice_recovers_a_declined_payment() {
    let (harness, mut listener, secret) = forwarding("invoice.payment_failed,invoice.paid").await;
    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = organizations::bootstrap(&harness).await;
    let (other, _, _) = organizations::bootstrap(&harness).await;
    let owner = harness.login().await;
    let (period, invoice, _) =
        declined_payment(&harness, organization, actor, "pm_card_chargeCustomerFail").await;
    let invoices = format!("/api/organizations/{organization}/billing/invoices");
    // Reconcile while the actual Stripe notification is still queued.
    billing.refresh_invoice(&invoice).await.unwrap();
    let observed = owner_read(&harness, &invoices, &owner).await;
    assert_eq!(observed["items"][0]["payment_issue"], "failed");
    forwarded(&harness, &mut listener, "invoice.payment_failed", &invoice).await;
    let path = format!("{invoices}/payment");
    let input = json!({"period_start": period.start});
    let view = owner_read(&harness, &invoices, &owner).await;
    assert_eq!(view["items"][0]["payment_issue"], "failed");
    assert!(!view.to_string().contains("invoice.stripe.com"));
    let missing_csrf = harness
        .http
        .post(format!("{}{path}", harness.origin))
        .header("cookie", &owner)
        .json(&input)
        .send()
        .await
        .unwrap();
    assert_eq!(missing_csrf.status(), StatusCode::FORBIDDEN);
    for (payer, start, status) in [
        (other, period.start, StatusCode::CONFLICT),
        (organization, period.end, StatusCode::CONFLICT),
        (organization, period.start, StatusCode::OK),
    ] {
        let response = harness
            .write(
                reqwest::Method::POST,
                &format!("/api/organizations/{payer}/billing/invoices/payment"),
                &owner,
                json!({"period_start": start}),
            )
            .await;
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()["cache-control"], "private, no-store");
    }

    let page = format!(
        "{}/-/organizations/{organization}?tab=billing&view=invoices",
        harness.origin
    );
    let browser = Browser::new("invoice-recovery");
    browser.run(&["open", &page]).await;
    browser.sign_in().await;
    browser
        .run(&["wait", "--text", "Payment attempt failed"])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Resolve payment",
        ])
        .await;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let snapshot = browser.run(&["snapshot", "-i"]).await;
            if snapshot.contains("textbox \"Card number\"") {
                break;
            }
            if let Some(card) = checkout_reference(&snapshot, &["button \"Card\""]) {
                browser.run(&["click", &card]).await;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("Hosted invoice did not offer card payment");
    enter_test_payment_method(&browser, None).await;
    let snapshot = browser.run(&["snapshot", "-i"]).await;
    let pay = checkout_reference(&snapshot, &["button \"Pay\""]).unwrap();
    browser.run(&["focus", &pay]).await;
    browser.run(&["press", "Enter"]).await;
    browser.run(&["wait", "--text", "Invoice paid"]).await;
    forwarded(&harness, &mut listener, "invoice.paid", &invoice).await;
    listener.kill().await.unwrap();
    replay_stripe_event(&harness, secret.trim(), "invoice.payment_failed", &invoice).await;
    let settled = owner_read(&harness, &invoices, &owner).await;
    assert_eq!(settled["items"].as_array().unwrap().len(), 1);
    assert_eq!(settled["items"][0]["status"], "paid");
    assert_eq!(settled["items"][0]["total_cents"], 3900);
    assert!(settled["items"][0]["payment_issue"].is_null());
    assert!(settled["items"][0]["next_payment_at"].is_null());
    let stale = harness
        .write(reqwest::Method::POST, &path, &owner, input)
        .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    browser.run(&["open", &page]).await;
    browser.run(&["wait", "--text", "paid"]).await;
    let snapshot = browser.run(&["snapshot"]).await;
    assert!(snapshot.contains("$39.00"));
    assert!(!snapshot.contains("Resolve payment") && !snapshot.contains("Payment attempt failed"));
    drop(browser);
    harness.close().await;
}
