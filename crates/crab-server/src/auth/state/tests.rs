use super::*;
use crate::{
    RepositoryAccess,
    auth::{GitToken, key, oidc},
    cells::directory::{IdentityKey, identities::Identity as QualifiedIdentity},
    tests::auth::{Fixture, session_for},
};
use uuid::Uuid;

async fn qualified_session(f: &Fixture, session_key: Key) -> Arc<Session> {
    // Exercise accepted codec bounds through a real native registration and
    // immutable binding. TestEvidence models driver facts, not OAuth success.
    let prefix = "https://id.example/";
    let issuer = format!("{prefix}{}", "a".repeat(4096 - prefix.len()));
    let subject = "🦀".repeat(1024);
    IdentityKey {
        issuer: issuer.clone(),
        subject: subject.clone(),
    }
    .validate()
    .unwrap();
    let (snapshot, source, binding) = f.independent(&issuer, &subject).await;
    let base = session_for(&snapshot, source, &binding, session_key);
    let groups = (0..64)
        .map(|index| format!("{index:02}{}", "\\\"".repeat(255)))
        .collect::<Vec<_>>();
    assert_eq!(groups.iter().map(String::len).sum::<usize>(), 32 * 1024);
    let groups = oidc::groups(groups).unwrap();
    Arc::new(
        Session::new(
            base.context.clone(),
            base.account,
            base.identity.clone(),
            groups,
            now_epoch().unwrap() + 60,
            session_key,
        )
        .unwrap(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn qualified_maximum_claims_and_escaped_groups_survive_git_updates_and_identity_revocation() {
    let f = Fixture::new(crab_storage::Store::new(Arc::new(
        object_store::memory::InMemory::new(),
    )))
    .await;
    let session = qualified_session(&f, key("qualified-codec-bounds")).await;
    f.auth.store_session(session.clone()).await.unwrap();
    let path = f.auth.state.path(SESSION_KIND, &session.session_key);
    let connection = session.context.identity.connection.connection;
    let marker_path =
        f.auth
            .state
            .account_session_path(session.account, connection, &session.session_key);
    let (parent, _) = f
        .auth
        .state
        .store
        .get_with_etag_bounded(&path, SESSION_BYTES)
        .await
        .unwrap();
    let (marker, _) = f
        .auth
        .state
        .store
        .get_with_etag_bounded(&marker_path, MARKER_BYTES)
        .await
        .unwrap();
    assert!(parent.len() > 64 * 1024);
    assert!(marker.len() > 8 * 1024);
    // A separate auth instance proves current native context and storage reads;
    // this is not acceptance through the producer's in-memory session cache.
    let replica = f.replica().await;
    let loaded = replica
        .load_session(session.session_key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.context, session.context);
    assert_eq!(loaded.identity, session.identity);
    assert_eq!(loaded.groups, session.groups);
    let token_key = key("qualified-codec-git");
    replica
        .store_git_token(
            token_key,
            Arc::new(GitToken {
                repository_id: Uuid::now_v7(),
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
    assert!(replica.load_git_token(token_key).await.unwrap().is_some());
    replica.remove_git_tokens(&session).await.unwrap();
    assert!(replica.load_git_token(token_key).await.unwrap().is_none());
    assert!(
        replica
            .load_session(session.session_key)
            .await
            .unwrap()
            .is_some()
    );
    let identity = QualifiedIdentity {
        connection,
        identity: IdentityKey {
            issuer: session.identity.issuer.clone(),
            subject: session.identity.subject.clone(),
        },
    };
    assert_eq!(replica.revoke_identity(&identity).await.unwrap(), 1);
    assert!(
        f.auth
            .load_session(session.session_key)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        f.auth
            .state
            .store
            .get_with_etag_bounded(&marker_path, MARKER_BYTES)
            .await,
        Err(StorageError::NotFound { .. })
    ));
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_session_writes_fail_before_creating_objects_or_changing_a_parent() {
    let f = Fixture::new(crab_storage::Store::new(Arc::new(
        object_store::memory::InMemory::new(),
    )))
    .await;
    let base = qualified_session(&f, key("qualified-oversized-parent")).await;
    let mut identity = base.identity.clone();
    identity.name = "x".repeat(SESSION_BYTES as usize);
    let session = Arc::new(
        Session::new(
            base.context.clone(),
            base.account,
            identity,
            base.groups.clone(),
            base.expires_at,
            base.session_key,
        )
        .unwrap(),
    );
    assert!(matches!(
        f.auth.store_session(session.clone()).await,
        Err(AuthError::Invalid)
    ));
    let path = f.auth.state.path(SESSION_KIND, &session.session_key);
    let connection = session.context.identity.connection.connection;
    let marker_path =
        f.auth
            .state
            .account_session_path(session.account, connection, &session.session_key);
    for (path, ceiling) in [(&path, SESSION_BYTES), (&marker_path, MARKER_BYTES)] {
        assert!(matches!(
            f.auth
                .state
                .store
                .get_with_etag_bounded(path, ceiling)
                .await,
            Err(StorageError::NotFound { .. })
        ));
    }
    assert!(
        f.auth
            .load_session(session.session_key)
            .await
            .unwrap()
            .is_none()
    );
    // Native-valid claims fit the marker envelope. An oversized structural
    // marker is a codec refusal test, never a fabricated admitted identity.
    let marker = IdentitySessionMarker {
        schema_version: MARKER_FORMAT,
        connection,
        context_binding: session.context.digest().unwrap(),
        account: session.account,
        issuer: "x".repeat(MARKER_BYTES as usize),
        subject: session.identity.subject.clone(),
        session_key: session.session_key,
        expires_at: session.expires_at,
        git_tokens: vec![],
    };
    assert!(matches!(
        bounded_record(&marker, MARKER_BYTES),
        Err(AuthError::Invalid)
    ));
    assert!(matches!(
        f.auth
            .state
            .store
            .get_with_etag_bounded(&marker_path, MARKER_BYTES)
            .await,
        Err(StorageError::NotFound { .. })
    ));
    // A reader-valid parent near the ceiling must not become unreadable when
    // Git attachment appends its cleanup key. Use fresh native lifecycle pins.
    let provisioning = f
        .auth
        .state
        .validate_session_context(&base.context, base.account, &base.identity)
        .await
        .unwrap()
        .unwrap();
    let account = f.auth.state.account_state(base.account).await.unwrap();
    let template = StoredSession {
        format: SESSION_FORMAT,
        context: base.context.clone(),
        account: base.account,
        identity: base.identity.clone(),
        account_revision: account.revision,
        provisioning_revision: provisioning.state.revision(),
        groups: base.groups.clone(),
        csrf: base.csrf.clone(),
        expires_at: base.expires_at,
        git_tokens: vec![],
    };
    let size = serde_json::to_vec(&template).unwrap().len();
    let mut identity = base.identity.clone();
    identity.name = "x".repeat(SESSION_BYTES as usize - 32 - size + identity.name.len());
    let near = Arc::new(
        Session::new(
            base.context.clone(),
            base.account,
            identity,
            base.groups.clone(),
            base.expires_at,
            key("near-limit-git-parent"),
        )
        .unwrap(),
    );
    f.auth.store_session(near.clone()).await.unwrap();
    let parent_path = f.auth.state.path(SESSION_KIND, &near.session_key);
    let before = f
        .auth
        .state
        .store
        .get_with_etag_bounded(&parent_path, SESSION_BYTES)
        .await
        .unwrap();
    assert_eq!(before.0.len() as u64, SESSION_BYTES - 32);
    let token_key = key("oversized-attached-parent");
    assert!(matches!(
        f.auth
            .store_git_token(
                token_key,
                Arc::new(GitToken {
                    repository_id: Uuid::now_v7(),
                    session: near.clone(),
                    owner: "team".into(),
                    repository: "private".into(),
                    access: RepositoryAccess::Read,
                    close_related_issues: false,
                    revoked: AtomicBool::new(false),
                })
            )
            .await,
        Err(AuthError::Invalid)
    ));
    assert_eq!(
        f.auth
            .state
            .store
            .get_with_etag_bounded(&parent_path, SESSION_BYTES)
            .await
            .unwrap(),
        before
    );
    assert!(
        f.auth
            .load_session(near.session_key)
            .await
            .unwrap()
            .is_some()
    );
    assert!(matches!(
        f.auth
            .state
            .store
            .get_with_etag_bounded(&f.auth.state.path(GIT_KIND, &token_key), SESSION_BYTES)
            .await,
        Err(StorageError::NotFound { .. })
    ));
    f.close().await;
}
