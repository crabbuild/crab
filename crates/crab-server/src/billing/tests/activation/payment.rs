use super::*;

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
        Err(crate::billing::Error::StripeStatus(402))
    ));
    (period, invoice, customer.id)
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL, Stripe test credentials and agent-browser"]
async fn stripe_invoice_action_survives_misordered_notifications_and_stale_payment_link() {
    let config = restoration::billing_config();
    let secret = std::fs::read_to_string(&config.stripe_webhook_secret_file).unwrap();
    let harness = Harness::with_billing(config).await;
    let (organization, actor, _) = organizations::bootstrap(&harness).await;
    let owner = harness.login().await;
    let (period, invoice, _) = declined_payment(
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
    let browser = Browser::new("authentication");
    let page = format!(
        "{}/-/organizations/{organization}?tab=billing",
        harness.origin
    );
    browser.run(&["open", &page]).await;
    browser.sign_in().await;
    browser
        .run(&["wait", "--text", "Payment requires action"])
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
    browser.run(&["wait", "--text", "Confirm payment"]).await;
    // The nested Stripe simulator exposes the challenge frame but not its
    // controls to the outer page. Tab past Fail to Complete in test mode.
    tokio::time::timeout(std::time::Duration::from_secs(25), async {
        loop {
            let screen = browser.run(&["snapshot"]).await;
            if screen.contains("Iframe \"3DS Challenge\"")
                && screen.contains("Secure card authentication frame")
            {
                break;
            }
            if let Some(confirm) = checkout_reference(&screen, &["button \"Confirm payment\""]) {
                browser.run(&["focus", &confirm]).await;
                browser.run(&["press", "Enter"]).await;
                // A visible Confirm can precede hydration. Retry only while
                // Stripe still offers that action for this test invoice.
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("Stripe's 3DS simulator did not load");
    // The nested cross-origin simulator loads after the frame appears.
    // Its buttons are absent from the accessibility tree and the page
    // keeps polling during the challenge, so network idle can never arrive.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    browser.run(&["press", "Tab"]).await;
    browser.run(&["press", "Tab"]).await;
    browser.run(&["press", "Enter"]).await;
    browser.run(&["wait", "--text", "Invoice paid"]).await;
    drop(browser);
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

#[tokio::test]
#[ignore = "requires disposable PostgreSQL, Stripe test credentials and agent-browser"]
async fn owner_replaces_the_default_payment_method_in_stripe_portal() {
    let harness = restoration::billing_harness().await;
    let billing = harness.server.billing.as_ref().unwrap();
    let (organization, actor, _) = organizations::bootstrap(&harness).await;
    let (_, invoice, customer) =
        declined_payment(&harness, organization, actor, "pm_card_chargeCustomerFail").await;
    billing.refresh_invoice(&invoice).await.unwrap();
    let customer_path = format!("customers/{customer}");
    let default_method = || async {
        let record: Value = billing.stripe.get(&customer_path).await.unwrap();
        assert_eq!(record["livemode"], false);
        record["invoice_settings"]["default_payment_method"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let original = default_method().await;
    let browser = Browser::new("billing-portal");
    let page = format!(
        "{}/-/organizations/{organization}?tab=billing",
        harness.origin
    );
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
            "Manage payment details",
        ])
        .await;
    for label in ["link \"Wallet\"", "link \"Add payment method\""] {
        let control = hosted_control(&browser, &[label]).await;
        browser.run(&["click", &control]).await;
    }
    enter_test_payment_method(&browser, None).await;
    let screen = browser.run(&["snapshot", "-i"]).await;
    let checkbox = screen
        .lines()
        .find(|line| line.contains("checkbox \"Use as default payment method\""))
        .unwrap();
    if !checkbox.contains("checked=true") {
        let reference = checkout_reference(checkbox, &["Use as default payment method"]).unwrap();
        browser.run(&["click", &reference]).await;
    }
    let save = hosted_control(
        &browser,
        &[
            "button \" Add payment method\"",
            "button \"Add payment method\"",
        ],
    )
    .await;
    browser.run(&["focus", &save]).await;
    browser.run(&["press", "Enter"]).await;
    let replacement = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let updated = default_method().await;
            if updated != original {
                break updated;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    })
    .await
    .expect("Portal did not change the default method");
    let method: Value = billing
        .stripe
        .get(&format!("payment_methods/{replacement}"))
        .await
        .unwrap();
    assert_eq!(method["customer"], customer);
    assert_eq!(method["card"]["last4"], "4242");
    // Retry the original invoice without an explicit card so Stripe must
    // use the new customer default. Reconcile from Stripe before checking Crab.
    let _: Id = billing
        .stripe
        .post(&format!("invoices/{invoice}/pay"), None, &[])
        .await
        .unwrap();
    billing.refresh_invoice(&invoice).await.unwrap();
    let intent = fixture_payment_intent(billing, &invoice).await;
    let payment: Value = billing
        .stripe
        .get(&format!("payment_intents/{intent}"))
        .await
        .unwrap();
    assert_eq!(payment["payment_method"], replacement);
    browser.run(&["open", &page]).await;
    browser.run(&["wait", "--text", "paid"]).await;
    assert!(
        !browser
            .run(&["snapshot"])
            .await
            .contains("Payment attempt failed")
    );
    drop(browser);
    harness.close().await;
}
