use std::collections::VecDeque;
use std::sync::Mutex;

use super::*;

struct MockPoller {
    waits: Mutex<Vec<Duration>>,
    responses: Mutex<VecDeque<TokenPollResponse>>,
}

#[async_trait]
impl DevicePoller for MockPoller {
    async fn wait(&self, duration: Duration) {
        self.waits.lock().unwrap().push(duration);
    }

    async fn poll(
        &self,
        _token_endpoint: &str,
        _client_id: &str,
        _device_code: &str,
    ) -> Result<TokenPollResponse> {
        Ok(self.responses.lock().unwrap().pop_front().unwrap())
    }
}

fn oidc_discovery() -> OidcDiscovery {
    OidcDiscovery {
        issuer: Some("https://identity.crab.build".to_owned()),
        authorization_endpoint: "https://identity.crab.build/authorize".to_owned(),
        token_endpoint: "https://identity.crab.build/token".to_owned(),
        device_authorization_endpoint: Some("https://identity.crab.build/device".to_owned()),
        revocation_endpoint: None,
        userinfo_endpoint: None,
    }
}

fn device_auth(interval: u64, expires_in: u64) -> DeviceAuthResponse {
    DeviceAuthResponse {
        device_code: "device-code".to_owned(),
        user_code: "ABCD-EFGH".to_owned(),
        verification_uri: "https://identity.crab.build/device".to_owned(),
        interval,
        expires_in,
    }
}

fn tokens() -> OidcTokens {
    OidcTokens {
        id_token: "header.payload.signature".to_owned(),
        access_token: "access".to_owned(),
        refresh_token: Some("refresh".to_owned()),
        expires_in: 3600,
        token_type: "Bearer".to_owned(),
    }
}

#[test]
fn pkce_pair_has_correct_lengths() {
    let (verifier, challenge) = generate_pkce_pair();
    assert_eq!(verifier.len(), PKCE_VERIFIER_LEN);
    // SHA-256 = 32 bytes → base64url without padding = 43 chars.
    assert_eq!(challenge.len(), 43);
}

#[test]
fn pkce_verifier_uses_valid_charset() {
    let (verifier, _) = generate_pkce_pair();
    for c in verifier.chars() {
        assert!(
            c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_' || c == '~',
            "invalid character in verifier: {c}"
        );
    }
}

#[test]
fn pkce_challenge_is_s256_of_verifier() {
    let (verifier, challenge) = generate_pkce_pair();
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    let expected = URL_SAFE_NO_PAD.encode(hasher.finalize());
    assert_eq!(challenge, expected);
}

#[test]
fn authorization_code_exchange_binds_exact_pkce_verifier() {
    let parameters = authorization_code_parameters(
        "crab-cli",
        "authorization-code",
        "http://127.0.0.1/callback",
        "exact-generated-verifier",
    );

    assert_eq!(
        parameters.last(),
        Some(&("code_verifier", "exact-generated-verifier"))
    );
}

#[test]
fn pkce_pairs_are_unique() {
    let (v1, _) = generate_pkce_pair();
    let (v2, _) = generate_pkce_pair();
    assert_ne!(v1, v2);
}

#[test]
fn state_is_nonempty_and_unique() {
    let s1 = generate_state();
    let s2 = generate_state();
    assert!(!s1.is_empty());
    assert_ne!(s1, s2);
}

#[test]
fn urlencoded_encodes_special_chars() {
    assert_eq!(urlencoded("hello world"), "hello+world");
    assert_eq!(urlencoded("a=b&c=d"), "a%3Db%26c%3Dd");
}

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
    let result = serde_json::from_str::<OidcDiscovery>(json);
    assert!(result.is_err());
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
    // Real IdP discovery documents contain many fields we don't use
    // (jwks_uri, response_types_supported, etc.). Serde should
    // silently ignore them since we don't use deny_unknown_fields.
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
fn token_error_response_parses_with_description() {
    let json = r#"{
            "error": "invalid_grant",
            "error_description": "The refresh token has expired"
        }"#;
    let err: TokenErrorResponse = serde_json::from_str(json).unwrap();
    assert_eq!(err.error, "invalid_grant");
    assert_eq!(
        err.error_description.as_deref(),
        Some("The refresh token has expired")
    );
}

#[test]
fn token_error_response_parses_without_description() {
    let json = r#"{ "error": "authorization_pending" }"#;
    let err: TokenErrorResponse = serde_json::from_str(json).unwrap();
    assert_eq!(err.error, "authorization_pending");
    assert!(err.error_description.is_none());
}

