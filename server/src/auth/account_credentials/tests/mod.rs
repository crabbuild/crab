use super::*;
use crate::tests::http::Harness;
use axum::http::{HeaderMap, header};
use std::sync::Arc;

mod migration;
mod pending;
mod races;
mod status;

async fn actor(h: &Harness, cookie: &str) -> Arc<Session> {
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    h.server
        .auth
        .as_ref()
        .unwrap()
        .principal(&headers)
        .await
        .user_session()
        .unwrap()
        .clone()
}

fn input(session: &Session) -> Input {
    Input::new(
        Uuid::now_v7(),
        session.sign_in_id,
        "client",
        None,
        Scope::PersonalToken([crate::auth::personal_tokens::Scope::Repo].into()),
    )
    .unwrap()
}

fn material(id: Uuid) -> (SecretMaterial, String) {
    let token = format!(
        "crab_pat_{}.{}",
        id.simple(),
        blake3::Hash::from_bytes(rand::random())
    );
    (
        SecretMaterial::PersonalToken {
            digest: crate::auth::key(&token),
        },
        token,
    )
}

async fn prepare(h: &Harness) {
    let auth = h.server.auth.as_ref().unwrap();
    for _ in 0..256 {
        if auth.prepare_credentials().await.unwrap()
            == crate::auth::accounts::audit::Preparation::Ready
        {
            return;
        }
    }
    panic!("credential preparation did not complete");
}

