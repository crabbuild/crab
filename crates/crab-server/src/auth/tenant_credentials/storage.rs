use super::dto::ApprovalRequest;
use crate::{
    auth::{AuthError, Authentication, Key},
    cells::{MutationIdentity, tenant::credentials::personal::AuthorizeInput},
};
use crab_storage::{ETag, StorageError};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const KIND: &str = "tenant-personal-approval-intents-v1";
const BYTES: u64 = 256 * 1024;
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Pending {
    pub format: u32,
    pub input: Box<AuthorizeInput>,
    pub mutation: MutationIdentity,
}
impl Pending {
    pub fn validate(&self) -> Result<(), AuthError> {
        let candidate = &self.input.candidate;
        candidate.validate_shape()?;
        if self.format != 1
            || self.input.actor != candidate.parent.account
            || !crate::catalog::identity::valid_reason(&self.input.reason)
            || self.expires_at() <= candidate.requested_at
            || self.mutation.request_id.is_nil()
            || self.mutation.issued_at_ms <= 0
            || self.mutation.expires_at_ms <= self.mutation.issued_at_ms
        {
            return Err(AuthError::Invalid);
        }
        Ok(())
    }
    pub fn expires_at(&self) -> u64 {
        self.input
            .candidate
            .parent
            .expires_at
            .min(self.input.candidate.sso.expires_at)
            .min(self.input.candidate.expires_at)
    }
    pub fn request(&self) -> ApprovalRequest {
        let c = &self.input.candidate;
        ApprovalRequest {
            request_id: c.request,
            credential: c.credential.credential,
            ceiling: c.ceiling,
            expires_at: c.expires_at,
            reason: self.input.reason.clone(),
        }
    }
}
pub(super) fn locator(
    auth: &Authentication,
    account: Uuid,
    tenant: Uuid,
    request: Uuid,
) -> Result<Key, AuthError> {
    if account.is_nil() || tenant.is_nil() || request.is_nil() {
        return Err(AuthError::Invalid);
    }
    let mut digest = blake3::Hasher::new_keyed(&auth.cursor_key());
    digest.update(b"crab tenant personal credential approval locator v1\0");
    digest.update(&serde_json::to_vec(&(account, tenant, request))?);
    Ok(*digest.finalize().as_bytes())
}
pub(super) fn path(
    auth: &Authentication,
    account: Uuid,
    tenant: Uuid,
    request: Uuid,
) -> Result<object_store::path::Path, AuthError> {
    Ok(auth
        .state
        .path(KIND, &locator(auth, account, tenant, request)?))
}
fn bytes(record: &Pending) -> Result<bytes::Bytes, AuthError> {
    record.validate()?;
    crate::auth::state::bounded_record(record, BYTES)
}
pub(super) async fn read(
    auth: &Authentication,
    account: Uuid,
    tenant: Uuid,
    request: Uuid,
) -> Result<Option<(Pending, ETag)>, AuthError> {
    let path = path(auth, account, tenant, request)?;
    let (bytes, etag) = match auth.state.store.get_with_etag_bounded(&path, BYTES).await {
        Ok(value) => value,
        Err(StorageError::NotFound { .. }) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let record: Pending = serde_json::from_slice(&bytes)?;
    record.validate()?;
    let c = &record.input.candidate;
    if c.tenant != tenant || c.parent.account != account || c.request != request {
        return Err(AuthError::Invalid);
    }
    Ok(Some((record, etag)))
}
pub(super) async fn create(auth: &Authentication, record: &Pending) -> Result<(), AuthError> {
    let c = &record.input.candidate;
    let path = path(auth, c.parent.account, c.tenant, c.request)?;
    auth.state
        .store
        .create_strict(&path, bytes(record)?)
        .await?;
    Ok(())
}
pub(super) async fn renew(
    auth: &Authentication,
    record: &Pending,
    etag: ETag,
) -> Result<(), AuthError> {
    let c = &record.input.candidate;
    let path = path(auth, c.parent.account, c.tenant, c.request)?;
    auth.state
        .store
        .update(&path, bytes(record)?, etag)
        .await
        .map_err(|error| match error {
            StorageError::StateConflict { .. } => AuthError::AccountChanged,
            error => error.into(),
        })?;
    Ok(())
}
