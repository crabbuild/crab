use super::super::state::{MARKER_BYTES, SESSION_BYTES};
use super::*;
use crate::{cells::directory::IdentityKey, tests::http::Harness};

fn session(account: uuid::Uuid, session_key: Key) -> Session {
    // These are accepted codec bounds, not claims obtained through OAuth. The
    // account itself is registered by the real Harness Directory bootstrap.
    let prefix = "https://identity.example/";
    let identity = Identity {
        issuer: format!("{prefix}{}", "🦀".repeat(4096 - prefix.chars().count())),
        subject: "🦀".repeat(1024),
        name: "Bounded codec account".into(),
    };
    IdentityKey {
        issuer: identity.issuer.clone(),
        subject: identity.subject.clone(),
    }
    .validate()
    .unwrap();
    let groups = (0..64)
        .map(|index| format!("{index:02}{}", "\\\"".repeat(255)))
        .collect::<Vec<_>>();
    assert_eq!(groups.iter().map(String::len).sum::<usize>(), 32 * 1024);
    let groups = oidc::groups(groups).unwrap();
    Session {
        account,
        identity,
        groups,
        csrf: "bounded-session-csrf".into(),
        expires_at: now_epoch().unwrap() + 60,
        session_key,
        revoked: AtomicBool::new(false),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn accepted_utf8_claims_and_escaped_groups_survive_session_token_and_revocation_reads() {
    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let account = h.account_id("alice-id").await;
    let session = Arc::new(session(account, key("session-codec-bound")));
    auth.store_session(session.clone()).await.unwrap();
    let path = auth.state.path("account-sessions", &session.session_key);
    let marker_path = auth.state.identity_session_path(
        &session.identity.issuer,
        &session.identity.subject,
        &session.session_key,
    );
    let (parent, _) = auth
        .state
        .store
        .get_with_etag_bounded(&path, SESSION_BYTES)
        .await
        .unwrap();
    let (marker, _) = auth
        .state
        .store
        .get_with_etag_bounded(&marker_path, MARKER_BYTES)
        .await
        .unwrap();
    assert!(parent.len() > 64 * 1024);
    assert!(marker.len() > 8 * 1024);
    let loaded = auth.load_session(session.session_key).await.unwrap();
    assert_eq!(loaded.identity, session.identity);
    assert_eq!(loaded.groups, session.groups);
    let repository = h.server.repositories.values()[0].clone();
    let token_key = key("session-codec-bound-git");
    auth.store_git_token(
        token_key,
        Arc::new(GitToken {
            repository_id: repository.id,
            session: loaded,
            owner: "team".into(),
            repository: "private".into(),
            access: RepositoryAccess::Read,
            close_related_issues: false,
            revoked: AtomicBool::new(false),
        }),
    )
    .await
    .unwrap();
    assert!(auth.load_git_token(token_key).await.is_some());
    auth.remove_git_tokens(&session).await.unwrap();
    assert!(auth.load_git_token(token_key).await.is_none());
    assert!(auth.load_session(session.session_key).await.is_some());
    assert_eq!(
        auth.revoke_identity(&session.identity.issuer, &session.identity.subject)
            .await
            .unwrap(),
        1
    );
    assert!(auth.load_session(session.session_key).await.is_none());
    assert!(matches!(
        auth.state
            .store
            .get_with_etag_bounded(&marker_path, MARKER_BYTES)
            .await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_serialized_parent_or_marker_is_rejected_before_either_object_is_written() {
    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let account = h.account_id("alice-id").await;
    for oversized_marker in [false, true] {
        let mut session = session(
            account,
            key(if oversized_marker {
                "oversized-marker"
            } else {
                "oversized-parent"
            }),
        );
        if oversized_marker {
            session.identity.issuer = "x".repeat(MARKER_BYTES as usize);
        } else {
            session.identity.name = "x".repeat(SESSION_BYTES as usize);
        }
        let session = Arc::new(session);
        let path = auth.state.path("account-sessions", &session.session_key);
        let marker = auth.state.identity_session_path(
            &session.identity.issuer,
            &session.identity.subject,
            &session.session_key,
        );
        assert!(matches!(
            auth.store_session(session.clone()).await,
            Err(AuthError::Invalid)
        ));
        for (path, ceiling) in [(path, SESSION_BYTES), (marker, MARKER_BYTES)] {
            assert!(matches!(
                auth.state.store.get_with_etag_bounded(&path, ceiling).await,
                Err(crab_storage::StorageError::NotFound { .. })
            ));
        }
        assert!(auth.load_session(session.session_key).await.is_none());
    }
    h.close().await;
}
