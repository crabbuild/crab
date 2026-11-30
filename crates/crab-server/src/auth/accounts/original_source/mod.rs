use super::{AuthError, AuthState, Authentication, validate_subject};
use crate::{
    auth::{Key, connections::ClientConfig, now_epoch},
    cells::{
        Address,
        directory::{
            AccountsExist, IdentityKey,
            connections::platform::GetDraft,
            identities::{
                Identity,
                preparation::{Progress, Status as PreparationStatus},
            },
        },
    },
};
use bytes::Bytes;
use crab_storage::StorageError;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const FORMAT: u32 = 1;
const MAX_VERSION: u64 = 9_007_199_254_740_991;
// URL and mounted-reference limits count characters. Their UTF-8 bytes,
// operator reason and JSON framing must fit the same writer/reader envelope.
const MAX_BYTES: u64 = 128 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Qualification {
    format: u32,
    source: String,
    connection: Uuid,
    connection_version: u64,
    client: ClientConfig,
    preparation_digest: Key,
    actor: Uuid,
    reason: String,
    created_at: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    expected_source: String,
    expected_preparation_digest: Key,
    connection: Uuid,
    actor: Uuid,
    reason: String,
    writers_drained: bool,
}

#[derive(Serialize)]
pub(crate) struct Inspection {
    source: String,
    preparation: Option<Progress>,
    preparation_digest: Option<Key>,
    qualification: Option<Qualification>,
    qualified: bool,
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Qualification {
    fn valid(&self) -> bool {
        self.format == FORMAT
            && valid_digest(&self.source)
            && !self.connection.is_nil()
            && (1..=MAX_VERSION).contains(&self.connection_version)
            && self.client.validate().is_ok()
            && !self.actor.is_nil()
            && crate::catalog::identity::valid_reason(&self.reason)
            && self.created_at > 0
    }

    fn matches(&self, source: &str, progress: &Progress, digest: &Key) -> bool {
        self.source == source
            && self.connection == progress.connection
            && self.connection_version == progress.connection_version
            && self.client == progress.client
            && self.preparation_digest == *digest
    }
}

impl AuthState {
    fn original_source_path(&self) -> Path {
        Path::from(format!("{}/original-source.json", self.account_prefix))
    }

    fn lifecycle_source(&self) -> Result<String, AuthError> {
        let namespaces = [
            &self.prefix,
            &self.account_prefix,
            &self.retained_account_prefix,
            &self.scim_prefix,
            &self.logout_prefix,
        ];
        let mut target = None;
        for prefix in namespaces {
            let path = Path::from(prefix.as_str());
            if path.as_ref() != prefix.as_str() {
                return Err(AuthError::OriginalSourceMismatch);
            }
            let current = self
                .store
                .read_prefix_target_identity(&path)
                .ok_or(AuthError::OriginalSourceMismatch)?;
            if target.is_some_and(|target| target != current) {
                return Err(AuthError::OriginalSourceMismatch);
            }
            target = Some(current);
        }
        let identity = self.store.bucket_identity();
        Ok(blake3::Hash::from_bytes(blake3::derive_key(
            "crab original lifecycle namespace source v1",
            &serde_json::to_vec(&(
                target,
                identity.cloud,
                &identity.host,
                &identity.container,
                namespaces,
                &self.original_client,
            ))?,
        ))
        .to_hex()
        .to_string())
    }