#[test]
fn token_error_response_parses_slow_down() {
    let json = r#"{ "error": "slow_down", "error_description": "polling too fast" }"#;
    let err: TokenErrorResponse = serde_json::from_str(json).unwrap();
    assert_eq!(err.error, "slow_down");
}

#[test]
fn device_auth_response_uses_default_interval() {
    let json = r#"{
            "device_code": "dc_abc",
            "user_code": "ABCD-1234",
            "verification_uri": "https://idp.example.com/device",
            "expires_in": 600
        }"#;
    let resp: DeviceAuthResponse = serde_json::from_str(json).unwrap();
    assert_eq!(resp.device_code, "dc_abc");
    assert_eq!(resp.user_code, "ABCD-1234");
    assert_eq!(resp.interval, 5); // default_interval()
}

#[test]
fn device_auth_response_respects_custom_interval() {
    let json = r#"{
            "device_code": "dc_abc",
            "user_code": "ABCD-1234",
            "verification_uri": "https://idp.example.com/device",
            "interval": 10,
            "expires_in": 600
        }"#;
    let resp: DeviceAuthResponse = serde_json::from_str(json).unwrap();
    assert_eq!(resp.interval, 10);
}

#[test]
fn state_has_expected_base64url_length() {
    // 32 random bytes → base64url without padding = 43 chars.
    let state = generate_state();
    assert_eq!(state.len(), 43);
}

#[tokio::test]
async fn callback_rejects_mismatched_pkce_state() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let callback = tokio::spawn(async move { wait_for_callback(listener, "expected").await });
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    tokio::io::AsyncWriteExt::write_all(
        &mut stream,
        b"GET /callback?code=code&state=wrong HTTP/1.1\r\nHost: localhost\r\n\r\n",
    )
    .await
    .unwrap();

    let error = callback.await.unwrap().unwrap_err();

    assert!(error.to_string().contains("state mismatch"));
}

#[tokio::test]
async fn device_polling_honors_interval_and_slow_down() {
    let poller = MockPoller {
        waits: Mutex::new(Vec::new()),
        responses: Mutex::new(VecDeque::from([
            TokenPollResponse::OAuthError(TokenErrorResponse {
                error: "authorization_pending".to_owned(),
                error_description: None,
            }),
            TokenPollResponse::OAuthError(TokenErrorResponse {
                error: "slow_down".to_owned(),
                error_description: None,
            }),
            TokenPollResponse::Tokens(tokens()),
        ])),
    };

    let result = poll_device_tokens(&poller, &oidc_discovery(), "crab-cli", &device_auth(3, 30))
        .await
        .unwrap();

    assert_eq!(result.access_token, "access");
    assert_eq!(
        *poller.waits.lock().unwrap(),
        [
            Duration::from_secs(3),
            Duration::from_secs(3),
            Duration::from_secs(8)
        ]
    );
}

#[tokio::test]
async fn device_polling_stops_at_issuer_expiry() {
    let poller = MockPoller {
        waits: Mutex::new(Vec::new()),
        responses: Mutex::new(VecDeque::from([
            TokenPollResponse::OAuthError(TokenErrorResponse {
                error: "authorization_pending".to_owned(),
                error_description: None,
            }),
            TokenPollResponse::Tokens(tokens()),
        ])),
    };

    let error = poll_device_tokens(&poller, &oidc_discovery(), "crab-cli", &device_auth(3, 5))
        .await
        .unwrap_err();

    assert!(error.to_string().contains("expired"));
    assert_eq!(*poller.waits.lock().unwrap(), [Duration::from_secs(3)]);
}

#[tokio::test]
async fn device_polling_surfaces_access_denial_without_retry() {
    let poller = MockPoller {
        waits: Mutex::new(Vec::new()),
        responses: Mutex::new(VecDeque::from([TokenPollResponse::OAuthError(
            TokenErrorResponse {
                error: "access_denied".to_owned(),
                error_description: Some("user denied access".to_owned()),
            },
        )])),
    };

    let error = poll_device_tokens(&poller, &oidc_discovery(), "crab-cli", &device_auth(2, 30))
        .await
        .unwrap_err();

    assert!(error.to_string().contains("user denied access"));
    assert_eq!(poller.waits.lock().unwrap().len(), 1);
}

#[test]
fn urlencoded_handles_empty_string() {
    assert_eq!(urlencoded(""), "");
}

#[test]
fn urlencoded_preserves_most_unreserved_chars() {
    // form_urlencoded encodes per application/x-www-form-urlencoded,
    // which preserves alphanumerics, '-', '_', '.', '*' but encodes '~'.
    assert_eq!(urlencoded("abc-._123"), "abc-._123");
}
