//! Credential extraction from Crab Auth endpoint responses.

use std::time::SystemTime;

use crab_types::storage::StorageScope;
use serde::Deserialize;

use crate::cdn::CdnViewerGrant;
use crate::credentials::{AzureReadScope, AzureToken, CloudCredentials};
use crate::error::{AuthError, Result};

/// Parsed and locally validated `/v1/credentials` response from Crab Auth.
/// Debug output omits the provider-specific credential payload.
#[derive(Clone)]
pub struct CrabAuthCredentialResponse {
    /// Cloud provider selected by the auth server.
    pub provider: String,
    /// Provider-specific credential JSON.
    pub credentials: serde_json::Value,
    /// Expiration timestamp in the server wire format.
    pub expires_at: String,
    /// Permission labels returned by the auth server.
    pub permissions: Vec<String>,
    /// Optional path-scoped view storage route.
    pub storage_scope: Option<StorageScope>,
    /// Optional viewer grant negotiated by the requesting client.
    pub cdn: Option<CdnViewerGrant>,
}

impl std::fmt::Debug for CrabAuthCredentialResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrabAuthCredentialResponse")
            .field("provider", &self.provider)
            .field("expires_at", &self.expires_at)
            .field("permissions", &self.permissions)
            .field("storage_scope", &self.storage_scope)
            .finish_non_exhaustive()
    }
}

impl CrabAuthCredentialResponse {
    /// Constructs cloud credentials with a caller-parsed expiration time.
    pub fn cloud_credentials(&self, expires_at: SystemTime) -> Result<CloudCredentials> {
        credentials_from_response(&self.provider, &self.credentials, expires_at)
    }
}

