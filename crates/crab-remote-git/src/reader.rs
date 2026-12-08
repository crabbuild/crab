#[cfg(test)]
mod deep_delta_tests;
mod delta_plan;
mod edge_batch;
mod edge_entry;
mod index_batch;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use bytes::Bytes;
use crab_git::{delta, pack::VerifiedPackIdentity};
use crab_metadata::capsule_protocol::LayeredVisibilityReader;
use crab_metadata::git_object_locator::{
    GitObjectLocation, GitObjectLocator, GitObjectLocatorSession, GitObjectLookup,
    GitPackInventoryEntry, PagedGitObjectIndex,
};
use crab_storage::{
    Store, repo_pack_index_path, repo_pack_kind_metadata_path, repo_pack_path,
    repo_pack_reverse_index_path,
};
use crab_xet::hash::MerkleHash;
use futures_util::stream::{self, StreamExt};
use gix_pack::data::entry::Header;
use object_store::path::Path as ObjectPath;
use sha1::{Digest, Sha1};
use tokio_util::sync::CancellationToken;

use crate::budget::OperationBudget;
use crate::pack::PackStreamVerifier;
use crate::{BudgetDimension, RemoteGitRuntime, RepositoryIdentity};
use crate::{CorruptionStage, Error, InflatedEntryError, RepositoryStateError, Result};

pub(crate) const PACK_FILE_BUFFER_BYTES: usize = 1024 * 1024;

/// Resource limits applied to one remote Git object read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReaderLimits {
    /// Maximum compressed bytes fetched for one pack entry.
    pub max_packed_entry_bytes: u64,
    /// Maximum inflated bytes for an object or delta program.
    pub max_inflated_entry_bytes: u64,
    /// Maximum reconstructed Git object size.
    pub max_object_bytes: u64,
    /// Maximum pack-index size retained in memory.
    pub max_pack_index_bytes: u64,
    /// Maximum number of deltas resolved for one object.
    pub max_delta_depth: usize,
}

impl Default for ReaderLimits {
    fn default() -> Self {
        Self {
            max_packed_entry_bytes: 64 * 1024 * 1024,
            max_inflated_entry_bytes: 64 * 1024 * 1024,
            max_object_bytes: 64 * 1024 * 1024,
            max_pack_index_bytes: 128 * 1024 * 1024,
            max_delta_depth: 128,
        }
    }
}

impl ReaderLimits {
    pub(crate) fn from_options(options: crate::RepositoryOptions) -> Self {
        let object = options.object_limits();
        Self {
            max_packed_entry_bytes: object.max_packed_entry_bytes,
            max_inflated_entry_bytes: object.max_inflated_entry_bytes,
            max_object_bytes: object.max_object_bytes,
            max_pack_index_bytes: object.max_pack_index_bytes,
            max_delta_depth: object.max_delta_depth,
        }
    }

    fn validate(self) -> Result<Self> {
        for (name, value) in [
            ("max_packed_entry_bytes", self.max_packed_entry_bytes),
            ("max_inflated_entry_bytes", self.max_inflated_entry_bytes),
            ("max_object_bytes", self.max_object_bytes),
            ("max_pack_index_bytes", self.max_pack_index_bytes),
            ("max_delta_depth", self.max_delta_depth as u64),
        ] {
            if value == 0 {
                return Err(Error::InvalidLimit { name });
            }
        }
        Ok(self)
    }
}

/// A verified, fully reconstructed Git object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteGitObject {
    /// Object ID verified against `kind` and `data`.
    pub oid: gix_hash::ObjectId,
    /// Git object kind inherited from the full base of any delta chain.
    pub kind: gix_object::Kind,
    /// Canonical uncompressed object payload, without the Git hash header.
    pub data: Bytes,
}

pub(crate) type GitObject = RemoteGitObject;

// Limit merging, not individual entries: a larger admitted entry still needs
// one complete range. ReaderLimits and OperationBudget bound that request.
const MAX_COALESCED_RANGE_BYTES: u64 = 8 * 1024 * 1024;
// Include small gaps to avoid a separate object-store request for each entry.
const MAX_COALESCED_GAP_BYTES: u64 = 32 * 1024;
// Capsule-run members share immutable objects with larger, authenticated gaps
// than standalone packs. Bound each source-backed request and its overread.
const MAX_COALESCED_SOURCE_RANGE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_COALESCED_SOURCE_GAP_BYTES: u64 = 64 * 1024;
const MAX_COALESCED_SOURCE_EXTRA_BYTES: u64 = 4 * 1024 * 1024;
const DELTA_PREFETCH_BATCH_SIZE: usize = 50_000;
const MATERIALIZE_CHUNK_SIZE: usize = 256;
// Small hashes stay inline; larger bodies must yield the async executor.
const INLINE_CHECKSUM_BYTES: usize = 64 * 1024;
const REQUESTED_OBJECT_SIZE: &str = "requested object bytes";
// Large object batches are cheaper to resolve from the immutable pack indexes
// than from one metadata point read per OID. Small reads retain the catalog
// path because loading an index would cost more than the lookup it replaces.
const PACK_INDEX_LOOKUP_MIN_OBJECTS: usize = 256;
const PACK_INDEX_LOAD_CONCURRENCY: usize = 4;

#[derive(Clone)]
struct CoalescedRangeEntry {
    oid: gix_hash::ObjectId,
    locator: GitObjectLocator,
    source_start: u64,
}

enum CoalescedRangeSource {
    Pack(MerkleHash),
    Object(ObjectPath),
}

struct CoalescedRange {
    source: CoalescedRangeSource,
    start: u64,
    end: u64,
    extra_bytes: u64,
    entries: Vec<CoalescedRangeEntry>,
}

struct PackedRangePlan {
    ranges: Vec<CoalescedRange>,
    selected: HashMap<PackedEntryKey, (gix_hash::ObjectId, GitObjectLocator)>,
}

struct DeltaReadState {
    max_object_bytes: u64,
    root_size_limit: Option<u64>,
    remaining_depth: usize,
    ancestors: HashSet<PackedEntryKey>,
    replan: Arc<AtomicBool>,
    planned_bases: Option<Arc<HashMap<PackedEntryKey, (gix_hash::ObjectId, GitObjectLocator)>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteGitObjectMetadata {
    /// Object ID whose packed entry was inspected.
    pub oid: gix_hash::ObjectId,
    /// Verified or pack-header-derived Git object kind.
    pub kind: gix_object::Kind,
    /// Reconstructed Git object size in bytes.
    pub size: u64,
}

type PackedEntryKey = (MerkleHash, u64);

#[derive(Debug, Clone)]
pub(crate) struct RemoteGitPackedEntry {
    pub(crate) pack_id: MerkleHash,
    // REF bases resolve only during materialization so raw passthrough does
    // not fetch indexes for entries it can copy without decoding.
    pub(crate) base_locator: Option<GitObjectLocator>,
    pub(crate) oid: gix_hash::ObjectId,
    pub(crate) pack_offset: u64,
    pub(crate) header: Header,
    pub(crate) decompressed_size: u64,
    pub(crate) header_size: usize,
    pub(crate) base_oid: Option<gix_hash::ObjectId>,
    pub(crate) bytes: Bytes,
}

/// Authenticated lookup data and immutable pack sources for a pinned snapshot.
///
/// Callers must validate these against the snapshot before opening a repository.
/// A complete physical index is definitive; unindexed snapshots use inline locators
/// before preferred indexes and the complete pinned inventory. An empty preferred
/// set is distinct from an unspecified set.
#[derive(Default)]
pub struct SnapshotLookupSources {
    pub(crate) pointer_intent_unavailable: bool,
    pub(crate) pointer_catalog: Option<Arc<crab_metadata::capsule_protocol::PointerCatalogLookup>>,
    object_index: Option<Arc<PagedGitObjectIndex>>,
    checkpoint_admission: Option<Arc<LayeredVisibilityReader>>,
    preferred_pack_indexes: Option<Vec<GitPackInventoryEntry>>,
    preferred_object_admission: Option<Arc<HashMap<[u8; 20], Vec<MerkleHash>>>>,
    inline_locators: Option<Arc<HashMap<[u8; 20], GitObjectLocator>>>,
    pack_sources: Option<HashMap<MerkleHash, RemoteGitPackSource>>,
}

impl SnapshotLookupSources {
    /// Restrict a fetch-only capture to raw Git transfer, without semantic native reads.
    pub fn without_pointer_intent(mut self) -> Self {
        self.pointer_intent_unavailable = true;
        self
    }

    /// Bind native-pointer intent to the same authenticated capsule capture.
    pub fn with_pointer_catalog(
        mut self,
        catalog: crab_metadata::capsule_protocol::PointerCatalogLookup,
    ) -> Self {
        self.pointer_intent_unavailable = false;
        self.pointer_catalog = Some(Arc::new(catalog));
        self
    }

    /// Select checkpoint pack indexes through their authenticated paged member mapping.
    pub fn with_checkpoint_admission(mut self, admission: Arc<LayeredVisibilityReader>) -> Self {
        self.checkpoint_admission = Some(admission);
        self
    }

    /// Use a completely verified captured physical index; misses do not probe pack indexes.
    pub fn with_object_index(mut self, index: PagedGitObjectIndex) -> Self {
        self.object_index = Some(Arc::new(index));
        self
    }

    pub(crate) fn validate_object_index(
        &self,
        layout: &crab_storage::StoreLayout<Store>,
        snapshot: &crab_metadata::manifest_store::RepositorySnapshot,
    ) -> Result<()> {
        if self.object_index.as_ref().is_some_and(|index| {
            !index.matches_binding(
                layout,
                &snapshot.manifest_etag,
                &snapshot.materialized_manifest(),
            )
        }) {
            return Err(Error::RepositoryState {
                reason: RepositoryStateError::InconsistentGeneration,
            });
        }
        Ok(())
    }

    /// Use verified in-memory locators before reading pack indexes.
    pub fn with_inline_locators(mut self, locators: HashMap<[u8; 20], GitObjectLocator>) -> Self {
        self.inline_locators = Some(Arc::new(locators));
        self
    }

    /// Bind inventory members to authenticated non-canonical pack sources.
    pub fn with_pack_sources(
        mut self,
        pack_sources: HashMap<MerkleHash, RemoteGitPackSource>,
    ) -> Self {
        self.pack_sources = Some(pack_sources);
        self
    }

    /// Search these snapshot members before the complete pinned inventory.
    pub fn with_preferred_pack_indexes(
        mut self,
        preferred_pack_indexes: impl IntoIterator<Item = GitPackInventoryEntry>,
    ) -> Self {
        self.preferred_pack_indexes = Some(preferred_pack_indexes.into_iter().collect());
        self
    }

    /// Restrict frontier index probes to the authenticated object-to-member join.
    pub fn with_preferred_object_admission(
        mut self,
        admission: HashMap<[u8; 20], Vec<MerkleHash>>,
    ) -> Self {
        self.preferred_object_admission = Some(Arc::new(admission));
        self
    }
}

/// One authenticated sidecar range in a lazy layered pack source.
#[derive(Debug, Clone)]
pub struct RemoteGitSidecarRange {
    /// Absolute byte offset in the immutable source object.
    pub offset: u64,
    /// Number of bytes in this sidecar.
    pub length: u64,
    /// BLAKE3 identity committed by the source descriptor.
    pub blake3: String,
}

/// Authenticated source for one Git pack that is not stored at the canonical
/// `repo/packs` object key.
#[derive(Debug, Clone)]
pub struct RemoteGitPackSource {
    path: Option<ObjectPath>,
    object_offset: u64,
    pack_size: u64,
    pack: Option<Bytes>,
    index: Option<Bytes>,
    reverse_index: Option<Bytes>,
    kind_metadata: Option<Bytes>,
    lazy_sidecars: Option<LazyPackSidecars>,
    lazy_index: Option<LazyPackIndex>,
}

#[derive(Debug, Clone)]
struct LazyPackSidecars {
    source_size: u64,
    window: std::ops::Range<u64>,
    index: RemoteGitSidecarRange,
    reverse_index: RemoteGitSidecarRange,
    kind_metadata: RemoteGitSidecarRange,
}

#[derive(Debug, Clone)]
struct LazyPackIndex {
    source_size: u64,
    index: RemoteGitSidecarRange,
    reverse_index: RemoteGitSidecarRange,
}

impl RemoteGitPackSource {
    fn authenticated_object_size(&self) -> Option<u64> {
        self.lazy_sidecars
            .as_ref()
            .map(|sidecars| sidecars.source_size)
            .or_else(|| self.lazy_index.as_ref().map(|index| index.source_size))
    }

    /// Bind a pack to a byte range in an immutable object-store object.
    pub fn embedded(
        path: ObjectPath,
        object_offset: u64,
        pack_size: u64,
        index: Bytes,
        reverse_index: Bytes,
        kind_metadata: Option<Bytes>,
    ) -> Result<Self> {
        if pack_size == 0 || index.is_empty() || reverse_index.is_empty() {
            return Err(Error::RepositoryState {
                reason: RepositoryStateError::InconsistentGeneration,
            });
        }
        object_offset
            .checked_add(pack_size)
            .ok_or(Error::RepositoryState {
                reason: RepositoryStateError::InconsistentGeneration,
            })?;
        Ok(Self {
            path: Some(path),
            object_offset,
            pack_size,
            pack: None,
            index: Some(index),
            reverse_index: Some(reverse_index),
            kind_metadata,
            lazy_sidecars: None,
            lazy_index: None,
        })
    }

    /// Bind a pack to authenticated sidecar ranges in an immutable source.
    pub fn embedded_lazy(
        path: ObjectPath,
        object_offset: u64,
        pack_size: u64,
        source_size: u64,
        index: RemoteGitSidecarRange,
        reverse_index: RemoteGitSidecarRange,
        kind_metadata: RemoteGitSidecarRange,
    ) -> Result<Self> {
        if pack_size == 0 || source_size == 0 {
            return Err(Error::RepositoryState {
                reason: RepositoryStateError::InconsistentGeneration,
            });
        }
        object_offset
            .checked_add(pack_size)
            .filter(|end| *end <= source_size)
            .ok_or(Error::RepositoryState {
                reason: RepositoryStateError::InconsistentGeneration,
            })?;
        let ranges = [&index, &reverse_index, &kind_metadata];
        if ranges.iter().any(|range| {
            range.length == 0
                || range
                    .offset
                    .checked_add(range.length)
                    .is_none_or(|end| end > source_size)
                || blake3::Hash::from_hex(&range.blake3).is_err()
        }) {
            return Err(Error::RepositoryState {
                reason: RepositoryStateError::InconsistentGeneration,
            });
        }
        let window_start =
            ranges
                .iter()
                .map(|range| range.offset)
                .min()
                .ok_or(Error::RepositoryState {
                    reason: RepositoryStateError::InconsistentGeneration,
                })?;
        let window_end = ranges
            .iter()
            .filter_map(|range| range.offset.checked_add(range.length))
            .max()
            .ok_or(Error::RepositoryState {
                reason: RepositoryStateError::InconsistentGeneration,
            })?;
        Ok(Self {
            path: Some(path),
            object_offset,
            pack_size,
            pack: None,
            index: None,
            reverse_index: None,
            kind_metadata: None,
            lazy_sidecars: Some(LazyPackSidecars {
                source_size,
                window: window_start..window_end,
                index,
                reverse_index,
                kind_metadata,
            }),
            lazy_index: None,
        })
    }

    /// Bind a pack to lazy authenticated index and reverse-index ranges.
    ///
    /// The normal read path needs only the pack index to locate requested
    /// objects. Reverse indexes remain authenticated and are fetched by
    /// explicit pack-install/repack callers, avoiding an eager sidecar wave
    /// for incremental fetches.
    pub fn embedded_lazy_index(
        path: ObjectPath,
        object_offset: u64,
        pack_size: u64,
        source_size: u64,
        index: RemoteGitSidecarRange,
        reverse_index: RemoteGitSidecarRange,
    ) -> Result<Self> {
        if pack_size == 0 || source_size == 0 {
            return Err(Error::RepositoryState {
                reason: RepositoryStateError::InconsistentGeneration,
            });
        }
        object_offset
            .checked_add(pack_size)
            .filter(|end| *end <= source_size)
            .ok_or(Error::RepositoryState {
                reason: RepositoryStateError::InconsistentGeneration,
            })?;
        for range in [&index, &reverse_index] {
            if range.length == 0
                || range
                    .offset
                    .checked_add(range.length)
                    .is_none_or(|end| end > source_size)
                || blake3::Hash::from_hex(&range.blake3).is_err()
            {
                return Err(Error::RepositoryState {
                    reason: RepositoryStateError::InconsistentGeneration,
                });
            }
        }
        Ok(Self {
            path: Some(path),
            object_offset,
            pack_size,
            pack: None,
            index: None,
            reverse_index: None,
            kind_metadata: None,
            lazy_sidecars: None,
            lazy_index: Some(LazyPackIndex {
                source_size,
                index,
                reverse_index,
            }),
        })
    }

    /// Bind a pack and its index to in-memory bytes.
    pub fn inline(
        pack: Bytes,
        index: Bytes,
        reverse_index: Bytes,
        kind_metadata: Option<Bytes>,
    ) -> Result<Self> {
        if pack.is_empty() || index.is_empty() || reverse_index.is_empty() {
            return Err(Error::RepositoryState {
                reason: RepositoryStateError::InconsistentGeneration,
            });
        }
        Ok(Self {
            path: None,
            object_offset: 0,
            pack_size: pack.len() as u64,
            pack: Some(pack),
            index: Some(index),
            reverse_index: Some(reverse_index),
            kind_metadata,
            lazy_sidecars: None,
            lazy_index: None,
        })
    }
}

/// Reads Git objects directly from immutable Crab packs in object storage.
pub(crate) struct RemoteGitReader {
    store: Store,
    repo_prefix: String,
    inventory: HashMap<MerkleHash, GitPackInventoryEntry>,
    object_index: Option<Arc<PagedGitObjectIndex>>,
    preferred_pack_indexes: Option<HashMap<MerkleHash, GitPackInventoryEntry>>,
    preferred_object_admission: Option<Arc<HashMap<[u8; 20], Vec<MerkleHash>>>>,
    checkpoint_admission: Option<Arc<LayeredVisibilityReader>>,
    inline_locators: Option<Arc<HashMap<[u8; 20], GitObjectLocator>>>,
    pack_sources: HashMap<MerkleHash, RemoteGitPackSource>,
    limits: ReaderLimits,
    runtime: Arc<RemoteGitRuntime>,
    identity: RepositoryIdentity,
    generation: u64,
}

impl RemoteGitReader {
    #[cfg(test)]
    pub(crate) fn from_pinned(
        store: Store,
        repo_prefix: impl Into<String>,
        inventory: impl IntoIterator<Item = GitPackInventoryEntry>,
        limits: ReaderLimits,
        runtime: Arc<RemoteGitRuntime>,
        identity: RepositoryIdentity,
        generation: u64,
    ) -> Result<Self> {
        Self::from_pinned_with_preferred_pack_indexes(
            store,
            repo_prefix,
            inventory,
            SnapshotLookupSources::default(),
            limits,
            runtime,
            identity,
            generation,
        )
    }

    pub(crate) fn from_pinned_with_preferred_pack_indexes(
        store: Store,
        repo_prefix: impl Into<String>,
        inventory: impl IntoIterator<Item = GitPackInventoryEntry>,
        lookup_sources: SnapshotLookupSources,
        limits: ReaderLimits,
        runtime: Arc<RemoteGitRuntime>,
        identity: RepositoryIdentity,
        generation: u64,
    ) -> Result<Self> {
        let limits = limits.validate()?;
        let mut canonical = HashMap::new();
        for pack in inventory {
            if canonical.insert(pack.pack_id, pack).is_some() {
                return Err(Error::RepositoryState {
                    reason: RepositoryStateError::DuplicatePack,
                });
            }
        }
        let preferred_pack_indexes = if let Some(packs) = lookup_sources.preferred_pack_indexes {
            let mut preferred = HashMap::new();
            for pack in packs {
                if canonical.get(&pack.pack_id) != Some(&pack)
                    || preferred.insert(pack.pack_id, pack).is_some()
                {
                    return Err(Error::RepositoryState {
                        reason: RepositoryStateError::InconsistentGeneration,
                    });
                }
            }
            Some(preferred)
        } else {
            None
        };
        let pack_sources = lookup_sources.pack_sources.unwrap_or_default();
        for (pack_id, source) in &pack_sources {
            let Some(inventory_entry) = canonical.get(pack_id) else {
                return Err(Error::RepositoryState {
                    reason: RepositoryStateError::InconsistentGeneration,
                });
            };
            if inventory_entry.pack_size != source.pack_size {
                return Err(Error::RepositoryState {
                    reason: RepositoryStateError::InconsistentGeneration,
                });
            }
        }
        Ok(Self {
            store,
            repo_prefix: repo_prefix.into(),
            inventory: canonical,
            object_index: lookup_sources.object_index,
            preferred_pack_indexes,
            preferred_object_admission: lookup_sources.preferred_object_admission,
            checkpoint_admission: lookup_sources.checkpoint_admission,
            inline_locators: lookup_sources.inline_locators,
            pack_sources,
            limits,
            runtime,
            identity,
            generation,
        })
    }

    fn pack_source(&self, pack_id: &MerkleHash) -> Option<&RemoteGitPackSource> {
        self.pack_sources.get(pack_id)
    }

    pub(crate) fn has_pack_sources(&self) -> bool {
        !self.pack_sources.is_empty()
    }

