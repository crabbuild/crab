use super::*;

#[tokio::test]
async fn session_and_git_credentials_keep_the_account_uuid_after_replica_reload() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let first = shared_auth(store.clone());
    let second = shared_auth(store);
    let session = active_session(key("account-session"));
    first.store_session(session.clone()).await.unwrap();
    let restored = second.load_session(session.session_key).await.unwrap();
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
    let token = second.load_git_token(token_key).await.unwrap();
    assert_eq!(Principal::git(token).account_id(), Some(session.account));
    let path = first.state.path("git-tokens", &token_key);
    let (body, etag) = first
        .state
        .store
        .get_with_etag_bounded(&path, 64 * 1024)
        .await
        .unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    value["account"] = json!(uuid::Uuid::from_u128(2));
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
    assert!(second.load_git_token(token_key).await.is_none());
}

#[tokio::test]
async fn session_account_disagreement_with_its_marker_denies_even_a_warm_cache() {
    for parent in [true, false] {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let auth = shared_auth(store.clone());
        let session = active_session(key("account-integrity"));
        auth.store_session(session.clone()).await.unwrap();
        auth.load_session(session.session_key).await.unwrap();
        let path = if parent {
            auth.state.path("account-sessions", &session.session_key)
        } else {
            auth.state.identity_session_path(
                &session.identity.issuer,
                &session.identity.subject,
                &session.session_key,
            )
        };
        let (body, etag) = store.get_with_etag_bounded(&path, 64 * 1024).await.unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        value["account"] = json!(uuid::Uuid::from_u128(2));
        store
            .update(
                &path,
                Bytes::from(serde_json::to_vec(&value).unwrap()),
                etag,
            )
            .await
            .unwrap();
        assert!(auth.load_session(session.session_key).await.is_none());
    }
}

#[tokio::test]
async fn unbound_tagged_sessions_require_sign_in_without_blocking_new_session_creation() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let auth = shared_auth(store.clone());
    let session = active_session(key("retained-session"));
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
    assert!(auth.load_session(session.session_key).await.is_none());
    auth.remove_session(session.session_key).await.unwrap();
    auth.store_session(session.clone()).await.unwrap();
    assert_eq!(
        auth.load_session(session.session_key)
            .await
            .unwrap()
            .account,
        session.account
    );
    auth.revoke_identity(&session.identity.issuer, &session.identity.subject)
        .await
        .unwrap();
    assert!(auth.load_session(session.session_key).await.is_none());
}

#[tokio::test]
async fn nil_account_cannot_start_a_session() {
    let auth = shared_auth(Store::new(Arc::new(object_store::memory::InMemory::new())));
    let mut session = active_session(key("nil-account"));
    Arc::get_mut(&mut session).unwrap().account = uuid::Uuid::nil();
    assert!(matches!(
        auth.store_session(session).await,
        Err(AuthError::Invalid)
    ));
}
