//! Offline retirement of strictly unpublished import reservations.

use std::collections::{BTreeMap, HashSet};

use crab_coordination::{
    GcFenceHeartbeat, GcFenceLease, GcWriterEpoch,
    gc_fence::{DEFAULT_GC_FENCE_TTL, DomainInspection, inspect_domain},
};
use crab_storage::{ETag, StorageError};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    CatalogDocument, CatalogError, CatalogRecord, CatalogStore, RepositoryApplicationState,
    catalog_time_ms, stable_identity,
};
pub use crate::git_import::jobs::{JobKey, JobScope};

/// Exact original reservation selected for offline recovery.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ImportRecoveryTarget {
    pub job: JobKey,
    pub repository: Uuid,
    pub owner: String,
    pub name: String,
}

/// Read-only selection; storage configuration remains operator-owned.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InspectImportRecovery {
    pub target: ImportRecoveryTarget,
}

/// Explicit confirmation of one previously inspected unpublished reservation.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AbandonUnpublishedImport {
    pub target: ImportRecoveryTarget,
    pub request_id: Uuid,
    pub expected_catalog_version: u64,
    pub expected_job_blake3: String,
    pub expected_root_digest: String,
    pub expected_inventory_blake3: String,
    pub expected_writer_epoch: Option<GcWriterEpoch>,
    pub confirmation: String,
}

/// Nonsecret observations to compare when explicitly executing retirement.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ImportRecoveryObservation {
    pub catalog_version: u64,
    pub job_blake3: String,
    pub root_digest: String,
    pub inventory_blake3: String,
    pub writer_epoch: Option<GcWriterEpoch>,
}

/// Read-only result; observations cannot be deserialized into a mutation proof.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ImportRecoveryInspection {
    Eligible {
        observation: ImportRecoveryObservation,
    },
    Ineligible {
        reason: IneligibleReason,
    },
    Unsupported {
        reason: UnsupportedReason,
    },
}

/// Positive evidence that prevents this narrow retirement operation.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IneligibleReason {
    NotPending,
    IdentityMismatch,
    PublicationEvidence,
    MatchedPublication,
    ActiveImport,
    OwnedCoordination,
}

/// Missing or ambiguous evidence; every object remains retained.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UnsupportedReason {
    UnresolvedAncestry,
    MissingRoot,
    UnknownControl,
    InventoryLimit,
    StorageIdentityUnavailable,
    CoordinationUnsupported,
    RefCaptureUnsupported,
}

