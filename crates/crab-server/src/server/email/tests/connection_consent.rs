use super::*;
use crate::{
    RepositoryAccess, RepositoryMember,
    app::mutation_identity,
    cells::directory::{
        identities::{self, GetBinding, OperatorChange, OperatorSetBinding},
        notifications::email::ConsentSource,
    },
};

async fn account(h: &Harness, cookie: &str) -> Uuid {
    serde_json::from_value(h.json("/api/session", cookie).await["account"].clone()).unwrap()
}
async fn grant(h: &Harness, account: Uuid) {
    let repo = &h.server.repositories.values()[0];
    let mut members = repo.config.members.clone();
    members.push(RepositoryMember {
        account,
        name: "Email recipient".into(),
        access: RepositoryAccess::Read,
    });
    h.server
        .catalog()
        .unwrap()
        .set_members("team", "private", members, true)
        .await
        .unwrap();
}
async fn mention_account(h: &Harness, alice: &str, title: &str) {
    h.write(Method::POST,&format!("{REPOSITORY}/issues"),alice,
        json!({"request_id":Uuid::now_v7(),"title":title,"body":"Please review, @email-recipient."}))
        .await.error_for_status().unwrap();
    h.deliver_notifications("team", "private").await;
}
async fn source(h: &Harness) -> crate::auth::connections::RuntimeSnapshot {
    let client = h.server.auth.as_ref().unwrap().original_client().clone();
    h.configure_connection(crate::tests::http::distinct_application(client))
        .await
}
async fn link(h: &Harness, snapshot: &crate::auth::connections::RuntimeSnapshot, account: Uuid) {
    let cells = h.server.cells().unwrap();
    let original = h
        .server
        .auth
        .as_ref()
        .unwrap()
        .original_identity("bob-id")
        .await
        .unwrap();
    // Explicit private operator fixture links this proven second connection.
    // Equal claims/email never select or attach an existing account in login.
    let result = cells
        .command::<OperatorSetBinding>(
            Address::Directory,
            mutation_identity().unwrap(),
            OperatorChange {
                actor: h.account_id("alice-id").await,
                connection_version: snapshot.draft_version,
                account,
                identity: identities::Identity {
                    connection: snapshot.connection,
                    identity: original.identity,
                },
                expected_version: 0,
                active: true,
                reason: "Explicitly link the email fixture account".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(result, identities::Outcome::Applied(_)));
}
async fn profile(h: &Harness, cookie: &str) {
    h.write(
        Method::POST,
        "/api/profile",
        cookie,
        json!({"request_id":Uuid::now_v7(),"handle":"email-recipient","name":"Email recipient"}),
    )
    .await
    .error_for_status()
    .unwrap();
}

#[tokio::test]
async fn equal_claims_and_email_keep_accounts_separate_and_explicit_link_requires_new_opt_in() {
    let (endpoint, messages, receiver) = test_provider().await;
    let h = Harness::with_notification_email(false, endpoint).await;
    let alice = h.login().await;
    let original = member(&h, "same@example.test", true).await;
    let original_account = account(&h, &original).await;
    let original_settings = h.json(SETTINGS, &original).await;
    let original_settings = save(&h, &original, true, &original_settings["version"]).await;
    let second = source(&h).await;
    let independent = h.login_connection(second.connection).await;
    let recipient = account(&h, &independent).await;
    assert_ne!(recipient, original_account);
    assert_eq!(h.json(SETTINGS, &original).await, original_settings);
    assert_eq!(
        h.json(SETTINGS, &independent).await["address"],
        "same@example.test"
    );
    profile(&h, &independent).await;
    grant(&h, recipient).await;
    let settings = h.json(SETTINGS, &independent).await;
    save(&h, &independent, true, &settings["version"]).await;
    mention_account(
        &h,
        &alice,
        "Queued before a different approved sign-in source",
    )
    .await;
    let third = source(&h).await;
    link(&h, &third, recipient).await;
    let linked = h.login_connection(third.connection).await;
    assert_eq!(account(&h, &linked).await, recipient);
    let changed = h.json(SETTINGS, &linked).await;
    assert_eq!(changed["address"], "same@example.test");
    assert_eq!(changed["enabled"], false);
    assert!(tick(&h).await);
    assert!(messages.lock().await.is_empty());
    save(&h, &linked, true, &changed["version"]).await;
    mention_account(&h, &alice, "Fresh opt-in after explicit account link").await;
    assert!(tick(&h).await);
    let sent = messages.lock().await.clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["to"], json!(["same@example.test"]));
    assert!(sent[0].0.contains(&recipient.to_string()));
    receiver.abort();
    h.close().await;
}

