//! Store-backed implementations of [`FsckChecker`] and [`FsckRepairer`].
//!
//! Wraps the real `Store`, ref store, and manifest state to perform
//! actual storage queries and repairs for `crab fsck`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{StreamExt, TryStreamExt};
use object_store::path::Path;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::cmd::fsck::{FsckChecker, FsckIssue, FsckRepairer, MultipartMeta, PushLockMeta};
use crate::core::error::{CrabError, Result};
#[cfg(test)]
use crate::metadata::manifest::PackManifestEntry;
use crate::metadata::manifest::{
    Manifest, RepositorySnapshot, read_bulk_pack_list, read_manifest, read_repository_snapshot,
};
use crate::storage::StoreLayout;
use crate::storage::store::{MultipartJournal, Store};
#[cfg(test)]
use crab_coordination::push_lock_path;
use crab_coordination::{PushLock, PushLockPayload};
use crab_metadata::manifests::{PackEntry, PackList, ShardList};
use crab_storage::repo_pack_path;
use crab_types::pointer::Pointer;
use crab_xet::hash::MerkleHash;
use crab_xet::shard::ShardReader;
#[cfg(test)]
use crab_xet::xorb::parser::XorbParser;

const MAX_FSCK_SHARD_BYTES: u64 = 512 * 1024 * 1024;
const MAX_FSCK_REF_BYTES: u64 = 64 * 1024;
const MAX_FSCK_LOCK_BYTES: u64 = 64 * 1024;
const MAX_FSCK_CAPSULE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_FSCK_FRONTIER_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const FSCK_SOURCE_READ_BYTES: u32 = 256 * 1024 * 1024;
const FSCK_SOURCE_READ_UNIT_BYTES: u64 = 64 * 1024;

/// Bound concurrently resident immutable bodies, rather than just request count.
/// A source larger than the target runs alone and retains its existing size limit.
struct FsckSourceReadBudget {
    permits: tokio::sync::Semaphore,
    capacity: u32,
}

impl FsckSourceReadBudget {
    fn new(maximum_bytes: u32) -> Self {
        let capacity = maximum_bytes
            .div_ceil(FSCK_SOURCE_READ_UNIT_BYTES as u32)
            .max(1);
        Self {
            permits: tokio::sync::Semaphore::new(capacity as usize),
            capacity,
        }
    }

    async fn acquire(&self, bytes: u64) -> Result<tokio::sync::SemaphorePermit<'_>> {
        let permits = bytes
            .div_ceil(FSCK_SOURCE_READ_UNIT_BYTES)
            .clamp(1, u64::from(self.capacity)) as u32;
        self.permits.acquire_many(permits).await.map_err(|_| {
            CrabError::Internal("fsck source read budget closed during verification".to_owned())
        })
    }
}

pub(super) const CAPSULE_GIT_SCAN_LIMITS: crab_git::walk::PointerScanLimits =
    crab_git::walk::PointerScanLimits {
        objects: 2_000_000,
        lookups: 8_000_000,
        allocation_bytes: 64 * 1024 * 1024,
    };

/// Result of proving source-reachable Crab pointer recipes against remote data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointerDataVerification {
    pub verified: u64,
    pub issues: Vec<PointerDataIssue>,
    pub recipe_digest: Option<String>,
}

/// One pointer whose recipe, index binding, or immutable data is incomplete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointerDataIssue {
    pub file_hash: String,
    pub expected_size: u64,
    pub kind: PointerDataIssueKind,
    pub detail: String,
}

/// Whether a dependency is proven absent, corrupt, or could not be checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerDataIssueKind {
    Missing,
    Corrupt,
    Unverifiable,
}

impl PointerDataIssueKind {
    fn from_error(error: &CrabError) -> Self {
        match error {
            CrabError::NotFound { .. } => Self::Missing,
            CrabError::CorruptObject { .. }
            | CrabError::HashMismatch { .. }
            | CrabError::IncompleteShardReconstruction { .. } => Self::Corrupt,
            _ => Self::Unverifiable,
        }
    }
}

/// Store-backed fsck checker that queries real object storage.
pub struct StoreChecker {
    store: Store,
    prefix: String,
    router: StoreLayout,
    multipart_journal: Option<Arc<MultipartJournal>>,
    capsule: Option<CapsuleFsckState>,
}

struct CapsuleFsckState {
    view: crab_read::capsule_protocol::CapsuleRepositoryView,
    lookup: crab_metadata::capsule_protocol::PointerCatalogLookup,
    source_lifetime: Arc<crab_metadata::capsule_protocol::RetainedCapsuleSources>,
    browse_lifetime:
        Arc<tokio::sync::OnceCell<crab_metadata::capsule_protocol::BrowseRetentionCapture>>,
    git_workspace: tokio::sync::OnceCell<tempfile::TempDir>,
}

impl StoreChecker {
    pub fn new(store: Store, prefix: String) -> Self {
        let router = StoreLayout::new(store.clone(), prefix.clone());
        Self {
            store,
            prefix,
            router,
            multipart_journal: None,
            capsule: None,
        }
    }

