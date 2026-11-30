use super::{Context, Progress};
use crate::auth::{
    AuthError, Authentication, FlowPurpose, Key, OAuthState, StoredFlow,
    state::flows::{FLOW_BYTES, FLOW_FORMAT, FLOW_KIND},
};
use bytes::Bytes;
use crab_storage::{ETag, StorageError};
use uuid::Uuid;

pub(super) fn state(
    auth: &Authentication,
    account: Uuid,
    tenant: Uuid,
    request: Uuid,
) -> Result<OAuthState, AuthError> {
    if account.is_nil() || tenant.is_nil() || request.is_nil() {
        return Err(AuthError::Invalid);
    }
    let mut hash = blake3::Hasher::new_keyed(&auth.cursor_key());
    hash.update(b"crab tenant SSO flow locator v1\0");
    hash.update(&serde_json::to_vec(&(account, tenant, request))?);
    Ok(OAuthState::for_locator(*hash.finalize().as_bytes()))
}

pub(super) fn context(record: &StoredFlow) -> Result<&Context, AuthError> {
    match &record.purpose {
        FlowPurpose::TenantSso(value) => Ok(value),
        _ => Err(AuthError::Invalid),
    }
}

pub(super) async fn read(
    auth: &Authentication,
    key: Key,
) -> Result<Option<(StoredFlow, ETag)>, AuthError> {
    let (bytes, etag) = match auth
        .state
        .store
        .get_with_etag_bounded(&auth.state.path(FLOW_KIND, &key), FLOW_BYTES)
        .await
    {
        Ok(value) => value,
        Err(StorageError::NotFound { .. }) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    if value.get("format").and_then(serde_json::Value::as_u64) != Some(u64::from(FLOW_FORMAT)) {
        return Err(AuthError::Invalid);
    }
    let record: StoredFlow = serde_json::from_value(value)?;
    let saved = context(&record)?;
    saved
        .candidate
        .validate_shape()
        .map_err(|_| AuthError::Invalid)?;
    if record.nonce.is_empty()
        || record.nonce.len() > 1024
        || !(43..=128).contains(&record.verifier.len())
        || !record
            .verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
    {
        return Err(AuthError::Invalid);
    }
    if record.state.key() != key
        || state(
            auth,
            saved.candidate.parent.account,
            saved.candidate.tenant,
            saved.candidate.request,
        )?
        .key()
            != key
    {
        return Err(AuthError::Invalid);
    }
    if let Progress::Committing { input, .. } = &saved.progress
        && (input.candidate != saved.candidate || input.actor != saved.candidate.parent.account)
    {
        return Err(AuthError::Invalid);
    }
    Ok(Some((record, etag)))
}

pub(super) async fn replace(
    auth: &Authentication,
    record: &StoredFlow,
    etag: ETag,
) -> Result<(), AuthError> {
    let bytes = serde_json::to_vec(record)?;
    if bytes.len() as u64 > FLOW_BYTES {
        return Err(AuthError::Invalid);
    }
    auth.state
        .store
        .update(
            &auth.state.path(FLOW_KIND, &record.state.key()),
            Bytes::from(bytes),
            etag,
        )
        .await
        .map_err(|error| match error {
            StorageError::StateConflict { .. } => AuthError::AccountChanged,
            error => AuthError::Storage(error),
        })?;
    Ok(())
}
