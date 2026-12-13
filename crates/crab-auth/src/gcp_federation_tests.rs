use super::*;

fn config(workload_identity_pool: &str) -> GcpWorkloadIdentityConfig {
    GcpWorkloadIdentityConfig {
        workload_identity_pool: workload_identity_pool.into(),
        service_account: "sa@project.iam.gserviceaccount.com".into(),
        issuer_url: "https://idp.example.com".into(),
        client_id: "test-client".into(),
        token_cache_path: tempfile::NamedTempFile::new()
            .unwrap()
            .path()
            .to_string_lossy()
            .into_owned(),
    }
}

#[test]
fn audience_from_pool_resource_name() {
    let pool =
        "projects/123456/locations/global/workloadIdentityPools/my-pool/providers/my-provider";
    let audience = derive_audience(pool);

    assert_eq!(
        audience,
        "//iam.googleapis.com/projects/123456/locations/global/workloadIdentityPools/my-pool/providers/my-provider"
    );
}

#[test]
fn audience_already_prefixed() {
    let pool = "//iam.googleapis.com/projects/123456/locations/global/workloadIdentityPools/my-pool/providers/my-provider";
    let audience = derive_audience(pool);

    assert_eq!(audience, pool);
}

#[test]
fn new_derives_audience_from_config() {
    let provider = GcpFederationProvider::new(config(
        "projects/123/locations/global/workloadIdentityPools/pool/providers/prov",
    ))
    .unwrap();

    assert_eq!(
        provider.audience,
        "//iam.googleapis.com/projects/123/locations/global/workloadIdentityPools/pool/providers/prov"
    );
}

#[test]
fn parse_sts_token_response() {
    let json = r#"{
            "access_token": "ya29.federated_token_abc",
            "token_type": "Bearer",
            "expires_in": 3600
        }"#;
    let resp: StsTokenResponse = serde_json::from_str(json).unwrap();

    assert_eq!(resp.access_token, "ya29.federated_token_abc");
    assert_eq!(resp.expires_in, 3600);
}

#[test]
fn parse_sts_token_response_missing_field() {
    let json = r#"{ "token_type": "Bearer" }"#;
    let result = serde_json::from_str::<StsTokenResponse>(json);

    assert!(result.is_err());
}

#[test]
fn parse_impersonate_response() {
    let json = r#"{
            "accessToken": "ya29.impersonated_token_xyz",
            "expireTime": "2026-04-24T18:00:00Z"
        }"#;
    let resp: ImpersonateResponse = serde_json::from_str(json).unwrap();

    assert_eq!(resp.access_token, "ya29.impersonated_token_xyz");
    assert_eq!(resp.expire_time, "2026-04-24T18:00:00Z");
}

#[test]
fn parse_impersonate_response_missing_field() {
    let json = r#"{ "accessToken": "ya29.abc" }"#;
    let result = serde_json::from_str::<ImpersonateResponse>(json);

    assert!(result.is_err());
}

#[test]
fn classify_gcp_error_401() {
    let body = r#"{"error":{"code":401,"message":"Token expired"}}"#;
    let err = classify_gcp_error(body, "STS token exchange");

    assert!(matches!(err, AuthError::CredentialsExpired(_)));
}

#[test]
fn classify_gcp_error_403() {
    let body = r#"{"error":{"code":403,"message":"Permission denied"}}"#;
    let err = classify_gcp_error(body, "service account impersonation");

    assert!(matches!(err, AuthError::GcpRejected(message) if message.contains("forbidden")));
}

#[test]
fn classify_gcp_error_unknown_code() {
    let body = r#"{"error":{"code":500,"message":"Internal error"}}"#;
    let err = classify_gcp_error(body, "STS token exchange");

    assert!(matches!(err, AuthError::GcpRejected(_)));
}

#[test]
fn classify_gcp_error_malformed_body() {
    let err = classify_gcp_error("not json", "STS token exchange");

    assert!(matches!(err, AuthError::GcpRejected(message) if message.contains("not json")));
}

#[test]
fn parse_rfc3339_valid() {
    let ts = parse_rfc3339("2026-04-24T18:00:00Z").unwrap();
    let epoch_secs = ts.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();

    assert_eq!(epoch_secs, 1777053600);
}

#[test]
fn parse_rfc3339_with_whitespace() {
    let ts = parse_rfc3339("  2026-04-24T18:00:00Z  ").unwrap();
    let epoch_secs = ts.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();

    assert_eq!(epoch_secs, 1777053600);
}

#[test]
fn parse_rfc3339_invalid() {
    assert!(parse_rfc3339("not-a-date").is_none());
    assert!(parse_rfc3339("2026-04-24").is_none());
    assert!(parse_rfc3339("").is_none());
}

#[test]
fn is_cached_valid_returns_false_for_none() {
    assert!(!GcpFederationProvider::is_cached_valid(None));
}

#[test]
fn is_cached_valid_returns_false_for_expired() {
    let cached = Some(CachedGcpCreds {
        creds: CloudCredentials::Gcp {
            access_token: "ya29.test".into(),
            expires_at: SystemTime::now() - Duration::from_secs(60),
        },
        expires_at: SystemTime::now() - Duration::from_secs(60),
    });

    assert!(!GcpFederationProvider::is_cached_valid(cached.as_ref()));
}

#[test]
fn is_cached_valid_returns_false_within_refresh_window() {
    let cached = Some(CachedGcpCreds {
        creds: CloudCredentials::Gcp {
            access_token: "ya29.test".into(),
            expires_at: SystemTime::now() + Duration::from_secs(240),
        },
        expires_at: SystemTime::now() + Duration::from_secs(240),
    });

    assert!(!GcpFederationProvider::is_cached_valid(cached.as_ref()));
}

#[test]
fn is_cached_valid_returns_true_outside_refresh_window() {
    let cached = Some(CachedGcpCreds {
        creds: CloudCredentials::Gcp {
            access_token: "ya29.test".into(),
            expires_at: SystemTime::now() + Duration::from_secs(1800),
        },
        expires_at: SystemTime::now() + Duration::from_secs(1800),
    });

    assert!(GcpFederationProvider::is_cached_valid(cached.as_ref()));
}
