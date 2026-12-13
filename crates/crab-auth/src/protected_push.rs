//! Shared protected-push protocol contracts.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::credential_response::credentials_from_response;
use crate::credentials::CloudCredentials;
use crate::error::{AuthError, Result};
use crab_coordination::write_coordinator::{CommitOutcome, PushTransactionState};

const PUSH_ID_HEX_LEN: usize = 32;
const ZERO_OID: &str = "0000000000000000000000000000000000000000";

/// One protected-push ref update authorized by Crab Auth.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PushRefUpdate {
    pub ref_name: String,
    pub old_oid: Option<String>,
    pub new_oid: String,
}

/// Response returned when Crab Auth prepares a protected push.
/// Debug output omits the provider-specific credential payload.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PushPrepareResponse {
    pub provider: String,
    pub credentials: serde_json::Value,
    pub expires_at: String,
    pub permissions: Vec<String>,
    pub push_id: String,
    pub upload_prefix: String,
}

impl std::fmt::Debug for PushPrepareResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushPrepareResponse")
            .field("provider", &self.provider)
            .field("expires_at", &self.expires_at)
            .field("permissions", &self.permissions)
            .field("push_id", &self.push_id)
            .field("upload_prefix", &self.upload_prefix)
            .finish_non_exhaustive()
    }
}

impl PushPrepareResponse {
    /// Converts provider-specific credential JSON into cloud credentials.
    pub fn cloud_credentials(&self, expires_at: SystemTime) -> Result<CloudCredentials> {
        credentials_from_response(&self.provider, &self.credentials, expires_at)
    }
}

/// Response returned after a protected push is finalized by Crab Auth.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PushFinalizeResponse {
    pub status: String,
    pub ref_updates: Vec<PushRefUpdate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coordinator_epoch: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub writer_region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_generation: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>)]
    pub commit_state: Option<PushTransactionState>,
}

impl PushFinalizeResponse {
    /// Builds the standard successful finalize response without coordinator metadata.
    #[must_use]
    pub fn updated(ref_updates: Vec<PushRefUpdate>) -> Self {
        Self {
            status: "updated".to_owned(),
            ref_updates,
            operation_id: None,
            coordinator_epoch: None,
            writer_region: None,
            manifest_generation: None,
            commit_state: None,
        }
    }

    /// Builds the standard successful finalize response from an optional coordinator outcome.
    #[must_use]
    pub fn updated_with_commit_outcome(
        ref_updates: Vec<PushRefUpdate>,
        outcome: Option<&CommitOutcome>,
    ) -> Self {
        let Some(outcome) = outcome else {
            return Self::updated(ref_updates);
        };

        Self {
            status: "updated".to_owned(),
            ref_updates,
            operation_id: Some(outcome.operation_id.clone()),
            coordinator_epoch: Some(outcome.coordinator_epoch),
            writer_region: Some(outcome.region.clone()),
            // Managed API v1 (release v1.2.4) requires this field. Capsules have
            // no manifest generation; retain the native zero value on this wire
            // contract until a versioned API can expose the consensus sequence.
            manifest_generation: Some(0),
            commit_state: Some(outcome.state),
        }
    }
}

/// Validates a protected-push prepare response as a shared auth protocol contract.
pub fn validate_push_prepare_response(
    repo_prefix: &str,
    response: &PushPrepareResponse,
) -> Result<()> {
    validate_push_prepare_permissions(&response.permissions)?;
    validate_push_prepare_scope(repo_prefix, &response.push_id, &response.upload_prefix)
}

/// Validates protected-push ref updates as a shared auth protocol contract.
///
/// Requires at least one update, unique ref names, branch-only refs, valid
/// SHA-1 object IDs, no deletions, and no no-op mutations.
pub fn validate_push_ref_updates(updates: &[PushRefUpdate]) -> Result<()> {
    if updates.is_empty() {
        return Err(AuthError::InvalidProtectedPushRefUpdates(
            "no ref updates".to_owned(),
        ));
    }

    let mut seen = std::collections::BTreeSet::new();
    for update in updates {
        validate_push_ref_update(update)?;
        if !seen.insert(update.ref_name.as_str()) {
            return Err(AuthError::InvalidProtectedPushRefUpdates(format!(
                "duplicate ref update: {}",
                update.ref_name
            )));
        }
    }

    Ok(())
}