    fn pack_path_range(
        &self,
        pack_id: &MerkleHash,
        start: u64,
        end: u64,
    ) -> Result<Option<(ObjectPath, std::ops::Range<u64>)>> {
        let Some(source) = self.pack_source(pack_id) else {
            return Ok(None);
        };
        if start > end || end > source.pack_size {
            return Err(Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            });
        }
        let path = source.path.clone().ok_or(Error::Corrupt {
            stage: CorruptionStage::PackEntry,
        })?;
        let range = source
            .object_offset
            .checked_add(start)
            .and_then(|offset| source.object_offset.checked_add(end).map(|end| offset..end))
            .ok_or(Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            })?;
        Ok(Some((path, range)))
    }

    async fn read_pack_range(
        &self,
        pack_id: &MerkleHash,
        start: u64,
        end: u64,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
        read_ahead: bool,
    ) -> Result<Bytes> {
        let length = end.checked_sub(start).ok_or(Error::Corrupt {
            stage: CorruptionStage::PackEntry,
        })?;
        check_limit(
            "fetched bytes",
            length,
            budget.remaining(BudgetDimension::FetchedBytes).await,
        )?;
        let maximum = if read_ahead {
            budget.remaining(BudgetDimension::FetchedBytes).await
        } else {
            length
        };
        self.read_pack_range_admitted(
            pack_id,
            start,
            end,
            maximum,
            budget.read_admission(cancellation.clone()),
            cancellation,
        )
        .await
    }

    async fn read_pack_range_admitted(
        &self,
        pack_id: &MerkleHash,
        start: u64,
        end: u64,
        maximum: u64,
        admission: Arc<dyn crab_storage::ReadAdmission>,
        cancellation: &CancellationToken,
    ) -> Result<Bytes> {
        check_cancelled(cancellation)?;
        let length = end.checked_sub(start).ok_or(Error::Corrupt {
            stage: CorruptionStage::PackEntry,
        })?;
        if let Some(source) = self.pack_source(pack_id) {
            if end > source.pack_size {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::PackEntry,
                });
            }
            if let Some(pack) = &source.pack {
                let start = usize::try_from(start).map_err(|_| Error::Corrupt {
                    stage: CorruptionStage::PackEntry,
                })?;
                let end = usize::try_from(end).map_err(|_| Error::Corrupt {
                    stage: CorruptionStage::PackEntry,
                })?;
                let bytes = pack.get(start..end).ok_or(Error::Corrupt {
                    stage: CorruptionStage::PackEntry,
                })?;
                let reservation = self.runtime.reserve_bytes(end - start).await?;
                admission.bytes(length).await.map_err(|source| {
                    Error::Storage(crab_storage::StorageError::ReadRejected { source })
                })?;
                check_cancelled(cancellation)?;
                return reservation.bind(Bytes::copy_from_slice(bytes));
            }
        }
        // Resolve the captured physical mapping even on a cache hit. Raw cached
        // bytes are not a locator, visibility proof, or verified Git object.
        self.pack_path_range(pack_id, start, end)?;
        let pack_size = self
            .inventory
            .get(pack_id)
            .map(|pack| pack.pack_size)
            .filter(|size| length > 0 && end <= *size && self.runtime.pack_windows_enabled());
        let mut window = None;
        if let Some(pack_size) = pack_size {
            if let Some(bytes) = self
                .runtime
                .cached_pack_range(&self.identity, *pack_id, start, end)
                .await
            {
                admission.bytes(length).await.map_err(|source| {
                    Error::Storage(crab_storage::StorageError::ReadRejected { source })
                })?;
                check_cancelled(cancellation)?;
                return Ok(bytes);
            }
            let window_start =
                start / crate::runtime::PACK_WINDOW_BYTES * crate::runtime::PACK_WINDOW_BYTES;
            let window_end = end
                .div_ceil(crate::runtime::PACK_WINDOW_BYTES)
                .saturating_mul(crate::runtime::PACK_WINDOW_BYTES)
                .min(pack_size);
            let window_bytes = window_end - window_start;
            // Aligned edges let the next delta or batch read reuse neighbours.
            // Speculation must fit current I/O and memory admission. Failed
            // origin reads remain terminal; admission alone chooses the range.
            if window_bytes <= maximum
                && window_bytes <= self.runtime.pack_window_retention()
                && let Ok(reservation) = self.runtime.resident.try_reserve(window_bytes as usize)
            {
                window = Some((window_start, window_end, reservation));
            }
        }
        let (fetch_start, fetch_end, reservation) = match window {
            Some(window) => window,
            None => (
                start,
                end,
                self.runtime
                    .reserve_bytes(usize_limit(length, "resident read bytes")?)
                    .await?,
            ),
        };
        let (path, range) = self
            .pack_path_range(pack_id, fetch_start, fetch_end)?
            .unwrap_or_else(|| {
                (
                    repo_pack_path(&self.repo_prefix, pack_id),
                    fetch_start..fetch_end,
                )
            });
        let store = self.store.clone().with_read_admission(admission);
        let origin_permit = self.runtime.origin_permit(cancellation).await?;
        let bytes = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(Error::Cancelled),
            bytes = store.range_get(&path, range) => bytes?,
        };
        observe_storage_read("range_get", bytes.len() as u64);
        drop(origin_permit);
        check_cancelled(cancellation)?;
        if bytes.len() as u64 != fetch_end - fetch_start {
            return Err(Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            });
        }
        let bytes = reservation.bind(bytes)?;
        if let Some(pack_size) = pack_size {
            self.runtime
                .cache_pack_windows(&self.identity, *pack_id, pack_size, fetch_start, &bytes)
                .await;
        }
        let start = usize_limit(start - fetch_start, "pack window offset")?;
        let end = usize_limit(end - fetch_start, "pack window offset")?;
        Ok(bytes.slice(start..end))
    }

    pub(crate) async fn read_with_session(
        self: &Arc<Self>,
        session: &GitObjectLocatorSession,
        requested: gix_hash::ObjectId,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<GitObject> {
        self.read_selected(session, requested, None, budget, cancellation)
            .await
    }

    pub(crate) async fn read_with_session_at_most(
        self: &Arc<Self>,
        session: &GitObjectLocatorSession,
        requested: gix_hash::ObjectId,
        maximum: u64,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Option<GitObject>> {
        match self
            .read_selected(session, requested, Some(maximum), budget, cancellation)
            .await
        {
            Err(Error::LimitExceeded {
                limit: REQUESTED_OBJECT_SIZE,
                ..
            }) => Ok(None),
            result => result.map(Some),
        }
    }

    async fn read_selected(
        self: &Arc<Self>,
        session: &GitObjectLocatorSession,
        requested: gix_hash::ObjectId,
        root_size_limit: Option<u64>,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<GitObject> {
        let key = crate::runtime::ObjectCacheKey::new(&self.identity, self.generation, requested);
        let cached_limit = if root_size_limit.is_some() {
            u64::MAX
        } else {
            self.limits.max_object_bytes
        };
        if let Some(object) = self
            .verified_cached_object(&key, cached_limit, cancellation)
            .await?
        {
            if let Some(maximum) = root_size_limit {
                let size = object.data.len() as u64;
                check_limit(REQUESTED_OBJECT_SIZE, size, maximum)?;
                check_limit("decoded object bytes", size, self.limits.max_object_bytes)?;
            }
            if object.kind == gix_object::Kind::Blob {
                self.store
                    .observe_verified_git_cache_hit(requested.as_bytes());
            }
            return Ok(object.as_ref().clone());
        }
        if self.runtime.exact_miss_is_cached(&key).await {
            return Err(Error::ObjectNotFound { oid: requested });
        }
        let result = async {
            let locator = self
                .locate(session, requested, budget, cancellation)
                .await?;
            if root_size_limit.is_some() {
                // A size-capped root can be skipped before verifying its OID.
                // Only the pinned origin entry may make that admission decision.
                return self
                    .read_origin_locator(
                        session,
                        (requested, locator),
                        self.limits.max_object_bytes,
                        root_size_limit,
                        budget,
                        cancellation,
                    )
                    .await;
            }
            self.read_resolved_locator(
                session,
                requested,
                locator,
                self.limits.max_object_bytes,
                budget,
                cancellation,
            )
            .await
        }
        .await;
        match result {
            Ok(object) => {
                self.verify_read_object(&object, cancellation).await?;
                self.runtime
                    .insert_object(key, Arc::new(object.clone()))
                    .await;
                Ok(object)
            }
            Err(error @ Error::ObjectNotFound { .. }) => {
                self.runtime.insert_exact_miss(key).await;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn read_metadata_with_session(
        &self,
        session: &GitObjectLocatorSession,
        requested: gix_hash::ObjectId,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<RemoteGitObjectMetadata> {
        let key = crate::runtime::ObjectCacheKey::new(&self.identity, self.generation, requested);
        // Metadata does not reconstruct a body or apply its decoded-size limit.
        // Recheck a retained object's hash instead of rereading its packed CRC.
        if let Some(object) = self
            .verified_cached_object(&key, u64::MAX, cancellation)
            .await?
        {
            return Ok(RemoteGitObjectMetadata {
                oid: object.oid,
                kind: object.kind,
                size: object.data.len() as u64,
            });
        }
        let locator = self
            .locate(session, requested, budget, cancellation)
            .await?;
        let plan = self
            .delta_plan(
                session,
                requested,
                locator,
                self.limits.max_delta_depth,
                budget,
                cancellation,
            )
            .await?;
        let mut deltas = Vec::new();
        let mut kind_and_size = None;
        for step in plan {
            match step.descriptor {
                EntryDescriptor::Base { kind, size } => kind_and_size = Some((kind, size)),
                EntryDescriptor::Delta {
                    base_size,
                    result_size,
                    ..
                } => {
                    push_metadata_delta(&mut deltas, base_size, result_size, self.limits)?;
                }
            }
        }
        let kind_and_size = kind_and_size.ok_or(Error::Corrupt {
            stage: CorruptionStage::Delta,
        })?;
        let (kind, mut size) = kind_and_size;
        for delta in deltas.into_iter().rev() {
            if delta.base_size != size {
                return Err(Error::InvalidDelta {
                    oid: requested,
                    reason: crate::DeltaCorruption::BaseSizeMismatch,
                });
            }
            size = delta.result_size;
        }
        Ok(RemoteGitObjectMetadata {
            oid: requested,
            kind,
            size,
        })
    }

    pub(crate) async fn read_small_metadata_object_with_session(
        self: &Arc<Self>,
        session: &GitObjectLocatorSession,
        requested: gix_hash::ObjectId,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<GitObject> {
        let maximum = self
            .limits
            .max_object_bytes
            .max(crab_git::MAX_LFS_POINTER_SIZE as u64);
        let key = crate::runtime::ObjectCacheKey::new(&self.identity, self.generation, requested);
        if let Some(object) = self
            .verified_cached_object(&key, maximum, cancellation)
            .await?
        {
            return Ok(object.as_ref().clone());
        }
        let locator = self
            .locate(session, requested, budget, cancellation)
            .await?;
        self.read_resolved_locator(session, requested, locator, maximum, budget, cancellation)
            .await
    }

    async fn lookup_batch_for_read(
        &self,
        session: &GitObjectLocatorSession,
        requested: &[[u8; 20]],
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Vec<GitObjectLookup>> {
        if let Some(index) = &self.object_index {
            let store = self
                .store
                .clone()
                .with_read_admission(budget.read_admission(cancellation.clone()));
            let locations = tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                result = index.lookup(&store, requested, &self.inventory) => result?,
            };
            // Complete coverage was verified before readiness. A miss is definitive;
            // probing whole indexes here would hide corrupt or incomplete publication.
            return Ok(locations
                .into_iter()
                .map(|location| location.map_or(GitObjectLookup::Miss, GitObjectLookup::Hit))
                .collect());
        }
        if let Some(locators) = &self.inline_locators {
            tracing::debug!(object_count = requested.len(), "remote Git locator lookup");
            let mut lookups = requested
                .iter()
                .map(|oid| {
                    locators
                        .get(oid)
                        .copied()
                        .map(GitObjectLookup::Hit)
                        .unwrap_or(GitObjectLookup::Miss)
                })
                .collect::<Vec<_>>();
            if lookups
                .iter()
                .any(|lookup| matches!(lookup, GitObjectLookup::Miss))
            {
                let mut admitted = HashMap::new();
                if let Some(checkpoint) = &self.checkpoint_admission {
                    let (positions, missing): (Vec<_>, Vec<_>) = lookups
                        .iter()
                        .zip(requested)
                        .enumerate()
                        .filter_map(|(position, (lookup, oid))| {
                            matches!(lookup, GitObjectLookup::Miss).then_some((position, *oid))
                        })
                        .unzip();
                    let store = self
                        .store
                        .clone()
                        .with_read_admission(budget.read_admission(cancellation.clone()));
                    let members = tokio::select! {
                        biased;
                        () = cancellation.cancelled() => return Err(Error::Cancelled),
                        members = checkpoint.object_members(&store, &missing) => members?,
                    };
                    for member in members.iter().flatten() {
                        let pack_id =
                            MerkleHash::from_hex(member.pack().blake3()).map_err(|_| {
                                Error::RepositoryState {
                                    reason: RepositoryStateError::InvalidContentIdentity,
                                }
                            })?;
                        let pack = GitPackInventoryEntry {
                            pack_id,
                            object_count: member.object_count(),
                            pack_size: member.pack().length(),
                        };
                        if self.inventory.get(&pack_id) != Some(&pack) {
                            return Err(Error::RepositoryState {
                                reason: RepositoryStateError::InconsistentGeneration,
                            });
                        }
                        admitted.insert(pack_id, pack);
                    }
                    // A checkpoint mapping selects an index, not trusted object bytes.
                    // The normal index, CRC and reconstructed-OID checks still apply.
                    self.fill_pack_index_misses(
                        &mut lookups,
                        requested,
                        &admitted,
                        budget,
                        cancellation,
                    )
                    .await?;
                    if positions.iter().zip(&members).any(|(position, member)| {
                        member.is_some() && matches!(lookups[*position], GitObjectLookup::Miss)
                    }) {
                        return Err(Error::Corrupt {
                            stage: CorruptionStage::Locator,
                        });
                    }
                    if !lookups
                        .iter()
                        .any(|lookup| matches!(lookup, GitObjectLookup::Miss))
                    {
                        return Ok(lookups);
                    }
                    admitted.clear();
                }
                let mut all_missing_admitted = true;
                if let Some(admission) = &self.preferred_object_admission {
                    for (lookup, oid) in lookups.iter().zip(requested) {
                        if !matches!(lookup, GitObjectLookup::Miss) {
                            continue;
                        }
                        let Some(pack_ids) = admission.get(oid) else {
                            all_missing_admitted = false;
                            continue;
                        };
                        for pack_id in pack_ids {
                            let Some(pack) = self.inventory.get(pack_id).copied() else {
                                return Err(Error::RepositoryState {
                                    reason: RepositoryStateError::InconsistentGeneration,
                                });
                            };
                            admitted.insert(*pack_id, pack);
                        }
                    }
                    if !admitted.is_empty() {
                        self.fill_pack_index_misses(
                            &mut lookups,
                            requested,
                            &admitted,
                            budget,
                            cancellation,
                        )
                        .await?;
                    }
                    if all_missing_admitted
                        && !lookups
                            .iter()
                            .any(|lookup| matches!(lookup, GitObjectLookup::Miss))
                    {
                        return Ok(lookups);
                    }
                }
                if let Some(preferred) = &self.preferred_pack_indexes {
                    self.fill_pack_index_misses(
                        &mut lookups,
                        requested,
                        preferred,
                        budget,
                        cancellation,
                    )
                    .await?;
                }
                if lookups
                    .iter()
                    .any(|lookup| matches!(lookup, GitObjectLookup::Miss))
                {
                    self.fill_pack_index_misses(
                        &mut lookups,
                        requested,
                        &self.inventory,
                        budget,
                        cancellation,
                    )
                    .await?;
                }
            }
            return Ok(lookups);
        }
        if !session.is_available() {
            // Canonical snapshot inspection must not open or repair mutable
            // acceleration state, including for a single requested object.
            return self
                .lookup_batch_from_pack_indexes(requested, budget, cancellation)
                .await;
        }
        if session.coverage().is_some() {
            // A generation-bound catalog already contains the OID-to-pack
            // join. The operation layer has checked that coverage against its
            // pinned manifest, so avoid reopening every immutable pack index
            // for current repositories; use indexes only for catalog misses
            // from a partially repaired publication.
            let mut lookups = self
                .lookup_batch_from_catalog(session, requested, cancellation)
                .await?;
            if !lookups
                .iter()
                .any(|lookup| matches!(lookup, GitObjectLookup::Miss))
            {
                return Ok(lookups);
            }
            if let Some(preferred) = &self.preferred_pack_indexes {
                self.fill_pack_index_misses(
                    &mut lookups,
                    requested,
                    preferred,
                    budget,
                    cancellation,
                )
                .await?;
                // Exact base coverage plus the complete journal-added tail is
                // exhaustive. A remaining miss is definitive; scanning the
                // historical base indexes would only duplicate the catalog.
                return Ok(lookups);
            } else if requested.len() < PACK_INDEX_LOOKUP_MIN_OBJECTS || self.inventory.is_empty() {
                return Ok(lookups);
            }
            self.fill_pack_index_misses(
                &mut lookups,
                requested,
                &self.inventory,
                budget,
                cancellation,
            )
            .await?;
            return Ok(lookups);
        }

        let mut lookups = self
            .lookup_batch_from_pack_indexes(requested, budget, cancellation)
            .await?;
        let missing = lookups
            .iter()
            .enumerate()
            .filter_map(|(index, lookup)| {
                matches!(lookup, GitObjectLookup::Miss).then_some((index, requested[index]))
            })
            .collect::<Vec<_>>();
        if missing.is_empty() {
            return Ok(lookups);
        }

        let missing_ids = missing.iter().map(|(_, oid)| *oid).collect::<Vec<_>>();
        let fallback = self
            .lookup_batch_from_catalog(session, &missing_ids, cancellation)
            .await?;
        for ((index, _), lookup) in missing.into_iter().zip(fallback) {
            lookups[index] = lookup;
        }
        Ok(lookups)
    }

    pub(crate) async fn lookup_packed_locators_with_session(
        &self,
        session: &GitObjectLocatorSession,
        requested: &[gix_hash::ObjectId],
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Vec<GitObjectLocator>> {
        if requested.is_empty() {
            return Ok(Vec::new());
        }
        let mut oid_bytes = Vec::new();
        oid_bytes
            .try_reserve_exact(requested.len())
            .map_err(|source| Error::Allocation {
                requested: requested
                    .len()
                    .saturating_mul(std::mem::size_of::<[u8; 20]>()),
                source,
            })?;
        for oid in requested {
            oid_bytes.push(
                oid.as_bytes()
                    .try_into()
                    .map_err(|_| Error::UnsupportedObjectFormat)?,
            );
        }
        let lookups = self
            .lookup_batch_for_read(session, &oid_bytes, budget, cancellation)
            .await?;
        drop(oid_bytes);
        if lookups.len() != requested.len() {
            return Err(Error::Corrupt {
                stage: CorruptionStage::Locator,
            });
        }
        let mut locators = Vec::new();
        locators
            .try_reserve_exact(requested.len())
            .map_err(|source| Error::Allocation {
                requested: requested
                    .len()
                    .saturating_mul(std::mem::size_of::<GitObjectLocator>()),
                source,
            })?;
        for (oid, lookup) in requested.iter().copied().zip(lookups) {
            match lookup {
                GitObjectLookup::Hit(locator) => locators.push(locator),
                GitObjectLookup::Corrupt => {
                    return Err(Error::Corrupt {
                        stage: CorruptionStage::Locator,
                    });
                }
                GitObjectLookup::Miss => return Err(Error::ObjectNotFound { oid }),
            }
        }
        Ok(locators)
    }

    async fn lookup_batch_from_catalog(
        &self,
        session: &GitObjectLocatorSession,
        requested: &[[u8; 20]],
        cancellation: &CancellationToken,
    ) -> Result<Vec<GitObjectLookup>> {
        tracing::debug!(object_count = requested.len(), "remote Git locator lookup");
        tokio::select! {
            biased;
            () = cancellation.cancelled() => Err(Error::Cancelled),
            lookups = session.lookup_batch(requested, &self.inventory) => Ok(lookups?),
        }
    }

    async fn lookup_batch_from_pack_indexes(
        &self,
        requested: &[[u8; 20]],
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Vec<GitObjectLookup>> {
        self.lookup_batch_from_selected_pack_indexes(
            requested,
            &self.inventory,
            budget,
            cancellation,
        )
        .await
    }

    async fn fill_pack_index_misses(
        &self,
        lookups: &mut [GitObjectLookup],
        requested: &[[u8; 20]],
        inventory: &HashMap<MerkleHash, GitPackInventoryEntry>,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        let missing = lookups
            .iter()
            .enumerate()
            .filter_map(|(index, lookup)| {
                matches!(lookup, GitObjectLookup::Miss).then_some((index, requested[index]))
            })
            .collect::<Vec<_>>();
        let missing_ids = missing.iter().map(|(_, oid)| *oid).collect::<Vec<_>>();
        let fallback = self
            .lookup_batch_from_selected_pack_indexes(&missing_ids, inventory, budget, cancellation)
            .await?;
        for ((index, _), lookup) in missing.into_iter().zip(fallback) {
            lookups[index] = lookup;
        }
        Ok(())
    }

    async fn lookup_batch_from_selected_pack_indexes(
        &self,
        requested: &[[u8; 20]],
        inventory: &HashMap<MerkleHash, GitPackInventoryEntry>,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Vec<GitObjectLookup>> {
        if requested.is_empty() {
            return Ok(Vec::new());
        }
        check_cancelled(cancellation)?;
        let pack_count = inventory.len();
        let mut sorted = Vec::new();
        sorted
            .try_reserve_exact(requested.len())
            .map_err(|source| Error::Allocation {
                requested: requested
                    .len()
                    .saturating_mul(std::mem::size_of::<(gix_hash::ObjectId, usize)>()),
                source,
            })?;
        sorted.extend(
            requested
                .iter()
                .enumerate()
                .map(|(position, oid)| (gix_hash::ObjectId::from(*oid), position)),
        );
        sorted.sort_unstable();
        let reads = self.plan_pack_index_reads(inventory, cancellation).await?;
        // Keep only a bounded number of source windows alive. Each embedded
        // index retains its own integrity check and per-index admission limit.
        let mut indexes = stream::iter(reads.into_iter().map(|read| async move {
            match self.load_pack_index_read(read, budget, cancellation).await {
                Ok(indexes) => indexes.into_iter().map(Ok).collect::<Vec<_>>(),
                Err(error) => vec![Err(error)],
            }
        }))
        .buffer_unordered(PACK_INDEX_LOAD_CONCURRENCY.min(pack_count).max(1))
        .flat_map(stream::iter);

        let mut lookups = vec![GitObjectLookup::Miss; requested.len()];
        let mut remaining = requested.len();
        while let Some(result) = indexes.next().await {
            let (pack_id, index) = result?;
            // A large index after small frontier members should probe only
            // unresolved requests. Compact lazily so small members do not each
            // rescan the complete batch just to discard resolved positions.
            if remaining < sorted.len() && index.object_ids.len() >= remaining {
                sorted.retain(|(_, position)| {
                    !matches!(
                        lookups[*position],
                        GitObjectLookup::Hit(GitObjectLocator {
                            metadata: crab_metadata::git_object_locator::GitObjectMetadata {
                                delta_base_oid: None,
                                ..
                            },
                            ..
                        })
                    )
                });
            }
            index_batch::visit_index_matches(
                &sorted,
                &index.object_ids,
                cancellation,
                |position, index_position| {
                    if matches!(
                        lookups[position],
                        GitObjectLookup::Hit(GitObjectLocator {
                            metadata: crab_metadata::git_object_locator::GitObjectMetadata {
                                delta_base_oid: None,
                                ..
                            },
                            ..
                        })
                    ) {
                        return Ok(());
                    }
                    let object_id = index.object_ids[index_position];
                    let location = index.location_at(index_position)?;
                    let delta_base_oid = index
                        .external_delta_base(&object_id)
                        .map(|base| base.as_bytes().try_into())
                        .transpose()
                        .map_err(|_| Error::UnsupportedObjectFormat)?;
                    let candidate = GitObjectLocator {
                        // Pack indexes provide a complete immutable location but
                        // not the catalog's dense ordinal. Batch object reads use
                        // only the location; catalog APIs continue to use the
                        // authoritative locator session.
                        ordinal: 0,
                        pack_id,
                        location,
                        metadata: crab_metadata::git_object_locator::GitObjectMetadata {
                            delta_base_oid,
                            ..Default::default()
                        },
                    };
                    let replace = match lookups[position] {
                        GitObjectLookup::Miss => true,
                        GitObjectLookup::Hit(existing) => {
                            delta_base_oid.is_none()
                                || (existing.metadata.delta_base_oid.is_some()
                                    && pack_id < existing.pack_id)
                        }
                        GitObjectLookup::Corrupt => false,
                    };
                    if replace {
                        if delta_base_oid.is_none() {
                            remaining = remaining.saturating_sub(1);
                        }
                        lookups[position] = GitObjectLookup::Hit(candidate);
                    }
                    Ok(())
                },
            )?;
            if remaining == 0 {
                break;
            }
        }
        tracing::debug!(
            locator_lookup_mode = "pack_index",
            requested_objects = requested.len(),
            pack_count,
            "immutable Git pack indexes resolved a large object batch"
        );
        Ok(lookups)
    }

    pub(crate) async fn read_many_with_session(
        self: &Arc<Self>,
        session: &GitObjectLocatorSession,
        requested: &[gix_hash::ObjectId],
        concurrency: usize,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Vec<GitObject>> {
        if requested.is_empty() {
            return Ok(Vec::new());
        }
        let mut unique = Vec::new();
        let mut positions = HashMap::new();
        for oid in requested {
            if let std::collections::hash_map::Entry::Vacant(entry) = positions.entry(*oid) {
                entry.insert(unique.len());
                unique.push(*oid);
            }
        }
        let mut completed = HashMap::new();
        let mut missing = Vec::new();
        for oid in unique.iter().copied() {
            let key = crate::runtime::ObjectCacheKey::new(&self.identity, self.generation, oid);
            if let Some(object) = self
                .verified_cached_object(&key, self.limits.max_object_bytes, cancellation)
                .await?
            {
                completed.insert(oid, object.as_ref().clone());
            } else if self.runtime.exact_miss_is_cached(&key).await {
                return Err(Error::ObjectNotFound { oid });
            } else {
                missing.push(oid);
            }
        }
        if missing.is_empty() {
            return order_completed_objects(requested, &completed);
        }
        let oid_bytes = missing
            .iter()
            .map(|oid| {
                oid.as_bytes()
                    .try_into()
                    .map_err(|_| Error::UnsupportedObjectFormat)
            })
            .collect::<Result<Vec<[u8; 20]>>>()?;
        let lookups = self
            .lookup_batch_for_read(session, &oid_bytes, budget, cancellation)
            .await?;
        if lookups.len() != missing.len() {
            return Err(Error::Corrupt {
                stage: CorruptionStage::Locator,
            });
        }
        let locators = missing
            .iter()
            .copied()
            .zip(lookups)
            .map(|(oid, lookup)| match lookup {
                GitObjectLookup::Hit(locator) => Ok(locator),
                GitObjectLookup::Corrupt => Err(Error::Corrupt {
                    stage: CorruptionStage::Locator,
                }),
                GitObjectLookup::Miss => Err(Error::ObjectNotFound { oid }),
            })
            .collect::<Result<Vec<_>>>()?;
        // Batch delta dependencies with the selected entries. Resolving them
        // one object at a time multiplies locator and range reads on deep history.
        let read: futures_util::future::BoxFuture<'_, Result<Vec<GitObject>>> =
            Box::pin(self.read_verified_packed_batch(
                session,
                &missing,
                &locators,
                concurrency,
                budget,
                cancellation,
            ));
        let objects = read.await?;
        for object in objects {
            completed.insert(object.oid, object);
        }
        order_completed_objects(requested, &completed)
    }

    pub(crate) async fn read_packed_many_with_session_and_locators(
        self: &Arc<Self>,
        requested: &[gix_hash::ObjectId],
        locators: &[GitObjectLocator],
        concurrency: usize,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Vec<RemoteGitPackedEntry>> {
        if requested.is_empty() {
            return Ok(Vec::new());
        }
        let plan = self.plan_packed_ranges(requested, locators)?;
        let entries = self
            .read_packed_ranges_at_origin(&plan, concurrency, budget, cancellation)
            .await?;
        let mut completed = HashMap::with_capacity(requested.len());
        for entry in entries {
            completed.insert((entry.pack_id, entry.pack_offset), entry);
        }
        locators
            .iter()
            .map(|locator| {
                completed
                    .get(&(locator.pack_id, locator.location.pack_offset))
                    .cloned()
                    .ok_or(Error::InternalInvariant {
                        invariant: "batched packed entry read is missing an object",
                    })
            })
            .collect()
    }

    fn plan_packed_ranges(
        &self,
        requested: &[gix_hash::ObjectId],
        locators: &[GitObjectLocator],
    ) -> Result<PackedRangePlan> {
        if requested.len() != locators.len() {
            return Err(Error::Corrupt {
                stage: CorruptionStage::Locator,
            });
        }
        let mut ready = Vec::new();
        ready
            .try_reserve_exact(requested.len())
            .map_err(|source| Error::Allocation {
                requested: requested
                    .len()
                    .saturating_mul(std::mem::size_of::<(gix_hash::ObjectId, GitObjectLocator)>()),
                source,
            })?;
        let mut selected = HashMap::with_capacity(requested.len());
        for (oid, locator) in requested.iter().copied().zip(locators.iter().copied()) {
            check_limit(
                "packed entry bytes",
                locator.location.entry_len,
                self.limits.max_packed_entry_bytes,
            )?;
            if selected
                .insert(
                    (locator.pack_id, locator.location.pack_offset),
                    (oid, locator),
                )
                .is_some_and(|(previous, _)| previous != oid)
            {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::Locator,
                });
            }
            ready.push((oid, locator));
        }
        Ok(PackedRangePlan {
            ranges: self.coalesce_reader_ranges(ready)?,
            selected,
        })
    }

    async fn read_packed_ranges_at_origin(
        &self,
        plan: &PackedRangePlan,
        concurrency: usize,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Vec<RemoteGitPackedEntry>> {
        let results = stream::iter(0..plan.ranges.len())
            .map(|index| async move {
                let range = &plan.ranges[index];
                let bytes = self
                    .read_coalesced_range(range, budget, cancellation)
                    .await?;
                let parsed = self
                    .parse_packed_range(range, bytes, &plan.selected, budget, cancellation)
                    .await;
                if matches!(parsed, Err(Error::PackedEntryCrcMismatch { .. })) {
                    self.runtime.discard_pack_windows().await;
                }
                parsed
            })
            .buffer_unordered(concurrency)
            .collect::<Vec<_>>()
            .await;
        let mut entries = Vec::with_capacity(plan.selected.len());
        for result in results {
            entries.extend(result?);
        }
        Ok(entries)
    }

    async fn parse_packed_range(
        &self,
        range: &CoalescedRange,
        bytes: Bytes,
        selected: &HashMap<PackedEntryKey, (gix_hash::ObjectId, GitObjectLocator)>,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Vec<RemoteGitPackedEntry>> {
        let mut entries = Vec::with_capacity(range.entries.len());
        for entry in &range.entries {
            let relative_start =
                entry
                    .source_start
                    .checked_sub(range.start)
                    .ok_or(Error::Corrupt {
                        stage: CorruptionStage::PackEntry,
                    })?;
            let relative_end = relative_start
                .checked_add(entry.locator.location.entry_len)
                .ok_or(Error::Corrupt {
                    stage: CorruptionStage::PackEntry,
                })?;
            let start = usize::try_from(relative_start).map_err(|_| Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            })?;
            let end = usize::try_from(relative_end).map_err(|_| Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            })?;
            let entry_bytes = bytes.get(start..end).ok_or(Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            })?;
            if gix_features::hash::crc32(entry_bytes) != entry.locator.location.crc32 {
                return Err(Error::PackedEntryCrcMismatch { oid: entry.oid });
            }
            let parsed = gix_pack::data::Entry::from_bytes(
                entry_bytes,
                entry.locator.location.pack_offset,
                20,
            )
            .map_err(|source| Error::PackEntry {
                oid: entry.oid,
                source,
            })?;
            let maximum = if parsed.header.as_kind().is_some() {
                self.limits
                    .max_inflated_entry_bytes
                    .min(self.limits.max_object_bytes)
            } else {
                self.limits.max_inflated_entry_bytes
            };
            check_limit(
                "inflated pack entry bytes",
                parsed.decompressed_size,
                maximum,
            )?;
            let header_size = parsed.header_size();
            if header_size >= entry_bytes.len() {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::PackEntry,
                });
            }
            let local_base = match parsed.header {
                Header::OfsDelta { base_distance } => {
                    let base_offset = Header::verified_base_pack_offset(
                        entry.locator.location.pack_offset,
                        base_distance,
                    )
                    .ok_or(Error::Corrupt {
                        stage: CorruptionStage::Delta,
                    })?;
                    // Selected authenticated locations need no index reload.
                    match selected.get(&(entry.locator.pack_id, base_offset)) {
                        Some(base) => Some(*base),
                        None => {
                            self.local_delta_base(
                                entry.locator.pack_id,
                                entry.locator.location.pack_offset,
                                parsed.header,
                                budget,
                                cancellation,
                            )
                            .await?
                        }
                    }
                }
                Header::RefDelta { .. } => None,
                Header::Commit | Header::Tree | Header::Blob | Header::Tag => None,
            };
            let base_oid = local_base.map(|(oid, _)| oid).or(match parsed.header {
                Header::RefDelta { base_id } => Some(base_id),
                _ => None,
            });
            entries.push(RemoteGitPackedEntry {
                pack_id: entry.locator.pack_id,
                base_locator: local_base.map(|(_, locator)| locator),
                oid: entry.oid,
                pack_offset: entry.locator.location.pack_offset,
                header: parsed.header,
                decompressed_size: parsed.decompressed_size,
                header_size,
                base_oid,
                bytes: bytes.slice(start..end),
            });
        }
        Ok(entries)
    }

    pub(crate) async fn materialize_packed_entries(
        self: &Arc<Self>,
        session: &GitObjectLocatorSession,
        initial_entries: Vec<RemoteGitPackedEntry>,
        requested: &[gix_hash::ObjectId],
        concurrency: usize,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Vec<GitObject>> {
        self.materialize_packed_entries_with_edge(
            session,
            initial_entries,
            requested,
            concurrency,
            budget,
            cancellation,
            None,
        )
        .await?
        .ok_or(Error::InternalInvariant {
            invariant: "native packed object materialization requested an edge restart",
        })
    }

    async fn materialize_packed_entries_with_edge(
        self: &Arc<Self>,
        session: &GitObjectLocatorSession,
        initial_entries: Vec<RemoteGitPackedEntry>,
        requested: &[gix_hash::ObjectId],
        concurrency: usize,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
        mut edge: Option<&mut edge_batch::EdgePackedBatch<'_>>,
    ) -> Result<Option<Vec<GitObject>>> {
        if requested.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let mut entries = HashMap::with_capacity(initial_entries.len());
        let mut selected = HashMap::with_capacity(initial_entries.len());
        for entry in initial_entries {
            let key = (entry.pack_id, entry.pack_offset);
            if selected.insert(entry.oid, key).is_some() {
                return Err(Error::InternalInvariant {
                    invariant: "packed entry materializer received duplicate objects",
                });
            }
            if entries.insert(key, entry).is_some() {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::Locator,
                });
            }
        }
        let requested = requested
            .iter()
            .map(|oid| {
                selected.get(oid).copied().ok_or(Error::InternalInvariant {
                    invariant: "packed entry materializer is missing a requested object",
                })
            })
            .collect::<Result<Vec<_>>>()?;

        let mut cached_bases = HashMap::new();
        let mut planned_bases = HashMap::new();
        loop {
            check_cancelled(cancellation)?;
            let mut missing = Vec::new();
            let mut visited = HashMap::new();
            for (key, entry) in &mut entries {
                if let Some(locator) = planned_bases.get(key) {
                    entry.base_locator = Some(*locator);
                }
            }
            let mut replanned = false;
            for key in &requested {
                if !collect_missing_delta_bases(
                    *key,
                    0,
                    &entries,
                    &cached_bases,
                    &mut visited,
                    &mut missing,
                    self.limits.max_delta_depth,
                )? {
                    continue;
                }
                let root = entries.get(key).ok_or(Error::InternalInvariant {
                    invariant: "requested delta entry disappeared",
                })?;
                // These bytes already passed their committed entry CRC check.
                let locator = GitObjectLocator {
                    ordinal: 0,
                    pack_id: root.pack_id,
                    location: GitObjectLocation {
                        pack_offset: root.pack_offset,
                        entry_len: root.bytes.len() as u64,
                        crc32: gix_features::hash::crc32(&root.bytes),
                    },
                    metadata: Default::default(),
                };
                // Shortest suffixes keep shared batch edges acyclic and within
                // every root's depth bound when independently planned paths meet.
                let plan = self
                    .search_delta_aliases(
                        session,
                        (root.oid, locator),
                        self.limits.max_delta_depth,
                        HashMap::new(),
                        budget,
                        cancellation,
                    )
                    .await?;
                for pair in plan.windows(2) {
                    planned_bases.insert(
                        (
                            pair[0].locator.pack_id,
                            pair[0].locator.location.pack_offset,
                        ),
                        pair[1].locator,
                    );
                }
                for step in plan {
                    if !entries
                        .contains_key(&(step.locator.pack_id, step.locator.location.pack_offset))
                    {
                        missing.push((step.oid, step.locator));
                    }
                }
                replanned = true;
            }
            for (key, entry) in &mut entries {
                if let Some(locator) = planned_bases.get(key) {
                    entry.base_locator = Some(*locator);
                }
            }
            // Only thin REF_DELTA dependencies use the snapshot's global OID
            // selection. Local bases retain their exact authenticated locations.
            let unresolved = entries
                .iter()
                .filter(|(key, entry)| {
                    visited.contains_key(key)
                        && entry
                            .base_oid
                            .is_some_and(|oid| !cached_bases.contains_key(&oid))
                        && entry.base_locator.is_none()
                })
                .map(|(key, entry)| (*key, entry.header))
                .collect::<Vec<_>>();
            let pending = !unresolved.is_empty();
            let mut external = Vec::new();
            for (key, header) in unresolved {
                let Header::RefDelta { base_id } = header else {
                    return Err(Error::Corrupt {
                        stage: CorruptionStage::Delta,
                    });
                };
                let cache_key =
                    crate::runtime::ObjectCacheKey::new(&self.identity, self.generation, base_id);
                if let Some(base) = self
                    .verified_cached_object(&cache_key, self.limits.max_object_bytes, cancellation)
                    .await?
                {
                    cached_bases.insert(base_id, base.as_ref().clone());
                    continue;
                }
                match self
                    .local_delta_base(key.0, key.1, header, budget, cancellation)
                    .await?
                {
                    Some((_, locator)) => {
                        entries
                            .get_mut(&key)
                            .ok_or(Error::InternalInvariant {
                                invariant: "delta dependency entry disappeared",
                            })?
                            .base_locator = Some(locator)
                    }
                    None => {
                        external.push((key, base_id));
                    }
                }
            }
            for batch in external.chunks(DELTA_PREFETCH_BATCH_SIZE) {
                let oids = batch.iter().map(|(_, oid)| *oid).collect::<Vec<_>>();
                let locators = self
                    .lookup_packed_locators_with_session(session, &oids, budget, cancellation)
                    .await?;
                for ((key, _), locator) in batch.iter().zip(locators) {
                    entries
                        .get_mut(key)
                        .ok_or(Error::InternalInvariant {
                            invariant: "delta dependency entry disappeared",
                        })?
                        .base_locator = Some(locator);
                }
            }
            missing.sort_unstable_by_key(|(_, locator)| {
                (locator.pack_id, locator.location.pack_offset)
            });
            missing.dedup_by_key(|(_, locator)| (locator.pack_id, locator.location.pack_offset));
            if missing.is_empty() {
                if pending || replanned {
                    continue;
                }
                break;
            }
            let mut uncached = Vec::new();
            for (oid, locator) in missing {
                let key = crate::runtime::ObjectCacheKey::new(&self.identity, self.generation, oid);
                match self
                    .verified_cached_object(&key, self.limits.max_object_bytes, cancellation)
                    .await?
                {
                    Some(object) => {
                        cached_bases.insert(oid, object.as_ref().clone());
                    }
                    None => uncached.push((oid, locator)),
                }
            }
            for batch in uncached.chunks(DELTA_PREFETCH_BATCH_SIZE) {
                let oids = batch.iter().map(|(oid, _)| *oid).collect::<Vec<_>>();
                let locators = batch
                    .iter()
                    .map(|(_, locator)| *locator)
                    .collect::<Vec<_>>();
                let plan = self.plan_packed_ranges(&oids, &locators)?;
                let fetched = if let Some(attempt) = edge.as_deref_mut() {
                    let Some(fetched) = self
                        .read_packed_ranges_with_edge(
                            attempt,
                            &plan,
                            concurrency,
                            budget,
                            cancellation,
                        )
                        .await?
                    else {
                        return Ok(None);
                    };
                    fetched
                } else {
                    self.read_packed_ranges_at_origin(&plan, concurrency, budget, cancellation)
                        .await?
                };
                for entry in fetched {
                    entries.insert((entry.pack_id, entry.pack_offset), entry);
                }
            }
        }

        let mut resolver = PackedEntryResolver::new(
            entries,
            self.limits.max_object_bytes,
            self.limits.max_inflated_entry_bytes,
            self.limits.max_delta_depth,
            self.runtime.resident.clone(),
        );
        resolver.bases = cached_bases;
        let mut objects = Vec::with_capacity(requested.len());
        for requested_chunk in requested.chunks(MATERIALIZE_CHUNK_SIZE) {
            check_cancelled(cancellation)?;
            let requested_chunk = requested_chunk.to_vec();
            let token = cancellation.clone();
            let max_inflated = budget.remaining(BudgetDimension::InflatedBytes).await;
            let (next_resolver, (result, inflated_bytes)) = self
                .runtime
                .run_cpu(cancellation, move || {
                    let mut resolver = resolver;
                    let result = resolver.resolve_many(&requested_chunk, max_inflated, &token);
                    Ok((resolver, result))
                })
                .await?;
            resolver = next_resolver;
            // A failed signature check can still spend the decode budget.
            // Charge that attempt before the caller can restart at origin.
            budget
                .charge(BudgetDimension::InflatedBytes, inflated_bytes)
                .await?;
            let mut chunk_objects = result?;
            objects.append(&mut chunk_objects);
        }
        // Retain verified dependencies as well as requested objects. Later
        // batches often use an earlier delta base, just like the single reader.
        for object in resolver.objects.values() {
            check_cancelled(cancellation)?;
            let key =
                crate::runtime::ObjectCacheKey::new(&self.identity, self.generation, object.oid);
            self.runtime
                .insert_object(key, Arc::new(object.clone()))
                .await;
        }
        Ok(Some(objects))
    }

    async fn read_origin_locator(
        self: &Arc<Self>,
        session: &GitObjectLocatorSession,
        root: (gix_hash::ObjectId, GitObjectLocator),
        max_object_bytes: u64,
        root_size_limit: Option<u64>,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<GitObject> {
        let (requested, locator) = root;
        let replan = Arc::new(AtomicBool::new(false));
        let result = self
            .read_from_locator(
                session,
                requested,
                locator,
                None,
                DeltaReadState {
                    max_object_bytes,
                    root_size_limit,
                    remaining_depth: self.limits.max_delta_depth,
                    ancestors: HashSet::new(),
                    replan: replan.clone(),
                    planned_bases: None,
                },
                budget,
                cancellation,
            )
            .await;
        if !replan.load(Ordering::Acquire) {
            return result;
        }
        // A preferred REF representation can point back into the physical walk.
        // Replan that dependency graph without changing the requested entry;
        // CRC, hash, byte admission and cancellation failures remain terminal.
        let plan = self
            .delta_plan(
                session,
                requested,
                locator,
                self.limits.max_delta_depth,
                budget,
                cancellation,
            )
            .await?;
        let edges = plan
            .windows(2)
            .map(|pair| {
                (
                    (
                        pair[0].locator.pack_id,
                        pair[0].locator.location.pack_offset,
                    ),
                    (pair[1].oid, pair[1].locator),
                )
            })
            .collect();
        self.read_from_locator(
            session,
            requested,
            locator,
            None,
            DeltaReadState {
                max_object_bytes,
                root_size_limit,
                remaining_depth: self.limits.max_delta_depth,
                ancestors: HashSet::new(),
                replan: Arc::new(AtomicBool::new(false)),
                planned_bases: Some(Arc::new(edges)),
            },
            budget,
            cancellation,
        )
        .await
    }

    async fn read_from_locator(
        self: &Arc<Self>,
        session: &GitObjectLocatorSession,
        requested: gix_hash::ObjectId,
        locator: GitObjectLocator,
        mut first_entry: Option<PackedEntry>,
        mut delta: DeltaReadState,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<GitObject> {
        let mut current = (requested, locator);
        let mut pending = Vec::new();
        // Boxing recursive futures bounds their allocation, not the poll stack.
        // Keep physical traversal and delta unwinding iterative at every depth.
        let (mut base, mut cached) = loop {
            check_cancelled(cancellation)?;
            let (oid, locator) = current;
            let physical = (locator.pack_id, locator.location.pack_offset);
            if !delta.ancestors.insert(physical) {
                delta.replan.store(true, Ordering::Release);
                return Err(Error::Corrupt {
                    stage: CorruptionStage::Delta,
                });
            }
            let packed = match (first_entry.take(), delta.root_size_limit.take()) {
                (Some(entry), _) => entry,
                (None, Some(maximum)) => {
                    self.read_capped_entry(oid, locator, maximum, budget, cancellation)
                        .await?
                }
                (None, None) => {
                    self.read_packed_entry(
                        oid,
                        locator,
                        delta.max_object_bytes,
                        budget,
                        cancellation,
                    )
                    .await?
                }
            };
            if let Some(kind) = packed.header.as_kind() {
                let object = GitObject {
                    oid,
                    kind,
                    data: packed.inflated,
                };
                self.verify_read_object(&object, cancellation).await?;
                break (object, false);
            }
            if delta.remaining_depth == 0 {
                delta.replan.store(true, Ordering::Release);
                return Err(Error::LimitExceeded {
                    limit: "delta depth",
                    actual: 1,
                    maximum: 0,
                });
            }
            let planned = delta
                .planned_bases
                .as_ref()
                .and_then(|bases| bases.get(&physical))
                .copied();
            let local_base = match planned {
                Some(base) => Some(base),
                None => {
                    self.local_delta_base(
                        locator.pack_id,
                        locator.location.pack_offset,
                        packed.header,
                        budget,
                        cancellation,
                    )
                    .await?
                }
            };
            let base_oid = match (local_base, packed.header) {
                (Some((oid, _)), _) => oid,
                (None, Header::RefDelta { base_id }) => base_id,
                _ => {
                    return Err(Error::Corrupt {
                        stage: CorruptionStage::Delta,
                    });
                }
            };
            pending.try_reserve(1).map_err(|source| Error::Allocation {
                requested: std::mem::size_of::<(gix_hash::ObjectId, Bytes)>(),
                source,
            })?;
            pending.push((oid, packed.inflated));
            let key =
                crate::runtime::ObjectCacheKey::new(&self.identity, self.generation, base_oid);
            if let Some(object) = self
                .verified_cached_object(&key, delta.max_object_bytes, cancellation)
                .await?
            {
                break (object.as_ref().clone(), true);
            }
            let locator = match local_base {
                Some((_, locator)) => locator,
                None => self.locate(session, base_oid, budget, cancellation).await?,
            };
            current = (base_oid, locator);
            delta.remaining_depth -= 1;
        };
        while let Some((oid, instructions)) = pending.pop() {
            check_cancelled(cancellation)?;
            if !cached {
                let key =
                    crate::runtime::ObjectCacheKey::new(&self.identity, self.generation, base.oid);
                self.runtime
                    .insert_object(key, Arc::new(base.clone()))
                    .await;
            }
            let maximum = usize_limit(delta.max_object_bytes, "decoded object bytes")?;
            let result_size = delta::parse(&instructions, maximum)
                .map_err(|error| map_delta_error(error, oid))?
                .result_size;
            budget
                .charge(BudgetDimension::InflatedBytes, result_size as u64)
                .await?;
            let token = cancellation.clone();
            let kind = base.kind;
            let base_data = base.data;
            let reservation = self.runtime.resident.reserve(result_size)?;
            let data = self
                .runtime
                .run_cpu(cancellation, move || {
                    let parsed = delta::parse(&instructions, maximum)
                        .map_err(|error| map_delta_error(error, oid))?;
                    let data = delta::apply(&base_data, parsed, || token.is_cancelled())
                        .map_err(|error| map_delta_error(error, oid))?;
                    verify_object(oid, kind, &data)?;
                    check_cancelled(&token)?;
                    reservation.bind(Bytes::from(data))
                })
                .await?;
            base = GitObject { oid, kind, data };
            cached = false;
        }
        Ok(base)
    }

    async fn read_coalesced_range(
        &self,
        range: &CoalescedRange,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Bytes> {
        // The batch planner already chose useful gaps, and dense assembly sizes
        // its byte budget to them. A multi-entry miss fetches exactly; cached
        // windows can still serve it, and it retains its complete windows.
        let read_ahead = range.entries.len() == 1;
        match &range.source {
            CoalescedRangeSource::Pack(pack_id) => {
                self.read_pack_range(
                    pack_id,
                    range.start,
                    range.end,
                    budget,
                    cancellation,
                    read_ahead,
                )
                .await
            }
            CoalescedRangeSource::Object(path) => {
                // A batch inside one captured member shares point-read windows.
                // Cross-member batches retain physical source coalescing; a
                // pack window must never include another member's bytes.
                if let Some(first) = range.entries.first()
                    && range
                        .entries
                        .iter()
                        .all(|entry| entry.locator.pack_id == first.locator.pack_id)
                {
                    let pack_id = first.locator.pack_id;
                    let source = self.pack_source(&pack_id).ok_or(Error::Corrupt {
                        stage: CorruptionStage::PackEntry,
                    })?;
                    if source.path.as_ref() != Some(path) {
                        return Err(Error::Corrupt {
                            stage: CorruptionStage::PackEntry,
                        });
                    }
                    let start =
                        range
                            .start
                            .checked_sub(source.object_offset)
                            .ok_or(Error::Corrupt {
                                stage: CorruptionStage::PackEntry,
                            })?;
                    let end =
                        range
                            .end
                            .checked_sub(source.object_offset)
                            .ok_or(Error::Corrupt {
                                stage: CorruptionStage::PackEntry,
                            })?;
                    return self
                        .read_pack_range(&pack_id, start, end, budget, cancellation, read_ahead)
                        .await;
                }
                self.read_object_range(path, range.start, range.end, budget, cancellation)
                    .await
            }
        }
    }

    async fn read_object_range(
        &self,
        path: &ObjectPath,
        start: u64,
        end: u64,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Bytes> {
        let length = end.checked_sub(start).ok_or(Error::Corrupt {
            stage: CorruptionStage::PackEntry,
        })?;
        check_limit(
            "fetched bytes",
            length,
            budget.remaining(BudgetDimension::FetchedBytes).await,
        )?;
        let bytes = self
            .read_object_range_admitted(
                path,
                start,
                end,
                budget.read_admission(cancellation.clone()),
                cancellation,
            )
            .await?;
        if bytes.len() as u64 != length {
            return Err(Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            });
        }
        Ok(bytes)
    }

    async fn read_object_range_admitted(
        &self,
        path: &ObjectPath,
        start: u64,
        end: u64,
        admission: Arc<dyn crab_storage::ReadAdmission>,
        cancellation: &CancellationToken,
    ) -> Result<Bytes> {
        let length = end.checked_sub(start).ok_or(Error::Corrupt {
            stage: CorruptionStage::PackEntry,
        })?;
        let reservation = self
            .runtime
            .resident
            .reserve(usize_limit(length, "resident read bytes")?)?;
        let store = self.store.clone().with_read_admission(admission);
        let origin_permit = self.runtime.origin_permit(cancellation).await?;
        let bytes = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(Error::Cancelled),
            bytes = store.range_get(path, start..end) => bytes?,
        };
        observe_storage_read("range_get", bytes.len() as u64);
        drop(origin_permit);
        check_cancelled(cancellation)?;
        if bytes.len() as u64 != length {
            return Err(Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            });
        }
        reservation.bind(bytes)
    }

    async fn locate(
        &self,
        session: &GitObjectLocatorSession,
        oid: gix_hash::ObjectId,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<GitObjectLocator> {
        let oid_bytes: [u8; 20] = oid
            .as_bytes()
            .try_into()
            .map_err(|_| Error::UnsupportedObjectFormat)?;
        let oid_batch = [oid_bytes];
        let lookup = self
            .lookup_batch_for_read(session, &oid_batch, budget, cancellation)
            .await?;
        match lookup.into_iter().next() {
            Some(GitObjectLookup::Hit(locator)) => Ok(locator),
            Some(GitObjectLookup::Corrupt) => Err(Error::Corrupt {
                stage: CorruptionStage::Locator,
            }),
            Some(GitObjectLookup::Miss) | None => Err(Error::ObjectNotFound { oid }),
        }
    }

    async fn verify_read_object(
        &self,
        object: &GitObject,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        if object.data.len() < INLINE_CHECKSUM_BYTES {
            return verify_object(object.oid, object.kind, &object.data);
        }
        let object = object.clone();
        let token = cancellation.clone();
        self.runtime
            .run_cpu(cancellation, move || {
                verify_object(object.oid, object.kind, &object.data)?;
                check_cancelled(&token)
            })
            .await
    }

    async fn verified_cached_object(
        &self,
        key: &crate::runtime::ObjectCacheKey,
        max_object_bytes: u64,
        cancellation: &CancellationToken,
    ) -> Result<Option<Arc<GitObject>>> {
        let Some(object) = self.runtime.cached_object(key).await else {
            return Ok(None);
        };
        check_limit(
            "decoded object bytes",
            object.data.len() as u64,
            max_object_bytes,
        )?;
        let large = object.data.len() >= INLINE_CHECKSUM_BYTES;
        let runtime = Arc::clone(&self.runtime);
        let token = cancellation.clone();
        let verify = move || {
            check_cancelled(&token)?;
            let started = Instant::now();
            let verified = gix_object::Data::new(&object.data, object.kind, gix_hash::Kind::Sha1)
                .verify_checksum(&object.oid);
            runtime.metrics().record(crate::MetricObservation {
                kind: crate::MetricKind::CacheVerification,
                value: object.data.len() as u64,
                duration: Some(started.elapsed()),
                outcome: None,
                cache: None,
            });
            verified.map_err(|source| Error::CacheCorrupt {
                oid: object.oid,
                source,
            })?;
            check_cancelled(&token)?;
            Ok(object)
        };
        let result = if large {
            self.runtime.run_cpu(cancellation, verify).await
        } else {
            verify()
        };
        if matches!(result, Err(Error::CacheCorrupt { .. })) {
            self.runtime.remove_object(key).await;
        }
        result.map(Some)
    }

    async fn read_packed_entry(
        self: &Arc<Self>,
        oid: gix_hash::ObjectId,
        locator: GitObjectLocator,
        max_object_bytes: u64,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<PackedEntry> {
        let end = self.checked_packed_entry_end(locator, budget).await?;
        let runtime = Arc::clone(&self.runtime);
        let work_runtime = Arc::clone(&self.runtime);
        let cache_key = crate::runtime::ObjectCacheKey::new(&self.identity, self.generation, oid);
        let work_cache_key = cache_key.clone();
        let reader = Arc::clone(self);
        let max_inflated = self.limits.max_inflated_entry_bytes;
        let pack_offset = locator.location.pack_offset;
        let entry_len = locator.location.entry_len;
        let packed = runtime
            .read_packed_singleflight(
                cache_key,
                max_inflated,
                max_object_bytes,
                cancellation,
                budget,
                move |shared_cancellation, shared_budget| async move {
                    // An earlier flight can populate the cache while this caller
                    // waits for lookup/admission. Recheck before another origin read.
                    if let Some(object) = reader
                        .verified_cached_object(
                            &work_cache_key,
                            max_object_bytes,
                            &shared_cancellation,
                        )
                        .await?
                    {
                        let header = match object.kind {
                            gix_object::Kind::Commit => Header::Commit,
                            gix_object::Kind::Tree => Header::Tree,
                            gix_object::Kind::Blob => Header::Blob,
                            gix_object::Kind::Tag => Header::Tag,
                        };
                        shared_budget
                            .charge(BudgetDimension::InflatedBytes, object.data.len() as u64)
                            .await?;
                        return Ok(PackedEntry {
                            header,
                            inflated: object.data.clone(),
                        });
                    }
                    let maximum = shared_budget.remaining(BudgetDimension::FetchedBytes).await;
                    let bytes = reader
                        .read_pack_range_admitted(
                            &locator.pack_id,
                            pack_offset,
                            end,
                            maximum,
                            shared_budget.clone(),
                            &shared_cancellation,
                        )
                        .await?;
                    if bytes.len() as u64 != entry_len {
                        return Err(Error::Corrupt {
                            stage: CorruptionStage::PackEntry,
                        });
                    }
                    reader
                        .verify_packed_entry_crc(oid, &locator, &bytes)
                        .await?;
                    let inflated_bytes = packed_entry_allocation_bytes(
                        oid,
                        pack_offset,
                        &bytes,
                        max_inflated,
                        max_object_bytes,
                    )?;
                    shared_budget
                        .charge(BudgetDimension::InflatedBytes, inflated_bytes)
                        .await?;
                    let decode_cancellation = shared_cancellation.clone();
                    let resident = work_runtime.resident.clone();
                    let packed = work_runtime
                        .run_cpu(&shared_cancellation, move || {
                            let packed = inflate_entry(
                                oid,
                                pack_offset,
                                bytes,
                                max_inflated,
                                max_object_bytes,
                                &decode_cancellation,
                                &resident,
                            )?;
                            if let Some(kind) = packed.header.as_kind() {
                                verify_object(oid, kind, &packed.inflated)?;
                            }
                            check_cancelled(&decode_cancellation)?;
                            Ok(packed)
                        })
                        .await?;
                    if let Some(kind) = packed.header.as_kind() {
                        work_runtime
                            .insert_object(
                                work_cache_key,
                                Arc::new(GitObject {
                                    oid,
                                    kind,
                                    data: packed.inflated.clone(),
                                }),
                            )
                            .await;
                    }
                    Ok(PackedEntry {
                        header: packed.header,
                        inflated: packed.inflated,
                    })
                },
            )
            .await?;
        Ok(PackedEntry {
            header: packed.header,
            inflated: packed.inflated.clone(),
        })
    }

    async fn checked_packed_entry_end(
        &self,
        locator: GitObjectLocator,
        budget: &OperationBudget,
    ) -> Result<u64> {
        check_limit(
            "packed entry bytes",
            locator.location.entry_len,
            self.limits.max_packed_entry_bytes,
        )?;
        check_limit(
            "fetched bytes",
            locator.location.entry_len,
            budget.remaining(BudgetDimension::FetchedBytes).await,
        )?;
        locator
            .location
            .pack_offset
            .checked_add(locator.location.entry_len)
            .ok_or(Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            })
    }

    fn checked_inflated_size(
        &self,
        oid: gix_hash::ObjectId,
        locator: GitObjectLocator,
        bytes: &[u8],
        max_object_bytes: u64,
    ) -> Result<u64> {
        if bytes.len() as u64 != locator.location.entry_len {
            return Err(Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            });
        }
        if gix_features::hash::crc32(bytes) != locator.location.crc32 {
            return Err(Error::PackedEntryCrcMismatch { oid });
        }
        packed_entry_allocation_bytes(
            oid,
            locator.location.pack_offset,
            bytes,
            self.limits.max_inflated_entry_bytes,
            max_object_bytes,
        )
    }

    async fn inflate_packed_entry(
        &self,
        oid: gix_hash::ObjectId,
        offset: u64,
        bytes: Bytes,
        max_object_bytes: u64,
        cancellation: &CancellationToken,
    ) -> Result<PackedEntry> {
        let token = cancellation.clone();
        let max_inflated = self.limits.max_inflated_entry_bytes;
        let resident = self.runtime.resident.clone();
        self.runtime
            .run_cpu(cancellation, move || {
                inflate_entry(
                    oid,
                    offset,
                    bytes,
                    max_inflated,
                    max_object_bytes,
                    &token,
                    &resident,
                )
            })
            .await
    }

    async fn read_capped_entry(
        &self,
        oid: gix_hash::ObjectId,
        locator: GitObjectLocator,
        maximum: u64,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<PackedEntry> {
        // The compressed entry is bounds- and CRC-checked once. Keep it for
        // decoding after the size check so selecting an eligible root needs no
        // second storage read.
        let bytes = self
            .fetch_packed_entry(oid, locator, budget, cancellation)
            .await?;
        let pack_offset = locator.location.pack_offset;
        let entry = gix_pack::data::Entry::from_bytes(&bytes, pack_offset, 20)
            .map_err(|source| Error::PackEntry { oid, source })?;
        if entry.header.as_kind().is_some() {
            check_limit(REQUESTED_OBJECT_SIZE, entry.decompressed_size, maximum)?;
        }
        let max_inflated = self.limits.max_inflated_entry_bytes;
        let max_object = self.limits.max_object_bytes;
        let inflated =
            packed_entry_allocation_bytes(oid, pack_offset, &bytes, max_inflated, max_object)?;
        budget
            .charge(BudgetDimension::InflatedBytes, inflated)
            .await?;
        let token = cancellation.clone();
        let resident = Arc::clone(&self.runtime.resident);
        self.runtime
            .run_cpu(cancellation, move || {
                let packed = inflate_entry(
                    oid,
                    pack_offset,
                    bytes,
                    max_inflated,
                    max_object,
                    &token,
                    &resident,
                )?;
                if packed.header.as_kind().is_none() {
                    let instructions = delta::parse(&packed.inflated, usize::MAX)
                        .map_err(|error| map_delta_error(error, oid))?;
                    if instructions.result_size as u64 > maximum {
                        delta::validate(&instructions, || token.is_cancelled())
                            .map_err(|error| map_delta_error(error, oid))?;
                        check_limit(
                            REQUESTED_OBJECT_SIZE,
                            instructions.result_size as u64,
                            maximum,
                        )?;
                    }
                }
                Ok(packed)
            })
            .await
    }

    async fn inspect_packed_entry(
        &self,
        oid: gix_hash::ObjectId,
        locator: GitObjectLocator,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<EntryDescriptor> {
        let bytes = self
            .fetch_packed_entry(oid, locator, budget, cancellation)
            .await?;
        let max_inflated = self.limits.max_inflated_entry_bytes;
        let pack_offset = locator.location.pack_offset;
        let entry = gix_pack::data::Entry::from_bytes(&bytes, pack_offset, 20)
            .map_err(|source| Error::PackEntry { oid, source })?;
        if entry.header.as_kind().is_none() {
            check_limit(
                "inflated pack entry bytes",
                entry.decompressed_size,
                max_inflated,
            )?;
            budget
                .charge(BudgetDimension::InflatedBytes, entry.decompressed_size)
                .await?;
        }
        let token = cancellation.clone();
        let resident = self.runtime.resident.clone();
        let descriptor = self
            .runtime
            .run_cpu(cancellation, move || {
                inspect_entry(oid, pack_offset, bytes, max_inflated, &token, &resident)
            })
            .await?;
        Ok(descriptor)
    }

    async fn verify_packed_entry_crc(
        &self,
        oid: gix_hash::ObjectId,
        locator: &GitObjectLocator,
        bytes: &[u8],
    ) -> Result<()> {
        if gix_features::hash::crc32(bytes) != locator.location.crc32 {
            // Reject this read without retrying origin. A later request must
            // not inherit a speculative window containing corrupt entry bytes.
            self.runtime.discard_pack_windows().await;
            return Err(Error::PackedEntryCrcMismatch { oid });
        }
        Ok(())
    }

    async fn fetch_packed_entry(
        &self,
        oid: gix_hash::ObjectId,
        locator: GitObjectLocator,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Bytes> {
        let end = self.checked_packed_entry_end(locator, budget).await?;
        let bytes = self
            .read_pack_range(
                &locator.pack_id,
                locator.location.pack_offset,
                end,
                budget,
                cancellation,
                true,
            )
            .await?;
        if bytes.len() as u64 != locator.location.entry_len {
            return Err(Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            });
        }
        self.verify_packed_entry_crc(oid, &locator, &bytes).await?;
        Ok(bytes)
    }

    async fn local_delta_base(
        &self,
        pack_id: MerkleHash,
        pack_offset: u64,
        header: Header,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Option<(gix_hash::ObjectId, GitObjectLocator)>> {
        if let (Header::RefDelta { base_id }, Some(locators)) = (header, &self.inline_locators) {
            let oid: [u8; 20] = base_id
                .as_bytes()
                .try_into()
                .map_err(|_| Error::UnsupportedObjectFormat)?;
            if let Some(locator) = locators
                .get(&oid)
                .filter(|locator| locator.pack_id == pack_id)
            {
                return Ok(Some((base_id, *locator)));
            }
        }
        if let (Header::RefDelta { base_id }, Some(index)) = (header, &self.object_index) {
            let oid: [u8; 20] = base_id
                .as_bytes()
                .try_into()
                .map_err(|_| Error::UnsupportedObjectFormat)?;
            let store = self
                .store
                .clone()
                .with_read_admission(budget.read_admission(cancellation.clone()));
            let oids = [oid];
            let locations = tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                result = index.lookup(&store, &oids, &self.inventory) => result?,
            };
            let locator = locations
                .into_iter()
                .next()
                .flatten()
                .ok_or(Error::ObjectNotFound { oid: base_id })?;
            // The captured primary already proves this in-pack representation;
            // requiring an IDX sidecar would defeat authoritative page-only reads.
            if locator.pack_id == pack_id {
                return Ok(Some((base_id, locator)));
            }
            let local = tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                result = index.entry_in_pack(&store, pack_id, &oid, &self.inventory) => result?,
            };
            return Ok(local.map(|locator| (base_id, locator)));
        }
        if let (Header::OfsDelta { base_distance }, Some(index)) = (header, &self.object_index) {
            let base_offset = Header::verified_base_pack_offset(pack_offset, base_distance).ok_or(
                Error::Corrupt {
                    stage: CorruptionStage::Delta,
                },
            )?;
            let store = self
                .store
                .clone()
                .with_read_admission(budget.read_admission(cancellation.clone()));
            let offsets = [(pack_id, base_offset)];
            let entries = tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                result = index.entries_at_offsets(&store, &offsets, &self.inventory) => result?,
            };
            return entries
                .into_iter()
                .next()
                .flatten()
                .map(|(oid, locator)| Some((gix_hash::ObjectId::from(oid), locator)))
                .ok_or(Error::DeltaBaseNotFound {
                    pack_id,
                    pack_offset: base_offset,
                });
        }
        let index = self.load_pack_index(pack_id, budget, cancellation).await?;
        let position = match header {
            Header::OfsDelta { base_distance } => {
                let base_offset = Header::verified_base_pack_offset(pack_offset, base_distance)
                    .ok_or(Error::Corrupt {
                        stage: CorruptionStage::Delta,
                    })?;
                index
                    .position_at_offset(base_offset)
                    .ok_or(Error::DeltaBaseNotFound {
                        pack_id,
                        pack_offset: base_offset,
                    })?
            }
            Header::RefDelta { base_id } => match index.object_ids.binary_search(&base_id) {
                Ok(position) => position,
                Err(_) => return Ok(None),
            },
            Header::Commit | Header::Tree | Header::Blob | Header::Tag => return Ok(None),
        };
        // OFS_DELTA and in-pack REF_DELTA select a physical representation.
        // Repeating global OID lookup can select a different delta and invent a cycle.
        Ok(Some((
            index.object_ids[position],
            GitObjectLocator {
                ordinal: 0,
                pack_id,
                location: index.location_at(position)?,
                metadata: Default::default(),
            },
        )))
    }

    async fn load_pack_index(
        &self,
        pack_id: MerkleHash,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Arc<PackIndex>> {
        let cache_key = crate::runtime::PackIndexCacheKey::new(&self.identity, pack_id);
        let cached = self
            .runtime
            .cached_pack_index(&cache_key, self.limits.max_pack_index_bytes)
            .await;
        if let Some(index) = cached {
            return Ok(index);
        }
        let inventory = self
            .inventory
            .get(&pack_id)
            .copied()
            .ok_or(Error::Corrupt {
                stage: CorruptionStage::Inventory,
            })?;
        if let Some(source) = self.pack_source(&pack_id).cloned() {
            let source_size = source.index.as_ref().map_or_else(
                || {
                    source.lazy_index.as_ref().map_or_else(
                        || {
                            source
                                .lazy_sidecars
                                .as_ref()
                                .map_or(0, |lazy| lazy.index.length)
                        },
                        |lazy| lazy.index.length,
                    )
                },
                |index| index.len() as u64,
            );
            check_limit(
                "pack index bytes",
                source_size,
                self.limits.max_pack_index_bytes,
            )?;
            let runtime = Arc::clone(&self.runtime);
            let store = self.store.clone();
            let source_for_work = source.clone();
            let index = runtime
                .clone()
                .load_pack_index_singleflight(
                    cache_key,
                    self.limits.max_pack_index_bytes,
                    cancellation,
                    budget,
                    move |shared_cancellation, shared_budget| async move {
                        check_cancelled(&shared_cancellation)?;
                        let (index_bytes, kind_metadata) =
                            if let Some(index) = source_for_work.index.clone() {
                                shared_budget
                                    .charge(BudgetDimension::FetchedBytes, index.len() as u64)
                                    .await?;
                                (index, source_for_work.kind_metadata.clone())
                            } else if let Some(lazy) = source_for_work.lazy_index.clone() {
                                let path = source_for_work.path.clone().ok_or(Error::Corrupt {
                                    stage: CorruptionStage::PackIndex,
                                })?;
                                let admission: Arc<dyn crab_storage::ReadAdmission> =
                                    shared_budget.clone();
                                let index = read_lazy_range_from_store(
                                    &store,
                                    &runtime,
                                    &path,
                                    lazy.source_size,
                                    &lazy.index,
                                    admission,
                                    &shared_cancellation,
                                )
                                .await?;
                                (index, None)
                            } else if let Some(lazy) = source_for_work.lazy_sidecars.clone() {
                                let path = source_for_work.path.clone().ok_or(Error::Corrupt {
                                    stage: CorruptionStage::PackIndex,
                                })?;
                                let admission: Arc<dyn crab_storage::ReadAdmission> =
                                    shared_budget.clone();
                                let (index, _reverse_index, kind_metadata) =
                                    read_lazy_sidecars_from_store(
                                        &store,
                                        &runtime,
                                        &path,
                                        lazy,
                                        admission,
                                        &shared_cancellation,
                                    )
                                    .await?;
                                (index, Some(kind_metadata))
                            } else {
                                return Err(Error::Corrupt {
                                    stage: CorruptionStage::PackIndex,
                                });
                            };
                        if let Some(kind_metadata) = &kind_metadata {
                            let maximum =
                                crab_git::max_pack_kind_metadata_size(inventory.object_count)
                                    .ok_or(Error::Corrupt {
                                        stage: CorruptionStage::PackIndex,
                                    })?;
                            if kind_metadata.len() as u64 > maximum {
                                return Err(Error::Corrupt {
                                    stage: CorruptionStage::PackIndex,
                                });
                            }
                        }
                        let memory = runtime
                            .reserve_bytes(pack_index_allocation(
                                inventory,
                                kind_metadata.as_ref(),
                            )?)
                            .await?;
                        let token = shared_cancellation.clone();
                        let index = runtime
                            .run_cpu(&shared_cancellation, move || {
                                parse_pack_index(
                                    pack_id,
                                    inventory,
                                    index_bytes,
                                    kind_metadata,
                                    &token,
                                    memory,
                                )
                            })
                            .await?;
                        Ok(index)
                    },
                )
                .await?;
            return Ok(index);
        }
        let path = repo_pack_index_path(&self.repo_prefix, &pack_id);
        let source_size = if let Some(source_size) =
            self.runtime.cached_pack_index_source_size(&cache_key).await
        {
            source_size
        } else {
            // HEAD is immutable metadata, but it still consumes an origin
            // request. Coalesce concurrent misses before reading the index so
            // a fanout of delta-base lookups does not multiply HEAD traffic.
            let store = self.store.clone();
            let path = path.clone();
            let work_runtime = Arc::clone(&self.runtime);
            self.runtime
                .load_pack_index_size_singleflight(
                    cache_key.clone(),
                    cancellation,
                    budget,
                    move |shared_cancellation, shared_budget| async move {
                        let store = store.with_read_admission(shared_budget);
                        let origin_permit =
                            work_runtime.origin_permit(&shared_cancellation).await?;
                        let metadata = tokio::select! {
                            biased;
                            () = shared_cancellation.cancelled() => return Err(Error::Cancelled),
                            metadata = store.head(&path) => metadata?,
                        };
                        drop(origin_permit);
                        Ok(metadata.size)
                    },
                )
                .await?
        };
        check_limit(
            "pack index bytes",
            source_size,
            self.limits.max_pack_index_bytes,
        )?;
        // A concurrent producer may have populated the parsed cache while this
        // caller waited for the size flight. Avoid charging or loading it
        // again when the verified index is already available.
        if let Some(index) = self
            .runtime
            .cached_pack_index(&cache_key, self.limits.max_pack_index_bytes)
            .await
        {
            return Ok(index);
        }
        check_limit(
            "fetched bytes",
            source_size,
            budget.remaining(BudgetDimension::FetchedBytes).await,
        )?;
        let store = self.store.clone();
        let size = source_size;
        let kind_path = repo_pack_kind_metadata_path(&self.repo_prefix, &pack_id);
        let flight_runtime = Arc::clone(&self.runtime);
        let work_runtime = Arc::clone(&self.runtime);
        let index = flight_runtime
            .load_pack_index_singleflight(
                cache_key,
                self.limits.max_pack_index_bytes,
                cancellation,
                budget,
                move |shared_cancellation, shared_budget| async move {
                    let store = store.with_read_admission(shared_budget);
                    let buffer = work_runtime
                        .reserve_bytes(usize_limit(size, "resident read bytes")?)
                        .await?;
                    let origin_permit = work_runtime.origin_permit(&shared_cancellation).await?;
                    let bytes = tokio::select! {
                        biased;
                        () = shared_cancellation.cancelled() => return Err(Error::Cancelled),
                        bytes = store.range_get(&path, 0..size) => bytes?,
                    };
                    observe_storage_read("range_get", bytes.len() as u64);
                    check_cancelled(&shared_cancellation)?;
                    if bytes.len() as u64 != size {
                        return Err(Error::Corrupt {
                            stage: CorruptionStage::PackIndex,
                        });
                    }
                    let bytes = buffer.bind(bytes)?;
                    let kind_maximum = crab_git::max_pack_kind_metadata_size(
                        inventory.object_count,
                    )
                    .ok_or(Error::Corrupt {
                        stage: CorruptionStage::PackIndex,
                    })?;
                    let kind_metadata = {
                        let mut buffer = work_runtime
                            .reserve_bytes(usize_limit(kind_maximum, "resident read bytes")?)
                            .await?;
                        match store.get_with_etag_bounded(&kind_path, kind_maximum).await {
                            Ok((bytes, _)) => {
                                observe_storage_read("pack_kind_metadata", bytes.len() as u64);
                                // Admission had to cover every possible external base;
                                // the parse holds only the sidecar actually stored.
                                buffer.shrink_to(bytes.len());
                                Some(buffer.bind(bytes)?)
                            }
                            Err(crab_storage::StorageError::NotFound { .. }) => None,
                            Err(error) => return Err(error.into()),
                        }
                    };
                    drop(origin_permit);
                    check_cancelled(&shared_cancellation)?;
                    let memory = work_runtime
                        .reserve_bytes(pack_index_allocation(inventory, kind_metadata.as_ref())?)
                        .await?;
                    let token = shared_cancellation.clone();
                    let index = work_runtime
                        .run_cpu(&shared_cancellation, move || {
                            parse_pack_index(
                                pack_id,
                                inventory,
                                bytes,
                                kind_metadata,
                                &token,
                                memory,
                            )
                        })
                        .await?;
                    Ok(index)
                },
            )
            .await?;
        Ok(index)
    }

    pub(crate) async fn pack_checksum_for_exact_objects(
        &self,
        pack_id: MerkleHash,
        object_ids: &[gix_hash::ObjectId],
        allowed_external_bases: &[gix_hash::ObjectId],
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Option<[u8; 20]>> {
        let index = self.load_pack_index(pack_id, budget, cancellation).await?;
        if index.object_ids.len() != object_ids.len() {
            return Ok(None);
        }
        let matches = object_ids
            .iter()
            .all(|oid| index.object_ids.binary_search(oid).is_ok());
        if !matches {
            return Ok(None);
        }
        if index.external_delta_bases.iter().any(|(_, base)| {
            !object_ids.iter().any(|oid| oid == base)
                && !allowed_external_bases.iter().any(|oid| oid == base)
        }) {
            return Ok(None);
        }
        Ok(Some(index.pack_checksum))
    }

    pub(crate) async fn download_pack_to_path(
        &self,
        pack_id: MerkleHash,
        expected_size: u64,
        destination: &std::path::Path,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
        progress: Option<&(dyn Fn(u64) + Send + Sync)>,
    ) -> Result<VerifiedPackIdentity> {
        check_limit(
            "fetched bytes",
            expected_size,
            budget.remaining(BudgetDimension::FetchedBytes).await,
        )?;
        if let Some(source) = self.pack_source(&pack_id).cloned() {
            return self
                .download_pack_source_to_path(
                    pack_id,
                    expected_size,
                    destination,
                    budget,
                    cancellation,
                    progress,
                    source,
                )
                .await;
        }
        let store = self
            .store
            .clone()
            .with_read_admission(budget.read_admission(cancellation.clone()));
        let path = repo_pack_path(&self.repo_prefix, &pack_id);
        let admission = Some(self.runtime.origin_admission());
        let (metadata, range, stream) = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(Error::Cancelled),
            result = store.get_parallel_stream(&path, expected_size, admission, cancellation) => result?,
        };
        if metadata.size != expected_size || range != (0..expected_size) {
            return Err(Error::Corrupt {
                stage: CorruptionStage::Inventory,
            });
        }
        if expected_size < 32 {
            return Err(Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            });
        }
        let file = tokio::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(destination)
            .await
            .map_err(|source| {
                Error::Metadata(crab_metadata::error::MetadataError::Io { source })
            })?;
        let mut file = tokio::io::BufWriter::with_capacity(PACK_FILE_BUFFER_BYTES, file);
        let expected_hash = pack_id.to_string();
        let result = write_verified_pack_stream(
            &mut file,
            stream,
            &expected_hash,
            expected_size,
            None,
            cancellation,
            progress,
        )
        .await;
        if result.is_ok() {
            observe_storage_read("pack_stream", expected_size);
        }
        result
    }

    async fn download_pack_source_to_path(
        &self,
        pack_id: MerkleHash,
        expected_size: u64,
        destination: &std::path::Path,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
        progress: Option<&(dyn Fn(u64) + Send + Sync)>,
        source: RemoteGitPackSource,
    ) -> Result<VerifiedPackIdentity> {
        if source.pack_size != expected_size {
            return Err(Error::Corrupt {
                stage: CorruptionStage::Inventory,
            });
        }
        let file = tokio::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(destination)
            .await
            .map_err(|source| {
                Error::Metadata(crab_metadata::error::MetadataError::Io { source })
            })?;
        let stream = if let Some(pack) = source.pack {
            budget
                .charge(BudgetDimension::FetchedBytes, expected_size)
                .await?;
            stream::once(async move { Ok(pack) }).boxed()
        } else {
            let (path, range) =
                self.pack_path_range(&pack_id, 0, expected_size)?
                    .ok_or(Error::Corrupt {
                        stage: CorruptionStage::PackEntry,
                    })?;
            let store = self
                .store
                .clone()
                .with_read_admission(budget.read_admission(cancellation.clone()));
            let admission = Some(self.runtime.origin_admission());
            let (metadata, returned_range, stream) = tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                result = store.get_parallel_range_stream(&path, range.clone(), admission, cancellation) => result?,
            };
            if returned_range != range || metadata.size < range.end || metadata.size == 0 {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::Inventory,
                });
            }
            stream
        };
        let mut file = tokio::io::BufWriter::with_capacity(PACK_FILE_BUFFER_BYTES, file);
        let expected_hash = pack_id.to_string();
        let result = write_verified_pack_stream(
            &mut file,
            stream,
            &expected_hash,
            expected_size,
            None,
            cancellation,
            progress,
        )
        .await;
        if result.is_ok() {
            observe_storage_read("pack_source_stream", expected_size);
        }
        result
    }

    pub(crate) async fn download_pack_index_to_path(
        &self,
        pack_id: MerkleHash,
        maximum_size: u64,
        destination: &std::path::Path,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        if let Some(source) = self.pack_source(&pack_id) {
            if let Some(bytes) = source.index.clone() {
                return self
                    .write_inline_artifact(
                        bytes,
                        maximum_size,
                        destination,
                        budget,
                        cancellation,
                        "pack index bytes",
                        "pack_index_source",
                    )
                    .await;
            }
            if let Some(lazy) = source.lazy_index.clone() {
                let path = source.path.clone().ok_or(Error::Corrupt {
                    stage: CorruptionStage::PackIndex,
                })?;
                let bytes = read_lazy_range_from_store(
                    &self.store,
                    &self.runtime,
                    &path,
                    lazy.source_size,
                    &lazy.index,
                    budget.read_admission(cancellation.clone()),
                    cancellation,
                )
                .await?;
                return self
                    .write_fetched_artifact(
                        bytes,
                        maximum_size,
                        destination,
                        cancellation,
                        "pack index bytes",
                        "pack_index_source",
                    )
                    .await;
            }
            let lazy = source.lazy_sidecars.clone().ok_or(Error::Corrupt {
                stage: CorruptionStage::PackIndex,
            })?;
            let window_size =
                lazy.window
                    .end
                    .checked_sub(lazy.window.start)
                    .ok_or(Error::Corrupt {
                        stage: CorruptionStage::PackIndex,
                    })?;
            check_limit(
                "fetched bytes",
                window_size,
                budget.remaining(BudgetDimension::FetchedBytes).await,
            )?;
            let path = source.path.clone().ok_or(Error::Corrupt {
                stage: CorruptionStage::PackIndex,
            })?;
            let (index, _, _) = read_lazy_sidecars_from_store(
                &self.store,
                &self.runtime,
                &path,
                lazy,
                budget.read_admission(cancellation.clone()),
                cancellation,
            )
            .await?;
            return self
                .write_fetched_artifact(
                    index,
                    maximum_size,
                    destination,
                    cancellation,
                    "pack index bytes",
                    "pack_index_source",
                )
                .await;
        }
        self.download_pack_artifact_to_path(
            repo_pack_index_path(&self.repo_prefix, &pack_id),
            maximum_size,
            destination,
            budget,
            cancellation,
            "pack_index_stream",
            "pack index bytes",
        )
        .await
    }

    pub(crate) async fn download_pack_reverse_index_to_path(
        &self,
        pack_id: MerkleHash,
        maximum_size: u64,
        destination: &std::path::Path,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        if let Some(source) = self.pack_source(&pack_id) {
            if let Some(bytes) = source.reverse_index.clone() {
                return self
                    .write_inline_artifact(
                        bytes,
                        maximum_size,
                        destination,
                        budget,
                        cancellation,
                        "pack reverse-index bytes",
                        "pack_reverse_index_source",
                    )
                    .await;
            }
            if let Some(lazy) = source.lazy_index.clone() {
                let path = source.path.clone().ok_or(Error::Corrupt {
                    stage: CorruptionStage::PackIndex,
                })?;
                let bytes = read_lazy_range_from_store(
                    &self.store,
                    &self.runtime,
                    &path,
                    lazy.source_size,
                    &lazy.reverse_index,
                    budget.read_admission(cancellation.clone()),
                    cancellation,
                )
                .await?;
                return self
                    .write_fetched_artifact(
                        bytes,
                        maximum_size,
                        destination,
                        cancellation,
                        "pack reverse-index bytes",
                        "pack_reverse_index_source",
                    )
                    .await;
            }
            let lazy = source.lazy_sidecars.clone().ok_or(Error::Corrupt {
                stage: CorruptionStage::PackIndex,
            })?;
            let window_size =
                lazy.window
                    .end
                    .checked_sub(lazy.window.start)
                    .ok_or(Error::Corrupt {
                        stage: CorruptionStage::PackIndex,
                    })?;
            check_limit(
                "fetched bytes",
                window_size,
                budget.remaining(BudgetDimension::FetchedBytes).await,
            )?;
            let path = source.path.clone().ok_or(Error::Corrupt {
                stage: CorruptionStage::PackIndex,
            })?;
            let (_, reverse_index, _) = read_lazy_sidecars_from_store(
                &self.store,
                &self.runtime,
                &path,
                lazy,
                budget.read_admission(cancellation.clone()),
                cancellation,
            )
            .await?;
            return self
                .write_fetched_artifact(
                    reverse_index,
                    maximum_size,
                    destination,
                    cancellation,
                    "pack reverse-index bytes",
                    "pack_reverse_index_source",
                )
                .await;
        }
        self.download_pack_artifact_to_path(
            repo_pack_reverse_index_path(&self.repo_prefix, &pack_id),
            maximum_size,
            destination,
            budget,
            cancellation,
            "pack_reverse_index_stream",
            "pack reverse-index bytes",
        )
        .await
    }

    async fn write_inline_artifact(
        &self,
        bytes: Bytes,
        maximum_size: u64,
        destination: &std::path::Path,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
        limit: &'static str,
        storage_request: &'static str,
    ) -> Result<()> {
        check_cancelled(cancellation)?;
        let size = bytes.len() as u64;
        check_limit(limit, size, maximum_size)?;
        check_limit(
            "fetched bytes",
            size,
            budget.remaining(BudgetDimension::FetchedBytes).await,
        )?;
        budget.charge(BudgetDimension::FetchedBytes, size).await?;
        self.write_fetched_artifact(
            bytes,
            maximum_size,
            destination,
            cancellation,
            limit,
            storage_request,
        )
        .await
    }

    async fn write_fetched_artifact(
        &self,
        bytes: Bytes,
        maximum_size: u64,
        destination: &std::path::Path,
        cancellation: &CancellationToken,
        limit: &'static str,
        storage_request: &'static str,
    ) -> Result<()> {
        use tokio::io::AsyncWriteExt as _;

        check_cancelled(cancellation)?;
        let size = bytes.len() as u64;
        check_limit(limit, size, maximum_size)?;
        let result = async {
            let mut file = tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(destination)
                .await
                .map_err(|source| {
                    Error::Metadata(crab_metadata::error::MetadataError::Io { source })
                })?;
            let written = file.write_all(&bytes).await.map_err(|source| {
                Error::Metadata(crab_metadata::error::MetadataError::Io { source })
            });
            let flushed = file.flush().await.map_err(|source| {
                Error::Metadata(crab_metadata::error::MetadataError::Io { source })
            });
            written.and(flushed)?;
            check_cancelled(cancellation)?;
            observe_storage_read(storage_request, size);
            Ok(())
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(destination).await;
        }
        result
    }

    async fn download_pack_artifact_to_path(
        &self,
        path: object_store::path::Path,
        maximum_size: u64,
        destination: &std::path::Path,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
        storage_request: &'static str,
        limit: &'static str,
    ) -> Result<()> {
        use tokio::io::AsyncWriteExt as _;

        let store = self
            .store
            .clone()
            .with_read_admission(budget.read_admission(cancellation.clone()));
        let origin_permit = self.runtime.origin_permit(cancellation).await?;
        let result = async {
            let (metadata, range, mut stream) = tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                result = store.get_stream(&path, None) => result?,
            };
            if range != (0..metadata.size) {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::PackIndex,
                });
            }
            check_limit(limit, metadata.size, maximum_size)?;
            let file = tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(destination)
                .await
                .map_err(|source| {
                    Error::Metadata(crab_metadata::error::MetadataError::Io { source })
                })?;
            let mut file = tokio::io::BufWriter::with_capacity(PACK_FILE_BUFFER_BYTES, file);
            let mut written = 0_u64;
            let copied = async {
                while let Some(chunk) = tokio::select! {
                    biased;
                    () = cancellation.cancelled() => return Err(Error::Cancelled),
                    chunk = stream.next() => chunk,
                } {
                    let chunk = chunk?;
                    let next = written
                        .checked_add(chunk.len() as u64)
                        .ok_or(Error::Corrupt {
                            stage: CorruptionStage::PackIndex,
                        })?;
                    if next > metadata.size {
                        return Err(Error::Corrupt {
                            stage: CorruptionStage::PackIndex,
                        });
                    }
                    if next > maximum_size {
                        return Err(Error::LimitExceeded {
                            limit,
                            actual: next,
                            maximum: maximum_size,
                        });
                    }
                    file.write_all(&chunk).await.map_err(|source| {
                        Error::Metadata(crab_metadata::error::MetadataError::Io { source })
                    })?;
                    written = next;
                }
                Ok(())
            }
            .await;
            // Sidecar streams have the same pending-write lifetime as pack bodies.
            let flushed = file.flush().await.map_err(|source| {
                Error::Metadata(crab_metadata::error::MetadataError::Io { source })
            });
            copied.and(flushed)?;
            check_cancelled(cancellation)?;
            observe_storage_read(storage_request, written);
            if written != metadata.size {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::PackIndex,
                });
            }
            Ok(())
        }
        .await;
        drop(origin_permit);
        if result.is_err() {
            let _ = tokio::fs::remove_file(destination).await;
        }
        result
    }
}