#[derive(Deserialize)]
struct RawCredentialResponse {
    provider: String,
    credentials: serde_json::Value,
    expires_at: String,
    permissions: Vec<String>,
    storage_scope: Option<RawStorageScope>,
    cdn: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStorageScope {
    repo_prefix: String,
    global_prefix: String,
    source_repo: String,
    scope_hash: String,
}

/// Parses and validates a Crab Auth `/v1/credentials` response.
pub fn parse_credential_response(body: &str) -> Result<CrabAuthCredentialResponse> {
    let response: RawCredentialResponse = serde_json::from_str(body)
        .map_err(|source| AuthError::ParseCredentialResponse { source })?;
    let storage_scope = response
        .storage_scope
        .map(validate_storage_scope)
        .transpose()?;
    let cdn = response
        .cdn
        .map(|grant| CdnViewerGrant::parse(grant, &response.provider, storage_scope.as_ref()))
        .transpose()?;

    Ok(CrabAuthCredentialResponse {
        provider: response.provider,
        credentials: response.credentials,
        expires_at: response.expires_at,
        permissions: response.permissions,
        storage_scope,
        cdn,
    })
}

/// Constructs cloud credentials from a Crab Auth provider response.
pub fn credentials_from_response(
    provider: &str,
    credentials: &serde_json::Value,
    expires_at: SystemTime,
) -> Result<CloudCredentials> {
    match provider {
        "aws" => aws_credentials(credentials, expires_at, true),
        "s3" => aws_credentials(credentials, expires_at, false),
        "gcp" => gcp_credentials(credentials, expires_at),
        "azure" => azure_credentials(credentials, expires_at),
        other => invalid(format!(
            "unsupported provider in crab-auth response: {other}"
        )),
    }
}

fn aws_credentials(
    creds: &serde_json::Value,
    expires_at: SystemTime,
    require_session_token: bool,
) -> Result<CloudCredentials> {
    let access_key_id = string_field(creds, "access_key_id")?;
    let secret_access_key = string_field(creds, "secret_access_key")?;
    let session_token = optional_string_field(creds, "session_token");
    if require_session_token && session_token.is_none() {
        return invalid("crab-auth response missing credentials.session_token");
    }

    let region = optional_string_field(creds, "region").unwrap_or_else(|| "us-east-1".to_owned());

    Ok(CloudCredentials::Aws {
        access_key_id,
        secret_access_key,
        session_token,
        expires_at,
        region,
    })
}

fn gcp_credentials(creds: &serde_json::Value, expires_at: SystemTime) -> Result<CloudCredentials> {
    let access_token = string_field(creds, "access_token")?;

    Ok(CloudCredentials::Gcp {
        access_token,
        expires_at,
    })
}

fn azure_credentials(
    creds: &serde_json::Value,
    expires_at: SystemTime,
) -> Result<CloudCredentials> {
    if let (Some(write_sas), Some(write_prefix)) = (
        optional_string_field(creds, "write_sas_token"),
        optional_string_field(creds, "write_prefix"),
    ) {
        let account = string_field(creds, "storage_account")?;
        let read_sas_tokens = creds.get("read_sas_tokens").and_then(|v| v.as_array());
        if matches!(read_sas_tokens, Some(tokens) if tokens.is_empty()) {
            return invalid(
                "crab-auth response Azure protected credentials contain empty read scopes",
            );
        }

        let mut read_scopes = Vec::with_capacity(read_sas_tokens.map_or(0, Vec::len));
        for value in read_sas_tokens.into_iter().flatten() {
            let prefix = string_field(value, "prefix")?;
            let sas_token = string_field(value, "sas_token")?;
            read_scopes.push(AzureReadScope {
                prefix,
                token: AzureToken::Sas(sas_token),
            });
        }

        return Ok(CloudCredentials::AzureScoped {
            account,
            read_scopes,
            write_token: AzureToken::Sas(write_sas),
            write_prefix,
            expires_at,
        });
    }

    if let Some(sas) = optional_string_field(creds, "sas_token") {
        let account = string_field(creds, "storage_account")?;
        return Ok(CloudCredentials::Azure {
            account,
            token: AzureToken::Sas(sas),
            expires_at,
        });
    }

    if let Some(bearer) = optional_string_field(creds, "bearer_token") {
        let account = string_field(creds, "storage_account")?;
        return Ok(CloudCredentials::Azure {
            account,
            token: AzureToken::Bearer(bearer),
            expires_at,
        });
    }

    invalid("crab-auth response Azure credentials contain neither sas_token nor bearer_token")
}

fn string_field(creds: &serde_json::Value, field: &'static str) -> Result<String> {
    optional_string_field(creds, field).ok_or_else(|| {
        AuthError::InvalidCredentialResponse(format!(
            "crab-auth response missing credentials.{field}"
        ))
    })
}

fn optional_string_field(creds: &serde_json::Value, field: &'static str) -> Option<String> {
    creds
        .get(field)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn invalid<T>(message: impl Into<String>) -> Result<T> {
    Err(AuthError::InvalidCredentialResponse(message.into()))
}

fn validate_storage_scope(scope: RawStorageScope) -> Result<StorageScope> {
    validate_scope_component(&scope.repo_prefix, "storage_scope.repo_prefix")?;
    validate_scope_component(&scope.global_prefix, "storage_scope.global_prefix")?;
    validate_scope_component(&scope.source_repo, "storage_scope.source_repo")?;
    if scope.scope_hash.len() != 64 || !scope.scope_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return invalid("crab-auth response returned invalid storage_scope.scope_hash");
    }
    let expected_global = format!("{}/.crab", scope.repo_prefix.trim_matches('/'));
    if scope.global_prefix.trim_matches('/') != expected_global {
        return invalid("crab-auth response storage_scope.global_prefix did not match repo_prefix");
    }
    Ok(StorageScope {
        repo_prefix: scope.repo_prefix.trim_matches('/').to_owned(),
        global_prefix: scope.global_prefix.trim_matches('/').to_owned(),
        source_repo: scope.source_repo.trim_matches('/').to_owned(),
        scope_hash: scope.scope_hash.to_ascii_lowercase(),
    })
}

fn validate_scope_component(value: &str, field: &str) -> Result<()> {
    let trimmed = value.trim_matches('/');
    if trimmed.is_empty()
        || trimmed != value
        || value.trim() != value
        || value.contains("//")
        || value.chars().any(char::is_control)
        || trimmed
            .split('/')
            .any(|segment| matches!(segment, "" | "." | ".."))
    {
        return invalid(format!("crab-auth response returned invalid {field}"));
    }
    Ok(())
}

#[cfg(test)]
#[path = "credential_response_tests.rs"]
mod tests;
