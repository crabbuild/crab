use super::*;

#[test]
fn discovery_document_parses_minimal() {
    let json = r#"{
            "authorization_endpoint": "https://idp.example.com/authorize",
            "token_endpoint": "https://idp.example.com/token"
        }"#;
    let disc: OidcDiscovery = serde_json::from_str(json).unwrap();

    assert_eq!(
        disc.authorization_endpoint,
        "https://idp.example.com/authorize"
    );
    assert_eq!(disc.token_endpoint, "https://idp.example.com/token");
    assert!(disc.device_authorization_endpoint.is_none());
    assert!(disc.revocation_endpoint.is_none());
    assert!(disc.userinfo_endpoint.is_none());
    assert!(disc.issuer.is_none());
}

#[test]
fn discovery_document_parses_full() {
    let json = r#"{
            "authorization_endpoint": "https://idp.example.com/authorize",
            "token_endpoint": "https://idp.example.com/token",
            "device_authorization_endpoint": "https://idp.example.com/device",
            "revocation_endpoint": "https://idp.example.com/revoke",
            "userinfo_endpoint": "https://idp.example.com/userinfo"
        }"#;
    let disc: OidcDiscovery = serde_json::from_str(json).unwrap();

    assert_eq!(
        disc.device_authorization_endpoint.as_deref(),
        Some("https://idp.example.com/device")
    );
    assert_eq!(
        disc.revocation_endpoint.as_deref(),
        Some("https://idp.example.com/revoke")
    );
}

#[test]
fn discovery_document_rejects_missing_required() {
    let json = r#"{ "authorization_endpoint": "https://idp.example.com/authorize" }"#;

    assert!(serde_json::from_str::<OidcDiscovery>(json).is_err());
}

#[test]
fn oidc_tokens_round_trip() {
    let tokens = OidcTokens {
        id_token: "eyJ...".into(),
        access_token: "at_123".into(),
        refresh_token: Some("rt_456".into()),
        expires_in: 3600,
        token_type: "Bearer".into(),
    };

    let json = serde_json::to_string(&tokens).unwrap();
    let parsed: OidcTokens = serde_json::from_str(&json).unwrap();

    assert_eq!(parsed.id_token, "eyJ...");
    assert_eq!(parsed.expires_in, 3600);
    assert_eq!(parsed.refresh_token.as_deref(), Some("rt_456"));
}

#[test]
fn oidc_tokens_parses_without_refresh() {
    let json = r#"{
            "id_token": "eyJ...",
            "access_token": "at_123",
            "expires_in": 3600,
            "token_type": "Bearer"
        }"#;
    let tokens: OidcTokens = serde_json::from_str(json).unwrap();

    assert!(tokens.refresh_token.is_none());
}

#[test]
fn discovery_document_ignores_unknown_fields() {
    let json = r#"{
            "authorization_endpoint": "https://idp.example.com/authorize",
            "token_endpoint": "https://idp.example.com/token",
            "jwks_uri": "https://idp.example.com/.well-known/jwks.json",
            "response_types_supported": ["code", "id_token"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
            "issuer": "https://idp.example.com",
            "scopes_supported": ["openid", "email", "profile"]
        }"#;
    let disc: OidcDiscovery = serde_json::from_str(json).unwrap();

    assert_eq!(
        disc.authorization_endpoint,
        "https://idp.example.com/authorize"
    );
    assert_eq!(disc.token_endpoint, "https://idp.example.com/token");
    assert!(disc.device_authorization_endpoint.is_none());
}

#[test]
fn managed_discovery_requires_exact_issuer_and_https_endpoints() {
    let mut discovery = OidcDiscovery {
        issuer: Some("https://identity.crab.build".to_owned()),
        authorization_endpoint: "https://identity.crab.build/authorize".to_owned(),
        token_endpoint: "https://identity.crab.build/token".to_owned(),
        device_authorization_endpoint: None,
        revocation_endpoint: None,
        userinfo_endpoint: None,
    };
    discovery
        .validate_for_issuer("https://identity.crab.build")
        .unwrap();

    assert!(
        discovery
            .validate_for_issuer("https://other.example")
            .is_err()
    );
    discovery.token_endpoint = "http://identity.crab.build/token".to_owned();
    assert!(
        discovery
            .validate_for_issuer("https://identity.crab.build")
            .is_err()
    );
}
