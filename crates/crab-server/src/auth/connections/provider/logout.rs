use super::resolution::callback;
use super::*;
use jsonwebtoken::{Algorithm, jwk::JwkSet};
use openidconnect::{IssuerUrl, core::CoreProviderMetadata};
use serde::de::DeserializeOwned;

pub(crate) struct LogoutVerification {
    pub keys: JwkSet,
    pub algorithms: Vec<Algorithm>,
}

pub(crate) async fn logout_verification(
    runtime: &RuntimeSnapshot,
    public_url: &Url,
) -> Result<LogoutVerification, AuthError> {
    runtime.validate().map_err(|_| AuthError::Invalid)?;
    if runtime.owner != Owner::Platform {
        return Err(AuthError::Disabled);
    }
    verification(runtime, public_url).await
}

pub(crate) async fn tenant_logout_verification(
    runtime: &RuntimeSnapshot,
    tenant: Uuid,
    public_url: &Url,
) -> Result<LogoutVerification, AuthError> {
    runtime.validate().map_err(|_| AuthError::Invalid)?;
    if tenant.is_nil() || runtime.owner != (Owner::Tenant { tenant }) {
        return Err(AuthError::Disabled);
    }
    verification(runtime, public_url).await
}

async fn verification(
    runtime: &RuntimeSnapshot,
    public_url: &Url,
) -> Result<LogoutVerification, AuthError> {
    let ClientConfig::Oidc { issuer, .. } = &runtime.evidence.client else {
        return Err(AuthError::Disabled);
    };
    let EffectiveEndpoints::Oidc { jwks_url, .. } = &runtime.evidence.endpoints else {
        return Err(AuthError::Invalid);
    };
    if callback(public_url, runtime.connection)?.as_str() != runtime.evidence.callback {
        return Err(AuthError::Invalid);
    }
    let issuer = IssuerUrl::new(issuer.clone()).map_err(AuthError::provider)?;
    let discovery = issuer
        .join(".well-known/openid-configuration")
        .map_err(AuthError::provider)?;
    let jwks = Url::parse(jwks_url).map_err(AuthError::provider)?;
    let allowed = [
        ("GET".into(), discovery.to_string()),
        ("GET".into(), jwks.to_string()),
    ]
    .into_iter()
    .collect();
    // Revocation uses public verification keys, not the OAuth client secret.
    // Secret rotation or an unavailable mount must not prevent signed logout.
    let network = network::Network::connection_test(
        runtime.owner,
        public_url,
        Some(allowed),
        &runtime.digest()?,
    )?;
    let metadata: CoreProviderMetadata = fetch(&network, &discovery).await?;
    if metadata.issuer() != &issuer || metadata.jwks_uri().url() != &jwks {
        return Err(AuthError::Invalid);
    }
    let algorithms = metadata
        .id_token_signing_alg_values_supported()
        .iter()
        .filter_map(|algorithm| {
            serde_json::to_value(algorithm)
                .ok()
                .and_then(|value| serde_json::from_value(value).ok())
        })
        .collect();
    // Preserve key_ops and unsupported siblings so root key selection can
    // reject ambiguous kids; the SDK's typed JWK round-trip loses that evidence.
    let keys = fetch(&network, &jwks).await?;
    Ok(LogoutVerification { keys, algorithms })
}

async fn fetch<T: DeserializeOwned>(network: &network::Network, url: &Url) -> Result<T, AuthError> {
    let request = axum::http::Request::builder()
        .uri(url.as_str())
        .header("accept", "application/json")
        .body(Vec::new())
        .map_err(AuthError::provider)?;
    let response = network.call(request).await?;
    if response.status() != axum::http::StatusCode::OK {
        return Err(AuthError::Invalid);
    }
    serde_json::from_slice(response.body()).map_err(AuthError::provider)
}
