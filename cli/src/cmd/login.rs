//! `crab storage auth login` — authenticate against a corporate identity provider.

use std::io::IsTerminal;
use tracing::{debug, warn};

use crate::audit::{AuditEvent, AuditOutcome, NewAuditEvent, append_event, default_log_path};
use crate::auth::oidc;
use crate::core::config::{AuthProvider, Config};
use crate::core::error::{CrabError, Result};
use crab_auth::token_cache::{TokenCache, expand_token_cache_path};

/// Sign in to the selected storage provider using OIDC.
pub async fn run_login(
    provider_override: Option<String>,
    headless: bool,
    config: &Config,
) -> Result<()> {
    let provider = resolve_provider(provider_override, config.auth.provider)?;

    validate_login_provider(provider)?;

    let issuer_url = config
        .auth
        .issuer_url
        .as_deref()
        .ok_or_else(|| CrabError::Configuration {
            key: "auth.issuer_url".into(),
            origin: "issuer_url is required for OIDC login".into(),
        })?;
    let client_id = config
        .auth
        .client_id
        .as_deref()
        .ok_or_else(|| CrabError::Configuration {
            key: "auth.client_id".into(),
            origin: "client_id is required for OIDC login".into(),
        })?;

    debug!(provider = %provider, issuer_url = %issuer_url, "starting login flow");

    let discovery = oidc::discover(issuer_url).await?;

    let use_device_code = headless || !std::io::stderr().is_terminal();
    let tokens = if use_device_code {
        debug!("using device code flow (headless or non-TTY)");
        oidc::device_code_flow(&discovery, client_id, &config.auth.scopes).await?
    } else {
        debug!("using authorization code flow (desktop)");
        oidc::authorization_code_flow(&discovery, client_id, &config.auth.scopes).await?
    };

    let cache_dir = expand_token_cache_path(&config.auth.token_cache_path);
    let cache = TokenCache::new(cache_dir)?;
    let provider_name = provider.as_str();
    cache.store(
        provider_name,
        &tokens.id_token,
        tokens.refresh_token.as_deref(),
    )?;

    let identity = TokenCache::parse_identity(&tokens.id_token)?;
    let display_name = identity.email.as_deref().unwrap_or(&identity.subject);
    eprintln!("Authenticated as {display_name} ({provider_name})");
    if let Err(err) = record_login_audit(
        provider_name,
        display_name,
        issuer_url,
        if use_device_code {
            "device_code"
        } else {
            "authorization_code"
        },
        &config.auth.scopes,
    ) {
        warn!(%err, "failed to append auth login audit event");
    }
    if let Err(err) = record_auth_grant_audit(
        provider_name,
        display_name,
        issuer_url,
        if use_device_code {
            "device_code"
        } else {
            "authorization_code"
        },
        &config.auth.scopes,
    ) {
        warn!(%err, "failed to append auth grant audit event");
    }

    Ok(())
}

fn record_login_audit(
    provider: &str,
    actor: &str,
    issuer_url: &str,
    flow: &str,
    scopes: &str,
) -> Result<()> {
    let event = AuditEvent::new(NewAuditEvent {
        operation: "auth.login".to_owned(),
        outcome: AuditOutcome::Success,
        actor: Some(actor.to_owned()),
        repository: None,
        details: serde_json::json!({
            "provider": provider,
            "issuer_url": issuer_url,
            "flow": flow,
            "scopes": scopes,
        }),
    });
    append_event(&default_log_path(), &event)
}

fn record_auth_grant_audit(
    provider: &str,
    actor: &str,
    issuer_url: &str,
    grant_type: &str,
    scopes: &str,
) -> Result<()> {
    let event = AuditEvent::new(NewAuditEvent {
        operation: "auth.grant".to_owned(),
        outcome: AuditOutcome::Success,
        actor: Some(actor.to_owned()),
        repository: None,
        details: serde_json::json!({
            "provider": provider,
            "issuer_url": issuer_url,
            "grant_type": grant_type,
            "scopes": scopes,
        }),
    });
    append_event(&default_log_path(), &event)
}

/// Resolve the effective auth provider from an optional CLI override.
fn resolve_provider(
    provider_override: Option<String>,
    configured: AuthProvider,
) -> Result<AuthProvider> {
    match provider_override {
        Some(name) => parse_provider(&name),
        None => Ok(configured),
    }
}

/// Parse a provider name string into an `AuthProvider`.
fn parse_provider(name: &str) -> Result<AuthProvider> {
    crab_auth::AuthProviderKind::parse(name).ok_or_else(|| CrabError::Configuration {
        key: "provider".into(),
        origin: format!("unknown auth provider: {name}"),
    })
}

/// Validate that the provider supports interactive login.
fn validate_login_provider(provider: AuthProvider) -> Result<()> {
    if provider.uses_token_cache() {
        return Ok(());
    }

    let origin = match provider {
        AuthProvider::Static => {
            "login is not needed for the 'static' provider — credentials come from environment variables"
        }
        AuthProvider::None => {
            "login is not needed for the 'none' provider — no authentication is configured"
        }
        _ => unreachable!("token-cache providers returned above"),
    };
    Err(CrabError::Configuration {
        key: "auth.provider".into(),
        origin: origin.into(),
    })
}

#[cfg(test)]
#[path = "login_tests.rs"]
mod tests;
