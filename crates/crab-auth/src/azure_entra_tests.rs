use super::*;

fn config() -> AzureEntraConfig {
    AzureEntraConfig {
        tenant_id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
        auth_endpoint: None,
        storage_account: None,
        issuer_url: "https://login.microsoftonline.com/tenant/v2.0".into(),
        client_id: "test-client".into(),
        token_cache_path: tempfile::NamedTempFile::new()
            .unwrap()
            .path()
            .to_string_lossy()
            .into_owned(),
    }
}

#[test]
fn parse_crab_auth_response_sas_token() {
    let json = r#"{
            "token_type": "sas",
            "storage_account": "acct",
            "sas_token": "sv=2024-11-04&ss=b&srt=sco&sp=rl&se=2026-04-24T18:00:00Z",
            "expires_at": "2026-04-24T18:00:00Z"
        }"#;
    let (token, expires_at, account) = parse_crab_auth_response(json).unwrap();

    assert_eq!(account, "acct");
    assert!(matches!(token, AzureToken::Sas(ref s) if s.starts_with("sv=")));
    assert_eq!(
        expires_at
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
        1777053600
    );
}

#[test]
fn parse_crab_auth_response_bearer_token() {
    let json = r#"{
            "token_type": "bearer",
            "storage_account": "acct",
            "bearer_token": "eyJhbGciOiJSUzI1NiIs.test.token",
            "expires_at": "2026-04-24T18:00:00Z"
        }"#;
    let (token, _, account) = parse_crab_auth_response(json).unwrap();

    assert_eq!(account, "acct");
    assert!(matches!(token, AzureToken::Bearer(ref s) if s.contains("test.token")));
}

#[test]
fn parse_crab_auth_response_sas_takes_precedence() {
    let json = r#"{
            "storage_account": "acct",
            "sas_token": "sv=2024&ss=b",
            "bearer_token": "eyJ.test",
            "expires_at": "2026-04-24T18:00:00Z"
        }"#;
    let (token, _, _) = parse_crab_auth_response(json).unwrap();

    assert!(matches!(token, AzureToken::Sas(_)));
}

#[test]
fn parse_crab_auth_response_missing_both_tokens() {
    let json = r#"{"expires_at": "2026-04-24T18:00:00Z"}"#;
    let err = parse_crab_auth_response(json).unwrap_err();

    assert!(matches!(err, AuthError::InvalidCredentialResponse(_)));
}

#[test]
fn parse_crab_auth_response_empty_tokens() {
    let json = r#"{"storage_account": "acct", "sas_token": "", "bearer_token": ""}"#;
    let err = parse_crab_auth_response(json).unwrap_err();

    assert!(matches!(err, AuthError::InvalidCredentialResponse(_)));
}

#[test]
fn parse_crab_auth_response_malformed_json() {
    let err = parse_crab_auth_response("not json").unwrap_err();

    assert!(matches!(err, AuthError::ParseAzureResponse { .. }));
}

#[test]
fn parse_crab_auth_response_missing_expires_defaults_to_1h() {
    let json = r#"{"storage_account": "acct", "sas_token": "sv=2024&ss=b"}"#;
    let (token, expires_at, account) = parse_crab_auth_response(json).unwrap();

    assert_eq!(account, "acct");
    assert!(matches!(token, AzureToken::Sas(_)));
    let remaining = expires_at
        .duration_since(SystemTime::now())
        .unwrap_or_default();
    assert!(remaining > Duration::from_secs(3500));
    assert!(remaining < Duration::from_secs(3700));
}

#[test]
fn parse_crab_auth_response_requires_storage_account() {
    let json = r#"{"sas_token": "sv=2024&ss=b"}"#;
    let err = parse_crab_auth_response(json).unwrap_err();

    assert!(matches!(err, AuthError::InvalidCredentialResponse(_)));
}

#[test]
fn classify_azure_error_invalid_grant() {
    let body = r#"{"error":"invalid_grant","message":"Token expired"}"#;
    let err = classify_azure_error(body, "Crab Auth");

    assert!(matches!(err, AuthError::CredentialsExpired(_)));
}

#[test]
fn classify_azure_error_access_denied() {
    let body = r#"{"error":"access_denied","message":"Not authorized"}"#;
    let err = classify_azure_error(body, "Crab Auth");

    assert!(matches!(err, AuthError::AzureRejected(message) if message.contains("forbidden")));
}

