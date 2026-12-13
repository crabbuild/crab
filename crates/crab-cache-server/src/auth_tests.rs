use super::*;
use axum::http::HeaderValue;

fn make_headers(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (k, v) in pairs {
        // Test helper inside `mod tests` — unwrap is acceptable.
        // See finding CR7-F5.
        map.insert(
            axum::http::HeaderName::from_bytes(k.as_bytes())
                .expect("test header name must be valid"),
            HeaderValue::from_str(v).expect("test header value must be valid"),
        );
    }
    map
}

fn extract_for_test(config: &AuthConfig, headers: &HeaderMap) -> Result<ClientIdentity, String> {
    let extensions = Extensions::new();
    extract_identity(config, headers, &extensions, false)
}

// --- mTLS ---

#[test]
fn mtls_extracts_cn_from_header() {
    let headers = make_headers(&[("x-client-cn", "CN=dev-team")]);
    let id = extract_for_test(&AuthConfig::Mtls, &headers).unwrap();
    assert_eq!(id.principal, "CN=dev-team");
}

#[test]
fn mtls_rejects_missing_header() {
    let headers = HeaderMap::new();
    let err = extract_for_test(&AuthConfig::Mtls, &headers).unwrap_err();
    assert!(err.contains("x-client-cn"));
}

#[test]
fn mtls_rejects_empty_header() {
    let headers = make_headers(&[("x-client-cn", "")]);
    let err = extract_for_test(&AuthConfig::Mtls, &headers).unwrap_err();
    assert!(err.contains("empty"));
}

#[test]
fn mtls_extracts_native_tls_identity() {
    let headers = HeaderMap::new();
    let mut extensions = Extensions::new();
    extensions.insert(TlsClientIdentity {
        principal: "mtls-sha256:abc123".to_string(),
    });

    let id = extract_identity(&AuthConfig::Mtls, &headers, &extensions, true).unwrap();

    assert_eq!(id.principal, "mtls-sha256:abc123");
}

#[test]
fn mtls_rejects_missing_native_tls_identity() {
    let headers = make_headers(&[("x-client-cn", "CN=proxy-client")]);
    let extensions = Extensions::new();

    let err = extract_identity(&AuthConfig::Mtls, &headers, &extensions, true).unwrap_err();

    assert!(err.contains("verified client certificate"));
}

// --- Bearer ---

#[test]
fn bearer_extracts_token() {
    let headers = make_headers(&[("authorization", "Bearer my-jwt-token")]);
    let id = extract_for_test(&AuthConfig::Bearer { jwks_url: None }, &headers).unwrap();
    assert_eq!(id.principal, "my-jwt-token");
}

#[test]
fn bearer_rejects_missing_header() {
    let headers = HeaderMap::new();
    let err = extract_for_test(&AuthConfig::Bearer { jwks_url: None }, &headers).unwrap_err();
    assert!(err.contains("Authorization"));
}

#[test]
fn bearer_rejects_wrong_scheme() {
    let headers = make_headers(&[("authorization", "Basic dXNlcjpwYXNz")]);
    let err = extract_for_test(&AuthConfig::Bearer { jwks_url: None }, &headers).unwrap_err();
    assert!(err.contains("Bearer"));
}

#[test]
fn bearer_rejects_empty_token() {
    let headers = make_headers(&[("authorization", "Bearer ")]);
    let err = extract_for_test(&AuthConfig::Bearer { jwks_url: None }, &headers).unwrap_err();
    assert!(err.contains("Bearer"));
}

// --- PSK ---

#[test]
fn psk_accepts_correct_key() {
    let key = "my-secret-key";
    let key_hash: [u8; 32] = *blake3::hash(key.as_bytes()).as_bytes();
    let headers = make_headers(&[("x-cache-psk", key)]);
    let id = extract_for_test(&AuthConfig::Psk { key_hash }, &headers).unwrap();
    assert_eq!(id.principal, "psk-client");
}

#[test]
fn psk_rejects_wrong_key() {
    let key_hash: [u8; 32] = *blake3::hash(b"correct-key").as_bytes();
    let headers = make_headers(&[("x-cache-psk", "wrong-key")]);
    let err = extract_for_test(&AuthConfig::Psk { key_hash }, &headers).unwrap_err();
    assert!(err.contains("invalid"));
}

