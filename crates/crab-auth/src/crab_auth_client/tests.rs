use super::*;

fn config() -> CrabAuthClientConfig {
    CrabAuthClientConfig {
        endpoint: "https://auth.example.com/v1/credentials".into(),
        issuer_url: "https://idp.example.com".into(),
        client_id: "test-client".into(),
        token_cache_path: tempfile::NamedTempFile::new()
            .unwrap()
            .path()
            .to_string_lossy()
            .into_owned(),
        client_version: "test-version".into(),
    }
}

#[test]
fn parse_iso8601_valid() {
    let ts = parse_iso8601("2026-04-24T18:00:00Z").unwrap();
    let epoch_secs = ts.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    assert_eq!(epoch_secs, 1777053600);
    assert_eq!(
        parse_iso8601("2026-04-24T11:00:00.125-07:00"),
        ts.checked_add(Duration::from_millis(125)),
    );
}

#[test]
fn parse_iso8601_invalid() {
    assert!(parse_iso8601("not-a-date").is_none());
    assert!(parse_iso8601("2026-04-24").is_none());
    assert!(parse_iso8601("").is_none());
    assert!(parse_iso8601("2026-04-99T18:00:00Z").is_none());
}

#[test]
fn is_cached_valid_returns_false_for_none() {
    assert!(!CrabAuthProvider::is_cached_valid(None));
}

#[test]
fn is_cached_valid_returns_false_within_refresh_window() {
    let cached = Some(CachedCrabAuthCreds {
        bucket: "bucket".into(),
        source_prefix: "repo".into(),
        operation: "fetch".into(),
        creds: CloudCredentials::Gcp {
            access_token: "ya29.test".into(),
            expires_at: SystemTime::now() + Duration::from_secs(240),
        },
        expires_at: SystemTime::now() + Duration::from_secs(240),
        storage_scope: None,
        cdn: None,
        captured_at: SystemTime::now(),
    });
    assert!(!CrabAuthProvider::is_cached_valid(cached.as_ref()));
}

#[test]
fn is_cached_valid_returns_true_outside_refresh_window() {
    let cached = Some(CachedCrabAuthCreds {
        bucket: "bucket".into(),
        source_prefix: "repo".into(),
        operation: "fetch".into(),
        creds: CloudCredentials::Gcp {
            access_token: "ya29.test".into(),
            expires_at: SystemTime::now() + Duration::from_secs(1800),
        },
        expires_at: SystemTime::now() + Duration::from_secs(1800),
        storage_scope: None,
        cdn: None,
        captured_at: SystemTime::now(),
    });
    assert!(CrabAuthProvider::is_cached_valid(cached.as_ref()));
}

#[test]
fn credentials_cache_accepts_a_fresh_short_lived_viewer() {
    let now = SystemTime::now();
    let expires_at = now + Duration::from_secs(1800);
    let viewer_expiry = (now + Duration::from_secs(14))
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let cdn = serde_json::from_value(serde_json::json!({
        "provider": "cloud_cdn",
        "origin": "gs://bucket",
        "base_url": "https://downloads.example.com",
        "repo_prefix": "repo",
        "global_prefix": null,
        "expires_at": viewer_expiry,
        "grants": [{"prefix": "repo/v2/history/", "credential": "fixture"}],
    }))
    .unwrap();
    let mut cached = CachedCrabAuthCreds {
        bucket: "bucket".into(),
        source_prefix: "repo".into(),
        operation: "fetch".into(),
        creds: CloudCredentials::Gcp {
            access_token: "fixture".into(),
            expires_at,
        },
        expires_at,
        storage_scope: None,
        cdn: Some(cdn),
        captured_at: now,
    };
    assert!(CrabAuthProvider::is_cached_valid(Some(&cached)));
    cached.captured_at = now - Duration::from_secs(16);
    assert!(!CrabAuthProvider::is_cached_valid(Some(&cached)));
}

#[test]
fn cached_credentials_match_only_same_repo_operation_and_unscoped_view() {
    let cached = CachedCrabAuthCreds {
        bucket: "bucket".into(),
        source_prefix: "repo".into(),
        operation: "fetch".into(),
        creds: CloudCredentials::Gcp {
            access_token: "ya29.test".into(),
            expires_at: SystemTime::now() + Duration::from_secs(1800),
        },
        expires_at: SystemTime::now() + Duration::from_secs(1800),
        storage_scope: None,
        cdn: None,
        captured_at: SystemTime::now(),
    };

    assert!(CrabAuthProvider::cached_matches(
        &cached, "bucket", "repo", " Fetch "
    ));
    assert!(!CrabAuthProvider::cached_matches(
        &cached,
        "other-bucket",
        "repo",
        "fetch"
    ));
    assert!(!CrabAuthProvider::cached_matches(
        &cached, "bucket", "other", "fetch"
    ));
    assert!(!CrabAuthProvider::cached_matches(
        &cached, "bucket", "repo", "clone"
    ));
}