// Observe completed facade reads inside shared producers, never per-waiter
// budget replay. These bytes exclude hidden provider retries and protocol framing.
fn observe_storage_read(storage_request: &'static str, storage_bytes: u64) {
    tracing::debug!(
        target: "crab_remote_git::storage",
        storage_request,
        storage_bytes,
        "remote Git object-store read completed"
    );
}

pub(crate) async fn write_verified_pack_stream<W: tokio::io::AsyncWrite + Unpin>(
    file: &mut W,
    mut stream: crab_storage::store::StorageByteStream,
    expected_hash: &str,
    expected_size: u64,
    expected_objects: Option<u32>,
    cancellation: &CancellationToken,
    progress: Option<&(dyn Fn(u64) + Send + Sync)>,
) -> Result<VerifiedPackIdentity> {
    use tokio::io::AsyncWriteExt as _;

    let mut verifier = PackStreamVerifier::default();
    let mut written = 0_u64;
    let result = async {
        while let Some(chunk) = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(Error::Cancelled),
            chunk = stream.next() => chunk,
        } {
            let chunk = chunk?;
            written = written
                .checked_add(chunk.len() as u64)
                .ok_or(Error::Corrupt {
                    stage: CorruptionStage::PackEntry,
                })?;
            if written > expected_size {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::PackEntry,
                });
            }
            verifier.update(&chunk);
            file.write_all(&chunk).await.map_err(|source| {
                Error::Metadata(crab_metadata::error::MetadataError::Io { source })
            })?;
            if let Some(progress) = progress {
                progress(chunk.len() as u64);
            }
        }
        Ok(())
    }
    .await;
    // Tokio may acknowledge a write before its blocking filesystem work ends.
    // Drain on every exit before callers delete the private destination.
    let flushed = file
        .flush()
        .await
        .map_err(|source| Error::Metadata(crab_metadata::error::MetadataError::Io { source }));
    result.and(flushed)?;
    check_cancelled(cancellation)?;
    if written != expected_size {
        return Err(Error::Corrupt {
            stage: CorruptionStage::PackEntry,
        });
    }
    let identity = verifier.finish(expected_objects)?;
    if blake3::Hash::from_bytes(identity.content_hash)
        .to_hex()
        .as_str()
        != expected_hash
    {
        return Err(Error::Corrupt {
            stage: CorruptionStage::PackEntry,
        });
    }
    Ok(identity)
}