/// Validates a protected-push finalize response as a shared auth protocol contract.
pub fn validate_push_finalize_response(response: &PushFinalizeResponse) -> Result<()> {
    if response.status != "updated" {
        return invalid_finalize_response("unexpected status");
    }
    validate_push_ref_updates(&response.ref_updates)?;

    let metadata_fields = [
        response.operation_id.is_some(),
        response.coordinator_epoch.is_some(),
        response.writer_region.is_some(),
        response.manifest_generation.is_some(),
        response.commit_state.is_some(),
    ];
    if metadata_fields.iter().any(|field| *field) && !metadata_fields.iter().all(|field| *field) {
        return invalid_finalize_response("partial active-active commit metadata");
    }

    // A successful finalize authorizes releasing the client's local payloads.
    // Pending or aborted coordinator state cannot attest remote publication.
    if let Some(state) = response.commit_state
        && !matches!(
            state,
            PushTransactionState::Committed | PushTransactionState::Materialized
        )
    {
        return invalid_finalize_response("active-active push has not committed");
    }

    if let Some(operation_id) = response.operation_id.as_deref()
        && operation_id.trim().is_empty()
    {
        return invalid_finalize_response("empty active-active operation_id");
    }
    if let Some(writer_region) = response.writer_region.as_deref()
        && writer_region.trim().is_empty()
    {
        return invalid_finalize_response("empty active-active writer_region");
    }

    Ok(())
}

/// Validates one protected-push ref update as a shared auth protocol contract.
pub fn validate_push_ref_update(update: &PushRefUpdate) -> Result<()> {
    if !update.ref_name.starts_with("refs/heads/") {
        return invalid_ref_update("non-branch ref update");
    }

    use bstr::ByteSlice;
    gix_validate::reference::name(update.ref_name.as_bytes().as_bstr())
        .map_err(|_| invalid_ref_update_error("invalid ref_name"))?;

    if let Some(old) = update.old_oid.as_deref() {
        validate_sha1(old, "old_oid")?;
    }
    validate_sha1(&update.new_oid, "new_oid")?;

    if update.new_oid == ZERO_OID {
        return invalid_ref_update("ref deletion is not allowed");
    }

    let new_oid = update.new_oid.to_ascii_lowercase();
    if normalize_optional_oid(update.old_oid.as_deref()).as_deref() == Some(new_oid.as_str()) {
        return invalid_ref_update("no-op ref updates are not allowed");
    }

    Ok(())
}

fn validate_push_prepare_scope(prefix: &str, push_id: &str, upload_prefix: &str) -> Result<()> {
    if !is_valid_push_id(push_id) {
        return invalid_prepare_response("invalid push_id");
    }

    let repo_prefix = prefix.trim_matches('/');
    if repo_prefix.is_empty() {
        return invalid_prepare_response("protected push requires a non-empty repo prefix");
    }

    let expected = format!("{repo_prefix}/staging/{push_id}");
    if upload_prefix.trim_matches('/') != expected {
        return invalid_prepare_response("upload_prefix outside the protected staging prefix");
    }

    Ok(())
}

fn validate_push_prepare_permissions(permissions: &[String]) -> Result<()> {
    let mut has_immutable_write = false;
    for permission in permissions {
        match permission.trim().to_ascii_lowercase().as_str() {
            "read" => return invalid_prepare_response("read permission"),
            "immutable-write" => has_immutable_write = true,
            "write" => return invalid_prepare_response("canonical write permission"),
            other => {
                return invalid_prepare_response(format!("unsupported permission: {other}"));
            }
        }
    }
    if !has_immutable_write {
        return invalid_prepare_response("missing immutable-write permission");
    }
    Ok(())
}

fn is_valid_push_id(push_id: &str) -> bool {
    push_id.len() == PUSH_ID_HEX_LEN
        && push_id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Normalizes an optional old object ID from protected-push ref updates.
#[must_use]
pub fn normalize_optional_oid(value: Option<&str>) -> Option<String> {
    let oid = value?.trim();
    if oid.is_empty() || oid == ZERO_OID {
        return None;
    }
    Some(oid.to_ascii_lowercase())
}

fn validate_sha1(value: &str, field: &str) -> Result<()> {
    if value.len() != 40 || !value.chars().all(|c| c.is_ascii_hexdigit()) {
        return invalid_ref_update(format!("invalid {field}: must be 40 hex characters"));
    }
    Ok(())
}

fn invalid_ref_update(message: impl Into<String>) -> Result<()> {
    Err(invalid_ref_update_error(message))
}

fn invalid_prepare_response(message: impl Into<String>) -> Result<()> {
    Err(AuthError::InvalidProtectedPushPrepareResponse(
        message.into(),
    ))
}

fn invalid_ref_update_error(message: impl Into<String>) -> AuthError {
    AuthError::InvalidProtectedPushRefUpdate(message.into())
}

fn invalid_finalize_response(message: impl Into<String>) -> Result<()> {
    Err(AuthError::InvalidProtectedPushFinalizeResponse(
        message.into(),
    ))
}

#[cfg(test)]
#[path = "protected_push_tests.rs"]
mod tests;
