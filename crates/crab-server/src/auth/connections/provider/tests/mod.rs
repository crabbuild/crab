use super::*;
use crate::tests::http::{Provider, start_provider};
use std::sync::{Arc, atomic::Ordering};

fn oidc(provider: &Provider, secret: Option<&tempfile::NamedTempFile>) -> ClientConfig {
    ClientConfig::Oidc {
        issuer: provider.issuer.clone(),
        client_id: "crab-browser".into(),
        client_secret_file: secret.map(|file| file.path().into()),
    }
}
fn github(provider: &Provider, secret: &tempfile::NamedTempFile) -> ClientConfig {
    ClientConfig::GitHub {
        issuer: provider.issuer.clone(),
        client_id: "crab-browser".into(),
        client_secret_file: secret.path().into(),
        endpoints: crate::GitHubConfig {
            authorize_url: format!("{}/github/authorize", provider.issuer),
            token_url: format!("{}/github/token", provider.issuer),
            api_url: format!("{}/github/", provider.issuer),
        },
    }
}
fn secret() -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), b"fixture-only-secret\r\n").unwrap();
    file
}
fn public() -> Url {
    Url::parse("http://127.0.0.1:9000/").unwrap()
}

async fn authorize(provider: &ResolvedProvider) -> (String, Nonce, PkceCodeVerifier) {
    let state = CsrfToken::new_random();
    let nonce = Nonce::new_random();
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let url = provider
        .begin(
            &state,
            &nonce,
            &challenge,
            BeginOptions {
                notification_email: true,
                sign_up: false,
            },
        )
        .unwrap();
    assert!(
        url.query_pairs()
            .any(|(name, value)| name == "code_challenge_method" && value == "S256")
    );
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let response = http.get(url).send().await.unwrap();
    assert!(response.status().is_redirection());
    let callback = Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
    assert_eq!(
        callback.path(),
        format!(
            "/auth/connections/{}/callback",
            provider.snapshot.connection
        )
    );
    let fields = callback
        .query_pairs()
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(fields["state"], state.secret().as_str());
    assert!(
        callback
            .query_pairs()
            .filter(|(name, _)| name == "iss")
            .count()
            <= 1
    );
    provider
        .snapshot
        .validate_authorization_response(fields.get("iss").map(|value| value.as_ref()))
        .unwrap();
    (fields["code"].to_string(), nonce, verifier)
}

#[tokio::test]
async fn oidc_round_trip_earns_endpoint_secret_and_signed_assurance_bound_evidence_and_accepts_same_endpoint_key_rotation()
 {
    let (provider, task) = start_provider(0).await;
    provider.confidential.store(true, Ordering::SeqCst);
    provider.claims.lock().await.extend(serde_json::from_value::<serde_json::Map<String,serde_json::Value>>(serde_json::json!({"acr":"urn:example:assurance:2","amr":["pwd","otp"],"auth_time":crate::auth::now_epoch().unwrap(),"groups":["Engineering"]})).unwrap());
    let file = secret();
    let connection = Uuid::now_v7();
    let key = [7; 32];
    let resolved = resolve_candidate(
        connection,
        Owner::Platform,
        &oidc(&provider, Some(&file)),
        &public(),
        &key,
    )
    .await
    .unwrap();
    let snapshot = resolved.snapshot().clone();
    snapshot.validate().unwrap();
    let (code, nonce, verifier) = authorize(&resolved).await;
    provider.rotated.store(true, Ordering::SeqCst);
    let resumed = resume_test(&snapshot, &public(), &key).await.unwrap();
    let mut verified = resumed.finish(&code, &nonce, verifier, true).await.unwrap();
    assert_eq!(verified.identity.subject, "alice-id");
    assert_eq!(verified.groups, ["Engineering"]);
    assert_eq!(verified.acr.as_deref(), Some("urn:example:assurance:2"));
    assert_eq!(verified.amr, ["pwd", "otp"]);
    assert!(verified.auth_time.is_some());
    let evidence = resumed.test_evidence(&verified).unwrap();
    assert_eq!(evidence.callback, snapshot.callback);
    assert_eq!(evidence.secret_version, snapshot.secret_version);
    assert_eq!(evidence.endpoints, snapshot.endpoints);
    assert!(evidence.secret_version.is_some());
    assert!(
        !serde_json::to_string(&evidence)
            .unwrap()
            .contains("fixture-only-secret")
    );
    verified.groups.push("Forged administrator".into());
    assert!(resumed.test_evidence(&verified).is_err());
    task.abort();
}

