use crate::{
    auth::{AuthError, AuthState, STATE_CAS_ATTEMPTS},
    cells::{
        Address,
        directory::{
            connections::Owner,
            identities::{Binding, Identity, LookupIdentity, linking::SourceFence},
        },
    },
};
use bytes::Bytes;
use crab_storage::{ETag, StorageError};
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const MAX_BYTES: u64 = 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: u8,
    fence: SourceFence,
}

impl AuthState {
    fn link_proof_path(
        &self,
        account: Uuid,
        connection: Uuid,
        binding: Uuid,
    ) -> Result<Path, AuthError> {
        if account.is_nil() || connection.is_nil() || binding.is_nil() {
            return Err(AuthError::Invalid);
        }
        // Action-proof retirement must outlive the auth object's 24-hour TTL.
        let root = self
            .prefix
            .strip_suffix("/auth")
            .ok_or(AuthError::Invalid)?;
        Ok(Path::from(format!(
            "{root}/identity-link-proof-fences/{account}/{connection}/{binding}.json"
        )))
    }

    async fn read_link_proof(&self, path: &Path) -> Result<Option<(SourceFence, ETag)>, AuthError> {
        let (body, etag) = match self.store.get_with_etag_bounded(path, MAX_BYTES).await {
            Ok(value) => value,
            Err(StorageError::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let record: Record = serde_json::from_slice(&body)?;
        if record.format != 1
            || record.fence.generation.is_nil()
            || self.link_proof_path(
                record.fence.account,
                record.fence.connection,
                record.fence.binding,
            )? != *path
        {
            return Err(AuthError::Invalid);
        }
        Ok(Some((record.fence, etag)))
    }

    pub(in crate::auth) async fn begin_link_proof(
        &self,
        binding: &Binding,
    ) -> Result<SourceFence, AuthError> {
        if !binding.active || binding.owner != Owner::Platform {
            return Err(AuthError::Invalid);
        }
        let path =
            self.link_proof_path(binding.account, binding.identity.connection, binding.id)?;
        if let Some((fence, _)) = self.read_link_proof(&path).await? {
            return Ok(fence);
        }
        let fence = SourceFence {
            account: binding.account,
            connection: binding.identity.connection,
            binding: binding.id,
            generation: Uuid::now_v7(),
            revision: 0,
        };
        match self.store.create_strict(&path, encode(&fence)?).await {
            Ok(()) => Ok(fence),
            Err(StorageError::StateConflict { .. }) => self
                .read_link_proof(&path)
                .await?
                .map(|(fence, _)| fence)
                .ok_or(AuthError::Invalid),
            Err(error) => Err(error.into()),
        }
    }

    pub(in crate::auth) async fn validate_link_proof(
        &self,
        captured: &SourceFence,
    ) -> Result<(), AuthError> {
        let path = self.link_proof_path(captured.account, captured.connection, captured.binding)?;
        if self
            .read_link_proof(&path)
            .await?
            .as_ref()
            .map(|(current, _)| current)
            != Some(captured)
        {
            return Err(AuthError::Invalid);
        }
        Ok(())
    }

    pub(super) async fn retire_link_proof(&self, identity: &Identity) -> Result<(), AuthError> {
        let Some(binding) = self
            .cells
            .query::<LookupIdentity>(Address::Directory, None, identity.clone())
            .await?
            .output
        else {
            return Ok(());
        };
        // The immutable index also reserves inactive bindings. Retirement never
        // enrolls, reactivates, or borrows a same-claims connection's authority.
        if binding.identity != *identity || binding.owner != Owner::Platform {
            return Err(AuthError::Invalid);
        }
        let path = self.link_proof_path(binding.account, identity.connection, binding.id)?;
        for attempt in 0..STATE_CAS_ATTEMPTS {
            let (fence, etag) = match self.read_link_proof(&path).await? {
                Some((mut fence, etag)) => {
                    fence.revision = fence.revision.checked_add(1).ok_or(AuthError::Invalid)?;
                    (fence, Some(etag))
                }
                None => (
                    SourceFence {
                        account: binding.account,
                        connection: identity.connection,
                        binding: binding.id,
                        generation: Uuid::now_v7(),
                        revision: 1,
                    },
                    None,
                ),
            };
            let bytes = encode(&fence)?;
            let result = match etag {
                Some(etag) => self.store.update(&path, bytes, etag).await.map(|_| ()),
                None => self.store.create_strict(&path, bytes).await,
            };
            match result {
                Ok(()) => return Ok(()),
                Err(StorageError::StateConflict { .. }) if attempt + 1 < STATE_CAS_ATTEMPTS => {
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(AuthError::Invalid)
    }
}

fn encode(fence: &SourceFence) -> Result<Bytes, AuthError> {
    let body = serde_json::to_vec(&Record {
        format: 1,
        fence: fence.clone(),
    })?;
    if body.len() as u64 > MAX_BYTES {
        return Err(AuthError::Invalid);
    }
    Ok(Bytes::from(body))
}

#[cfg(test)]
mod tests;
