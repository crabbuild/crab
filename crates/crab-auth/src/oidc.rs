//! Provider-neutral OIDC discovery and token endpoint client helpers.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::error::{AuthError, Result};

/// OIDC discovery document fields used by Crab auth clients.
#[derive(Debug, Clone, Deserialize)]
pub struct OidcDiscovery {
    /// Exact issuer identifier returned by discovery.
    pub issuer: Option<String>,
    /// Authorization endpoint for the authorization code flow.
    pub authorization_endpoint: String,
    /// Token endpoint for exchanging codes and refresh tokens.
    pub token_endpoint: String,
    /// Device authorization endpoint, when the IdP supports it.
    pub device_authorization_endpoint: Option<String>,
    /// Token revocation endpoint (RFC 7009).
    pub revocation_endpoint: Option<String>,
    /// UserInfo endpoint for fetching user profile claims.
    pub userinfo_endpoint: Option<String>,
}

impl OidcDiscovery {
    /// Validates exact issuer binding and HTTPS endpoints for managed login.
    pub fn validate_for_issuer(&self, expected_issuer: &str) -> Result<()> {
        if self.issuer.as_deref() != Some(expected_issuer) {
            return Err(AuthError::InvalidManagedContract(
                "OIDC discovery issuer does not match the managed service issuer".to_owned(),
            ));
        }
        for (name, endpoint) in [
            (
                "authorization_endpoint",
                Some(self.authorization_endpoint.as_str()),
            ),
            ("token_endpoint", Some(self.token_endpoint.as_str())),
            (
                "device_authorization_endpoint",
                self.device_authorization_endpoint.as_deref(),
            ),
            ("revocation_endpoint", self.revocation_endpoint.as_deref()),
            ("userinfo_endpoint", self.userinfo_endpoint.as_deref()),
        ] {
            let Some(endpoint) = endpoint else {
                continue;
            };
            let parsed = url::Url::parse(endpoint).map_err(|_| {
                AuthError::InvalidManagedContract(format!("OIDC {name} is not a valid URL"))
            })?;
            if parsed.scheme() != "https"
                || parsed.host_str().is_none()
                || !parsed.username().is_empty()
                || parsed.password().is_some()
                || parsed.fragment().is_some()
            {
                return Err(AuthError::InvalidManagedContract(format!(
                    "OIDC {name} must be an HTTPS URL without credentials or fragment"
                )));
            }
        }
        Ok(())
    }
}

/// Tokens returned by an OIDC token endpoint.
/// Debug output omits tokens; serialization retains the token endpoint payload.
#[derive(Clone, Serialize, Deserialize)]
pub struct OidcTokens {
    /// OIDC ID token (JWT).
    pub id_token: String,
    /// OAuth2 access token.
    pub access_token: String,
    /// Refresh token, when issued by the IdP.
    pub refresh_token: Option<String>,
    /// Token lifetime in seconds.
    pub expires_in: u64,
    /// Token type, usually `Bearer`.
    pub token_type: String,
}

impl std::fmt::Debug for OidcTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcTokens")
            .field("expires_in", &self.expires_in)
            .field("token_type", &self.token_type)
            .finish_non_exhaustive()
    }
}

/// Fetches the OIDC discovery document for an issuer URL.
pub async fn discover(issuer_url: &str) -> Result<OidcDiscovery> {
    discover_with_client(issuer_url, &reqwest::Client::new()).await
}

/// Fetches OIDC discovery with a caller-configured TLS and redirect policy.
pub async fn discover_with_client(
    issuer_url: &str,
    client: &reqwest::Client,
) -> Result<OidcDiscovery> {
    let endpoint = format!(
        "{}/.well-known/openid-configuration",
        issuer_url.trim_end_matches('/')
    );
    debug!(url = %endpoint, "fetching OIDC discovery document");

    let resp = client
        .get(&endpoint)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|source| AuthError::OidcRequest {
            operation: "discovery",
            endpoint: endpoint.clone(),
            source,
        })?;

    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = resp.text().await.map_err(|source| AuthError::OidcRequest {
            operation: "read discovery error response",
            endpoint: endpoint.clone(),
            source,
        })?;
        return Err(AuthError::OidcRejected {
            operation: "discovery",
            endpoint,
            status,
            body,
        });
    }

    resp.json::<OidcDiscovery>()
        .await
        .map_err(|source| AuthError::ParseOidcResponse {
            operation: "discovery",
            endpoint,
            source,
        })
}

/// Refreshes tokens using an OIDC `refresh_token` grant.
pub async fn refresh_tokens(
    token_endpoint: &str,
    client_id: &str,
    refresh_token: &str,
) -> Result<OidcTokens> {
    refresh_tokens_with_client(
        token_endpoint,
        client_id,
        refresh_token,
        &reqwest::Client::new(),
    )
    .await
}

/// Refreshes tokens with caller-configured TLS and redirect policy.
pub async fn refresh_tokens_with_client(
    token_endpoint: &str,
    client_id: &str,
    refresh_token: &str,
    client: &reqwest::Client,
) -> Result<OidcTokens> {
    debug!("refreshing tokens via refresh_token grant");

    let resp = client
        .post(token_endpoint)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", refresh_token),
        ])
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|source| AuthError::OidcRequest {
            operation: "token refresh",
            endpoint: token_endpoint.to_owned(),
            source,
        })?;

    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = resp.text().await.map_err(|source| AuthError::OidcRequest {
            operation: "read token refresh error response",
            endpoint: token_endpoint.to_owned(),
            source,
        })?;
        return Err(AuthError::OidcRefreshExpired {
            endpoint: token_endpoint.to_owned(),
            status,
            body,
        });
    }

    resp.json::<OidcTokens>()
        .await
        .map_err(|source| AuthError::ParseOidcResponse {
            operation: "token refresh",
            endpoint: token_endpoint.to_owned(),
            source,
        })
}

/// Revokes a token at the IdP revocation endpoint on a best-effort basis.
pub async fn revoke_token(revocation_endpoint: &str, client_id: &str, token: &str) -> Result<()> {
    revoke_token_with_client(
        revocation_endpoint,
        client_id,
        token,
        &reqwest::Client::new(),
    )
    .await
}

/// Revokes a token with a caller-configured TLS and redirect policy.
pub async fn revoke_token_with_client(
    revocation_endpoint: &str,
    client_id: &str,
    token: &str,
    client: &reqwest::Client,
) -> Result<()> {
    debug!(endpoint = %revocation_endpoint, "revoking token");

    let resp = client
        .post(revocation_endpoint)
        .form(&[("token", token), ("client_id", client_id)])
        .timeout(Duration::from_secs(30))
        .send()
        .await;

    match resp {
        Ok(r) if r.status().is_success() => {
            debug!("token revoked successfully");
            Ok(())
        }
        Ok(r) => {
            warn!(
                status = %r.status(),
                "token revocation returned non-success status; continuing"
            );
            Ok(())
        }
        Err(error) => {
            warn!(%error, "token revocation request failed; continuing");
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "oidc_tests.rs"]
mod tests;