#[test]
fn psk_rejects_missing_header() {
    let key_hash: [u8; 32] = *blake3::hash(b"key").as_bytes();
    let headers = HeaderMap::new();
    let err = extract_for_test(&AuthConfig::Psk { key_hash }, &headers).unwrap_err();
    assert!(err.contains("x-cache-psk"));
}

#[test]
fn psk_rejects_empty_header() {
    let key_hash: [u8; 32] = *blake3::hash(b"key").as_bytes();
    let headers = make_headers(&[("x-cache-psk", "")]);
    let err = extract_for_test(&AuthConfig::Psk { key_hash }, &headers).unwrap_err();
    assert!(err.contains("empty"));
}

// --- constant_time_eq ---

#[test]
fn constant_time_eq_same_bytes() {
    assert!(constant_time_eq(&[1, 2, 3], &[1, 2, 3]));
}

#[test]
fn constant_time_eq_different_bytes() {
    assert!(!constant_time_eq(&[1, 2, 3], &[1, 2, 4]));
}

#[test]
fn constant_time_eq_different_lengths() {
    assert!(!constant_time_eq(&[1, 2], &[1, 2, 3]));
}

// --- glob_match ---

#[test]
fn glob_match_wildcard_matches_all() {
    assert!(glob_match("*", "org/repo-a"));
    assert!(glob_match("*", ""));
}

#[test]
fn glob_match_prefix_wildcard() {
    assert!(glob_match("org/*", "org/repo-a"));
    assert!(glob_match("org/*", "org/repo-b/sub"));
    assert!(!glob_match("org/*", "other/repo"));
}

#[test]
fn glob_match_exact() {
    assert!(glob_match("org/repo-a", "org/repo-a"));
    assert!(!glob_match("org/repo-a", "org/repo-b"));
}

// --- AuthPolicy ---

fn sample_policy() -> AuthPolicy {
    AuthPolicy {
        rules: vec![
            PolicyRule {
                principal: "CN=dev-team".to_string(),
                repos: vec!["org/team-a/*".to_string(), "org/shared/*".to_string()],
                actions: vec!["read".to_string(), "write".to_string(), "dedup".to_string()],
            },
            PolicyRule {
                principal: "CN=ci-runner".to_string(),
                repos: vec!["org/*".to_string()],
                actions: vec!["read".to_string(), "dedup".to_string()],
            },
            PolicyRule {
                principal: "CN=admin".to_string(),
                repos: vec!["*".to_string()],
                actions: vec![
                    "read".to_string(),
                    "write".to_string(),
                    "dedup".to_string(),
                    "admin".to_string(),
                ],
            },
        ],
    }
}

#[test]
fn policy_authorizes_matching_principal_repo_action() {
    let policy = sample_policy();
    assert!(policy.is_authorized("CN=dev-team", "org/team-a/repo", "read"));
    assert!(policy.is_authorized("CN=dev-team", "org/shared/data", "write"));
}

#[test]
fn policy_rejects_unauthorized_repo() {
    let policy = sample_policy();
    assert!(!policy.is_authorized("CN=dev-team", "org/other-team/repo", "read"));
}

#[test]
fn policy_rejects_unauthorized_action() {
    let policy = sample_policy();
    assert!(!policy.is_authorized("CN=ci-runner", "org/repo", "write"));
}

#[test]
fn policy_admin_has_full_access() {
    let policy = sample_policy();
    assert!(policy.is_authorized("CN=admin", "any/repo", "admin"));
    assert!(policy.is_authorized("CN=admin", "org/team-a/repo", "read"));
}

#[test]
fn policy_has_action_checks_without_repo() {
    let policy = sample_policy();
    assert!(policy.has_action("CN=dev-team", "dedup"));
    assert!(!policy.has_action("CN=dev-team", "admin"));
    assert!(policy.has_action("CN=admin", "admin"));
}

#[test]
fn policy_unknown_principal_denied() {
    let policy = sample_policy();
    assert!(!policy.is_authorized("CN=unknown", "org/repo", "read"));
    assert!(!policy.has_action("CN=unknown", "read"));
}