#[tokio::test]
async fn wrong_oidc_nonce_and_changed_mounted_secret_cannot_earn_a_test_receipt_or_exchange_under_an_old_capture()
 {
    let (provider, task) = start_provider(0).await;
    let file = secret();
    provider.confidential.store(true, Ordering::SeqCst);
    let resolved = resolve_candidate(
        Uuid::now_v7(),
        Owner::Platform,
        &oidc(&provider, Some(&file)),
        &public(),
        &[8; 32],
    )
    .await
    .unwrap();
    let (code, _, verifier) = authorize(&resolved).await;
    assert!(
        resolved
            .finish(&code, &Nonce::new_random(), verifier, false)
            .await
            .is_err()
    );
    let exchanges = provider.exchanges.load(Ordering::SeqCst);
    let (code, nonce, verifier) = authorize(&resolved).await;
    std::fs::write(file.path(), b"rotated-after-begin").unwrap();
    assert!(
        resolved
            .finish(&code, &nonce, verifier, false)
            .await
            .is_err()
    );
    assert_eq!(provider.exchanges.load(Ordering::SeqCst), exchanges);
    assert!(
        resume_test(resolved.snapshot(), &public(), &[8; 32])
            .await
            .is_err()
    );
    task.abort();
}

#[tokio::test]
async fn changed_discovered_endpoints_or_capabilities_are_refused_before_untested_key_or_token_requests()
 {
    let (provider, task) = start_provider(0).await;
    let resolved = resolve_candidate(
        Uuid::now_v7(),
        Owner::Platform,
        &oidc(&provider, None),
        &public(),
        &[9; 32],
    )
    .await
    .unwrap();
    let untested = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = untested.clone();
    let trap = axum::Router::new().route(
        "/jwks",
        axum::routing::get(move || {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                axum::Json(serde_json::json!({"keys":[]}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_url = format!("http://{}/jwks", listener.local_addr().unwrap());
    let trap_task = tokio::spawn(async move {
        axum::serve(listener, trap).await.unwrap();
    });
    provider
        .metadata
        .lock()
        .await
        .insert("jwks_uri".into(), serde_json::json!(trap_url));
    assert!(
        resume_test(resolved.snapshot(), &public(), &[9; 32])
            .await
            .is_err()
    );
    assert_eq!(untested.load(Ordering::SeqCst), 0);
    provider.metadata.lock().await.clear();
    trap_task.abort();
    for (field, value) in [
        (
            "jwks_uri",
            serde_json::json!(format!("{}/not-tested-jwks", provider.issuer)),
        ),
        (
            "token_endpoint",
            serde_json::json!(format!("{}/not-tested-token", provider.issuer)),
        ),
        (
            "authorization_endpoint",
            serde_json::json!(format!("{}/not-tested-authorize", provider.issuer)),
        ),
        ("scopes_supported", serde_json::json!(["openid", "groups"])),
        (
            "authorization_response_iss_parameter_supported",
            serde_json::json!(true),
        ),
        ("issuer", serde_json::json!("https://different.example")),
    ] {
        provider.metadata.lock().await.insert(field.into(), value);
        assert!(
            resume_test(resolved.snapshot(), &public(), &[9; 32])
                .await
                .is_err(),
            "{field}"
        );
        provider.metadata.lock().await.clear();
    }
    assert_eq!(provider.exchanges.load(Ordering::SeqCst), 0);
    task.abort();
}

#[tokio::test]
async fn github_round_trip_requires_the_mounted_client_secret_and_pkce_before_immutable_numeric_identity_evidence()
 {
    let (provider, task) = start_provider(0).await;
    provider.confidential.store(true, Ordering::SeqCst);
    let file = secret();
    let resolved = resolve_candidate(
        Uuid::now_v7(),
        Owner::Platform,
        &github(&provider, &file),
        &public(),
        &[10; 32],
    )
    .await
    .unwrap();
    let (code, nonce, verifier) = authorize(&resolved).await;
    let verified = resolved
        .finish(&code, &nonce, verifier, true)
        .await
        .unwrap();
    assert_eq!(verified.identity.subject, "4242");
    assert_eq!(verified.identity.name, "Octo Cat");
    assert!(verified.groups.is_empty());
    assert_eq!(
        verified.verified_email.as_deref(),
        Some("primary@example.test")
    );
    assert_eq!(verified.auth_time, None);
    assert_eq!(verified.acr, None);
    assert!(verified.amr.is_empty());
    let evidence = resolved.test_evidence(&verified).unwrap();
    assert_eq!(evidence.capabilities, ProtocolCapabilities::GitHub);
    let mut wrong_origin = resolved.snapshot().clone();
    wrong_origin.connection = Uuid::now_v7();
    assert!(wrong_origin.validate().is_err());
    let file = secret();
    std::fs::write(file.path(), b"wrong-client-secret").unwrap();
    let wrong = resolve_candidate(
        Uuid::now_v7(),
        Owner::Platform,
        &github(&provider, &file),
        &public(),
        &[10; 32],
    )
    .await
    .unwrap();
    let (code, nonce, verifier) = authorize(&wrong).await;
    assert!(wrong.finish(&code, &nonce, verifier, false).await.is_err());
    task.abort();
}

#[tokio::test]
async fn tenant_snapshots_are_unavailable_and_platform_private_https_syntax_keeps_its_existing_trust_boundary()
 {
    let client = ClientConfig::Oidc {
        issuer: "https://10.23.0.4/oidc".into(),
        client_id: "enterprise-client".into(),
        client_secret_file: Some("/not-mounted/enterprise-secret".into()),
    };
    assert!(validate_client_urls(&client, false).is_ok());
    assert!(matches!(
        resolve_candidate(
            Uuid::now_v7(),
            Owner::Tenant {
                tenant: Uuid::now_v7()
            },
            &client,
            &public(),
            &[11; 32]
        )
        .await,
        Err(AuthError::Disabled)
    ));
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), vec![b'x'; 64 * 1024 + 1]).unwrap();
    let client = ClientConfig::Oidc {
        issuer: "http://127.0.0.1:1".into(),
        client_id: "client".into(),
        client_secret_file: Some(file.path().into()),
    };
    assert!(
        resolve_candidate(
            Uuid::now_v7(),
            Owner::Platform,
            &client,
            &public(),
            &[11; 32]
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn provider_transport_never_follows_redirects_and_rejects_oversized_bodies() {
    use axum::{Router, response::Redirect, routing::get};
    use std::sync::atomic::AtomicUsize;
    let hits = Arc::new(AtomicUsize::new(0));
    let target_hits = hits.clone();
    let app = Router::new()
        .route(
            "/redirect",
            get(|| async { Redirect::temporary("/target") }),
        )
        .route(
            "/target",
            get(move || {
                let hits = target_hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    "unexpected"
                }
            }),
        )
        .route("/large", get(|| async { vec![b'x'; 1024 * 1024 + 1] }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let network = network::Network::new(true, None, &[12; 32]);
    let response = network
        .call(
            axum::http::Request::builder()
                .uri(format!("{origin}/redirect"))
                .body(Vec::new())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(response.status().is_redirection());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(
        network
            .call(
                axum::http::Request::builder()
                    .uri(format!("{origin}/large"))
                    .body(Vec::new())
                    .unwrap()
            )
            .await
            .is_err()
    );
    task.abort();
}

#[tokio::test]
async fn logout_public_key_verification_survives_unavailable_or_rotated_oauth_secrets_and_preserves_raw_key_operations()
 {
    let (provider, task) = start_provider(0).await;
    provider.confidential.store(true, Ordering::SeqCst);
    let file = secret();
    let connection = Uuid::now_v7();
    let key = [13; 32];
    let resolved = resolve_candidate(
        connection,
        Owner::Platform,
        &oidc(&provider, Some(&file)),
        &public(),
        &key,
    )
    .await
    .unwrap();
    let (code, nonce, verifier) = authorize(&resolved).await;
    let verified = resolved
        .finish(&code, &nonce, verifier, false)
        .await
        .unwrap();
    let runtime = RuntimeSnapshot {
        connection,
        owner: Owner::Platform,
        generation: 1,
        draft_version: 1,
        test: Uuid::now_v7(),
        evidence: resolved.test_evidence(&verified).unwrap(),
    };
    provider.metadata.lock().await.insert(
        "id_token_signing_alg_values_supported".into(),
        serde_json::json!(["EdDSA", "none"]),
    );
    *provider.mode.lock().await = "wrong-logout-key-operation".into();
    std::fs::write(file.path(), b"rotated-oauth-client-secret").unwrap();
    assert!(resolve_runtime(&runtime, &public(), &key).await.is_err());
    let verification = logout_verification(&runtime, &public()).await.unwrap();
    assert_eq!(verification.algorithms, [jsonwebtoken::Algorithm::EdDSA]);
    assert!(
        verification.keys.keys[0]
            .common
            .key_operations
            .as_ref()
            .unwrap()
            .contains(&jsonwebtoken::jwk::KeyOperations::Encrypt)
    );
    std::fs::remove_file(file.path()).unwrap();
    assert!(resolve_runtime(&runtime, &public(), &key).await.is_err());
    assert!(logout_verification(&runtime, &public()).await.is_ok());
    task.abort();
}

#[tokio::test]
async fn advertised_response_issuer_is_required_and_any_present_issuer_must_match_exactly_before_exchange()
 {
    let (provider, task) = start_provider(0).await;
    let legacy = resolve_candidate(
        Uuid::now_v7(),
        Owner::Platform,
        &oidc(&provider, None),
        &public(),
        &[14; 32],
    )
    .await
    .unwrap();
    assert!(
        legacy
            .snapshot()
            .validate_authorization_response(None)
            .is_ok()
    );
    assert!(
        legacy
            .snapshot()
            .validate_authorization_response(Some(&provider.issuer))
            .is_ok()
    );
    assert!(
        legacy
            .snapshot()
            .validate_authorization_response(Some("https://wrong.example"))
            .is_err()
    );
    provider.metadata.lock().await.insert(
        "authorization_response_iss_parameter_supported".into(),
        serde_json::json!(true),
    );
    let strict = resolve_candidate(
        Uuid::now_v7(),
        Owner::Platform,
        &oidc(&provider, None),
        &public(),
        &[14; 32],
    )
    .await
    .unwrap();
    assert!(
        strict
            .snapshot()
            .validate_authorization_response(None)
            .is_err()
    );
    assert!(
        strict
            .snapshot()
            .validate_authorization_response(Some(&format!("{}/", provider.issuer)))
            .is_err()
    );
    assert_eq!(provider.exchanges.load(Ordering::SeqCst), 0);
    let (code, nonce, verifier) = authorize(&strict).await;
    let identity = strict.finish(&code, &nonce, verifier, false).await.unwrap();
    assert!(
        strict
            .test_evidence(&identity)
            .unwrap()
            .capabilities
            .authorization_response_iss_parameter_supported()
    );
    task.abort();
}

#[tokio::test]
async fn oidc_token_authentication_is_negotiated_and_earned_from_the_actual_exchange() {
    use crate::auth::connections::OidcTokenAuth;
    use serde_json::json;
    for (confidential, methods, expected, observed) in [
        (true, None, OidcTokenAuth::Basic, "client_secret_basic"),
        (
            true,
            Some(json!(["client_secret_basic"])),
            OidcTokenAuth::Basic,
            "client_secret_basic",
        ),
        (
            true,
            Some(json!(["client_secret_post"])),
            OidcTokenAuth::Post,
            "client_secret_post",
        ),
        (
            true,
            Some(json!(["client_secret_post", "client_secret_basic"])),
            OidcTokenAuth::Basic,
            "client_secret_basic",
        ),
        (false, None, OidcTokenAuth::None, "none"),
        (false, Some(json!(["none"])), OidcTokenAuth::None, "none"),
    ] {
        let (provider, task) = start_provider(0).await;
        provider.confidential.store(confidential, Ordering::SeqCst);
        if let Some(methods) = methods {
            provider
                .metadata
                .lock()
                .await
                .insert("token_endpoint_auth_methods_supported".into(), methods);
        }
        let file = confidential.then(secret);
        let mut client = oidc(&provider, file.as_ref());
        let ClientConfig::Oidc { client_id, .. } = &mut client else {
            unreachable!()
        };
        *client_id = "crab client:ü".into();
        let resolved = resolve_candidate(
            Uuid::now_v7(),
            Owner::Platform,
            &client,
            &public(),
            &[21; 32],
        )
        .await
        .unwrap();
        let snapshot = resolved.snapshot().clone();
        assert!(
            matches!(snapshot.capabilities,ProtocolCapabilities::Oidc{token_auth,..} if token_auth==expected)
        );
        let (code, nonce, verifier) = authorize(&resolved).await;
        let resumed = resume_test(&snapshot, &public(), &[21; 32]).await.unwrap();
        let verified = resumed
            .finish(&code, &nonce, verifier, false)
            .await
            .unwrap();
        let evidence = resumed.test_evidence(&verified).unwrap();
        assert_eq!(evidence.capabilities, snapshot.capabilities);
        assert!(evidence.validate(snapshot.connection).is_ok());
        assert_eq!(provider.token_auth.lock().await.as_slice(), [observed]);
        assert_eq!(provider.exchanges.load(Ordering::SeqCst), 1);
        task.abort();
    }
}

#[tokio::test]
async fn a_changed_selected_oidc_token_method_refuses_the_captured_snapshot_before_exchange() {
    use serde_json::json;
    let (provider, task) = start_provider(0).await;
    provider.confidential.store(true, Ordering::SeqCst);
    let file = secret();
    provider.metadata.lock().await.insert(
        "token_endpoint_auth_methods_supported".into(),
        json!(["client_secret_basic"]),
    );
    let resolved = resolve_candidate(
        Uuid::now_v7(),
        Owner::Platform,
        &oidc(&provider, Some(&file)),
        &public(),
        &[22; 32],
    )
    .await
    .unwrap();
    let (code, nonce, verifier) = authorize(&resolved).await;
    provider.metadata.lock().await.insert(
        "token_endpoint_auth_methods_supported".into(),
        json!(["client_secret_post"]),
    );
    assert!(matches!(
        resume_test(resolved.snapshot(), &public(), &[22; 32]).await,
        Err(AuthError::Invalid)
    ));
    assert_eq!(provider.exchanges.load(Ordering::SeqCst), 0);
    assert!(provider.token_auth.lock().await.is_empty());
    // Only a fresh, explicitly tested snapshot may select the new method.
    // Restoring the exact approved method leaves the original code untouched.
    provider.metadata.lock().await.insert(
        "token_endpoint_auth_methods_supported".into(),
        json!(["client_secret_basic"]),
    );
    let resumed = resume_test(resolved.snapshot(), &public(), &[22; 32])
        .await
        .unwrap();
    resumed
        .finish(&code, &nonce, verifier, false)
        .await
        .unwrap();
    assert_eq!(
        provider.token_auth.lock().await.as_slice(),
        ["client_secret_basic"]
    );
    task.abort();
}

#[tokio::test]
async fn unsupported_confidential_oidc_token_methods_cannot_begin_a_credential_exchange() {
    use serde_json::json;
    for methods in [
        json!(["private_key_jwt"]),
        json!(["client_secret_jwt"]),
        json!(["none"]),
        json!([]),
    ] {
        let (provider, task) = start_provider(0).await;
        provider.confidential.store(true, Ordering::SeqCst);
        provider
            .metadata
            .lock()
            .await
            .insert("token_endpoint_auth_methods_supported".into(), methods);
        let file = secret();
        assert!(matches!(
            resolve_candidate(
                Uuid::now_v7(),
                Owner::Platform,
                &oidc(&provider, Some(&file)),
                &public(),
                &[23; 32]
            )
            .await,
            Err(AuthError::Invalid)
        ));
        assert_eq!(provider.exchanges.load(Ordering::SeqCst), 0);
        assert!(provider.token_auth.lock().await.is_empty());
        task.abort();
    }
}

mod tenant;

mod sso;
