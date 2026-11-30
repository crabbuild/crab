use super::*;

fn tenant() -> Owner {
    Owner::Tenant {
        tenant: Uuid::now_v7(),
    }
}

async fn authorize_test(provider: &ResolvedConnectionTest) -> (String, Nonce, PkceCodeVerifier) {
    let state = CsrfToken::new_random();
    let nonce = Nonce::new_random();
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let destination = provider.begin(&state, &nonce, &challenge).unwrap();
    assert_eq!(
        destination
            .query_pairs()
            .find(|(key, _)| key == "scope")
            .unwrap()
            .1,
        match &provider.snapshot().client {
            ClientConfig::Oidc { .. } => "openid",
            ClientConfig::GitHub { .. } => "read:user",
        }
    );
    assert!(!destination.query_pairs().any(|(key, _)| key == "claims"));
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let response = http.get(destination).send().await.unwrap();
    assert!(response.status().is_redirection());
    let callback = Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
    assert_eq!(
        callback.as_str().split('?').next().unwrap(),
        provider.snapshot().callback
    );
    let query = callback
        .query_pairs()
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(query["state"], state.secret().as_str());
    provider
        .snapshot()
        .validate_authorization_response(query.get("iss").map(|value| value.as_ref()))
        .unwrap();
    (query["code"].to_string(), nonce, verifier)
}

