//! Authentication middleware and authorization policy for the cache service.
//!
//! Extracts client identity from incoming requests based on the configured
//! [`AuthConfig`] mechanism (mTLS, bearer token, or pre-shared key) and
//! stores it as a request extension so handlers can access it via
//! `Extension<ClientIdentity>`.
//!
//! The optional [`AuthPolicy`] maps principals to repo prefixes and allowed
//! actions, enforced per-request by handlers.

use axum::extract::{Request, State};
use axum::http::{Extensions, HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::sync::Arc;
use tracing::debug;

use super::config::AuthConfig;
use super::state::AppState;

const POLICY_ACTIONS: &[&str] = &["read", "write", "dedup", "admin"];

/// Authenticated client identity extracted by the auth middleware.
///
/// Handlers access this via `Extension<ClientIdentity>` on authenticated
/// routes. Health and metrics endpoints skip auth entirely (they're
/// registered before the auth layer in the router).
#[derive(Debug, Clone)]
pub struct ClientIdentity {
    /// The authenticated principal: CN from a client cert, subject from a
    /// bearer token, or `"psk-client"` for pre-shared key auth.
    pub principal: String,
}

/// Identity extracted from a verified native mTLS client certificate.
#[derive(Debug, Clone)]
pub struct TlsClientIdentity {
    /// Auth principal derived from the verified leaf certificate.
    pub principal: String,
}

/// Header set by the mTLS terminator (reverse proxy or axum-server TLS
/// layer) containing the client certificate's Common Name.
const MTLS_CN_HEADER: &str = "x-client-cn";

/// Header carrying the pre-shared key for PSK authentication.
const PSK_HEADER: &str = "x-cache-psk";

/// Axum middleware that authenticates requests and inserts a
/// [`ClientIdentity`] into request extensions.
///
/// Applied to the router via `axum::middleware::from_fn_with_state`.
/// Routes registered *before* this layer (health, metrics) are not
/// subject to authentication.
pub async fn auth_middleware(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    mut request: Request,
    next: Next,
) -> Response {
    let native_mtls = state
        .config
        .tls
        .as_ref()
        .is_some_and(|tls| tls.client_ca_path.is_some());
    match extract_identity(
        &state.config.auth,
        &headers,
        request.extensions(),
        native_mtls,
    ) {
        Ok(identity) => {
            debug!(principal = %identity.principal, "authenticated client");
            request.extensions_mut().insert(identity);
            next.run(request).await
        }
        Err(reason) => {
            debug!(reason = %reason, "authentication failed");
            (StatusCode::UNAUTHORIZED, reason).into_response()
        }
    }
}

/// Extract a [`ClientIdentity`] from request metadata based on the configured
/// auth mechanism. Returns `Err(reason)` on failure.
fn extract_identity(
    config: &AuthConfig,
    headers: &HeaderMap,
    extensions: &Extensions,
    native_mtls: bool,
) -> Result<ClientIdentity, String> {
    match config {
        AuthConfig::Mtls => extract_mtls(headers, extensions, native_mtls),
        AuthConfig::Bearer { .. } => extract_bearer(headers),
        AuthConfig::Psk { key_hash } => extract_psk(headers, key_hash),
    }
}

/// mTLS: use the verified TLS extension for native mTLS or a trusted proxy
/// header for deployments that terminate mTLS before the cache service.
fn extract_mtls(
    headers: &HeaderMap,
    extensions: &Extensions,
    native_mtls: bool,
) -> Result<ClientIdentity, String> {
    if native_mtls {
        let identity = extensions
            .get::<TlsClientIdentity>()
            .ok_or("missing verified client certificate identity")?;
        return Ok(ClientIdentity {
            principal: identity.principal.clone(),
        });
    }

    let cn = headers
        .get(MTLS_CN_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing or empty {MTLS_CN_HEADER} header"))?;

    Ok(ClientIdentity {
        principal: cn.to_string(),
    })
}

/// Bearer: extract the token from the `Authorization: Bearer <token>` header.
///
/// For now, the token value itself is used as the principal. Full JWT
/// validation (signature check against JWKS, expiry, claims extraction)
/// is a separate concern — the middleware just extracts the credential.
fn extract_bearer(headers: &HeaderMap) -> Result<ClientIdentity, String> {
    let auth_value = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or("missing Authorization header")?;

    let token = auth_value
        .strip_prefix("Bearer ")
        .filter(|t| !t.is_empty())
        .ok_or("Authorization header must be 'Bearer <token>'")?;

    Ok(ClientIdentity {
        principal: token.to_string(),
    })
}

/// PSK: extract the key from the `X-Cache-PSK` header, blake3-hash it,
/// and compare against the configured `key_hash` using constant-time
/// comparison.
fn extract_psk(headers: &HeaderMap, expected_hash: &[u8; 32]) -> Result<ClientIdentity, String> {
    let psk = headers
        .get(PSK_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing or empty {PSK_HEADER} header"))?;

    let actual_hash = blake3::hash(psk.as_bytes());

    // Constant-time comparison to prevent timing attacks.
    if constant_time_eq(actual_hash.as_bytes(), expected_hash) {
        Ok(ClientIdentity {
            principal: "psk-client".to_string(),
        })
    } else {
        Err("invalid pre-shared key".to_string())
    }
}

/// Constant-time byte comparison to prevent timing side-channels.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// Authorization policy
// ---------------------------------------------------------------------------

/// YAML-based authorization policy mapping principals to repo prefixes and
/// allowed actions.
///
/// When loaded from a policy file, each request is checked against the rules
/// to determine whether the authenticated principal may perform the requested
/// action on the given repo path.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct AuthPolicy {
    pub rules: Vec<PolicyRule>,
}

/// Redacted authorization policy diagnostics for startup checks.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AuthPolicyDiagnostics {
    pub rule_count: usize,
    pub repo_pattern_count: usize,
    pub actions: Vec<String>,
}

/// A single authorization rule granting a principal access to a set of repos
/// for a set of actions.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PolicyRule {
    /// Principal identifier, e.g. `"CN=dev-team"` or `"psk-client"`.
    pub principal: String,
    /// Repo path patterns with glob-style `*` suffix, e.g. `["org/team-a/*", "org/shared/*"]`.
    pub repos: Vec<String>,
    /// Allowed actions: `"read"`, `"write"`, `"dedup"`, `"admin"`.
    pub actions: Vec<String>,
}

