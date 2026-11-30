use super::*;

#[tokio::test]
async fn session_and_git_credentials_keep_the_account_uuid_after_replica_reload() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let f = Fixture::new(store.clone()).await;
    let first = f.replica().await;
    let second = f.replica().await;
    let session = f.session("alice", key("account-session"));
    first.store_session(session.clone()).await.unwrap();
    let restored = second
        .load_session(session.session_key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        Principal::user(restored).account_id(),
        Some(session.account)
    );
    let token_key = key("account-git-token");
    first
        .store_git_token(
            token_key,
            Arc::new(GitToken {
                repository_id: uuid::Uuid::from_u128(10),
                session: session.clone(),
                owner: "team".into(),
                repository: "private".into(),
                access: RepositoryAccess::Read,
                close_related_issues: false,
                revoked: AtomicBool::new(false),
            }),
        )
        .await
        .unwrap();
    let token = second.load_git_token(token_key).await.unwrap().unwrap();
    assert_eq!(Principal::git(token).account_id(), Some(session.account));
    let path = first.state.path("connection-git-tokens", &token_key);
    let (body, etag) = first
        .state
        .store
        .get_with_etag_bounded(&path, 64 * 1024)
        .await
        .unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    value["account"] = json!(f.bob.account);
    first
        .state
        .store
        .update(
            &path,
            Bytes::from(serde_json::to_vec(&value).unwrap()),
            etag,
        )
        .await
        .unwrap();
    assert!(second.load_git_token(token_key).await.unwrap().is_none());
    f.close().await;
}

#[tokio::test]
async fn session_account_disagreement_with_its_marker_denies_even_a_warm_cache() {
    for parent in [true, false] {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let f = Fixture::new(store.clone()).await;
        let auth = f.replica().await;
        let session = f.session("alice", key("account-integrity"));
        auth.store_session(session.clone()).await.unwrap();
        auth.load_session(session.session_key)
            .await
            .unwrap()
            .unwrap();
        let path = if parent {
            auth.state.path("connection-sessions", &session.session_key)
        } else {
            auth.state.account_session_path(
                session.account,
                session.context.identity.connection.connection,
                &session.session_key,
            )
        };
        let (body, etag) = store.get_with_etag_bounded(&path, 64 * 1024).await.unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        value["account"] = json!(f.bob.account);
        store
            .update(
                &path,
                Bytes::from(serde_json::to_vec(&value).unwrap()),
                etag,
            )
            .await
            .unwrap();
        assert!(
            auth.load_session(session.session_key)
                .await
                .unwrap()
                .is_none()
        );
        f.close().await;
    }
}

#[tokio::test]
async fn unbound_tagged_sessions_require_sign_in_without_blocking_new_session_creation() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let f = Fixture::new(store.clone()).await;
    let auth = f.replica().await;
    let session = f.session("alice", key("retained-session"));
    // v2.0.0-alpha.1 has no account UUID or record format in StoredSession.
    let record = json!({
        "identity":session.identity,"groups":[],"csrf":session.csrf,
        "expires_at":session.expires_at,"git_tokens":[]
    });
    let old_path = object_store::path::Path::from(format!(
        "{}/sessions/{}",
        auth.state.scim_prefix,
        hex_key(&session.session_key)
    ));
    store
        .create_strict(&old_path, Bytes::from(serde_json::to_vec(&record).unwrap()))
        .await
        .unwrap();
    // The tagged reader also required this v1 marker. Retain a complete,
    // otherwise usable old credential, rather than only an orphan parent.
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"crab identity sessions v1\0");
    hasher.update(session.identity.issuer.as_bytes());
    hasher.update(b"\0");
    hasher.update(session.identity.subject.as_bytes());
    let marker_path = object_store::path::Path::from(format!(
        "{}/identity-sessions/{}/{}.json",
        auth.state.scim_prefix,
        hasher.finalize().to_hex(),
        hex_key(&session.session_key)
    ));
    let marker = json!({
        "schema_version":1,"issuer":session.identity.issuer,
        "subject":session.identity.subject,"session_key":session.session_key,
        "expires_at":session.expires_at,"git_tokens":[]
    });
    store
        .create_strict(
            &marker_path,
            Bytes::from(serde_json::to_vec(&marker).unwrap()),
        )
        .await
        .unwrap();
    assert!(
        auth.load_session(session.session_key)
            .await
            .unwrap()
            .is_none()
    );
    auth.remove_session(session.session_key).await.unwrap();
    auth.store_session(session.clone()).await.unwrap();
    assert_eq!(
        auth.load_session(session.session_key)
            .await
            .unwrap()
            .unwrap()
            .account,
        session.account
    );
    auth.revoke_identity(&f.alice.identity).await.unwrap();
    assert!(
        auth.load_session(session.session_key)
            .await
            .unwrap()
            .is_none()
    );
    f.close().await;
}

