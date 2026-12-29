#[cfg(test)]
pub(crate) mod deep_delta_tests;
mod delta_plan;
mod edge_batch;
mod edge_entry;
mod index_batch;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::OnceLock;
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
use futures_util::stream::{self, StreamExt, TryStreamExt};
use gix_pack::data::entry::Header;
use object_store::path::Path as ObjectPath;
use sha1::{Digest, Sha1};
use tokio_util::sync::CancellationToken;

use crate::budget::{OperationBudget, PackReadAhead};
use crate::inventory::PackInventory;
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
    /// The objects that a read of the stored one builds first, its own base ahead of
    /// that one's. The list of an object that is stored in full is empty. `None` stands
    /// for a chain of more than eight objects.
    pub chain: Option<Arc<[gix_hash::ObjectId]>>,
}

impl RemoteGitObject {
    /// What a read builds first for a delta of this object.
    fn chain_of_delta(&self) -> Option<Arc<[gix_hash::ObjectId]>> {
        let chain = self.chain.as_deref()?;
        let base = std::iter::once(self.oid);
        (chain.len() < SHORT_CHAIN).then(|| base.chain(chain.iter().copied()).collect())
    }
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
// The longest chain of deltas that an object lists, and that a read of one object builds
// without keeping what lies between. Pushes make no longer ones.
const SHORT_CHAIN: usize = 8;
// Share of the read memory for delta bases that wait for the object cache.
const SPARE_BASE_SHARE: usize = 32;
pub(crate) const SCAN_BLOCK_BYTES: u64 = 64 * 1024;

fn aligned_window(start: u64, end: u64, alignment: u64) -> std::ops::Range<u64> {
    start / alignment * alignment..end.div_ceil(alignment).saturating_mul(alignment)
}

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

/// A part of a response that has room in memory and can be read.
pub(crate) struct AdmittedPart {
    locators: Vec<GitObjectLocator>,
    cached: HashMap<PackedEntryKey, Bytes>,
    is_retained: bool,
    plan: PackedRangePlan,
    room: crate::resident::RoomPermit,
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

/// A pack and the offset of an entry in it.
pub(crate) type PackedEntryKey = (MerkleHash, u64);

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
    /// Whether the pack is known to lack that base.
    pub(crate) has_outside_base: bool,
    pub(crate) bytes: Bytes,
}

/// Authenticated lookup data for a pinned snapshot.
///
/// Callers must validate these against the snapshot before opening a repository.
/// A complete physical index is definitive; unindexed snapshots use inline locators
/// before the placements and packs of the pinned inventory.
#[derive(Default)]
pub struct SnapshotLookupSources {
    pub(crate) pointer_intent_unavailable: bool,
    pub(crate) pointer_catalog: Option<Arc<crab_metadata::capsule_protocol::PointerCatalogLookup>>,
    object_index: Option<Arc<PagedGitObjectIndex>>,
    checkpoint_admission: Option<Arc<LayeredVisibilityReader>>,
    inline_locators: Option<Arc<HashMap<[u8; 20], GitObjectLocator>>>,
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
        manifest: Option<(&str, &crab_metadata::manifests::Manifest)>,
    ) -> Result<()> {
        let Some(index) = &self.object_index else {
            return Ok(());
        };
        if !manifest.is_some_and(|(etag, manifest)| index.matches_binding(layout, etag, manifest)) {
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
    kinds: Option<LazyPackKinds>,
    source_size: u64,
    index: RemoteGitSidecarRange,
    reverse_index: RemoteGitSidecarRange,
}

/// The sidecar with the kinds of a pack's objects, and the bases that it lists.
#[derive(Debug, Clone)]
struct LazyPackKinds {
    range: RemoteGitSidecarRange,
    outside_bases: Vec<gix_hash::ObjectId>,
}

impl RemoteGitPackSource {
    /// Bind the sidecar that tells the kinds of the pack's objects, and the bases that
    /// deltas of the pack need from other packs.
    ///
    /// The sidecar lists these bases too, but nothing reads it before something asks for
    /// a kind. A pack that needs others must never be a complete response, so whoever
    /// binds the sidecar has to name them.
    pub fn with_lazy_kinds(
        mut self,
        range: RemoteGitSidecarRange,
        outside_bases: Vec<gix_hash::ObjectId>,
    ) -> Result<Self> {
        let invalid = || Error::RepositoryState {
            reason: RepositoryStateError::InconsistentGeneration,
        };
        let lazy = self.lazy_index.as_mut().ok_or_else(invalid)?;
        if range.length == 0
            || range
                .offset
                .checked_add(range.length)
                .is_none_or(|end| end > lazy.source_size)
            || blake3::Hash::from_hex(&range.blake3).is_err()
        {
            return Err(invalid());
        }
        lazy.kinds = Some(LazyPackKinds {
            range,
            outside_bases,
        });
        Ok(self)
    }

    pub(crate) fn pack_size(&self) -> u64 {
        self.pack_size
    }

    /// Whether a sidecar tells the kinds of the pack's objects.
    pub(crate) fn tells_kinds(&self) -> bool {
        let lazy = self.lazy_index.as_ref();
        self.kind_metadata.is_some() || lazy.is_some_and(|lazy| lazy.kinds.is_some())
    }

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
                kinds: None,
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
    inventory: Arc<PackInventory>,
    object_index: Option<Arc<PagedGitObjectIndex>>,
    checkpoint_admission: Option<Arc<LayeredVisibilityReader>>,
    inline_locators: Option<Arc<HashMap<[u8; 20], GitObjectLocator>>>,
    /// Unlisted packs that hold the most objects.
    largest_packs: OnceLock<Vec<GitPackInventoryEntry>>,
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
        packs: impl IntoIterator<Item = GitPackInventoryEntry>,
        limits: ReaderLimits,
        runtime: Arc<RemoteGitRuntime>,
        identity: RepositoryIdentity,
        generation: u64,
    ) -> Result<Self> {
        Self::new(
            store,
            repo_prefix,
            PackInventory::of(packs, HashMap::new()),
            SnapshotLookupSources::default(),
            limits,
            runtime,
            identity,
            generation,
        )
    }

    pub(crate) fn new(
        store: Store,
        repo_prefix: impl Into<String>,
        inventory: Arc<PackInventory>,
        lookup_sources: SnapshotLookupSources,
        limits: ReaderLimits,
        runtime: Arc<RemoteGitRuntime>,
        identity: RepositoryIdentity,
        generation: u64,
    ) -> Result<Self> {
        Ok(Self {
            store,
            repo_prefix: repo_prefix.into(),
            inventory,
            object_index: lookup_sources.object_index,
            checkpoint_admission: lookup_sources.checkpoint_admission,
            inline_locators: lookup_sources.inline_locators,
            largest_packs: OnceLock::new(),
            limits: limits.validate()?,
            runtime,
            identity,
            generation,
        })
    }

    fn pack_source(&self, pack_id: &MerkleHash) -> Option<&Arc<RemoteGitPackSource>> {
        self.inventory.source(pack_id)
    }

    /// Tell the kinds of located objects, in their order.
    ///
    /// What a locator does not tell comes from the sidecar of its pack, so this reads one
    /// range per touched pack and no object. `None` stands for a pack without a sidecar.
    pub(crate) async fn object_kinds(
        &self,
        locators: Vec<GitObjectLocator>,
        oids: &[gix_hash::ObjectId],
        concurrency: usize,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Vec<Option<gix_object::Kind>>> {
        use crab_metadata::git_object_locator::GitObjectKind;
        use gix_object::Kind;
        let open = locators
            .iter()
            .filter(|locator| locator.metadata.kind.is_none());
        let packs = open.map(|locator| locator.pack_id).collect::<HashSet<_>>();
        let mut loads = Vec::with_capacity(packs.len());
        for pack_id in packs {
            loads.push(async move {
                let index = self.index_with_kinds(pack_id, budget, cancellation).await?;
                Ok::<_, Error>((pack_id, index))
            });
        }
        let indexes = futures_util::stream::iter(loads)
            .buffer_unordered(concurrency)
            .try_collect::<HashMap<_, _>>()
            .await?;
        let work = size_of_val(locators.as_slice()) as u64;
        let oids = oids.to_vec();
        let find = move || {
            let kinds = locators.iter().zip(&oids).map(|(locator, oid)| {
                if let Some(kind) = locator.metadata.kind {
                    return Ok(Some(match kind {
                        GitObjectKind::Commit => Kind::Commit,
                        GitObjectKind::Tree => Kind::Tree,
                        GitObjectKind::Blob => Kind::Blob,
                        GitObjectKind::Tag => Kind::Tag,
                    }));
                }
                let index = indexes.get(&locator.pack_id).and_then(Option::as_ref);
                index
                    .map(|index| index.kind_at(locator.location.pack_offset, oid))
                    .transpose()
            });
            kinds.collect()
        };
        self.runtime.run_sized(work, cancellation, find).await
    }

    /// Load the index of a pack with the kinds of its objects. Returns `None` if no
    /// sidecar tells them.
    async fn index_with_kinds(
        &self,
        pack_id: MerkleHash,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Option<Arc<PackIndex>>> {
        let source = self
            .pack_source(&pack_id)
            .filter(|source| source.tells_kinds());
        let Some(source) = source else {
            return Ok(None);
        };
        let corrupt = || Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        };
        let index = self.load_pack_index(pack_id, budget, cancellation).await?;
        // The retained Bytes keep their admission charge until the cache drops this
        // index, and a failed or cancelled load is retryable.
        let load = || async {
            let count = index.object_ids.len() as u64;
            let checksum = gix_hash::ObjectId::from(index.pack_checksum);
            let lazy = source.lazy_index.as_ref();
            let lazy = lazy.and_then(|lazy| Some((lazy.source_size, &lazy.kinds.as_ref()?.range)));
            let resident = source.kind_metadata.as_ref();
            let length = lazy
                .map(|(_, range)| range.length)
                .or(resident.map(|bytes| bytes.len() as u64))
                .ok_or_else(corrupt)?;
            if length > crab_git::max_pack_kind_metadata_size(count).ok_or_else(corrupt)? {
                return Err(corrupt());
            }
            let scratch = crab_git::max_pack_kind_metadata_external_bases(length, count)
                .checked_mul(size_of::<(u64, gix_hash::ObjectId)>() as u64)
                .ok_or_else(corrupt)?;
            let reservation = self
                .runtime
                .reserve_bytes(usize_limit(scratch, "resident read bytes")?)
                .await?;
            let decode = move |bytes: Bytes| {
                let _scratch = &reservation;
                crab_git::pack_locator::PackKinds::decode(bytes, checksum, count)
                    .map_err(|_| corrupt())
            };
            let Some((source_size, range)) = lazy else {
                // Copy them. The source's bytes are a part of its whole run, which a cached
                // index would keep in memory.
                let buffer = usize_limit(length, "resident read bytes")?;
                let buffer = self.runtime.reserve_bytes(buffer).await?;
                let bytes = Bytes::copy_from_slice(resident.ok_or_else(corrupt)?);
                let bytes = buffer.bind(bytes)?;
                let decode = move || decode(bytes);
                return self.runtime.run_sized(length, cancellation, decode).await;
            };
            let range = range.clone();
            // One authenticated range per pack.
            read_index_window_from_store(
                &self.store,
                &self.runtime,
                source.path.as_ref().ok_or_else(corrupt)?,
                Some(source_size),
                range.offset..range.offset + range.length,
                budget.read_admission(cancellation.clone()),
                cancellation,
                move |bytes, cancel| {
                    let bytes = verified_lazy_sidecar(&bytes, range.offset, &range, cancel)?;
                    decode(bytes)
                },
            )
            .await
        };
        index.kinds.get_or_try_init(load).await?;
        check_cancelled(cancellation)?;
        Ok(Some(index))
    }

    fn pack_path_range(
        &self,
        pack_id: &MerkleHash,
        start: u64,
        end: u64,
    ) -> Result<(ObjectPath, std::ops::Range<u64>)> {
        let Some(source) = self.pack_source(pack_id) else {
            return Ok((repo_pack_path(&self.repo_prefix, pack_id), start..end));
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
        Ok((path, range))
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
        // Concurrent blob reads in the same scan can miss the same cold
        // block. Wait before checking the cache or reserving origin capacity.
        let mut alignment = crate::runtime::PACK_WINDOW_BYTES;
        let _guard = if read_ahead
            && self.runtime.pack_windows_enabled()
            && let Some(PackReadAhead::Scan(lanes)) = &budget.read_ahead
        {
            alignment = SCAN_BLOCK_BYTES;
            let lane = (start / alignment) as usize % lanes.len();
            Some(tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                guard = lanes[lane].lock() => guard,
            })
        } else {
            None
        };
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
        let mut window = aligned_window(start, end, alignment);
        if read_ahead
            && let Some(PackReadAhead::Directory { pack, offsets }) = &budget.read_ahead
            && pack == pack_id
            && offsets.contains(&start)
        {
            window.end = window.end.max(offsets.end);
        }
        self.read_pack_range_admitted(
            pack_id,
            start..end,
            window,
            maximum,
            budget.read_admission(cancellation.clone()),
            cancellation,
        )
        .await
    }

    async fn read_pack_range_admitted(
        &self,
        pack_id: &MerkleHash,
        range: std::ops::Range<u64>,
        aligned: std::ops::Range<u64>,
        maximum: u64,
        admission: Arc<dyn crab_storage::ReadAdmission>,
        cancellation: &CancellationToken,
    ) -> Result<Bytes> {
        let (start, end) = (range.start, range.end);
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
            .entries()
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
            let window_start = aligned.start;
            let window_end = aligned.end.min(pack_size);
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
        let (path, range) = self.pack_path_range(pack_id, fetch_start, fetch_end)?;
        let store = self.store.clone().with_read_admission(admission);
        let origin_permit = self.runtime.origin_permit(cancellation).await?;
        let bytes = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(Error::Cancelled),
            bytes = store.range_get_immutable(&path, range) => bytes?,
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
        self.metadata_at_locator(session, requested, locator, budget, cancellation)
            .await
    }

    pub(crate) async fn metadata_at_locator(
        &self,
        session: &GitObjectLocatorSession,
        requested: gix_hash::ObjectId,
        locator: GitObjectLocator,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<RemoteGitObjectMetadata> {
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
                result = index.lookup(&store, requested, self.inventory.entries()) => result?,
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
                for (lookup, oid) in lookups.iter().zip(requested) {
                    if matches!(lookup, GitObjectLookup::Miss) {
                        let packs = self.inventory.placements(oid);
                        admitted.extend(packs.map(|pack| (pack.pack_id, *pack)));
                    }
                }
                if !admitted.is_empty() {
                    self.fill_pack_index_misses(
                        &mut lookups,
                        requested,
                        admitted.into_values().collect(),
                        budget,
                        cancellation,
                    )
                    .await?;
                    if !lookups
                        .iter()
                        .any(|lookup| matches!(lookup, GitObjectLookup::Miss))
                    {
                        return Ok(lookups);
                    }
                }
                if let Some(checkpoint) = &self.checkpoint_admission {
                    // A search of the checkpoint's pages costs many times as much
                    // as one of an index in memory.
                    self.fill_from_resident_indexes(&mut lookups, requested, cancellation)
                        .await?;
                    let (positions, missing) = index_batch::misses(&lookups, requested);
                    if missing.is_empty() {
                        return Ok(lookups);
                    }
                    let store = self
                        .store
                        .clone()
                        .with_read_admission(budget.read_admission(cancellation.clone()));
                    let members = tokio::select! {
                        biased;
                        () = cancellation.cancelled() => return Err(Error::Cancelled),
                        members = checkpoint.object_members(&store, &missing) => members?,
                    };
                    let mut admitted = HashMap::new();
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
                        if self.inventory.entries().get(&pack_id) != Some(&pack) {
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
                        admitted.into_values().collect(),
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
                }
                if let Some(preferred) = self.inventory.preferred() {
                    self.fill_pack_index_misses(
                        &mut lookups,
                        requested,
                        preferred.values().copied().collect(),
                        budget,
                        cancellation,
                    )
                    .await?;
                }
                if lookups
                    .iter()
                    .any(|lookup| matches!(lookup, GitObjectLookup::Miss))
                {
                    // A listed pack holds nothing that is still missing.
                    self.fill_pack_index_misses(
                        &mut lookups,
                        requested,
                        self.inventory.unlisted().values().copied().collect(),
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
            if let Some(preferred) = self.inventory.preferred() {
                self.fill_pack_index_misses(
                    &mut lookups,
                    requested,
                    preferred.values().copied().collect(),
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
                self.inventory.packs().copied().collect(),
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
            lookups = session.lookup_batch(requested, self.inventory.entries()) => Ok(lookups?),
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
            self.inventory.packs().copied().collect(),
            budget,
            cancellation,
        )
        .await
    }

    async fn fill_pack_index_misses(
        &self,
        lookups: &mut [GitObjectLookup],
        requested: &[[u8; 20]],
        packs: Vec<GitPackInventoryEntry>,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        let (positions, missing) = index_batch::misses(lookups, requested);
        let found = self
            .lookup_batch_from_selected_pack_indexes(&missing, packs, budget, cancellation)
            .await?;
        for (position, lookup) in positions.into_iter().zip(found) {
            lookups[position] = lookup;
        }
        Ok(())
    }

    async fn lookup_batch_from_selected_pack_indexes(
        &self,
        requested: &[[u8; 20]],
        mut packs: Vec<GitPackInventoryEntry>,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Vec<GitObjectLookup>> {
        if requested.is_empty() {
            return Ok(Vec::new());
        }
        check_cancelled(cancellation)?;
        let mut found = index_batch::BatchLookup::new(requested)?;
        let pack_count = packs.len();
        packs.sort_unstable_by_key(|pack| pack.pack_id);
        // Resident indexes answer most lookups. Read an index only for what they
        // leave open: a push names objects in few of the packs that a view has.
        let mut unread = Vec::new();
        for pack in packs {
            let key = crate::runtime::PackIndexCacheKey::new(&self.identity, pack.pack_id);
            let maximum = self.limits.max_pack_index_bytes;
            match self.runtime.cached_pack_index(&key, maximum).await {
                Some(index) => found.visit(pack.pack_id, &index, cancellation)?,
                None => unread.push(pack),
            }
            if found.is_complete() {
                return Ok(found.into_lookups());
            }
        }
        let reads = self.plan_pack_index_reads(unread, cancellation)?;
        // Keep only a bounded number of source windows alive. Each embedded
        // index retains its own integrity check and per-index admission limit.
        let mut indexes = stream::iter(reads.into_iter().map(|read| async move {
            match self.load_pack_index_read(read, budget, cancellation).await {
                Ok(indexes) => indexes.into_iter().map(Ok).collect::<Vec<_>>(),
                Err(error) => vec![Err(error)],
            }
        }))
        .buffer_unordered(PACK_INDEX_LOAD_CONCURRENCY)
        .flat_map(stream::iter);
        while let Some(result) = indexes.next().await {
            let (pack_id, index) = result?;
            found.visit(pack_id, &index, cancellation)?;
            if found.is_complete() {
                break;
            }
        }
        tracing::debug!(
            locator_lookup_mode = "pack_index",
            requested_objects = requested.len(),
            pack_count,
            "immutable Git pack indexes resolved a large object batch"
        );
        Ok(found.into_lookups())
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

    /// Plan one part of a response, and wait until it has room in memory.
    pub(crate) async fn admit_packed_part(
        &self,
        requested: &[gix_hash::ObjectId],
        locators: Vec<GitObjectLocator>,
        cancellation: &CancellationToken,
    ) -> Result<AdmittedPart> {
        // Fetches of one repository send much of the same recent history. Its entries are
        // small and lie apart, so the ranges that hold them read many times as much.
        let cached = self.runtime.cached_pack_entries(&self.identity, &locators);
        let is_retained = cached.is_some();
        let cached = cached.unwrap_or_default();
        let plan = self.plan_packed_ranges(requested, &locators, &cached)?;
        // An entry keeps the whole range that it was read with.
        let bytes = plan.ranges.iter().map(|range| range.end - range.start);
        let room = self.runtime.packed_room.take(bytes.sum(), cancellation);
        let room = room.await?;
        Ok(AdmittedPart {
            locators,
            cached,
            is_retained,
            plan,
            room,
        })
    }

    /// Read an admitted part in caller order.
    ///
    /// The caller keeps the returned room as long as the entries.
    pub(crate) async fn read_admitted_part(
        &self,
        part: AdmittedPart,
        concurrency: usize,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<(Vec<RemoteGitPackedEntry>, crate::resident::RoomPermit)> {
        let AdmittedPart {
            locators,
            cached,
            is_retained,
            plan,
            room,
        } = part;
        let mut entries = self
            .read_packed_ranges_at_origin(&plan, concurrency, budget, cancellation)
            .await?;
        if is_retained {
            // Packs that are in memory anyway need no second copy.
            let read = entries.iter().filter(|entry| {
                let source = self.pack_source(&entry.pack_id);
                source.is_none_or(|source| source.pack.is_none())
            });
            let read = read.map(|entry| ((entry.pack_id, entry.pack_offset), &entry.bytes));
            self.runtime.cache_pack_entries(&self.identity, read);
        }
        self.parse_cached_entries(&mut entries, cached, &plan, budget, cancellation)
            .await?;
        // Pack generation already requests physical order. Keep a contiguous
        // verified range intact, but restore caller order after concurrent reads.
        if entries.len() == locators.len()
            && entries.iter().zip(&locators).all(|(entry, locator)| {
                entry.pack_id == locator.pack_id
                    && entry.pack_offset == locator.location.pack_offset
            })
        {
            return Ok((entries, room));
        }
        let mut completed = HashMap::with_capacity(locators.len());
        for entry in entries {
            completed.insert((entry.pack_id, entry.pack_offset), entry);
        }
        let entries = locators
            .iter()
            .map(|locator| {
                completed
                    .get(&(locator.pack_id, locator.location.pack_offset))
                    .cloned()
                    .ok_or(Error::InternalInvariant {
                        invariant: "batched packed entry read is missing an object",
                    })
            })
            .collect::<Result<_>>()?;
        Ok((entries, room))
    }

    /// Add `cached` entries of a part to those that it read.
    async fn parse_cached_entries(
        &self,
        entries: &mut Vec<RemoteGitPackedEntry>,
        cached: HashMap<PackedEntryKey, Bytes>,
        plan: &PackedRangePlan,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        if cached.is_empty() {
            return Ok(());
        }
        let bytes = cached.values().map(|bytes| bytes.len() as u64).sum();
        let admission = budget.read_admission(cancellation.clone());
        admission.bytes(bytes).await.map_err(|source| {
            Error::Storage(crab_storage::StorageError::ReadRejected { source })
        })?;
        entries.reserve(cached.len());
        for (key, bytes) in cached {
            let (oid, locator) = plan.selected.get(&key).ok_or(Error::InternalInvariant {
                invariant: "a cached entry belongs to the part that asked for it",
            })?;
            let parsed = self
                .parse_packed_entry(*oid, locator, bytes, &plan.selected, budget, cancellation)
                .await?;
            entries.push(parsed);
        }
        Ok(())
    }

    /// Plan the ranges that hold the requested entries, except for `cached` ones.
    fn plan_packed_ranges(
        &self,
        requested: &[gix_hash::ObjectId],
        locators: &[GitObjectLocator],
        cached: &HashMap<PackedEntryKey, Bytes>,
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
            let key = (locator.pack_id, locator.location.pack_offset);
            if selected
                .insert(key, (oid, locator))
                .is_some_and(|(previous, _)| previous != oid)
            {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::Locator,
                });
            }
            if !cached.contains_key(&key) {
                ready.push((oid, locator));
            }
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
                self.parse_packed_range(range, bytes, &plan.selected, budget, cancellation)
                    .await
            })
            .buffer_unordered(concurrency)
            .collect::<Vec<_>>()
            .await;
        let mut results = results.into_iter();
        let mut entries = results.next().transpose()?.unwrap_or_default();
        entries.reserve(plan.selected.len().saturating_sub(entries.len()));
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
            if end > bytes.len() {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::PackEntry,
                });
            }
            let bytes = bytes.slice(start..end);
            let parsed = self
                .parse_packed_entry(
                    entry.oid,
                    &entry.locator,
                    bytes,
                    selected,
                    budget,
                    cancellation,
                )
                .await?;
            entries.push(parsed);
        }
        Ok(entries)
    }

    /// Check the stored bytes of one entry, and locate its base in the same pack.
    async fn parse_packed_entry(
        &self,
        oid: gix_hash::ObjectId,
        locator: &GitObjectLocator,
        bytes: Bytes,
        selected: &HashMap<PackedEntryKey, (gix_hash::ObjectId, GitObjectLocator)>,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<RemoteGitPackedEntry> {
        let (pack_id, pack_offset) = (locator.pack_id, locator.location.pack_offset);
        self.verify_packed_entry_crc(oid, locator, &bytes).await?;
        let parsed = gix_pack::data::Entry::from_bytes(&bytes, pack_offset, 20)
            .map_err(|source| Error::PackEntry { oid, source })?;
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
        if header_size >= bytes.len() {
            return Err(Error::Corrupt {
                stage: CorruptionStage::PackEntry,
            });
        }
        let local_base = match parsed.header {
            Header::OfsDelta { base_distance } => {
                let base_offset = Header::verified_base_pack_offset(pack_offset, base_distance)
                    .ok_or(Error::Corrupt {
                        stage: CorruptionStage::Delta,
                    })?;
                // Selected authenticated locations need no index reload.
                match selected.get(&(pack_id, base_offset)) {
                    Some(base) => Some(*base),
                    None => {
                        let header = parsed.header;
                        self.local_delta_base(pack_id, pack_offset, header, budget, cancellation)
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
        Ok(RemoteGitPackedEntry {
            pack_id,
            base_locator: local_base.map(|(_, locator)| locator),
            oid,
            pack_offset,
            header: parsed.header,
            decompressed_size: parsed.decompressed_size,
            header_size,
            base_oid,
            has_outside_base: names_outside_base(locator, parsed.header),
            bytes,
        })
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
                .map(|(key, entry)| (*key, entry.header, entry.has_outside_base))
                .collect::<Vec<_>>();
            let pending = !unresolved.is_empty();
            let mut external = Vec::new();
            for (key, header, is_outside) in unresolved {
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
                if is_outside {
                    external.push((key, base_id));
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
                let plan = self.plan_packed_ranges(&oids, &locators, &HashMap::new())?;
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

        // What a delta makes has no known size yet. An entry can also hold more
        // compressed bytes than it makes.
        let size = entries.values().try_fold(0u64, |size, entry| {
            entry.header.as_kind()?;
            size.checked_add(entry.decompressed_size.max(entry.bytes.len() as u64))
        });
        let size = size.unwrap_or(u64::MAX);
        let mut resolver = PackedEntryResolver::new(
            entries,
            cached_bases,
            &requested,
            self.limits,
            self.runtime.resident.clone(),
        );
        let mut objects = Vec::with_capacity(requested.len());
        for requested_chunk in requested.chunks(MATERIALIZE_CHUNK_SIZE) {
            check_cancelled(cancellation)?;
            let requested_chunk = requested_chunk.to_vec();
            let token = cancellation.clone();
            let max_inflated = budget.remaining(BudgetDimension::InflatedBytes).await;
            let (next_resolver, (result, inflated_bytes)) = self
                .runtime
                .run_sized(size, cancellation, move || {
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
        for object in objects.iter().chain(&resolver.spare) {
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
        // The flag tells whether an object is checked, but not in the cache yet.
        let (mut base, mut is_new) = loop {
            check_cancelled(cancellation)?;
            let (oid, locator) = current;
            let physical = (locator.pack_id, locator.location.pack_offset);
            if !delta.ancestors.insert(physical) {
                delta.replan.store(true, Ordering::Release);
                return Err(Error::Corrupt {
                    stage: CorruptionStage::Delta,
                });
            }
            // The last way below checks a full object, and puts it in the cache.
            let is_checked = first_entry.is_none() && delta.root_size_limit.is_none();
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
                    chain: packed.chain,
                };
                if !is_checked {
                    self.verify_read_object(&object, cancellation).await?;
                }
                break (object, !is_checked);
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
                None if names_outside_base(&locator, packed.header) => None,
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
                break (object.as_ref().clone(), false);
            }
            let locator = match local_base {
                Some((_, locator)) => locator,
                None => self.locate(session, base_oid, budget, cancellation).await?,
            };
            current = (base_oid, locator);
            delta.remaining_depth -= 1;
        };
        // The hash of the requested object covers all that it is built from. A check of
        // each step pays off in long chains only, where later reads can start from it.
        let keeps_steps = pending.len() > SHORT_CHAIN;
        while let Some((oid, instructions)) = pending.pop() {
            check_cancelled(cancellation)?;
            if is_new {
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
            let is_checked = keeps_steps || pending.is_empty();
            let chain = base.chain_of_delta();
            let kind = base.kind;
            let base_data = base.data;
            let reservation = self.runtime.resident.reserve(result_size)?;
            let data = self
                .runtime
                .run_sized(result_size as u64, cancellation, move || {
                    let parsed = delta::parse(&instructions, maximum)
                        .map_err(|error| map_delta_error(error, oid))?;
                    let data = delta::apply(&base_data, parsed, || token.is_cancelled())
                        .map_err(|error| map_delta_error(error, oid))?;
                    if is_checked {
                        verify_object(oid, kind, &data)?;
                    }
                    check_cancelled(&token)?;
                    reservation.bind(Bytes::from(data))
                })
                .await?;
            base = GitObject {
                oid,
                kind,
                data,
                chain,
            };
            is_new = is_checked;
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
        // its byte budget to them. A multi-entry miss fetches exactly, except in a
        // scan, whose next batch wants the neighbors. Cached windows can still serve
        // it, and it retains its complete windows.
        let read_ahead =
            range.entries.len() == 1 || matches!(budget.read_ahead, Some(PackReadAhead::Scan(_)));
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
            bytes = store.range_get_immutable(path, start..end) => bytes?,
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
        let size = object.data.len() as u64;
        let object = object.clone();
        let token = cancellation.clone();
        self.runtime
            .run_sized(size, cancellation, move || {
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
        let size = object.data.len() as u64;
        check_limit("decoded object bytes", size, max_object_bytes)?;
        let runtime = Arc::clone(&self.runtime);
        let token = cancellation.clone();
        let verify = move || {
            check_cancelled(&token)?;
            let started = Instant::now();
            let verified = verify_unchanged(&object);
            runtime.metrics().record(crate::MetricObservation {
                kind: crate::MetricKind::CacheVerification,
                value: object.data.len() as u64,
                duration: Some(started.elapsed()),
                outcome: None,
                cache: None,
            });
            verified?;
            check_cancelled(&token)?;
            Ok(object)
        };
        let result = self.runtime.run_sized(size, cancellation, verify).await;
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
                            chain: object.chain.clone(),
                        });
                    }
                    let maximum = shared_budget.remaining(BudgetDimension::FetchedBytes).await;
                    let bytes = reader
                        .read_pack_range_admitted(
                            &locator.pack_id,
                            pack_offset..end,
                            aligned_window(pack_offset, end, crate::runtime::PACK_WINDOW_BYTES),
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
                    let size = inflated_bytes.max(entry_len);
                    let packed = work_runtime
                        .run_sized(size, &shared_cancellation, move || {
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
                                    chain: packed.chain.clone(),
                                }),
                            )
                            .await;
                    }
                    Ok(packed)
                },
            )
            .await?;
        Ok(packed.as_ref().clone())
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
        let size = inflated.max(bytes.len() as u64);
        self.runtime
            .run_sized(size, cancellation, move || {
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
        if let Some(kind) = entry.header.as_kind() {
            // The caller verified the packed CRC. Only deltas need inflation.
            return Ok(EntryDescriptor::Base {
                kind,
                size: entry.decompressed_size,
            });
        }
        check_limit(
            "inflated pack entry bytes",
            entry.decompressed_size,
            max_inflated,
        )?;
        budget
            .charge(BudgetDimension::InflatedBytes, entry.decompressed_size)
            .await?;
        let token = cancellation.clone();
        let resident = self.runtime.resident.clone();
        let size = entry.decompressed_size.max(bytes.len() as u64);
        let descriptor = self
            .runtime
            .run_sized(size, cancellation, move || {
                inspect_delta(oid, pack_offset, bytes, max_inflated, &token, &resident)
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
            self.runtime.discard_pack_bytes().await;
            let start = locator.location.pack_offset;
            let end = start.saturating_add(locator.location.entry_len);
            if let Ok((path, range)) = self.pack_path_range(&locator.pack_id, start, end) {
                self.store.drop_local_blocks(&path, &range);
            }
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
                result = index.lookup(&store, &oids, self.inventory.entries()) => result?,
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
                result = index.entry_in_pack(&store, pack_id, &oid, self.inventory.entries()) => result?,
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
                result = index.entries_at_offsets(&store, &offsets, self.inventory.entries()) => result?,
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

    pub(crate) fn preferred_pack(&self, oid: &gix_hash::ObjectId) -> Option<MerkleHash> {
        let key: &[u8; 20] = oid.as_bytes().try_into().ok()?;
        let mut packs = self.inventory.placements(key).map(|pack| pack.pack_id);
        let first = packs.next()?;
        packs.all(|pack_id| pack_id == first).then_some(first)
    }

    pub(crate) fn response_read_ahead(
        &self,
        oids: &[gix_hash::ObjectId],
        max_response_bytes: u64,
    ) -> Option<PackReadAhead> {
        if !self.inventory.places_objects()
            || !self.runtime.pack_windows_enabled()
            || self.store.cdn_binding().is_some()
        {
            return None;
        }
        // Only a uniquely placed, selected object justifies fetching a body
        // with its index. Never widen a general inventory or metadata probe.
        let mut selected = HashSet::new();
        let mut remaining = self
            .runtime
            .pack_window_retention()
            .min(MAX_COALESCED_SOURCE_EXTRA_BYTES);
        for oid in oids.iter().take(DELTA_PREFETCH_BATCH_SIZE) {
            if let Some(id) = self.preferred_pack(oid)
                && let Some(source) = self.pack_source(&id)
                && source.pack_size <= max_response_bytes
                && let Some(lazy) = &source.lazy_index
                && source.pack_size <= remaining.min(crate::runtime::PACK_WINDOW_BYTES)
                && source.object_offset + source.pack_size == lazy.index.offset
                && selected.insert(id)
            {
                remaining -= source.pack_size;
                if selected.len() == 4096 {
                    break;
                }
            }
        }
        Some(PackReadAhead::Response(Arc::new(selected)))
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
            .entries()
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
            // Budget both the physical range and the subsequent window hit.
            let total = source_size.saturating_add(source.pack_size.saturating_mul(2));
            let response = if let Some(PackReadAhead::Response(ids)) = &budget.read_ahead
                && ids.contains(&pack_id)
                && total <= budget.remaining(BudgetDimension::FetchedBytes).await
                && total
                    <= runtime
                        .resident
                        .maximum()
                        .saturating_sub(runtime.resident.used()) as u64
            {
                Some(self.identity.clone())
            } else {
                None
            };
            let index = runtime
                .clone()
                .load_pack_index_singleflight(
                    cache_key,
                    self.limits.max_pack_index_bytes,
                    response.is_some(),
                    cancellation,
                    budget,
                    move |shared_cancellation, shared_budget| async move {
                        check_cancelled(&shared_cancellation)?;
                        let (index_bytes, kind_metadata) = if let Some(index) = source.index.clone()
                        {
                            shared_budget
                                .charge(BudgetDimension::FetchedBytes, index.len() as u64)
                                .await?;
                            (index, source.kind_metadata.clone())
                        } else if let Some(lazy) = source.lazy_index.clone() {
                            let index = read_embedded_index(
                                &store,
                                &runtime,
                                &source,
                                lazy,
                                pack_id,
                                response,
                                shared_budget,
                                &shared_cancellation,
                            )
                            .await?;
                            (index, None)
                        } else if let Some(lazy) = source.lazy_sidecars.clone() {
                            let path = source.path.clone().ok_or(Error::Corrupt {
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
                            .run_sized(source_size, &shared_cancellation, move || {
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
                false,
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
                        .run_sized(size, &shared_cancellation, move || {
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

    /// Return the checksum of a pack if it holds exactly `object_ids`, with the bases
    /// that its deltas need from outside of it.
    pub(crate) async fn pack_of_exact_objects(
        &self,
        pack_id: MerkleHash,
        object_ids: &[gix_hash::ObjectId],
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Option<([u8; 20], Vec<gix_hash::ObjectId>)>> {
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
        let source = self.pack_source(&pack_id);
        let mut bases = match source.and_then(|source| source.lazy_index.as_ref()) {
            Some(lazy) => match &lazy.kinds {
                Some(kinds) => kinds.outside_bases.clone(),
                // An index that was read alone does not tell what its pack lacks.
                None => return Ok(None),
            },
            None => {
                let bases = index.external_delta_bases.iter();
                bases.map(|(_, base)| *base).collect::<Vec<_>>()
            }
        };
        bases.retain(|base| index.object_ids.binary_search(base).is_err());
        Ok(Some((index.pack_checksum, bases)))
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
        source: Arc<RemoteGitPackSource>,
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
        let stream = if let Some(pack) = source.pack.clone() {
            budget
                .charge(BudgetDimension::FetchedBytes, expected_size)
                .await?;
            stream::once(async move { Ok(pack) }).boxed()
        } else if let Some(PackReadAhead::Response(ids)) = &budget.read_ahead
            && ids.contains(&pack_id)
            && expected_size <= crate::runtime::PACK_WINDOW_BYTES
        {
            // Exact reuse needs the same admitted bytes as entry assembly.
            // Keep the full stream identity and Git trailer checks below.
            let pack = self
                .read_pack_range(&pack_id, 0, expected_size, budget, cancellation, false)
                .await?;
            stream::once(async move { Ok(pack) }).boxed()
        } else {
            let (path, range) = self.pack_path_range(&pack_id, 0, expected_size)?;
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

async fn read_embedded_index(
    store: &Store,
    runtime: &Arc<RemoteGitRuntime>,
    source: &RemoteGitPackSource,
    lazy: LazyPackIndex,
    pack_id: MerkleHash,
    response: Option<RepositoryIdentity>,
    budget: Arc<crate::budget::SharedBudget>,
    cancellation: &CancellationToken,
) -> Result<Bytes> {
    let path = source.path.as_ref().ok_or(Error::Corrupt {
        stage: CorruptionStage::PackIndex,
    })?;
    let size = source.pack_size;
    if let Some(identity) = response {
        let start = source.object_offset;
        let end = lazy.index.offset + lazy.index.length;
        let (index, pack) = read_index_window_from_store(
            store,
            runtime,
            path,
            Some(lazy.source_size),
            start..end,
            budget,
            cancellation,
            move |bytes, cancel| {
                let index = verified_lazy_sidecar(&bytes, start, &lazy.index, cancel)?;
                let pack = bytes.slice(..size as usize);
                if blake3::hash(&pack).to_hex().as_str() != pack_id.to_string() {
                    return Err(Error::Corrupt {
                        stage: CorruptionStage::PackEntry,
                    });
                }
                Ok((index, pack))
            },
        )
        .await?;
        // A cached slice would pin the index past its eviction.
        if let Ok(memory) = runtime.resident.try_reserve(pack.len()) {
            let pack = memory.bind(Bytes::copy_from_slice(&pack))?;
            runtime
                .cache_pack_windows(&identity, pack_id, size, 0, &pack)
                .await;
        }
        return Ok(index);
    }
    read_lazy_range_from_store(
        store,
        runtime,
        path,
        lazy.source_size,
        &lazy.index,
        budget,
        cancellation,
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
                .run_sized(expected, cancellation, move || {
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

/// Bytes between two entries of a pack that one range reads with both.
pub(crate) fn coalesced_gap(before: &GitObjectLocator, after: &GitObjectLocator) -> u64 {
    if before.pack_id != after.pack_id {
        return 0;
    }
    let before = &before.location;
    let end = before.pack_offset.saturating_add(before.entry_len);
    let gap = after.location.pack_offset.saturating_sub(end);
    if gap <= MAX_COALESCED_SOURCE_GAP_BYTES {
        gap
    } else {
        0
    }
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

/// Whether the captured row of an entry tells that its pack lacks the base.
///
/// Such a row needs no pack index. It can also describe an older entry of the same
/// object, so it says nothing about a delta that names its base by an offset.
fn names_outside_base(locator: &GitObjectLocator, header: Header) -> bool {
    matches!(header, Header::RefDelta { .. }) && locator.metadata.delta_base_oid.is_some()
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

/// Decodes each packed entry once, and keeps an object only until its last use.
///
/// A chain of deltas then needs memory for two neighbours at a time, not for all
/// of its objects.
struct PackedEntryResolver {
    entries: HashMap<PackedEntryKey, RemoteGitPackedEntry>,
    /// How many requests and deltas still need an entry's object.
    uses: HashMap<PackedEntryKey, usize>,
    objects: HashMap<PackedEntryKey, GitObject>,
    // Verified OIDs can satisfy dependencies without bypassing validation
    // of a requested packed representation that happens to have the same OID.
    bases: HashMap<gix_hash::ObjectId, GitObject>,
    /// The last used delta bases, for the object cache.
    spare: VecDeque<GitObject>,
    spare_bytes: usize,
    limits: ReaderLimits,
    resident: Arc<crate::resident::ResidentBudget>,
}

/// One step up a chain: a delta, and where its base came from.
struct DeltaStep {
    key: PackedEntryKey,
    entry: RemoteGitPackedEntry,
    /// `None` for a base that was in the cache.
    base: Option<PackedEntryKey>,
}

/// What a resolution may still inflate, and whether anyone waits for it.
struct Inflation<'a> {
    bytes: u64,
    maximum: u64,
    cancellation: &'a CancellationToken,
}

impl PackedEntryResolver {
    fn new(
        entries: HashMap<PackedEntryKey, RemoteGitPackedEntry>,
        bases: HashMap<gix_hash::ObjectId, GitObject>,
        requested: &[PackedEntryKey],
        limits: ReaderLimits,
        resident: Arc<crate::resident::ResidentBudget>,
    ) -> Self {
        let mut uses = HashMap::with_capacity(requested.len());
        for key in requested {
            let mut next = Some(*key);
            while let Some(key) = next {
                let count: &mut usize = uses.entry(key).or_default();
                *count += 1;
                // The rest of its chain is counted once it has a first use.
                let entry = entries.get(&key).filter(|_| *count == 1);
                let entry = entry.filter(|entry| {
                    entry
                        .base_oid
                        .is_some_and(|base| !bases.contains_key(&base))
                });
                let base = entry.and_then(|entry| entry.base_locator);
                next = base.map(|base| (base.pack_id, base.location.pack_offset));
            }
        }
        Self {
            entries,
            uses,
            objects: HashMap::new(),
            bases,
            spare: VecDeque::new(),
            spare_bytes: 0,
            limits,
            resident,
        }
    }

    fn resolve_many(
        &mut self,
        requested: &[PackedEntryKey],
        maximum: u64,
        cancellation: &CancellationToken,
    ) -> (Result<Vec<GitObject>>, u64) {
        let mut inflation = Inflation {
            bytes: 0,
            maximum,
            cancellation,
        };
        let objects = requested.iter();
        let objects = objects.map(|key| self.resolve(*key, &mut inflation));
        (objects.collect(), inflation.bytes)
    }

    fn resolve(
        &mut self,
        requested: PackedEntryKey,
        inflation: &mut Inflation<'_>,
    ) -> Result<GitObject> {
        let corrupt = || Error::Corrupt {
            stage: CorruptionStage::Delta,
        };
        // Walk down to an object that needs no other one.
        let mut steps = Vec::<DeltaStep>::new();
        let mut key = requested;
        let mut object = loop {
            check_cancelled(inflation.cancellation)?;
            if let Some(object) = self.objects.get(&key).cloned() {
                self.use_object(key, &object);
                break object;
            }
            let Some(entry) = self.entries.remove(&key) else {
                if steps.iter().any(|step| step.key == key) {
                    return Err(corrupt());
                }
                return Err(Error::InternalInvariant {
                    invariant: "packed resolver is missing an entry",
                });
            };
            if entry.header.as_kind().is_some() {
                let object = self.inflate(entry, inflation)?;
                self.use_object(key, &object);
                break object;
            }
            if steps.len() >= self.limits.max_delta_depth {
                return Err(Error::LimitExceeded {
                    limit: "delta depth",
                    actual: steps.len().saturating_add(1) as u64,
                    maximum: self.limits.max_delta_depth as u64,
                });
            }
            let base_oid = entry.base_oid.ok_or_else(corrupt)?;
            if let Some(base) = self.bases.get(&base_oid) {
                let base = base.clone();
                steps.push(DeltaStep {
                    key,
                    entry,
                    base: None,
                });
                break base;
            }
            let locator = entry.base_locator.ok_or_else(corrupt)?;
            let base = (locator.pack_id, locator.location.pack_offset);
            steps.push(DeltaStep {
                key,
                entry,
                base: Some(base),
            });
            key = base;
        };
        while let Some(step) = steps.pop() {
            let next = self.apply(step.entry, &object, inflation)?;
            let base = std::mem::replace(&mut object, next);
            if step
                .base
                .is_some_and(|key| !self.objects.contains_key(&key))
            {
                self.keep_spare(base);
            }
            self.use_object(step.key, &object);
        }
        Ok(object)
    }

    /// Count a use of an object, and hold it as long as others follow.
    fn use_object(&mut self, key: PackedEntryKey, object: &GitObject) {
        let uses = self.uses.get_mut(&key).map_or(0, |uses| {
            *uses = uses.saturating_sub(1);
            *uses
        });
        if uses > 0 {
            self.objects.insert(key, object.clone());
        } else {
            self.uses.remove(&key);
            self.objects.remove(&key);
        }
    }

    /// Allocate with `read`, in the memory of the spare objects if no other is left.
    fn allocate<T>(&mut self, read: impl Fn(&Self) -> Result<T>) -> Result<T> {
        match read(self) {
            Err(error) if error.is_short_of_memory() && !self.spare.is_empty() => {
                self.spare.clear();
                self.spare_bytes = 0;
                read(self)
            }
            result => result,
        }
    }

    fn keep_spare(&mut self, object: GitObject) {
        let maximum = self.resident.maximum() / SPARE_BASE_SHARE;
        if object.data.len() > maximum {
            return;
        }
        self.spare_bytes += object.data.len();
        self.spare.push_back(object);
        while self.spare_bytes > maximum {
            let Some(oldest) = self.spare.pop_front() else {
                break;
            };
            self.spare_bytes -= oldest.data.len();
        }
    }

    /// Decode an entry that holds a complete object.
    fn inflate(
        &mut self,
        entry: RemoteGitPackedEntry,
        inflation: &mut Inflation<'_>,
    ) -> Result<GitObject> {
        let oid = entry.oid;
        let packed = self.inflate_entry(entry, inflation)?;
        let kind = packed.header.as_kind().ok_or(Error::Corrupt {
            stage: CorruptionStage::PackEntry,
        })?;
        verify_object(oid, kind, &packed.inflated)?;
        Ok(GitObject {
            oid,
            kind,
            data: packed.inflated,
            chain: packed.chain,
        })
    }

    /// Decode a delta entry with the object that it builds on.
    fn apply(
        &mut self,
        entry: RemoteGitPackedEntry,
        base: &GitObject,
        inflation: &mut Inflation<'_>,
    ) -> Result<GitObject> {
        let oid = entry.oid;
        let packed = self.inflate_entry(entry, inflation)?;
        let maximum = usize_limit(self.limits.max_object_bytes, "decoded object bytes")?;
        let parsed = delta::parse(&packed.inflated, maximum);
        let parsed = parsed.map_err(|error| map_delta_error(error, oid))?;
        inflation.charge(parsed.result_size as u64)?;
        let reservation = self.allocate(|reader| reader.resident.reserve(parsed.result_size))?;
        let data = delta::apply(&base.data, parsed, || inflation.cancellation.is_cancelled());
        let data = data.map_err(|error| map_delta_error(error, oid))?;
        verify_object(oid, base.kind, &data)?;
        Ok(GitObject {
            oid,
            kind: base.kind,
            data: reservation.bind(Bytes::from(data))?,
            chain: base.chain_of_delta(),
        })
    }

    fn inflate_entry(
        &mut self,
        entry: RemoteGitPackedEntry,
        inflation: &mut Inflation<'_>,
    ) -> Result<PackedEntry> {
        inflation.charge(entry.decompressed_size)?;
        self.allocate(|reader| {
            inflate_entry(
                entry.oid,
                entry.pack_offset,
                entry.bytes.clone(),
                reader.limits.max_inflated_entry_bytes,
                reader.limits.max_object_bytes,
                inflation.cancellation,
                &reader.resident,
            )
        })
    }
}

impl Inflation<'_> {
    fn charge(&mut self, bytes: u64) -> Result<()> {
        charge_inflated_bytes(&mut self.bytes, bytes, self.maximum)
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

#[derive(Clone)]
pub(crate) struct PackedEntry {
    pub(crate) header: Header,
    pub(crate) inflated: Bytes,
    /// What [`RemoteGitObject::chain`] tells of a full object, which can come from the
    /// cache.
    pub(crate) chain: Option<Arc<[gix_hash::ObjectId]>>,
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
    /// Kinds of a pack whose sidecar is read apart from its index.
    pub(crate) kinds: tokio::sync::OnceCell<crab_git::pack_locator::PackKinds>,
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
        let sorted_position = self.offset_position(pack_offset).ok_or(Error::Corrupt {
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

    /// Tell the kind of the entry at `pack_offset`, which must hold `oid`. The kinds are
    /// loaded.
    fn kind_at(&self, pack_offset: u64, oid: &gix_hash::ObjectId) -> Result<gix_object::Kind> {
        let kind = || {
            let position = self.offset_position(pack_offset)?;
            let entry = *self.offset_order.get(position)? as usize;
            let is_same = self.object_ids.get(entry) == Some(oid);
            self.kinds.get().filter(|_| is_same)?.at(position)
        };
        kind().ok_or(Error::Corrupt {
            stage: CorruptionStage::PackIndex,
        })
    }

    fn offset_position(&self, pack_offset: u64) -> Option<usize> {
        self.offset_order
            .binary_search_by_key(&pack_offset, |entry_position| {
                self.pack_offsets
                    .get(*entry_position as usize)
                    .copied()
                    .unwrap_or(u64::MAX)
            })
            .ok()
    }

    fn position_at_offset(&self, pack_offset: u64) -> Option<usize> {
        let sorted_position = self.offset_position(pack_offset)?;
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
        chain: Some(Arc::default()),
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

fn inspect_delta(
    oid: gix_hash::ObjectId,
    pack_offset: u64,
    bytes: Bytes,
    max_inflated: u64,
    cancellation: &CancellationToken,
    resident: &Arc<crate::resident::ResidentBudget>,
) -> Result<EntryDescriptor> {
    check_cancelled(cancellation)?;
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
        kinds: tokio::sync::OnceCell::new(),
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

/// Check an object that was verified when it entered the cache.
///
/// That check already ruled out a SHA-1 collision. What damaged the object since then
/// changes any SHA-1, and processors compute one several times faster without the search
/// for collisions.
fn verify_unchanged(object: &GitObject) -> Result<()> {
    let header = gix_object::encode::loose_header(object.kind, object.data.len() as u64);
    let hash = Sha1::new_with_prefix(&header).chain_update(&object.data);
    if hash.finalize().as_slice() == object.oid.as_bytes() {
        return Ok(());
    }
    gix_object::Data::new(&object.data, object.kind, gix_hash::Kind::Sha1)
        .verify_checksum(&object.oid)
        .map(drop)
        .map_err(|source| Error::CacheCorrupt {
            oid: object.oid,
            source,
        })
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
mod object_index_tests;

#[cfg(test)]
pub(crate) mod duplicate_representation_tests;

#[cfg(test)]
mod pack_index_memory_tests;

#[cfg(test)]
mod tests;
