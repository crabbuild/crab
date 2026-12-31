//! `crab storage auth logout` — clear cached credentials and optionally revoke tokens.

use tracing::{debug, warn};

use crate::audit::{AuditEvent, AuditOutcome, NewAuditEvent, append_event, default_log_path};
use crate::auth::oidc;
use crate::core::config::{AuthProvider, Config};
use crate::core::error::Result;
use crab_auth::token_cache::{TokenCache, expand_token_cache_path};

/// Clear provider tokens without touching other credentials in the cache.
pub async fn run_logout(all: bool, config: &Config) -> Result<()> {
    if !all && !config.auth.provider.uses_token_cache() {
        let provider_name = config.auth.provider.as_str();
        debug!(provider = %provider_name, "logout is a no-op for non-token auth provider");
        eprintln!("Logged out ({provider_name})");
        if let Err(err) = record_logout_audit(provider_name, false, true) {
            warn!(%err, "failed to append auth logout audit event");
        }
        return Ok(());
    }

    let cache = TokenCache::new(expand_token_cache_path(&config.auth.token_cache_path))?;
    if all {
        for provider in [
            AuthProvider::AwsOidc,
            AuthProvider::AzureEntra,
            AuthProvider::GcpWorkloadIdentity,
            AuthProvider::CrabAuth,
        ] {
            cache.delete_all_names(provider.token_cache_keys())?;
        }
        eprintln!("Logged out from all storage providers");
        if let Err(err) = record_logout_audit("all", true, false) {
            warn!(%err, "failed to append auth logout audit event");
        }
        return Ok(());
    }

    let provider = config.auth.provider;
    let provider_name = provider.as_str();
    debug!(provider = %provider_name, "logging out");

    attempt_revocation(&cache, provider.token_cache_keys(), config).await;
    cache.delete_all_names(provider.token_cache_keys())?;
    eprintln!("Logged out ({provider_name})");
    if let Err(err) = record_logout_audit(provider_name, false, false) {
        warn!(%err, "failed to append auth logout audit event");
    }
    Ok(())
}

fn record_logout_audit(provider: &str, all: bool, no_op: bool) -> Result<()> {
    let event = AuditEvent::new(NewAuditEvent {
        operation: "auth.logout".to_owned(),
        outcome: AuditOutcome::Success,
        actor: None,
        repository: None,
        details: serde_json::json!({
            "provider": provider,
            "all": all,
            "no_op": no_op,
        }),
    });
    append_event(&default_log_path(), &event)
}

/// Attempt to revoke the refresh token at the IdP. Errors are logged
/// but never propagated — revocation is strictly best-effort.
async fn attempt_revocation(cache: &TokenCache, provider_names: &[&str], config: &Config) {
    let provider_name = provider_names.first().copied().unwrap_or("unknown");
    let tokens = match cache.load_any(provider_names) {
        Ok(Some(t)) => t,
        Ok(None) => {
            debug!(provider = %provider_name, "no cached tokens to revoke");
            return;
        }
        Err(e) => {
            warn!(error = %e, "failed to load tokens for revocation, continuing with deletion");
            return;
        }
    };

    // We need the issuer URL and client ID to discover the revocation endpoint.
    let Some(issuer_url) = config.auth.issuer_url.as_deref() else {
        debug!("no issuer_url configured, skipping revocation");
        return;
    };

    let Some(client_id) = config.auth.client_id.as_deref() else {
        debug!("no client_id configured, skipping revocation");
        return;
    };

    // Discover the revocation endpoint.
    let discovery = match oidc::discover(issuer_url).await {
        Ok(d) => d,
        Err(e) => {
            warn!(error = %e, "OIDC discovery failed during logout, skipping revocation");
            return;
        }
    };

    let Some(revocation_endpoint) = discovery.revocation_endpoint.as_deref() else {
        debug!("IdP has no revocation endpoint, skipping revocation");
        return;
    };

    // Prefer revoking the refresh token; fall back to the ID token.
    let token_to_revoke = tokens.refresh_token.as_deref().unwrap_or(&tokens.id_token);

    if let Err(e) = oidc::revoke_token(revocation_endpoint, client_id, token_to_revoke).await {
        warn!(error = %e, "token revocation failed (best-effort, continuing)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn expand_tilde_with_home() {
        let result = expand_token_cache_path("~/.config/crab/tokens/");
        assert!(!result.as_os_str().is_empty());
    }

    #[test]
    fn expand_tilde_without_tilde() {
        let result = expand_token_cache_path("/absolute/path");
        assert_eq!(result, PathBuf::from("/absolute/path"));
    }
}