#[tokio::test]
async fn nil_account_cannot_start_a_session() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let auth = f.replica().await;
    let mut session = f.session("alice", key("nil-account"));
    Arc::get_mut(&mut session).unwrap().account = uuid::Uuid::nil();
    assert!(matches!(
        auth.store_session(session).await,
        Err(AuthError::Invalid)
    ));
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn malformed_local_credentials_deny_a_warm_cache_without_adopting_missing_context() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let f = Fixture::new(store.clone()).await;
    let auth = &f.auth;
    for (index, kind) in [
        "session-json",
        "missing-context",
        "marker-json",
        "marker-connection",
    ]
    .into_iter()
    .enumerate()
    {
        let session = f.session("alice", key(&format!("malformed-{index}")));
        auth.store_session(session.clone()).await.unwrap();
        assert!(
            auth.load_session(session.session_key)
                .await
                .unwrap()
                .is_some()
        );
        let path = if kind.starts_with("marker") {
            auth.state.account_session_path(
                session.account,
                session.context.identity.connection.connection,
                &session.session_key,
            )
        } else {
            auth.state.path("connection-sessions", &session.session_key)
        };
        let (body, etag) = store
            .get_with_etag_bounded(&path, 128 * 1024)
            .await
            .unwrap();
        let malformed = if kind.ends_with("json") {
            Bytes::from_static(b"{")
        } else {
            let mut value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            value
                .as_object_mut()
                .unwrap()
                .remove(if kind == "missing-context" {
                    "context"
                } else {
                    "connection"
                });
            Bytes::from(serde_json::to_vec(&value).unwrap())
        };
        store.update(&path, malformed, etag).await.unwrap();
        assert!(
            auth.load_session(session.session_key)
                .await
                .unwrap()
                .is_none(),
            "{kind}"
        );
    }
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn native_authority_outage_is_an_error_instead_of_an_anonymous_or_cached_session() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let session = f.session("alice", key("native-outage"));
    f.auth.store_session(session.clone()).await.unwrap();
    assert!(
        f.auth
            .load_session(session.session_key)
            .await
            .unwrap()
            .is_some()
    );
    f.close().await;
    let error = f
        .auth
        .load_session(session.session_key)
        .await
        .err()
        .unwrap();
    let AuthError::SessionVerification { source } = error else {
        panic!("Missing shared authority error")
    };
    assert!(matches!(source.as_ref(), AuthError::NativeAuthority(_)));
}

#[tokio::test(flavor = "multi_thread")]
async fn equal_claims_in_an_independent_connection_do_not_inherit_original_scim_or_groups() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let auth = &f.auth;
    let original = f.session("alice", key("original-source"));
    auth.store_session(original.clone()).await.unwrap();
    let (snapshot, source, binding) = f
        .independent(f.snapshot.evidence.client.issuer(), "alice")
        .await;
    assert_eq!(binding.account, f.alice.account);
    assert_eq!(binding.identity.identity, f.alice.identity.identity);
    assert_ne!(binding.identity.connection, f.alice.identity.connection);
    let mut independent = crate::tests::auth::session_for(
        &snapshot,
        source.clone(),
        &binding,
        key("independent-source"),
    );
    Arc::get_mut(&mut independent)
        .unwrap()
        .groups
        .push("engineering".into());
    auth.store_session(independent.clone()).await.unwrap();
    let original_identity = auth.original_identity("alice").await.unwrap();
    auth.apply_managed(
        &original_identity,
        accounts::Managed {
            id: uuid::Uuid::now_v7(),
            version: 1,
            active: false,
        },
    )
    .await
    .unwrap();
    assert!(
        auth.load_session(original.session_key)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        auth.load_session(independent.session_key)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        auth.mention_group(
            binding.account,
            &[crate::RepositoryGroup {
                group: "engineering".into(),
                access: RepositoryAccess::Read
            }]
        )
        .await
        .unwrap()
        .is_none()
    );
    auth.revoke_identity(&f.alice.identity).await.unwrap();
    assert!(
        auth.load_session(independent.session_key)
            .await
            .unwrap()
            .is_some()
    );
    let held = auth
        .set_account_suspended(f.alice.account, 0, true)
        .await
        .unwrap();
    assert!(
        auth.load_session(independent.session_key)
            .await
            .unwrap()
            .is_none()
    );
    auth.set_account_suspended(f.alice.account, held.revision, false)
        .await
        .unwrap();
    assert!(
        auth.load_session(independent.session_key)
            .await
            .unwrap()
            .is_none()
    );
    let fresh = crate::tests::auth::session_for(
        &snapshot,
        source,
        &binding,
        key("independent-after-global-hold"),
    );
    auth.store_session(fresh.clone()).await.unwrap();
    assert!(
        auth.load_session(fresh.session_key)
            .await
            .unwrap()
            .is_some()
    );
    f.close().await;
}
