use super::*;
use crate::tests::http::{Harness, browser::Browser};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use reqwest::Method;
use serde_json::{Value, json};
use tokio::{sync::Mutex, task::JoinHandle};
use uuid::Uuid;

mod connection_consent;
mod issue_transfers;

const SETTINGS: &str = "/api/notifications/email";
const REPOSITORY: &str = "/api/repos/team/private";

#[tokio::test]
async fn organization_invitation_mail_requires_a_current_offer_and_opt_in() {
    let (endpoint, messages, receiver) = test_provider().await;
    let h = Harness::with_notification_email(false, endpoint).await;
    let (organization, _, actor) = crate::tests::http::organizations::bootstrap(&h).await;
    let alice = h.login().await;
    let bob = member(&h, "bob@example.test", true).await;
    let settings = h.json(SETTINGS, &bob).await;
    save(&h, &bob, true, &settings["version"]).await;
    let path = format!("/api/organizations/{organization}/invitations/{actor}");
    let cells = h.server.cells().unwrap();
    h.write(
        Method::PUT,
        &path,
        &alice,
        json!({"version":0,"role":"member"}),
    )
    .await
    .error_for_status()
    .unwrap();
    assert!(
        invitations::reconcile(&h.server, &cells, None)
            .await
            .unwrap()
            .is_none()
    );
    h.write(Method::DELETE, &path, &alice, json!({"version":1}))
        .await
        .error_for_status()
        .unwrap();
    assert!(tick(&h).await);
    assert!(messages.lock().await.is_empty());
    h.write(
        Method::PUT,
        &path,
        &alice,
        json!({"version":2,"role":"member"}),
    )
    .await
    .error_for_status()
    .unwrap();
    invitations::reconcile(&h.server, &cells, None)
        .await
        .unwrap();
    invitations::reconcile(&h.server, &cells, None)
        .await
        .unwrap();
    assert!(tick(&h).await);
    assert!(!tick(&h).await);
    let sent = messages.lock().await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["to"], json!(["bob@example.test"]));
    let text = sent[0].1["text"].as_str().unwrap();
    assert!(text.contains("tab=organization-invitations"));
    assert!(!text.contains("Crab engineering") && !text.contains(&organization.to_string()));
    drop(sent);
    receiver.abort();
    h.close().await;
}

pub(in crate::server) type Messages = Arc<Mutex<Vec<(String, Value)>>>;