impl AuthPolicy {
    /// Parse a YAML policy file from disk.
    pub fn from_file(path: &std::path::Path) -> Result<Self, super::error::CacheServiceError> {
        let contents = std::fs::read_to_string(path).map_err(|e| {
            super::error::CacheServiceError::ConfigError(format!(
                "failed to read policy file {}: {e}",
                path.display()
            ))
        })?;
        let policy: AuthPolicy = serde_yaml::from_str(&contents).map_err(|e| {
            super::error::CacheServiceError::ConfigError(format!(
                "invalid policy YAML in {}: {e}",
                path.display()
            ))
        })?;
        policy.validate(path)?;
        Ok(policy)
    }

    fn validate(&self, path: &std::path::Path) -> Result<(), super::error::CacheServiceError> {
        if self.rules.is_empty() {
            return Err(policy_config_error(
                path,
                "rules must contain at least one rule",
            ));
        }

        for (index, rule) in self.rules.iter().enumerate() {
            let rule_path = format!("rules[{index}]");
            validate_non_empty_trimmed(path, &format!("{rule_path}.principal"), &rule.principal)?;

            if rule.repos.is_empty() {
                return Err(policy_config_error(
                    path,
                    &format!("{rule_path}.repos must contain at least one pattern"),
                ));
            }
            for (repo_index, pattern) in rule.repos.iter().enumerate() {
                validate_repo_pattern(path, &format!("{rule_path}.repos[{repo_index}]"), pattern)?;
            }

            if rule.actions.is_empty() {
                return Err(policy_config_error(
                    path,
                    &format!("{rule_path}.actions must contain at least one action"),
                ));
            }
            for (action_index, action) in rule.actions.iter().enumerate() {
                let field = format!("{rule_path}.actions[{action_index}]");
                let action = validate_non_empty_trimmed(path, &field, action)?;
                if !POLICY_ACTIONS.contains(&action) {
                    return Err(policy_config_error(
                        path,
                        &format!(
                            "{field} has unknown action {action:?}; expected one of {}",
                            POLICY_ACTIONS.join(", ")
                        ),
                    ));
                }
            }
        }

        Ok(())
    }

