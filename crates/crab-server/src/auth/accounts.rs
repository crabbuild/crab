use bytes::Bytes;
use crab_storage::{ETag, StorageError};
use object_store::path::Path as ObjectPath;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{AuthError, AuthState, Authentication};

pub(crate) mod preparation;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountState {
    pub(crate) revision: u64,
    pub(crate) suspended: bool,
}

// Provisioning belongs to its original client identity, not to every identity
// linked to the account. Operator suspension is independently account-wide.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProvisioningState {
    revision: u64,
    managed: Option<Managed>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Managed {
    pub(super) id: Uuid,
    pub(super) version: u64,
    pub(super) active: bool,
}

impl ProvisioningState {
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn managed(&self) -> bool {
        self.managed.is_some()
    }

    pub(crate) fn suspended(&self, required: bool) -> bool {
        self.managed.map_or(required, |managed| !managed.active)
    }
}

impl Authentication {
    pub(crate) fn requires_provisioning(&self) -> bool {
        self.state.require_provisioning
    }

    pub(crate) async fn account_state(&self, account: Uuid) -> Result<AccountState, AuthError> {
        self.state.account_state(account).await
    }

    pub(crate) async fn account_suspended(
        &self,
        account: Uuid,
        issuer: &str,
        subject: &str,
    ) -> Result<bool, AuthError> {
        let (account, provisioning) = tokio::try_join!(
            self.state.account_state(account),
            self.state.provisioning_state(issuer, subject),
        )?;
        Ok(account.suspended || provisioning.suspended(self.state.require_provisioning))
    }

    pub(crate) async fn set_account_suspended(
        &self,
        account: Uuid,
        expected_revision: u64,
        suspended: bool,
    ) -> Result<AccountState, AuthError> {
        self.state.require_accounts_prepared()?;
        if account.is_nil() {
            return Err(AuthError::Invalid);
        }
        let path = self.state.account_path(account);
        let (mut current, etag) = self.state.read_record::<AccountState>(&path).await?;
        if current.revision == 0 && current.suspended {
            return Err(AuthError::Invalid);
        }
        if current.revision != expected_revision {
            return Err(AuthError::AccountChanged);
        }
        if current.suspended != suspended {
            current.revision = current.revision.checked_add(1).ok_or(AuthError::Invalid)?;
            current.suspended = suspended;
            self.state.write_record(&path, &current, etag).await?;
        }
        Ok(current)
    }

    pub(crate) async fn provisioning_state(
        &self,
        subject: &str,
    ) -> Result<ProvisioningState, AuthError> {
        self.state.provisioning_state(self.issuer(), subject).await
    }

    pub(super) async fn apply_managed(
        &self,
        subject: &str,
        managed: Managed,
    ) -> Result<(), AuthError> {
        self.state.require_accounts_prepared()?;
        validate_subject(subject)?;
        if managed.id.is_nil() || managed.version == 0 {
            return Err(AuthError::Invalid);
        }
        let path = self.state.provisioning_path(self.issuer(), subject);
        for _ in 0..8 {
            let (mut current, etag) = self.state.read_record::<ProvisioningState>(&path).await?;
            if let Some(previous) = current.managed {
                if previous.id != managed.id {
                    return Err(AuthError::Invalid);
                }
                if previous.version >= managed.version {
                    return Ok(());
                }
            }
            if current
                .managed
                .is_none_or(|old| old.active != managed.active)
            {
                current.revision = current.revision.checked_add(1).ok_or(AuthError::Invalid)?;
            }
            current.managed = Some(managed);
            match self.state.write_record(&path, &current, etag).await {
                Err(AuthError::AccountChanged) => continue,
                result => return result,
            }
        }
        Err(AuthError::AccountChanged)
    }
}

impl AuthState {
    fn require_accounts_prepared(&self) -> Result<(), AuthError> {
        if !self
            .accounts_prepared
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(AuthError::PreparationRequired);
        }
        Ok(())
    }

    pub(super) async fn account_state(&self, account: Uuid) -> Result<AccountState, AuthError> {
        self.require_accounts_prepared()?;
        if account.is_nil() {
            return Err(AuthError::Invalid);
        }
        self.read_account(&self.account_path(account)).await
    }

    pub(super) fn account_path(&self, account: Uuid) -> ObjectPath {
        ObjectPath::from(format!("{}/{}.json", self.account_prefix, account))
    }

    pub(super) fn provisioning_path(&self, issuer: &str, subject: &str) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/identity-lifecycle/{}",
            self.prefix,
            identity_hash(issuer, subject)
        ))
    }

    pub(super) async fn provisioning_state(
        &self,
        issuer: &str,
        subject: &str,
    ) -> Result<ProvisioningState, AuthError> {
        self.require_accounts_prepared()?;
        validate_subject(subject)?;
        self.read_provisioning(&self.provisioning_path(issuer, subject))
            .await
    }

    pub(super) async fn read_account(&self, path: &ObjectPath) -> Result<AccountState, AuthError> {
        self.require_accounts_prepared()?;
        let state = self.read_record::<AccountState>(path).await?.0;
        if state.revision == 0 && state.suspended {
            return Err(AuthError::Invalid);
        }
        Ok(state)
    }

    pub(super) async fn read_provisioning(
        &self,
        path: &ObjectPath,
    ) -> Result<ProvisioningState, AuthError> {
        self.require_accounts_prepared()?;
        let state = self.read_record::<ProvisioningState>(path).await?.0;
        if state.managed.is_some_and(|managed| {
            managed.id.is_nil() || managed.version == 0 || state.revision == 0
        }) {
            return Err(AuthError::Invalid);
        }
        Ok(state)
    }

    async fn read_record<T: serde::de::DeserializeOwned + Default>(
        &self,
        path: &ObjectPath,
    ) -> Result<(T, Option<ETag>), AuthError> {
        match self.store.get_with_etag_bounded(path, 1024).await {
            Ok((body, etag)) => Ok((serde_json::from_slice(&body)?, Some(etag))),
            Err(StorageError::NotFound { .. }) => Ok((T::default(), None)),
            Err(error) => Err(error.into()),
        }
    }

    async fn write_record<T: Serialize>(
        &self,
        path: &ObjectPath,
        next: &T,
        etag: Option<ETag>,
    ) -> Result<(), AuthError> {
        let body = Bytes::from(serde_json::to_vec(next)?);
        let write = match etag {
            Some(etag) => self.store.update(path, body, etag).await.map(drop),
            None => self.store.create_strict(path, body).await,
        };
        match write {
            Ok(()) => Ok(()),
            Err(StorageError::StateConflict { .. }) => Err(AuthError::AccountChanged),
            Err(error) => Err(error.into()),
        }
    }
}

fn identity_hash(issuer: &str, subject: &str) -> String {
    let mut digest = blake3::Hasher::new_derive_key("crab account state v1");
    digest.update(&(issuer.len() as u64).to_le_bytes());
    digest.update(issuer.as_bytes());
    digest.update(subject.as_bytes());
    digest.finalize().to_hex().to_string()
}

fn validate_subject(subject: &str) -> Result<(), AuthError> {
    if subject.is_empty() || subject.chars().count() > 1024 || subject.chars().any(char::is_control)
    {
        return Err(AuthError::Invalid);
    }
    Ok(())
}