    async fn load_original_source(&self) -> Result<Option<Qualification>, AuthError> {
        match self
            .store
            .get_with_etag_bounded(&self.original_source_path(), MAX_BYTES)
            .await
        {
            Ok((bytes, _)) => {
                let record: Qualification = serde_json::from_slice(&bytes)?;
                if !record.valid() {
                    return Err(AuthError::OriginalSourceMismatch);
                }
                Ok(Some(record))
            }
            Err(StorageError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn prepared_original(&self) -> Result<Progress, AuthError> {
        self.cells
            .query::<PreparationStatus>(Address::Directory, None, ())
            .await?
            .output
            .ok_or(AuthError::PreparationRequired)
    }

    async fn validate_original_draft(&self, progress: &Progress) -> Result<Key, AuthError> {
        if !progress.complete {
            return Err(AuthError::PreparationRequired);
        }
        let digest = progress.completed_digest()?;
        if progress.client != self.original_client {
            return Err(AuthError::OriginalSourceMismatch);
        }
        // SCIM is an installation connector. Stopping browser login or retiring
        // a user's binding must never prevent deactivation or pre-login provisioning.
        let draft = self
            .cells
            .query::<GetDraft>(Address::Directory, None, progress.connection)
            .await?
            .output
            .ok_or(AuthError::OriginalSourceMismatch)?;
        if draft.client != self.original_client || draft.version < progress.connection_version {
            return Err(AuthError::OriginalSourceMismatch);
        }
        Ok(digest)
    }

    pub(in crate::auth) async fn original_namespace(
        &self,
        progress: &Progress,
    ) -> Result<(), AuthError> {
        let source = self.lifecycle_source()?;
        let digest = self.validate_original_draft(progress).await?;
        let record = self
            .load_original_source()
            .await?
            .ok_or(AuthError::PreparationRequired)?;
        if !record.matches(&source, progress, &digest) {
            return Err(AuthError::OriginalSourceMismatch);
        }
        Ok(())
    }

    pub(in crate::auth) async fn validate_original_identity(
        &self,
        identity: &Identity,
    ) -> Result<(), AuthError> {
        identity
            .identity
            .validate()
            .map_err(|_| AuthError::Invalid)?;
        let progress = self.prepared_original().await?;
        self.original_namespace(&progress).await?;
        if identity.connection != progress.connection
            || identity.identity.issuer != progress.client.issuer()
        {
            return Err(AuthError::Invalid);
        }
        Ok(())
    }

    pub(super) async fn original_identity(&self, subject: &str) -> Result<Identity, AuthError> {
        validate_subject(subject)?;
        let progress = self.prepared_original().await?;
        self.original_namespace(&progress).await?;
        Ok(Identity {
            connection: progress.connection,
            identity: IdentityKey {
                issuer: progress.client.issuer().into(),
                subject: subject.into(),
            },
        })
    }
}

impl Authentication {
    pub(crate) async fn original_source_status(&self) -> Result<Inspection, AuthError> {
        let source = self.state.lifecycle_source()?;
        let preparation = self
            .state
            .cells
            .query::<PreparationStatus>(Address::Directory, None, ())
            .await?
            .output;
        let digest = match preparation.as_ref().filter(|progress| progress.complete) {
            Some(progress) => Some(self.state.validate_original_draft(progress).await?),
            None => None,
        };
        let qualification = self.state.load_original_source().await?;
        let qualified = match (&qualification, &preparation, &digest) {
            (Some(record), Some(progress), Some(digest)) => {
                record.matches(&source, progress, digest)
            }
            _ => false,
        };
        Ok(Inspection {
            source,
            preparation,
            preparation_digest: digest,
            qualification,
            qualified,
        })
    }

    pub(crate) async fn qualify_original_source(
        &self,
        input: Input,
    ) -> Result<Qualification, AuthError> {
        if !input.writers_drained
            || input.actor.is_nil()
            || !crate::catalog::identity::valid_reason(&input.reason)
        {
            return Err(AuthError::Invalid);
        }
        let present = self
            .state
            .cells
            .query::<AccountsExist>(Address::Directory, None, vec![input.actor])
            .await?
            .output;
        if present.as_slice() != [true] {
            return Err(AuthError::AccountMissing);
        }
        // Reuse the existing retained lifecycle inventory. This association is
        // one immutable namespace owner, not another readiness or copy protocol.
        if !self.accounts_admitted().await? {
            return Err(AuthError::PreparationRequired);
        }
        let source = self.state.lifecycle_source()?;
        let progress = self.state.prepared_original().await?;
        let digest = self.state.validate_original_draft(&progress).await?;
        if source != input.expected_source
            || digest != input.expected_preparation_digest
            || input.connection != progress.connection
        {
            return Err(AuthError::OriginalSourceMismatch);
        }
        if let Some(record) = self.state.load_original_source().await? {
            if !record.matches(&source, &progress, &digest) {
                return Err(AuthError::OriginalSourceMismatch);
            }
            if record.actor != input.actor || record.reason != input.reason {
                return Err(AuthError::AccountChanged);
            }
            return Ok(record);
        }
        let record = Qualification {
            format: FORMAT,
            source,
            connection: progress.connection,
            connection_version: progress.connection_version,
            client: progress.client,
            preparation_digest: digest,
            actor: input.actor,
            reason: input.reason,
            created_at: now_epoch()?,
        };
        let bytes = serde_json::to_vec(&record)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(AuthError::Invalid);
        }
        let write = self
            .state
            .store
            .create_strict(&self.state.original_source_path(), Bytes::from(bytes))
            .await;
        match write {
            Ok(()) => Ok(record),
            Err(StorageError::StateConflict { .. }) => {
                let saved = self
                    .state
                    .load_original_source()
                    .await?
                    .ok_or(AuthError::OriginalSourceMismatch)?;
                if saved.source != record.source
                    || saved.connection != record.connection
                    || saved.connection_version != record.connection_version
                    || saved.client != record.client
                    || saved.preparation_digest != record.preparation_digest
                {
                    return Err(AuthError::OriginalSourceMismatch);
                }
                if saved.actor != record.actor || saved.reason != record.reason {
                    return Err(AuthError::AccountChanged);
                }
                Ok(saved)
            }
            Err(error) => Err(error.into()),
        }
    }
}

#[cfg(test)]
mod tests;