    /// Check whether `principal` is authorized to perform `action` on `repo_path`.
    ///
    /// Uses glob-style matching: a repo pattern ending in `*` matches any
    /// repo path sharing that prefix. A bare `"*"` matches everything.
    pub fn is_authorized(&self, principal: &str, repo_path: &str, action: &str) -> bool {
        self.rules.iter().any(|rule| {
            rule.principal == principal
                && rule.actions.iter().any(|a| a == action)
                && rule
                    .repos
                    .iter()
                    .any(|pattern| glob_match(pattern, repo_path))
        })
    }

    /// Check whether `principal` has the given `action` permission regardless
    /// of repo (used for actions like "dedup" and "admin" that aren't
    /// repo-scoped).
    pub fn has_action(&self, principal: &str, action: &str) -> bool {
        self.rules
            .iter()
            .any(|rule| rule.principal == principal && rule.actions.iter().any(|a| a == action))
    }

    /// Return redacted policy diagnostics for preflight output.
    pub fn diagnostics(&self) -> AuthPolicyDiagnostics {
        let actions = POLICY_ACTIONS
            .iter()
            .filter(|&&action| {
                self.rules.iter().any(|rule| {
                    rule.actions
                        .iter()
                        .any(|candidate| candidate.as_str() == action)
                })
            })
            .map(|action| (*action).to_string())
            .collect();

        AuthPolicyDiagnostics {
            rule_count: self.rules.len(),
            repo_pattern_count: self.rules.iter().map(|rule| rule.repos.len()).sum(),
            actions,
        }
    }
}

fn validate_non_empty_trimmed<'a>(
    path: &std::path::Path,
    field: &str,
    value: &'a str,
) -> Result<&'a str, super::error::CacheServiceError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(policy_config_error(
            path,
            &format!("{field} must not be empty"),
        ));
    }
    if trimmed != value {
        return Err(policy_config_error(
            path,
            &format!("{field} must not have leading or trailing whitespace"),
        ));
    }
    Ok(trimmed)
}

fn validate_repo_pattern(
    path: &std::path::Path,
    field: &str,
    pattern: &str,
) -> Result<(), super::error::CacheServiceError> {
    let pattern = validate_non_empty_trimmed(path, field, pattern)?;
    if pattern == "*" {
        return Ok(());
    }
    if pattern.matches('*').count() > 1 || (pattern.contains('*') && !pattern.ends_with('*')) {
        return Err(policy_config_error(
            path,
            &format!("{field} may only use a single trailing '*' wildcard"),
        ));
    }

    let mut prefix = pattern.strip_suffix('*').unwrap_or(pattern);
    if let Some(stripped) = prefix.strip_suffix('/') {
        prefix = stripped;
    }
    if prefix.is_empty() || prefix.starts_with('/') || prefix.contains("//") {
        return Err(policy_config_error(
            path,
            &format!("{field} has invalid repo pattern {pattern:?}"),
        ));
    }
    if prefix
        .split('/')
        .any(|segment| segment == "." || segment == "..")
    {
        return Err(policy_config_error(
            path,
            &format!("{field} must not contain '.' or '..' path segments"),
        ));
    }
    Ok(())
}

fn policy_config_error(path: &std::path::Path, detail: &str) -> super::error::CacheServiceError {
    super::error::CacheServiceError::ConfigError(format!(
        "invalid policy YAML in {}: {detail}",
        path.display()
    ))
}

/// Simple glob matching: patterns ending in `*` match any path sharing the
/// prefix. A bare `"*"` matches everything. Patterns without `*` require an
/// exact match.
fn glob_match(pattern: &str, value: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        value.starts_with(prefix)
    } else {
        pattern == value
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
#[path = "auth_tests.rs"]
mod tests;