async fn read_lazy_sidecars_from_store(
    store: &Store,
    runtime: &Arc<RemoteGitRuntime>,
    path: &ObjectPath,
    lazy: LazyPackSidecars,
    admission: Arc<dyn crab_storage::ReadAdmission>,
    cancellation: &CancellationToken,
) -> Result<(Bytes, Bytes, Bytes)> {
    read_index_window_from_store(
        store,
        runtime,
        path,
        Some(lazy.source_size),
        lazy.window.clone(),
        admission,
        cancellation,
        move |bytes, cancel| {
            let index = verified_lazy_sidecar(&bytes, lazy.window.start, &lazy.index, cancel)?;
            let reverse =
                verified_lazy_sidecar(&bytes, lazy.window.start, &lazy.reverse_index, cancel)?;
            let kinds =
                verified_lazy_sidecar(&bytes, lazy.window.start, &lazy.kind_metadata, cancel)?;
            Ok((index, reverse, kinds))
        },
    )
    .await
}

async fn read_lazy_range_from_store(
    store: &Store,
    runtime: &Arc<RemoteGitRuntime>,
    path: &ObjectPath,
    source_size: u64,
    range: &RemoteGitSidecarRange,
    admission: Arc<dyn crab_storage::ReadAdmission>,
    cancellation: &CancellationToken,
) -> Result<Bytes> {
    let range = range.clone();
    let end = range
        .offset
        .checked_add(range.length)
        .ok_or(Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        })?;
    read_index_window_from_store(
        store,
        runtime,
        path,
        Some(source_size),
        range.offset..end,
        admission,
        cancellation,
        move |bytes, cancel| verified_lazy_sidecar(&bytes, range.offset, &range, cancel),
    )
    .await
}

