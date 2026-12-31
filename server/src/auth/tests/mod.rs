use super::*;
use bytes::Bytes;
use openidconnect::{ClientId, core::CoreProviderMetadata};
use serde_json::json;
use url::Url;

mod accounts;
mod session_reads;

#[tokio::test]
async fn expired_sessions_are_rejected_and_https_cookies_cannot_be_shadowed() {
    let auth = shared_auth(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let cookie = auth.cookie(false, "test-token", SESSION_LIFETIME).unwrap();
    assert_eq!(
        cookie,
        "__Host-crab_session=test-token; Path=/; HttpOnly; SameSite=Lax; Max-Age=28800; Secure"
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        HeaderValue::from_static("__Host-crab_session=test-token"),
    );
    let session = Arc::new(Session {
        github_login: None,
        sign_in_id: uuid::Uuid::new_v4(),
        groups: Vec::new(),
        identity: Identity {
            issuer: "https://identity.example".into(),
            subject: "alice".into(),
            name: "Alice".into(),
        },
        csrf: "test-csrf".into(),
        expires_at: now_epoch().unwrap() - 1,
        session_key: key("test-token"),
        revoked: AtomicBool::new(false),
    });
    assert!(auth.store_session(Arc::clone(&session)).await.is_err());
    auth.sessions
        .lock()
        .await
        .insert(key("test-token"), Arc::clone(&session));
    let principal = Principal::git(Arc::new(GitToken {
        key: key("test-git-token"),
        repository_id: uuid::Uuid::from_u128(1),
        session,
        owner: "team".into(),
        repository: "private".into(),
        access: RepositoryAccess::Write,
        close_related_issues: false,
        revoked: AtomicBool::new(false),
    }));
    assert!(!principal.authenticated());
    assert!(!auth.principal(&headers).await.authenticated());
    assert!(auth.sessions.lock().await.is_empty());
    headers.append(
        header::COOKIE,
        HeaderValue::from_static("__Host-crab_session=shadow"),
    );
    assert!(cookie_value(&headers, "__Host-crab_session").is_none());
}

pub(in crate::auth) async fn shared_auth(store: Store) -> Authentication {
    let auth = unprepared_auth(store);
    for _ in 0..100 {
        if auth.prepare_account_audit().await.unwrap()
            == crate::auth::accounts::audit::Preparation::Ready
        {
            return auth;
        }
    }
    panic!("auth fixture preparation did not finish");
}

pub(in crate::auth) fn unprepared_auth(store: Store) -> Authentication {
    let config = OidcConfig {
        provider: AuthProvider::Oidc,
        issuer: openidconnect::IssuerUrl::new("https://id.example".into()).unwrap(),
        public_url: Url::parse("https://git.example").unwrap(),
        client_id: "crab".into(),
        client_secret_file: None,
        state_key_file: None,
        scim_token_file: None,
        github: None,
    };
    let metadata: CoreProviderMetadata = serde_json::from_value(json!({
        "issuer":"https://id.example",
        "authorization_endpoint":"https://id.example/auth",
        "jwks_uri":"https://id.example/keys",
        "response_types_supported":["code"],
        "subject_types_supported":["public"],
        "id_token_signing_alg_values_supported":["RS256"]
    }))
    .unwrap();
    Authentication {
        config,
        secret: None,
        http: reqwest::Client::new(),
        oidc: OnceCell::new_with(Some(DiscoveredOidc {
            client: Client::from_provider_metadata(metadata, ClientId::new("crab".into()), None),
            groups_scope: false,
            can_sign_up: false,
        })),
        sessions: Mutex::new(HashMap::new()),
        git_tokens: Mutex::default(),
        personal_checks: Mutex::default(),
        state: AuthState {
            store,
            prefix: "root/.crab/http-server/v1/auth".into(),
            account_prefix: "root/.crab/http-server/v1/accounts".into(),
            require_provisioning: false,
            session_preparation_scan: Arc::default(),
            account_audit_scan: Arc::default(),
            account_audit_preparation_scan: Arc::default(),
            pending_checks: Arc::default(),
            credential_preparation_scan: Arc::default(),
            credentials_prepared: Arc::default(),
            known_credentials: Arc::default(),
            flow_preparation_scan: Arc::default(),
        },
        cursor_key: [7; 32],
        webhook_key: None,
        agent_key: None,
        mirror_key: None,
        s3_key: None,
        xet_key: None,
        credential_key: None,
        scim_key: None,
        device_admission: Mutex::default(),
        scim_admission: Semaphore::new(4),
        admission: Semaphore::new(1),
        logout_admission: Semaphore::new(1),
    }
}

pub(in crate::auth) fn active_session(session_key: Key) -> Arc<Session> {
    Arc::new(Session {
        github_login: None,
        sign_in_id: uuid::Uuid::new_v4(),
        identity: Identity {
            issuer: "https://id.example".into(),
            subject: "alice".into(),
            name: "Alice".into(),
        },
        groups: Vec::new(),
        csrf: "csrf".into(),
        expires_at: now_epoch().unwrap() + 600,
        session_key,
        revoked: AtomicBool::new(false),
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn cached_session_validation_reads_all_durable_authorities_concurrently() {
    struct Gate {
        entered: Semaphore,
        release: Semaphore,
        cancellation: tokio_util::sync::CancellationToken,
    }

    #[async_trait::async_trait]
    impl crab_storage::ReadAdmission for Gate {
        fn cancellation(&self) -> &tokio_util::sync::CancellationToken {
            &self.cancellation
        }

        async fn request(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            self.entered.add_permits(1);
            self.release.acquire().await?.forget();
            Ok(())
        }

        async fn bytes(&self, _: u64) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            Ok(())
        }
    }

    let mut auth = shared_auth(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let session = active_session(key("parallel"));
    auth.store_session(session.clone()).await.unwrap();
    auth.load_session(session.session_key).await.unwrap();
    let gate = Arc::new(Gate {
        entered: Semaphore::new(0),
        release: Semaphore::new(0),
        cancellation: tokio_util::sync::CancellationToken::new(),
    });
    auth.state.store = auth.state.store.clone().with_read_admission(gate.clone());
    let auth = Arc::new(auth);
    let pending = tokio::spawn(async move { auth.load_session(session.session_key).await });
    tokio::time::timeout(Duration::from_secs(5), gate.entered.acquire_many(3))
        .await
        .unwrap()
        .unwrap()
        .forget();
    gate.release.add_permits(3);
    assert!(
        tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .unwrap()
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn cached_session_never_bypasses_missing_or_expired_durable_state() {
    for (kind, expired) in [
        ("sessions", false),
        ("marker", false),
        ("sessions", true),
        ("marker", true),
    ] {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let auth = shared_auth(store.clone()).await;
        let session = active_session(key("fresh-durable-state"));
        auth.store_session(session.clone()).await.unwrap();
        auth.load_session(session.session_key).await.unwrap();
        let path = if kind == "sessions" {
            auth.state.path(kind, &session.session_key)
        } else {
            auth.state.identity_session_path(
                &session.identity.issuer,
                &session.identity.subject,
                &session.session_key,
            )
        };
        if expired {
            let (body, _) = store.get_with_etag_bounded(&path, 64 * 1024).await.unwrap();
            let mut value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            value["expires_at"] = json!(0);
            store
                .put_overwrite(&path, Bytes::from(serde_json::to_vec(&value).unwrap()))
                .await
                .unwrap();
        } else {
            store.delete(&path).await.unwrap();
        }
        assert!(
            auth.load_session(session.session_key).await.is_none(),
            "{kind}, expired={expired}"
        );
    }
}

#[tokio::test]
async fn stale_cached_identity_cannot_replace_the_current_marker_location() {
    let auth = shared_auth(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let session = active_session(key("current-marker"));
    auth.store_session(session.clone()).await.unwrap();
    let mut stale = active_session(session.session_key);
    Arc::get_mut(&mut stale).unwrap().identity.subject = "outdated".into();
    auth.sessions
        .lock()
        .await
        .insert(session.session_key, stale.clone());
    let current = auth.load_session(session.session_key).await.unwrap();
    assert_eq!(
        (current.identity.subject.as_str(), stale.active()),
        ("alice", false)
    );
}

#[tokio::test]
async fn shared_state_crosses_replica_boundaries_and_consumes_flows_once() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let first = shared_auth(store.clone()).await;
    let second = shared_auth(store).await;
    let session_key = key("browser-token");
    let session = Arc::new(Session {
        github_login: None,
        sign_in_id: uuid::Uuid::new_v4(),
        groups: Vec::new(),
        identity: Identity {
            issuer: "https://id.example".into(),
            subject: "alice".into(),
            name: "Alice".into(),
        },
        csrf: "csrf".into(),
        expires_at: now_epoch().unwrap() + 600,
        session_key,
        revoked: AtomicBool::new(false),
    });
    first.store_session(Arc::clone(&session)).await.unwrap();
    drain_account_audit(&first).await;
    let second_session = second.load_session(session_key).await.unwrap();
    assert!(second_session.active());

    let git_key = key("git-token");
    first
        .store_git_token(Arc::new(GitToken {
            key: git_key,
            repository_id: uuid::Uuid::from_u128(1),
            session,
            owner: "team".into(),
            repository: "private".into(),
            access: RepositoryAccess::Write,
            close_related_issues: false,
            revoked: AtomicBool::new(false),
        }))
        .await
        .unwrap();
    assert!(second.load_git_token(git_key).await.unwrap().active());
    second.remove_git_tokens(&second_session).await.unwrap();
    assert!(first.load_git_token(git_key).await.is_none());

    let flow_key = key("login-state");
    first
        .store_flow(
            flow_key,
            Flow {
                provider: AuthProvider::Oidc,
                nonce: Nonce::new("nonce".into()),
                verifier: PkceCodeVerifier::new("v".repeat(43)),
                return_to: Destination::Login("/team/private".into()),
                expires_at: now_epoch().unwrap() + 60,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        second.take_flow(flow_key).await.unwrap().flow.return_to,
        Destination::Login("/team/private".into())
    );
    assert!(matches!(
        first.take_flow(flow_key).await,
        Err(AuthError::Invalid)
    ));
}

#[tokio::test]
async fn detached_git_token_stays_revoked_across_replicas_when_cleanup_is_interrupted() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let issuer = shared_auth(store.clone()).await;
    let replica = shared_auth(store.clone()).await;
    let session = active_session(key("browser-session"));
    let session_key = session.session_key;
    let token_key = key("git-token");
    issuer.store_session(session.clone()).await.unwrap();
    drain_account_audit(&issuer).await;
    issuer
        .store_git_token(Arc::new(GitToken {
            key: token_key,
            repository_id: uuid::Uuid::from_u128(1),
            session,
            owner: "team".into(),
            repository: "private".into(),
            access: RepositoryAccess::Read,
            close_related_issues: false,
            revoked: AtomicBool::new(false),
        }))
        .await
        .unwrap();
    assert!(replica.load_git_token(token_key).await.is_some());

    // The marker owns detachment; retain the static child to model failed cleanup.
    let live = issuer.load_session(session_key).await.unwrap();
    issuer.remove_git_tokens(&live).await.unwrap();
    let restarted = shared_auth(store).await;
    let session = restarted.load_session(session_key).await.unwrap();
    restarted.remove_git_tokens(&session).await.unwrap();
    assert!(session.active());
    assert!(replica.load_git_token(token_key).await.is_none());
    assert!(restarted.load_git_token(token_key).await.is_none());
}

#[tokio::test]
async fn a_checked_git_token_is_reused_until_a_revocation_is_reported() {
    enum Revocation {
        Tokens,
        Session,
        Account,
    }
    let case = |revocation| async move {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let issuer = shared_auth(store.clone()).await;
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = Arc::clone(&reads);
        let replica = shared_auth(store.with_read_request_observer(Arc::new(move |_| {
            observed.fetch_add(1, Ordering::Relaxed);
        })))
        .await;
        let session = active_session(key("browser-session"));
        let token_key = key("git-token");
        issuer.store_session(session.clone()).await.unwrap();
        drain_account_audit(&issuer).await;
        let token = GitToken {
            key: token_key,
            repository_id: uuid::Uuid::from_u128(1),
            session: session.clone(),
            owner: "team".into(),
            repository: "private".into(),
            access: RepositoryAccess::Write,
            close_related_issues: false,
            revoked: AtomicBool::new(false),
        };
        issuer.store_git_token(Arc::new(token)).await.unwrap();
        assert!(replica.load_git_token(token_key).await.is_some());
        reads.store(0, Ordering::Relaxed);
        assert!(replica.load_git_token(token_key).await.is_some());
        assert_eq!(reads.load(Ordering::Relaxed), 0);

        match revocation {
            Revocation::Tokens => issuer.remove_git_tokens(&session).await.unwrap(),
            Revocation::Session => issuer.remove_session(session.session_key).await.unwrap(),
            Revocation::Account => {
                issuer
                    .set_account_suspended([1; 32], "alice", 0, true)
                    .await
                    .unwrap();
            }
        }
        assert!(replica.load_git_token(token_key).await.is_none());
    };
    tokio::join!(
        case(Revocation::Tokens),
        case(Revocation::Session),
        case(Revocation::Account),
    );
}

#[tokio::test]
async fn reactivation_requires_new_sessions_on_every_replica() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let operator = shared_auth(store.clone()).await;
    let replica = shared_auth(store.clone()).await;
    let session_key = key("before-suspension");
    operator
        .store_session(active_session(session_key))
        .await
        .unwrap();
    assert!(replica.load_session(session_key).await.is_some());

    let suspended = operator
        .set_account_suspended([1; 32], "alice", 0, true)
        .await
        .unwrap();
    assert!(replica.load_session(session_key).await.is_none());
    assert!(matches!(
        replica
            .store_session(active_session(key("during-suspension")))
            .await,
        Err(AuthError::Suspended)
    ));
    assert!(matches!(
        replica
            .set_account_suspended([1; 32], "alice", 0, false)
            .await,
        Err(AuthError::AccountChanged)
    ));

    drain_account_audit(&replica).await;
    replica
        .set_account_suspended([1; 32], "alice", suspended.revision, false)
        .await
        .unwrap();
    let restarted = shared_auth(store).await;
    assert!(restarted.load_session(session_key).await.is_none());
    let fresh_key = key("after-reactivation");
    operator
        .store_session(active_session(fresh_key))
        .await
        .unwrap();
    assert!(restarted.load_session(fresh_key).await.is_some());
}

#[tokio::test]
async fn suspended_accounts_lose_mention_group_evidence() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let operator = shared_auth(store.clone()).await;
    let replica = shared_auth(store).await;
    let mut session = active_session(key("mention-group"));
    Arc::get_mut(&mut session)
        .unwrap()
        .groups
        .push("engineering".into());
    operator.store_session(session).await.unwrap();
    let grants = [crate::RepositoryGroup {
        group: "engineering".into(),
        access: RepositoryAccess::Read,
    }];
    assert!(
        replica
            .mention_group("alice", &grants)
            .await
            .unwrap()
            .is_some()
    );

    operator
        .set_account_suspended([1; 32], "alice", 0, true)
        .await
        .unwrap();
    assert!(
        replica
            .mention_group("alice", &grants)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn session_without_its_identity_marker_is_rejected() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let auth = shared_auth(store).await;
    let session = Arc::new(Session {
        github_login: None,
        sign_in_id: uuid::Uuid::new_v4(),
        groups: Vec::new(),
        identity: Identity {
            issuer: "https://id.example".into(),
            subject: "alice".into(),
            name: "Alice".into(),
        },
        csrf: "csrf".into(),
        expires_at: now_epoch().unwrap() + 600,
        session_key: key("unindexed"),
        revoked: AtomicBool::new(false),
    });
    auth.store_session(Arc::clone(&session)).await.unwrap();
    let state = &auth.state;
    state
        .delete_if_present(&state.identity_session_path(
            &session.identity.issuer,
            &session.identity.subject,
            &session.session_key,
        ))
        .await
        .unwrap();

    assert!(auth.load_session(session.session_key).await.is_none());
}

#[tokio::test]
async fn failed_session_creation_keeps_a_denying_pending_marker() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let auth = shared_auth(store.clone()).await;
    let session = active_session(key("duplicate"));
    store
        .create_strict(
            &auth.state.path("sessions", &session.session_key),
            Bytes::from_static(b"occupied"),
        )
        .await
        .unwrap();
    assert!(auth.store_session(session.clone()).await.is_err());
    let path = auth.state.identity_session_path(
        &session.identity.issuer,
        &session.identity.subject,
        &session.session_key,
    );
    assert_eq!(
        auth.state.marker(&path).await.unwrap().0.phase,
        session_state::Phase::Pending
    );
    assert!(auth.load_session(session.session_key).await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn token_attachment_racing_revocation_cannot_leave_a_usable_credential() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let auth = shared_auth(store.clone()).await;
    for index in 0..8 {
        let session = Arc::new(Session {
            github_login: None,
            sign_in_id: uuid::Uuid::new_v4(),
            groups: Vec::new(),
            identity: Identity {
                issuer: "https://id.example".into(),
                subject: "alice".into(),
                name: "Alice".into(),
            },
            csrf: "csrf".into(),
            expires_at: now_epoch().unwrap() + 600,
            session_key: key(&format!("race-{index}")),
            revoked: AtomicBool::new(false),
        });
        auth.store_session(Arc::clone(&session)).await.unwrap();
        drain_account_audit(&auth).await;
        let token_key = key(&format!("race-token-{index}"));
        let token = Arc::new(GitToken {
            key: token_key,
            repository_id: uuid::Uuid::from_u128(1),
            session: Arc::clone(&session),
            owner: "team".into(),
            repository: "private".into(),
            access: RepositoryAccess::Read,
            close_related_issues: false,
            revoked: AtomicBool::new(false),
        });
        let (_, removed) = tokio::join!(
            auth.store_git_token(token),
            auth.remove_session(session.session_key)
        );
        removed.unwrap();
        assert!(auth.load_git_token(token_key).await.is_none());
        // An uncertain static write may remain, but cannot authenticate without
        // the exact live marker descriptor; audit cleanup owns retained evidence.
        assert!(
            shared_auth(store.clone())
                .await
                .load_git_token(token_key)
                .await
                .is_none()
        );
    }
}

pub(in crate::auth) async fn drain_account_audit(auth: &Authentication) {
    use crate::cells::{Address, directory::security_audit, runtime};
    let temp = tempfile::tempdir().unwrap();
    let node = runtime::test_node(temp.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let result = async {
        node.client.initialize(Address::Directory).await?;
        node.client
            .command::<security_audit::Prepare>(
                Address::Directory,
                crate::app::mutation_identity().map_err(crate::cells::Error::sdk)?,
                (),
            )
            .await?;
        let mut acknowledged_in_sweep = 0;
        let mut observed_boundary = false;
        for _ in 0..100 {
            let progress = auth
                .reconcile_account_audit(&node.client, true)
                .await
                .map_err(crate::cells::Error::sdk)?;
            if progress.failed != 0 {
                return Err(crate::cells::Error::Invalid(
                    "account audit fixture could not deliver",
                ));
            }
            acknowledged_in_sweep += progress.acknowledged;
            if progress.sweep_complete {
                if observed_boundary && acknowledged_in_sweep == 0 {
                    return Ok(());
                }
                // An existing cursor may start mid-sweep. Only a whole
                // subsequently observed idle sweep proves this fixture drained.
                observed_boundary = true;
                acknowledged_in_sweep = 0;
            }
        }
        Err(crate::cells::Error::Invalid(
            "account audit fixture did not drain",
        ))
    }
    .await;
    runtime::finish_shutdown(
        node.node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
    result.unwrap();
}
