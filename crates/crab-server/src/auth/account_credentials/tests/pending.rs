use super::*;
use crate::tests::auth_state::DelayedAuth;
use reqwest::Method;
use serde_json::{Value, json};

async fn lost_material_reply(
    h: &Harness,
    store: &DelayedAuth,
    session: &Session,
    input: Input,
) -> Primary {
    let auth = h.server.auth.as_ref().unwrap();
    let id = auth
        .credential_id(
            &authority::identity_key(&session.identity),
            input.scope.family(),
            input.request_id,
        )
        .unwrap();
    *store.fail_create_reply.lock().unwrap() =
        Some(auth.state.material_path(input.scope.family(), id));
    assert!(matches!(
        auth.issue_credential(&session.identity, session, input.clone(), material)
            .await,
        Err(AuthError::CredentialUncertain(_))
    ));
    let primary = auth
        .state
        .primary(input.scope.family(), id)
        .await
        .unwrap()
        .unwrap()
        .0;
    assert_eq!(primary.phase, CredentialRequestState::Pending);
    primary
}

#[tokio::test(flavor = "multi_thread")]
async fn all_pending_reservations_are_readable_and_known_id_cancel_releases_capacity() {
    let store = Arc::new(DelayedAuth::default());
    let h = Harness::with_ci_key_store(
        "pending-inventory",
        None,
        crab_storage::Store::new(store.clone()),
    )
    .await;
    let cookie = h.login().await;
    let session = actor(&h, &cookie).await;
    let auth = h.server.auth.as_ref().unwrap();
    let mut primaries = Vec::new();
    for _ in 0..50 {
        primaries.push(lost_material_reply(&h, &store, &session, input(&session)).await);
    }
    assert!(matches!(
        auth.issue_credential(&session.identity, &session, input(&session), |_| panic!(
            "overflow generated material"
        ))
        .await,
        Err(AuthError::CredentialCapacity)
    ));
    let target = authority::identity_key(&session.identity);
    let before = auth
        .state
        .store
        .get_with_etag_bounded(
            &auth.state.index_path(&target, Family::PersonalToken),
            MAX_INDEX as u64,
        )
        .await
        .unwrap();
    let inventory = h.json("/api/personal-access-tokens", &cookie).await;
    assert_eq!(inventory["state"], "ready");
    assert!(inventory["items"].as_array().unwrap().is_empty());
    let pending = inventory["pending"].as_array().unwrap();
    let ids: std::collections::BTreeSet<_> = pending
        .iter()
        .map(|row| Uuid::parse_str(row["id"].as_str().unwrap()).unwrap())
        .collect();
    assert_eq!(ids, primaries.iter().map(|primary| primary.id).collect());
    for row in pending {
        assert_eq!(row.as_object().unwrap().len(), 6);
        assert_eq!(row["scopes"], json!(["repo"]));
        assert_eq!(row["expired"], false);
    }
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(
                &auth.state.index_path(&target, Family::PersonalToken),
                MAX_INDEX as u64
            )
            .await
            .unwrap(),
        before
    );
    for primary in &primaries {
        assert!(
            auth.state
                .primary(Family::PersonalToken, primary.id)
                .await
                .unwrap()
                .unwrap()
                .0
                == *primary
        );
    }
    // The inventory CID suffices after the browser's issuance checkpoint is
    // lost. Cancellation must free never-issued capacity without a sink ACK.
    let id = primaries[0].id;
    let response = h
        .write(
            Method::DELETE,
            &format!("/api/personal-access-tokens/{id}"),
            &cookie,
            json!({}),
        )
        .await;
    assert_eq!(response.status(), reqwest::StatusCode::NO_CONTENT);
    let terminal = auth
        .state
        .primary(Family::PersonalToken, id)
        .await
        .unwrap()
        .unwrap()
        .0;
    assert_eq!(terminal.phase, CredentialRequestState::Cancelled);
    assert!(terminal.outbox.is_empty());
    assert!(
        !auth
            .state
            .index(&target, Family::PersonalToken)
            .await
            .unwrap()
            .unwrap()
            .0
            .ids
            .contains(&id)
    );
    assert!(matches!(
        auth.issue_credential(&session.identity, &session, input(&session), material)
            .await
            .unwrap(),
        authority::Creation::Issued(_)
    ));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_pending_inventory_is_read_only_and_status_or_discovery_cancels_without_issue_events()
 {
    for discovery in [false, true] {
        let store = Arc::new(DelayedAuth::default());
        let h = Harness::with_ci_key_store(
            "pending-expiry",
            None,
            crab_storage::Store::new(store.clone()),
        )
        .await;
        let cookie = h.login().await;
        let session = actor(&h, &cookie).await;
        let auth = h.server.auth.as_ref().unwrap();
        let captured = input(&session);
        let mut primary = lost_material_reply(&h, &store, &session, captured.clone()).await;
        let (_, checkpoint) = auth
            .state
            .primary(Family::PersonalToken, primary.id)
            .await
            .unwrap()
            .unwrap();
        // A complete historical Pending admission, including its reserved ID,
        // exercises expiry without inventing any issuance or browser revocation.
        let facts = primary.facts.as_mut().unwrap();
        facts.created_at -= 31 * DAY;
        facts.expires_at -= 31 * DAY;
        auth.state
            .store
            .update(
                &auth.state.primary_path(primary.family, primary.id),
                primary.bytes().unwrap(),
                checkpoint,
            )
            .await
            .unwrap();
        let before = auth
            .state
            .primary(primary.family, primary.id)
            .await
            .unwrap()
            .unwrap();
        let inventory = h.json("/api/personal-access-tokens", &cookie).await;
        assert_eq!(inventory["pending"][0]["expired"], true);
        let after = auth
            .state
            .primary(primary.family, primary.id)
            .await
            .unwrap()
            .unwrap();
        assert!(after.0 == before.0 && after.1 == before.1);
        if discovery {
            h.drain_account_audit().await;
        } else {
            let response = h.write(Method::POST, "/api/personal-access-tokens/requests/status", &cookie, json!({"name":captured.name,"scopes":["repo"],"expires_in_days":captured.expires_in_days,"request_id":captured.request_id,"expected_sign_in_id":captured.expected_sign_in_id})).await;
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            assert_eq!(
                response.json::<Value>().await.unwrap()["state"],
                "cancelled"
            );
        }
        let terminal = auth
            .state
            .primary(primary.family, primary.id)
            .await
            .unwrap()
            .unwrap()
            .0;
        assert_eq!(terminal.phase, CredentialRequestState::Cancelled);
        assert!(terminal.outbox.is_empty());
        assert!(
            matches!(terminal.cancellation, Some(Cancellation::Ineligible(ref denial)) if denial.reason == audit::CredentialRevocation::Expired)
        );
        let mut malformed = terminal.clone();
        malformed.facts = None;
        assert!(malformed.bytes().is_err());
        malformed.facts = terminal.facts.clone();
        if let Some(Cancellation::Ineligible(cause)) = malformed.cancellation.as_mut() {
            cause.reason = audit::CredentialRevocation::Explicit;
        }
        assert!(malformed.bytes().is_err());
        assert!(
            !auth
                .state
                .index(&primary.target, primary.family)
                .await
                .unwrap()
                .unwrap()
                .0
                .ids
                .contains(&primary.id)
        );
        assert_eq!(
            h.json("/api/session", &cookie).await["sign_in_id"],
            json!(session.sign_in_id)
        );
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_admission_survives_browser_logout_and_a_new_sign_in_can_fence_its_known_id() {
    let store = Arc::new(DelayedAuth::default());
    let h = Harness::with_ci_key_store(
        "pending-sign-out",
        None,
        crab_storage::Store::new(store.clone()),
    )
    .await;
    let cookie = h.login().await;
    let original = actor(&h, &cookie).await;
    let primary = lost_material_reply(&h, &store, &original, input(&original)).await;
    let auth = h.server.auth.as_ref().unwrap();
    *h.provider.mode.lock().await = "member".into();
    let foreign_cookie = h.login().await;
    assert_eq!(
        h.json("/api/personal-access-tokens", &foreign_cookie).await["state"],
        "missing"
    );
    let response = h
        .write(
            Method::DELETE,
            &format!("/api/personal-access-tokens/{}", primary.id),
            &foreign_cookie,
            json!({}),
        )
        .await;
    assert_eq!(response.status(), reqwest::StatusCode::NO_CONTENT);
    assert!(
        auth.state
            .primary(primary.family, primary.id)
            .await
            .unwrap()
            .unwrap()
            .0
            == primary
    );
    h.provider.mode.lock().await.clear();
    auth.remove_session(original.session_key).await.unwrap();
    let cookie = h.login().await;
    let current = actor(&h, &cookie).await;
    assert_ne!(current.sign_in_id, original.sign_in_id);
    assert!(
        auth.state
            .primary(primary.family, primary.id)
            .await
            .unwrap()
            .unwrap()
            .0
            == primary
    );
    assert_eq!(
        h.json("/api/personal-access-tokens", &cookie).await["pending"][0]["id"],
        json!(primary.id)
    );
    let response = h
        .write(
            Method::DELETE,
            &format!("/api/personal-access-tokens/{}", primary.id),
            &cookie,
            json!({}),
        )
        .await;
    assert_eq!(response.status(), reqwest::StatusCode::NO_CONTENT);
    let terminal = auth
        .state
        .primary(primary.family, primary.id)
        .await
        .unwrap()
        .unwrap()
        .0;
    assert!(
        matches!(terminal.cancellation, Some(Cancellation::Browser(ref cause)) if cause.sign_in_id == current.sign_in_id)
    );
    assert!(terminal.outbox.is_empty());
    h.close().await;
}

#[test]
fn cancellation_causes_preserve_browser_bytes_and_reject_mixed_authority() {
    let sid = Uuid::new_v4();
    let browser = json!({"sign_in_id":sid,"at_ms":1000});
    let cause: Cancellation = serde_json::from_value(browser.clone()).unwrap();
    assert_eq!(serde_json::to_value(cause).unwrap(), browser);
    for invalid in [
        json!({"sign_in_id":sid,"at_ms":1000,"reason":"expired"}),
        json!({"reason":"expired","at_ms":1000,"unknown":true}),
    ] {
        assert!(serde_json::from_value::<Cancellation>(invalid).is_err());
    }
}