async fn read_index_window_from_store<T: Send + 'static>(
    store: &Store,
    runtime: &Arc<RemoteGitRuntime>,
    path: &ObjectPath,
    source_size: Option<u64>,
    range: std::ops::Range<u64>,
    admission: Arc<dyn crab_storage::ReadAdmission>,
    cancellation: &CancellationToken,
    verify: impl Fn(Bytes, &CancellationToken) -> Result<T> + Send + Sync + 'static,
) -> Result<T> {
    let expected = range.end.checked_sub(range.start).ok_or(Error::Corrupt {
        stage: CorruptionStage::PackIndex,
    })?;
    // Either verification attempt may return slices that retain this admitted
    // window. The edge attempt releases its bytes before an origin retry.
    let buffer = Arc::new(
        runtime
            .reserve_bytes(usize_limit(expected, "resident read bytes")?)
            .await?,
    );
    let store = store.clone().with_read_admission(admission);
    let origin_permit = runtime.origin_permit(cancellation).await?;
    let verify = Arc::new(verify);
    let verify = |bytes: Bytes| {
        let verify = verify.clone();
        let token = cancellation.clone();
        let buffer = buffer.clone();
        async move {
            if bytes.len() as u64 != expected {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::PackIndex,
                });
            }
            let bytes = buffer.bind_shared(bytes)?;
            runtime
                .run_cpu(cancellation, move || {
                    check_cancelled(&token)?;
                    verify(bytes, &token)
                })
                .await
        }
    };
    let transfer = async {
        if let Some(source_size) = source_size {
            store
                .read_verified(path, source_size, Some(range), verify)
                .await
        } else {
            verify(store.range_get(path, range).await?).await
        }
    };
    let verified = tokio::select! {
        biased;
        () = cancellation.cancelled() => return Err(Error::Cancelled),
        result = transfer => result?,
    };
    drop(origin_permit);
    observe_storage_read("range_get", expected);
    Ok(verified)
}

fn verified_lazy_sidecar(
    window: &Bytes,
    window_start: u64,
    range: &RemoteGitSidecarRange,
    cancel: &CancellationToken,
) -> Result<Bytes> {
    let relative = range
        .offset
        .checked_sub(window_start)
        .ok_or(Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        })?;
    let end = relative.checked_add(range.length).ok_or(Error::Corrupt {
        stage: CorruptionStage::PackIndex,
    })?;
    let start = usize::try_from(relative).map_err(|_| Error::Corrupt {
        stage: CorruptionStage::PackIndex,
    })?;
    let end = usize::try_from(end).map_err(|_| Error::Corrupt {
        stage: CorruptionStage::PackIndex,
    })?;
    let bytes = window.get(start..end).ok_or(Error::Corrupt {
        stage: CorruptionStage::PackIndex,
    })?;
    let expected = blake3::Hash::from_hex(&range.blake3).map_err(|_| Error::Corrupt {
        stage: CorruptionStage::PackIndex,
    })?;
    let mut hash = blake3::Hasher::new();
    for chunk in bytes.chunks(PACK_FILE_BUFFER_BYTES) {
        check_cancelled(cancel)?;
        hash.update(chunk);
    }
    if hash.finalize() != expected {
        return Err(Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        });
    }
    // Each slice retains the complete admitted window until its last consumer
    // exits; copying would add an unowned allocation during batch parsing.
    Ok(window.slice(start..end))
}

fn coalesce_ranges(
    entries: Vec<(gix_hash::ObjectId, GitObjectLocator)>,
) -> Result<Vec<CoalescedRange>> {
    let mut by_pack: HashMap<MerkleHash, Vec<(gix_hash::ObjectId, GitObjectLocator)>> =
        HashMap::new();
    for (oid, locator) in entries {
        locator
            .location
            .pack_offset
            .checked_add(locator.location.entry_len)
            .ok_or(Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            })?;
        by_pack
            .entry(locator.pack_id)
            .or_default()
            .push((oid, locator));
    }

    let mut ranges = Vec::new();
    for mut entries in by_pack.into_values() {
        entries.sort_unstable_by_key(|(_, locator)| locator.location.pack_offset);
        let mut current: Option<CoalescedRange> = None;
        for (oid, locator) in entries {
            let start = locator.location.pack_offset;
            let end = start
                .checked_add(locator.location.entry_len)
                .ok_or(Error::Corrupt {
                    stage: CorruptionStage::PackEntry,
                })?;
            let can_extend = current.as_ref().is_some_and(|range| {
                matches!(&range.source, CoalescedRangeSource::Pack(pack_id) if *pack_id == locator.pack_id)
                    && start <= range.end.saturating_add(MAX_COALESCED_GAP_BYTES)
                    && end.saturating_sub(range.start) <= MAX_COALESCED_RANGE_BYTES
            });
            if can_extend {
                let range = current.as_mut().ok_or(Error::InternalInvariant {
                    invariant: "coalesced range disappeared while extending",
                })?;
                range.extra_bytes = range
                    .extra_bytes
                    .saturating_add(start.saturating_sub(range.end));
                range.end = range.end.max(end);
                range.entries.push(CoalescedRangeEntry {
                    oid,
                    locator,
                    source_start: start,
                });
                continue;
            }
            if let Some(range) = current.take() {
                ranges.push(range);
            }
            current = Some(CoalescedRange {
                source: CoalescedRangeSource::Pack(locator.pack_id),
                start,
                end,
                extra_bytes: 0,
                entries: vec![CoalescedRangeEntry {
                    oid,
                    locator,
                    source_start: start,
                }],
            });
        }
        if let Some(range) = current {
            ranges.push(range);
        }
    }
    Ok(ranges)
}

impl RemoteGitReader {
    fn coalesce_reader_ranges(
        &self,
        entries: Vec<(gix_hash::ObjectId, GitObjectLocator)>,
    ) -> Result<Vec<CoalescedRange>> {
        let mut source_entries: HashMap<ObjectPath, Vec<CoalescedRangeEntry>> = HashMap::new();
        let mut local_entries = Vec::new();
        for (oid, locator) in entries {
            let Some(source) = self.pack_source(&locator.pack_id) else {
                local_entries.push((oid, locator));
                continue;
            };
            if source.pack.is_some() {
                local_entries.push((oid, locator));
                continue;
            }
            let path = source.path.clone().ok_or(Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            })?;
            let source_start = source
                .object_offset
                .checked_add(locator.location.pack_offset)
                .ok_or(Error::Corrupt {
                    stage: CorruptionStage::PackEntry,
                })?;
            let source_end =
                source_start
                    .checked_add(locator.location.entry_len)
                    .ok_or(Error::Corrupt {
                        stage: CorruptionStage::PackEntry,
                    })?;
            let pack_end =
                source
                    .object_offset
                    .checked_add(source.pack_size)
                    .ok_or(Error::Corrupt {
                        stage: CorruptionStage::PackEntry,
                    })?;
            if source_end > pack_end {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::PackEntry,
                });
            }
            source_entries
                .entry(path)
                .or_default()
                .push(CoalescedRangeEntry {
                    oid,
                    locator,
                    source_start,
                });
        }

        let mut ranges = coalesce_ranges(local_entries)?;
        for (path, mut entries) in source_entries {
            entries.sort_unstable_by_key(|entry| entry.source_start);
            let mut current: Option<CoalescedRange> = None;
            for entry in entries {
                let start = entry.source_start;
                let end =
                    start
                        .checked_add(entry.locator.location.entry_len)
                        .ok_or(Error::Corrupt {
                            stage: CorruptionStage::PackEntry,
                        })?;
                let can_extend = current.as_ref().is_some_and(|range| {
                    let extra_bytes = range
                        .extra_bytes
                        .saturating_add(start.saturating_sub(range.end));
                    start <= range.end.saturating_add(MAX_COALESCED_SOURCE_GAP_BYTES)
                        && end.saturating_sub(range.start) <= MAX_COALESCED_SOURCE_RANGE_BYTES
                        && extra_bytes <= MAX_COALESCED_SOURCE_EXTRA_BYTES
                });
                if can_extend {
                    let range = current.as_mut().ok_or(Error::InternalInvariant {
                        invariant: "source coalesced range disappeared while extending",
                    })?;
                    range.extra_bytes = range
                        .extra_bytes
                        .saturating_add(start.saturating_sub(range.end));
                    range.end = range.end.max(end);
                    range.entries.push(entry);
                } else {
                    if let Some(range) = current.take() {
                        ranges.push(range);
                    }
                    current = Some(CoalescedRange {
                        source: CoalescedRangeSource::Object(path.clone()),
                        start,
                        end,
                        extra_bytes: 0,
                        entries: vec![entry],
                    });
                }
            }
            if let Some(range) = current {
                ranges.push(range);
            }
        }
        Ok(ranges)
    }
}

fn collect_missing_delta_bases(
    key: PackedEntryKey,
    depth: usize,
    entries: &HashMap<PackedEntryKey, RemoteGitPackedEntry>,
    cached: &HashMap<gix_hash::ObjectId, GitObject>,
    visited: &mut HashMap<PackedEntryKey, (usize, bool)>,
    missing: &mut Vec<(gix_hash::ObjectId, GitObjectLocator)>,
    max_delta_depth: usize,
) -> Result<bool> {
    if let Some((known, active)) = visited.get(&key) {
        if *active {
            return Ok(true);
        }
        if *known <= depth {
            return Ok(false);
        }
    }
    visited.insert(key, (depth, true));
    let result = (|| {
        let entry = entries.get(&key).ok_or(Error::InternalInvariant {
            invariant: "delta walk is missing a packed entry",
        })?;
        let Some(base_oid) = entry.base_oid else {
            return Ok(false);
        };
        if depth >= max_delta_depth {
            return Ok(true);
        }
        if cached.contains_key(&base_oid) {
            return Ok(false);
        }
        // The async prefetch phase resolves reached REF bases before the next walk.
        let Some(locator) = entry.base_locator else {
            return Ok(false);
        };
        let base_key = (locator.pack_id, locator.location.pack_offset);
        let Some(base_entry) = entries.get(&base_key) else {
            missing.push((base_oid, locator));
            return Ok(false);
        };
        if base_entry.oid != base_oid {
            return Err(Error::Corrupt {
                stage: CorruptionStage::Locator,
            });
        }
        collect_missing_delta_bases(
            base_key,
            depth.saturating_add(1),
            entries,
            cached,
            visited,
            missing,
            max_delta_depth,
        )
    })();
    if let Some(visit) = visited.get_mut(&key) {
        visit.1 = false;
    }
    result
}

struct PackedEntryResolver {
    entries: HashMap<PackedEntryKey, RemoteGitPackedEntry>,
    objects: HashMap<PackedEntryKey, GitObject>,
    // Verified OIDs can satisfy dependencies without bypassing validation
    // of a requested packed representation that happens to have the same OID.
    bases: HashMap<gix_hash::ObjectId, GitObject>,
    resolving: HashSet<PackedEntryKey>,
    max_object_bytes: u64,
    max_inflated_entry_bytes: u64,
    max_delta_depth: usize,
    resident: Arc<crate::resident::ResidentBudget>,
}

impl PackedEntryResolver {
    fn new(
        entries: HashMap<PackedEntryKey, RemoteGitPackedEntry>,
        max_object_bytes: u64,
        max_inflated_entry_bytes: u64,
        max_delta_depth: usize,
        resident: Arc<crate::resident::ResidentBudget>,
    ) -> Self {
        Self {
            entries,
            objects: HashMap::new(),
            bases: HashMap::new(),
            resolving: HashSet::new(),
            max_object_bytes,
            max_inflated_entry_bytes,
            max_delta_depth,
            resident,
        }
    }

    fn resolve_many(
        &mut self,
        requested: &[PackedEntryKey],
        max_inflated_bytes: u64,
        cancellation: &CancellationToken,
    ) -> (Result<Vec<GitObject>>, u64) {
        let mut inflated_bytes = 0u64;
        let result = requested
            .iter()
            .map(|key| {
                self.resolve(
                    *key,
                    0,
                    &mut inflated_bytes,
                    max_inflated_bytes,
                    cancellation,
                )
            })
            .collect();
        (result, inflated_bytes)
    }

    fn resolve(
        &mut self,
        key: PackedEntryKey,
        depth: usize,
        inflated_bytes: &mut u64,
        max_inflated_bytes: u64,
        cancellation: &CancellationToken,
    ) -> Result<GitObject> {
        check_cancelled(cancellation)?;
        if let Some(object) = self.objects.get(&key) {
            return Ok(object.clone());
        }
        if !self.resolving.insert(key) {
            return Err(Error::Corrupt {
                stage: CorruptionStage::Delta,
            });
        }
        let entry = self
            .entries
            .get(&key)
            .cloned()
            .ok_or(Error::InternalInvariant {
                invariant: "packed resolver is missing an entry",
            })?;
        let oid = entry.oid;
        charge_inflated_bytes(inflated_bytes, entry.decompressed_size, max_inflated_bytes)?;
        let packed = inflate_entry(
            oid,
            entry.pack_offset,
            entry.bytes,
            self.max_inflated_entry_bytes,
            self.max_object_bytes,
            cancellation,
            &self.resident,
        )?;
        let object = if let Some(kind) = packed.header.as_kind() {
            verify_object(oid, kind, &packed.inflated)?;
            GitObject {
                oid,
                kind,
                data: packed.inflated,
            }
        } else {
            if depth >= self.max_delta_depth {
                return Err(Error::LimitExceeded {
                    limit: "delta depth",
                    actual: depth.saturating_add(1) as u64,
                    maximum: self.max_delta_depth as u64,
                });
            }
            let base_oid = entry.base_oid.ok_or(Error::Corrupt {
                stage: CorruptionStage::Delta,
            })?;
            let base = match self.bases.get(&base_oid) {
                Some(base) => base.clone(),
                None => {
                    let locator = entry.base_locator.ok_or(Error::Corrupt {
                        stage: CorruptionStage::Delta,
                    })?;
                    self.resolve(
                        (locator.pack_id, locator.location.pack_offset),
                        depth.saturating_add(1),
                        inflated_bytes,
                        max_inflated_bytes,
                        cancellation,
                    )?
                }
            };
            let maximum = usize_limit(self.max_object_bytes, "decoded object bytes")?;
            let instructions = packed.inflated;
            let parsed = delta::parse(&instructions, maximum)
                .map_err(|error| map_delta_error(error, oid))?;
            charge_inflated_bytes(
                inflated_bytes,
                parsed.result_size as u64,
                max_inflated_bytes,
            )?;
            let reservation = self.resident.reserve(parsed.result_size)?;
            let data = delta::apply(&base.data, parsed, || cancellation.is_cancelled())
                .map_err(|error| map_delta_error(error, oid))?;
            verify_object(oid, base.kind, &data)?;
            GitObject {
                oid,
                kind: base.kind,
                data: reservation.bind(Bytes::from(data))?,
            }
        };
        self.resolving.remove(&key);
        self.objects.insert(key, object.clone());
        Ok(object)
    }
}

fn charge_inflated_bytes(current: &mut u64, additional: u64, maximum: u64) -> Result<()> {
    let actual = current
        .checked_add(additional)
        .ok_or(Error::LimitExceeded {
            limit: "inflated bytes",
            actual: u64::MAX,
            maximum,
        })?;
    if actual > maximum {
        return Err(Error::LimitExceeded {
            limit: "inflated bytes",
            actual,
            maximum,
        });
    }
    *current = actual;
    Ok(())
}

fn order_completed_objects(
    requested: &[gix_hash::ObjectId],
    completed: &HashMap<gix_hash::ObjectId, GitObject>,
) -> Result<Vec<GitObject>> {
    let mut ordered = Vec::new();
    ordered
        .try_reserve_exact(requested.len())
        .map_err(|source| Error::Allocation {
            requested: requested
                .len()
                .saturating_mul(std::mem::size_of::<GitObject>()),
            source,
        })?;
    for oid in requested {
        ordered.push(
            completed
                .get(oid)
                .cloned()
                .ok_or(Error::InternalInvariant {
                    invariant: "completed object is absent from batch result",
                })?,
        );
    }
    Ok(ordered)
}

pub(crate) struct PackedEntry {
    pub(crate) header: Header,
    pub(crate) inflated: Bytes,
}

struct MetadataDelta {
    base_size: u64,
    result_size: u64,
}

#[derive(Debug, Clone, Copy)]
enum EntryDescriptor {
    Base {
        kind: gix_object::Kind,
        size: u64,
    },
    Delta {
        header: Header,
        base_size: u64,
        result_size: u64,
    },
}

pub(crate) struct PackIndex {
    pub(crate) _reservation: Option<crate::ReadReservation>,
    pub(crate) object_ids: Vec<gix_hash::ObjectId>,
    pub(crate) pack_offsets: Vec<u64>,
    pub(crate) crc32: Vec<u32>,
    pub(crate) offset_order: Vec<u32>,
    pub(crate) pack_data_end: u64,
    pub(crate) pack_checksum: [u8; 20],
    /// Cross-pack delta bases keyed by object ID, sorted and unique. A sorted
    /// table has an exact resident size, unlike a hash map's load factor.
    pub(crate) external_delta_bases: Vec<(gix_hash::ObjectId, gix_hash::ObjectId)>,
    pub(crate) source_bytes: u64,
}

impl PackIndex {
    fn external_delta_base(&self, oid: &gix_hash::ObjectId) -> Option<gix_hash::ObjectId> {
        let position = self
            .external_delta_bases
            .binary_search_by_key(oid, |(object, _)| *object)
            .ok()?;
        self.external_delta_bases
            .get(position)
            .map(|(_, base)| *base)
    }

    fn location_at(&self, position: usize) -> Result<GitObjectLocation> {
        let pack_offset = *self.pack_offsets.get(position).ok_or(Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        })?;
        let sorted_position = self
            .offset_order
            .binary_search_by_key(&pack_offset, |entry_position| {
                self.pack_offsets
                    .get(*entry_position as usize)
                    .copied()
                    .unwrap_or(u64::MAX)
            })
            .map_err(|_| Error::Corrupt {
                stage: CorruptionStage::PackIndex,
            })?;
        let next_offset = self
            .offset_order
            .get(sorted_position.saturating_add(1))
            .and_then(|entry_position| self.pack_offsets.get(*entry_position as usize))
            .copied()
            .unwrap_or(self.pack_data_end);
        let entry_len = next_offset.checked_sub(pack_offset).ok_or(Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        })?;
        let crc32 = *self.crc32.get(position).ok_or(Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        })?;
        Ok(GitObjectLocation {
            pack_offset,
            entry_len,
            crc32,
        })
    }

    fn position_at_offset(&self, pack_offset: u64) -> Option<usize> {
        let sorted_position = self
            .offset_order
            .binary_search_by_key(&pack_offset, |entry_position| {
                self.pack_offsets
                    .get(*entry_position as usize)
                    .copied()
                    .unwrap_or(u64::MAX)
            })
            .ok()?;
        let position = *self.offset_order.get(sorted_position)? as usize;
        Some(position)
    }

    pub(crate) fn resident_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(
                self.object_ids
                    .capacity()
                    .saturating_mul(std::mem::size_of::<gix_hash::ObjectId>()),
            )
            .saturating_add(
                self.pack_offsets
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u64>()),
            )
            .saturating_add(
                self.crc32
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(
                self.offset_order
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(
                self.external_delta_bases
                    .capacity()
                    .saturating_mul(
                        std::mem::size_of::<(gix_hash::ObjectId, gix_hash::ObjectId)>(),
                    ),
            )
    }
}

fn inflate_entry(
    oid: gix_hash::ObjectId,
    pack_offset: u64,
    bytes: Bytes,
    max_inflated: u64,
    max_object: u64,
    cancellation: &CancellationToken,
    resident: &Arc<crate::resident::ResidentBudget>,
) -> Result<PackedEntry> {
    check_cancelled(cancellation)?;
    let entry = gix_pack::data::Entry::from_bytes(&bytes, pack_offset, 20)
        .map_err(|source| Error::PackEntry { oid, source })?;
    let (limit, maximum) = if entry.header.as_kind().is_some() {
        ("decoded object bytes", max_inflated.min(max_object))
    } else {
        ("inflated pack entry bytes", max_inflated)
    };
    check_limit(limit, entry.decompressed_size, maximum)?;
    let size = usize_limit(entry.decompressed_size, "inflated pack entry bytes")?;
    let header_size =
        usize::try_from(entry.data_offset.saturating_sub(pack_offset)).map_err(|_| {
            Error::InvalidInflatedEntry {
                oid,
                reason: InflatedEntryError::HeaderNotAddressable,
            }
        })?;
    let compressed = bytes
        .get(header_size..)
        .ok_or(Error::InvalidInflatedEntry {
            oid,
            reason: InflatedEntryError::HeaderExceedsRange,
        })?;
    let allocation = size.max(1);
    let reservation = resident.reserve(allocation)?;
    let mut inflated = Vec::new();
    inflated
        .try_reserve_exact(allocation)
        .map_err(|source| Error::Allocation {
            requested: allocation,
            source,
        })?;
    inflated.resize(allocation, 0);
    let mut inflater = gix_features::zlib::Inflate::default();
    let (status, consumed_in, consumed_out) = inflater
        .once(compressed, &mut inflated)
        .map_err(|source| Error::Inflate { oid, source })?;
    check_cancelled(cancellation)?;
    if status != gix_features::zlib::Status::StreamEnd {
        return Err(Error::InvalidInflatedEntry {
            oid,
            reason: InflatedEntryError::StreamDidNotTerminate,
        });
    }
    if consumed_in != compressed.len() {
        return Err(Error::InvalidInflatedEntry {
            oid,
            reason: InflatedEntryError::TrailingBytes,
        });
    }
    if consumed_out != size {
        return Err(Error::InvalidInflatedEntry {
            oid,
            reason: InflatedEntryError::SizeMismatch,
        });
    }
    inflated.truncate(size);
    Ok(PackedEntry {
        header: entry.header,
        inflated: reservation.bind(Bytes::from(inflated))?,
    })
}

fn packed_entry_allocation_bytes(
    oid: gix_hash::ObjectId,
    pack_offset: u64,
    bytes: &[u8],
    max_inflated: u64,
    max_object: u64,
) -> Result<u64> {
    let entry = gix_pack::data::Entry::from_bytes(bytes, pack_offset, 20)
        .map_err(|source| Error::PackEntry { oid, source })?;
    let (limit, maximum) = if entry.header.as_kind().is_some() {
        ("decoded object bytes", max_inflated.min(max_object))
    } else {
        ("inflated pack entry bytes", max_inflated)
    };
    check_limit(limit, entry.decompressed_size, maximum)?;
    Ok(entry.decompressed_size)
}

/// Resident bytes needed to materialize one packed entry: the object and, for
/// a delta, its immediate base.
///
/// Inflates only the delta size header. Materialization still verifies the
/// complete instructions, delta chain and object hash.
pub(crate) fn materialized_bytes(
    entry: &RemoteGitPackedEntry,
    inflate: &mut gix_features::zlib::Inflate,
) -> Result<u64> {
    if entry.header.as_kind().is_some() {
        return Ok(entry.decompressed_size);
    }
    let compressed = entry
        .bytes
        .get(entry.header_size..)
        .ok_or(Error::InvalidInflatedEntry {
            oid: entry.oid,
            reason: InflatedEntryError::HeaderExceedsRange,
        })?;
    // Two size varints occupy at most twenty instruction bytes.
    let mut header = [0_u8; 20];
    inflate.reset();
    let (_, _, produced) =
        inflate
            .once(compressed, &mut header)
            .map_err(|source| Error::Inflate {
                oid: entry.oid,
                source,
            })?;
    let delta = delta::parse(&header[..produced], usize::MAX)
        .map_err(|error| map_delta_error(error, entry.oid))?;
    Ok((delta.base_size as u64).saturating_add(delta.result_size as u64))
}

fn inspect_entry(
    oid: gix_hash::ObjectId,
    pack_offset: u64,
    bytes: Bytes,
    max_inflated: u64,
    cancellation: &CancellationToken,
    resident: &Arc<crate::resident::ResidentBudget>,
) -> Result<EntryDescriptor> {
    check_cancelled(cancellation)?;
    let entry = gix_pack::data::Entry::from_bytes(&bytes, pack_offset, 20)
        .map_err(|source| Error::PackEntry { oid, source })?;
    if let Some(kind) = entry.header.as_kind() {
        return Ok(EntryDescriptor::Base {
            kind,
            size: entry.decompressed_size,
        });
    }
    let packed = inflate_entry(
        oid,
        pack_offset,
        bytes,
        max_inflated,
        u64::MAX,
        cancellation,
        resident,
    )?;
    check_cancelled(cancellation)?;
    let delta =
        delta::parse(&packed.inflated, usize::MAX).map_err(|error| map_delta_error(error, oid))?;
    delta::validate(&delta, || cancellation.is_cancelled())
        .map_err(|error| map_delta_error(error, oid))?;
    let base_size = delta.base_size as u64;
    let result_size = delta.result_size as u64;
    Ok(EntryDescriptor::Delta {
        header: packed.header,
        base_size,
        result_size,
    })
}

/// Resident bytes needed to parse one pack index.
///
/// Covers the four retained arrays and the external-base table at their exact
/// sizes, plus the decoded sidecar records held while that table is built.
/// Source index and sidecar bytes carry their own reservations.
fn pack_index_allocation(
    inventory: GitPackInventoryEntry,
    kind_metadata: Option<&Bytes>,
) -> Result<usize> {
    use std::mem::size_of;
    let external_bases = kind_metadata.map_or(0, |bytes| {
        crab_git::max_pack_kind_metadata_external_bases(bytes.len() as u64, inventory.object_count)
    });
    let per_object = size_of::<gix_hash::ObjectId>() + size_of::<u64>() + 2 * size_of::<u32>();
    let per_external_base = size_of::<(gix_hash::ObjectId, gix_hash::ObjectId)>()
        + size_of::<(u64, gix_hash::ObjectId)>();
    let bytes = inventory
        .object_count
        .checked_mul(per_object as u64)
        .and_then(|bytes| bytes.checked_add(external_bases.checked_mul(per_external_base as u64)?))
        .and_then(|bytes| bytes.checked_add(size_of::<PackIndex>() as u64))
        .ok_or(Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        })?;
    usize_limit(bytes, "resident read bytes")
}