pub(in crate::server) async fn test_provider() -> (Url, Messages, JoinHandle<()>) {
    async fn receive(
        State(messages): State<Messages>,
        headers: HeaderMap,
        Json(data): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        let key = headers["idempotency-key"].to_str().unwrap().to_owned();
        assert_eq!(headers[header::AUTHORIZATION], "Bearer fixture-mail-key");
        messages.lock().await.push((key, data));
        (StatusCode::OK, Json(json!({"id": "email-id"})))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint =
        Url::parse(&format!("http://{}/emails", listener.local_addr().unwrap())).unwrap();
    let messages = Messages::default();
    let app = Router::new()
        .route("/emails", post(receive))
        .with_state(messages.clone());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (endpoint, messages, task)
}

async fn member(h: &Harness, address: &str, verified: bool) -> String {
    *h.provider.mode.lock().await = "member".into();
    *h.provider.claims.lock().await = json!({
        "email": address, "email_verified": verified
    })
    .as_object()
    .unwrap()
    .clone();
    h.login().await
}

async fn save(h: &Harness, cookie: &str, enabled: bool, version: &Value) -> Value {
    h.write(
        Method::PUT,
        SETTINGS,
        cookie,
        json!({"enabled": enabled, "version": version}),
    )
    .await
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap()
}

async fn handle(h: &Harness, bob: &str) {
    h.write(
        Method::POST,
        "/api/profile",
        bob,
        json!({"request_id":Uuid::now_v7(),"handle":"bob","name":"Bob"}),
    )
    .await
    .error_for_status()
    .unwrap();
}

async fn mention(h: &Harness, alice: &str, title: &str) {
    h.write(
        Method::POST,
        &format!("{REPOSITORY}/issues"),
        alice,
        json!({"request_id":Uuid::now_v7(),"title":title,"body":"Please review, @bob."}),
    )
    .await
    .error_for_status()
    .unwrap();
    h.deliver_notifications("team", "private").await;
}

async fn tick(h: &Harness) -> bool {
    deliver_next(
        &h.server,
        &h.server.cells().unwrap(),
        h.server.email.as_ref().unwrap(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn verified_email_requires_opt_in_and_new_addresses_disable_queued_delivery() {
    let (endpoint, messages, receiver) = test_provider().await;
    let h = Harness::with_notification_email(false, endpoint).await;
    let alice = h.login().await;
    let bob = member(&h, "bob@example.test", true).await;
    handle(&h, &bob).await;
    let defaults = h.json(SETTINGS, &bob).await;
    assert_eq!(defaults["enabled"], false);
    assert_eq!(defaults["address"], "bob@example.test");
    assert_eq!(h.json(SETTINGS, &alice).await["address"], Value::Null);

    mention(&h, &alice, "Before opt-in").await;
    assert!(!tick(&h).await);
    let enabled = save(&h, &bob, true, &defaults["version"]).await;
    assert_eq!(enabled["enabled"], true);
    let stale = h
        .write(
            Method::PUT,
            SETTINGS,
            &bob,
            json!({
                "enabled": false, "version": defaults["version"]
            }),
        )
        .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    mention(&h, &alice, "Queued with the first address").await;
    let bob_changed = member(&h, "new@example.test", true).await;
    let changed = h.json(SETTINGS, &bob_changed).await;
    assert_eq!(changed["address"], "new@example.test");
    assert_eq!(changed["enabled"], false);
    assert_ne!(changed["version"], enabled["version"]);
    assert!(tick(&h).await);
    assert!(messages.lock().await.is_empty());

    save(&h, &bob_changed, true, &changed["version"]).await;
    mention(&h, &alice, "Keep this issue private").await;
    assert!(tick(&h).await);
    assert!(!tick(&h).await);
    let sent = messages.lock().await.clone();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].0.starts_with("crab-notice/"));
    assert_eq!(sent[0].1["to"], json!(["new@example.test"]));
    let text = sent[0].1["text"].as_str().unwrap();
    assert!(text.contains(&format!("{}/-/notifications", h.origin)));
    assert!(!text.contains("Keep this issue private"));
    assert!(!text.contains("team/private"));

    let unverified = member(&h, "new@example.test", false).await;
    let cleared = h.json(SETTINGS, &unverified).await;
    assert_eq!(cleared["address"], Value::Null);
    assert_eq!(cleared["enabled"], false);
    receiver.abort();
    h.close().await;
}

#[tokio::test]
async fn github_sign_in_uses_only_the_verified_primary_email() {
    let (endpoint, _, receiver) = test_provider().await;
    let h = Harness::with_notification_email(true, endpoint).await;
    let session = h.login().await;
    let defaults = h.json(SETTINGS, &session).await;
    assert_eq!(defaults["address"], "primary@example.test");
    save(&h, &session, true, &defaults["version"]).await;
    *h.provider.mode.lock().await = "unverified-email".into();
    let session = h.login().await;
    let settings = h.json(SETTINGS, &session).await;
    assert_eq!(settings["address"], Value::Null);
    assert_eq!(settings["enabled"], false);
    receiver.abort();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires agent-browser and the built embedded UI; uses isolated OIDC, native Cells, and a local mail provider"]
async fn native_browser_opts_in_and_delivers_a_real_mention() {
    let (endpoint, messages, receiver) = test_provider().await;
    let h = Harness::with_notification_email(false, endpoint).await;
    let alice = h.login().await;
    let bob = member(&h, "bob@example.test", true).await;
    handle(&h, &bob).await;
    let worker = tokio::spawn(run(h.server.clone()));
    let browser = Browser::new("notification-email");
    browser
        .run(&["open", &format!("{}/-/notifications", h.origin)])
        .await;
    let click = async |role: &str, label: &str| {
        browser.run(&["wait", "--text", label]).await;
        browser
            .run(&["find", "role", role, "click", "--name", label, "--exact"])
            .await;
    };
    browser.sign_in().await;
    click("button", "Email settings").await;
    browser.run(&["wait", "--text", "bob@example.test"]).await;
    click("checkbox", "Send me notification emails").await;
    click("button", "Save preference").await;
    browser
        .run(&["wait", "--text", "Email notifications on"])
        .await;
    assert_eq!(h.json(SETTINGS, &bob).await["enabled"], true);
    mention(&h, &alice, "Browser email notification").await;
    tokio::time::timeout(Duration::from_secs(20), async {
        while messages.lock().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        messages.lock().await[0].1["to"],
        json!(["bob@example.test"])
    );
    browser.run(&["close"]).await;
    h.server.cancellation.cancel();
    worker.await.unwrap().unwrap();
    receiver.abort();
    h.close().await;
}

#[tokio::test]
async fn muted_and_revoked_repositories_suppress_already_queued_email() {
    let (endpoint, messages, receiver) = test_provider().await;
    let h = Harness::with_notification_email(false, endpoint).await;
    let alice = h.login().await;
    let bob = member(&h, "bob@example.test", true).await;
    handle(&h, &bob).await;
    let defaults = h.json(SETTINGS, &bob).await;
    save(&h, &bob, true, &defaults["version"]).await;

    let preference = format!("{REPOSITORY}/subscription");
    mention(&h, &alice, "Queued before mute").await;
    h.write(
        Method::PUT,
        &preference,
        &bob,
        json!({"mode":"muted","version":0}),
    )
    .await
    .error_for_status()
    .unwrap();
    assert!(tick(&h).await);
    assert!(messages.lock().await.is_empty());

    h.write(
        Method::PUT,
        &preference,
        &bob,
        json!({"mode":"direct","version":1}),
    )
    .await
    .error_for_status()
    .unwrap();
    mention(&h, &alice, "Queued before removing access").await;
    h.server
        .catalog()
        .unwrap()
        .set_members(
            "team",
            "private",
            vec![crate::RepositoryMember {
                account: h.account_id("alice-id").await,
                name: "Alice".into(),
                access: crate::RepositoryAccess::Admin,
            }],
            true,
        )
        .await
        .unwrap();
    assert!(tick(&h).await);
    assert!(messages.lock().await.is_empty());
    receiver.abort();
    h.close().await;
}

#[tokio::test]
#[ignore = "exercises the real 60-second re-delivery lease after losing the worker acknowledgement"]
async fn mail_recovery_reuses_provider_key_and_payload_after_lost_acknowledgement() {
    let (endpoint, messages, receiver) = test_provider().await;
    let h = Harness::with_notification_email(false, endpoint).await;
    let alice = h.login().await;
    let bob = member(&h, "bob@example.test", true).await;
    handle(&h, &bob).await;
    let defaults = h.json(SETTINGS, &bob).await;
    save(&h, &bob, true, &defaults["version"]).await;
    mention(&h, &alice, "Waiting for an acknowledgement").await;

    let cells = h.server.cells().unwrap();
    let job = app::command_output(
        cells
            .command::<ClaimMail>(Address::Directory, app::mutation_identity().unwrap(), ())
            .await,
    )
    .unwrap()
    .unwrap();
    let attempt = MailAttempt {
        id: job.id,
        attempt: job.attempt,
    };
    let to = app::query_output(
        cells
            .query::<MailDestination>(Address::Directory, None, attempt)
            .await,
    )
    .unwrap()
    .unwrap();
    assert!(
        h.server
            .email
            .as_ref()
            .unwrap()
            .send(&job, &to)
            .await
            .is_none()
    );
    // The provider accepted the first request. Simulate a stopped worker by
    // dropping the claim without acknowledging it in the Directory.
    assert!(!tick(&h).await);
    tokio::time::timeout(Duration::from_secs(70), async {
        while !tick(&h).await {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .unwrap();
    assert!(!tick(&h).await);
    let sent = messages.lock().await;
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], sent[1]);
    receiver.abort();
    h.close().await;
}

async fn ready_transfer_repository(h: &Harness) -> Uuid {
    let id = h.server.repositories.values()[0].id;
    let catalog = h.server.catalog().unwrap();
    catalog.mark_cell_ready(id).await.unwrap();
    catalog
        .set_members(
            "team",
            "private",
            vec![crate::RepositoryMember {
                account: h.account_id("alice-id").await,
                name: "Alice".into(),
                access: crate::RepositoryAccess::Admin,
            }],
            true,
        )
        .await
        .unwrap();
    id
}

async fn offer_to_bob(h: &Harness, alice: &str, repository: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    let result: Value = h
        .write(
            Method::POST,
            &format!("/api/repositories/{repository}/transfer"),
            alice,
            json!({
                "request_id":id,
                "recipient":{"kind":"account","handle":"bob"},
                "name":"private-destination-name",
                "version":0,
            }),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(result["id"], json!(id));
    id
}

async fn cancel_transfer(h: &Harness, alice: &str, offer: Uuid) {
    h.write(
        Method::PUT,
        &format!("/api/repository-transfers/{offer}"),
        alice,
        json!({"decision":"cancel"}),
    )
    .await
    .error_for_status()
    .unwrap();
}

async fn reconcile_transfers(h: &Harness) {
    // A fresh capture exercises restart and recovery after a lost queue reply.
    transfers::reconcile(&h.server, &h.server.cells().unwrap(), &mut None)
        .await
        .unwrap();
}

#[tokio::test]
async fn transfer_email_replay_preserves_opt_in_cancellation_and_delivery() {
    let (endpoint, messages, receiver) = test_provider().await;
    let h = Harness::with_notification_email(false, endpoint).await;
    let repository = ready_transfer_repository(&h).await;
    let alice = h.login().await;
    let bob = member(&h, "bob@example.test", true).await;
    handle(&h, &bob).await;

    let opted_out = offer_to_bob(&h, &alice, repository).await;
    reconcile_transfers(&h).await;
    assert!(!tick(&h).await);
    let defaults = h.json(SETTINGS, &bob).await;
    save(&h, &bob, true, &defaults["version"]).await;
    reconcile_transfers(&h).await;
    assert!(!tick(&h).await);
    cancel_transfer(&h, &alice, opted_out).await;

    let pending = offer_to_bob(&h, &alice, repository).await;
    reconcile_transfers(&h).await;
    cancel_transfer(&h, &alice, pending).await;
    assert!(tick(&h).await);
    assert!(messages.lock().await.is_empty());
    assert!(!tick(&h).await);

    offer_to_bob(&h, &alice, repository).await;
    reconcile_transfers(&h).await;
    reconcile_transfers(&h).await;
    assert!(tick(&h).await);
    reconcile_transfers(&h).await;
    assert!(!tick(&h).await);
    assert_eq!(messages.lock().await.len(), 1);
    receiver.abort();
    h.close().await;
}

#[tokio::test]
async fn email_worker_delivers_one_private_transfer_alert_to_the_verified_recipient() {
    let (endpoint, messages, receiver) = test_provider().await;
    let h = Harness::with_notification_email(false, endpoint).await;
    let repository = ready_transfer_repository(&h).await;
    let alice = h.login().await;
    let bob = member(&h, "bob@example.test", true).await;
    handle(&h, &bob).await;
    let settings = h.json(SETTINGS, &bob).await;
    save(&h, &bob, true, &settings["version"]).await;
    let offer = offer_to_bob(&h, &alice, repository).await;

    let worker = tokio::spawn(run(h.server.clone()));
    tokio::time::timeout(Duration::from_secs(20), async {
        while messages.lock().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    h.server.cancellation.cancel();
    worker.await.unwrap().unwrap();

    let sent = messages.lock().await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["to"], json!(["bob@example.test"]));
    assert_eq!(sent[0].1["subject"], "New repository transfer in Crab");
    let text = sent[0].1["text"].as_str().unwrap();
    assert!(text.contains(&format!("{}/-/notifications?tab=transfers", h.origin)));
    assert!(!text.contains("team/private"));
    assert!(!text.contains("private-destination-name"));
    assert!(!text.contains(&offer.to_string()));
    drop(sent);
    receiver.abort();
    h.close().await;
}

#[tokio::test]
async fn original_client_scim_deactivation_refuses_queued_mail_without_global_account_suspension() {
    use crate::tests::http::TEST_SCIM_TOKEN;
    let (endpoint, messages, receiver) = test_provider().await;
    let h = Harness::with_scim_notification_email(endpoint).await;
    let mut bob_resource = String::new();
    for (external, username) in [
        ("alice-id", "alice@example.test"),
        ("bob-id", "bob@example.test"),
    ] {
        let response = h.http.post(format!("{}/scim/v2/Users", h.origin)).bearer_auth(TEST_SCIM_TOKEN)
            .json(&json!({"schemas":["urn:ietf:params:scim:schemas:core:2.0:User"],"externalId":external,"userName":username,"active":true})).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let resource: Value = response.json().await.unwrap();
        if external == "bob-id" {
            bob_resource = resource["id"].as_str().unwrap().into();
        }
    }
    let alice = h.login().await;
    let bob = member(&h, "bob@example.test", true).await;
    let account: Uuid =
        serde_json::from_value(h.json("/api/session", &bob).await["account"].clone()).unwrap();
    handle(&h, &bob).await;
    let preference = h.json(SETTINGS, &bob).await;
    save(&h, &bob, true, &preference["version"]).await;
    mention(&h, &alice, "Queued before original-client deactivation").await;
    let disabled = h.http.patch(format!("{}/scim/v2/Users/{bob_resource}", h.origin)).bearer_auth(TEST_SCIM_TOKEN)
        .json(&json!({"schemas":["urn:ietf:params:scim:api:messages:2.0:PatchOp"],"Operations":[{"op":"replace","path":"active","value":false}]})).send().await.unwrap();
    assert_eq!(disabled.status(), StatusCode::OK);
    assert!(
        !h.server
            .auth
            .as_ref()
            .unwrap()
            .account_state(account)
            .await
            .unwrap()
            .suspended
    );
    assert!(tick(&h).await);
    assert!(messages.lock().await.is_empty());
    let consent = h
        .server
        .cells()
        .unwrap()
        .query::<GetConsent>(Address::Directory, None, account)
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(consent.binding.identity.identity.subject, "bob-id");
    assert_eq!(h.json("/api/session", &bob).await["authenticated"], false);
    receiver.abort();
    h.close().await;
}

#[tokio::test]
async fn closing_preparation_pauses_mail_claim_and_resume_uses_the_original_provider_key() {
    let (endpoint, messages, receiver) = test_provider().await;
    let h = Harness::with_notification_email(false, endpoint).await;
    let alice = h.login().await;
    let bob = member(&h, "bob@example.test", true).await;
    let account: Uuid =
        serde_json::from_value(h.json("/api/session", &bob).await["account"].clone()).unwrap();
    handle(&h, &bob).await;
    let settings = h.json(SETTINGS, &bob).await;
    save(&h, &bob, true, &settings["version"]).await;
    mention(&h, &alice, "Waiting for migration admission").await;
    let inbox = h.json("/api/notifications", &bob).await;
    let notice = inbox["items"][0]["updated"]["id"].as_str().unwrap();
    h.server.preparation.set_catalog(false);
    assert!(!tick(&h).await);
    assert!(messages.lock().await.is_empty());
    assert!(
        h.server
            .cells()
            .unwrap()
            .query::<MailPending>(Address::Directory, None, ())
            .await
            .unwrap()
            .output
    );
    h.server.preparation.set_catalog(true);
    assert!(tick(&h).await);
    assert!(!tick(&h).await);
    let messages = messages.lock().await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].0, format!("crab-notice/{account}/{notice}"));
    drop(messages);
    receiver.abort();
    h.close().await;
}