/// Durable non-restorable outcome of one exact offline operation.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RetiredImportReceipt {
    pub request_id: Uuid,
    pub job: JobKey,
    pub repository: Uuid,
    pub retired_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum RetirementInitiator {
    OfflineOperator,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum UnpublishedKind {
    PristineOrigin,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct UnpublishedEvidence {
    format: u32,
    kind: UnpublishedKind,
    root_digest: String,
    inventory_blake3: String,
    inventory_keys: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetiredImport {
    format: u32,
    pub(crate) job: JobKey,
    operation: Uuid,
    input_blake3: String,
    pub(crate) repository: CatalogRecord,
    job_blake3: String,
    proof: UnpublishedEvidence,
    occurred_at_ms: u64,
    initiator: RetirementInitiator,
}

impl RetiredImport {
    fn receipt(&self) -> RetiredImportReceipt {
        RetiredImportReceipt {
            request_id: self.operation,
            job: self.job.clone(),
            repository: self.repository.id,
            retired_at_ms: self.occurred_at_ms,
        }
    }
}

fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl CatalogDocument {
    pub(crate) fn retired_import(&self, job: &JobKey) -> Option<&RetiredImport> {
        self.retired_imports.iter().find(|entry| &entry.job == job)
    }

    pub(super) fn validate_retired_imports(
        &self,
        root: &crate::storage_root::StorageRoot,
        prefixes: &mut HashSet<String>,
    ) -> Result<(), CatalogError> {
        let mut jobs = HashSet::new();
        let mut ids = self
            .repositories
            .iter()
            .map(|entry| entry.id)
            .chain(
                self.deleted_repositories
                    .iter()
                    .map(|entry| entry.repository.id),
            )
            .collect::<HashSet<_>>();
        let mut operations = HashSet::new();
        for entry in &self.retired_imports {
            crate::config::validate_repository(&entry.repository.runtime_config(root, "main")?)
                .map_err(|_| CatalogError::Invalid("retired import reservation is invalid"))?;
            if entry.format != 1
                || !entry.job.valid()
                || entry.job.repository_id().ok() != Some(entry.repository.id)
                || entry.repository.application != RepositoryApplicationState::GitImportPending
                || entry.repository.prefix != format!("git-imports/{}", entry.repository.id)
                || !ids.insert(entry.repository.id)
                || !prefixes.insert(entry.repository.prefix.clone())
                || !jobs.insert(serde_json::to_vec(&entry.job)?)
                || entry.operation.is_nil()
                || !operations.insert(entry.operation)
                || !hash(&entry.input_blake3)
                || !hash(&entry.job_blake3)
                || entry.proof.format != 1
                || !hash(&entry.proof.root_digest)
                || !hash(&entry.proof.inventory_blake3)
                || (entry.proof.inventory_keys == 0 || entry.proof.inventory_keys > MAX_KEYS as u64)
                || entry.occurred_at_ms == 0
                || entry.occurred_at_ms > 9_007_199_254_740_991
            {
                return Err(CatalogError::Invalid("retired import evidence is invalid"));
            }
        }
        Ok(())
    }
}

const MAX_KEYS: usize = 100_000;
const MAX_INVENTORY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
struct ObjectIdentity {
    key: String,
    bytes: u64,
    etag: Option<String>,
    version: Option<String>,
}

struct CountMetadata {
    remaining: usize,
    bytes: usize,
}

impl std::io::Write for CountMetadata {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.remaining {
            return Err(std::io::Error::other(
                "import inventory exceeds its encoded bound",
            ));
        }
        self.remaining -= bytes.len();
        self.bytes += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct EligibleCapture {
    observation: ImportRecoveryObservation,
    document: CatalogDocument,
    catalog_etag: ETag,
    record: CatalogRecord,
    inventory_keys: u64,
    coordination: BTreeMap<String, ObjectIdentity>,
}

enum Capture {
    Eligible(Box<EligibleCapture>),
    Refused(ImportRecoveryInspection),
}

impl Capture {
    fn inspection(self) -> ImportRecoveryInspection {
        match self {
            Self::Eligible(value) => ImportRecoveryInspection::Eligible {
                observation: value.observation,
            },
            Self::Refused(value) => value,
        }
    }
}

fn ineligible(reason: IneligibleReason) -> Capture {
    Capture::Refused(ImportRecoveryInspection::Ineligible { reason })
}

fn unsupported(reason: UnsupportedReason) -> Capture {
    Capture::Refused(ImportRecoveryInspection::Unsupported { reason })
}

fn cancelled(cancel: &CancellationToken) -> Result<(), CatalogError> {
    if cancel.is_cancelled() {
        return Err(CatalogError::RecoveryCancelled);
    }
    Ok(())
}

impl CatalogStore {
    pub(crate) async fn require_unretired(
        &self,
        repository: Uuid,
        prefix: &str,
    ) -> Result<(), CatalogError> {
        // A retired import has a canonical prefix derived from its repository
        // ID. Arbitrary prefixes still require the cross-repository check.
        if let super::CatalogBackend::Cellar(client) = &self.backend
            && prefix == format!("git-imports/{repository}")
        {
            return self
                .cellar_require_import_unretired(client, repository)
                .await;
        }
        let (document, _) = self.load().await?;
        if document
            .retired_imports
            .iter()
            .any(|entry| entry.repository.id == repository || entry.repository.prefix == prefix)
        {
            return Err(CatalogError::Conflict);
        }
        Ok(())
    }

    /// Inspect one pending import without any writes or repair.
    ///
    /// All serving, direct, coordinated and old writers must already be stopped.
    pub async fn inspect_import_recovery(
        &self,
        input: InspectImportRecovery,
        cancel: &CancellationToken,
    ) -> Result<ImportRecoveryInspection, CatalogError> {
        Ok(self
            .capture_import_recovery(&input.target, None, cancel)
            .await?
            .inspection())
    }

    async fn import_inventory(
        &self,
        prefix: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<BTreeMap<String, ObjectIdentity>>, CatalogError> {
        cancelled(cancel)?;
        let prefix = format!("{prefix}/");
        let mut objects = self
            .root
            .store
            .list_stream(&object_store::path::Path::from(prefix.clone()));
        let mut inventory = BTreeMap::new();
        let mut bytes = 0usize;
        while let Some(object) = objects.next().await {
            cancelled(cancel)?;
            let object = object?;
            if inventory.len() == MAX_KEYS {
                return Ok(None);
            }
            let Some(key) = object.location.as_ref().strip_prefix(&prefix) else {
                return Ok(None);
            };
            let remaining = MAX_INVENTORY_BYTES.saturating_sub(bytes);
            let raw_bytes = key
                .len()
                .saturating_add(object.e_tag.as_ref().map_or(0, String::len))
                .saturating_add(object.version.as_ref().map_or(0, String::len));
            if raw_bytes > remaining {
                return Ok(None);
            }
            let identity = ObjectIdentity {
                key: key.to_owned(),
                bytes: object.size,
                etag: object.e_tag,
                version: object.version,
            };
            let mut count = CountMetadata {
                remaining,
                bytes: 0,
            };
            if serde_json::to_writer(&mut count, &identity).is_err() {
                return Ok(None);
            }
            bytes = bytes.saturating_add(count.bytes);
            if !stable_identity(&ETag {
                e_tag: identity.etag.clone(),
                version: identity.version.clone(),
            }) {
                return Ok(None);
            }
            if bytes > MAX_INVENTORY_BYTES || inventory.insert(key.to_owned(), identity).is_some() {
                return Ok(None);
            }
        }
        Ok(Some(inventory))
    }

    async fn capture_import_recovery(
        &self,
        target: &ImportRecoveryTarget,
        exclusive: Option<&GcFenceLease>,
        cancel: &CancellationToken,
    ) -> Result<Capture, CatalogError> {
        tokio::select! {
            _ = cancel.cancelled() => Err(CatalogError::RecoveryCancelled),
            capture = self.capture_import_recovery_inner(target, exclusive, cancel) => capture,
        }
    }

    #[cfg(test)]
    pub(super) async fn inspect_under_owned_lease_for_test(
        &self,
        target: &ImportRecoveryTarget,
        lease: &GcFenceLease,
        cancel: &CancellationToken,
    ) -> Result<ImportRecoveryInspection, CatalogError> {
        Ok(self
            .capture_import_recovery(target, Some(lease), cancel)
            .await?
            .inspection())
    }

    async fn capture_import_recovery_inner(
        &self,
        target: &ImportRecoveryTarget,
        exclusive: Option<&GcFenceLease>,
        cancel: &CancellationToken,
    ) -> Result<Capture, CatalogError> {
        cancelled(cancel)?;
        if !target.job.valid() || target.job.repository_id().ok() != Some(target.repository) {
            return Ok(ineligible(IneligibleReason::IdentityMismatch));
        }
        let (document, catalog_etag) = self.load().await?;
        let Some(catalog_etag) = catalog_etag.filter(stable_identity) else {
            return Ok(unsupported(UnsupportedReason::StorageIdentityUnavailable));
        };
        if document.pending_membership_audit.is_some() {
            return Ok(unsupported(UnsupportedReason::UnknownControl));
        }
        let Some(record) = document
            .repositories
            .iter()
            .find(|entry| entry.id == target.repository)
            .cloned()
        else {
            return Ok(ineligible(IneligibleReason::NotPending));
        };
        if record.application != RepositoryApplicationState::GitImportPending {
            return Ok(ineligible(IneligibleReason::NotPending));
        }
        if record.owner != target.owner
            || record.name != target.name
            || record.prefix != format!("git-imports/{}", target.repository)
            || record.placement_generation != 1
            || record.ownership_epoch != 0
            || record.naming.is_some()
            || record.transfer.is_some()
            || record.forked_from.is_some()
            || record.fork_owner.is_some()
            || record.fork_creator.is_some()
            || !record.groups.is_empty()
            || record
                .organization
                .as_ref()
                .is_some_and(|owner| !owner.teams.is_empty())
            || !record.protected_branches.is_empty()
            || record.members.len() > 1
            || record
                .members
                .iter()
                .any(|member| member.access != crate::RepositoryAccess::Admin)
            || document
                .repositories
                .iter()
                .any(|other| other.forked_from == Some(record.id))
            || document.deleted_repositories.iter().any(|other| {
                other.repository.id == record.id || other.repository.forked_from == Some(record.id)
            })
            || record
                .organization_id()
                .is_some_and(|id| document.pending_membership_changes.contains_key(&id))
            || record.description_edit.is_some()
            || !record.topics.is_initial()
            || !record.attributes.is_initial()
            || !record.forking.is_initial()
            || !record.visibility.is_initial()
        {
            return Ok(ineligible(IneligibleReason::IdentityMismatch));
        }
        let Some(job) = crate::git_import::jobs::recovery_job(self, &target.job, &record)
            .await
            .map_err(|source| CatalogError::ImportJob(Box::new(source)))?
        else {
            return Ok(ineligible(IneligibleReason::IdentityMismatch));
        };
        if !stable_identity(&job.etag) {
            return Ok(unsupported(UnsupportedReason::StorageIdentityUnavailable));
        }
        if job.active {
            return Ok(ineligible(IneligibleReason::ActiveImport));
        }
        let Some(default_branch) = &job.default_branch else {
            return Ok(unsupported(UnsupportedReason::UnknownControl));
        };
        let prefix = record.runtime_config(&self.root, default_branch)?.prefix;
        let layout = self.root.repository_layout(prefix.clone());
        let Some(first) = self.import_inventory(&prefix, cancel).await? else {
            return Ok(unsupported(UnsupportedReason::InventoryLimit));
        };
        let root = match crab_metadata::capsule_protocol::load_root(&layout).await {
            Ok(root) => root,
            Err(crab_metadata::error::MetadataError::Storage {
                source: StorageError::NotFound { .. },
            }) => return Ok(unsupported(UnsupportedReason::MissingRoot)),
            Err(error) => return Err(error.into()),
        };
        let Some(listed_root) = first.get("v2/root") else {
            return Ok(unsupported(UnsupportedReason::StorageIdentityUnavailable));
        };
        if listed_root.bytes != root.record().bytes().len() as u64
            || listed_root
                .etag
                .as_ref()
                .is_some_and(|token| root.etag().e_tag.as_ref() != Some(token))
            || listed_root
                .version
                .as_ref()
                .is_some_and(|token| root.etag().version.as_ref() != Some(token))
        {
            return Ok(unsupported(UnsupportedReason::StorageIdentityUnavailable));
        }
        if !stable_identity(root.etag()) {
            return Ok(unsupported(UnsupportedReason::StorageIdentityUnavailable));
        }
        if root.record().root().repository_id()
            != blake3::hash(record.id.as_bytes()).to_hex().as_str()
            || root.record().root().head() != format!("refs/heads/{default_branch}")
        {
            return Ok(ineligible(IneligibleReason::IdentityMismatch));
        }
        if let Some(snapshot) = &job.legacy_snapshot {
            let publication = tokio::select! {
                _ = cancel.cancelled() => return Err(CatalogError::RecoveryCancelled),
                result = crate::git_import::jobs::legacy_publication(&layout, &root, snapshot) => {
                    match result {
                        Ok(value) => value,
                        Err(crate::git_import::ImportError::Publication(source))
                            if matches!(source.downcast_ref::<crab_metadata::error::MetadataError>(),
                                Some(crab_metadata::error::MetadataError::CapsuleContract { .. }
                                    | crab_metadata::error::MetadataError::CorruptObject { .. }
                                    | crab_metadata::error::MetadataError::Storage { source: StorageError::CorruptObject { .. } | StorageError::NotFound { .. } })) => {
                            tracing::warn!(error = %source, "legacy publication control capture is unsupported; all evidence retained");
                            return Ok(unsupported(UnsupportedReason::RefCaptureUnsupported));
                        }
                        Err(error @ (crate::git_import::ImportError::Timeout | crate::git_import::ImportError::DestinationChanged)) => {
                            tracing::warn!(%error, "legacy publication capture did not settle; all evidence retained");
                            return Ok(unsupported(UnsupportedReason::RefCaptureUnsupported));
                        }
                        Err(source) => return Err(CatalogError::ImportJob(Box::new(source))),
                    }
                },
            };
            match publication {
                crate::git_import::jobs::LegacyPublication::MatchedSnapshot => {
                    return Ok(ineligible(IneligibleReason::MatchedPublication));
                }
                crate::git_import::jobs::LegacyPublication::DifferentSnapshot => {
                    return Ok(ineligible(IneligibleReason::PublicationEvidence));
                }
                crate::git_import::jobs::LegacyPublication::NoVisibleRefs => {}
            }
        }
        if !root.record().root().is_pristine_origin() {
            return Ok(unsupported(UnsupportedReason::UnresolvedAncestry));
        }
        let (writer_epoch, recognized_keys, renewal_keys) =
            match inspect_domain(self.root.store.inner(), &prefix, exclusive)
                .await
                .map_err(CatalogError::RecoveryCoordination)?
            {
                DomainInspection::Stable {
                    writer_epoch,
                    recognized_keys,
                    renewal_keys,
                    ..
                } => (writer_epoch, recognized_keys, renewal_keys),
                DomainInspection::Owned { .. } => {
                    return Ok(ineligible(IneligibleReason::OwnedCoordination));
                }
                DomainInspection::Unsupported => {
                    return Ok(unsupported(UnsupportedReason::CoordinationUnsupported));
                }
            };
        let known = recognized_keys
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        let mut inventory_hash =
            blake3::Hasher::new_derive_key("crab unpublished import inventory v1");
        let mut inventory_keys = 0;
        for (key, identity) in &first {
            cancelled(cancel)?;
            if known.contains(key.as_str()) {
                continue;
            }
            if key == "layout" {
                crab_metadata::layout_descriptor::read_canonical_layout(&self.root.store, &layout)
                    .await?;
            } else if key != "v2/root" {
                let immutable = key.starts_with("v2/capsules/")
                    && layout.cdn_read_family(&layout.repo_path(key))
                        == Some(crab_storage::cdn::CdnReadFamily::Capsule)
                    || key.starts_with("lfs/objects/")
                        && layout.cdn_read_family(&layout.repo_path(key))
                            == Some(crab_storage::cdn::CdnReadFamily::Lfs);
                if !immutable {
                    if key.starts_with("v2/refs/")
                        || key.starts_with("v2/transactions/")
                        || key.starts_with("v2/checkpoints/")
                        || key.starts_with("v2/catalogs/")
                        || key.starts_with("v2/pack-layers/")
                        || key.starts_with("v2/history/")
                        || key.starts_with("v2/plans/")
                    {
                        return Ok(ineligible(IneligibleReason::PublicationEvidence));
                    }
                    return Ok(unsupported(UnsupportedReason::UnknownControl));
                }
            }
            let body = serde_json::to_vec(identity)?;
            inventory_hash.update(&(body.len() as u64).to_be_bytes());
            inventory_hash.update(&body);
            inventory_keys += 1;
        }
        let Some(second) = self.import_inventory(&prefix, cancel).await? else {
            return Ok(unsupported(UnsupportedReason::InventoryLimit));
        };
        // Only the actual sweep owner's control and clock can change during
        // this census. Foreign lock/slot identities and every unknown key stay
        // strict; backend expiry is checked again before the catalog mutation.
        let stable = |(key, _): &(&String, &ObjectIdentity)| {
            !renewal_keys.as_ref().is_some_and(|keys| keys.contains(key))
        };
        if !first.iter().filter(stable).eq(second.iter().filter(stable)) {
            return Ok(unsupported(UnsupportedReason::StorageIdentityUnavailable));
        }
        let (latest, etag) = self.load().await?;
        let reread_root = crab_metadata::capsule_protocol::load_root(&layout).await?;
        let reread_job = crate::git_import::jobs::recovery_job(self, &target.job, &record)
            .await
            .map_err(|source| CatalogError::ImportJob(Box::new(source)))?;
        if latest != document
            || etag.as_ref() != Some(&catalog_etag)
            || reread_root.record().digest() != root.record().digest()
            || reread_root.etag() != root.etag()
            || reread_job.as_ref().is_none_or(|value| {
                value.body_blake3 != job.body_blake3 || value.etag != job.etag || value.active
            })
        {
            return Ok(unsupported(UnsupportedReason::StorageIdentityUnavailable));
        }
        Ok(Capture::Eligible(Box::new(EligibleCapture {
            observation: ImportRecoveryObservation {
                catalog_version: document.version,
                job_blake3: job.body_blake3,
                root_digest: root.record().digest().to_owned(),
                inventory_blake3: inventory_hash.finalize().to_hex().to_string(),
                writer_epoch,
            },
            document,
            catalog_etag,
            record,
            inventory_keys,
            coordination: first
                .iter()
                .filter(|(key, _)| known.contains(key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        })))
    }

    /// Retire one proved unpublished reservation through one catalog CAS.
    ///
    /// Requires all writers stopped; preserves the original job, Git root and payloads.
    pub async fn abandon_unpublished_import(
        &self,
        input: AbandonUnpublishedImport,
        cancel: &CancellationToken,
    ) -> Result<RetiredImportReceipt, CatalogError> {
        if input.request_id.is_nil()
            || input.confirmation != format!("{}/{}", input.target.owner, input.target.name)
            || !hash(&input.expected_job_blake3)
            || !hash(&input.expected_root_digest)
            || !hash(&input.expected_inventory_blake3)
        {
            return Err(CatalogError::Invalid(
                "offline import retirement confirmation is invalid",
            ));
        }
        let input_hash = blake3::hash(&serde_json::to_vec(&input)?)
            .to_hex()
            .to_string();
        if let Some(receipt) = self.retirement_replay(&input, &input_hash).await? {
            return Ok(receipt);
        }
        let Capture::Eligible(initial) = self
            .capture_import_recovery(&input.target, None, cancel)
            .await?
        else {
            return Err(CatalogError::Invalid(
                "import retirement is not proved eligible; inspect its retained evidence",
            ));
        };
        let expected = ImportRecoveryObservation {
            catalog_version: input.expected_catalog_version,
            job_blake3: input.expected_job_blake3.clone(),
            root_digest: input.expected_root_digest.clone(),
            inventory_blake3: input.expected_inventory_blake3.clone(),
            writer_epoch: input.expected_writer_epoch.clone(),
        };
        if initial.observation != expected {
            return Err(CatalogError::Conflict);
        }
        let prefix = initial.record.runtime_config(&self.root, "main")?.prefix;
        let operation_cancel = cancel.child_token();
        let _cancel_on_drop = operation_cancel.clone().drop_guard();
        let lease =
            GcFenceLease::acquire_sweep(self.root.store.inner(), &prefix, DEFAULT_GC_FENCE_TTL)
                .await
                .map_err(CatalogError::RecoveryCoordination)?;
        let heartbeat =
            GcFenceHeartbeat::spawn(&lease, operation_cancel.clone(), DEFAULT_GC_FENCE_TTL / 3);
        let outcome = async {
            lease
                .read_retention_time()
                .await
                .map_err(CatalogError::RecoveryCoordination)?;
            let Capture::Eligible(mut captured) = self
                .capture_import_recovery(&input.target, Some(&lease), &operation_cancel)
                .await?
            else {
                return Err(CatalogError::Conflict);
            };
            lease
                .read_retention_time()
                .await
                .map_err(CatalogError::RecoveryCoordination)?;
            let history_matches = captured.observation.writer_epoch == expected.writer_epoch
                || expected.writer_epoch.is_none()
                    && initial
                        .coordination
                        .iter()
                        .all(|(key, value)| captured.coordination.get(key) == Some(value))
                    && captured
                        .observation
                        .writer_epoch
                        .as_ref()
                        .is_some_and(|value| value.epoch == 0 && value.direct_epoch == 0);
            if !history_matches {
                return Err(CatalogError::Conflict);
            }
            captured.observation.writer_epoch = expected.writer_epoch.clone();
            if captured.observation != expected {
                return Err(CatalogError::Conflict);
            }
            cancelled(&operation_cancel)?;
            let entry = RetiredImport {
                format: 1,
                job: input.target.job.clone(),
                operation: input.request_id,
                input_blake3: input_hash.clone(),
                repository: captured.record.clone(),
                job_blake3: expected.job_blake3.clone(),
                proof: UnpublishedEvidence {
                    format: 1,
                    kind: UnpublishedKind::PristineOrigin,
                    root_digest: expected.root_digest.clone(),
                    inventory_blake3: expected.inventory_blake3.clone(),
                    inventory_keys: captured.inventory_keys,
                },
                occurred_at_ms: catalog_time_ms()?,
                initiator: RetirementInitiator::OfflineOperator,
            };
            captured
                .document
                .repositories
                .retain(|record| record.id != input.target.repository);
            captured.document.retired_imports.push(entry.clone());
            captured.document.version = captured
                .document
                .version
                .checked_add(1)
                .ok_or(CatalogError::Invalid("catalog version overflowed"))?;
            captured.document.validate(&self.root)?;
            // The catalog is the sole terminal authority. A lost reply must be
            // reconciled under admission, never followed by a mutable job rewrite.
            let result = self
                .write_document(&captured.document, Some(captured.catalog_etag))
                .await;
            match result {
                Ok(true) => Ok(entry.receipt()),
                result => {
                    if let Some(receipt) = self.retirement_replay(&input, &input_hash).await? {
                        return Ok(receipt);
                    }
                    result?;
                    Err(CatalogError::Conflict)
                }
            }
        }
        .await;
        heartbeat.stop().await;
        if let Err(error) = lease.release().await {
            tracing::warn!(%error, "offline import retirement admission cleanup failed");
        }
        outcome
    }

    async fn retirement_replay(
        &self,
        input: &AbandonUnpublishedImport,
        input_hash: &str,
    ) -> Result<Option<RetiredImportReceipt>, CatalogError> {
        let (document, _) = self.load().await?;
        let row = document.retired_imports.iter().find(|entry| {
            entry.operation == input.request_id
                || entry.job == input.target.job
                || entry.repository.id == input.target.repository
        });
        match row {
            Some(entry)
                if entry.operation == input.request_id
                    && entry.input_blake3 == input_hash
                    && entry.job == input.target.job
                    && entry.repository.id == input.target.repository =>
            {
                Ok(Some(entry.receipt()))
            }
            Some(_) => Err(CatalogError::Conflict),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retirement_requires_strong_etag_or_immutable_version_identity() {
        for (etag, version, stable) in [
            (None, None, false),
            (Some(""), Some(""), false),
            (None, Some("null"), false),
            (Some("W/weak"), None, false),
            (Some("W/weak"), Some("null"), false),
            (Some("strong"), Some("null"), true),
            (None, Some("immutable-version"), true),
            (Some("W/weak"), Some("immutable-version"), true),
        ] {
            assert_eq!(
                stable_identity(&ETag {
                    e_tag: etag.map(str::to_owned),
                    version: version.map(str::to_owned)
                }),
                stable
            );
        }
    }
}
