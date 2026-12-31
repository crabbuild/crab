use super::*;
use crate::auth::tests::{active_session, drain_account_audit, shared_auth, unprepared_auth};
use crate::tests::auth_state::{DelayedAuth, PausedPut};

#[tokio::test(flavor = "multi_thread")]
async fn failed_visits_share_the_session_budget_across_prefixes_and_resume_at_the_next_child() {
    let h = crate::tests::http::Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let cells = h.server.cells().unwrap();
    for (prefix, count) in [("identity-sessions", 1), ("git-tokens", 3)] {
        for i in 0..count {
            let path = ObjectPath::from(format!("{}/{prefix}/{i}", auth.state.prefix));
            auth.state
                .store
                .create_strict(&path, Bytes::from_static(b"invalid"))
                .await
                .unwrap();
        }
    }
    let mut scan = audit::Scan::default();
    for (visits, complete) in [(3, false), (1, true)] {
        let progress = auth
            .reconcile_session_audit(&cells, &mut scan, 3, true, &Default::default())
            .await
            .unwrap();
        assert_eq!(progress.attempted, visits);
        assert_eq!(progress.failed, visits);
        assert_eq!(progress.sweep_complete, complete);
    }
    h.close().await;
}

fn child(key: Key, session: Arc<Session>) -> Arc<GitToken> {
    Arc::new(GitToken {
        key,
        repository_id: Uuid::new_v4(),
        session,
        owner: "team".into(),
        repository: "private".into(),
        access: crate::RepositoryAccess::Write,
        close_related_issues: true,
        revoked: AtomicBool::new(false),
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_git_fence_and_issued_attachment_are_ordered_by_actual_provider_cas() {
    tokio::time::timeout(Duration::from_secs(15), async {
        for attach_first in [false, true] {
            let provider = Arc::new(DelayedAuth::default());
            let store = Store::new(provider.clone());
            let auth = shared_auth(store.clone()).await;
            let session = active_session(key("empty-fence"));
            auth.store_session(session.clone()).await.unwrap();
            drain_account_audit(&auth).await;
            let marker_path = auth.state.identity_session_path(
                &session.identity.issuer,
                &session.identity.subject,
                &session.session_key,
            );
            let before = auth.state.marker(&marker_path).await.unwrap().0;
            let token_key = key("in-flight-git");
            let (entered, issued) = tokio::sync::oneshot::channel();
            let (release, blocked) = tokio::sync::oneshot::channel();
            *provider.next.lock().unwrap() = Some(PausedPut {
                path: marker_path.clone(),
                entered,
                release: blocked,
            });
            let mut release = Some(release);
            let (finished, attached) = tokio::sync::oneshot::channel();
            let original = async {
                let result = auth
                    .store_git_token(child(token_key, session.clone()))
                    .await;
                if attach_first {
                    finished.send(()).unwrap();
                }
                result
            };
            let revoke = async {
                issued.await.unwrap();
                if attach_first {
                    release.take().unwrap().send(()).unwrap();
                    attached.await.unwrap();
                }
                auth.remove_git_tokens(&session).await.unwrap();
                if !attach_first {
                    release.take().unwrap().send(()).unwrap();
                }
            };
            let (result, ()) = tokio::join!(original, revoke);
            if attach_first {
                result.unwrap();
            } else {
                assert!(matches!(
                    result,
                    Err(AuthError::Storage(StorageError::StateConflict { .. }))
                ));
            }
            let replica = shared_auth(store).await;
            assert!(replica.load_git_token(token_key).await.is_none());
            assert!(replica.load_session(session.session_key).await.is_some());
            let (after, _) = auth.state.marker(&marker_path).await.unwrap();
            assert!(after.authority_revision > before.authority_revision);
            let event = after
                .outbox
                .iter()
                .find(|v| matches!(v.delta.change, Change::GitBatchFenced { .. }))
                .unwrap();
            let Change::GitBatchFenced { credential_ids, .. } = &event.delta.change else {
                unreachable!()
            };
            assert_eq!(credential_ids.len(), usize::from(attach_first));
            let bytes = after.bytes().unwrap();
            auth.remove_git_tokens(&session).await.unwrap();
            assert_eq!(
                auth.state
                    .marker(&marker_path)
                    .await
                    .unwrap()
                    .0
                    .bytes()
                    .unwrap(),
                bytes
            );
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_revocation_defeats_delayed_activation_without_a_logout_event() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let provider = Arc::new(DelayedAuth::default());
        let auth = shared_auth(Store::new(provider.clone())).await;
        let session = active_session(key("delayed-activation"));
        let path = auth.state.identity_session_path(
            &session.identity.issuer,
            &session.identity.subject,
            &session.session_key,
        );
        let (entered, issued) = tokio::sync::oneshot::channel();
        let (release, blocked) = tokio::sync::oneshot::channel();
        *provider.next.lock().unwrap() = Some(PausedPut {
            path: path.clone(),
            entered,
            release: blocked,
        });
        let create = auth.store_session(session.clone());
        let revoke = async {
            issued.await.unwrap();
            auth.state
                .revoke_marker(&path, Initiator::SessionMaintenance)
                .await
                .unwrap();
            release.send(()).unwrap();
        };
        let (result, ()) = tokio::join!(create, revoke);
        assert!(matches!(
            result,
            Err(AuthError::Storage(StorageError::StateConflict { .. }))
        ));
        assert!(auth.load_session(session.session_key).await.is_none());
        let marker = auth.state.marker(&path).await.unwrap().0;
        assert_eq!(marker.phase, Phase::Revoked);
        assert!(marker.outbox.is_empty());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn session_and_git_negative_slots_remain_available_during_audit_outage() {
    let auth = shared_auth(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let session = active_session(key("audit-outage"));
    auth.store_session(session.clone()).await.unwrap();
    assert!(matches!(
        auth.store_git_token(child(key("blocked"), session.clone()))
            .await,
        Err(AuthError::AuditPending)
    ));
    auth.remove_git_tokens(&session).await.unwrap();
    auth.remove_session(session.session_key).await.unwrap();
    let path = auth.state.identity_session_path(
        &session.identity.issuer,
        &session.identity.subject,
        &session.session_key,
    );
    let marker = auth.state.marker(&path).await.unwrap().0;
    assert_eq!(marker.outbox.len(), 3);
    assert!(matches!(
        marker.outbox[0].delta.change,
        Change::SessionIssued {
            account_revision: 0,
            session_generation: 0,
            ..
        }
    ));
    assert_frozen_issue_metadata(&marker);
    assert_eq!(marker.phase, Phase::Revoked);
    assert!(auth.load_session(session.session_key).await.is_none());
    assert!(
        auth.state
            .store
            .get_with_etag_bounded(
                &auth.state.path("sessions", &session.session_key),
                64 * 1024
            )
            .await
            .is_ok()
    );
    drain_account_audit(&auth).await;
    assert!(auth.state.marker(&path).await.unwrap().0.outbox.is_empty());
}

async fn prepare_all(auth: &Authentication) {
    for _ in 0..100 {
        if auth.prepare_account_audit().await.unwrap() == accounts::audit::Preparation::Ready {
            return;
        }
    }
    panic!("session preparation did not finish");
}

#[tokio::test]
async fn legacy_preparation_copies_only_the_old_authorizing_parent_inventory() {
    let auth = unprepared_auth(Store::new(Arc::new(object_store::memory::InMemory::new())));
    let parent_key = key("legacy-parent");
    let allowed = key("legacy-allowed");
    let detached = key("legacy-detached");
    let expires_at = now_epoch().unwrap() + 600;
    let parent = serde_json::json!({"identity":{"issuer":auth.issuer(),"subject":"alice","name":"Alice"},"csrf":"unchanged-csrf","expires_at":expires_at,"git_tokens":[allowed]});
    let marker = serde_json::json!({"schema_version":1,"issuer":auth.issuer(),"subject":"alice","session_key":parent_key,"expires_at":expires_at,"git_tokens":[detached]});
    auth.state
        .store
        .create_strict(
            &auth.state.path("sessions", &parent_key),
            Bytes::from(parent.to_string()),
        )
        .await
        .unwrap();
    let path = auth
        .state
        .identity_session_path(auth.issuer(), "alice", &parent_key);
    auth.state
        .store
        .create_strict(&path, Bytes::from(marker.to_string()))
        .await
        .unwrap();
    for token_key in [allowed, detached] {
        let child = serde_json::json!({"format":2,"repository_id":Uuid::from_u128(1),"session_key":parent_key,"owner":"team","repository":"private","access":"read","expires_at":expires_at});
        auth.state
            .store
            .create_strict(
                &auth.state.path("git-tokens", &token_key),
                Bytes::from(child.to_string()),
            )
            .await
            .unwrap();
    }
    assert!(auth.load_session(parent_key).await.is_none());
    prepare_all(&auth).await;
    let session = auth.load_session(parent_key).await.unwrap();
    assert_eq!(session.csrf, "unchanged-csrf");
    assert_eq!(session.expires_at, expires_at);
    assert!(!session.sign_in_id.is_nil());
    assert!(auth.load_git_token(allowed).await.is_some());
    assert!(auth.load_git_token(detached).await.is_none());
    let marker = auth.state.marker(&path).await.unwrap().0;
    assert!(marker.outbox.is_empty());
    assert_eq!(marker.children.len(), 1);
    auth.store_git_token(child(key("new-issue-after-preparation"), session))
        .await
        .unwrap();
    let issued = auth.state.marker(&path).await.unwrap().0;
    assert_eq!(issued.outbox.len(), 1);
    assert!(matches!(
        issued.outbox[0].delta.change,
        Change::GitIssued {
            account_revision: 0,
            session_generation: 0,
            ..
        }
    ));
    assert_frozen_issue_metadata(&issued);
}

#[tokio::test]
async fn legacy_missing_mismatched_or_expired_parent_never_becomes_active() {
    for mode in ["missing", "mismatched", "expired", "missing-marker"] {
        let auth = unprepared_auth(Store::new(Arc::new(object_store::memory::InMemory::new())));
        let key = key(mode);
        let expiry = now_epoch().unwrap() + 600;
        if mode != "missing" {
            let parent = serde_json::json!({"identity":{"issuer":auth.issuer(),"subject":if mode == "mismatched" {"bob"} else {"alice"},"name":"Alice"},"csrf":"csrf","expires_at":if mode == "expired" {0} else {expiry},"git_tokens":[]});
            auth.state
                .store
                .create_strict(
                    &auth.state.path("sessions", &key),
                    Bytes::from(parent.to_string()),
                )
                .await
                .unwrap();
        }
        if mode != "missing-marker" {
            let marker = serde_json::json!({"schema_version":1,"issuer":auth.issuer(),"subject":"alice","session_key":key,"expires_at":expiry,"git_tokens":[]});
            auth.state
                .store
                .create_strict(
                    &auth
                        .state
                        .identity_session_path(auth.issuer(), "alice", &key),
                    Bytes::from(marker.to_string()),
                )
                .await
                .unwrap();
        }
        prepare_all(&auth).await;
        assert!(auth.load_session(key).await.is_none(), "{mode}");
    }
}

#[tokio::test]
async fn unprepared_family_rejects_sign_in_before_any_credential_write() {
    use futures_util::TryStreamExt;
    let auth = unprepared_auth(Store::new(Arc::new(object_store::memory::InMemory::new())));
    let session = active_session(key("not-prepared"));
    assert!(matches!(
        auth.store_session(session).await,
        Err(AuthError::AuditPending)
    ));
    assert!(
        auth.state
            .store
            .list_stream(&ObjectPath::from(auth.state.prefix.clone()))
            .try_collect::<Vec<_>>()
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn background_cleanup_preserves_pending_migration_inputs_until_parent_cas_finishes() {
    use crate::cells::{Address, directory::security_audit, runtime};
    use futures_util::FutureExt;
    let provider = Arc::new(DelayedAuth::default());
    let auth = unprepared_auth(Store::new(provider.clone()));
    let parent_key = key("migration-parent");
    let child_key = key("migration-child");
    let expires_at = now_epoch().unwrap() + 600;
    let parent_path = auth.state.path("sessions", &parent_key);
    let child_path = auth.state.path("git-tokens", &child_key);
    let marker_path = auth
        .state
        .identity_session_path(auth.issuer(), "alice", &parent_key);
    let parent = Bytes::from(serde_json::json!({"identity":{"issuer":auth.issuer(),"subject":"alice","name":"Alice"},"csrf":"original-csrf","expires_at":expires_at,"git_tokens":[child_key]}).to_string());
    let child = Bytes::from(serde_json::json!({"format":2,"repository_id":Uuid::from_u128(1),"session_key":parent_key,"owner":"team","repository":"private","access":"read","expires_at":expires_at}).to_string());
    let marker = Bytes::from(serde_json::json!({"schema_version":1,"issuer":auth.issuer(),"subject":"alice","session_key":parent_key,"expires_at":expires_at,"git_tokens":[]}).to_string());
    for (path, body) in [
        (&parent_path, parent.clone()),
        (&child_path, child.clone()),
        (&marker_path, marker),
    ] {
        auth.state.store.create_strict(path, body).await.unwrap();
    }
    let temp = tempfile::tempdir().unwrap();
    let node = runtime::test_node(temp.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let outcome =
        std::panic::AssertUnwindSafe(tokio::time::timeout(Duration::from_secs(15), async {
            node.client.initialize(Address::Directory).await.unwrap();
            node.client
                .command::<security_audit::Prepare>(
                    Address::Directory,
                    crate::app::mutation_identity().unwrap(),
                    (),
                )
                .await
                .unwrap();
            let (entered, issued) = tokio::sync::oneshot::channel();
            let (release, blocked) = tokio::sync::oneshot::channel();
            *provider.next.lock().unwrap() = Some(PausedPut {
                path: parent_path.clone(),
                entered,
                release: blocked,
            });
            let migration = prepare_all(&auth);
            let background = async {
                issued.await.unwrap();
                let before = auth.state.marker(&marker_path).await.unwrap().0;
                assert_eq!(before.phase, Phase::Pending);
                assert!(before.preparation.is_some());
                assert!(before.outbox.is_empty());
                let before_bytes = before.bytes().unwrap();
                let progress = auth
                    .reconcile_account_audit(&node.client, true)
                    .await
                    .unwrap();
                assert_eq!(progress.failed, 0);
                assert_eq!(progress.acknowledged, 0);
                assert_eq!(
                    auth.state
                        .marker(&marker_path)
                        .await
                        .unwrap()
                        .0
                        .bytes()
                        .unwrap(),
                    before_bytes
                );
                assert_eq!(
                    auth.state
                        .store
                        .get_with_etag_bounded(&child_path, 64 * 1024)
                        .await
                        .unwrap()
                        .0,
                    child
                );
                assert_eq!(
                    auth.state
                        .store
                        .get_with_etag_bounded(&parent_path, 64 * 1024)
                        .await
                        .unwrap()
                        .0,
                    parent
                );
                release.send(()).unwrap();
            };
            tokio::join!(migration, background);
            let browser = auth.load_session(parent_key).await.unwrap();
            assert_eq!(browser.csrf, "original-csrf");
            assert!(auth.load_git_token(child_key).await.is_some());
            let completed = auth.state.marker(&marker_path).await.unwrap().0;
            assert_eq!(completed.phase, Phase::Active);
            assert!(completed.preparation.is_none());
            assert!(completed.outbox.is_empty());
            assert_eq!(completed.children.len(), 1);
        }))
        .catch_unwind()
        .await;
    runtime::finish_shutdown(
        node.node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
    outcome.unwrap().unwrap();
}

fn assert_frozen_issue_metadata(marker: &IdentitySessionMarker) {
    for account_field in [true, false] {
        let mut changed = marker.clone();
        let pending = changed
            .outbox
            .iter_mut()
            .find(|event| {
                matches!(
                    event.delta.change,
                    Change::SessionIssued { .. } | Change::GitIssued { .. }
                )
            })
            .unwrap();
        match &mut pending.delta.change {
            Change::SessionIssued {
                account_revision,
                session_generation,
                ..
            }
            | Change::GitIssued {
                account_revision,
                session_generation,
                ..
            } => {
                if account_field {
                    *account_revision += 1;
                } else {
                    *session_generation += 1;
                }
            }
            _ => unreachable!(),
        }
        // Recompute the body digest so this proves captured-value validation,
        // rather than merely detecting an old checksum on changed bytes.
        let delta = pending.delta.clone();
        let digest = marker.event(delta).digest().unwrap();
        pending.digest = digest;
        assert!(matches!(changed.validate(), Err(AuthError::Invalid)));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn git_loader_cannot_register_an_old_marker_after_local_batch_revocation() {
    use crate::tests::auth_state::PausedGet;
    let provider = Arc::new(DelayedAuth::default());
    let auth = shared_auth(Store::new(provider.clone())).await;
    let session = active_session(key("late-git-loader"));
    auth.store_session(session.clone()).await.unwrap();
    drain_account_audit(&auth).await;
    let token_key = key("late-git-child");
    auth.store_git_token(child(token_key, session.clone()))
        .await
        .unwrap();
    let marker_path = auth.state.identity_session_path(
        &session.identity.issuer,
        &session.identity.subject,
        &session.session_key,
    );
    let (entered, captured) = tokio::sync::oneshot::channel();
    let (release, blocked) = tokio::sync::oneshot::channel();
    *provider.next_get.lock().unwrap() = Some(PausedGet {
        path: marker_path,
        entered,
        release: blocked,
    });
    let load = auth.load_git_token(token_key);
    let revoke = async {
        captured.await.unwrap();
        auth.remove_git_tokens(&session).await.unwrap();
        release.send(()).unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(load, revoke)
    })
    .await
    .unwrap();
    assert!(result.is_none());
    assert!(auth.git_tokens.lock().await.entries.is_empty());
    assert!(auth.load_session(session.session_key).await.is_some());
    assert!(auth.load_git_token(token_key).await.is_none());
}

#[tokio::test]
async fn full_git_cache_never_returns_an_untracked_grant_and_reclaims_unused_entries() {
    let auth = shared_auth(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let session = active_session(key("bounded-git-cache"));
    auth.store_session(session.clone()).await.unwrap();
    drain_account_audit(&auth).await;
    let token_key = key("bounded-git-child");
    auth.store_git_token(child(token_key, session.clone()))
        .await
        .unwrap();
    let retained: Vec<_> = (0..4096).map(|_| child([0; 32], session.clone())).collect();
    {
        let mut cache = auth.git_tokens.lock().await;
        for (index, token) in retained.iter().enumerate() {
            let checked = crate::auth::state::Checked {
                value: token.clone(),
                started: std::time::Instant::now(),
            };
            cache
                .entries
                .insert(key(&format!("pinned-cache-{index}")), checked);
        }
    }
    assert!(auth.load_git_token(token_key).await.is_none());
    assert!(
        !auth
            .git_tokens
            .lock()
            .await
            .entries
            .contains_key(&token_key)
    );
    drop(retained);
    let tracked = auth.load_git_token(token_key).await.unwrap();
    assert!(Arc::ptr_eq(
        &auth
            .git_tokens
            .lock()
            .await
            .entries
            .get(&token_key)
            .unwrap()
            .value,
        &tracked
    ));
    auth.remove_git_tokens(&session).await.unwrap();
    assert!(!tracked.active());
    assert!(session.active());
}

#[tokio::test]
async fn delayed_local_fence_finish_preserves_a_new_post_delivery_git_grant() {
    let auth = shared_auth(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let session = active_session(key("newer-git-grant"));
    auth.store_session(session.clone()).await.unwrap();
    drain_account_audit(&auth).await;
    let old_key = key("old-git-child");
    auth.store_git_token(child(old_key, session.clone()))
        .await
        .unwrap();
    let old = auth.load_git_token(old_key).await.unwrap();
    let captured = auth.begin_git_fence(&session).await;
    auth.remove_git_tokens(&session).await.unwrap();
    drain_account_audit(&auth).await;
    let new_key = key("new-git-child");
    auth.store_git_token(child(new_key, session.clone()))
        .await
        .unwrap();
    let new = auth.load_git_token(new_key).await.unwrap();
    // Model the old successful CAS's local completion arriving after delivery
    // admits a new credential. Its immutable key and Arc selection stay fixed.
    auth.finish_git_fence(&session, &captured, &[old_key]).await;
    assert!(!old.active());
    assert!(new.active());
    assert!(Arc::ptr_eq(
        &auth.load_git_token(new_key).await.unwrap(),
        &new
    ));
    assert!(session.active());
}