#[test]
fn cached_credentials_do_not_reuse_path_scoped_view_credentials() {
    let scope_hash = "b".repeat(64);
    let cached = CachedCrabAuthCreds {
        bucket: "bucket".into(),
        source_prefix: "repo".into(),
        operation: "fetch".into(),
        creds: CloudCredentials::Gcp {
            access_token: "ya29.test".into(),
            expires_at: SystemTime::now() + Duration::from_secs(1800),
        },
        expires_at: SystemTime::now() + Duration::from_secs(1800),
        storage_scope: Some(StorageScope {
            repo_prefix: format!("repo/acl-views/v1/{scope_hash}/7-deadbeef"),
            global_prefix: format!("repo/acl-views/v1/{scope_hash}/7-deadbeef/.crab"),
            source_repo: "repo".to_owned(),
            scope_hash,
        }),
        cdn: None,
        captured_at: SystemTime::now(),
    };

    assert!(!CrabAuthProvider::cached_matches(
        &cached, "bucket", "repo", "fetch"
    ));
}

#[test]
fn create_crab_auth_provider_preserves_endpoint_and_caller_version() {
    let provider = create_crab_auth_provider(config()).unwrap();

    assert_eq!(provider.endpoint, "https://auth.example.com/v1/credentials");
    assert_eq!(provider.client_version, "test-version");
}

#[tokio::test]
async fn negotiated_credential_errors_bound_and_redact_issuer_responses() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let invalid = br#"{"provider": ["fixture-secret"]}"#.to_vec();
    let denied = b"fixture-secret expired".to_vec();
    let oversized = vec![b' '; MAX_NEGOTIATED_CREDENTIAL_BYTES + 1];
    for (viewer_grants, status, body, expected, refresh) in [
        (
            true,
            "200 OK",
            invalid,
            "invalid negotiated credential response",
            false,
        ),
        (
            true,
            "401 Unauthorized",
            denied.clone(),
            "credential response omitted",
            true,
        ),
        (
            false,
            "403 Forbidden",
            denied,
            "credential response omitted",
            false,
        ),
        (true, "200 OK", oversized, "exceeds its byte limit", false),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1/credentials", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
            }
            assert_eq!(
                request
                    .to_ascii_lowercase()
                    .contains("x-crab-cdn-grant-version: 1\r\n"),
                viewer_grants
            );
            let header = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
        });
        let mut provider = create_crab_auth_provider(config())
            .unwrap()
            .with_viewer_grants(viewer_grants);
        provider.endpoint = endpoint;
        provider.http = reqwest::Client::builder().no_proxy().build().unwrap();
        let error = provider
            .call_endpoint(
                "fixture-token",
                "crab://bucket/repo",
                "fetch",
                true,
                viewer_grants
                    .then_some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
                None,
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains(expected));
        assert!(!format!("{error:?}").contains("fixture-secret"));
        assert_eq!(should_refresh_after_auth_error(&error), refresh);
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn resolve_rejects_push_without_calling_legacy_credentials_endpoint() {
    let provider = create_crab_auth_provider(config()).unwrap();

    let err = provider
        .resolve("bucket", "repo", " Push ")
        .await
        .expect_err("push must not use /v1/credentials");

    assert!(matches!(err, AuthError::InvalidCrabAuthRequest(_)));
    assert!(
        err.to_string().contains("/v1/push/prepare")
            && err.to_string().contains("/v1/push/finalize"),
        "error must point clients to the protected push flow: {err}"
    );
}

#[test]
fn crab_auth_policy_denial_does_not_trigger_token_refresh() {
    let error = AuthError::CrabAuthRejected {
        operation: "/v1/push/finalize",
        endpoint: "https://auth.example.com/v1/push/finalize".into(),
        status: 403,
        body: r#"{"detail":{"error":"forbidden","message":"explicitly denied"}}"#.into(),
    };

    assert!(!should_refresh_after_auth_error(&error));
}

#[test]
fn crab_auth_unauthorized_still_triggers_token_refresh() {
    let error = AuthError::CrabAuthRejected {
        operation: "/v1/push/finalize",
        endpoint: "https://auth.example.com/v1/push/finalize".into(),
        status: 401,
        body: r#"{"detail":{"error":"invalid_token"}}"#.into(),
    };

    assert!(should_refresh_after_auth_error(&error));
}