#[tokio::test(flavor = "multi_thread")]
async fn request_identity_conflicts_and_never_reveals_a_duplicate_secret() {
    let h = Harness::with_ci_key("credential-requests").await;
    let cookie = h.login().await;
    let session = actor(&h, &cookie).await;
    let auth = h.server.auth.as_ref().unwrap();
    let input = input(&session);
    assert_eq!(
        auth.credential_status(&session.identity, &input)
            .await
            .unwrap()
            .state,
        CredentialRequestState::Absent
    );
    let issued = auth
        .issue_credential(&session.identity, &session, input.clone(), material)
        .await
        .unwrap();
    let authority::Creation::Issued(issued) = issued else {
        panic!("first invocation did not issue");
    };
    assert!(auth.verify_personal_token(&issued.secret).await.is_some());
    let duplicate = auth
        .issue_credential(&session.identity, &session, input.clone(), |_| {
            panic!("duplicate generated secret")
        })
        .await
        .unwrap();
    assert!(matches!(
        duplicate,
        authority::Creation::Existing(AccountCredentialRequestStatus {
            state: CredentialRequestState::Active,
            ..
        })
    ));
    let mut changed = input.clone();
    changed.name = "different".into();
    assert!(matches!(
        auth.credential_status(&session.identity, &changed).await,
        Err(AuthError::CredentialConflict)
    ));
    assert!(matches!(
        auth.cancel_credential(&session.identity, &session, &changed)
            .await,
        Err(AuthError::CredentialConflict)
    ));
    let id = issued.summary.id;
    let (primary, _) = auth
        .state
        .primary(Family::PersonalToken, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(primary.outbox.len(), 1);
    assert!(
        !serde_json::to_string(&primary.event(primary.outbox[0].delta.clone()))
            .unwrap()
            .contains(&issued.secret)
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn prearrival_cancel_and_new_sign_in_cannot_become_the_original_issuer() {
    let h = Harness::with_ci_key("prearrival-cancel").await;
    let cookie = h.login().await;
    let first = actor(&h, &cookie).await;
    let captured = input(&first);
    let auth = h.server.auth.as_ref().unwrap();
    auth.remove_session(first.session_key).await.unwrap();
    let next_cookie = h.login().await;
    let next = actor(&h, &next_cookie).await;
    assert_ne!(first.sign_in_id, next.sign_in_id);
    assert!(matches!(
        auth.issue_credential(&next.identity, &next, captured.clone(), |_| panic!(
            "stale sign-in generated material"
        ))
        .await,
        Err(AuthError::CredentialConflict)
    ));
    let cancelled = auth
        .cancel_credential(&next.identity, &next, &captured)
        .await
        .unwrap();
    assert_eq!(cancelled.state, CredentialRequestState::Cancelled);
    let existing = auth
        .issue_credential(&next.identity, &next, captured.clone(), |_| {
            panic!("cancelled request generated material")
        })
        .await
        .unwrap();
    assert!(matches!(
        existing,
        authority::Creation::Existing(AccountCredentialRequestStatus {
            state: CredentialRequestState::Cancelled,
            ..
        })
    ));
    let (primary, _) = auth
        .state
        .primary(Family::PersonalToken, cancelled.credential_id)
        .await
        .unwrap()
        .unwrap();
    assert!(primary.facts.is_none() && primary.outbox.is_empty());
    assert!(
        matches!(primary.cancellation, Some(Cancellation::Browser(cause)) if cause.sign_in_id == next.sign_in_id)
    );
    assert!(
        auth.state
            .store
            .get_with_etag_bounded(
                &auth
                    .state
                    .material_path(Family::PersonalToken, cancelled.credential_id),
                MAX_MATERIAL as u64
            )
            .await
            .is_err()
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn all_fifty_reservations_are_visible_and_concurrent_overflow_cannot_grant() {
    let h = Harness::with_ci_key("credential-capacity").await;
    let cookie = h.login().await;
    let session = actor(&h, &cookie).await;
    let auth = h.server.auth.as_ref().unwrap();
    let mut ids = std::collections::BTreeSet::new();
    for _ in 0..49 {
        let authority::Creation::Issued(created) = auth
            .issue_credential(&session.identity, &session, input(&session), material)
            .await
            .unwrap()
        else {
            panic!("not issued");
        };
        ids.insert(created.summary.id);
    }
    let session_ref = &session;
    let attempts = (0..16).map(|_| {
        let input = input(&session);
        async move {
            auth.issue_credential(&session_ref.identity, session_ref, input, material)
                .await
        }
    });
    let mut winners = 0;
    for result in futures_util::future::join_all(attempts).await {
        match result {
            Ok(authority::Creation::Issued(created)) => {
                winners += 1;
                ids.insert(created.summary.id);
                assert!(auth.verify_personal_token(&created.secret).await.is_some());
            }
            Err(AuthError::CredentialCapacity) => (),
            _ => panic!("unexpected final-slot admission result"),
        }
    }
    assert_eq!(winners, 1);
    assert_eq!(ids.len(), 50);
    let items = auth
        .credential_inventory(&session.identity, Family::PersonalToken)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        items
            .issued
            .into_iter()
            .map(|item| item.id)
            .collect::<std::collections::BTreeSet<_>>(),
        ids
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_logout_preserves_both_families_but_account_revision_does_not() {
    let h = Harness::with_ci_key("long-lived-credentials").await;
    let cookie = h.login().await;
    let session = actor(&h, &cookie).await;
    let auth = h.server.auth.as_ref().unwrap();
    let authority::Creation::Issued(pat) = auth
        .issue_credential(&session.identity, &session, input(&session), material)
        .await
        .unwrap()
    else {
        panic!("not issued");
    };
    let s3_input = Input::new(
        Uuid::now_v7(),
        session.sign_in_id,
        "S3",
        None,
        Scope::S3Key(crate::auth::s3_keys::Scope::Read),
    )
    .unwrap();
    let authority::Creation::Issued(s3) = auth
        .issue_credential(&session.identity, &session, s3_input, |_| {
            (
                SecretMaterial::S3Key {
                    salt: "ab".repeat(32),
                },
                "only-original-invocation".into(),
            )
        })
        .await
        .unwrap()
    else {
        panic!("not issued");
    };
    let access_key = format!("CRAB{}", s3.summary.id.simple()).to_ascii_uppercase();
    auth.remove_session(session.session_key).await.unwrap();
    assert!(auth.verify_personal_token(&pat.secret).await.is_some());
    assert!(auth.s3_credential(&access_key).await.unwrap().is_some());
    let state = auth.account_state(&session.identity.subject).await.unwrap();
    auth.set_account_suspended([1; 32], &session.identity.subject, state.revision, true)
        .await
        .unwrap();
    assert!(auth.verify_personal_token(&pat.secret).await.is_none());
    assert!(auth.s3_credential(&access_key).await.unwrap().is_none());
    h.drain_account_audit().await;
    for family in [Family::PersonalToken, Family::S3Key] {
        let inventory = auth
            .credential_inventory(&session.identity, family)
            .await
            .unwrap()
            .unwrap();
        assert!(inventory.issued.is_empty() && inventory.pending.is_empty());
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn key_change_denies_new_namespace_but_cid_revoke_remains_available() {
    let h = Harness::with_ci_key("credential-key").await;
    let cookie = h.login().await;
    let session = actor(&h, &cookie).await;
    let auth = h.server.auth.as_ref().unwrap();
    let authority::Creation::Issued(created) = auth
        .issue_credential(&session.identity, &session, input(&session), material)
        .await
        .unwrap()
    else {
        panic!("not issued");
    };
    let key_file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(key_file.path(), [9; 32]).unwrap();
    let mut config = auth.config.clone();
    config.state_key_file = Some(key_file.path().to_owned());
    let reopened = Authentication::new(config, h.server.catalog.as_ref().unwrap().root()).unwrap();
    assert!(matches!(
        reopened
            .credential_status(&session.identity, &input(&session))
            .await,
        Err(AuthError::CredentialPreparation)
    ));
    reopened
        .delete_credential(
            &session.identity,
            &session,
            Family::PersonalToken,
            created.summary.id,
        )
        .await
        .unwrap();
    assert_eq!(
        auth.state
            .primary(Family::PersonalToken, created.summary.id)
            .await
            .unwrap()
            .unwrap()
            .0
            .phase,
        CredentialRequestState::Revoked
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn issued_and_reserved_revoke_survive_lost_sink_ack_and_cleanup_requires_both() {
    use crate::{app, cells::Address};
    let h = Harness::with_ci_key("credential-outbox").await;
    let cookie = h.login().await;
    let session = actor(&h, &cookie).await;
    let auth = h.server.auth.as_ref().unwrap();
    let authority::Creation::Issued(created) = auth
        .issue_credential(&session.identity, &session, input(&session), material)
        .await
        .unwrap()
    else {
        panic!("not issued");
    };
    let id = created.summary.id;
    // No sink response has been acknowledged when the negative is committed.
    auth.delete_credential(&session.identity, &session, Family::PersonalToken, id)
        .await
        .unwrap();
    auth.state
        .cleanup_credential(Family::PersonalToken, id)
        .await
        .unwrap();
    let (primary, _) = auth
        .state
        .primary(Family::PersonalToken, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(primary.outbox.len(), 2);
    assert!(
        auth.state
            .store
            .get_with_etag_bounded(
                &auth.state.material_path(Family::PersonalToken, id),
                MAX_MATERIAL as u64
            )
            .await
            .is_ok()
    );
    let cells = h.server.cells().unwrap();
    for event in &primary.outbox {
        let captured_event = primary.event(event.delta.clone());
        let first = app::command_output(
            cells
                .command::<audit::Append>(
                    Address::Directory,
                    app::mutation_identity().unwrap(),
                    audit::AppendInput {
                        event: captured_event.clone(),
                        digest: event.digest,
                    },
                )
                .await,
        )
        .unwrap();
        let repeated = app::command_output(
            cells
                .command::<audit::Append>(
                    Address::Directory,
                    app::mutation_identity().unwrap(),
                    audit::AppendInput {
                        event: captured_event,
                        digest: event.digest,
                    },
                )
                .await,
        )
        .unwrap();
        assert_eq!(first, repeated);
        let mut wrong = first.clone();
        wrong.digest[0] ^= 1;
        assert!(matches!(
            auth.state
                .ack_credential(Family::PersonalToken, id, &wrong)
                .await,
            Err(AuthError::CredentialIntegrity)
        ));
        auth.state
            .ack_credential(Family::PersonalToken, id, &first)
            .await
            .unwrap();
        auth.state
            .ack_credential(Family::PersonalToken, id, &first)
            .await
            .unwrap();
    }
    auth.state
        .cleanup_credential(Family::PersonalToken, id)
        .await
        .unwrap();
    assert!(
        auth.state
            .store
            .get_with_etag_bounded(
                &auth.state.material_path(Family::PersonalToken, id),
                MAX_MATERIAL as u64
            )
            .await
            .is_err()
    );
    let terminal = auth
        .state
        .primary(Family::PersonalToken, id)
        .await
        .unwrap()
        .unwrap()
        .0;
    assert_eq!(terminal.phase, CredentialRequestState::Revoked);
    assert!(terminal.outbox.is_empty());
    assert!(
        auth.state
            .index(&terminal.target, Family::PersonalToken)
            .await
            .unwrap()
            .unwrap()
            .0
            .ids
            .is_empty()
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_account_scan_does_not_starve_late_credential_events() {
    let h = Harness::with_ci_key("credential-scan-fairness").await;
    let cookie = h.login().await;
    let session = actor(&h, &cookie).await;
    let auth = h.server.auth.as_ref().unwrap();
    let cells = h.server.cells().unwrap();
    // More clean account objects than one frame can consume, with the exact
    // current account wire, keep its stream unfinished while short sources end.
    let source = auth
        .state
        .account_path(auth.issuer(), &session.identity.subject);
    let body = match auth.state.store.get_with_etag_bounded(&source, 64 * 1024).await {
        Ok((body, _)) => body,
        Err(StorageError::NotFound { .. }) => serde_json::to_vec(&serde_json::json!({"format":3,"target":null,"revision":0,"suspended":false,"managed":null,"session_generation":0,"pending_session_logout":null,"outbox":[]})).unwrap().into(),
        Err(error) => panic!("unexpected account fixture read: {error}"),
    };
    for i in 0..32 {
        let mut record: serde_json::Value = serde_json::from_slice(&body).unwrap();
        record["target"] = serde_json::Value::Null;
        let key = auth
            .state
            .account_path(auth.issuer(), &format!("quiet-{i}"));
        auth.state
            .store
            .create_strict(&key, serde_json::to_vec(&record).unwrap().into())
            .await
            .unwrap();
    }
    *auth.state.account_audit_scan.lock().await = Default::default();
    assert!(
        !auth
            .reconcile_account_audit(cells.as_ref(), true)
            .await
            .unwrap()
            .sweep_complete
    );
    let authority::Creation::Issued(created) = auth
        .issue_credential(&session.identity, &session, input(&session), material)
        .await
        .unwrap()
    else {
        panic!("not issued");
    };
    let next = auth
        .reconcile_account_audit(cells.as_ref(), true)
        .await
        .unwrap();
    assert!(!next.sweep_complete);
    assert_eq!(next.acknowledged, 1);
    assert!(
        auth.state
            .primary(Family::PersonalToken, created.summary.id)
            .await
            .unwrap()
            .unwrap()
            .0
            .outbox
            .is_empty()
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn maximum_identity_and_each_legal_negative_fit_reserved_source_and_sink_capacity() {
    let h = Harness::with_ci_key("credential-capacity-bounds").await;
    let cookie = h.login().await;
    let session = actor(&h, &cookie).await;
    let auth = h.server.auth.as_ref().unwrap();
    let authority::Creation::Issued(created) = auth
        .issue_credential(&session.identity, &session, input(&session), material)
        .await
        .unwrap()
    else {
        panic!("not issued");
    };
    let (mut primary, _) = auth
        .state
        .primary(Family::PersonalToken, created.summary.id)
        .await
        .unwrap()
        .unwrap();
    primary.target = IdentityKey {
        issuer: "😀".repeat(4096),
        subject: "𐀀".repeat(1024),
    };
    primary.name = "😀".repeat(100);
    primary.facts.as_mut().unwrap().account_name = "😀".repeat(160);
    let Origin::Request { input, digest } = &mut primary.origin else {
        panic!("not a client request");
    };
    input.name = primary.name.clone();
    *digest = request_digest(&primary.target, input).unwrap();
    primary.revision = 0;
    primary.outbox.clear();
    primary
        .push(
            Initiator::Browser {
                sign_in_id: session.sign_in_id,
            },
            primary.issued_change().unwrap(),
        )
        .unwrap();
    primary.reserve_revoke().unwrap();
    for (actor, reason) in [
        (
            Initiator::Browser {
                sign_in_id: Uuid::from_u128(u128::MAX),
            },
            audit::CredentialRevocation::Explicit,
        ),
        (
            Initiator::CredentialMaintenance,
            audit::CredentialRevocation::AccountChanged,
        ),
        (
            Initiator::CredentialMaintenance,
            audit::CredentialRevocation::Expired,
        ),
    ] {
        let mut revoked = primary.clone();
        revoked.phase = CredentialRequestState::Revoked;
        revoked
            .push(
                actor,
                audit::Change::CredentialRevoked {
                    credential_id: revoked.id,
                    account_revision: revoked.facts.as_ref().unwrap().account_revision,
                    reason,
                },
            )
            .unwrap();
        assert!(revoked.bytes().unwrap().len() <= MAX_PRIMARY);
        for pending in &revoked.outbox {
            assert!(revoked.event(pending.delta.clone()).bytes().unwrap().len() <= 32 * 1024);
        }
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_pat_checks_share_fresh_reads_but_never_share_credentials() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let count = Arc::new(AtomicUsize::new(0));
    let reads = count.clone();
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_read_request_observer(Arc::new(move |_| {
            reads.fetch_add(1, Ordering::Relaxed);
        }));
    let h = Harness::with_ci_key_store("credential-sharing", store).await;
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
    let (_, wrong) = material(id);
    count.store(0, Ordering::Relaxed);
    let (valid, denied, sibling) = tokio::join!(
        auth.verify_personal_token(&issued.secret),
        auth.verify_personal_token(&wrong),
        auth.verify_personal_token(&issued.secret),
    );
    assert!(valid.is_some() && denied.is_none() && sibling.is_some());
    // A later request relies on the same check but still has to prove its secret.
    assert!(auth.verify_personal_token(&issued.secret).await.is_some());
    assert!(auth.verify_personal_token(&wrong).await.is_none());
    // Preparation, primary, inventory, account and material exactly once.
    assert_eq!(count.load(Ordering::Relaxed), 5);
    auth.delete_credential(&session.identity, &session, Family::PersonalToken, id)
        .await
        .unwrap();
    assert!(auth.verify_personal_token(&issued.secret).await.is_none());
    h.close().await;
}