#[tokio::test]
async fn tenant_oidc_test_earns_only_owner_bound_configuration_evidence_and_never_a_serving_provider()
 {
    let (provider, task) = start_provider(0).await;
    let owner = tenant();
    let key = [31; 32];
    let selected = resolve_connection_test(
        Uuid::now_v7(),
        owner,
        &oidc(&provider, None),
        &public(),
        &key,
    )
    .await
    .unwrap();
    let snapshot = selected.snapshot().clone();
    snapshot.validate_connection_test(owner).unwrap();
    assert!(snapshot.validate().is_err());
    assert!(resume_test(&snapshot, &public(), &key).await.is_err());
    let requests = provider.metadata_requests.load(Ordering::SeqCst);
    for wrong in [
        Owner::Platform,
        tenant(),
        Owner::Tenant {
            tenant: Uuid::nil(),
        },
    ] {
        assert!(
            resume_connection_test(&snapshot, wrong, &public(), &key)
                .await
                .is_err()
        );
    }
    assert_eq!(provider.metadata_requests.load(Ordering::SeqCst), requests);
    let (code, nonce, verifier) = authorize_test(&selected).await;
    provider.rotated.store(true, Ordering::SeqCst);
    let resumed = resume_connection_test(&snapshot, owner, &public(), &key)
        .await
        .unwrap();
    let evidence = resumed.finish(&code, &nonce, verifier).await.unwrap();
    assert_eq!(evidence.client, snapshot.client);
    assert_eq!(evidence.callback, snapshot.callback);
    assert_eq!(evidence.endpoints, snapshot.endpoints);
    assert_ne!(evidence.network_evidence, [0; 32]);
    let value = serde_json::to_value(&evidence).unwrap();
    for private_claim in ["identity", "groups", "acr", "amr", "auth_time"] {
        assert!(value.get(private_claim).is_none(), "{private_claim}");
    }
    assert!(!value.to_string().contains("alice-id"));
    let runtime = RuntimeSnapshot {
        connection: snapshot.connection,
        owner,
        generation: 1,
        draft_version: 1,
        test: Uuid::now_v7(),
        evidence,
    };
    assert!(resolve_runtime(&runtime, &public(), &key).await.is_err());
    assert_eq!(provider.exchanges.load(Ordering::SeqCst), 1);
    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn tenant_test_rechecks_secret_callback_and_exact_pinned_endpoints_before_exchange() {
    let (provider, task) = start_provider(0).await;
    provider.confidential.store(true, Ordering::SeqCst);
    let owner = tenant();
    let key = [32; 32];
    let file = secret();
    let selected = resolve_connection_test(
        Uuid::now_v7(),
        owner,
        &oidc(&provider, Some(&file)),
        &public(),
        &key,
    )
    .await
    .unwrap();
    let snapshot = selected.snapshot().clone();
    let (code, nonce, verifier) = authorize_test(&selected).await;
    std::fs::write(file.path(), b"changed-after-test-begin").unwrap();
    assert!(selected.finish(&code, &nonce, verifier).await.is_err());
    assert!(
        resume_connection_test(&snapshot, owner, &public(), &key)
            .await
            .is_err()
    );
    assert_eq!(provider.exchanges.load(Ordering::SeqCst), 0);
    std::fs::write(file.path(), b"fixture-only-secret\r\n").unwrap();
    let before = provider.metadata_requests.load(Ordering::SeqCst);
    for callback in [
        format!(
            "http://127.0.0.1:9000/auth/connections/{}/callback",
            Uuid::now_v7()
        ),
        format!(
            "http://127.0.0.1:9001/auth/connections/{}/callback",
            snapshot.connection
        ),
    ] {
        let mut changed = snapshot.clone();
        changed.callback = callback;
        assert!(
            resume_connection_test(&changed, owner, &public(), &key)
                .await
                .is_err()
        );
    }
    assert_eq!(provider.metadata_requests.load(Ordering::SeqCst), before);
    let untested = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits = untested.clone();
    let trap = axum::Router::new().route(
        "/untested-jwks",
        axum::routing::get(move || {
            let hits = hits.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                axum::Json(serde_json::json!({"keys":[]}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = format!("http://{}/untested-jwks", listener.local_addr().unwrap());
    let trap_task = tokio::spawn(async move {
        axum::serve(listener, trap).await.unwrap();
    });
    provider
        .metadata
        .lock()
        .await
        .insert("jwks_uri".into(), serde_json::json!(destination));
    let jwks = provider.jwks_requests.load(Ordering::SeqCst);
    assert!(
        resume_connection_test(&snapshot, owner, &public(), &key)
            .await
            .is_err()
    );
    assert_eq!(provider.jwks_requests.load(Ordering::SeqCst), jwks);
    assert_eq!(untested.load(Ordering::SeqCst), 0);
    assert_eq!(provider.exchanges.load(Ordering::SeqCst), 0);
    trap_task.abort();
    let _ = trap_task.await;
    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn tenant_tests_refuse_github_and_production_loopback_before_network_or_secret_reads() {
    let (provider, task) = start_provider(0).await;
    let owner = tenant();
    let file = secret();
    let mut github = github(&provider, &file);
    let ClientConfig::GitHub {
        client_secret_file, ..
    } = &mut github
    else {
        panic!("GitHub fixture");
    };
    *client_secret_file = "/not-mounted/not-read".into();
    assert!(matches!(
        resolve_connection_test(Uuid::now_v7(), owner, &github, &public(), &[33; 32]).await,
        Err(AuthError::Disabled)
    ));
    assert!(
        resolve_connection_test(
            Uuid::now_v7(),
            owner,
            &oidc(&provider, None),
            &Url::parse("https://crab.example/").unwrap(),
            &[33; 32]
        )
        .await
        .is_err()
    );
    assert_eq!(provider.metadata_requests.load(Ordering::SeqCst), 0);
    assert_eq!(provider.exchanges.load(Ordering::SeqCst), 0);
    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn platform_github_connection_testing_keeps_minimal_possession_scope_without_email() {
    let (provider, task) = start_provider(0).await;
    let file = secret();
    let selected = resolve_connection_test(
        Uuid::now_v7(),
        Owner::Platform,
        &github(&provider, &file),
        &public(),
        &[34; 32],
    )
    .await
    .unwrap();
    let (code, nonce, verifier) = authorize_test(&selected).await;
    let evidence = selected.finish(&code, &nonce, verifier).await.unwrap();
    assert!(matches!(
        evidence.capabilities,
        ProtocolCapabilities::GitHub
    ));
    assert_eq!(evidence.secret_version, selected.snapshot().secret_version);
    assert_eq!(provider.exchanges.load(Ordering::SeqCst), 1);
    task.abort();
    let _ = task.await;
}
