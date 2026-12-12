use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::tests::http::{Harness, browser::Browser, organizations};

use super::*;

#[tokio::test]
#[ignore = "requires disposable PostgreSQL, Stripe test credentials, and agent-browser"]
async fn stripe_checkout_activates_after_native_qualification() {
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
    let repository: Value = harness.write(
        reqwest::Method::POST,
        &format!("/api/organizations/{organization}/repositories/creation"),
        &owner,
        json!({"request_id":Uuid::now_v7(),"name":"activation","description":"","visibility":"private"}),
    ).await.error_for_status().unwrap().json().await.unwrap();
    let repository: Uuid = serde_json::from_value(repository["id"].clone()).unwrap();
    let repo = harness.server.repositories.by_id(repository).unwrap();
    let billing_api = format!("/api/organizations/{organization}/billing");
    let overview = || async {
        let response = harness
            .http
            .get(format!("{}{billing_api}", harness.origin))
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
        response.json::<Value>().await.unwrap()
    };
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
    enter_test_payment_method(&browser, &email).await;
    let account = billing.account(organization).await.unwrap().unwrap();
    let checkout = account.checkout_session.as_deref().unwrap();
    submit_test_checkout(&browser, billing, checkout).await;
    assert_eq!(account.authorizing_actor, actor);
    let secret = std::fs::read_to_string(root.join("webhook-secret")).unwrap();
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

async fn enter_test_payment_method(browser: &Browser, email: &str) {
    for (labels, action, value) in [
        (&["textbox \"Email\""][..], "fill", email),
        (&["textbox \"Card number\""], "fill", "4242424242424242"),
        (&["textbox \"Expiration"], "fill", "1230"),
        (&["textbox \"Security code\""], "fill", "123"),
        (
            &["textbox \"Name on card\""],
            "fill",
            "Crab Billing Fixture",
        ),
        (&["combobox \"Country\""], "select", "US"),
        (&["textbox \"ZIP", "textbox \"Postal"], "fill", "94103"),
    ] {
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