#[tokio::test]
async fn stopped_or_retired_binding_cannot_resume_captured_consent_or_old_jobs() {
    let (endpoint, messages, receiver) = test_provider().await;
    let h = Harness::with_notification_email(false, endpoint).await;
    let alice = h.login().await;
    *h.provider.mode.lock().await = "member".into();
    *h.provider.claims.lock().await =
        json!({"email":"recipient@example.test","email_verified":true})
            .as_object()
            .unwrap()
            .clone();
    let selected = source(&h).await;
    let cookie = h.login_connection(selected.connection).await;
    let recipient = account(&h, &cookie).await;
    profile(&h, &cookie).await;
    grant(&h, recipient).await;
    let settings = h.json(SETTINGS, &cookie).await;
    save(&h, &cookie, true, &settings["version"]).await;
    mention_account(&h, &alice, "Queued before connection stop").await;
    h.disable_connection(selected.connection).await;
    let cells = h.server.cells().unwrap();
    assert!(
        cells
            .query::<GetConsent>(Address::Directory, None, recipient)
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert!(tick(&h).await);
    assert!(messages.lock().await.is_empty());
    h.activate_tested_connection(selected.connection, selected.test)
        .await;
    assert!(
        cells
            .query::<GetConsent>(Address::Directory, None, recipient)
            .await
            .unwrap()
            .output
            .is_none()
    );
    let fresh = h.login_connection(selected.connection).await;
    let settings = h.json(SETTINGS, &fresh).await;
    assert_eq!(settings["enabled"], false);
    save(&h, &fresh, true, &settings["version"]).await;
    let consent = cells
        .query::<GetConsent>(Address::Directory, None, recipient)
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(matches!(&consent.source, ConsentSource::Connection { .. }));
    mention_account(&h, &alice, "Queued before binding retirement").await;
    let operator = h.account_id("alice-id").await;
    let retired = cells
        .command::<OperatorSetBinding>(
            Address::Directory,
            mutation_identity().unwrap(),
            OperatorChange {
                actor: operator,
                connection_version: selected.draft_version,
                account: recipient,
                identity: consent.binding.identity.clone(),
                expected_version: consent.binding.version,
                active: false,
                reason: "Retire exact email binding".into(),
            },
        )
        .await
        .unwrap()
        .output;
    let identities::Outcome::Applied(retired) = retired else {
        panic!("binding retirement failed")
    };
    assert!(!retired.active);
    assert!(
        cells
            .query::<GetConsent>(Address::Directory, None, recipient)
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert!(tick(&h).await);
    assert!(messages.lock().await.is_empty());
    cells
        .command::<OperatorSetBinding>(
            Address::Directory,
            mutation_identity().unwrap(),
            OperatorChange {
                actor: operator,
                connection_version: selected.draft_version,
                account: recipient,
                identity: retired.identity,
                expected_version: retired.version,
                active: true,
                reason: "Explicitly resume fixture binding".into(),
            },
        )
        .await
        .unwrap();
    assert!(
        cells
            .query::<GetConsent>(Address::Directory, None, recipient)
            .await
            .unwrap()
            .output
            .is_none()
    );
    let binding = cells
        .query::<GetBinding>(Address::Directory, None, retired.id)
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(binding.incarnation > consent.binding.incarnation);
    receiver.abort();
    h.close().await;
}

#[tokio::test]
async fn global_hold_resume_never_promotes_consent_to_new_lifecycle_revisions() {
    let (endpoint, messages, receiver) = test_provider().await;
    let h = Harness::with_notification_email(false, endpoint).await;
    let alice = h.login().await;
    let bob = member(&h, "bob@example.test", true).await;
    handle(&h, &bob).await;
    let recipient = account(&h, &bob).await;
    let settings = h.json(SETTINGS, &bob).await;
    save(&h, &bob, true, &settings["version"]).await;
    mention(&h, &alice, "Queued before independent account hold").await;
    let auth = h.server.auth.as_ref().unwrap();
    let current = auth.account_state(recipient).await.unwrap();
    let held = auth
        .set_account_suspended(recipient, current.revision, true)
        .await
        .unwrap();
    auth.set_account_suspended(recipient, held.revision, false)
        .await
        .unwrap();
    assert!(tick(&h).await);
    assert!(messages.lock().await.is_empty());
    assert_eq!(h.json("/api/session", &bob).await["authenticated"], false);
    let fresh = member(&h, "bob@example.test", true).await;
    let settings = h.json(SETTINGS, &fresh).await;
    assert_eq!(settings["enabled"], false);
    save(&h, &fresh, true, &settings["version"]).await;
    mention(&h, &alice, "Fresh consent after account resume").await;
    assert!(tick(&h).await);
    assert_eq!(messages.lock().await.len(), 1);
    receiver.abort();
    h.close().await;
}