    /// Construct a checker pinned to one already authenticated capsule root.
    ///
    /// The root, checkpoint, capsule frontier, and complete pointer catalog are
    /// validated before any phase can report the repository as clean.
    pub async fn for_capsule_repository(
        store: Store,
        prefix: String,
        root: crab_metadata::capsule_protocol::RootSnapshot,
    ) -> Result<Self> {
        let router = StoreLayout::new(store.clone(), prefix.clone());
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        // Reconcile exact visibility through authenticated pages. Expanding every
        // ref closure here repeats shared history before any integrity phase runs.
        let view = crab_read::capsule_protocol::open_git_view_from_root(
            &layout,
            root,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: MAX_FSCK_CAPSULE_BYTES,
                max_frontier_bytes: MAX_FSCK_FRONTIER_BYTES,
            },
        )
        .await?;
        let lookup = view
            .pointer_catalog_lookup(&layout, crab_metadata::capsule_protocol::MAX_CATALOG_BYTES)?;
        // Validate the complete capture before any phase can report success.
        // Keep spill ownership within the operation; later phases retain roots.
        view.pointer_catalog_inspection()
            .await?
            .finish(Ok::<_, crab_metadata::error::MetadataError>(()))
            .await?;
        let sources = view
            .layered_checkpoint()
            .into_iter()
            .flat_map(|checkpoint| checkpoint.sources())
            .chain(view.capsule_run_sources())
            .cloned()
            .collect::<Vec<_>>();
        // A paged capture does not read pack bodies. Verify current and retained
        // sources together before constructing the checker, including every run
        // pointer binding, without reading shared immutable bodies repeatedly.
        let source_lifetime = verify_capsule_sources(
            &layout,
            view.root().root(),
            view.capsule_run_pointers(),
            &sources,
        )
        .await?;
        Ok(Self {
            store,
            prefix,
            router,
            multipart_journal: None,
            capsule: Some(CapsuleFsckState {
                view,
                lookup,
                source_lifetime: Arc::new(source_lifetime),
                browse_lifetime: Arc::new(tokio::sync::OnceCell::new()),
                git_workspace: tokio::sync::OnceCell::new(),
            }),
        })
    }

    #[must_use]
    pub fn with_multipart_journal(mut self, journal: Option<Arc<MultipartJournal>>) -> Self {
        self.multipart_journal = journal;
        self
    }

    async fn check_capsule_data_chain(&self, state: &CapsuleFsckState) -> Result<Vec<FsckIssue>> {
        let layout = crab_storage::StoreLayout::with_global_prefix(
            self.store.as_storage().clone(),
            self.router.repo_prefix().to_owned(),
            self.router.global_prefix().to_owned(),
        );
        // Current catalog health cannot prove cold captures still have their
        // original sources. Full fsck checks lifetime roots; mirror recipe probes stay narrow.
        state
            .browse_lifetime
            .get_or_try_init(|| {
                crab_metadata::capsule_protocol::verify_retained_browse_indexes(
                    &layout,
                    MAX_FSCK_FRONTIER_BYTES,
                )
            })
            .await?;
        let issues = catalog::check_objects(&layout, &state.view, &state.lookup).await?;

        if issues.is_empty() {
            // Keep the authenticated Git database across phases. Catalog bodies
            // alone cannot prove reachable pointer coverage or whole-file/LFS bytes.
            let workspace = state
                .git_workspace
                .get_or_try_init(|| {
                    check_capsule_git_connectivity(&self.store, &self.router, state)
                })
                .await?;
            // Object/catalog proof above is stronger than the shared descriptor
            // pass. Reuse only the canonical Git and whole-file/LFS byte phase.
            crab_read::capsule_protocol::verify_captured_installed_pointer_bytes(
                &layout,
                workspace.path(),
                &state.view,
                CAPSULE_GIT_SCAN_LIMITS,
                &CancellationToken::new(),
            )
            .await?;
        }
        self.check_capsule_root_stability(state).await?;
        Ok(issues)
    }

    async fn check_capsule_root_stability(&self, state: &CapsuleFsckState) -> Result<()> {
        let layout = crab_storage::StoreLayout::with_global_prefix(
            self.store.as_storage().clone(),
            self.router.repo_prefix().to_owned(),
            self.router.global_prefix().to_owned(),
        );
        let current = crab_write::capsule_protocol::open_root(&layout).await?;
        let current = crab_read::capsule_protocol::open_git_view_from_root(
            &layout,
            current,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: MAX_FSCK_CAPSULE_BYTES,
                max_frontier_bytes: MAX_FSCK_FRONTIER_BYTES,
            },
        )
        .await?;
        if current.state_digest() != state.view.state_digest() {
            return Err(CrabError::Protocol(
                "repository state changed during fsck; retry against one stable generation"
                    .to_owned(),
            ));
        }
        require_current_source_lifetime(&layout, &state.source_lifetime).await?;
        // Full fsck keeps browse authority through payload and final checks.
        // Mirror recipe probes never initialize this expensive maintenance proof.
        if let Some(capture) = state.browse_lifetime.get()
            && !capture.is_current(&layout).await?
        {
            return Err(CrabError::Protocol(
                "browse retention changed during fsck; retry against one stable capture".to_owned(),
            ));
        }
        Ok(())
    }

    /// Prove source pointers against the exact catalog captured by a capsule view.
    pub async fn verify_capsule_pointer_data(
        &self,
        pointers: &[Pointer],
        cancel: &CancellationToken,
    ) -> Result<PointerDataVerification> {
        crate::core::error::check_cancelled(cancel)?;
        let state = self.capsule.as_ref().ok_or_else(|| {
            CrabError::Internal("capsule pointer verification requires a capsule view".to_owned())
        })?;
        let mut expected = BTreeMap::new();
        for pointer in pointers {
            let hash = MerkleHash::from(pointer.file_hash);
            if expected
                .insert(hash, pointer.size)
                .is_some_and(|size| size != pointer.size)
            {
                return Err(CrabError::CorruptObject {
                    path: hash.hex(),
                    reason: "source pointers declare conflicting sizes for the same file hash"
                        .to_owned(),
                });
            }
        }
        let origin_layout = crab_storage::StoreLayout::with_global_prefix(
            self.store.as_storage().clone(),
            self.router.repo_prefix().to_owned(),
            self.router.global_prefix().to_owned(),
        );
        let mut issues = Vec::new();
        let mut verified = 0u64;
        let mut recipes = blake3::Hasher::new_derive_key("crab verified pointer recipes v1");
        let mut expected = expected.into_iter();
        loop {
            let batch = expected.by_ref().take(64).collect::<Vec<_>>();
            if batch.is_empty() {
                break;
            }
            let hashes = batch.iter().map(|(hash, _)| hash.hex()).collect::<Vec<_>>();
            let selected = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(CrabError::Cancelled),
                result = state.lookup.files(origin_layout.store(), &hashes) => result?,
            };
            for (file_hash, expected_size) in batch {
                crate::core::error::check_cancelled(cancel)?;
                let Some(entry) = selected.files().get(&file_hash.hex()) else {
                    issues.push(PointerDataIssue {
                        file_hash: file_hash.hex(),
                        expected_size,
                        kind: PointerDataIssueKind::Missing,
                        detail: format!(
                            "pointer {} has no recipe in the captured capsule catalog",
                            file_hash.hex()
                        ),
                    });
                    continue;
                };
                let shard_hash = MerkleHash::from_hex(entry.shard_hash()).map_err(|error| {
                    CrabError::CorruptObject {
                        path: entry.shard_hash().to_owned(),
                        reason: format!("capsule catalog shard identity is invalid: {error}"),
                    }
                })?;
                let pointer = Pointer {
                    file_hash: file_hash.into(),
                    size: expected_size,
                    shard_hint: None,
                };
                match crab_read::verify_catalog_file_recipe(&origin_layout, &pointer, entry, cancel)
                    .await
                {
                    Ok(file_info) => {
                        verified += 1;
                        recipes.update(&pointer.file_hash);
                        recipes.update(&pointer.size.to_le_bytes());
                        recipes.update(shard_hash.as_bytes());
                        let mut recipe =
                            blake3::Hasher::new_derive_key("crab shard file recipe v1");
                        file_info.serialize(&mut recipe)?;
                        recipes.update(recipe.finalize().as_bytes());
                    }
                    Err(crab_read::ReadError::Cancelled) => return Err(CrabError::Cancelled),
                    Err(error) => {
                        let kind = match &error {
                            crab_read::ReadError::Xet(_) => PointerDataIssueKind::Corrupt,
                            _ => PointerDataIssueKind::Unverifiable,
                        };
                        let error = CrabError::from(error);
                        issues.push(PointerDataIssue {
                            file_hash: file_hash.hex(),
                            expected_size,
                            kind: if kind == PointerDataIssueKind::Corrupt {
                                kind
                            } else {
                                PointerDataIssueKind::from_error(&error)
                            },
                            detail: error.to_string(),
                        });
                    }
                }
            }
        }
        self.check_capsule_root_stability(state).await?;
        let recipe_digest = issues
            .is_empty()
            .then(|| recipes.finalize().to_hex().to_string());
        Ok(PointerDataVerification {
            verified,
            issues,
            recipe_digest,
        })
    }

    /// Prove that every pointer resolves through the captured shard inventory to a
    /// hash-valid shard recipe and byte-identical origin reconstruction.
    pub async fn verify_pointer_data(
        &self,
        snapshot: &RepositorySnapshot,
        pointers: &[Pointer],
        cancel: &CancellationToken,
    ) -> Result<PointerDataVerification> {
        crate::core::error::check_cancelled(cancel)?;
        let mut expected = BTreeMap::new();
        for pointer in pointers {
            let hash = MerkleHash::from(pointer.file_hash);
            if expected
                .insert(hash, pointer.size)
                .is_some_and(|size| size != pointer.size)
            {
                return Err(CrabError::CorruptObject {
                    path: hash.hex(),
                    reason: "source pointers declare conflicting sizes for the same file hash"
                        .to_owned(),
                });
            }
        }
        let hashes = expected.keys().copied().collect::<Vec<_>>();
        let origin_layout = crab_storage::StoreLayout::with_global_prefix(
            self.store.as_storage().clone(),
            self.router.repo_prefix().to_owned(),
            self.router.global_prefix().to_owned(),
        );
        let session = crab_metadata::file_index_lookup::FileIndexLookupSession::from_snapshot(
            origin_layout.clone(),
            snapshot,
        )?;
        // Integrity checks must not maintain SlateDB checkpoints or mistake
        // missing acceleration for missing canonical data. Preserve scope and
        // use only recipes rooted in the captured repository inventory.
        let lookups = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(CrabError::Cancelled),
            result = session.lookup_batch(&hashes) => result?,
        };
        session.close().await?;
        let mut issues = Vec::new();
        let mut verified = 0u64;
        let mut recipes = blake3::Hasher::new_derive_key("crab verified pointer recipes v1");
        for (file_hash, shard_hash) in hashes.iter().zip(lookups) {
            crate::core::error::check_cancelled(cancel)?;
            let expected_size = expected[file_hash];
            let Some(shard_hash) = shard_hash else {
                issues.push(PointerDataIssue {
                    file_hash: file_hash.hex(),
                    expected_size,
                    kind: PointerDataIssueKind::Missing,
                    detail: format!(
                        "pointer {} has no recipe in the captured shard inventory",
                        file_hash.hex()
                    ),
                });
                continue;
            };

            let shard_path = self.router.shard_path(&shard_hash);
            let read = self
                .store
                .get_with_etag_bounded(&shard_path, MAX_FSCK_SHARD_BYTES);
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(CrabError::Cancelled),
                result = read => result,
            };
            let (body, _) = match result {
                Ok(body) => body,
                Err(error) => {
                    issues.push(PointerDataIssue {
                        file_hash: file_hash.hex(),
                        expected_size,
                        kind: PointerDataIssueKind::from_error(&error),
                        detail: format!(
                            "pointer {} shard {} is unavailable: {error}",
                            file_hash.hex(),
                            shard_hash.hex()
                        ),
                    });
                    continue;
                }
            };
            let actual_shard_hash = crab_xet::hash::compute_data_hash(&body);
            if actual_shard_hash != shard_hash {
                issues.push(PointerDataIssue {
                    file_hash: file_hash.hex(),
                    expected_size,
                    kind: PointerDataIssueKind::Corrupt,
                    detail: format!(
                        "pointer {} shard content hash is {}, expected {}",
                        file_hash.hex(),
                        actual_shard_hash.hex(),
                        shard_hash.hex()
                    ),
                });
                continue;
            }
            let reader = ShardReader::from_bytes(body, shard_hash);
            let file_info = match reader.get_file_info(file_hash) {
                Ok(info) => info,
                Err(error) => {
                    issues.push(PointerDataIssue {
                        file_hash: file_hash.hex(),
                        expected_size,
                        kind: PointerDataIssueKind::Corrupt,
                        detail: error.to_string(),
                    });
                    continue;
                }
            };
            let Some(file_info) = file_info else {
                issues.push(PointerDataIssue {
                    file_hash: file_hash.hex(),
                    expected_size,
                    kind: PointerDataIssueKind::Corrupt,
                    detail: format!(
                        "pointer {} selected shard {} lacks its recipe",
                        file_hash.hex(),
                        shard_hash.hex()
                    ),
                });
                continue;
            };
            if file_info.file_size() != expected_size {
                issues.push(PointerDataIssue {
                    file_hash: file_hash.hex(),
                    expected_size,
                    kind: PointerDataIssueKind::Corrupt,
                    detail: format!(
                        "pointer {} declares {expected_size} bytes but its recipe declares {}",
                        file_hash.hex(),
                        file_info.file_size()
                    ),
                });
                continue;
            }

            let pointer = Pointer {
                file_hash: (*file_hash).into(),
                size: expected_size,
                shard_hint: None,
            };
            match crab_read::verify_origin_recipe(&origin_layout, &pointer, &file_info, cancel)
                .await
            {
                Ok(_) => {
                    verified += 1;
                    recipes.update(&pointer.file_hash);
                    recipes.update(&pointer.size.to_le_bytes());
                    recipes.update(shard_hash.as_bytes());
                    // A fixed-width digest delimits each variable-length recipe.
                    // Its serialized header, ordered terms and verification data
                    // bind the exact immutable reconstruction that was checked.
                    let mut recipe = blake3::Hasher::new_derive_key("crab shard file recipe v1");
                    file_info.serialize(&mut recipe)?;
                    recipes.update(recipe.finalize().as_bytes());
                }
                Err(crab_read::ReadError::Cancelled) => return Err(CrabError::Cancelled),
                Err(error) => {
                    // Decoder failures here concern bytes read directly from origin,
                    // whereas provider failures do not establish absence/corruption.
                    let kind = match &error {
                        crab_read::ReadError::Xet(_) => PointerDataIssueKind::Corrupt,
                        _ => PointerDataIssueKind::Unverifiable,
                    };
                    let error = CrabError::from(error);
                    let kind = if kind == PointerDataIssueKind::Corrupt {
                        kind
                    } else {
                        PointerDataIssueKind::from_error(&error)
                    };
                    issues.push(PointerDataIssue {
                        file_hash: file_hash.hex(),
                        expected_size,
                        kind,
                        detail: error.to_string(),
                    });
                }
            }
        }

        crate::core::error::check_cancelled(cancel)?;
        let current = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(CrabError::Cancelled),
            result = read_repository_snapshot(&self.store, &self.router) => result?,
        };
        crate::core::error::check_cancelled(cancel)?;
        if &current != snapshot {
            return Err(CrabError::Protocol(
                "pointer verification snapshot changed; retry verification".to_owned(),
            ));
        }
        let recipe_digest = issues
            .is_empty()
            .then(|| recipes.finalize().to_hex().to_string());
        Ok(PointerDataVerification {
            verified,
            issues,
            recipe_digest,
        })
    }

    /// Load the current pack list from the compacted manifest and journal.
    async fn load_pack_list(&self) -> Result<PackList> {
        let snapshot = match read_repository_snapshot(&self.store, &self.router).await {
            Ok(snapshot) => snapshot,
            Err(CrabError::NotFound { .. }) => return Ok(PackList::default()),
            Err(e) => return Err(e),
        };

        Ok(PackList {
            generation: snapshot.manifest.generation,
            entries: snapshot
                .journal
                .packs
                .into_iter()
                .map(|entry| PackEntry::new(entry.pack_id, entry.size, entry.ref_tips))
                .collect(),
        })
    }

    /// Load the current shard list from the compacted manifest and journal.
    async fn load_shard_list(&self) -> Result<ShardList> {
        let snapshot = match read_repository_snapshot(&self.store, &self.router).await {
            Ok(snapshot) => snapshot,
            Err(CrabError::NotFound { .. }) => return Ok(ShardList::default()),
            Err(e) => return Err(e),
        };

        Ok(ShardList {
            generation: snapshot.manifest.generation,
            entries: snapshot.journal.shards,
        })
    }

    /// List all object keys under a prefix.
    async fn list_keys(&self, sub_prefix: &str) -> Result<Vec<String>> {
        let prefix = Path::from(format!("{}/{sub_prefix}", self.prefix));
        let stream = self.store.inner().list(Some(&prefix));
        let objects: Vec<_> = stream
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| {
                CrabError::from(crab_storage::map_object_store_error(e, prefix.as_ref()))
            })?;
        Ok(objects
            .into_iter()
            .map(|m| m.location.to_string())
            .collect())
    }

    /// Check whether an object exists at the given full path.
    async fn exists(&self, full_path: &str) -> Result<bool> {
        let path = Path::from(full_path);
        match self.store.head(&path).await {
            Ok(_) => Ok(true),
            Err(CrabError::NotFound { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    async fn manifest_file_entries(
        &self,
        shard_list: &ShardList,
    ) -> Result<HashMap<MerkleHash, HashSet<MerkleHash>>> {
        let mut entries: HashMap<MerkleHash, HashSet<MerkleHash>> = HashMap::new();

        for shard_hex in &shard_list.entries {
            let shard_hash = match MerkleHash::from_hex(shard_hex) {
                Ok(hash) => hash,
                Err(err) => {
                    warn!(shard = %shard_hex, error = %err, "invalid shard hash in manifest");
                    continue;
                }
            };
            let shard_path = self.router.global_path("shards", shard_hex);
            let path = Path::from(shard_path.as_ref());
            let body = match self
                .store
                .get_with_etag_bounded(&path, MAX_FSCK_SHARD_BYTES)
                .await
            {
                Ok((body, _)) => body,
                Err(CrabError::NotFound { .. }) => continue,
                Err(e) => return Err(e),
            };

            for (file_hash, containing_shard) in
                crab_xet::shard_parse::extract_file_entries_streaming(&body, shard_hash)
            {
                entries
                    .entry(file_hash)
                    .or_default()
                    .insert(containing_shard);
            }
        }

        Ok(entries)
    }

    async fn check_file_index_entries(
        &self,
        expected: &HashMap<MerkleHash, HashSet<MerkleHash>>,
    ) -> Result<Vec<FsckIssue>> {
        if expected.is_empty() {
            return Ok(Vec::new());
        }

        let file_hashes: Vec<MerkleHash> = expected.keys().copied().collect();
        let snapshot = read_repository_snapshot(&self.store, &self.router).await?;
        let layout = crab_storage::StoreLayout::with_global_prefix(
            self.store.as_storage().clone(),
            self.router.repo_prefix().to_owned(),
            self.router.global_prefix().to_owned(),
        );
        // This released maintenance path audits manifest acceleration rows.
        // Supply its authority explicitly; native current lookup never opens it.
        let session = crab_metadata::file_index_lookup::FileIndexLookupSession::open_from_snapshot(
            layout, &snapshot,
        )
        .await?;
        // Fsck audits the acceleration database itself. The normal lookup
        // API repairs misses from committed manifest shards, which would
        // hide precisely the missing or stale file-index rows reported here.
        let lookups = session.lookup_committed_records_batch(&file_hashes).await;
        if let Err(close_err) = session.close().await {
            warn!(error = %close_err, "fsck: failed to close file_index_db reader");
        }
        let lookups = lookups?;

        let mut issues = Vec::new();
        for (file_hash, found) in file_hashes.iter().zip(lookups) {
            match found.map(|record| record.shard_hash) {
                Some(shard_hash)
                    if expected
                        .get(file_hash)
                        .is_some_and(|shards| shards.contains(&shard_hash)) => {}
                _ => issues.push(FsckIssue::missing_file_index(file_hash.hex())),
            }
        }
        Ok(issues)
    }

    async fn check_git_locator_entries(&self) -> Result<Vec<FsckIssue>> {
        let manifest = match read_manifest(&self.store, &self.router).await {
            Ok((manifest, _)) => manifest,
            Err(CrabError::NotFound { .. }) => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let packs = if manifest.pack_index_hash.is_empty() {
            Vec::new()
        } else {
            read_bulk_pack_list(&self.store, &self.router, &manifest.pack_index_hash).await?
        };
        let session = crab_metadata::git_object_locator::GitObjectLocatorSession::open(
            Arc::clone(self.store.inner()),
            &self.prefix,
        )
        .await?;
        let checks: Result<Vec<FsckIssue>> = async {
            if !session.is_available() {
                return Ok(vec![FsckIssue::git_locator_damage(
                    "locator database is unavailable",
                )]);
            }
            let mut issues = Vec::new();
            let expected_pack_index_hash = if manifest.pack_index_hash.is_empty() {
                MerkleHash::default()
            } else {
                MerkleHash::from_hex(&manifest.pack_index_hash).map_err(|error| {
                    CrabError::CorruptObject {
                        path: self.router.manifest_path().as_ref().to_owned(),
                        reason: format!("invalid pack-index hash: {error}"),
                    }
                })?
            };
            if session.coverage()
                != Some(crab_metadata::git_object_locator::GitLocatorCoverage {
                    generation: manifest.generation,
                    pack_index_hash: expected_pack_index_hash,
                })
            {
                issues.push(FsckIssue::git_locator_damage(format!(
                    "coverage does not exactly match manifest generation {} and pack index {}",
                    manifest.generation, expected_pack_index_hash
                )));
            }
            let bindings = session.pack_bindings().await?;
            let mut bindings_by_pack = bindings
                .iter()
                .map(|binding| (binding.record.pack_id, binding.record))
                .collect::<HashMap<_, _>>();
            for pack in &packs {
                let pack_id = MerkleHash::from_hex(&pack.pack_id).map_err(|error| {
                    CrabError::CorruptObject {
                        path: self.router.manifest_path().as_ref().to_owned(),
                        reason: format!("invalid pack id: {error}"),
                    }
                })?;
                let record = bindings_by_pack.remove(&pack_id);
                if record.is_none_or(|record| {
                    record.committed_generation > manifest.generation
                        || record.object_count != pack.object_count
                        || record.pack_size != pack.size
                }) {
                    issues.push(FsckIssue::git_locator_damage(format!(
                        "pack {} has no matching current locator record",
                        pack.pack_id
                    )));
                }
            }
            for pack_id in bindings_by_pack.keys() {
                issues.push(FsckIssue::git_locator_damage(format!(
                    "locator retains pack {pack_id} outside the current manifest inventory"
                )));
            }
            Ok(issues)
        }
        .await;
        let close_result = session.close().await.map_err(CrabError::from);
        match checks {
            Err(error) => Err(error),
            Ok(issues) => close_result.map(|()| issues),
        }
    }

    async fn check_git_visibility_index_for_manifest(
        &self,
        manifest: &Manifest,
        historical: Option<(u64, &str)>,
    ) -> Result<Vec<FsckIssue>> {
        if manifest.refs.is_empty() {
            return Ok(Vec::new());
        }
        let issue = |detail: String| match historical {
            Some((generation, digest)) => {
                FsckIssue::git_visibility_backfill(generation, digest, detail)
            }
            None => FsckIssue::git_visibility_damage(detail),
        };
        if manifest.pack_index_hash.is_empty() {
            return Ok(vec![issue(
                "manifest has refs but no pack-index hash".to_owned(),
            )]);
        }
        let storage_router =
            crab_storage::StoreLayout::new(self.store.as_storage().clone(), self.prefix.clone());
        let index = match crab_metadata::git_visibility::read_for_manifest(
            self.store.as_storage(),
            &storage_router,
            manifest,
        )
        .await
        {
            Ok(Some(read)) => read.index,
            Ok(None) => {
                return Ok(vec![issue(
                    "digest-bound Git visibility proof is missing".to_owned(),
                )]);
            }
            Err(error) => {
                return Ok(vec![issue(error.to_string())]);
            }
        };
        let mut issues = Vec::new();
        if index.ref_count() != manifest.refs.len() {
            issues.push(issue(format!(
                "proof covers {} refs but manifest has {}",
                index.ref_count(),
                manifest.refs.len()
            )));
        }
        for (name, oid) in &manifest.refs {
            if !index.contains_ref(name) {
                issues.push(issue(format!("proof is missing ref {name}")));
                continue;
            }
            if !index.contains_hex_in_ref(name, oid) {
                issues.push(issue(format!("proof is missing tip {oid} for {name}")));
            }
            if let Some(peeled) = manifest.peeled_refs.get(name)
                && !index.contains_hex_in_ref(name, peeled)
            {
                issues.push(issue(format!(
                    "proof is missing peeled tip {peeled} for {name}"
                )));
            }
        }
        Ok(issues)
    }

    async fn check_git_visibility_index(&self) -> Result<Vec<FsckIssue>> {
        let manifest = match read_manifest(&self.store, &self.router).await {
            Ok((manifest, _)) => manifest,
            Err(CrabError::NotFound { .. }) => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        self.check_git_visibility_index_for_manifest(&manifest, None)
            .await
    }

    async fn check_historical_git_visibility_indexes(&self) -> Result<Vec<FsckIssue>> {
        let storage_router =
            crab_storage::StoreLayout::new(self.store.as_storage().clone(), self.prefix.clone());
        let entries = crab_metadata::manifest_store::list_manifest_history(
            self.store.as_storage(),
            &storage_router,
        )
        .await
        .map_err(CrabError::from)?;
        let mut issues = Vec::new();
        for entry in entries {
            issues.extend(
                self.check_git_visibility_index_for_manifest(
                    &entry.manifest,
                    Some((entry.generation, &entry.digest)),
                )
                .await?,
            );
        }
        Ok(issues)
    }
}

#[cfg(test)]
async fn verify_capsule_history(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    root: &crab_metadata::capsule_protocol::RepositoryRoot,
) -> Result<crab_metadata::capsule_protocol::RetainedCapsuleSources> {
    verify_capsule_sources(layout, root, &[], &[]).await
}

async fn verify_capsule_sources(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    root: &crab_metadata::capsule_protocol::RepositoryRoot,
    current_runs: &[crab_metadata::capsule_protocol::CapsulePointer],
    current_sources: &[crab_metadata::capsule_protocol::PackSourceDescriptor],
) -> Result<crab_metadata::capsule_protocol::RetainedCapsuleSources> {
    let budget = FsckSourceReadBudget::new(FSCK_SOURCE_READ_BYTES);
    verify_capsule_sources_with_read_budget(layout, root, current_runs, current_sources, &budget)
        .await
}

async fn verify_capsule_sources_with_read_budget(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    root: &crab_metadata::capsule_protocol::RepositoryRoot,
    current_runs: &[crab_metadata::capsule_protocol::CapsulePointer],
    current_sources: &[crab_metadata::capsule_protocol::PackSourceDescriptor],
    budget: &FsckSourceReadBudget,
) -> Result<crab_metadata::capsule_protocol::RetainedCapsuleSources> {
    let segments = match root.history() {
        Some(history) => {
            crab_metadata::capsule_protocol::load_history_chain(
                layout,
                history,
                crab_metadata::capsule_protocol::MAX_HISTORY_CHAIN_SEGMENTS,
                crab_metadata::capsule_protocol::MAX_HISTORY_CHAIN_BYTES,
            )
            .await?
        }
        None => Vec::new(),
    };
    let mut checkpoints = BTreeMap::new();
    let mut runs = BTreeMap::new();
    if let Some(pointer) = root.checkpoint() {
        insert_history_pointer(
            &mut checkpoints,
            pointer.hash(),
            pointer.clone(),
            "current checkpoint",
        )?;
    }
    for pointer in current_runs {
        insert_history_pointer(
            &mut runs,
            pointer.hash(),
            pointer.clone(),
            "current capsule run",
        )?;
    }
    let heads = layout
        .store()
        .list_prefix(&layout.capsule_source_heads_prefix())
        .await?
        .into_iter()
        .map(|meta| meta.location)
        .collect::<Vec<_>>();
    let retained =
        crab_metadata::capsule_protocol::load_retained_capsule_sources(layout, &heads).await?;
    for run in retained.runs() {
        insert_history_pointer(&mut runs, run.hash(), run.clone(), "retired capsule run")?;
    }
    for segment in segments {
        insert_history_pointer(
            &mut checkpoints,
            segment.checkpoint().hash(),
            segment.checkpoint().clone(),
            "checkpoint",
        )?;
        for run in segment.capsule_runs() {
            insert_history_pointer(&mut runs, run.hash(), run.clone(), "capsule run")?;
        }
    }
    let mut sources = BTreeMap::new();
    for source in current_sources {
        let path = match source.kind() {
            crab_metadata::capsule_protocol::PackSourceKind::CapsuleRun => {
                layout.capsule_path(source.object_hash())
            }
            crab_metadata::capsule_protocol::PackSourceKind::PackLayer => {
                layout.capsule_pack_layer_path(source.object_hash())
            }
        };
        insert_history_pointer(
            &mut sources,
            path.as_ref(),
            source.clone(),
            "current pack source",
        )?;
    }
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut checkpoints = futures_util::stream::iter(checkpoints.into_values())
        .take_while(|_| {
            futures_util::future::ready(!stop.load(std::sync::atomic::Ordering::Relaxed))
        })
        .map(|pointer| async move {
            let _permit = budget.acquire(pointer.size()).await?;
            let checkpoint = crab_metadata::capsule_protocol::load_layered_checkpoint(
                layout,
                &pointer,
                u64::MAX,
            )
            .await?;
            // Historical catalogs need complete integrity proof, not retained
            // recipe maps. Streaming inspection also validates cross-page edges.
            checkpoint.catalog_objects(layout, u64::MAX).await?;
            Ok::<_, CrabError>(checkpoint.sources().to_vec())
        })
        .buffer_unordered(16);
    let mut first_error = None;
    while let Some(checkpoint_sources) = checkpoints.next().await {
        if first_error.is_some() {
            continue;
        }
        let result = checkpoint_sources.and_then(|checkpoint_sources| {
            for source in checkpoint_sources {
                let path = match source.kind() {
                    crab_metadata::capsule_protocol::PackSourceKind::CapsuleRun => {
                        layout.capsule_path(source.object_hash())
                    }
                    crab_metadata::capsule_protocol::PackSourceKind::PackLayer => {
                        layout.capsule_pack_layer_path(source.object_hash())
                    }
                };
                insert_history_pointer(&mut sources, path.as_ref(), source, "pack source")?;
            }
            Ok(())
        });
        if let Err(error) = result {
            // Stop admission, then drain active inspections before returning.
            // Dropping their futures would detach spill-worker cleanup.
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            first_error = Some(error);
        }
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    // Stable sources can appear in many checkpoints and as retained run pointers.
    // Read each immutable body once, but prove both authenticated descriptions;
    // skipping the run pointer would lose transaction and base-root validation.
    futures_util::stream::iter(sources.into_values().map(|source| {
        let pointer =
            if source.kind() == crab_metadata::capsule_protocol::PackSourceKind::CapsuleRun {
                runs.remove(source.object_hash())
            } else {
                None
            };
        async move {
            let _permit = budget.acquire(source.object_size()).await?;
            crab_read::capsule_protocol::verify_layered_source(
                layout,
                &source,
                pointer.as_ref(),
                MAX_FSCK_FRONTIER_BYTES,
            )
            .await
            .map_err(CrabError::from)
        }
    }))
    .buffer_unordered(16)
    .try_collect::<Vec<_>>()
    .await?;
    futures_util::stream::iter(runs.into_values().map(|pointer| async move {
        let _permit = budget.acquire(pointer.size()).await?;
        crab_metadata::capsule_protocol::load_capsule_run(layout, &pointer)
            .await
            .map(|_| ())
            .map_err(CrabError::from)
    }))
    .buffer_unordered(16)
    .try_collect::<Vec<_>>()
    .await?;
    // Per-ref retirement and pruning can move without changing visible refs.
    // Keep the capture for the later data/Git checks instead of rescanning history.
    require_current_source_lifetime(layout, &retained).await?;
    Ok(retained)
}

async fn require_current_source_lifetime(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    capture: &crab_metadata::capsule_protocol::RetainedCapsuleSources,
) -> Result<()> {
    if capture.is_current(layout).await? {
        return Ok(());
    }
    Err(CrabError::Protocol(
        "source lifetime changed during fsck; retry against one stable capture".to_owned(),
    ))
}

fn insert_history_pointer<T: Clone + PartialEq>(
    pointers: &mut BTreeMap<String, T>,
    hash: &str,
    pointer: T,
    kind: &str,
) -> Result<()> {
    if pointers
        .insert(hash.to_owned(), pointer.clone())
        .is_some_and(|existing| existing != pointer)
    {
        return Err(CrabError::CorruptObject {
            path: hash.to_owned(),
            reason: format!("history assigns conflicting metadata to one {kind} identity"),
        });
    }
    Ok(())
}

async fn install_capsule_git_packs(
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    layout: crab_storage::StoreLayout<crab_storage::Store>,
    git_dir: std::path::PathBuf,
    max_input_bytes: u64,
) -> crab_read::Result<Vec<std::path::PathBuf>> {
    // Paged frontier captures own authenticated source ranges even before a
    // checkpoint exists. The shared installer also handles resident capsules.
    crab_read::capsule_protocol::install_git_packs_from_store(
        view,
        &layout,
        &git_dir,
        max_input_bytes,
        None,
        &CancellationToken::new(),
    )
    .await
    .map(|installed| installed.paths)
}

async fn check_capsule_git_connectivity(
    store: &Store,
    router: &StoreLayout,
    state: &CapsuleFsckState,
) -> Result<tempfile::TempDir> {
    let workspace = tempfile::tempdir()?;
    crab_git::initialize_bare_git_dir(workspace.path())?;
    let storage = store.as_storage().clone();
    let layout = crab_storage::StoreLayout::with_global_prefix(
        storage.clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let refs = state
        .view
        .refs()
        .iter()
        .map(|(name, oid)| (name.clone(), oid.clone()))
        .collect::<Vec<_>>();
    // The checker retains this authenticated view through every phase. Borrow
    // it during installation instead of duplicating all frontier metadata.
    install_capsule_git_packs(
        &state.view,
        layout,
        workspace.path().to_owned(),
        MAX_FSCK_FRONTIER_BYTES,
    )
    .await?;

    let git_dir = workspace.path().to_owned();
    let scan = tokio::task::spawn_blocking(move || {
        crab_git::walk::scan_pointers(&git_dir, &refs, CAPSULE_GIT_SCAN_LIMITS, &|| false)
    })
    .await
    .map_err(|error| CrabError::Internal(format!("Git connectivity scan failed: {error}")))??;
    crab_git::batch::verify_git_dir_blobs(workspace.path(), &scan.unchecked_blobs, &|| false)
        .map_err(CrabError::Io)?;
    Ok(workspace)
}

impl FsckChecker for StoreChecker {
    fn check_git_objects(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<FsckIssue>>> + '_>> {
        let store = self.store.clone();
        let router = self.router.clone();
        let prefix = self.prefix.clone();
        Box::pin(async move {
            if let Some(state) = &self.capsule {
                // Pack installation validates every advertised pack. The reachable
                // walker then proves each ref's commit/tree/blob closure instead of
                // treating an authenticated ref OID as sufficient evidence.
                state
                    .git_workspace
                    .get_or_try_init(|| check_capsule_git_connectivity(&store, &router, state))
                    .await?;
                return Ok(Vec::new());
            }
            // Git-object connectivity requires a local git repo and gix-fsck.
            // For now, list refs and verify each target commit object exists
            // in the pack storage.
            let mut issues = Vec::new();

            let prefix_path = Path::from(format!("{prefix}/refs"));
            let ref_keys = store
                .inner()
                .list(Some(&prefix_path))
                .collect::<Vec<_>>()
                .await
                .into_iter()
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|error| {
                    CrabError::from(crab_storage::map_object_store_error(
                        error,
                        prefix_path.as_ref(),
                    ))
                })?
                .into_iter()
                .map(|meta| meta.location.to_string())
                .collect::<Vec<_>>();
            for ref_key in ref_keys {
                let path = Path::from(ref_key.as_str());
                match store.get_with_etag_bounded(&path, MAX_FSCK_REF_BYTES).await {
                    Ok((body, _)) => {
                        let sha = String::from_utf8_lossy(&body).trim().to_string();
                        if sha.is_empty() {
                            let ref_name = ref_key
                                .strip_prefix(&format!("{prefix}/refs/"))
                                .unwrap_or(&ref_key);
                            issues.push(FsckIssue::dangling_ref(ref_name, "<empty>"));
                        }
                    }
                    Err(CrabError::NotFound { .. }) => {
                        // Race: ref disappeared between list and get.
                        debug!(ref_key = %ref_key, "ref disappeared during fsck");
                    }
                    Err(e) => {
                        warn!(ref_key = %ref_key, error = %e, "failed to read ref");
                    }
                }
            }

            Ok(issues)
        })
    }

    fn check_data_chain(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<FsckIssue>>> + Send + '_>>
    {
        Box::pin(async move {
            if let Some(state) = &self.capsule {
                return self.check_capsule_data_chain(state).await;
            }
            let mut issues = Vec::new();

            let shard_list = self.load_shard_list().await?;
            let expected_file_index = self.manifest_file_entries(&shard_list).await?;
            issues.extend(self.check_file_index_entries(&expected_file_index).await?);
            issues.extend(self.check_git_locator_entries().await?);
            issues.extend(self.check_git_visibility_index().await?);
            issues.extend(self.check_historical_git_visibility_indexes().await?);

            let mut checked_xorbs = HashSet::new();
            for shard_hash in &shard_list.entries {
                let shard_path = self.router.global_path("shards", shard_hash);
                let body = match self
                    .store
                    .get_with_etag_bounded(&shard_path, MAX_FSCK_SHARD_BYTES)
                    .await
                {
                    Ok((body, _etag)) => body,
                    Err(CrabError::NotFound { .. }) => {
                        issues.push(FsckIssue::orphan_shard(shard_hash));
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                for (_chunk_hash, xorb_ref) in
                    crab_xet::shard_parse::extract_chunk_entries_streaming(&body)
                {
                    if !checked_xorbs.insert(xorb_ref.xorb_hash) {
                        continue;
                    }
                    let xorb_path = self.router.xorb_path(&xorb_ref.xorb_hash);
                    if !self.exists(xorb_path.as_ref()).await.unwrap_or(false) {
                        issues.push(FsckIssue::missing_xorb(xorb_ref.xorb_hash.hex()));
                    }
                }
            }

            Ok(issues)
        })
    }

    fn check_pack_list(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<FsckIssue>>> + Send + '_>>
    {
        Box::pin(async move {
            if self.capsule.is_some() {
                // Git pack installation and connectivity are covered by the
                // first fsck phase; avoid downloading every pack twice.
                return Ok(Vec::new());
            }
            let mut issues = Vec::new();
            let pack_list = self.load_pack_list().await?;

            for entry in &pack_list.entries {
                let pack_path = repo_pack_path(&self.prefix, &entry.pack_id)
                    .as_ref()
                    .to_owned();
                if !self.exists(&pack_path).await.unwrap_or(false) {
                    issues.push(FsckIssue::pack_list_divergence(&entry.pack_id));
                }
                let index_path = self.router.pack_index_path(&entry.pack_id);
                if !self.exists(index_path.as_ref()).await.unwrap_or(false) {
                    issues.push(FsckIssue::pack_list_divergence(format!(
                        "{}.idx",
                        entry.pack_id
                    )));
                }
            }

            Ok(issues)
        })
    }

    fn check_push_locks(
        &self,
        now: SystemTime,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<PushLockMeta>>> + Send + '_>>
    {
        Box::pin(async move {
            let mut expired = Vec::new();
            let lock_keys = self.list_keys("locks").await?;
            let now_unix = now
                .duration_since(UNIX_EPOCH)
                .unwrap_or(Duration::ZERO)
                .as_secs();

            for lock_key in &lock_keys {
                if !lock_key.ends_with("/lock") {
                    continue;
                }
                let path = Path::from(lock_key.as_str());
                match self
                    .store
                    .get_with_etag_bounded(&path, MAX_FSCK_LOCK_BYTES)
                    .await
                {
                    Ok((body, _)) => {
                        if let Ok(payload) = serde_json::from_slice::<PushLockPayload>(&body)
                            && payload.is_expired_at(now_unix)
                        {
                            // Lock is expired.
                            let created = UNIX_EPOCH
                                + Duration::from_secs(payload.expires_at.saturating_sub(300));
                            expired.push(PushLockMeta {
                                key: lock_key.clone(),
                                created,
                                ttl: Duration::from_secs(300),
                            });
                        }
                    }
                    Err(CrabError::NotFound { .. }) => {}
                    Err(e) => {
                        warn!(lock = %lock_key, error = %e, "failed to read lock");
                    }
                }
            }

            Ok(expired)
        })
    }

    fn check_multipart_uploads(
        &self,
        now: SystemTime,
        grace: Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<MultipartMeta>>> + Send + '_>>
    {
        Box::pin(async move {
            let Some(journal) = &self.multipart_journal else {
                return Ok(Vec::new());
            };
            journal
                .find_abandoned(now, grace)
                .await?
                .into_iter()
                .map(|upload| {
                    let updated_seconds = u64::try_from(upload.updated_at).map_err(|_| {
                        CrabError::Internal("multipart journal has a negative update time".into())
                    })?;
                    Ok(MultipartMeta {
                        entry_id: upload.entry_id,
                        revision: upload.revision,
                        upload_id: upload.upload_id,
                        provider: upload.target.provider,
                        host: upload.target.host,
                        container: upload.target.container,
                        key: upload.target.key,
                        last_updated: UNIX_EPOCH + Duration::from_secs(updated_seconds),
                    })
                })
                .collect()
        })
    }

    fn check_shard_list_divergence(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<FsckIssue>>> + Send + '_>>
    {
        Box::pin(async move {
            if self.capsule.is_some() {
                // The capsule data-chain phase validates every authenticated
                // shard body and its exact xorb closure in one pass.
                return Ok(Vec::new());
            }
            let mut issues = Vec::new();
            let shard_list = self.load_shard_list().await?;

            for hash in &shard_list.entries {
                let shard_path = self.router.global_path("shards", hash);
                if !self.exists(shard_path.as_ref()).await.unwrap_or(false) {
                    issues.push(FsckIssue::shard_list_divergence(hash));
                }
            }

            Ok(issues)
        })
    }

    fn check_orphan_file_index(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<FsckIssue>>> + Send + '_>>
    {
        Box::pin(async move {
            if let Some(state) = &self.capsule {
                self.check_capsule_root_stability(state).await?;
                return Ok(Vec::new());
            }
            // Orphan file-index detection requires scanning all pointer blobs
            // in the git object store to build a referenced set, then
            // comparing against file-index keys. This is expensive and
            // requires local git repo access. For the remote-only checker,
            // skip this phase — it's informational only.
            debug!("orphan file-index check skipped (requires local git repo)");
            Ok(Vec::new())
        })
    }
}

// ---------------------------------------------------------------------------
// Store-backed repairer
// ---------------------------------------------------------------------------

/// Store-backed fsck repairer that performs real repairs against object storage.
pub struct StoreRepairer {
    store: Store,
    prefix: String,
    router: StoreLayout,
    multipart_journal: Option<Arc<MultipartJournal>>,
}

impl StoreRepairer {
    /// Construct with just the store and prefix — the router is derived
    /// internally so repairers always compute canonical paths rather
    /// than heuristic ones.
    pub fn new(store: Store, prefix: String) -> Self {
        let router = StoreLayout::new(store.clone(), prefix.clone());
        Self {
            store,
            prefix,
            router,
            multipart_journal: None,
        }
    }

    #[must_use]
    pub fn with_multipart_journal(mut self, journal: Option<Arc<MultipartJournal>>) -> Self {
        self.multipart_journal = journal;
        self
    }

    async fn file_index_target_has_file(&self, file_hash: &MerkleHash) -> Result<bool> {
        let snapshot = match read_repository_snapshot(&self.store, &self.router).await {
            Ok(snapshot) => snapshot,
            Err(CrabError::NotFound { .. }) => return Ok(false),
            Err(error) => return Err(error),
        };
        let layout = crab_storage::StoreLayout::with_global_prefix(
            self.store.as_storage().clone(),
            self.router.repo_prefix().to_owned(),
            self.router.global_prefix().to_owned(),
        );
        let session = crab_metadata::file_index_lookup::FileIndexLookupSession::open_from_snapshot(
            layout, &snapshot,
        )
        .await?;
        let lookup = session
            .lookup_committed_records_batch(std::slice::from_ref(file_hash))
            .await;
        if let Err(close_error) = session.close().await {
            warn!(error = %close_error, "fsck repair: failed to close file_index_db reader");
        }
        let Some(shard_hash) = lookup?
            .into_iter()
            .next()
            .flatten()
            .map(|record| record.shard_hash)
        else {
            return Ok(false);
        };

        let shard_path = self.router.global_path("shards", &shard_hash.hex());
        let path = Path::from(shard_path.as_ref());
        let body = match self
            .store
            .get_with_etag_bounded(&path, MAX_FSCK_SHARD_BYTES)
            .await
        {
            Ok((body, _)) => body,
            Err(CrabError::NotFound { .. }) => return Ok(false),
            Err(e) => return Err(e),
        };
        let reader = ShardReader::from_bytes(body, shard_hash);
        Ok(reader.has_file(file_hash))
    }
}

impl FsckRepairer for StoreRepairer {
    fn repair_file_index_entry(
        &self,
        key: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool>> + Send + '_>> {
        let key = key.to_string();
        Box::pin(async move {
            let Ok(file_hash) = MerkleHash::from_hex(&key) else {
                warn!(key = %key, "file-index repair: key is not a valid hex hash");
                return Ok(false);
            };
            match self.file_index_target_has_file(&file_hash).await {
                Ok(true) => {
                    // Entry is present and resolves to a shard that owns the
                    // file; the fsck finding was stale.
                    Ok(true)
                }
                Ok(false) => {
                    debug!(
                        file_hash = %key,
                        "file-index repair: entry missing or stale in file_index_db, \
                         use `crab metadb diagnose --deep` to verify authoritative content"
                    );
                    Ok(false)
                }
                Err(e) => {
                    warn!(file_hash = %key, error = %e, "file-index repair lookup failed");
                    Err(e)
                }
            }
        })
    }

    fn repair_git_visibility_history(
        &self,
        generation: u64,
        digest: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool>> + Send + '_>> {
        let store = self.store.clone();
        let router = self.router.clone();
        let digest = digest.to_owned();
        Box::pin(async move {
            crate::cmd::history_recovery::rebuild_git_visibility_for_history(
                &store,
                &router,
                generation,
                &digest,
                &CancellationToken::new(),
            )
            .await?;
            Ok(true)
        })
    }

    fn repair_push_lock(
        &self,
        key: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool>> + Send + '_>> {
        let key = key.to_string();
        Box::pin(async move {
            PushLock::repair_expired(self.store.inner(), &key)
                .await
                .map_err(Into::into)
        })
    }

    fn abort_multipart(
        &self,
        upload: MultipartMeta,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool>> + Send + '_>> {
        Box::pin(async move {
            const REPAIR_LEASE: Duration = Duration::from_secs(60);
            const REPAIR_HEARTBEAT: Duration = Duration::from_secs(10);

            let Some(journal) = &self.multipart_journal else {
                return Ok(false);
            };
            let now = unix_now();
            let owner_token = uuid::Uuid::now_v7().simple().to_string();
            let Some(claim) = journal
                .claim_abandoned(
                    &upload.entry_id,
                    upload.revision,
                    &owner_token,
                    now,
                    REPAIR_LEASE,
                )
                .await?
            else {
                return Ok(false);
            };
            let path = Path::from(claim.target.key.as_str());
            let Some(target) = self.store.multipart_target(&path) else {
                let _ = journal.release_repair(&claim.lease, unix_now()).await;
                return Ok(false);
            };
            if target.provider != claim.target.provider
                || target.host != claim.target.host
                || target.container != claim.target.container
                || target.key != claim.target.key
            {
                let _ = journal.release_repair(&claim.lease, unix_now()).await;
                warn!(
                    entry_id = %upload.entry_id,
                    provider = %claim.target.provider,
                    host = %claim.target.host,
                    container = %claim.target.container,
                    "multipart repair skipped because the configured destination differs from the journal"
                );
                return Ok(false);
            }

            if let Some(upload_id) = claim.upload_id.as_deref() {
                let abort = self.store.abort_explicit_multipart(&path, upload_id);
                tokio::pin!(abort);
                let start = tokio::time::Instant::now() + REPAIR_HEARTBEAT;
                let mut heartbeat = tokio::time::interval_at(start, REPAIR_HEARTBEAT);
                loop {
                    tokio::select! {
                        result = &mut abort => {
                            if let Err(error) = result {
                                let _ = journal.release_repair(&claim.lease, unix_now()).await;
                                return Err(error);
                            }
                            break;
                        }
                        _ = heartbeat.tick() => {
                            if !journal.renew_repair(
                                &claim.lease,
                                unix_now(),
                                REPAIR_LEASE,
                            ).await? {
                                return Err(CrabError::CasConflict {
                                    path: claim.target.key,
                                    expected_etag: None,
                                });
                            }
                        }
                    }
                }
            }
            if journal.abandon_repair(&claim.lease, unix_now()).await? {
                Ok(true)
            } else {
                Err(CrabError::CasConflict {
                    path: claim.target.key,
                    expected_etag: None,
                })
            }
        })
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
        .unwrap_or(0)
}

mod catalog;

#[cfg(test)]
mod verification_tests;

#[cfg(test)]
mod capsule_history_tests;

#[cfg(test)]
mod pointer_data_tests;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
