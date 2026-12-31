use std::{path::Path, time::Duration};

use serde::de::DeserializeOwned;

use super::ProviderError;

const MAX_RESPONSE: usize = 2 * 1024 * 1024;

/// A provider API client that never repeats a request on its own: a repeated
/// create would start a second build.
pub(super) fn client() -> crate::Result<reqwest::Client> {
    build(reqwest::Client::builder())
}

pub(super) fn managed_client(private: bool) -> crate::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder().no_proxy();
    if !private {
        builder = builder.dns_resolver(std::sync::Arc::new(
            crate::server::webhooks::PublicDnsResolver,
        ));
    }
    build(builder)
}

fn build(builder: reqwest::ClientBuilder) -> crate::Result<reqwest::Client> {
    builder
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .user_agent("crab-server")
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| crate::Error::Config("CI provider HTTP client could not be configured"))
}

/// Separates refusals from outcomes worth asking about again.
pub(super) fn status(response: &reqwest::Response) -> Result<(), ProviderError> {
    let status = response.status();
    // GitHub reports secondary rate limits as 403 with a retry hint.
    let limited = status == reqwest::StatusCode::FORBIDDEN
        && (response.headers().contains_key("retry-after")
            || response
                .headers()
                .get("x-ratelimit-remaining")
                .is_some_and(|value| value == "0"));
    if status.is_client_error() && !limited && !matches!(status.as_u16(), 408 | 429) {
        return Err(ProviderError::Rejected);
    }
    if !status.is_success() {
        return Err(ProviderError::Unconfirmed);
    }
    Ok(())
}

/// Decodes a successful JSON reply of bounded size.
pub(super) async fn json<T: DeserializeOwned>(
    mut response: reqwest::Response,
) -> Result<T, ProviderError> {
    status(&response)?;
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ProviderError::Unconfirmed)?
    {
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE {
            return Err(ProviderError::Unconfirmed);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| ProviderError::Unconfirmed)
}

pub(super) async fn send<T: DeserializeOwned>(
    request: reqwest::RequestBuilder,
) -> Result<T, ProviderError> {
    let response = request
        .send()
        .await
        .map_err(|_| ProviderError::Unconfirmed)?;
    json(response).await
}

pub(super) fn valid_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 1024 && token.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Reads the API token an operator stored for a binding.
pub(super) async fn token_file(path: &Path) -> crate::Result<String> {
    let token = tokio::fs::read_to_string(path)
        .await
        .map_err(|_| crate::Error::Config("CI token file could not be read"))?;
    let token = token.trim();
    if !valid_token(token) {
        return Err(crate::Error::Config(
            "CI token file contains an invalid token",
        ));
    }
    Ok(token.into())
}