fn parse_pack_index(
    pack_id: MerkleHash,
    inventory: GitPackInventoryEntry,
    bytes: Bytes,
    kind_metadata: Option<Bytes>,
    cancellation: &CancellationToken,
    mut reservation: crate::ReadReservation,
) -> Result<PackIndex> {
    check_cancelled(cancellation)?;
    let source_bytes = bytes.len() as u64;
    if bytes.len() < 20 {
        return Err(Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        });
    }
    let checksum_start = bytes.len() - 20;
    let mut hasher = Sha1::new();
    for chunk in bytes[..checksum_start].chunks(1024 * 1024) {
        check_cancelled(cancellation)?;
        hasher.update(chunk);
    }
    let actual = hasher.finalize();
    if actual.as_slice() != &bytes[checksum_start..] {
        return Err(Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        });
    }
    let index = gix_pack::index::File::from_data(
        bytes,
        PathBuf::from(format!("pack-{pack_id}.idx")),
        gix_hash::Kind::Sha1,
    )
    .map_err(|source| Error::PackIndex { pack_id, source })?;
    check_cancelled(cancellation)?;
    if index.version() != gix_pack::index::Version::V2 {
        return Err(Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        });
    }
    if u64::from(index.num_objects()) != inventory.object_count {
        return Err(Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        });
    }
    let pack_checksum =
        index
            .pack_checksum()
            .as_bytes()
            .try_into()
            .map_err(|_| Error::Corrupt {
                stage: CorruptionStage::PackIndex,
            })?;
    let pack_data_end = inventory.pack_size.checked_sub(20).ok_or(Error::Corrupt {
        stage: CorruptionStage::Inventory,
    })?;
    let capacity = index.num_objects() as usize;
    let mut object_ids = Vec::new();
    object_ids
        .try_reserve_exact(capacity)
        .map_err(|source| Error::Allocation {
            requested: capacity.saturating_mul(std::mem::size_of::<gix_hash::ObjectId>()),
            source,
        })?;
    let mut pack_offsets = Vec::new();
    pack_offsets
        .try_reserve_exact(capacity)
        .map_err(|source| Error::Allocation {
            requested: capacity.saturating_mul(std::mem::size_of::<u64>()),
            source,
        })?;
    let mut crc32 = Vec::new();
    crc32
        .try_reserve_exact(capacity)
        .map_err(|source| Error::Allocation {
            requested: capacity.saturating_mul(std::mem::size_of::<u32>()),
            source,
        })?;
    let mut previous = None;
    for (position, entry) in index.iter().enumerate() {
        if position % 4_096 == 0 {
            check_cancelled(cancellation)?;
        }
        if entry.pack_offset < 12 || entry.pack_offset >= pack_data_end {
            return Err(Error::Corrupt {
                stage: CorruptionStage::PackIndex,
            });
        }
        if previous.is_some_and(|previous| previous >= entry.oid) {
            return Err(Error::Corrupt {
                stage: CorruptionStage::PackIndex,
            });
        }
        previous = Some(entry.oid);
        object_ids.push(entry.oid);
        pack_offsets.push(entry.pack_offset);
        crc32.push(entry.crc32.ok_or(Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        })?);
    }
    // Release the source index before the remaining parse allocations.
    drop(index);
    let mut offset_order = Vec::new();
    offset_order
        .try_reserve_exact(capacity)
        .map_err(|source| Error::Allocation {
            requested: capacity.saturating_mul(std::mem::size_of::<u32>()),
            source,
        })?;
    for position in 0..capacity {
        offset_order.push(u32::try_from(position).map_err(|_| Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        })?);
    }
    offset_order.sort_unstable_by_key(|position| {
        pack_offsets
            .get(*position as usize)
            .copied()
            .unwrap_or(u64::MAX)
    });
    for window in offset_order.windows(2) {
        let current = pack_offsets
            .get(window[0] as usize)
            .copied()
            .ok_or(Error::Corrupt {
                stage: CorruptionStage::PackIndex,
            })?;
        let next = pack_offsets
            .get(window[1] as usize)
            .copied()
            .ok_or(Error::Corrupt {
                stage: CorruptionStage::PackIndex,
            })?;
        if next <= current {
            return Err(Error::Corrupt {
                stage: CorruptionStage::PackIndex,
            });
        }
    }
    let mut external_delta_bases = Vec::new();
    if let Some(kind_metadata) = kind_metadata {
        let bases = crab_git::decode_pack_kind_metadata_external_bases(
            &kind_metadata,
            gix_hash::ObjectId::from(pack_checksum),
            inventory.object_count,
        )
        .map_err(|_| Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        })?;
        drop(kind_metadata);
        external_delta_bases
            .try_reserve_exact(bases.len())
            .map_err(|source| Error::Allocation {
                requested: bases
                    .len()
                    .saturating_mul(
                        std::mem::size_of::<(gix_hash::ObjectId, gix_hash::ObjectId)>(),
                    ),
                source,
            })?;
        for (pack_position, base) in bases {
            let index_position = usize::try_from(pack_position)
                .ok()
                .and_then(|position| offset_order.get(position))
                .ok_or(Error::Corrupt {
                    stage: CorruptionStage::PackIndex,
                })?;
            let oid = *object_ids
                .get(*index_position as usize)
                .ok_or(Error::Corrupt {
                    stage: CorruptionStage::PackIndex,
                })?;
            external_delta_bases.push((oid, base));
        }
        // Unique pack positions name distinct objects, so keys stay unique.
        external_delta_bases.sort_unstable_by_key(|(oid, _)| *oid);
    }
    let mut index = PackIndex {
        _reservation: None,
        object_ids,
        pack_offsets,
        crc32,
        offset_order,
        pack_data_end,
        pack_checksum,
        external_delta_bases,
        source_bytes,
    };
    // Decoded sidecar records are gone. A cached index must hold exactly the
    // bytes its cache entry charges, or idle entries starve the envelope.
    reservation.shrink_to(index.resident_bytes());
    index._reservation = Some(reservation);
    Ok(index)
}

fn push_metadata_delta(
    deltas: &mut Vec<MetadataDelta>,
    base_size: u64,
    result_size: u64,
    limits: ReaderLimits,
) -> Result<()> {
    let depth = deltas.len().saturating_add(1);
    if depth > limits.max_delta_depth {
        return Err(Error::LimitExceeded {
            limit: "delta depth",
            actual: depth as u64,
            maximum: limits.max_delta_depth as u64,
        });
    }
    deltas.push(MetadataDelta {
        base_size,
        result_size,
    });
    Ok(())
}

fn verify_object(oid: gix_hash::ObjectId, kind: gix_object::Kind, data: &[u8]) -> Result<()> {
    gix_object::Data::new(data, kind, gix_hash::Kind::Sha1)
        .verify_checksum(&oid)
        .map_err(|source| Error::ObjectIdMismatch { oid, source })?;
    Ok(())
}

fn map_delta_error(error: delta::DeltaError, oid: gix_hash::ObjectId) -> Error {
    match error {
        delta::DeltaError::Invalid(reason) => Error::InvalidDelta { oid, reason },
        delta::DeltaError::ResultTooLarge { actual, maximum } => Error::LimitExceeded {
            limit: "decoded object bytes",
            actual: actual as u64,
            maximum: maximum as u64,
        },
        delta::DeltaError::Allocation { requested, source } => {
            Error::Allocation { requested, source }
        }
        delta::DeltaError::Io(source) => Error::Storage(crab_storage::StorageError::Io { source }),
        delta::DeltaError::Cancelled => Error::Cancelled,
    }
}

