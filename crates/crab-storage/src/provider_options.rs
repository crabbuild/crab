//! Shared object-store provider construction options.

use std::time::Duration;

use object_store::ClientOptions;
use object_store::aws::AmazonS3Builder;

/// Applies S3-compatible endpoint and addressing overrides from environment.
#[must_use]
pub fn apply_s3_env_overrides(builder: AmazonS3Builder) -> AmazonS3Builder {
    let mut builder = builder;
    if let Some(endpoint) = s3_endpoint_from_env() {
        builder = builder.with_endpoint(endpoint);
    }
    if let Some(virtual_hosted) = s3_virtual_hosted_style_from_env() {
        builder = builder.with_virtual_hosted_style_request(virtual_hosted);
    }
    builder
}

/// Reads the first non-empty S3 endpoint override from supported env vars.
#[must_use]
pub fn s3_endpoint_from_env() -> Option<String> {
    for key in [
        "AWS_ENDPOINT_URL_S3",
        "AWS_ENDPOINT_URL",
        "AWS_ENDPOINT",
        "ENDPOINT_URL",
        "ENDPOINT",
    ] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Reads S3 virtual-hosted-style override from supported env vars.
#[must_use]
pub fn s3_virtual_hosted_style_from_env() -> Option<bool> {
    for key in [
        "AWS_VIRTUAL_HOSTED_STYLE_REQUEST",
        "VIRTUAL_HOSTED_STYLE_REQUEST",
    ] {
        if let Ok(value) = std::env::var(key) {
            let normalized = value.trim().to_ascii_lowercase();
            return match normalized.as_str() {
                "1" | "true" | "yes" | "on" => Some(true),
                "0" | "false" | "no" | "off" => Some(false),
                _ => None,
            };
        }
    }
    None
}

/// Default HTTP client options applied to every object-store builder.
///
/// Respects `AWS_ALLOW_HTTP=true` so plain-HTTP endpoints such as local MinIO
/// continue to work after explicit client options are applied.
#[must_use]
pub fn default_client_options() -> ClientOptions {
    explicit_client_options(allow_http_from_env())
}

pub(crate) fn allow_http_from_env() -> bool {
    std::env::var("AWS_ALLOW_HTTP").is_ok_and(|v| v.eq_ignore_ascii_case("true") || v == "1")
}

pub(crate) fn explicit_client_options(allow_http: bool) -> ClientOptions {
    ClientOptions::new()
        .with_timeout(Duration::from_secs(300))
        .with_connect_timeout(Duration::from_secs(10))
        .with_allow_http(allow_http)
}

/// Parses a SAS token query string into key-value pairs for Azure builders.
#[must_use]
pub fn parse_sas_query_pairs(sas: &str) -> Vec<(String, String)> {
    let s = sas.strip_prefix('?').unwrap_or(sas);
    s.split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            Some((key.to_owned(), value.to_owned()))
        })
        .collect()
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]
#[path = "provider_options_tests.rs"]
mod tests;