#[test]
fn policy_diagnostics_count_rules_patterns_and_actions_without_principals() {
    let policy = sample_policy();

    let diagnostics = policy.diagnostics();

    assert_eq!(diagnostics.rule_count, 3);
    assert_eq!(diagnostics.repo_pattern_count, 4);
    assert_eq!(
        diagnostics.actions,
        vec![
            "read".to_string(),
            "write".to_string(),
            "dedup".to_string(),
            "admin".to_string(),
        ]
    );
    let json = serde_json::to_string(&diagnostics).unwrap();
    assert!(!json.contains("CN=dev-team"));
    assert!(!json.contains("CN=admin"));
}

#[test]
fn policy_parses_from_yaml() {
    let yaml = r#"
rules:
  - principal: "CN=dev-team"
    repos: ["org/team-a/*", "org/shared/*"]
    actions: ["read", "write", "dedup"]
  - principal: "CN=admin"
    repos: ["*"]
    actions: ["read", "write", "dedup", "admin"]
"#;
    let policy: AuthPolicy = serde_yaml::from_str(yaml).unwrap();
    assert_eq!(policy.rules.len(), 2);
    assert!(policy.is_authorized("CN=dev-team", "org/team-a/repo", "read"));
    assert!(policy.is_authorized("CN=admin", "any/repo", "admin"));
    assert!(!policy.is_authorized("CN=dev-team", "other/repo", "read"));
}

fn load_policy_from_yaml(
    yaml: &str,
) -> std::result::Result<AuthPolicy, crate::error::CacheServiceError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("policy.yaml");
    std::fs::write(&path, yaml).unwrap();
    AuthPolicy::from_file(&path)
}

#[test]
fn policy_from_file_accepts_valid_yaml() {
    let policy = load_policy_from_yaml(
        r#"
rules:
  - principal: "mtls-sha256:abc123"
    repos: [".crab", "org/team/*"]
    actions: ["read", "write", "dedup", "admin"]
"#,
    )
    .unwrap();

    assert!(policy.is_authorized("mtls-sha256:abc123", ".crab", "read"));
}

#[test]
fn policy_from_file_rejects_empty_rules() {
    let err = load_policy_from_yaml("rules: []\n").unwrap_err();

    assert!(err.to_string().contains("at least one rule"));
}

#[test]
fn policy_from_file_rejects_empty_principal() {
    let err = load_policy_from_yaml(
        r#"
rules:
  - principal: ""
    repos: [".crab"]
    actions: ["read"]
"#,
    )
    .unwrap_err();

    assert!(err.to_string().contains("principal"));
}

#[test]
fn policy_from_file_rejects_empty_repos() {
    let err = load_policy_from_yaml(
        r#"
rules:
  - principal: "psk-client"
    repos: []
    actions: ["read"]
"#,
    )
    .unwrap_err();

    assert!(err.to_string().contains("repos"));
}

#[test]
fn policy_from_file_rejects_invalid_repo_pattern() {
    let err = load_policy_from_yaml(
        r#"
rules:
  - principal: "psk-client"
    repos: ["org/../repo"]
    actions: ["read"]
"#,
    )
    .unwrap_err();

    assert!(err.to_string().contains(".."));
}

#[test]
fn policy_from_file_rejects_mid_pattern_wildcard() {
    let err = load_policy_from_yaml(
        r#"
rules:
  - principal: "psk-client"
    repos: ["org/*/repo"]
    actions: ["read"]
"#,
    )
    .unwrap_err();

    assert!(err.to_string().contains("trailing '*'"));
}

#[test]
fn policy_from_file_rejects_empty_actions() {
    let err = load_policy_from_yaml(
        r#"
rules:
  - principal: "psk-client"
    repos: [".crab"]
    actions: []
"#,
    )
    .unwrap_err();

    assert!(err.to_string().contains("actions"));
}

#[test]
fn policy_from_file_rejects_unknown_action() {
    let err = load_policy_from_yaml(
        r#"
rules:
  - principal: "psk-client"
    repos: [".crab"]
    actions: ["read", "admn"]
"#,
    )
    .unwrap_err();

    assert!(err.to_string().contains("unknown action"));
}
