use super::*;
use crate::tests::auth_state::{DelayedAuth, PausedGet, PausedPut};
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

/// Stop the next read of `path` before it reaches the store.
fn pause_read(
    store: &DelayedAuth,
    path: ObjectPath,
) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (entered, observed) = oneshot::channel();
    let (resume, release) = oneshot::channel();
    *store.next_get.lock().unwrap() = Some(PausedGet {
        path,
        entered,
        release,
    });
    (observed, resume)
}

async fn entered(observed: oneshot::Receiver<()>) {
    tokio::time::timeout(std::time::Duration::from_secs(10), observed)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn activation_and_cancellation_use_the_original_cas_in_both_winner_orders() {
    for (activation_wins, maintenance) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let store = Arc::new(DelayedAuth::default());
        let h =
            Harness::with_ci_key_store("credential-cas", crab_storage::Store::new(store.clone()))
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
        if maintenance {
            let revision = auth
                .account_state(&session.identity.subject)
                .await
                .unwrap()
                .revision;
            auth.set_account_suspended([1; 32], &session.identity.subject, revision, true)
                .await
                .unwrap();
        }
        if activation_wins {
            let (observed_cancel, release_cancel) = gate(&store.next, path);
            let server = h.server.clone();
            let current = session.clone();
            let captured = request.clone();
            let cancellation = tokio::spawn(async move {
                let auth = server.auth.as_ref().unwrap();
                if maintenance {
                    auth.state
                        .revoke_credential(
                            &authority::identity_key(&current.identity),
                            Family::PersonalToken,
                            id,
                            Initiator::CredentialMaintenance,
                            audit::CredentialRevocation::AccountChanged,
                        )
                        .await?;
                    auth.credential_status(&current.identity, &captured).await
                } else {
                    auth.cancel_credential(&current.identity, &current, &captured)
                        .await
                }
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
            if maintenance {
                auth.state
                    .revoke_credential(
                        &authority::identity_key(&session.identity),
                        Family::PersonalToken,
                        id,
                        Initiator::CredentialMaintenance,
                        audit::CredentialRevocation::AccountChanged,
                    )
                    .await
                    .unwrap();
            } else {
                assert_eq!(
                    auth.cancel_credential(&session.identity, &session, &request)
                        .await
                        .unwrap()
                        .state,
                    CredentialRequestState::Cancelled
                );
            }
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
        if maintenance && !activation_wins {
            assert!(
                matches!(primary.cancellation, Some(Cancellation::Ineligible(ref cause)) if cause.reason == audit::CredentialRevocation::AccountChanged)
            );
        }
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
    for (material_put, maintenance) in [(false, false), (true, false), (false, true), (true, true)]
    {
        let store = Arc::new(DelayedAuth::default());
        let h = Harness::with_ci_key_store(
            "credential-late-put",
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
        if maintenance {
            let revision = auth
                .account_state(&session.identity.subject)
                .await
                .unwrap()
                .revision;
            auth.set_account_suspended([1; 32], &session.identity.subject, revision, true)
                .await
                .unwrap();
            auth.state
                .revoke_credential(
                    &target,
                    Family::PersonalToken,
                    id,
                    Initiator::CredentialMaintenance,
                    audit::CredentialRevocation::AccountChanged,
                )
                .await
                .unwrap();
        } else {
            auth.cancel_credential(&session.identity, &session, &request)
                .await
                .unwrap();
        }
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
    // The process now remembers this credential.
    let check = || auth.live_credential(Family::PersonalToken, active.summary.id);
    assert!(check().await.unwrap().is_some());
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
    assert!(matches!(check().await, Err(AuthError::CredentialIntegrity)));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_check_makes_all_its_reads_at_once() {
    let store = Arc::new(DelayedAuth::default());
    let (reads, mut count) = tokio::sync::watch::channel(0);
    let observed = crab_storage::Store::new(store.clone())
        .with_read_request_observer(Arc::new(move |_| reads.send_modify(|reads| *reads += 1)));
    let h = Harness::with_ci_key_store("credential-reads", observed).await;
    let session = actor(&h, &h.login().await).await;
    let auth = h.server.auth.as_ref().unwrap();
    let authority::Creation::Issued(issued) = auth
        .issue_credential(&session.identity, &session, input(&session), material)
        .await
        .unwrap()
    else {
        panic!("not issued")
    };
    let id = issued.summary.id;
    let check = || auth.live_credential(Family::PersonalToken, id);
    assert!(check().await.unwrap().is_some());
    let before = *count.borrow();
    let path = auth.state.primary_path(Family::PersonalToken, id);
    let (primary, resume) = pause_read(&store, path);
    let (credential, ()) = tokio::join!(check(), async {
        entered(primary).await;
        // Preparation, inventory and account do not wait for the primary.
        let started = count.wait_for(|reads| *reads == before + 4);
        tokio::time::timeout(std::time::Duration::from_secs(10), started)
            .await
            .unwrap()
            .unwrap();
        resume.send(()).unwrap();
    });
    assert!(credential.unwrap().is_some());
    // The first check has read the material.
    assert_eq!(*count.borrow(), before + 4);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_joins_a_token_check_that_already_reads() {
    let store = Arc::new(DelayedAuth::default());
    let (reads, count) = tokio::sync::watch::channel(0);
    let observed = crab_storage::Store::new(store.clone())
        .with_read_request_observer(Arc::new(move |_| reads.send_modify(|reads| *reads += 1)));
    let h = Harness::with_ci_key_store("credential-joined", observed).await;
    let session = actor(&h, &h.login().await).await;
    let auth = h.server.auth.as_ref().unwrap();
    let authority::Creation::Issued(issued) = auth
        .issue_credential(&session.identity, &session, input(&session), material)
        .await
        .unwrap()
    else {
        panic!("not issued")
    };
    let path = auth
        .state
        .primary_path(Family::PersonalToken, issued.summary.id);
    let before = *count.borrow();
    let (primary, resume) = pause_read(&store, path);
    let request = || auth.verify_personal_token(&issued.secret);
    let (first, later) = tokio::join!(request(), async {
        entered(primary).await;
        let mut later = Box::pin(request());
        assert!(futures_util::poll!(later.as_mut()).is_pending());
        resume.send(()).unwrap();
        later.await
    });
    assert!(first.is_some() && later.is_some());
    // Preparation, primary, inventory, account and material exactly once.
    assert_eq!(*count.borrow(), before + 5);
    h.close().await;
}

/// Someone may have tried a token's public ID just before the token was issued.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_is_not_refused_by_a_check_that_began_before_its_request() {
    let store = Arc::new(DelayedAuth::default());
    let shared = crab_storage::Store::new(store.clone());
    let h = Harness::with_ci_key_store("credential-refusal", shared).await;
    let session = actor(&h, &h.login().await).await;
    let auth = h.server.auth.as_ref().unwrap();
    let request = input(&session);
    let target = authority::identity_key(&session.identity);
    let id = auth
        .credential_id(&target, Family::PersonalToken, request.request_id)
        .unwrap();
    let (_, guess) = material(id);
    let path = auth.state.primary_path(Family::PersonalToken, id);
    let (primary, resume) = pause_read(&store, path);
    let (_, later) = tokio::join!(auth.verify_personal_token(&guess), async {
        entered(primary).await;
        let authority::Creation::Issued(issued) = auth
            .issue_credential(&session.identity, &session, request, material)
            .await
            .unwrap()
        else {
            panic!("not issued")
        };
        let mut later = Box::pin(auth.verify_personal_token(&issued.secret));
        assert!(futures_util::poll!(later.as_mut()).is_pending());
        resume.send(()).unwrap();
        later.await
    });
    assert!(later.is_some());
    h.close().await;
}

/// A slow read must not let a check pass that missed the revocation with its others.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_does_not_pass_after_the_report_of_a_revocation() {
    let store = Arc::new(DelayedAuth::default());
    let shared = crab_storage::Store::new(store.clone());
    let h = Harness::with_ci_key_store("credential-slow-check", shared).await;
    let session = actor(&h, &h.login().await).await;
    let auth = h.server.auth.as_ref().unwrap();
    let authority::Creation::Issued(issued) = auth
        .issue_credential(&session.identity, &session, input(&session), material)
        .await
        .unwrap()
    else {
        panic!("not issued")
    };
    let id = issued.summary.id;
    let check = || auth.live_credential(Family::PersonalToken, id);
    assert!(check().await.unwrap().is_some());
    let (preparation, resume) = pause_read(&store, auth.credential_preparation_path());
    let (credential, ()) = tokio::join!(check(), async {
        entered(preparation).await;
        auth.state
            .revoke_credential(
                &authority::identity_key(&session.identity),
                Family::PersonalToken,
                id,
                Initiator::CredentialMaintenance,
                audit::CredentialRevocation::AccountChanged,
            )
            .await
            .unwrap();
        revocation_settled().await;
        resume.send(()).unwrap();
    });
    assert!(credential.unwrap().is_none());
    h.close().await;
}

/// Its client may keep on trying.
#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_credential_costs_two_reads_once_the_process_knows_that() {
    let (reads, count) = tokio::sync::watch::channel(0);
    let store = crab_storage::Store::new(Arc::new(DelayedAuth::default()))
        .with_read_request_observer(Arc::new(move |_| reads.send_modify(|reads| *reads += 1)));
    let h = Harness::with_ci_key_store("credential-revoked-reads", store).await;
    let session = actor(&h, &h.login().await).await;
    let auth = h.server.auth.as_ref().unwrap();
    let authority::Creation::Issued(issued) = auth
        .issue_credential(&session.identity, &session, input(&session), material)
        .await
        .unwrap()
    else {
        panic!("not issued")
    };
    let id = issued.summary.id;
    let check = || auth.live_credential(Family::PersonalToken, id);
    assert!(check().await.unwrap().is_some());
    auth.state
        .revoke_credential(
            &authority::identity_key(&session.identity),
            Family::PersonalToken,
            id,
            Initiator::CredentialMaintenance,
            audit::CredentialRevocation::AccountChanged,
        )
        .await
        .unwrap();
    assert!(check().await.unwrap().is_none());
    let before = *count.borrow();
    assert!(check().await.unwrap().is_none());
    // Preparation and primary.
    assert_eq!(*count.borrow(), before + 2);
    h.close().await;
}

/// Preparation after an upgrade can still end a credential.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_process_reads_a_credential_only_after_its_preparation() {
    let store = Arc::new(DelayedAuth::default());
    let shared = crab_storage::Store::new(store.clone());
    let h = Harness::with_ci_key_store("credential-prepared", shared).await;
    let session = actor(&h, &h.login().await).await;
    let auth = h.server.auth.as_ref().unwrap();
    let authority::Creation::Issued(issued) = auth
        .issue_credential(&session.identity, &session, input(&session), material)
        .await
        .unwrap()
    else {
        panic!("not issued")
    };
    let id = issued.summary.id;
    let process = h.replica_auth();
    let (preparation, resume) = pause_read(&store, auth.credential_preparation_path());
    let check = process.live_credential(Family::PersonalToken, id);
    let (credential, ()) = tokio::join!(check, async {
        entered(preparation).await;
        auth.state
            .revoke_credential(
                &authority::identity_key(&session.identity),
                Family::PersonalToken,
                id,
                Initiator::CredentialMaintenance,
                audit::CredentialRevocation::AccountChanged,
            )
            .await
            .unwrap();
        resume.send(()).unwrap();
    });
    assert!(credential.unwrap().is_none());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn s3_recovery_and_revocation_remain_available_without_the_listener() {
    use axum::{
        Extension,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;
    let store = Arc::new(DelayedAuth::default());
    let h = Harness::with_ci_key_store(
        "s3-listener-recovery",
        crab_storage::Store::new(store.clone()),
    )
    .await;
    let cookie = h.login().await;
    let session = actor(&h, &cookie).await;
    let original = h.server.auth.as_ref().unwrap();
    let key = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(key.path(), [42; 32]).unwrap();
    let mut config = original.config.clone();
    config.state_key_file = Some(key.path().to_owned());
    let mut server = Server::for_test(
        crate::repository::catalog::RepositoryIndex::new(0, std::collections::BTreeMap::new())
            .into(),
        original.state.store.clone(),
        4,
    );
    server.auth =
        Some(Authentication::new(config, h.server.catalog.as_ref().unwrap().root()).unwrap());
    server.s3 = h.server.s3.clone();
    let mut server = Arc::new(server);
    let principal = Principal::user(session.clone());
    let active_body = json!({"name":"active","scope":"read","expires_in_days":7,"request_id":Uuid::now_v7(),"expected_sign_in_id":session.sign_in_id});
    let pending_id = Uuid::now_v7();
    let pending_body = json!({"name":"pending","scope":"read","expires_in_days":7,"request_id":pending_id,"expected_sign_in_id":session.sign_in_id});
    let router = crate::auth::s3_keys::routes()
        .layer(Extension(principal.clone()))
        .with_state(server.clone());
    let active = router
        .clone()
        .oneshot(
            Request::post("/api/s3-access-keys")
                .header("content-type", "application/json")
                .body(Body::from(active_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(active.status(), StatusCode::CREATED);
    let active: Value =
        serde_json::from_slice(&to_bytes(active.into_body(), 8192).await.unwrap()).unwrap();
    let access_id = active["credential"]["access_key_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let pending_cid = original
        .credential_id(
            &authority::identity_key(&session.identity),
            Family::S3Key,
            pending_id,
        )
        .unwrap();
    let (observed, release) = gate(
        &store.next,
        original.state.primary_path(Family::S3Key, pending_cid),
    );
    let request = Request::post("/api/s3-access-keys")
        .header("content-type", "application/json")
        .body(Body::from(pending_body.to_string()))
        .unwrap();
    let invocation = tokio::spawn(router.clone().oneshot(request));
    entered(observed).await;
    invocation.abort();
    assert!(invocation.await.unwrap_err().is_cancelled());
    drop(release);
    drop(router);
    Arc::get_mut(&mut server).unwrap().s3 = None;
    let router = crate::auth::s3_keys::routes()
        .layer(Extension(principal.clone()))
        .with_state(server.clone());
    let listing = router
        .clone()
        .oneshot(
            Request::get("/api/s3-access-keys")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(listing.status(), StatusCode::OK);
    let inventory: Value =
        serde_json::from_slice(&to_bytes(listing.into_body(), 16384).await.unwrap()).unwrap();
    assert_eq!(inventory["enabled"], false);
    assert_eq!(inventory["keys"][0]["access_key_id"], access_id);
    assert_eq!(inventory["pending"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["pending"][0]["name"], "pending");
    for (body, phase) in [(&active_body, "active"), (&pending_body, "pending")] {
        let response = router
            .clone()
            .oneshot(
                Request::post("/api/s3-access-keys/requests/status")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let state: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(state["state"], phase);
    }
    let cancelled = router
        .clone()
        .oneshot(
            Request::post("/api/s3-access-keys/requests/cancel")
                .header("content-type", "application/json")
                .body(Body::from(pending_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cancelled.status(), StatusCode::OK);
    let cancelled: Value =
        serde_json::from_slice(&to_bytes(cancelled.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(cancelled["state"], "cancelled");
    let revoked = router
        .clone()
        .oneshot(
            Request::delete(format!("/api/s3-access-keys/{access_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    let listing = router
        .clone()
        .oneshot(
            Request::get("/api/s3-access-keys")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(listing.status(), StatusCode::OK);
    let inventory: Value =
        serde_json::from_slice(&to_bytes(listing.into_body(), 16384).await.unwrap()).unwrap();
    assert_eq!(inventory["enabled"], false);
    assert!(inventory["keys"].as_array().unwrap().is_empty());
    assert!(inventory["pending"].as_array().unwrap().is_empty());
    let creation = router
        .clone()
        .oneshot(
            Request::post("/api/s3-access-keys")
                .header("content-type", "application/json")
                .body(Body::from(active_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(creation.status(), StatusCode::NOT_FOUND);
    drop(router);
    Arc::get_mut(&mut server).unwrap().s3 = h.server.s3.clone();
    let auth = server.auth.as_ref().unwrap();
    assert!(auth.s3_credential(&access_id).await.unwrap().is_none());
    let pending_access_id = format!("CRAB{}", pending_cid.simple()).to_ascii_uppercase();
    assert!(
        auth.s3_credential(&pending_access_id)
            .await
            .unwrap()
            .is_none()
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn lookup_after_revocation_cannot_join_a_delayed_material_read() {
    let store = Arc::new(DelayedAuth::default());
    let h = Harness::with_ci_key_store(
        "credential-overlap",
        crab_storage::Store::new(store.clone()),
    )
    .await;
    let session = actor(&h, &h.login().await).await;
    let auth = h.server.auth.as_ref().unwrap();
    let authority::Creation::Issued(issued) = auth
        .issue_credential(&session.identity, &session, input(&session), material)
        .await
        .unwrap()
    else {
        panic!("not issued")
    };
    let id = issued.summary.id;
    let path = auth.state.material_path(Family::PersonalToken, id);
    let (observed, resume) = pause_read(&store, path);
    let (_, ()) = tokio::join!(auth.verify_personal_token(&issued.secret), async {
        entered(observed).await;
        auth.delete_credential(&session.identity, &session, Family::PersonalToken, id)
            .await
            .unwrap();
        let later = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            auth.verify_personal_token(&issued.secret),
        )
        .await
        .unwrap();
        assert!(later.is_none());
        resume.send(()).unwrap();
    });
    h.close().await;
}