fn check_cancelled(cancellation: &CancellationToken) -> Result<()> {
    if cancellation.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn check_limit(limit: &'static str, actual: u64, maximum: u64) -> Result<()> {
    if actual > maximum {
        Err(Error::LimitExceeded {
            limit,
            actual,
            maximum,
        })
    } else {
        Ok(())
    }
}

fn usize_limit(value: u64, limit: &'static str) -> Result<usize> {
    usize::try_from(value).map_err(|_| Error::LimitExceeded {
        limit,
        actual: value,
        maximum: usize::MAX as u64,
    })
}

#[cfg(test)]
#[path = "reader/object_index_tests.rs"]
mod object_index_tests;

#[cfg(test)]
#[path = "reader/duplicate_representation_tests.rs"]
pub(crate) mod duplicate_representation_tests;

#[cfg(test)]
#[path = "reader/pack_index_memory_tests.rs"]
mod pack_index_memory_tests;

#[cfg(test)]
mod tests {
    use crab_metadata::git_object_locator::{
        GitLocatorCoverage, GitObjectLocatorEntry, GitObjectLocatorWriter, GitPackLocatorRecord,
    };
    use object_store::memory::InMemory;

    use super::*;

    #[test]
    fn delta_io_mapping_preserves_the_original_source() {
        let source = std::io::Error::new(std::io::ErrorKind::PermissionDenied, std::fmt::Error);
        let error = map_delta_error(
            delta::DeltaError::Io(source),
            gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1),
        );
        assert!(
            matches!(error, Error::Storage(crab_storage::StorageError::Io { source })
            if source.kind() == std::io::ErrorKind::PermissionDenied
                && source.get_ref().is_some_and(|source| source.is::<std::fmt::Error>()))
        );
    }

    #[test]
    fn rejects_reconstructed_bytes_with_wrong_object_id() {
        let error = verify_object(
            gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1),
            gix_object::Kind::Blob,
            b"not empty",
        )
        .expect_err("object ID mismatch must fail");
        assert!(matches!(error, Error::ObjectIdMismatch { .. }));
    }

    async fn stored_pack_reader(
        runtime: Arc<RemoteGitRuntime>,
        namespace: &str,
    ) -> (RemoteGitReader, MerkleHash, Bytes) {
        let bytes = Bytes::from(b"0123456789abcdef".repeat(8192));
        let pack_id = MerkleHash::from_hex(blake3::hash(&bytes).to_hex().as_str()).unwrap();
        let store = Store::new(Arc::new(InMemory::new()));
        store
            .put(&repo_pack_path("repository", &pack_id), bytes.clone())
            .await
            .unwrap();
        let reader = RemoteGitReader::from_pinned(
            store,
            "repository",
            [GitPackInventoryEntry {
                pack_id,
                object_count: 1,
                pack_size: bytes.len() as u64,
            }],
            ReaderLimits::default(),
            runtime,
            RepositoryIdentity::new("provider", namespace, 1).unwrap(),
            1,
        )
        .unwrap();
        (reader, pack_id, bytes)
    }

    #[tokio::test]
    async fn adjacent_pack_reads_reuse_bounded_source_bytes() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let (reader, pack_id, bytes) = stored_pack_reader(runtime.clone(), "repository").await;
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
        let cancellation = CancellationToken::new();
        let first = reader
            .read_pack_range(&pack_id, 12, 20, &budget, &cancellation, true)
            .await
            .unwrap();
        let second = reader
            .read_pack_range(&pack_id, 28, 36, &budget, &cancellation, true)
            .await
            .unwrap();
        runtime.shutdown().await;
        assert_eq!(
            (
                first,
                second,
                budget
                    .usage()
                    .await
                    .amount(BudgetDimension::StorageRequests)
            ),
            (bytes.slice(12..20), bytes.slice(28..36), 1)
        );
    }

    #[tokio::test]
    async fn exact_pack_reads_retain_only_their_complete_windows() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let (reader, pack_id, bytes) = stored_pack_reader(runtime.clone(), "repository").await;
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
        let cancellation = CancellationToken::new();
        reader
            .read_pack_range(&pack_id, 100, 8300, &budget, &cancellation, false)
            .await
            .unwrap();
        let mut reads = Vec::new();
        for start in [5000, 50] {
            reads.push(
                reader
                    .read_pack_range(&pack_id, start, start + 8, &budget, &cancellation, true)
                    .await
                    .unwrap(),
            );
        }
        let usage = budget.usage().await;
        runtime.shutdown().await;
        assert_eq!(
            (reads, usage.amount(BudgetDimension::StorageRequests)),
            (vec![bytes.slice(5000..5008), bytes.slice(50..58)], 2)
        );
    }

    #[tokio::test]
    async fn pack_reads_across_windows_are_served_from_joined_windows() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let (reader, pack_id, bytes) = stored_pack_reader(runtime.clone(), "repository").await;
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
        let cancellation = CancellationToken::new();
        reader
            .read_pack_range(&pack_id, 4090, 4110, &budget, &cancellation, true)
            .await
            .unwrap();
        let joined = reader
            .read_pack_range(&pack_id, 100, 8100, &budget, &cancellation, true)
            .await
            .unwrap();
        let usage = budget.usage().await;
        runtime.shutdown().await;
        assert_eq!(
            (
                joined,
                usage.amount(BudgetDimension::StorageRequests),
                usage.amount(BudgetDimension::FetchedBytes)
            ),
            (bytes.slice(100..8100), 1, 8192 + 8000)
        );
    }

    #[tokio::test]
    async fn only_reads_within_the_retention_bound_keep_windows() {
        // A 256-KiB object cache leaves 32 KiB of windows and an 8-KiB bound.
        for (end, requests) in [(8 * 1024, 1), (12 * 1024, 2)] {
            let options = crate::RuntimeOptions {
                max_object_cache_bytes: 256 * 1024,
                ..Default::default()
            };
            let runtime =
                Arc::new(RemoteGitRuntime::new(options, Arc::new(crate::NoopMetrics)).unwrap());
            let (reader, pack_id, _) = stored_pack_reader(runtime.clone(), "repository").await;
            let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
            let cancellation = CancellationToken::new();
            reader
                .read_pack_range(&pack_id, 0, end, &budget, &cancellation, false)
                .await
                .unwrap();
            reader
                .read_pack_range(&pack_id, 100, 108, &budget, &cancellation, true)
                .await
                .unwrap();
            let usage = budget.usage().await;
            runtime.shutdown().await;
            assert_eq!(
                usage.amount(BudgetDimension::StorageRequests),
                requests,
                "{end}-byte read"
            );
        }
    }

    #[tokio::test]
    async fn embedded_coalesced_reads_reuse_pack_windows() {
        let pack_id = MerkleHash::from_hex(&"11".repeat(32)).unwrap();
        let reader = reader_with_embedded_pack_sources(&[(pack_id, 1, 100, 64)]);
        let source = reader.pack_source(&pack_id).unwrap();
        let path = source.path.clone().unwrap();
        reader
            .store
            .put(&path, Bytes::from(vec![7; 300]))
            .await
            .unwrap();
        let budget =
            OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
        for offset in [12, 28] {
            let range = CoalescedRange {
                source: CoalescedRangeSource::Object(path.clone()),
                start: 100 + offset,
                end: 108 + offset,
                extra_bytes: 0,
                entries: vec![CoalescedRangeEntry {
                    oid: gix_hash::ObjectId::from([4; 20]),
                    locator: GitObjectLocator {
                        ordinal: 0,
                        pack_id,
                        location: GitObjectLocation {
                            pack_offset: offset,
                            entry_len: 8,
                            crc32: 0,
                        },
                        metadata: Default::default(),
                    },
                    source_start: 100 + offset,
                }],
            };
            let bytes = reader
                .read_coalesced_range(&range, &budget, &CancellationToken::new())
                .await
                .unwrap();
            assert_eq!(bytes, Bytes::from(vec![7; 8]));
        }
        reader.runtime.shutdown().await;
        assert_eq!(
            budget
                .usage()
                .await
                .amount(BudgetDimension::StorageRequests),
            1
        );
    }

    #[tokio::test]
    async fn coalesced_batches_keep_exact_miss_ranges() {
        for embedded in [false, true] {
            let pack_id = MerkleHash::from_hex(&"11".repeat(32)).unwrap();
            let reader = reader_with_embedded_pack_sources(&[(pack_id, 2, 100, 64)]);
            let path = reader.pack_source(&pack_id).unwrap().path.clone().unwrap();
            reader
                .store
                .put(&path, Bytes::from(vec![7; 300]))
                .await
                .unwrap();
            let source_offset = if embedded { 100 } else { 0 };
            let range = CoalescedRange {
                source: if embedded {
                    CoalescedRangeSource::Object(path)
                } else {
                    CoalescedRangeSource::Pack(pack_id)
                },
                start: source_offset + 12,
                end: source_offset + 36,
                extra_bytes: 8,
                entries: [12, 28]
                    .into_iter()
                    .map(|offset| CoalescedRangeEntry {
                        oid: gix_hash::ObjectId::from([offset as u8; 20]),
                        locator: GitObjectLocator {
                            ordinal: 0,
                            pack_id,
                            location: GitObjectLocation {
                                pack_offset: offset,
                                entry_len: 8,
                                crc32: 0,
                            },
                            metadata: Default::default(),
                        },
                        source_start: source_offset + offset,
                    })
                    .collect(),
            };
            let budget =
                OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
            reader
                .read_coalesced_range(&range, &budget, &CancellationToken::new())
                .await
                .unwrap();
            reader.runtime.shutdown().await;
            assert_eq!(
                budget.usage().await.amount(BudgetDimension::FetchedBytes),
                24
            );
        }
    }

    #[tokio::test]
    async fn pack_read_ahead_preserves_tight_and_disabled_cache_admission() {
        for (options, maximum) in [
            (crate::RuntimeOptions::default(), 16),
            (
                crate::RuntimeOptions {
                    max_object_cache_entries: 0,
                    max_object_cache_bytes: 0,
                    ..Default::default()
                },
                u64::MAX,
            ),
        ] {
            let runtime =
                Arc::new(RemoteGitRuntime::new(options, Arc::new(crate::NoopMetrics)).unwrap());
            let (reader, pack_id, _) = stored_pack_reader(runtime.clone(), "repository").await;
            let budget = OperationBudget::new(
                crate::OperationLimits {
                    max_fetched_bytes: maximum,
                    ..Default::default()
                },
                runtime.clone(),
            );
            for start in [12, 28] {
                reader
                    .read_pack_range(
                        &pack_id,
                        start,
                        start + 8,
                        &budget,
                        &CancellationToken::new(),
                        true,
                    )
                    .await
                    .unwrap();
            }
            let usage = budget.usage().await;
            runtime.shutdown().await;
            assert_eq!(
                (
                    usage.amount(BudgetDimension::StorageRequests),
                    usage.amount(BudgetDimension::FetchedBytes)
                ),
                (2, 16)
            );
        }
    }

    #[tokio::test]
    async fn pack_window_hits_preserve_late_limits_and_cancellation() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let (reader, pack_id, _) = stored_pack_reader(runtime.clone(), "repository").await;
        let warm = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
        reader
            .read_pack_range(&pack_id, 12, 20, &warm, &CancellationToken::new(), true)
            .await
            .unwrap();
        let budget = OperationBudget::new(
            crate::OperationLimits {
                max_fetched_bytes: 8,
                ..Default::default()
            },
            runtime.clone(),
        );
        reader
            .read_pack_range(&pack_id, 12, 20, &budget, &CancellationToken::new(), true)
            .await
            .unwrap();
        let exhausted = reader
            .read_pack_range(&pack_id, 28, 36, &budget, &CancellationToken::new(), true)
            .await;
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let cancelled = reader
            .read_pack_range(&pack_id, 12, 20, &warm, &cancellation, true)
            .await;
        let usage = budget.usage().await;
        runtime.shutdown().await;
        assert_eq!(
            (
                matches!(
                    exhausted,
                    Err(Error::LimitExceeded {
                        limit: "fetched bytes",
                        ..
                    })
                ),
                matches!(cancelled, Err(Error::Cancelled)),
                usage.amount(BudgetDimension::StorageRequests),
                usage.amount(BudgetDimension::FetchedBytes)
            ),
            (true, true, 0, 8)
        );
    }

    #[tokio::test]
    async fn pack_window_does_not_cross_repository_identity() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let (first, pack_id, _) = stored_pack_reader(runtime.clone(), "first").await;
        let (second, _, _) = stored_pack_reader(runtime.clone(), "second").await;
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
        first
            .read_pack_range(&pack_id, 12, 20, &budget, &CancellationToken::new(), true)
            .await
            .unwrap();
        second
            .read_pack_range(&pack_id, 12, 20, &budget, &CancellationToken::new(), true)
            .await
            .unwrap();
        runtime.shutdown().await;
        assert_eq!(
            budget
                .usage()
                .await
                .amount(BudgetDimension::StorageRequests),
            2
        );
    }

    #[tokio::test]
    async fn pack_window_stays_inside_embedded_member() {
        let pack_id = MerkleHash::from_hex(&"11".repeat(32)).unwrap();
        let reader = reader_with_embedded_pack_sources(&[(pack_id, 1, 100, 64)]);
        let source = reader.pack_source(&pack_id).unwrap();
        let path = source.path.clone().unwrap();
        reader
            .store
            .put(&path, Bytes::from(vec![7; 300]))
            .await
            .unwrap();
        let budget =
            OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
        let bytes = reader
            .read_pack_range(&pack_id, 12, 20, &budget, &CancellationToken::new(), true)
            .await
            .unwrap();
        reader.runtime.shutdown().await;
        assert_eq!(
            (
                bytes,
                budget.usage().await.amount(BudgetDimension::FetchedBytes)
            ),
            (Bytes::from(vec![7; 8]), 64)
        );
    }

    #[tokio::test]
    async fn corrupt_pack_window_is_discarded_before_retry() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let (reader, pack_id, bytes) = stored_pack_reader(runtime.clone(), "repository").await;
        let corrupt = runtime
            .reserve_bytes(crate::runtime::PACK_WINDOW_BYTES as usize)
            .await
            .unwrap()
            .bind(Bytes::from(vec![
                0;
                crate::runtime::PACK_WINDOW_BYTES as usize
            ]))
            .unwrap();
        runtime
            .cache_pack_windows(&reader.identity, pack_id, bytes.len() as u64, 0, &corrupt)
            .await;
        let oid = gix_hash::ObjectId::from([4; 20]);
        let locator = GitObjectLocator {
            ordinal: 0,
            pack_id,
            location: GitObjectLocation {
                pack_offset: 12,
                entry_len: 8,
                crc32: gix_features::hash::crc32(&bytes[12..20]),
            },
            metadata: Default::default(),
        };
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
        let cancellation = CancellationToken::new();
        let rejected = reader
            .fetch_packed_entry(oid, locator, &budget, &cancellation)
            .await;
        let retried = reader
            .fetch_packed_entry(oid, locator, &budget, &cancellation)
            .await;
        runtime.shutdown().await;
        assert_eq!(
            (
                matches!(rejected, Err(Error::PackedEntryCrcMismatch { .. })),
                retried.unwrap()
            ),
            (true, bytes.slice(12..20))
        );
    }

    #[tokio::test]
    async fn missing_pack_index_does_not_charge_unreceived_body_bytes() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
        let pack_id = MerkleHash::from_hex(&"11".repeat(32)).unwrap();
        runtime
            .insert_pack_index_source_size(
                crate::runtime::PackIndexCacheKey::new(&identity, pack_id),
                64,
            )
            .await;
        let reader = RemoteGitReader::from_pinned(
            Store::new(Arc::new(InMemory::new())),
            "repository",
            [GitPackInventoryEntry {
                pack_id,
                object_count: 1,
                pack_size: 100,
            }],
            ReaderLimits::default(),
            runtime.clone(),
            identity,
            1,
        )
        .unwrap();
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
        let result = reader
            .load_pack_index(pack_id, &budget, &CancellationToken::new())
            .await;
        runtime.shutdown().await;
        assert!(result.is_err());
        assert_eq!(
            budget.usage().await.amount(BudgetDimension::FetchedBytes),
            0
        );
    }

    #[tokio::test]
    async fn missing_coalesced_range_charges_request_without_response_bytes() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
        let reader = RemoteGitReader::from_pinned(
            Store::new(Arc::new(InMemory::new())),
            "repository",
            [],
            ReaderLimits::default(),
            Arc::clone(&runtime),
            identity,
            1,
        )
        .unwrap();
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime);
        let range = CoalescedRange {
            source: CoalescedRangeSource::Pack(MerkleHash::from_hex(&"11".repeat(32)).unwrap()),
            start: 0,
            end: 64,
            extra_bytes: 0,
            entries: Vec::new(),
        };
        assert!(
            reader
                .read_coalesced_range(&range, &budget, &CancellationToken::new())
                .await
                .is_err()
        );
        let usage = budget.usage().await;
        assert_eq!(usage.amount(BudgetDimension::StorageRequests), 1);
        assert_eq!(usage.amount(BudgetDimension::FetchedBytes), 0);
    }

    #[tokio::test]
    async fn lazy_pack_sidecar_cdn_restarts_corruption_and_preserves_edge_denial() {
        use crab_storage::StoreLayout;
        use crab_storage::cdn::{CdnAccess, CdnRoute, CdnTransport};
        use std::time::Duration;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let target = [1; 32];
        let origin = Store::new(Arc::new(InMemory::new())).with_target_identity(target);
        let layout = StoreLayout::new(origin, "repository".to_owned());
        let path = layout.capsule_pack_layer_path(&"a".repeat(64));
        layout
            .store()
            .create_strict(&path, Bytes::from_static(b"pack-index-footer"))
            .await
            .unwrap();
        let sidecar = RemoteGitSidecarRange {
            offset: 5,
            length: 5,
            blake3: blake3::hash(b"index").to_hex().to_string(),
        };
        let runtime = Arc::new(RemoteGitRuntime::default());
        for (reply, restart) in [
            (b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 5-9/17\r\nContent-Length: 5\r\n\r\nwrong".as_slice(), true),
            (b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n".as_slice(), false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let transport = CdnTransport::loopback_fixture(listener.local_addr().unwrap()).unwrap();
            let request_path = path.clone();
            let edge = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
                }
                assert!(request.starts_with(&format!("GET /{request_path} HTTP/1.1\r\n")));
                assert!(request.to_ascii_lowercase().contains("range: bytes=5-9\r\n"));
                stream.write_all(reply).await.unwrap();
            });
            let store = layout.store().clone().with_cdn_route(CdnRoute::new(
                target, layout.repo_prefix().to_owned(), None, CdnAccess::Public,
                transport, Duration::from_secs(2),
            )).unwrap();
            let cancel = CancellationToken::new();
            let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
            let result = read_lazy_range_from_store(
                &store, &runtime, &path, 17, &sidecar,
                budget.read_admission(cancel.clone()), &cancel,
            ).await;
            if restart {
                assert_eq!(result.unwrap(), Bytes::from_static(b"index"));
            } else {
                assert!(crab_storage::store::cdn_read_rejection(&result.unwrap_err()).is_some());
            }
            let usage = budget.usage().await;
            assert_eq!(usage.amount(BudgetDimension::StorageRequests), if restart { 2 } else { 1 });
            assert_eq!(usage.amount(BudgetDimension::FetchedBytes), if restart { 10 } else { 0 });
            tokio::time::timeout(Duration::from_secs(2), edge).await.unwrap().unwrap();
        }
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn streamed_pack_charges_response_size_when_inventory_is_wrong() {
        use object_store::ObjectStoreExt as _;
        let runtime = Arc::new(RemoteGitRuntime::default());
        let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
        let pack_id = MerkleHash::from_hex(&"11".repeat(32)).unwrap();
        let store = Arc::new(InMemory::new());
        store
            .put(
                &repo_pack_path("repository", &pack_id),
                Bytes::from(vec![0; 64]).into(),
            )
            .await
            .unwrap();
        let reader = RemoteGitReader::from_pinned(
            Store::new(store),
            "repository",
            [],
            ReaderLimits::default(),
            Arc::clone(&runtime),
            identity,
            1,
        )
        .unwrap();
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime);
        let destination = tempfile::NamedTempFile::new().unwrap();
        let result = reader
            .download_pack_to_path(
                pack_id,
                32,
                destination.path(),
                &budget,
                &CancellationToken::new(),
                None,
            )
            .await;
        assert!(matches!(
            result,
            Err(Error::Corrupt {
                stage: CorruptionStage::Inventory
            })
        ));
        assert_eq!(
            budget.usage().await.amount(BudgetDimension::FetchedBytes),
            64
        );
    }

    #[test]
    fn streamed_pack_identity_matches_git_and_storage_hashes_across_chunks() {
        let mut content = b"PACK".to_vec();
        content.extend_from_slice(&2_u32.to_be_bytes());
        content.extend_from_slice(&3_u32.to_be_bytes());
        content.extend((0_u8..37).map(|value| value.wrapping_mul(7)));
        let trailer: [u8; 20] = Sha1::digest(&content).into();
        let mut pack = content;
        pack.extend_from_slice(&trailer);

        let mut verifier = PackStreamVerifier::default();
        for chunk in pack.chunks(7) {
            verifier.update(chunk);
        }

        assert_eq!(
            verifier.finish(None).expect("valid streamed pack"),
            VerifiedPackIdentity {
                git_sha1: trailer,
                content_hash: *blake3::hash(&pack).as_bytes(),
            }
        );
    }

    #[tokio::test]
    async fn pack_download_sources_share_verified_bytes_and_cancellation_drain() {
        let mut pack = b"PACK".to_vec();
        pack.extend_from_slice(&2_u32.to_be_bytes());
        pack.extend_from_slice(&0_u32.to_be_bytes());
        let checksum: [u8; 20] = Sha1::digest(&pack).into();
        pack.extend_from_slice(&checksum);
        let pack = Bytes::from(pack);
        let pack_id = MerkleHash::from_hex(blake3::hash(&pack).to_hex().as_str()).unwrap();
        let embedded_path = ObjectPath::from("embedded");
        let sidecar = Bytes::from_static(b"unused by body-only transfer");
        let inline =
            RemoteGitPackSource::inline(pack.clone(), sidecar.clone(), sidecar.clone(), None)
                .unwrap();
        let embedded = RemoteGitPackSource::embedded(
            embedded_path.clone(),
            6,
            pack.len() as u64,
            sidecar.clone(),
            sidecar,
            None,
        )
        .unwrap();
        for source in [None, Some(inline), Some(embedded)] {
            for cancel_after_write in [false, true] {
                let runtime = Arc::new(RemoteGitRuntime::default());
                let store = Store::new(Arc::new(InMemory::new()));
                store
                    .put(&repo_pack_path("repository", &pack_id), pack.clone())
                    .await
                    .unwrap();
                let mut body = b"prefix".to_vec();
                body.extend_from_slice(&pack);
                body.extend_from_slice(b"suffix");
                store.put(&embedded_path, Bytes::from(body)).await.unwrap();
                let sources = source
                    .clone()
                    .map(|source| (pack_id, source))
                    .into_iter()
                    .collect();
                let reader = RemoteGitReader::from_pinned_with_preferred_pack_indexes(
                    store,
                    "repository",
                    [GitPackInventoryEntry {
                        pack_id,
                        pack_size: pack.len() as u64,
                        object_count: 0,
                    }],
                    SnapshotLookupSources::default().with_pack_sources(sources),
                    ReaderLimits::default(),
                    runtime.clone(),
                    RepositoryIdentity::new("memory", "repository", 1).unwrap(),
                    1,
                )
                .unwrap();
                let budget =
                    OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
                let destination = tempfile::NamedTempFile::new().unwrap();
                let cancellation = CancellationToken::new();
                let progress = |_| {
                    if cancel_after_write {
                        cancellation.cancel();
                    }
                };
                let result = reader
                    .download_pack_to_path(
                        pack_id,
                        pack.len() as u64,
                        destination.path(),
                        &budget,
                        &cancellation,
                        Some(&progress),
                    )
                    .await;
                runtime.shutdown().await;
                assert_eq!(std::fs::read(destination.path()).unwrap(), pack);
                if cancel_after_write {
                    assert!(matches!(result, Err(Error::Cancelled)));
                } else {
                    assert_eq!(
                        result.unwrap(),
                        VerifiedPackIdentity {
                            git_sha1: checksum,
                            content_hash: *blake3::hash(&pack).as_bytes(),
                        }
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn failed_pack_stream_drains_queued_writes_and_preserves_source_error() {
        use std::pin::Pin;
        use std::task::{Context, Poll};
        use tokio::io::AsyncWrite;

        #[derive(Default)]
        struct DeferredWriter {
            pending: usize,
            flushed: usize,
            fail_flush: bool,
            cancel: Option<CancellationToken>,
        }

        impl AsyncWrite for DeferredWriter {
            fn poll_write(
                mut self: Pin<&mut Self>,
                _: &mut Context<'_>,
                bytes: &[u8],
            ) -> Poll<std::io::Result<usize>> {
                self.pending += bytes.len();
                if let Some(cancel) = &self.cancel {
                    cancel.cancel();
                }
                Poll::Ready(Ok(bytes.len()))
            }

            fn poll_flush(
                mut self: Pin<&mut Self>,
                _: &mut Context<'_>,
            ) -> Poll<std::io::Result<()>> {
                self.flushed += self.pending;
                self.pending = 0;
                if self.fail_flush {
                    Poll::Ready(Err(std::io::Error::other("destination flush failed")))
                } else {
                    Poll::Ready(Ok(()))
                }
            }

            fn poll_shutdown(
                self: Pin<&mut Self>,
                cx: &mut Context<'_>,
            ) -> Poll<std::io::Result<()>> {
                self.poll_flush(cx)
            }
        }

        for cancel_after_write in [false, true] {
            for fail_flush in [false, true] {
                let cancel = CancellationToken::new();
                let mut writer = DeferredWriter {
                    fail_flush,
                    cancel: cancel_after_write.then(|| cancel.clone()),
                    ..DeferredWriter::default()
                };
                let chunks = stream::iter([
                    Ok(Bytes::from_static(b"queued pack bytes")),
                    Err(crab_storage::StorageError::Io {
                        source: std::io::Error::other("origin stream failed"),
                    }),
                ])
                .boxed();
                let result = write_verified_pack_stream(
                    &mut writer,
                    chunks,
                    &"11".repeat(32),
                    64,
                    None,
                    &cancel,
                    None,
                )
                .await;
                assert_eq!(writer.pending, 0);
                assert_eq!(writer.flushed, b"queued pack bytes".len());
                if cancel_after_write {
                    assert!(matches!(result, Err(Error::Cancelled)));
                } else {
                    assert!(
                        matches!(result, Err(Error::Storage(crab_storage::StorageError::Io { source }))
                        if source.to_string() == "origin stream failed")
                    );
                }
            }
        }
        let mut writer =
            tokio::io::BufWriter::with_capacity(PACK_FILE_BUFFER_BYTES, DeferredWriter::default());
        let chunks = stream::iter([
            Ok(Bytes::from_static(b"buffered pack bytes")),
            Err(crab_storage::StorageError::Io {
                source: std::io::Error::other("buffered origin failed"),
            }),
        ])
        .boxed();
        let expected_hash = "11".repeat(32);
        let result = write_verified_pack_stream(
            &mut writer,
            chunks,
            &expected_hash,
            64,
            None,
            &CancellationToken::new(),
            None,
        )
        .await;
        let inner = writer.into_inner();
        assert_eq!(
            (inner.pending, inner.flushed),
            (0, b"buffered pack bytes".len())
        );
        assert!(
            matches!(result,Err(Error::Storage(crab_storage::StorageError::Io{source})) if source.to_string()=="buffered origin failed")
        );
    }

    #[test]
    fn streamed_pack_identity_rejects_a_corrupt_trailer() {
        let mut pack = b"PACK\0\0\0\x02\0\0\0\0payload".to_vec();
        pack.extend_from_slice(&[0_u8; 20]);
        let mut verifier = PackStreamVerifier::default();
        verifier.update(&pack);

        assert!(matches!(
            verifier.finish(None),
            Err(Error::Corrupt {
                stage: CorruptionStage::PackEntry
            })
        ));
    }

    #[tokio::test]
    async fn cached_metadata_avoids_origin_reads_and_keeps_pointer_body_limits() {
        for size in [4, crab_git::MAX_LFS_POINTER_SIZE + 1] {
            let runtime = Arc::new(RemoteGitRuntime::default());
            let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
            let data = Bytes::from(vec![b'x'; size]);
            let oid = gix_object::compute_hash(gix_hash::Kind::Sha1, gix_object::Kind::Blob, &data)
                .unwrap();
            let key = crate::runtime::ObjectCacheKey::new(&identity, 1, oid);
            runtime
                .insert_object(
                    key,
                    Arc::new(GitObject {
                        oid,
                        kind: gix_object::Kind::Blob,
                        data: data.clone(),
                    }),
                )
                .await;
            let reader = Arc::new(
                RemoteGitReader::from_pinned(
                    Store::new(Arc::new(InMemory::new())),
                    "repository",
                    [],
                    ReaderLimits {
                        max_object_bytes: 1,
                        ..Default::default()
                    },
                    runtime.clone(),
                    identity,
                    1,
                )
                .unwrap(),
            );
            let budget = OperationBudget::new(
                crate::OperationLimits {
                    max_storage_requests: 1,
                    max_fetched_bytes: 1,
                    max_inflated_bytes: 1,
                    ..Default::default()
                },
                runtime.clone(),
            );
            let session = GitObjectLocatorSession::without_catalog();
            let cancel = CancellationToken::new();
            let metadata = reader
                .read_metadata_with_session(&session, oid, &budget, &cancel)
                .await
                .unwrap();
            assert_eq!(
                (metadata.oid, metadata.kind, metadata.size),
                (oid, gix_object::Kind::Blob, size as u64)
            );
            let pointer = reader
                .read_small_metadata_object_with_session(&session, oid, &budget, &cancel)
                .await;
            if size <= crab_git::MAX_LFS_POINTER_SIZE {
                assert_eq!(pointer.unwrap().data, data);
            } else {
                assert!(matches!(
                    pointer,
                    Err(Error::LimitExceeded {
                        limit: "decoded object bytes",
                        ..
                    })
                ));
            }
            let usage = budget.usage().await;
            assert_eq!(
                (
                    usage.amount(BudgetDimension::StorageRequests),
                    usage.amount(BudgetDimension::FetchedBytes),
                    usage.amount(BudgetDimension::InflatedBytes)
                ),
                (0, 0, 0)
            );
            runtime.shutdown().await;
        }
    }

    #[tokio::test]
    async fn corrupt_cached_object_is_discarded_and_reported() {
        for data in [
            Bytes::from_static(b"not empty"),
            Bytes::from(vec![b'x'; 128 * 1024]),
        ] {
            for metadata in [false, true] {
                let runtime = Arc::new(RemoteGitRuntime::default());
                let identity =
                    RepositoryIdentity::new("provider", "repository", 1).expect("identity");
                let oid = gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1);
                let key = crate::runtime::ObjectCacheKey::new(&identity, 1, oid);
                runtime
                    .insert_object(
                        key.clone(),
                        Arc::new(GitObject {
                            oid,
                            kind: gix_object::Kind::Blob,
                            data: data.clone(),
                        }),
                    )
                    .await;
                let object_store: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
                let reader = RemoteGitReader::from_pinned(
                    Store::new(object_store),
                    "repository",
                    [],
                    ReaderLimits::default(),
                    Arc::clone(&runtime),
                    identity,
                    1,
                )
                .expect("reader");

                let cancel = CancellationToken::new();
                let result = if metadata {
                    reader
                        .read_metadata_with_session(
                            &GitObjectLocatorSession::without_catalog(),
                            oid,
                            &OperationBudget::new(
                                crate::OperationLimits::default(),
                                runtime.clone(),
                            ),
                            &cancel,
                        )
                        .await
                        .map(|_| ())
                } else {
                    reader
                        .verified_cached_object(&key, u64::MAX, &cancel)
                        .await
                        .map(|_| ())
                };
                let error = result.expect_err("corrupt cache entry must fail");
                assert!(matches!(error, Error::CacheCorrupt { .. }));
                assert!(runtime.cached_object(&key).await.is_none());
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn large_cached_object_verification_preserves_async_progress_and_drains() {
        use std::sync::{atomic::AtomicU64, mpsc};
        use std::time::Duration;

        struct PausedVerification {
            bytes: AtomicU64,
            release: std::sync::Mutex<mpsc::Receiver<()>>,
        }
        impl crate::RemoteGitMetrics for PausedVerification {
            fn record(&self, observation: crate::MetricObservation) {
                if observation.kind == crate::MetricKind::CacheVerification {
                    self.bytes.store(observation.value, Ordering::SeqCst);
                    self.release
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .expect("verification released");
                }
            }
        }
        let (release, held) = mpsc::channel();
        let metrics = Arc::new(PausedVerification {
            bytes: AtomicU64::new(0),
            release: std::sync::Mutex::new(held),
        });
        let runtime = Arc::new(
            RemoteGitRuntime::new(
                crate::RuntimeOptions {
                    max_decode_concurrency: 1,
                    ..Default::default()
                },
                metrics.clone(),
            )
            .unwrap(),
        );
        let identity = RepositoryIdentity::new("memory", "repository", 1).unwrap();
        let data = Bytes::from(vec![b'x'; 128 * 1024]);
        let oid =
            gix_object::compute_hash(gix_hash::Kind::Sha1, gix_object::Kind::Blob, &data).unwrap();
        let key = crate::runtime::ObjectCacheKey::new(&identity, 1, oid);
        let object = Arc::new(GitObject {
            oid,
            kind: gix_object::Kind::Blob,
            data,
        });
        let retained = Arc::downgrade(&object);
        runtime.insert_object(key.clone(), object).await;
        let reader = RemoteGitReader::from_pinned(
            Store::new(Arc::new(InMemory::new())),
            "repository",
            [],
            ReaderLimits::default(),
            runtime.clone(),
            identity,
            1,
        )
        .unwrap();
        let task_key = key.clone();
        let verification = tokio::spawn(async move {
            reader
                .verified_cached_object(&task_key, u64::MAX, &CancellationToken::new())
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while metrics.bytes.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("async executor progresses while the checksum worker is held");
        tokio::time::timeout(Duration::from_secs(2), tokio::spawn(async {}))
            .await
            .expect("unrelated work progresses on the sole async worker")
            .unwrap();
        assert_eq!(metrics.bytes.load(Ordering::SeqCst), 128 * 1024);
        runtime.remove_object(&key).await;
        verification.abort();
        assert!(verification.await.unwrap_err().is_cancelled());
        assert!(
            retained.upgrade().is_some(),
            "admitted worker retains the exact object"
        );

        let cancellation = CancellationToken::new();
        let queued = runtime.run_cpu(&cancellation, || -> Result<()> {
            panic!("cancelled pending CPU job must not run")
        });
        tokio::pin!(queued);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut queued)
                .await
                .is_err()
        );
        let shutdown = runtime.shutdown();
        tokio::pin!(shutdown);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut shutdown)
                .await
                .is_err()
        );
        assert!(matches!(queued.await, Err(Error::Cancelled)));
        assert!(retained.upgrade().is_some());
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), shutdown)
            .await
            .expect("worker drains");
        assert!(
            retained.upgrade().is_none(),
            "buffers release after actual completion"
        );
    }

    #[tokio::test]
    async fn admitted_packed_read_rechecks_verified_cache_and_caller_limits() {
        for scenario in ["valid", "corrupt", "object_limit", "budget_limit"] {
            let runtime = Arc::new(
                RemoteGitRuntime::new(
                    crate::RuntimeOptions {
                        max_object_flights: 1,
                        ..Default::default()
                    },
                    Arc::new(crate::NoopMetrics),
                )
                .unwrap(),
            );
            let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
            let started = Arc::new(tokio::sync::Notify::new());
            let release = Arc::new(tokio::sync::Notify::new());
            let blocker_runtime = Arc::clone(&runtime);
            let blocker_started = Arc::clone(&started);
            let blocker_release = Arc::clone(&release);
            let blocker_key = crate::runtime::ObjectCacheKey::new(
                &identity,
                1,
                gix_hash::ObjectId::empty_tree(gix_hash::Kind::Sha1),
            );
            let blocker = tokio::spawn(async move {
                blocker_runtime
                    .read_packed_singleflight(
                        blocker_key,
                        1024,
                        1024,
                        &CancellationToken::new(),
                        &OperationBudget::new(
                            crate::OperationLimits::default(),
                            blocker_runtime.clone(),
                        ),
                        move |_, _| async move {
                            blocker_started.notify_one();
                            blocker_release.notified().await;
                            Ok(PackedEntry {
                                header: Header::Tree,
                                inflated: Bytes::new(),
                            })
                        },
                    )
                    .await
            });
            started.notified().await;
            let reader = Arc::new(
                RemoteGitReader::from_pinned(
                    Store::new(Arc::new(InMemory::new())),
                    "repository",
                    [],
                    ReaderLimits::default(),
                    Arc::clone(&runtime),
                    identity.clone(),
                    1,
                )
                .unwrap(),
            );
            let data = Bytes::from_static(b"cached base");
            let oid = gix_object::compute_hash(gix_hash::Kind::Sha1, gix_object::Kind::Blob, &data)
                .unwrap();
            let key = crate::runtime::ObjectCacheKey::new(&identity, 1, oid);
            let budget = OperationBudget::new(
                crate::OperationLimits {
                    max_inflated_bytes: if scenario == "budget_limit" { 1 } else { 1024 },
                    ..Default::default()
                },
                Arc::clone(&runtime),
            );
            let cancel = CancellationToken::new();
            let read = reader.read_packed_entry(
                oid,
                GitObjectLocator {
                    ordinal: 0,
                    pack_id: MerkleHash::from_hex(&"11".repeat(32)).unwrap(),
                    location: GitObjectLocation {
                        pack_offset: 12,
                        entry_len: 20,
                        crc32: 0,
                    },
                    metadata: Default::default(),
                },
                if scenario == "object_limit" { 1 } else { 1024 },
                &budget,
                &cancel,
            );
            tokio::pin!(read);
            assert!(futures_util::poll!(read.as_mut()).is_pending());
            // The object arrives after the caller missed it and queued for admission.
            runtime
                .insert_object(
                    key.clone(),
                    Arc::new(GitObject {
                        oid,
                        kind: gix_object::Kind::Blob,
                        data: if scenario == "corrupt" {
                            Bytes::from_static(b"corrupt")
                        } else {
                            data.clone()
                        },
                    }),
                )
                .await;
            release.notify_one();
            blocker.await.unwrap().unwrap();
            let result = tokio::time::timeout(std::time::Duration::from_secs(2), read)
                .await
                .unwrap();
            if scenario == "valid" {
                let packed = result.unwrap();
                assert_eq!((packed.header, packed.inflated), (Header::Blob, data));
            } else {
                let error = result.err().unwrap();
                let mut error = &error;
                while let Error::SharedRead { source } = error {
                    error = source;
                }
                match scenario {
                    "corrupt" => {
                        assert!(matches!(error, Error::CacheCorrupt { .. }));
                        assert!(runtime.cached_object(&key).await.is_none());
                    }
                    "object_limit" => assert!(matches!(
                        error,
                        Error::LimitExceeded {
                            limit: "decoded object bytes",
                            ..
                        }
                    )),
                    "budget_limit" => assert!(matches!(error, Error::LimitExceeded { .. })),
                    _ => unreachable!(),
                }
            }
            runtime.shutdown().await;
        }
    }

    #[test]
    fn coalesces_nearby_entries_without_crossing_bounds() {
        let first_pack = MerkleHash::from_hex(&"11".repeat(32)).expect("first pack hash");
        let second_pack = MerkleHash::from_hex(&"22".repeat(32)).expect("second pack hash");
        let oid = gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1);
        let locator = |pack_id, pack_offset, entry_len| GitObjectLocator {
            ordinal: 0,
            pack_id,
            location: crab_metadata::git_object_locator::GitObjectLocation {
                pack_offset,
                entry_len,
                crc32: 0,
            },
            metadata: crab_metadata::git_object_locator::GitObjectMetadata::default(),
        };
        let ranges = coalesce_ranges(vec![
            (oid, locator(first_pack, 100, 20)),
            (oid, locator(first_pack, 130, 20)),
            (oid, locator(first_pack, 100_000, 20)),
            (oid, locator(second_pack, 100, 20)),
        ])
        .expect("valid ranges");

        assert_eq!(ranges.len(), 3);
        let merged = ranges
            .iter()
            .find(|range| range.entries.len() == 2)
            .expect("nearby entries must share one range");
        assert_eq!(merged.start, 100);
        assert_eq!(merged.end, 150);
        assert_eq!(
            ranges
                .iter()
                .filter(|range| range.entries.len() == 1)
                .count(),
            2
        );
    }

    fn reader_with_embedded_pack_sources(
        sources: &[(MerkleHash, u64, u64, u64)],
    ) -> RemoteGitReader {
        let path = ObjectPath::from("v2/capsules/run");
        let sidecar = |offset| RemoteGitSidecarRange {
            offset,
            length: 1,
            blake3: blake3::hash(b"x").to_hex().to_string(),
        };
        let mut pack_sources = HashMap::new();
        let mut inventory = Vec::with_capacity(sources.len());
        for (pack_id, object_count, object_offset, pack_size) in sources.iter().copied() {
            inventory.push(GitPackInventoryEntry {
                pack_id,
                object_count,
                pack_size,
            });
            pack_sources.insert(
                pack_id,
                RemoteGitPackSource::embedded_lazy(
                    path.clone(),
                    object_offset,
                    pack_size,
                    object_offset + pack_size + 3,
                    sidecar(object_offset + pack_size),
                    sidecar(object_offset + pack_size + 1),
                    sidecar(object_offset + pack_size + 2),
                )
                .expect("valid lazy source"),
            );
        }
        RemoteGitReader::from_pinned_with_preferred_pack_indexes(
            Store::new(Arc::new(InMemory::new())),
            "repository",
            inventory,
            SnapshotLookupSources::default().with_pack_sources(pack_sources),
            ReaderLimits::default(),
            Arc::new(RemoteGitRuntime::default()),
            RepositoryIdentity::new("provider", "repository", 1).expect("identity"),
            1,
        )
        .expect("reader")
    }

    fn source_locator(
        pack_id: MerkleHash,
        ordinal: u32,
        pack_offset: u64,
        entry_len: u64,
    ) -> GitObjectLocator {
        GitObjectLocator {
            ordinal,
            pack_id,
            location: GitObjectLocation {
                pack_offset,
                entry_len,
                crc32: 0,
            },
            metadata: Default::default(),
        }
    }

    #[test]
    fn coalesces_entries_from_pack_members_sharing_one_source() {
        let first_pack = MerkleHash::from_hex(&"11".repeat(32)).expect("first pack hash");
        let second_pack = MerkleHash::from_hex(&"22".repeat(32)).expect("second pack hash");
        let reader = reader_with_embedded_pack_sources(&[
            (first_pack, 1, 0, 100),
            (second_pack, 1, 50_000, 100),
        ]);
        let path = ObjectPath::from("v2/capsules/run");
        let oid = gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1);
        let ranges = reader
            .coalesce_reader_ranges(vec![
                (oid, source_locator(first_pack, 0, 10, 5)),
                (oid, source_locator(second_pack, 0, 10, 5)),
            ])
            .expect("coalesced ranges");
        assert_eq!(ranges.len(), 1);
        assert!(matches!(
            &ranges[0].source,
            CoalescedRangeSource::Object(actual) if actual == &path
        ));
        assert_eq!(ranges[0].start, 10);
        assert_eq!(ranges[0].end, 50_015);
        assert_eq!(ranges[0].entries.len(), 2);
    }

    #[test]
    fn source_coalescing_keeps_gaps_over_the_bound_in_separate_ranges() {
        let first_pack = MerkleHash::from_hex(&"11".repeat(32)).expect("first pack hash");
        let second_pack = MerkleHash::from_hex(&"22".repeat(32)).expect("second pack hash");
        let reader = reader_with_embedded_pack_sources(&[
            (first_pack, 1, 0, 100),
            (second_pack, 1, 70_000, 100),
        ]);
        let oid = gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1);
        let ranges = reader
            .coalesce_reader_ranges(vec![
                (oid, source_locator(first_pack, 0, 10, 5)),
                (oid, source_locator(second_pack, 0, 10, 5)),
            ])
            .expect("coalesced ranges");

        assert_eq!(ranges.len(), 2);
        assert_eq!(
            ranges
                .iter()
                .map(|range| range.entries.len())
                .sum::<usize>(),
            2
        );
    }

    #[test]
    fn source_coalescing_bounds_extra_bytes_and_preserves_large_entries() {
        let pack_id = MerkleHash::from_hex(&"11".repeat(32)).expect("pack hash");
        let oid = gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1);
        let gap = 60 * 1024;
        let entry_count = 70_u64;
        let pack_size = (entry_count - 1) * (gap + 5) + 15;
        let reader = reader_with_embedded_pack_sources(&[(pack_id, entry_count, 0, pack_size)]);
        let entries = (0..entry_count)
            .map(|ordinal| {
                (
                    oid,
                    source_locator(
                        pack_id,
                        u32::try_from(ordinal).expect("ordinal fits u32"),
                        10 + ordinal * (gap + 5),
                        5,
                    ),
                )
            })
            .collect();
        let ranges = reader
            .coalesce_reader_ranges(entries)
            .expect("coalesced ranges");

        assert_eq!(ranges.len(), 2);
        assert!(
            ranges
                .iter()
                .all(|range| range.extra_bytes <= MAX_COALESCED_SOURCE_EXTRA_BYTES)
        );
        assert_eq!(
            ranges
                .iter()
                .map(|range| range.entries.len())
                .sum::<usize>(),
            70
        );

        let large_entry_len = MAX_COALESCED_SOURCE_RANGE_BYTES + 1;
        let pack_size = large_entry_len + 15;
        let reader = reader_with_embedded_pack_sources(&[(pack_id, 2, 0, pack_size)]);
        let first_start = 10;
        let second_start = first_start + large_entry_len;
        let ranges = reader
            .coalesce_reader_ranges(vec![
                (
                    oid,
                    source_locator(pack_id, 0, first_start, large_entry_len),
                ),
                (oid, source_locator(pack_id, 1, second_start, 5)),
            ])
            .expect("large entries remain admitted");

        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0].start, first_start);
        assert_eq!(ranges[0].end, second_start);
        assert_eq!(ranges[0].entries.len(), 1);
        assert_eq!(ranges[1].start, second_start);
        assert_eq!(ranges[1].end, second_start + 5);
    }

    #[test]
    fn coalescing_preserves_entries_at_admission_boundaries() {
        let pack_id = MerkleHash::from_hex(&"11".repeat(32)).expect("pack hash");
        let oid = gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1);
        let limit = MAX_COALESCED_RANGE_BYTES;
        for (name, locations, expected) in [
            (
                "exact merge limit",
                vec![(0, limit - 1), (limit - 1, 1)],
                vec![(0, limit)],
            ),
            (
                "past merge limit",
                vec![(0, limit), (limit, 1)],
                vec![(0, limit), (limit, limit + 1)],
            ),
            (
                "exact gap limit",
                vec![(0, 1), (1 + MAX_COALESCED_GAP_BYTES, 1)],
                vec![(0, 2 + MAX_COALESCED_GAP_BYTES)],
            ),
            (
                "past gap limit",
                vec![(0, 1), (2 + MAX_COALESCED_GAP_BYTES, 1)],
                vec![
                    (0, 1),
                    (2 + MAX_COALESCED_GAP_BYTES, 3 + MAX_COALESCED_GAP_BYTES),
                ],
            ),
            (
                "large admitted entry",
                vec![(0, limit + 1)],
                vec![(0, limit + 1)],
            ),
            (
                "last addressable byte",
                vec![(u64::MAX - 1, 1)],
                vec![(u64::MAX - 1, u64::MAX)],
            ),
        ] {
            let entries = locations
                .iter()
                .rev()
                .map(|&(pack_offset, entry_len)| {
                    (
                        oid,
                        GitObjectLocator {
                            ordinal: 0,
                            pack_id,
                            location: GitObjectLocation {
                                pack_offset,
                                entry_len,
                                crc32: 0,
                            },
                            metadata: Default::default(),
                        },
                    )
                })
                .collect();
            let ranges = coalesce_ranges(entries).expect(name);
            let actual: Vec<_> = ranges
                .iter()
                .map(|range| (range.start, range.end))
                .collect();
            assert_eq!(actual, expected, "{name}");
            let mut retained: Vec<_> = ranges
                .into_iter()
                .flat_map(|range| range.entries)
                .map(|entry| {
                    (
                        entry.locator.location.pack_offset,
                        entry.locator.location.entry_len,
                    )
                })
                .collect();
            retained.sort_unstable();
            assert_eq!(
                retained, locations,
                "{name}: no entry may be dropped or shortened"
            );
        }
        let overflow = GitObjectLocator {
            ordinal: 0,
            pack_id,
            location: GitObjectLocation {
                pack_offset: u64::MAX,
                entry_len: 1,
                crc32: 0,
            },
            metadata: Default::default(),
        };
        assert!(matches!(
            coalesce_ranges(vec![(oid, overflow)]),
            Err(Error::Corrupt {
                stage: CorruptionStage::PackEntry
            })
        ));
    }

    #[test]
    fn pack_index_resolves_oid_locations_and_ofs_bases_without_a_map() {
        let oid = |value: u8| gix_hash::ObjectId::from([value; 20]);
        let index = PackIndex {
            _reservation: None,
            object_ids: vec![oid(1), oid(2), oid(3)],
            pack_offsets: vec![100, 300, 200],
            crc32: vec![11, 33, 22],
            offset_order: vec![0, 2, 1],
            pack_data_end: 400,
            pack_checksum: [0; 20],
            external_delta_bases: Vec::new(),
            source_bytes: 1,
        };

        let mut locations = [None, None];
        index_batch::visit_index_matches(
            &[(oid(1), 0), (oid(9), 1)],
            &index.object_ids,
            &CancellationToken::new(),
            |position, index_position| {
                locations[position] = Some(index.location_at(index_position)?);
                Ok(())
            },
        )
        .expect("locations");
        assert_eq!(
            locations,
            [
                Some(GitObjectLocation {
                    pack_offset: 100,
                    entry_len: 100,
                    crc32: 11,
                }),
                None
            ]
        );
        assert_eq!(index.position_at_offset(200), Some(2));
        assert_eq!(index.position_at_offset(250), None);
    }

    #[tokio::test]
    async fn packed_batch_rejects_conflicting_offset_identities() {
        let pack_id = MerkleHash::from_hex(&"11".repeat(32)).unwrap();
        let reader = Arc::new(reader_with_embedded_pack_sources(&[(pack_id, 2, 100, 64)]));
        let locator = source_locator(pack_id, 0, 12, 10);
        let budget =
            OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
        let result = reader
            .read_packed_many_with_session_and_locators(
                &[
                    gix_hash::ObjectId::from([1; 20]),
                    gix_hash::ObjectId::from([2; 20]),
                ],
                &[locator, locator],
                1,
                &budget,
                &CancellationToken::new(),
            )
            .await;
        reader.runtime.shutdown().await;
        assert!(matches!(
            result,
            Err(Error::Corrupt {
                stage: CorruptionStage::Locator
            })
        ));
    }

    #[tokio::test]
    async fn packed_batch_resolves_selected_ofs_base_without_reloading_index() {
        use std::io::Write as _;

        use sha1::Digest as _;

        let encode = |header: Header, data: &[u8]| {
            let mut bytes = Vec::new();
            header.write_to(data.len() as u64, &mut bytes).unwrap();
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(data).unwrap();
            bytes.extend(encoder.finish().unwrap());
            bytes
        };
        let blob_oid = |data: &[u8]| {
            gix_object::compute_hash(gix_hash::Kind::Sha1, gix_object::Kind::Blob, data).unwrap()
        };
        let base_oid = blob_oid(b"hello world");
        let target_oid = blob_oid(b"hello world!");
        let base = encode(Header::Blob, b"hello world");
        let delta = encode(
            Header::OfsDelta {
                base_distance: base.len() as u64,
            },
            &[0x0b, 0x0c, 0x90, 0x0b, 0x01, b'!'],
        );
        let mut pack = b"PACK\0\0\0\x02\0\0\0\x02".to_vec();
        pack.extend_from_slice(&base);
        pack.extend_from_slice(&delta);
        let checksum = sha1::Sha1::digest(&pack);
        pack.extend_from_slice(&checksum);
        let pack_id = MerkleHash::from_hex(blake3::hash(&pack).to_hex().as_str()).unwrap();
        let store = Store::new(Arc::new(InMemory::new()));
        let pack_size = pack.len() as u64;
        store
            .put(&repo_pack_path("repository", &pack_id), Bytes::from(pack))
            .await
            .unwrap();
        // The batch owns authenticated locations even when its source index
        // has been evicted. A selected OFS base needs no second index request.
        let locators = [(&base, 12), (&delta, 12 + base.len() as u64)].map(|(bytes, offset)| {
            GitObjectLocator {
                ordinal: 0,
                pack_id,
                location: GitObjectLocation {
                    pack_offset: offset,
                    entry_len: bytes.len() as u64,
                    crc32: gix_features::hash::crc32(bytes),
                },
                metadata: Default::default(),
            }
        });
        let runtime = Arc::new(RemoteGitRuntime::default());
        let reader = Arc::new(
            RemoteGitReader::from_pinned(
                store,
                "repository",
                [GitPackInventoryEntry {
                    pack_id,
                    object_count: 2,
                    pack_size,
                }],
                ReaderLimits::default(),
                runtime.clone(),
                RepositoryIdentity::new("provider", "repository", 1).unwrap(),
                1,
            )
            .unwrap(),
        );
        let budget = OperationBudget::new(
            crate::OperationLimits {
                max_storage_requests: 1,
                ..Default::default()
            },
            runtime.clone(),
        );
        let result = reader
            .read_packed_many_with_session_and_locators(
                &[target_oid, base_oid],
                &[locators[1], locators[0]],
                1,
                &budget,
                &CancellationToken::new(),
            )
            .await;
        runtime.shutdown().await;
        let entries = result.expect("one body read resolves the selected delta base");
        assert_eq!(entries[0].base_oid, Some(base_oid));
    }

    async fn lazy_index_fixture(gap: usize) -> (RemoteGitReader, u64) {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let store = Store::new(Arc::new(InMemory::new()));
        let path = ObjectPath::from("v2/capsules/index-batch");
        let mut body = vec![0; 100];
        let mut sources = HashMap::new();
        let mut inventory = Vec::new();
        for value in [1_u8, 2] {
            if value == 2 {
                body.resize(body.len() + gap, 0);
            }
            let pack_id = MerkleHash::from([value; 32]);
            let mut index = b"\xfftOc".to_vec();
            index.extend_from_slice(&2_u32.to_be_bytes());
            for bucket in 0..256 {
                index.extend_from_slice(&u32::from(bucket >= usize::from(value)).to_be_bytes());
            }
            index.extend_from_slice(&[value; 20]);
            index.extend_from_slice(&0_u32.to_be_bytes());
            index.extend_from_slice(&12_u32.to_be_bytes());
            index.extend_from_slice(&[value; 20]);
            index.extend_from_slice(&Sha1::digest(&index));
            let range = RemoteGitSidecarRange {
                offset: body.len() as u64,
                length: index.len() as u64,
                blake3: blake3::hash(&index).to_hex().to_string(),
            };
            body.extend_from_slice(&index);
            sources.insert(
                pack_id,
                RemoteGitPackSource::embedded_lazy_index(
                    path.clone(),
                    0,
                    100,
                    body.len() as u64,
                    range.clone(),
                    range,
                )
                .unwrap(),
            );
            inventory.push(GitPackInventoryEntry {
                pack_id,
                object_count: 1,
                pack_size: 100,
            });
        }
        let window_size = (body.len() - 100) as u64;
        store.put(&path, Bytes::from(body)).await.unwrap();
        let reader = RemoteGitReader::from_pinned_with_preferred_pack_indexes(
            store,
            "repository",
            inventory,
            SnapshotLookupSources::default().with_pack_sources(sources),
            ReaderLimits::default(),
            runtime.clone(),
            RepositoryIdentity::new("provider", "repository", 1).unwrap(),
            1,
        )
        .unwrap();
        (reader, window_size)
    }

    #[tokio::test]
    async fn nearby_embedded_indexes_share_one_bounded_origin_read() {
        let (reader, window_size) = lazy_index_fixture(64).await;
        let runtime = reader.runtime.clone();
        let budget = OperationBudget::new(
            crate::OperationLimits {
                max_storage_requests: 1,
                ..Default::default()
            },
            runtime.clone(),
        );
        let result = reader
            .lookup_batch_from_pack_indexes(&[[1; 20], [2; 20]], &budget, &CancellationToken::new())
            .await;
        runtime.shutdown().await;
        let lookups = result.expect("one source window must cover both verified indexes");
        assert!(
            lookups
                .iter()
                .all(|lookup| matches!(lookup, GitObjectLookup::Hit(_)))
        );
        assert_eq!(
            budget
                .usage()
                .await
                .amount(BudgetDimension::StorageRequests),
            1
        );
        assert_eq!(
            budget.usage().await.amount(BudgetDimension::FetchedBytes),
            window_size
        );
    }

    #[tokio::test]
    async fn embedded_index_batch_preserves_unsorted_requests_duplicates_and_misses() {
        let (reader, _) = lazy_index_fixture(64).await;
        let budget = OperationBudget::new(
            crate::OperationLimits {
                max_storage_requests: 1,
                ..Default::default()
            },
            reader.runtime.clone(),
        );
        let result = reader
            .lookup_batch_from_pack_indexes(
                &[[2; 20], [9; 20], [1; 20], [2; 20]],
                &budget,
                &CancellationToken::new(),
            )
            .await;
        reader.runtime.shutdown().await;
        let actual = result
            .unwrap()
            .into_iter()
            .map(|lookup| match lookup {
                GitObjectLookup::Hit(locator) => Some(locator.pack_id),
                GitObjectLookup::Miss => None,
                GitObjectLookup::Corrupt => panic!("verified fixture must not be corrupt"),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            actual,
            vec![
                Some(MerkleHash::from([2; 32])),
                None,
                Some(MerkleHash::from([1; 32])),
                Some(MerkleHash::from([2; 32]))
            ]
        );
    }

    #[tokio::test]
    async fn distant_embedded_indexes_do_not_overread_the_source() {
        let gap = MAX_COALESCED_SOURCE_GAP_BYTES as usize + 1;
        let (reader, window_size) = lazy_index_fixture(gap).await;
        let budget =
            OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
        reader
            .lookup_batch_from_pack_indexes(&[[1; 20], [2; 20]], &budget, &CancellationToken::new())
            .await
            .unwrap();
        reader.runtime.shutdown().await;
        assert_eq!(
            budget.usage().await.amount(BudgetDimension::FetchedBytes),
            window_size - gap as u64
        );
    }

    #[tokio::test]
    async fn embedded_index_window_rejects_corrupt_sibling_before_caching() {
        let (mut reader, _) = lazy_index_fixture(0).await;
        let source = reader
            .pack_sources
            .get_mut(&MerkleHash::from([2; 32]))
            .unwrap();
        source.lazy_index.as_mut().unwrap().index.blake3 =
            blake3::hash(b"wrong").to_hex().to_string();
        let budget =
            OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
        let error = reader
            .lookup_batch_from_pack_indexes(&[[1; 20], [2; 20]], &budget, &CancellationToken::new())
            .await
            .expect_err("one corrupt index invalidates the whole window");
        reader.runtime.shutdown().await;
        assert!(matches!(
            error,
            Error::Corrupt {
                stage: CorruptionStage::PackIndex
            }
        ));
        assert_eq!(reader.runtime.snapshot().await.pack_index_entries, 0);
    }

    #[tokio::test]
    async fn embedded_index_window_charges_gaps_to_the_byte_budget() {
        let (reader, window_size) = lazy_index_fixture(64).await;
        let budget = OperationBudget::new(
            crate::OperationLimits {
                max_fetched_bytes: window_size - 1,
                ..Default::default()
            },
            reader.runtime.clone(),
        );
        let result = reader
            .lookup_batch_from_pack_indexes(&[[1; 20], [2; 20]], &budget, &CancellationToken::new())
            .await;
        reader.runtime.shutdown().await;
        assert!(
            result.is_err(),
            "coalescing must not hide overread from admission"
        );
        assert_eq!(reader.runtime.snapshot().await.pack_index_entries, 0);
    }

    #[tokio::test]
    async fn embedded_index_windows_keep_participant_budgets_independent() {
        let (reader, window_size) = lazy_index_fixture(64).await;
        let tight = OperationBudget::new(
            crate::OperationLimits {
                max_fetched_bytes: window_size - 1,
                ..Default::default()
            },
            reader.runtime.clone(),
        );
        let generous =
            OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
        let cancel = CancellationToken::new();
        // Plan before either producer runs so both callers name the same cold window.
        let mut first = reader
            .plan_pack_index_reads(&reader.inventory, &cancel)
            .await
            .unwrap();
        let mut second = reader
            .plan_pack_index_reads(&reader.inventory, &cancel)
            .await
            .unwrap();
        assert_eq!(first.len(), 1);
        let (limited, accepted) = tokio::join!(
            reader.load_pack_index_read(first.remove(0), &tight, &cancel),
            reader.load_pack_index_read(second.remove(0), &generous, &cancel),
        );
        reader.runtime.shutdown().await;
        assert!(limited.is_err());
        assert_eq!(accepted.unwrap().len(), 2);
        assert_eq!(
            generous.usage().await.amount(BudgetDimension::FetchedBytes),
            window_size
        );
    }

    #[tokio::test]
    async fn large_batch_lookup_uses_cached_pack_index_locations() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
        let pack_id = MerkleHash::from_hex(&"11".repeat(32)).expect("pack hash");
        let oid = |value: u8| gix_hash::ObjectId::from([value; 20]);
        runtime
            .insert_pack_index(
                crate::runtime::PackIndexCacheKey::new(&identity, pack_id),
                Arc::new(PackIndex {
                    _reservation: None,
                    object_ids: vec![oid(1)],
                    pack_offsets: vec![100],
                    crc32: vec![11],
                    offset_order: vec![0],
                    pack_data_end: 200,
                    pack_checksum: [0; 20],
                    external_delta_bases: Vec::new(),
                    source_bytes: 1,
                }),
            )
            .await;
        let store = Store::new(Arc::new(InMemory::new()));
        let reader = RemoteGitReader::from_pinned(
            store,
            "repository",
            [GitPackInventoryEntry {
                pack_id,
                object_count: 1,
                pack_size: 220,
            }],
            ReaderLimits::default(),
            Arc::clone(&runtime),
            identity.clone(),
            1,
        )
        .expect("reader");
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime);
        let lookups = reader
            .lookup_batch_from_pack_indexes(&[[1; 20]], &budget, &CancellationToken::new())
            .await
            .expect("pack-index lookup");

        assert!(matches!(
            lookups.as_slice(),
            [GitObjectLookup::Hit(GitObjectLocator {
                pack_id: actual_pack,
                location: GitObjectLocation {
                    pack_offset: 100,
                    entry_len: 100,
                    crc32: 11,
                },
                ..
            })] if *actual_pack == pack_id
        ));
    }

    #[tokio::test]
    async fn frontier_admission_limits_index_probe_to_admitted_sources() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
        let admitted_pack = MerkleHash::from_hex(&"11".repeat(32)).expect("admitted pack");
        let unadmitted_pack = MerkleHash::from_hex(&"22".repeat(32)).expect("unadmitted pack");
        let oid = [1; 20];
        runtime
            .insert_pack_index(
                crate::runtime::PackIndexCacheKey::new(&identity, admitted_pack),
                Arc::new(PackIndex {
                    _reservation: None,
                    object_ids: vec![gix_hash::ObjectId::from(oid)],
                    pack_offsets: vec![100],
                    crc32: vec![11],
                    offset_order: vec![0],
                    pack_data_end: 200,
                    pack_checksum: [0; 20],
                    external_delta_bases: Vec::new(),
                    source_bytes: 1,
                }),
            )
            .await;
        let admission = HashMap::from([(oid, vec![admitted_pack])]);
        let sources = SnapshotLookupSources::default()
            .with_inline_locators(HashMap::new())
            .with_preferred_object_admission(admission);
        let reader = RemoteGitReader::from_pinned_with_preferred_pack_indexes(
            Store::new(Arc::new(InMemory::new())),
            "repository",
            [admitted_pack, unadmitted_pack].map(|pack_id| GitPackInventoryEntry {
                pack_id,
                object_count: 1,
                pack_size: 220,
            }),
            sources,
            ReaderLimits::default(),
            Arc::clone(&runtime),
            identity,
            1,
        )
        .expect("reader");
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
        let lookups = reader
            .lookup_batch_for_read(
                &GitObjectLocatorSession::without_catalog(),
                &[oid],
                &budget,
                &CancellationToken::new(),
            )
            .await
            .expect("admitted lookup");

        assert!(matches!(
            lookups.as_slice(),
            [GitObjectLookup::Hit(GitObjectLocator { pack_id, .. })]
                if *pack_id == admitted_pack
        ));
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn pack_index_lookup_prefers_a_self_contained_duplicate() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
        let external_pack = MerkleHash::from_hex(&"11".repeat(32)).expect("pack hash");
        let full_pack = MerkleHash::from_hex(&"22".repeat(32)).expect("pack hash");
        let oid = gix_hash::ObjectId::from([1; 20]);
        for (pack_id, external_delta_bases) in [
            (
                external_pack,
                vec![(oid, gix_hash::ObjectId::from([2; 20]))],
            ),
            (full_pack, Vec::new()),
        ] {
            runtime
                .insert_pack_index(
                    crate::runtime::PackIndexCacheKey::new(&identity, pack_id),
                    Arc::new(PackIndex {
                        _reservation: None,
                        object_ids: vec![oid],
                        pack_offsets: vec![100],
                        crc32: vec![11],
                        offset_order: vec![0],
                        pack_data_end: 200,
                        pack_checksum: [0; 20],
                        external_delta_bases,
                        source_bytes: 1,
                    }),
                )
                .await;
        }
        let reader = RemoteGitReader::from_pinned(
            Store::new(Arc::new(InMemory::new())),
            "repository",
            [external_pack, full_pack].map(|pack_id| GitPackInventoryEntry {
                pack_id,
                object_count: 1,
                pack_size: 220,
            }),
            ReaderLimits::default(),
            Arc::clone(&runtime),
            identity,
            1,
        )
        .expect("reader");
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime);

        let lookups = reader
            .lookup_batch_from_pack_indexes(&[[1; 20]], &budget, &CancellationToken::new())
            .await
            .expect("pack-index lookup");

        assert!(matches!(
            lookups.as_slice(),
            [GitObjectLookup::Hit(GitObjectLocator {
                pack_id,
                metadata: crab_metadata::git_object_locator::GitObjectMetadata {
                    delta_base_oid: None,
                    ..
                },
                ..
            })] if *pack_id == full_pack
        ));
    }

    #[tokio::test]
    async fn exact_pack_reuse_rejects_unproven_external_delta_bases() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
        let pack_id = MerkleHash::from_hex(&"33".repeat(32)).expect("pack hash");
        let object = gix_hash::ObjectId::from([1; 20]);
        let base = gix_hash::ObjectId::from([2; 20]);
        runtime
            .insert_pack_index(
                crate::runtime::PackIndexCacheKey::new(&identity, pack_id),
                Arc::new(PackIndex {
                    _reservation: None,
                    object_ids: vec![object],
                    pack_offsets: vec![100],
                    crc32: vec![11],
                    offset_order: vec![0],
                    pack_data_end: 200,
                    pack_checksum: [7; 20],
                    external_delta_bases: vec![(object, base)],
                    source_bytes: 1,
                }),
            )
            .await;
        let reader = RemoteGitReader::from_pinned(
            Store::new(Arc::new(InMemory::new())),
            "repository",
            [GitPackInventoryEntry {
                pack_id,
                object_count: 1,
                pack_size: 220,
            }],
            ReaderLimits::default(),
            Arc::clone(&runtime),
            identity,
            1,
        )
        .expect("reader");
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
        let cancellation = CancellationToken::new();

        assert_eq!(
            reader
                .pack_checksum_for_exact_objects(pack_id, &[object], &[], &budget, &cancellation)
                .await
                .expect("unproven base check"),
            None
        );
        assert_eq!(
            reader
                .pack_checksum_for_exact_objects(
                    pack_id,
                    &[object],
                    &[base],
                    &budget,
                    &cancellation,
                )
                .await
                .expect("proven base check"),
            Some([7; 20])
        );
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn large_batch_prefers_catalog_and_falls_back_for_catalog_misses() {
        let store: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let pack_id = MerkleHash::from_hex(&"11".repeat(32)).expect("pack hash");
        let pack_index_hash = MerkleHash::from_hex(&"22".repeat(32)).expect("index hash");
        let pack = GitPackLocatorRecord {
            pack_id,
            committed_generation: 1,
            pack_index_hash,
            object_count: 2,
            pack_size: 220,
        };
        let catalog_oid = [1; 20];
        let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
            .await
            .expect("open catalog writer");
        let binding = writer.bind_packs(&[pack]).await.expect("bind pack")[0];
        writer
            .write_locations(
                binding,
                &[GitObjectLocatorEntry {
                    oid: catalog_oid,
                    location: GitObjectLocation {
                        pack_offset: 12,
                        entry_len: 96,
                        crc32: 7,
                    },
                    metadata: Default::default(),
                }],
            )
            .await
            .expect("write catalog row");
        writer.flush_objects().await.expect("flush catalog row");
        writer
            .set_coverage(GitLocatorCoverage {
                generation: pack.committed_generation,
                pack_index_hash,
            })
            .await
            .expect("publish catalog coverage");
        writer.close().await.expect("close catalog writer");

        let session = GitObjectLocatorSession::open(Arc::clone(&store), "org/repo")
            .await
            .expect("open catalog reader");
        assert!(session.is_available());
        assert_eq!(
            session.coverage(),
            Some(GitLocatorCoverage {
                generation: pack.committed_generation,
                pack_index_hash,
            })
        );

        let runtime = Arc::new(RemoteGitRuntime::default());
        let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
        runtime
            .insert_pack_index(
                crate::runtime::PackIndexCacheKey::new(&identity, pack_id),
                Arc::new(PackIndex {
                    _reservation: None,
                    object_ids: vec![gix_hash::ObjectId::from([2; 20])],
                    pack_offsets: vec![100],
                    crc32: vec![11],
                    offset_order: vec![0],
                    pack_data_end: 200,
                    pack_checksum: [0; 20],
                    external_delta_bases: Vec::new(),
                    source_bytes: 1,
                }),
            )
            .await;
        let reader = RemoteGitReader::from_pinned(
            Store::new(Arc::clone(&store)),
            "org/repo",
            [GitPackInventoryEntry {
                pack_id,
                object_count: pack.object_count,
                pack_size: pack.pack_size,
            }],
            ReaderLimits::default(),
            Arc::clone(&runtime),
            identity,
            pack.committed_generation,
        )
        .expect("reader");
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime);
        let catalog_request = vec![catalog_oid; PACK_INDEX_LOOKUP_MIN_OBJECTS];
        let catalog_lookups = reader
            .lookup_batch_for_read(
                &session,
                &catalog_request,
                &budget,
                &CancellationToken::new(),
            )
            .await
            .expect("catalog lookup");
        assert!(
            catalog_lookups
                .iter()
                .all(|lookup| matches!(lookup, GitObjectLookup::Hit(_)))
        );
        let catalog_oids =
            vec![gix_hash::ObjectId::from(catalog_oid); PACK_INDEX_LOOKUP_MIN_OBJECTS];
        let catalog_locators = reader
            .lookup_packed_locators_with_session(
                &session,
                &catalog_oids,
                &budget,
                &CancellationToken::new(),
            )
            .await
            .expect("packed locator lookup");
        assert_eq!(catalog_locators.len(), catalog_oids.len());
        assert!(catalog_locators.iter().all(|locator| {
            locator.pack_id == pack_id
                && locator.location.pack_offset == 12
                && locator.location.entry_len == 96
        }));

        let fallback_request = vec![[2; 20]; PACK_INDEX_LOOKUP_MIN_OBJECTS];
        let fallback_lookups = reader
            .lookup_batch_for_read(
                &session,
                &fallback_request,
                &budget,
                &CancellationToken::new(),
            )
            .await
            .expect("pack-index fallback lookup");
        assert!(
            fallback_lookups
                .iter()
                .all(|lookup| matches!(lookup, GitObjectLookup::Hit(_)))
        );
        session.close().await.expect("close catalog reader");
    }

    #[tokio::test]
    async fn journal_overlay_miss_searches_the_bounded_pack_tail_first() {
        let store: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let base_pack_id = MerkleHash::from_hex(&"11".repeat(32)).expect("base pack hash");
        let tail_pack_id = MerkleHash::from_hex(&"33".repeat(32)).expect("tail pack hash");
        let pack_index_hash = MerkleHash::from_hex(&"22".repeat(32)).expect("index hash");
        let base_pack = GitPackLocatorRecord {
            pack_id: base_pack_id,
            committed_generation: 1,
            pack_index_hash,
            object_count: 1,
            pack_size: 220,
        };
        let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
            .await
            .expect("open catalog writer");
        writer.bind_packs(&[base_pack]).await.expect("bind pack");
        writer
            .set_coverage(GitLocatorCoverage {
                generation: 1,
                pack_index_hash,
            })
            .await
            .expect("publish catalog coverage");
        writer.close().await.expect("close catalog writer");
        let session = GitObjectLocatorSession::open(Arc::clone(&store), "org/repo")
            .await
            .expect("open catalog reader");

        let runtime = Arc::new(RemoteGitRuntime::default());
        let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
        runtime
            .insert_pack_index(
                crate::runtime::PackIndexCacheKey::new(&identity, tail_pack_id),
                Arc::new(PackIndex {
                    _reservation: None,
                    object_ids: vec![gix_hash::ObjectId::from([2; 20])],
                    pack_offsets: vec![100],
                    crc32: vec![11],
                    offset_order: vec![0],
                    pack_data_end: 200,
                    pack_checksum: [0; 20],
                    external_delta_bases: Vec::new(),
                    source_bytes: 1,
                }),
            )
            .await;
        let base_inventory = GitPackInventoryEntry {
            pack_id: base_pack_id,
            object_count: 1,
            pack_size: 220,
        };
        let tail_inventory = GitPackInventoryEntry {
            pack_id: tail_pack_id,
            object_count: 1,
            pack_size: 220,
        };
        let reader = RemoteGitReader::from_pinned_with_preferred_pack_indexes(
            Store::new(Arc::clone(&store)),
            "org/repo",
            [base_inventory, tail_inventory],
            SnapshotLookupSources::default().with_preferred_pack_indexes([tail_inventory]),
            ReaderLimits::default(),
            Arc::clone(&runtime),
            identity.clone(),
            1,
        )
        .expect("reader");
        let budget = OperationBudget::new(crate::OperationLimits::default(), Arc::clone(&runtime));
        let lookups = reader
            .lookup_batch_for_read(&session, &[[2; 20]], &budget, &CancellationToken::new())
            .await
            .expect("tail lookup");

        assert!(matches!(
            lookups.as_slice(),
            [GitObjectLookup::Hit(GitObjectLocator { pack_id, .. })] if *pack_id == tail_pack_id
        ));
        let misses = reader
            .lookup_batch_for_read(&session, &[[4; 20]], &budget, &CancellationToken::new())
            .await
            .expect("catalog and tail miss");
        assert!(matches!(misses.as_slice(), [GitObjectLookup::Miss]));

        let exact_reader = RemoteGitReader::from_pinned_with_preferred_pack_indexes(
            Store::new(Arc::clone(&store)),
            "org/repo",
            [base_inventory],
            SnapshotLookupSources::default().with_preferred_pack_indexes([]),
            ReaderLimits::default(),
            Arc::clone(&runtime),
            identity,
            1,
        )
        .expect("exact catalog reader");
        let exact_misses = exact_reader
            .lookup_batch_for_read(
                &session,
                &vec![[4; 20]; PACK_INDEX_LOOKUP_MIN_OBJECTS],
                &budget,
                &CancellationToken::new(),
            )
            .await
            .expect("exact catalog miss");
        assert!(
            exact_misses
                .iter()
                .all(|lookup| matches!(lookup, GitObjectLookup::Miss))
        );
        session.close().await.expect("close catalog reader");
        runtime.shutdown().await;
    }

    #[test]
    fn collects_each_missing_delta_base_once_across_requested_objects() {
        let oid = |value: u8| gix_hash::ObjectId::from([value; 20]);
        let entry = |value: u8, base: Option<u8>| {
            let base_oid = base.map(oid);
            RemoteGitPackedEntry {
                pack_id: MerkleHash::default(),
                base_locator: base.map(|base| GitObjectLocator {
                    ordinal: 0,
                    pack_id: MerkleHash::default(),
                    location: GitObjectLocation {
                        pack_offset: u64::from(base),
                        entry_len: 1,
                        crc32: 0,
                    },
                    metadata: Default::default(),
                }),
                oid: oid(value),
                pack_offset: u64::from(value),
                header: base_oid.map_or(Header::Blob, |base_id| Header::RefDelta { base_id }),
                decompressed_size: 1,
                header_size: 1,
                base_oid,
                bytes: Bytes::new(),
            }
        };
        let entries = HashMap::from([
            ((MerkleHash::default(), 1), entry(1, Some(2))),
            ((MerkleHash::default(), 2), entry(2, Some(3))),
            ((MerkleHash::default(), 4), entry(4, Some(3))),
        ]);
        let mut visited = HashMap::new();
        let mut missing = Vec::new();
        for requested in [(MerkleHash::default(), 1), (MerkleHash::default(), 4)] {
            collect_missing_delta_bases(
                requested,
                0,
                &entries,
                &HashMap::new(),
                &mut visited,
                &mut missing,
                128,
            )
            .expect("delta dependency walk");
        }

        let mut missing = missing.into_iter().map(|(oid, _)| oid).collect::<Vec<_>>();
        missing.sort_unstable();
        missing.dedup();
        assert_eq!(missing, [oid(3)]);
    }
}
