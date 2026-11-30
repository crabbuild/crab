use super::{context::LinkContext, dto::LinkStatus};
use crate::{
    auth::{
        AuthError, Authentication, FlowPurpose, Key, OAuthState, StoredFlow,
        state::flows::{FLOW_BYTES, FLOW_FORMAT, FLOW_KIND},
    },
    cells::{Address, directory::identities::linking},
};
use bytes::Bytes;
use crab_storage::StorageError;
use serde_json::Value;
use uuid::Uuid;

pub(super) fn locator(
    auth: &Authentication,
    account: Uuid,
    request: Uuid,
) -> Result<Key, AuthError> {
    let mut hash = blake3::Hasher::new_keyed(&auth.cursor_key());
    hash.update(b"crab account identity linking flow locator v1");
    hash.update(&serde_json::to_vec(&(account, request))?);
    Ok(*hash.finalize().as_bytes())
}
pub(super) async fn read(
    auth: &Authentication,
    key: Key,
) -> Result<Option<(StoredFlow, crab_storage::ETag)>, AuthError> {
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
    let value: Value = serde_json::from_slice(&bytes)?;
    if value.get("format").and_then(Value::as_u64) != Some(u64::from(FLOW_FORMAT)) {
        return Err(AuthError::Invalid);
    }
    let record: StoredFlow = serde_json::from_value(value)?;
    if record.state.key() != key || !matches!(&record.purpose, FlowPurpose::LinkIdentity(_)) {
        return Err(AuthError::Invalid);
    }
    Ok(Some((record, etag)))
}
pub(super) fn link(record: &StoredFlow) -> Result<&LinkContext, AuthError> {
    match &record.purpose {
        FlowPurpose::LinkIdentity(link) => Ok(link),
        _ => Err(AuthError::Invalid),
    }
}
pub(super) async fn replace(
    auth: &Authentication,
    expected: &OAuthState,
    record: StoredFlow,
    etag: crab_storage::ETag,
) -> Result<(), AuthError> {
    if record.state.key() != expected.key() {
        return Err(AuthError::Invalid);
    }
    let bytes = serde_json::to_vec(&record)?;
    if bytes.len() as u64 > FLOW_BYTES {
        return Err(AuthError::Invalid);
    }
    // Every caller loaded the exact current state and full captured intent.
    // CAS refuses stage adoption or overwriting a competing completed decision.
    auth.state
        .store
        .update(
            &auth.state.path(FLOW_KIND, &expected.key()),
            Bytes::from(bytes),
            etag,
        )
        .await
        .map_err(|error| match error {
            StorageError::StateConflict { .. } => AuthError::Invalid,
            error => AuthError::Storage(error),
        })?;
    Ok(())
}
pub(super) async fn result(
    auth: &Authentication,
    account: Uuid,
    request: Uuid,
) -> Result<Option<LinkStatus>, AuthError> {
    Ok(auth
        .state
        .cells
        .query::<linking::ReadLinkResult>(
            Address::Directory,
            None,
            linking::ResultQuery { account, request },
        )
        .await?
        .output
        .map(|output| match output {
            linking::Outcome::Applied { binding, .. } => LinkStatus::Linked {
                identity: binding.id,
            },
            linking::Outcome::IdentityUnavailable => LinkStatus::IdentityUnavailable,
        }))
}