#[test]
fn classify_azure_error_unauthorized_client() {
    let body = r#"{"error":"unauthorized_client","error_description":"Client not allowed"}"#;
    let err = classify_azure_error(body, "Crab Auth");

    assert!(matches!(err, AuthError::AzureRejected(message) if message.contains("forbidden")));
}

#[test]
fn classify_azure_error_unknown() {
    let body = r#"{"error":"server_error","message":"Internal error"}"#;
    let err = classify_azure_error(body, "Crab Auth");

    assert!(matches!(err, AuthError::AzureRejected(_)));
}

#[test]
fn classify_azure_error_malformed_body() {
    let err = classify_azure_error("not json", "Crab Auth");

    assert!(matches!(err, AuthError::AzureRejected(message) if message.contains("not json")));
}

#[test]
fn parse_iso8601_valid() {
    let ts = parse_iso8601("2026-04-24T18:00:00Z").unwrap();
    let epoch_secs = ts.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();

    assert_eq!(epoch_secs, 1777053600);
}

#[test]
fn parse_iso8601_with_whitespace() {
    let ts = parse_iso8601("  2026-04-24T18:00:00Z  ").unwrap();
    let epoch_secs = ts.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();

    assert_eq!(epoch_secs, 1777053600);
}

#[test]
fn parse_iso8601_invalid() {
    assert!(parse_iso8601("not-a-date").is_none());
    assert!(parse_iso8601("2026-04-24").is_none());
    assert!(parse_iso8601("").is_none());
}

#[test]
fn is_cached_valid_returns_false_for_none() {
    assert!(!AzureEntraProvider::is_cached_valid(None));
}

#[test]
fn is_cached_valid_returns_false_for_expired() {
    let cached = Some(CachedAzureCreds {
        creds: CloudCredentials::Azure {
            account: "acct".into(),
            token: AzureToken::Bearer("test".into()),
            expires_at: SystemTime::now() - Duration::from_secs(60),
        },
        expires_at: SystemTime::now() - Duration::from_secs(60),
    });

    assert!(!AzureEntraProvider::is_cached_valid(cached.as_ref()));
}

#[test]
fn is_cached_valid_returns_false_within_refresh_window() {
    let cached = Some(CachedAzureCreds {
        creds: CloudCredentials::Azure {
            account: "acct".into(),
            token: AzureToken::Bearer("test".into()),
            expires_at: SystemTime::now() + Duration::from_secs(240),
        },
        expires_at: SystemTime::now() + Duration::from_secs(240),
    });

    assert!(!AzureEntraProvider::is_cached_valid(cached.as_ref()));
}

#[test]
fn is_cached_valid_returns_true_outside_refresh_window() {
    let cached = Some(CachedAzureCreds {
        creds: CloudCredentials::Azure {
            account: "acct".into(),
            token: AzureToken::Bearer("test".into()),
            expires_at: SystemTime::now() + Duration::from_secs(1800),
        },
        expires_at: SystemTime::now() + Duration::from_secs(1800),
    });

    assert!(AzureEntraProvider::is_cached_valid(cached.as_ref()));
}

#[test]
fn new_captures_no_auth_endpoint() {
    let provider = AzureEntraProvider::new(config()).unwrap();

    assert!(provider.auth_endpoint.is_none());
}

#[test]
fn new_captures_auth_endpoint() {
    let mut cfg = config();
    cfg.auth_endpoint = Some("https://crab-auth.corp.example.com/v1/azure".into());

    let provider = AzureEntraProvider::new(cfg).unwrap();

    assert_eq!(
        provider.auth_endpoint.as_deref(),
        Some("https://crab-auth.corp.example.com/v1/azure")
    );
}

#[test]
fn use_id_token_as_bearer_returns_bearer_variant() {
    let (token, expires_at) = AzureEntraProvider::use_id_token_as_bearer("eyJ.test.jwt");

    assert!(matches!(token, AzureToken::Bearer(ref s) if s == "eyJ.test.jwt"));
    let remaining = expires_at
        .duration_since(SystemTime::now())
        .unwrap_or_default();
    assert!(remaining > Duration::from_secs(3500));
}
