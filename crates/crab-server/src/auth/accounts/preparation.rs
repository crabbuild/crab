//! Explicit retained lifecycle cutover. Serving never reads or copies v1 records.
use super::{AccountState, Managed, ProvisioningState, identity_hash};
use crate::{
    app,
    auth::{AuthError, Authentication},
    cells::{
        Address,
        directory::{AccountsExist, IdentityKey, LookupAccounts},
    },
    server::Server,
};
use bytes::Bytes;
use crab_storage::{ETag, StorageError};
use futures_util::StreamExt;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::atomic::Ordering};
use uuid::Uuid;

const BATCH: usize = 8;
const MAX_VERSION: u64 = 9_007_199_254_740_991;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Original {
    revision: u64,
    suspended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    managed: Option<Managed>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mapping {
    identity: IdentityKey,
    account: Uuid,
    expected_digest: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Prepare {
    expected_source: String,
    actor: Uuid,
    reason: String,
    writers_drained: bool,
    mappings: Vec<Mapping>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    schema_version: u32,
    source: String,
    actor: Uuid,
    reason: String,
    mapping: Mapping,
    account: AccountState,
    provisioning: ProvisioningState,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    after: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct Entry {
    key: String,
    digest: String,
    preparation: &'static str,
    account: Option<Uuid>,
}

#[derive(Serialize)]
pub(crate) struct Page {
    scanned: u64,
    entries: Vec<Entry>,
    next: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Certificate {
    schema_version: u32,
    source: String,
    actor: Uuid,
    reason: String,
    revision: u64,
    count: u64,
    after: Option<String>,
    digest: String,
    captured: Option<String>,
    complete: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Certify {
    expected_source: String,
    expected_revision: u64,
    actor: Uuid,
    reason: String,
    writers_drained: bool,
}

#[derive(Serialize)]
pub(crate) struct Status {
    source: String,
    admitted: bool,
    certificate: Option<Certificate>,
    inventory: Page,
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl Authentication {
    fn account_source(&self) -> Result<String, AuthError> {
        let source = serde_json::to_vec(&(
            self.configured_client_for_import()?,
            self.state.require_provisioning,
        ))?;
        Ok(blake3::Hash::from_bytes(blake3::derive_key(
            "crab account lifecycle preparation source v1",
            &source,
        ))
        .to_hex()
        .to_string())
    }

    fn preparation_path(&self, suffix: &str) -> Path {
        Path::from(format!(
            "{}/preparation/{suffix}",
            self.state.account_prefix
        ))
    }

    fn receipt_path(&self, key: &str) -> Path {
        self.preparation_path(&format!("receipts/{key}.json"))
    }

    fn original_path(&self, key: &str) -> Path {
        Path::from(format!("{}/{key}", self.state.retained_account_prefix))
    }

    async fn original(&self, key: &str) -> Result<(Original, Bytes), AuthError> {
        if !valid_digest(key) {
            return Err(AuthError::Invalid);
        }
        let (bytes, _) = self
            .state
            .store
            .get_with_etag_bounded(&self.original_path(key), 1024)
            .await?;
        let original: Original = serde_json::from_slice(&bytes)?;
        if original.revision == 0
            || original
                .managed
                .is_some_and(|managed| managed.id.is_nil() || managed.version == 0)
        {
            return Err(AuthError::Invalid);
        }
        Ok((original, bytes))
    }

    async fn load_certificate(&self) -> Result<Option<(Certificate, ETag)>, AuthError> {
        match self
            .state
            .store
            .get_with_etag_bounded(&self.preparation_path("inventory.json"), 16 * 1024)
            .await
        {
            Ok((bytes, tag)) => {
                let value: Certificate = serde_json::from_slice(&bytes)?;
                if value.schema_version != 1
                    || !valid_digest(&value.source)
                    || !valid_digest(&value.digest)
                    || value.captured.as_ref().is_some_and(|v| !valid_digest(v))
                    || value.after.as_ref().is_some_and(|v| !valid_digest(v))
                    || value.actor.is_nil()
                    || !crate::catalog::identity::valid_reason(&value.reason)
                    || !(1..=MAX_VERSION).contains(&value.revision)
                    || value.count > MAX_VERSION
                    || (value.complete
                        && (value.after.is_some()
                            || value.captured.as_ref() != Some(&value.digest)))
                {
                    return Err(AuthError::Invalid);
                }
                Ok(Some((value, tag)))
            }
            Err(StorageError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) async fn accounts_admitted(&self) -> Result<bool, AuthError> {
        if let Some((certificate, _)) = self.load_certificate().await? {
            return Ok(certificate.source == self.account_source()? && certificate.complete);
        }
        // Even an unreadable or unknown retained key closes admission. Absence
        // of a mapping is never evidence that an operator hold did not exist.
        Ok(self
            .state
            .store
            .list_stream(&Path::from(self.state.retained_account_prefix.clone()))
            .next()
            .await
            .transpose()?
            .is_none())
    }

    pub(crate) async fn refresh_accounts_prepared(&self) -> bool {
        let ready = match self.accounts_admitted().await {
            Ok(ready) => ready,
            Err(error) => {
                tracing::warn!(
                    ?error,
                    "account lifecycle preparation could not be verified"
                );
                false
            }
        };
        self.state.accounts_prepared.store(ready, Ordering::Release);
        ready
    }

    pub(crate) fn close_accounts_preparation(&self) {
        self.state.accounts_prepared.store(false, Ordering::Release);
    }

    pub(crate) async fn account_preparation_status(
        &self,
        query: Query,
    ) -> Result<Status, AuthError> {
        let source = self.account_source()?;
        Ok(Status {
            inventory: self.inventory(&source, query, false).await?,
            admitted: self.accounts_admitted().await?,
            certificate: self.load_certificate().await?.map(|(value, _)| value),
            source,
        })
    }

    async fn inventory(
        &self,
        source: &str,
        query: Query,
        exact_target: bool,
    ) -> Result<Page, AuthError> {
        if query.after.as_ref().is_some_and(|key| !valid_digest(key)) {
            return Err(AuthError::Invalid);
        }
        let prefix = Path::from(self.state.retained_account_prefix.clone());
        let relative = format!("{prefix}/");
        let mut keys = BTreeMap::new();
        let mut scanned = 0u64;
        let mut stream = self.state.store.list_stream(&prefix);
        while let Some(metadata) = stream.next().await {
            let metadata = metadata?;
            let key = metadata
                .location
                .as_ref()
                .strip_prefix(&relative)
                .ok_or(AuthError::Invalid)?;
            if !valid_digest(key) {
                return Err(AuthError::Invalid);
            }
            scanned = scanned
                .checked_add(1)
                .filter(|v| *v <= MAX_VERSION)
                .ok_or(AuthError::Invalid)?;
            if query.after.as_deref().is_some_and(|after| key <= after) {
                continue;
            }
            // Providers need not list in key order. Keep only one sorted page.
            keys.insert(key.to_owned(), ());
            if keys.len() > BATCH + 1 {
                keys.pop_last();
            }
        }
        let next = if keys.len() > BATCH {
            keys.pop_last();
            keys.last_key_value().map(|(key, _)| key.clone())
        } else {
            None
        };
        let mut entries = Vec::with_capacity(keys.len());
        for key in keys.into_keys() {
            let (state, original) = self.original(&key).await?;
            let digest = blake3::hash(&original).to_hex().to_string();
            let receipt = self.read_receipt(&key).await?;
            let (preparation, account) = if let Some(receipt) = receipt {
                if receipt.source != source {
                    ("source_mismatch", Some(receipt.mapping.account))
                } else if receipt.mapping.expected_digest != digest {
                    ("source_changed", Some(receipt.mapping.account))
                } else if receipt.account
                    != (AccountState {
                        revision: state.revision,
                        suspended: state.suspended,
                    })
                    || receipt.provisioning
                        != (ProvisioningState {
                            revision: state.revision,
                            managed: state.managed,
                        })
                {
                    ("receipt_conflict", Some(receipt.mapping.account))
                } else if self.targets_match(&receipt, exact_target).await? {
                    ("prepared", Some(receipt.mapping.account))
                } else {
                    ("target_conflict", Some(receipt.mapping.account))
                }
            } else {
                ("unmapped", None)
            };
            entries.push(Entry {
                key,
                digest,
                preparation,
                account,
            });
        }
        Ok(Page {
            scanned,
            entries,
            next,
        })
    }

    async fn read_receipt(&self, key: &str) -> Result<Option<Receipt>, AuthError> {
        match self
            .state
            .store
            .get_with_etag_bounded(&self.receipt_path(key), 16 * 1024)
            .await
        {
            Ok((bytes, _)) => {
                let receipt: Receipt = serde_json::from_slice(&bytes)?;
                if receipt.schema_version != 1
                    || receipt.mapping.account.is_nil()
                    || identity_hash(
                        &receipt.mapping.identity.issuer,
                        &receipt.mapping.identity.subject,
                    ) != key
                    || !valid_digest(&receipt.mapping.expected_digest)
                    || !valid_digest(&receipt.source)
                    || receipt.actor.is_nil()
                    || !crate::catalog::identity::valid_reason(&receipt.reason)
                {
                    return Err(AuthError::Invalid);
                }
                Ok(Some(receipt))
            }
            Err(StorageError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn targets_match(&self, receipt: &Receipt, exact: bool) -> Result<bool, AuthError> {
        let paths = [
            self.state.account_path(receipt.mapping.account),
            self.state.provisioning_path(
                &receipt.mapping.identity.issuer,
                &receipt.mapping.identity.subject,
            ),
        ];
        let bodies = [
            serde_json::to_vec(&receipt.account)?,
            serde_json::to_vec(&receipt.provisioning)?,
        ];
        for (path, expected) in paths.into_iter().zip(bodies) {
            match self.state.store.get_with_etag_bounded(&path, 1024).await {
                Ok((actual, _)) if !exact || actual.as_ref() == expected => {}
                Ok(_) | Err(StorageError::NotFound { .. }) => return Ok(false),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(true)
    }

    pub(crate) async fn prepare_accounts(
        &self,
        server: &Server,
        input: Prepare,
    ) -> Result<Vec<Receipt>, AuthError> {
        let source = self.account_source()?;
        validate_operator(server, input.actor, &input.reason).await?;
        if source != input.expected_source
            || !input.writers_drained
            || input.mappings.is_empty()
            || input.mappings.len() > BATCH
        {
            return Err(AuthError::Invalid);
        }
        if self
            .load_certificate()
            .await?
            .is_some_and(|(certificate, _)| certificate.complete)
        {
            return Err(AuthError::AccountChanged);
        }
        self.close_accounts_preparation();
        let cells = server
            .cells()
            .ok_or_else(|| AuthError::Authority(Box::new(app::Error::CellUnavailable)))?;
        let identities = input
            .mappings
            .iter()
            .map(|mapping| mapping.identity.clone())
            .collect();
        let accounts = app::query_output(
            cells
                .query::<LookupAccounts>(Address::Directory, None, identities)
                .await,
        )
        .map_err(|error| AuthError::Authority(Box::new(error)))?;
        if accounts.len() != input.mappings.len() {
            return Err(AuthError::Invalid);
        }
        let mut receipts = Vec::with_capacity(input.mappings.len());
        // Resolve and validate the whole bounded frame before writing an intent.
        for (mapping, found) in input.mappings.into_iter().zip(accounts) {
            if mapping.account.is_nil() || found != Some(mapping.account) {
                return Err(AuthError::AccountMissing);
            }
            let key = identity_hash(&mapping.identity.issuer, &mapping.identity.subject);
            let (original, bytes) = self.original(&key).await?;
            if blake3::hash(&bytes).to_hex().as_str() != mapping.expected_digest {
                return Err(AuthError::AccountChanged);
            }
            receipts.push(Receipt {
                schema_version: 1,
                source: source.clone(),
                actor: input.actor,
                reason: input.reason.clone(),
                mapping,
                account: AccountState {
                    revision: original.revision,
                    suspended: original.suspended,
                },
                provisioning: ProvisioningState {
                    revision: original.revision,
                    managed: original.managed,
                },
            });
        }
        for receipt in &receipts {
            let key = identity_hash(
                &receipt.mapping.identity.issuer,
                &receipt.mapping.identity.subject,
            );
            self.copy_exact(&self.receipt_path(&key), serde_json::to_vec(receipt)?)
                .await?;
            self.copy_exact(
                &self.state.account_path(receipt.mapping.account),
                serde_json::to_vec(&receipt.account)?,
            )
            .await?;
            self.copy_exact(
                &self.state.provisioning_path(
                    &receipt.mapping.identity.issuer,
                    &receipt.mapping.identity.subject,
                ),
                serde_json::to_vec(&receipt.provisioning)?,
            )
            .await?;
            // Original bytes are retained. Detect a writer that raced copying;
            // its changed source cannot acquire a valid inventory certificate.
            if blake3::hash(&self.original(&key).await?.1)
                .to_hex()
                .as_str()
                != receipt.mapping.expected_digest
            {
                return Err(AuthError::AccountChanged);
            }
        }
        Ok(receipts)
    }

    async fn copy_exact(&self, path: &Path, bytes: Vec<u8>) -> Result<(), AuthError> {
        match self
            .state
            .store
            .create_strict(path, Bytes::from(bytes.clone()))
            .await
        {
            Ok(()) => Ok(()),
            Err(StorageError::StateConflict { .. }) => {
                let actual = self
                    .state
                    .store
                    .get_with_etag_bounded(path, 16 * 1024)
                    .await?
                    .0;
                if actual.as_ref() != bytes {
                    return Err(AuthError::AccountChanged);
                }
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) async fn certify_accounts(
        &self,
        server: &Server,
        input: Certify,
    ) -> Result<Certificate, AuthError> {
        validate_operator(server, input.actor, &input.reason).await?;
        let source = self.account_source()?;
        if input.expected_source != source || !input.writers_drained {
            return Err(AuthError::Invalid);
        }
        self.close_accounts_preparation();
        let (mut current, etag) = match self.load_certificate().await? {
            Some((current, etag)) => {
                if current.source != source
                    || current.actor != input.actor
                    || current.reason != input.reason
                {
                    return Err(AuthError::AccountChanged);
                }
                if input.expected_revision.checked_add(1) == Some(current.revision) {
                    return Ok(current);
                }
                if input.expected_revision != current.revision {
                    return Err(AuthError::AccountChanged);
                }
                if current.complete {
                    return Ok(current);
                }
                (current, Some(etag))
            }
            None => {
                if input.expected_revision != 0 {
                    return Err(AuthError::AccountChanged);
                }
                (
                    Certificate {
                        schema_version: 1,
                        source: source.clone(),
                        actor: input.actor,
                        reason: input.reason,
                        revision: 0,
                        count: 0,
                        after: None,
                        digest: seed(&source),
                        captured: None,
                        complete: false,
                    },
                    None,
                )
            }
        };
        let page = self
            .inventory(
                &source,
                Query {
                    after: current.after.clone(),
                },
                true,
            )
            .await?;
        if etag.is_none() {
            current.count = page.scanned;
        }
        if current.count != page.scanned {
            return Err(AuthError::AccountChanged);
        }
        for entry in page.entries {
            if entry.preparation != "prepared" {
                return Err(AuthError::PreparationRequired);
            }
            current.digest = blake3::hash(&serde_json::to_vec(&(
                &current.digest,
                &entry.key,
                &entry.digest,
                entry.account,
            ))?)
            .to_hex()
            .to_string();
        }
        current.after = page.next;
        if current.after.is_none() {
            if let Some(captured) = &current.captured {
                if *captured != current.digest {
                    return Err(AuthError::AccountChanged);
                }
                current.complete = true;
            } else {
                current.captured = Some(current.digest);
                current.digest = seed(&source);
            }
        }
        current.revision = current
            .revision
            .checked_add(1)
            .filter(|value| *value <= MAX_VERSION)
            .ok_or(AuthError::Invalid)?;
        self.state
            .write_record(&self.preparation_path("inventory.json"), &current, etag)
            .await?;
        Ok(current)
    }
}

fn seed(source: &str) -> String {
    blake3::Hash::from_bytes(blake3::derive_key(
        "crab account lifecycle inventory v1",
        source.as_bytes(),
    ))
    .to_hex()
    .to_string()
}

async fn validate_operator(server: &Server, actor: Uuid, reason: &str) -> Result<(), AuthError> {
    if actor.is_nil() || !crate::catalog::identity::valid_reason(reason) {
        return Err(AuthError::Invalid);
    }
    let cells = server
        .cells()
        .ok_or_else(|| AuthError::Authority(Box::new(app::Error::CellUnavailable)))?;
    match app::query_output(
        cells
            .query::<AccountsExist>(Address::Directory, None, vec![actor])
            .await,
    )
    .map_err(|error| AuthError::Authority(Box::new(error)))?
    .as_slice()
    {
        [true] => Ok(()),
        [false] => Err(AuthError::AccountMissing),
        _ => Err(AuthError::Invalid),
    }
}

#[cfg(test)]
mod tests;
