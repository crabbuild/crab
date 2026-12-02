use super::*;
use crate::tests::auth_state::{DelayedAuth, PausedPut};
use tokio::sync::oneshot;

fn gate(
    slot: &std::sync::Mutex<Option<PausedPut>>,
    path: ObjectPath,
) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (entered, observed) = oneshot::channel();
    let (release, wait) = oneshot::channel();
    *slot.lock().unwrap() = Some(PausedPut {
        path,
        entered,
        release: wait,
    });
    (observed, release)
}
async fn entered(observed: oneshot::Receiver<()>) {
    tokio::time::timeout(std::time::Duration::from_secs(10), observed)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn activation_and_cancellation_use_the_original_cas_in_both_winner_orders() {
    for activation_wins in [false, true] {
        let store = Arc::new(DelayedAuth::default());
        let h = Harness::with_ci_key_store(
            "credential-cas",
            None,
            crab_storage::Store::new(store.clone()),
        )
        .await;
        let cookie = h.login().await;
        let session = actor(&h, &cookie).await;
        let auth = h.server.auth.as_ref().unwrap();
        let request = input(&session);
        let id = auth
            .credential_id(
                &authority::identity_key(&session.identity),
                Family::PersonalToken,
                request.request_id,
            )
            .unwrap();
        let path = auth.state.primary_path(Family::PersonalToken, id);
        let (observed, release) = gate(&store.next, path.clone());
        let server = h.server.clone();
        let original = session.clone();
        let captured = request.clone();
        let issuance = tokio::spawn(async move {
            server
                .auth
                .as_ref()
                .unwrap()
                .issue_credential(&original.identity, &original, captured, material)
                .await
        });
        entered(observed).await;
        if activation_wins {
            let (observed_cancel, release_cancel) = gate(&store.next, path);
            let server = h.server.clone();
            let current = session.clone();
            let captured = request.clone();
            let cancellation = tokio::spawn(async move {
                server
                    .auth
                    .as_ref()
                    .unwrap()
                    .cancel_credential(&current.identity, &current, &captured)
                    .await
            });
            entered(observed_cancel).await;
            release.send(()).unwrap();
            assert!(matches!(
                issuance.await.unwrap().unwrap(),
                authority::Creation::Issued(_)
            ));
            release_cancel.send(()).unwrap();
            assert_eq!(
                cancellation.await.unwrap().unwrap().state,
                CredentialRequestState::Revoked
            );
        } else {
            assert_eq!(
                auth.cancel_credential(&session.identity, &session, &request)
                    .await
                    .unwrap()
                    .state,
                CredentialRequestState::Cancelled
            );
            release.send(()).unwrap();
            assert!(matches!(
                issuance.await.unwrap(),
                Err(AuthError::CredentialUncertain(_))
            ));
        }
        let (primary, _) = auth
            .state
            .primary(Family::PersonalToken, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(primary.outbox.len(), if activation_wins { 2 } else { 0 });
        assert!(
            auth.state
                .live_credential(auth.issuer(), Family::PersonalToken, id)
                .await
                .unwrap()
                .is_none()
        );
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn late_unknown_index_and_material_puts_cannot_cross_a_cancelled_primary() {
    for material_put in [false, true] {
        let store = Arc::new(DelayedAuth::default());
        let h = Harness::with_ci_key_store(
            "credential-late-put",
            None,
            crab_storage::Store::new(store.clone()),
        )
        .await;
        let cookie = h.login().await;
        let session = actor(&h, &cookie).await;
        let auth = h.server.auth.as_ref().unwrap();
        let request = input(&session);
        let target = authority::identity_key(&session.identity);
        let id = auth
            .credential_id(&target, Family::PersonalToken, request.request_id)
            .unwrap();
        let paused = if material_put {
            auth.state.material_path(Family::PersonalToken, id)
        } else {
            auth.state.index_path(&target, Family::PersonalToken)
        };
        let (observed, release) = gate(&store.next_create, paused.clone());
        *store.fail_create_reply.lock().unwrap() = Some(paused);
        let server = h.server.clone();
        let current = session.clone();
        let captured = request.clone();
        let issuance = tokio::spawn(async move {
            server
                .auth
                .as_ref()
                .unwrap()
                .issue_credential(&current.identity, &current, captured, material)
                .await
        });
        entered(observed).await;
        auth.cancel_credential(&session.identity, &session, &request)
            .await
            .unwrap();
        auth.state
            .cleanup_credential(Family::PersonalToken, id)
            .await
            .unwrap();
        release.send(()).unwrap();
        assert!(issuance.await.unwrap().is_err());
        assert_eq!(
            auth.credential_status(&session.identity, &request)
                .await
                .unwrap()
                .state,
            CredentialRequestState::Cancelled
        );
        assert!(
            auth.state
                .live_credential(auth.issuer(), Family::PersonalToken, id)
                .await
                .unwrap()
                .is_none()
        );
        auth.state
            .cleanup_credential(Family::PersonalToken, id)
            .await
            .unwrap();
        assert!(
            auth.state
                .index(&target, Family::PersonalToken)
                .await
                .unwrap()
                .is_none_or(|(index, _)| !index.ids.contains(&id))
        );
        assert!(
            auth.state
                .primary(Family::PersonalToken, id)
                .await
                .unwrap()
                .is_some()
        );
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn index_revision_prevents_empty_aba_and_recreated_generation_denies_old_grants() {
    let h = Harness::with_ci_key("credential-index-generation").await;
    let cookie = h.login().await;
    let session = actor(&h, &cookie).await;
    let auth = h.server.auth.as_ref().unwrap();
    let target = authority::identity_key(&session.identity);
    auth.state
        .ensure_index(&target, Family::PersonalToken)
        .await
        .unwrap();
    let (old, old_etag) = auth
        .state
        .index(&target, Family::PersonalToken)
        .await
        .unwrap()
        .unwrap();
    let authority::Creation::Issued(created) = auth
        .issue_credential(&session.identity, &session, input(&session), material)
        .await
        .unwrap()
    else {
        panic!("not issued");
    };
    auth.delete_credential(
        &session.identity,
        &session,
        Family::PersonalToken,
        created.summary.id,
    )
    .await
    .unwrap();
    h.drain_account_audit().await;
    let (empty, _) = auth
        .state
        .index(&target, Family::PersonalToken)
        .await
        .unwrap()
        .unwrap();
    assert!(empty.ids.is_empty());
    assert!(empty.revision > old.revision);
    assert_eq!(empty.generation, old.generation);
    assert!(matches!(
        auth.state
            .store
            .update(
                &auth.state.index_path(&target, Family::PersonalToken),
                old.bytes().unwrap(),
                old_etag
            )
            .await,
        Err(StorageError::StateConflict { .. })
    ));
    let request = input(&session);
    let authority::Creation::Issued(active) = auth
        .issue_credential(&session.identity, &session, request.clone(), material)
        .await
        .unwrap()
    else {
        panic!("not issued");
    };
    auth.state
        .store
        .delete(&auth.state.index_path(&target, Family::PersonalToken))
        .await
        .unwrap();
    assert!(matches!(
        auth.credential_status(&session.identity, &request).await,
        Err(AuthError::CredentialIntegrity)
    ));
    let generation = auth
        .state
        .reserve_index(&target, Family::PersonalToken, active.summary.id)
        .await
        .unwrap();
    assert_ne!(generation, empty.generation);
    assert!(matches!(
        auth.state
            .live_credential(auth.issuer(), Family::PersonalToken, active.summary.id)
            .await,
        Err(AuthError::CredentialIntegrity)
    ));
    h.close().await;
}
