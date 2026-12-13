//! VFS engine: read/write dispatch and copy-on-write promotion.
//!
//! The engine sits between protocol adapters and the lower components
//! (resolver, hydration service, overlay). It dispatches
//! reads to either the overlay backing file or the hydration service,
//! and routes writes through the copy-on-write overlay.
//!
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use dashmap::DashMap;
use tokio::sync::OwnedRwLockWriteGuard;
use tokio::sync::{
    Mutex as AsyncMutex, OwnedMutexGuard, OwnedRwLockReadGuard, RwLock as AsyncRwLock,
};
use tracing::{debug, trace, warn};

use crate::blob::OdbReader;
use crate::blob::{FilePointer, PointerIdentity};
use crate::core::error::{CrabError, Result};
use crate::hydration::{HydrationReadStatsSnapshot, HydrationService};
use crate::resolver::{FuseResolver, OverlayEntry, ResolvedNode, SnapshotView};
use crate::snapshot::{BaseNode, NodeType, SnapshotStore};

#[cfg(feature = "fuse")]
mod open_file;
#[cfg(feature = "fuse")]
pub(crate) use open_file::VfsOpenFile;

// ---------------------------------------------------------------------------
// OverlayWriter trait
// ---------------------------------------------------------------------------

/// Trait for overlay write operations.
pub trait OverlayWriter: Send + Sync {
    /// Look up a single path in the overlay (read side, for checking
    /// whether a file is already promoted).
    fn get(&self, path: &str) -> Option<OverlayEntry>;

    /// Get the local backing file path for an overlay entry.
    /// Returns `None` if the path is not in the overlay.
    fn get_backing_path(&self, path: &str) -> Option<PathBuf>;

    /// Create a new file in the overlay (empty backing file).
    fn create_file(&self, path: &str, mode: u32) -> Result<OverlayEntry>;

    /// Write data to an overlay backing file at the given offset.
    /// The file must already exist in the overlay (via `create_file`
    /// or `promote`).
    fn write_file(&self, path: &str, offset: u64, data: &[u8]) -> Result<usize>;

    /// Promote a base file into the overlay with initial content.
    /// Creates the backing file and writes `content` into it.
    /// `source_oid` records the git blob OID at promotion time for
    /// OID-aware reconciliation.
    fn promote(
        &self,
        path: &str,
        mode: u32,
        content: &[u8],
        source_oid: Option<&str>,
    ) -> Result<OverlayEntry>;

    /// Mark a path as deleted in the overlay.
    fn remove(&self, path: &str) -> Result<()>;

    /// Rename a path in the overlay.
    fn rename(&self, old_path: &str, new_path: &str) -> Result<()>;

    /// Record a metadata-only rename for paths that still live in the
    /// base snapshot. This preserves large-file laziness: unchanged Crab
    /// pointer blobs move in Git, while content is hydrated only if a
    /// later write promotes the file.
    fn rename_base_subtree(&self, entries: &[BaseRenameEntry]) -> Result<()>;

    /// Create a directory in the overlay.
    fn mkdir(&self, path: &str, mode: u32) -> Result<()>;

    /// Remove a directory from the overlay (must be empty).
    fn rmdir(&self, path: &str) -> Result<()>;

    /// Update the modification time of an overlay entry.
    fn set_mtime(&self, path: &str, mtime_ns: i64) -> Result<()>;

    /// Update permission bits of an overlay entry.
    fn set_mode(&self, path: &str, mode: u32) -> Result<()>;

    /// Mutate descriptor content and record its metadata under one publication lease.
    /// A detached file has no path and must not create overlay metadata.
    fn mutate_content(
        &self,
        path: Option<&str>,
        file: &std::fs::File,
        mtime_ns: i64,
        mutation: &mut dyn FnMut(&std::fs::File) -> Result<()>,
    ) -> Result<()>;

    /// Record an overlay entry after the backing file has already been
    /// written to disk (e.g. by streaming promotion). Unlike `promote`,
    /// this does NOT write file content — the caller is responsible for
    /// placing the backing file at `backing_path(path)` before calling.
    fn promote_from_file(
        &self,
        path: &str,
        mode: u32,
        size: u64,
        source_oid: Option<&str>,
    ) -> Result<OverlayEntry>;

    /// Return the final backing file path for a given overlay path.
    fn backing_path_for(&self, path: &str) -> PathBuf;

    /// Create a symlink in the overlay.
    fn create_symlink(&self, path: &str, target: &str, mode: u32) -> Result<OverlayEntry>;

    /// Flush a path's local backing content to stable storage.
    fn sync_path(&self, _path: &str) -> Result<()> {
        Ok(())
    }

    /// Flush overlay metadata needed to rediscover synced content.
    fn checkpoint(&self) -> Result<()> {
        Ok(())
    }
}

/// A base snapshot node moved into a new overlay path without copying content.
#[derive(Debug, Clone)]
pub struct BaseRenameEntry {
    pub old_path: String,
    pub new_path: String,
    pub node_type: NodeType,
    pub mode: u32,
    pub size: u64,
    pub source_oid: Option<String>,
}

// ---------------------------------------------------------------------------
// VfsEngine
// ---------------------------------------------------------------------------

const STALE_READ_LEASE_GENERATION: &str = "stale VFS read lease generation";
const STALE_READ_LEASE_OVERLAY_VIEW: &str = "stale VFS read lease overlay view";
const STALE_READ_LEASE_OVERLAY_FILE: &str = "stale VFS read lease overlay file";
const DEFAULT_READ_SOURCE_CACHE_MAX_ENTRIES: usize = 1024;
const DEFAULT_READ_SOURCE_CACHE_MAX_ESTIMATED_BYTES: usize = 16 * 1024 * 1024;
const MAX_OVERLAY_INVALIDATION_ENTRIES: usize = 4096;

/// Identity of a read source served by the VFS engine.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ReadSourceKey {
    BasePointer {
        generation: i64,
        overlay_version: u64,
        file_hash: PointerIdentity,
        size: u64,
    },
    BaseBlob {
        generation: i64,
        overlay_version: u64,
        object_oid: String,
        known_size: Option<u64>,
    },
    BaseEmpty {
        generation: i64,
        overlay_version: u64,
        path: String,
    },
    OverlayFile {
        path: String,
        overlay_version: u64,
        size: u64,
        mtime_ns: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VfsInvalidation {
    PathChanged {
        path: String,
    },
    SubtreeRemoved {
        path: String,
    },
    SubtreeRenamed {
        old_path: String,
        new_path: String,
    },
    SnapshotGenerationChanged {
        old_generation: Option<i64>,
        new_generation: i64,
    },
    OverlayReset,
}

impl ReadSourceKey {
    /// Known size of this source, if reading it can decide EOF without probing.
    pub fn known_size(&self) -> Option<u64> {
        match self {
            Self::BasePointer { size, .. } | Self::OverlayFile { size, .. } => Some(*size),
            Self::BaseBlob { known_size, .. } => *known_size,
            Self::BaseEmpty { .. } => Some(0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadSourceKind {
    BasePointer,
    BaseBlob,
    BaseEmpty,
    OverlayFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdaptiveReadClass {
    First,
    Sequential,
    Strided,
    Repeated,
    Random,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AdaptiveReadDecision {
    class: AdaptiveReadClass,
    prefetch: Option<AdaptivePrefetch>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdaptivePrefetch {
    NextWindow,
    TargetWindow { offset: u64, size: u32 },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VfsAdaptiveReadMetricsSnapshot {
    pub first: u64,
    pub sequential: u64,
    pub strided: u64,
    pub repeated: u64,
    pub random: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VfsSourceReadMetricsSnapshot {
    pub reads: u64,
    pub bytes: u64,
    pub adaptive: VfsAdaptiveReadMetricsSnapshot,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VfsReadMetricsSnapshot {
    pub open_read_calls: u64,
    pub read_at_calls: u64,
    pub returned_bytes: u64,
    pub stale_generation_rejections: u64,
    pub stale_overlay_view_rejections: u64,
    pub stale_overlay_file_rejections: u64,
    pub source_cache_entries: usize,
    pub source_cache_max_entries: usize,
    pub source_cache_estimated_bytes: usize,
    pub source_cache_max_estimated_bytes: usize,
    pub source_cache_hits: u64,
    pub resolver_calls_avoided: u64,
    pub source_cache_misses: u64,
    pub source_cache_evictions: u64,
    pub source_cache_invalidations: u64,
    pub source_cache_stale_evictions: u64,
    pub invalidation_path_events: u64,
    pub invalidation_subtree_events: u64,
    pub invalidation_rename_events: u64,
    pub invalidation_generation_events: u64,
    pub invalidation_overlay_reset_events: u64,
    pub invalidation_compacted_full_resets: u64,
    pub base_pointer: VfsSourceReadMetricsSnapshot,
    pub base_blob: VfsSourceReadMetricsSnapshot,
    pub base_empty: VfsSourceReadMetricsSnapshot,
    pub overlay_file: VfsSourceReadMetricsSnapshot,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct VfsReadSourceCacheSnapshot {
    entries: usize,
    max_entries: usize,
    estimated_bytes: usize,
    max_estimated_bytes: usize,
    hits: u64,
    resolver_calls_avoided: u64,
    misses: u64,
    evictions: u64,
    invalidations: u64,
    stale_evictions: u64,
}

#[derive(Default)]
struct VfsReadMetrics {
    open_read_calls: AtomicU64,
    read_at_calls: AtomicU64,
    returned_bytes: AtomicU64,
    stale_generation_rejections: AtomicU64,
    stale_overlay_view_rejections: AtomicU64,
    stale_overlay_file_rejections: AtomicU64,
    invalidation_path_events: AtomicU64,
    invalidation_subtree_events: AtomicU64,
    invalidation_rename_events: AtomicU64,
    invalidation_generation_events: AtomicU64,
    invalidation_overlay_reset_events: AtomicU64,
    invalidation_compacted_full_resets: AtomicU64,
    base_pointer: VfsSourceReadMetrics,
    base_blob: VfsSourceReadMetrics,
    base_empty: VfsSourceReadMetrics,
    overlay_file: VfsSourceReadMetrics,
}

#[derive(Default)]
struct VfsSourceReadMetrics {
    reads: AtomicU64,
    bytes: AtomicU64,
    first: AtomicU64,
    sequential: AtomicU64,
    strided: AtomicU64,
    repeated: AtomicU64,
    random: AtomicU64,
}

#[derive(Default)]
struct ReadPatternState {
    cursor: Mutex<Option<ReadPatternCursor>>,
}

#[derive(Debug, Clone, Copy)]
struct ReadPatternCursor {
    offset: u64,
    end: u64,
    size: u32,
    delta: Option<i128>,
}

/// A validated read source opened through the VFS engine.
#[derive(Clone)]
pub struct VfsReadLease {
    key: ReadSourceKey,
    source: Arc<ReadSource>,
    pattern: Arc<ReadPatternState>,
    // A lease can outlive publication and the source cache that first held it.
    _snapshot_view: Option<Arc<SnapshotView>>,
}

impl VfsReadLease {
    fn new(
        key: ReadSourceKey,
        source: ReadSource,
        snapshot_view: Option<Arc<SnapshotView>>,
    ) -> Self {
        Self {
            key,
            source: Arc::new(source),
            pattern: Arc::new(ReadPatternState::default()),
            _snapshot_view: snapshot_view,
        }
    }

    /// Return the content identity that proves what bytes this lease serves.
    pub fn key(&self) -> &ReadSourceKey {
        &self.key
    }

    /// Known size of the leased source, if available.
    pub fn known_size(&self) -> Option<u64> {
        self.key.known_size()
    }

    /// Estimated pool memory used by this lease and its source identity.
    pub fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + std::mem::size_of::<ReadSourceKey>()
            + read_source_key_heap_bytes(&self.key)
            + std::mem::size_of::<ReadSource>()
            + read_source_heap_bytes(self.source.as_ref())
            + std::mem::size_of::<ReadPatternState>()
    }

    pub(crate) async fn pin_staged_file(&self) -> Result<Option<crab_staging::StagedFilePin>> {
        match self.source.as_ref() {
            ReadSource::BasePointer { pointer, .. } => match self
                ._snapshot_view
                .as_ref()
                .and_then(|view| view.hydration.as_ref())
            {
                Some(hydration) => hydration.pin_file(pointer).await,
                None => Ok(None),
            },
            _ => Ok(None),
        }
    }

    fn record_read_pattern(&self, offset: u64, size: u32) -> AdaptiveReadDecision {
        self.pattern.record_read(offset, size)
    }

    fn path(&self) -> &str {
        match self.source.as_ref() {
            ReadSource::BasePointer { path, .. }
            | ReadSource::BaseBlob { path, .. }
            | ReadSource::OverlayFile { path, .. } => path,
            ReadSource::BaseEmpty => match &self.key {
                ReadSourceKey::BaseEmpty { path, .. } => path,
                _ => "",
            },
        }
    }

    #[cfg(test)]
    pub fn for_test(key: ReadSourceKey) -> Self {
        Self::new(key, ReadSource::BaseEmpty, None)
    }
}

#[derive(Debug)]
enum ReadSource {
    BasePointer { path: String, pointer: FilePointer },
    BaseBlob { path: String, oid: String },
    BaseEmpty,
    OverlayFile { path: String, backing: PathBuf },
}

impl ReadSource {
    fn kind(&self) -> ReadSourceKind {
        match self {
            Self::BasePointer { .. } => ReadSourceKind::BasePointer,
            Self::BaseBlob { .. } => ReadSourceKind::BaseBlob,
            Self::BaseEmpty => ReadSourceKind::BaseEmpty,
            Self::OverlayFile { .. } => ReadSourceKind::OverlayFile,
        }
    }
}

impl ReadPatternState {
    fn record_read(&self, offset: u64, size: u32) -> AdaptiveReadDecision {
        let end = offset.saturating_add(u64::from(size));
        let mut cursor = self
            .cursor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (class, prefetch) = match *cursor {
            None => (AdaptiveReadClass::First, None),
            Some(previous) if previous.offset == offset && previous.size == size => {
                (AdaptiveReadClass::Repeated, None)
            }
            Some(previous) if previous.end == offset => (
                AdaptiveReadClass::Sequential,
                Some(AdaptivePrefetch::NextWindow),
            ),
            Some(previous) => {
                let delta = i128::from(offset) - i128::from(previous.offset);
                if delta > 0
                    && previous.delta == Some(delta)
                    && previous.size == size
                    && offset != previous.end
                {
                    (
                        AdaptiveReadClass::Strided,
                        u64::try_from(delta)
                            .ok()
                            .map(|stride| AdaptivePrefetch::TargetWindow {
                                offset: offset.saturating_add(stride),
                                size,
                            }),
                    )
                } else {
                    (AdaptiveReadClass::Random, None)
                }
            }
        };

        let delta = cursor.map(|previous| i128::from(offset) - i128::from(previous.offset));
        *cursor = Some(ReadPatternCursor {
            offset,
            end,
            size,
            delta,
        });
        AdaptiveReadDecision { class, prefetch }
    }
}

impl VfsReadMetrics {
    fn record_open_read(&self) {
        self.open_read_calls.fetch_add(1, Ordering::Relaxed);
    }

    fn record_read_at_call(&self) {
        self.read_at_calls.fetch_add(1, Ordering::Relaxed);
    }

    fn record_stale_generation(&self) {
        self.stale_generation_rejections
            .fetch_add(1, Ordering::Relaxed);
    }

    fn record_stale_overlay_view(&self) {
        self.stale_overlay_view_rejections
            .fetch_add(1, Ordering::Relaxed);
    }

    fn record_stale_overlay_file(&self) {
        self.stale_overlay_file_rejections
            .fetch_add(1, Ordering::Relaxed);
    }

    fn record_invalidation(&self, invalidation: &VfsInvalidation) {
        match invalidation {
            VfsInvalidation::PathChanged { .. } => &self.invalidation_path_events,
            VfsInvalidation::SubtreeRemoved { .. } => &self.invalidation_subtree_events,
            VfsInvalidation::SubtreeRenamed { .. } => &self.invalidation_rename_events,
            VfsInvalidation::SnapshotGenerationChanged { .. } => {
                &self.invalidation_generation_events
            }
            VfsInvalidation::OverlayReset => &self.invalidation_overlay_reset_events,
        }
        .fetch_add(1, Ordering::Relaxed);
    }

    fn record_compacted_full_reset(&self) {
        self.invalidation_compacted_full_resets
            .fetch_add(1, Ordering::Relaxed);
    }

    fn record_read_success(
        &self,
        source: ReadSourceKind,
        class: AdaptiveReadClass,
        returned_bytes: usize,
    ) {
        self.returned_bytes
            .fetch_add(returned_bytes as u64, Ordering::Relaxed);
        self.source(source)
            .record_read_success(class, returned_bytes);
    }

    fn source(&self, source: ReadSourceKind) -> &VfsSourceReadMetrics {
        match source {
            ReadSourceKind::BasePointer => &self.base_pointer,
            ReadSourceKind::BaseBlob => &self.base_blob,
            ReadSourceKind::BaseEmpty => &self.base_empty,
            ReadSourceKind::OverlayFile => &self.overlay_file,
        }
    }

    fn snapshot(&self) -> VfsReadMetricsSnapshot {
        VfsReadMetricsSnapshot {
            open_read_calls: self.open_read_calls.load(Ordering::Relaxed),
            read_at_calls: self.read_at_calls.load(Ordering::Relaxed),
            returned_bytes: self.returned_bytes.load(Ordering::Relaxed),
            stale_generation_rejections: self.stale_generation_rejections.load(Ordering::Relaxed),
            stale_overlay_view_rejections: self
                .stale_overlay_view_rejections
                .load(Ordering::Relaxed),
            stale_overlay_file_rejections: self
                .stale_overlay_file_rejections
                .load(Ordering::Relaxed),
            source_cache_entries: 0,
            source_cache_max_entries: 0,
            source_cache_estimated_bytes: 0,
            source_cache_max_estimated_bytes: 0,
            source_cache_hits: 0,
            resolver_calls_avoided: 0,
            source_cache_misses: 0,
            source_cache_evictions: 0,
            source_cache_invalidations: 0,
            source_cache_stale_evictions: 0,
            invalidation_path_events: self.invalidation_path_events.load(Ordering::Relaxed),
            invalidation_subtree_events: self.invalidation_subtree_events.load(Ordering::Relaxed),
            invalidation_rename_events: self.invalidation_rename_events.load(Ordering::Relaxed),
            invalidation_generation_events: self
                .invalidation_generation_events
                .load(Ordering::Relaxed),
            invalidation_overlay_reset_events: self
                .invalidation_overlay_reset_events
                .load(Ordering::Relaxed),
            invalidation_compacted_full_resets: self
                .invalidation_compacted_full_resets
                .load(Ordering::Relaxed),
            base_pointer: self.base_pointer.snapshot(),
            base_blob: self.base_blob.snapshot(),
            base_empty: self.base_empty.snapshot(),
            overlay_file: self.overlay_file.snapshot(),
        }
    }
}

impl VfsSourceReadMetrics {
    fn record_read_success(&self, class: AdaptiveReadClass, returned_bytes: usize) {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.bytes
            .fetch_add(returned_bytes as u64, Ordering::Relaxed);
        match class {
            AdaptiveReadClass::First => &self.first,
            AdaptiveReadClass::Sequential => &self.sequential,
            AdaptiveReadClass::Strided => &self.strided,
            AdaptiveReadClass::Repeated => &self.repeated,
            AdaptiveReadClass::Random => &self.random,
        }
        .fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self) -> VfsSourceReadMetricsSnapshot {
        VfsSourceReadMetricsSnapshot {
            reads: self.reads.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
            adaptive: VfsAdaptiveReadMetricsSnapshot {
                first: self.first.load(Ordering::Relaxed),
                sequential: self.sequential.load(Ordering::Relaxed),
                strided: self.strided.load(Ordering::Relaxed),
                repeated: self.repeated.load(Ordering::Relaxed),
                random: self.random.load(Ordering::Relaxed),
            },
        }
    }
}

struct VfsReadSourceCache {
    state: Mutex<VfsReadSourceCacheState>,
    max_entries: usize,
    max_estimated_bytes: usize,
}

struct VfsReadSourceCacheState {
    entries: HashMap<String, CachedVfsReadSource>,
    estimated_bytes: usize,
    access_clock: u64,
    hits: u64,
    resolver_calls_avoided: u64,
    misses: u64,
    evictions: u64,
    invalidations: u64,
    stale_evictions: u64,
}

struct CachedVfsReadSource {
    lease: VfsReadLease,
    last_access: u64,
    estimated_bytes: usize,
}

impl VfsReadSourceCache {
    fn new(max_entries: usize, max_estimated_bytes: usize) -> Self {
        Self {
            state: Mutex::new(VfsReadSourceCacheState {
                entries: HashMap::new(),
                estimated_bytes: 0,
                access_clock: 0,
                hits: 0,
                resolver_calls_avoided: 0,
                misses: 0,
                evictions: 0,
                invalidations: 0,
                stale_evictions: 0,
            }),
            max_entries: max_entries.max(1),
            max_estimated_bytes: max_estimated_bytes.max(1),
        }
    }

    fn candidate(&self, path: &str) -> Option<VfsReadLease> {
        let mut state = self.lock_state();
        let last_access = state.next_access();
        let entry = state.entries.get_mut(path)?;
        entry.last_access = last_access;
        Some(entry.lease.clone())
    }

    fn record_hit(&self) {
        let mut state = self.lock_state();
        state.hits = state.hits.saturating_add(1);
        state.resolver_calls_avoided = state.resolver_calls_avoided.saturating_add(1);
    }

    fn record_miss(&self) {
        let mut state = self.lock_state();
        state.misses = state.misses.saturating_add(1);
    }

    fn insert(&self, path: String, lease: VfsReadLease) {
        let mut state = self.lock_state();
        let estimated_bytes = lease.estimated_bytes();
        let last_access = state.next_access();
        if let Some(entry) = state.entries.get_mut(&path) {
            let previous_estimated_bytes = entry.estimated_bytes;
            entry.lease = lease;
            entry.last_access = last_access;
            entry.estimated_bytes = estimated_bytes;
            let _ = entry;
            state.estimated_bytes = state
                .estimated_bytes
                .saturating_sub(previous_estimated_bytes)
                .saturating_add(estimated_bytes);
        } else {
            state.estimated_bytes = state.estimated_bytes.saturating_add(estimated_bytes);
            state.entries.insert(
                path,
                CachedVfsReadSource {
                    lease,
                    last_access,
                    estimated_bytes,
                },
            );
        }
        state.shrink(self.max_entries, self.max_estimated_bytes);
    }

    fn evict_stale(&self, path: &str) {
        let mut state = self.lock_state();
        if state.remove_entry(path, true) {
            state.stale_evictions = state.stale_evictions.saturating_add(1);
        }
    }

    fn invalidate_path(&self, path: &str) {
        let mut state = self.lock_state();
        state.remove_entry(path, false);
        state.invalidations = state.invalidations.saturating_add(1);
    }

    fn invalidate_subtree(&self, path: &str) {
        let mut state = self.lock_state();
        let stale_paths = state
            .entries
            .keys()
            .filter(|entry_path| path_is_at_or_under(entry_path, path))
            .cloned()
            .collect::<Vec<_>>();
        for stale_path in stale_paths {
            state.remove_entry(&stale_path, false);
        }
        state.invalidations = state.invalidations.saturating_add(1);
    }

    fn invalidate_all(&self) {
        let mut state = self.lock_state();
        if !state.entries.is_empty() {
            state.entries.clear();
            state.estimated_bytes = 0;
        }
        state.invalidations = state.invalidations.saturating_add(1);
    }

    fn snapshot(&self) -> VfsReadSourceCacheSnapshot {
        let state = self.lock_state();
        VfsReadSourceCacheSnapshot {
            entries: state.entries.len(),
            max_entries: self.max_entries,
            estimated_bytes: state.estimated_bytes,
            max_estimated_bytes: self.max_estimated_bytes,
            hits: state.hits,
            resolver_calls_avoided: state.resolver_calls_avoided,
            misses: state.misses,
            evictions: state.evictions,
            invalidations: state.invalidations,
            stale_evictions: state.stale_evictions,
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, VfsReadSourceCacheState> {
        self.state.lock().unwrap_or_else(|error| {
            warn!("VFS read source cache mutex was poisoned; recovering");
            error.into_inner()
        })
    }
}

impl VfsReadSourceCacheState {
    fn next_access(&mut self) -> u64 {
        self.access_clock = self.access_clock.saturating_add(1);
        self.access_clock
    }

    fn remove_entry(&mut self, path: &str, count_eviction: bool) -> bool {
        let Some(entry) = self.entries.remove(path) else {
            return false;
        };
        self.estimated_bytes = self.estimated_bytes.saturating_sub(entry.estimated_bytes);
        if count_eviction {
            self.evictions = self.evictions.saturating_add(1);
        }
        true
    }

    fn shrink(&mut self, max_entries: usize, max_estimated_bytes: usize) {
        while self.entries.len() > max_entries || self.estimated_bytes > max_estimated_bytes {
            if self.entries.len() == 1 && self.estimated_bytes > max_estimated_bytes {
                return;
            }
            let Some(evict_path) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_access)
                .map(|(path, _)| path.clone())
            else {
                return;
            };
            self.remove_entry(&evict_path, true);
        }
    }
}

fn read_source_key_heap_bytes(key: &ReadSourceKey) -> usize {
    match key {
        ReadSourceKey::BasePointer { .. } => 0,
        ReadSourceKey::BaseBlob { object_oid, .. } => object_oid.len(),
        ReadSourceKey::BaseEmpty { path, .. } => path.len(),
        ReadSourceKey::OverlayFile { path, .. } => path.len(),
    }
}

fn read_source_heap_bytes(source: &ReadSource) -> usize {
    match source {
        ReadSource::BasePointer { path, .. } => path.len() + std::mem::size_of::<FilePointer>(),
        ReadSource::BaseBlob { path, oid, .. } => path.len() + oid.len(),
        ReadSource::BaseEmpty => 0,
        ReadSource::OverlayFile { path, backing } => {
            path.len() + backing.as_os_str().to_string_lossy().len()
        }
    }
}

/// Read/write dispatch engine for the virtual filesystem.
///
/// Reads check the overlay first (local writes take precedence), then
/// fall back to chunk-level hydration from object storage. Writes go
/// through the copy-on-write overlay: the file is promoted from the
/// base snapshot on first write.
pub struct VfsEngine {
    resolver: Arc<FuseResolver>,
    overlay: Option<Arc<dyn OverlayWriter>>,
    hydration: Arc<HydrationService>,
    mount_catalog: Option<Arc<dyn crate::MountCatalogCapture>>,
    /// ODB reader for small-file blobs stored in git packs.
    /// `None` in tests without a real git directory.
    odb_reader: Option<Arc<OdbReader>>,
    /// Snapshot store for size-backfill after hydration.
    /// `None` in tests without a real snapshot store.
    snapshot: Option<Arc<SnapshotStore>>,
    /// Serializes overlay mutations per path so first-write promotion,
    /// truncate, and rename cannot race on the same backing file.
    overlay_locks: DashMap<String, Arc<AsyncMutex<()>>>,
    /// Drains all overlay mutations while a live overlay reset clears state.
    overlay_reset_gate: Arc<AsyncRwLock<()>>,
    native_writeback_gate: Arc<AsyncRwLock<()>>,
    overlay_reset_epoch: AtomicU64,
    /// Monotonic clock for overlay invalidation events.
    overlay_version: AtomicU64,
    /// Lowest valid read-source version after whole-overlay changes.
    overlay_reset_version: AtomicU64,
    /// Exact-path overlay invalidation versions.
    overlay_path_versions: DashMap<String, u64>,
    /// Subtree overlay invalidation versions.
    overlay_subtree_versions: DashMap<String, u64>,
    read_metrics: VfsReadMetrics,
    read_source_cache: VfsReadSourceCache,
    control_accepting: Mutex<bool>,
    control_tasks: tokio_util::task::TaskTracker,
    control_permits: Arc<tokio::sync::Semaphore>,
    #[cfg(all(test, target_os = "linux", feature = "fuse", feature = "nfs"))]
    writeback_pause: Mutex<std::sync::Weak<crate::test_support::writeback::State>>,
    #[cfg(feature = "fuse")]
    open_files: open_file::OpenFileRegistry,
}

struct OverlayLockSet {
    paths: Vec<String>,
    locks: Vec<Arc<AsyncMutex<()>>>,
}

struct OverlayMutationGuard {
    _guard: OwnedRwLockReadGuard<()>,
}

pub struct OverlayResetGuard<'a> {
    engine: &'a VfsEngine,
    epoch: &'a AtomicU64,
    _guard: (OwnedRwLockWriteGuard<()>, OwnedRwLockWriteGuard<()>),
}

impl Drop for OverlayResetGuard<'_> {
    fn drop(&mut self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.engine
            .apply_invalidation(VfsInvalidation::OverlayReset);
    }
}

impl VfsEngine {
    /// Create a new engine.
    ///
    /// `overlay` may be `None` for a read-only mount. `odb_reader` may be
    /// `None` in tests without a real git directory. `snapshot` may be
    /// `None` in tests; when present, enables size-backfill after ODB reads.
    pub fn new(
        resolver: Arc<FuseResolver>,
        overlay: Option<Arc<dyn OverlayWriter>>,
        hydration: Arc<HydrationService>,
        odb_reader: Option<OdbReader>,
        snapshot: Option<Arc<SnapshotStore>>,
    ) -> Self {
        Self {
            resolver,
            overlay,
            hydration,
            mount_catalog: None,
            odb_reader: odb_reader.map(Arc::new),
            snapshot,
            overlay_locks: DashMap::new(),
            overlay_reset_gate: Arc::new(AsyncRwLock::new(())),
            native_writeback_gate: Arc::new(AsyncRwLock::new(())),
            overlay_reset_epoch: AtomicU64::new(0),
            overlay_version: AtomicU64::new(0),
            overlay_reset_version: AtomicU64::new(0),
            overlay_path_versions: DashMap::new(),
            overlay_subtree_versions: DashMap::new(),
            read_metrics: VfsReadMetrics::default(),
            control_accepting: Mutex::new(true),
            control_tasks: tokio_util::task::TaskTracker::new(),
            control_permits: Arc::new(tokio::sync::Semaphore::new(1)),
            #[cfg(all(test, target_os = "linux", feature = "fuse", feature = "nfs"))]
            writeback_pause: Mutex::new(std::sync::Weak::new()),
            #[cfg(feature = "fuse")]
            open_files: open_file::OpenFileRegistry::default(),
            read_source_cache: VfsReadSourceCache::new(
                DEFAULT_READ_SOURCE_CACHE_MAX_ENTRIES,
                DEFAULT_READ_SOURCE_CACHE_MAX_ESTIMATED_BYTES,
            ),
        }
    }

    pub(crate) fn with_mount_catalog(
        mut self,
        catalog: Option<Arc<dyn crate::MountCatalogCapture>>,
    ) -> Self {
        self.mount_catalog = catalog;
        self
    }

    /// Return true when an error means the caller should reopen a read lease.
    pub fn is_stale_read_lease_error(error: &CrabError) -> bool {
        matches!(
            error,
            CrabError::Internal(message)
                if message == STALE_READ_LEASE_GENERATION
                    || message == STALE_READ_LEASE_OVERLAY_VIEW
                    || message == STALE_READ_LEASE_OVERLAY_FILE
        )
    }

    /// Current overlay view version used to stale read leases and write journal entries.
    #[cfg(feature = "nfs")]
    pub fn overlay_view_version(&self) -> u64 {
        self.overlay_version.load(Ordering::Acquire)
    }

    /// Access the overlay writer, if one is configured.
    /// `None` for read-only mounts.
    pub fn overlay(&self) -> &Option<Arc<dyn OverlayWriter>> {
        &self.overlay
    }

    /// Snapshot shared VFS read counters for mount diagnostics.
    pub fn read_metrics_snapshot(&self) -> VfsReadMetricsSnapshot {
        let mut snapshot = self.read_metrics.snapshot();
        let source_cache = self.read_source_cache.snapshot();
        snapshot.source_cache_entries = source_cache.entries;
        snapshot.source_cache_max_entries = source_cache.max_entries;
        snapshot.source_cache_estimated_bytes = source_cache.estimated_bytes;
        snapshot.source_cache_max_estimated_bytes = source_cache.max_estimated_bytes;
        snapshot.source_cache_hits = source_cache.hits;
        snapshot.resolver_calls_avoided = source_cache.resolver_calls_avoided;
        snapshot.source_cache_misses = source_cache.misses;
        snapshot.source_cache_evictions = source_cache.evictions;
        snapshot.source_cache_invalidations = source_cache.invalidations;
        snapshot.source_cache_stale_evictions = source_cache.stale_evictions;
        snapshot
    }

    /// Clear cached read sources after refresh or mutation changes path meaning.
    pub fn invalidate_read_source_cache(&self) {
        self.apply_invalidation(VfsInvalidation::SnapshotGenerationChanged {
            old_generation: None,
            new_generation: self.resolver.generation(),
        });
    }

    pub(crate) async fn run_control<T: Send + 'static>(
        self: &Arc<Self>,
        operation: impl std::future::Future<Output = Result<T>> + Send + 'static,
    ) -> Result<T> {
        let permit = Arc::clone(&self.control_permits)
            .acquire_owned()
            .await
            .map_err(|_| CrabError::Cancelled)?;
        #[cfg(all(test, target_os = "linux", feature = "fuse", feature = "nfs"))]
        self.observe_control_start();
        let task = {
            let accepting = self
                .control_accepting
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !*accepting {
                return Err(CrabError::Cancelled);
            }
            // The tracked task owns its guards and blocking jobs. Dropping the
            // caller's waiter cannot release a transition while mutation continues.
            self.control_tasks.spawn(async move {
                let _permit = permit;
                operation.await
            })
        };
        task.await.map_err(CrabError::ReadTask)?
    }

    /// Drain admitted Git reads/copies and hydration after backend requests stop.
    ///
    /// Foreground requests remain owned by the backend. Abandoned blocking work,
    /// queued workers and admitted prefetch retain ownership through completion.
    pub async fn shutdown_background(&self) {
        self.drain_controls().await;
        self.request_shutdown();
        if let Some(reader) = &self.odb_reader {
            reader.shutdown().await;
        }
        self.hydration.shutdown().await;
        if let Some(catalog) = &self.mount_catalog
            && let Err(error) = catalog.shutdown().await
        {
            tracing::warn!(%error, "captured-read release failed; claim remains subject to GC retention");
        }
    }

    /// Close read admission and request worker shutdown without waiting for completion.
    pub fn request_shutdown(&self) {
        self.close_control_admission();
        if let Some(reader) = &self.odb_reader {
            reader.request_shutdown();
        }
        self.hydration.request_shutdown();
    }

    pub(crate) async fn drain_controls(&self) {
        self.close_control_admission();
        self.control_tasks.wait().await;
    }

    pub(crate) fn close_control_admission(&self) {
        let mut accepting = self
            .control_accepting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *accepting = false;
        self.control_permits.close();
        self.control_tasks.close();
    }

    /// Snapshot hydration read counters for mount diagnostics.
    pub fn hydration_read_stats_snapshot(&self) -> HydrationReadStatsSnapshot {
        self.hydration.read_stats_snapshot()
    }

    /// Resolve exact attributes from one retained snapshot view.
    pub fn getattr(&self, path: &str) -> Result<(u32, u64, NodeType, i64)> {
        let view = self.resolver.capture_view();
        let node = match self.resolver.resolve_path_in(&view, path)? {
            ResolvedNode::Base(base) => {
                let base = self.classify_unknown_base_node(&view, path, base)?;
                if base.pointer.is_none()
                    && base.size == 0
                    && base.node_type == NodeType::File
                    && base.object_oid.is_some()
                    && self.odb_reader.is_none()
                {
                    return Err(CrabError::Internal(format!(
                        "no ODB reader configured for size lookup of {path}"
                    )));
                }
                ResolvedNode::Base(base)
            }
            node @ ResolvedNode::Overlay(_) => node,
        };
        Ok(view.attributes(&node))
    }

    fn classify_unknown_base_node(
        &self,
        view: &SnapshotView,
        path: &str,
        mut base: BaseNode,
    ) -> Result<BaseNode> {
        if base.node_type != NodeType::File
            || base.size != 0
            || base.pointer.is_some()
            || base.object_oid.is_none()
        {
            return Ok(base);
        }
        let oid = base.object_oid.as_deref().ok_or_else(|| {
            CrabError::Internal(format!(
                "missing OID while classifying fetched blob at {path}"
            ))
        })?;
        let Some(reader) = self.odb_reader.as_ref() else {
            return Ok(base);
        };
        let blob = reader.read_blob(oid)?;
        let reader = view
            .hydration
            .as_ref()
            .and_then(|hydration| hydration.pointer_reader());
        let (size, pointer) = if let Some(snapshot) = &self.snapshot {
            snapshot.update_node_from_blob(view.generation, path, &blob, reader)?
        } else {
            crate::snapshot::classify_blob(&blob, reader)?
        };
        base.size = size;
        base.pointer = pointer;
        Ok(base)
    }

    /// Flush overlay data and metadata for protocols with explicit commit semantics.
    pub fn sync_overlay_path(&self, path: &str) -> Result<()> {
        if let Some(overlay) = &self.overlay {
            overlay.sync_path(path)?;
            overlay.checkpoint()?;
        }
        Ok(())
    }

    /// Flush overlay metadata without requiring a regular backing file.
    pub fn checkpoint_overlay(&self) -> Result<()> {
        if let Some(overlay) = &self.overlay {
            overlay.checkpoint()?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Read
    // -----------------------------------------------------------------------

    /// Open a read lease for a regular file.
    pub fn open_read(&self, path: &str) -> Result<VfsReadLease> {
        self.read_metrics.record_open_read();
        let path = clean_lock_path(path);
        if let Some(lease) = self.cached_read_source(&path)? {
            return Ok(lease);
        }
        let lease = self.open_read_uncached(path.clone())?;
        self.read_source_cache.insert(path, lease.clone());
        Ok(lease)
    }

    fn cached_read_source(&self, path: &str) -> Result<Option<VfsReadLease>> {
        let Some(lease) = self.read_source_cache.candidate(path) else {
            self.read_source_cache.record_miss();
            return Ok(None);
        };
        match self.validate_read_lease(&lease) {
            Ok(()) => {
                self.read_source_cache.record_hit();
                Ok(Some(lease))
            }
            Err(error) if Self::is_stale_read_lease_error(&error) => {
                self.read_source_cache.evict_stale(path);
                self.read_source_cache.record_miss();
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn open_read_uncached(&self, path: String) -> Result<VfsReadLease> {
        let view = self.resolver.capture_view();
        if let Some(ref ov) = self.overlay
            && let Some(backing) = ov.get_backing_path(&path)
        {
            let node = self.resolver.resolve_path_in(&view, &path)?;
            let ResolvedNode::Overlay(entry) = node else {
                return Err(CrabError::Internal(format!(
                    "overlay backing exists for non-overlay path {path}"
                )));
            };
            ensure_readable_file(entry.node_type, &path)?;
            let key = ReadSourceKey::OverlayFile {
                path: path.clone(),
                overlay_version: self.overlay_view_version_for_path(&path),
                size: entry.size,
                mtime_ns: entry.mtime_ns,
            };
            let source = ReadSource::OverlayFile { path, backing };
            return Ok(VfsReadLease::new(key, source, None));
        }

        let node = self.resolver.resolve_path_in(&view, &path)?;
        ensure_readable_file(node.node_type(), &path)?;
        let overlay_version = self.overlay_view_version_for_path(&path);
        match node {
            ResolvedNode::Base(base) => {
                let base = self.classify_unknown_base_node(&view, &path, base)?;
                Ok(self.open_base_read(path, view, overlay_version, base))
            }
            ResolvedNode::Overlay(_) => {
                warn!(
                    path,
                    "overlay entry resolved but no backing path found for read lease"
                );
                Ok(VfsReadLease::new(
                    ReadSourceKey::OverlayFile {
                        overlay_version: self.overlay_view_version_for_path(&path),
                        path,
                        size: 0,
                        mtime_ns: 0,
                    },
                    ReadSource::BaseEmpty,
                    None,
                ))
            }
        }
    }

    fn open_base_read(
        &self,
        path: String,
        view: Arc<SnapshotView>,
        overlay_version: u64,
        base: BaseNode,
    ) -> VfsReadLease {
        let generation = view.generation;
        if let Some(pointer) = base.pointer {
            let key = ReadSourceKey::BasePointer {
                generation,
                overlay_version,
                file_hash: pointer.identity(),
                size: pointer.size(),
            };
            let source = ReadSource::BasePointer { path, pointer };
            return VfsReadLease::new(key, source, Some(view));
        }

        if let Some(oid) = base.object_oid {
            let known_size = (base.size != 0).then_some(base.size);
            let key = ReadSourceKey::BaseBlob {
                generation,
                overlay_version,
                object_oid: oid.clone(),
                known_size,
            };
            let source = ReadSource::BaseBlob { path, oid };
            return VfsReadLease::new(key, source, Some(view));
        }

        VfsReadLease::new(
            ReadSourceKey::BaseEmpty {
                generation,
                overlay_version,
                path,
            },
            ReadSource::BaseEmpty,
            Some(view),
        )
    }

    /// Read bytes from a file at the given offset.
    ///
    /// Overlay files are read from their local backing file. Base files
    /// are hydrated on demand via the hydration service (chunk-level).
    pub async fn read(&self, path: &str, offset: u64, size: u32) -> Result<Bytes> {
        loop {
            let lease = self.open_read(path)?;
            match self.read_at(&lease, offset, size).await {
                Err(error) if Self::is_stale_read_lease_error(&error) => {
                    // A path read owns admission, so reacquire if refresh won
                    // before I/O. Explicit lease callers keep the stale error.
                    tokio::task::yield_now().await;
                }
                result => return result,
            }
        }
    }

    /// Read bytes from a previously opened VFS read lease.
    pub async fn read_at(&self, lease: &VfsReadLease, offset: u64, size: u32) -> Result<Bytes> {
        self.read_metrics.record_read_at_call();
        self.validate_read_lease(lease)?;
        self.read_captured_at(lease, offset, size).await
    }

    async fn read_captured_at(
        &self,
        lease: &VfsReadLease,
        offset: u64,
        size: u32,
    ) -> Result<Bytes> {
        let source_kind = lease.source.kind();
        let read_decision = lease.record_read_pattern(offset, size);
        let read_class = read_decision.class;
        let mut prefetch = None;
        let result = match lease.source.as_ref() {
            ReadSource::BasePointer { path, pointer } => {
                trace!(path, offset, size, "hydrating base file (pointer)");
                let hydration = lease
                    ._snapshot_view
                    .as_ref()
                    .and_then(|view| view.hydration.as_ref())
                    .ok_or_else(|| {
                        CrabError::Internal("pointer read view has no hydration service".into())
                    })?;
                let result = hydration.read_range(pointer, offset, size).await;
                if result.is_ok() {
                    prefetch = read_decision
                        .prefetch
                        .map(|prefetch| (Arc::clone(hydration), pointer.clone(), prefetch));
                }
                result
            }
            ReadSource::BaseBlob { path, oid } => {
                trace!(
                    path,
                    oid = oid.as_str(),
                    offset,
                    size,
                    "reading small file from ODB"
                );
                self.read_captured_git_blob(
                    lease._snapshot_view.as_deref(),
                    oid,
                    Some((offset, size)),
                )
                .await
            }
            ReadSource::BaseEmpty => Ok(Bytes::new()),
            ReadSource::OverlayFile { path, backing } => {
                trace!(path, offset, size, "reading from overlay backing file");
                read_file_range(backing, offset, size)
            }
        };
        if let Ok(bytes) = &result {
            self.read_metrics
                .record_read_success(source_kind, read_class, bytes.len());
        }
        if let Some((hydration, pointer, prefetch)) = prefetch {
            match prefetch {
                AdaptivePrefetch::NextWindow => {
                    hydration.prefetch_next_read_window(pointer, offset, size);
                }
                AdaptivePrefetch::TargetWindow { offset, size } => {
                    hydration.prefetch_read_window(pointer, offset, size);
                }
            }
        }
        result
    }

    async fn read_captured_git_blob(
        &self,
        view: Option<&SnapshotView>,
        oid: &str,
        range: Option<(u64, u32)>,
    ) -> Result<Bytes> {
        let reader = self
            .odb_reader
            .as_ref()
            .ok_or_else(|| CrabError::Internal("no ODB reader for captured Git blob".into()))?;
        let hydration = view.and_then(|view| view.hydration.as_deref());
        if let Some(hydration) = hydration {
            hydration.check_read_authority().await?;
        }
        let data = match range {
            Some((offset, size)) => reader.read_blob_range(oid, offset, size).await?,
            None => reader.read_blob_async(oid).await?,
        };
        // A local cache hit or a completed promisor fetch is a byte proof.
        // Delivery still belongs to the current grant of the captured view.
        if let Some(hydration) = hydration {
            hydration.check_read_authority().await?;
        }
        Ok(data)
    }

    fn validate_read_lease(&self, lease: &VfsReadLease) -> Result<()> {
        match lease.key() {
            ReadSourceKey::BasePointer {
                generation,
                overlay_version,
                ..
            }
            | ReadSourceKey::BaseBlob {
                generation,
                overlay_version,
                ..
            }
            | ReadSourceKey::BaseEmpty {
                generation,
                overlay_version,
                ..
            } => {
                if self.resolver.generation() != *generation {
                    self.read_metrics.record_stale_generation();
                    return Err(CrabError::Internal(STALE_READ_LEASE_GENERATION.into()));
                }
                if self.overlay_view_version_for_path(lease.path()) != *overlay_version {
                    self.read_metrics.record_stale_overlay_view();
                    return Err(CrabError::Internal(STALE_READ_LEASE_OVERLAY_VIEW.into()));
                }
            }
            ReadSourceKey::OverlayFile {
                overlay_version, ..
            } => {
                if self.overlay_view_version_for_path(lease.path()) != *overlay_version {
                    self.read_metrics.record_stale_overlay_file();
                    return Err(CrabError::Internal(STALE_READ_LEASE_OVERLAY_FILE.into()));
                }
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Write
    // -----------------------------------------------------------------------

    /// Write data to a file at the given offset.
    ///
    /// Ensures the file is in the overlay (copy-on-write promotion) before
    /// writing. Returns the number of bytes written.
    pub async fn write(&self, path: &str, offset: u64, data: &[u8]) -> Result<usize> {
        let ov = self.require_overlay()?;
        #[cfg(all(test, target_os = "linux", feature = "fuse", feature = "nfs"))]
        self.pause_writeback().await?;
        let mutation = self.begin_overlay_mutation().await?;
        let lock_set = self.overlay_locks_for(mutation_lock_paths(path));
        let guards = self.acquire_overlay_locks(&lock_set).await;
        let result = async {
            self.ensure_overlay_backing_locked(path, ov).await?;
            ov.write_file(path, offset, data)
        }
        .await;
        drop(guards);
        self.remove_idle_overlay_locks(&lock_set);
        drop(mutation);
        if result.is_ok() {
            self.invalidate_overlay_path(path);
        }
        result
    }

    // -----------------------------------------------------------------------
    // Mutation operations
    // -----------------------------------------------------------------------

    /// Create a new file in the overlay.
    pub async fn create(&self, path: &str, mode: u32) -> Result<OverlayEntry> {
        let ov = self.require_overlay()?;
        let mutation = self.begin_overlay_mutation().await?;
        debug!(path, mode, "create");
        let lock_set = self.overlay_locks_for(mutation_lock_paths(path));
        let guards = self.acquire_overlay_locks(&lock_set).await;
        let result = ov.create_file(path, mode);
        drop(guards);
        self.remove_idle_overlay_locks(&lock_set);
        drop(mutation);
        if result.is_ok() {
            self.invalidate_overlay_path(path);
        }
        result
    }

    /// Create a symlink in the overlay.
    pub async fn create_symlink(
        &self,
        path: &str,
        target: &str,
        mode: u32,
    ) -> Result<OverlayEntry> {
        let ov = self.require_overlay()?;
        let mutation = self.begin_overlay_mutation().await?;
        debug!(path, target, mode, "create_symlink");
        let lock_set = self.overlay_locks_for(mutation_lock_paths(path));
        let guards = self.acquire_overlay_locks(&lock_set).await;
        let result = ov.create_symlink(path, target, mode);
        drop(guards);
        self.remove_idle_overlay_locks(&lock_set);
        drop(mutation);
        if result.is_ok() {
            self.invalidate_overlay_path(path);
        }
        result
    }

    /// Delete a file (mark as deleted in the overlay).
    pub async fn unlink(&self, path: &str) -> Result<()> {
        let ov = self.require_overlay()?;
        let mutation = self.begin_overlay_mutation().await?;
        debug!(path, "unlink");
        let lock_set = self.overlay_locks_for(mutation_lock_paths(path));
        let guards = self.acquire_overlay_locks(&lock_set).await;
        let result = self.unlink_locked(path, ov);
        drop(guards);
        self.remove_idle_overlay_locks(&lock_set);
        drop(mutation);
        if result.is_ok() {
            self.invalidate_overlay_path(path);
        }
        result
    }

    /// Create a directory in the overlay.
    pub async fn mkdir(&self, path: &str, mode: u32) -> Result<()> {
        let ov = self.require_overlay()?;
        let mutation = self.begin_overlay_mutation().await?;
        debug!(path, mode, "mkdir");
        let lock_set = self.overlay_locks_for(mutation_lock_paths(path));
        let guards = self.acquire_overlay_locks(&lock_set).await;
        let result = ov.mkdir(path, mode);
        drop(guards);
        self.remove_idle_overlay_locks(&lock_set);
        drop(mutation);
        if result.is_ok() {
            self.invalidate_overlay_path(path);
        }
        result
    }

    /// Remove a directory from the overlay (must be empty).
    pub async fn rmdir(&self, path: &str) -> Result<()> {
        let ov = self.require_overlay()?;
        let mutation = self.begin_overlay_mutation().await?;
        debug!(path, "rmdir");
        let lock_set = self.overlay_locks_for(mutation_lock_paths(path));
        let guards = self.acquire_overlay_locks(&lock_set).await;
        let result = self.rmdir_locked(path, ov);
        drop(guards);
        self.remove_idle_overlay_locks(&lock_set);
        drop(mutation);
        if result.is_ok() {
            self.invalidate_overlay_subtree(path);
        }
        result
    }

    /// Rename a file or directory in the overlay.
    pub async fn rename(&self, old_path: &str, new_path: &str) -> Result<()> {
        self.rename_entry(old_path, new_path, true).await
    }

    #[cfg(feature = "fuse")]
    pub(crate) async fn rename_no_replace(&self, old_path: &str, new_path: &str) -> Result<()> {
        self.rename_entry(old_path, new_path, false).await
    }

    async fn rename_entry(&self, old_path: &str, new_path: &str, replace: bool) -> Result<()> {
        let ov = self.require_overlay()?;
        let mutation = self.begin_overlay_mutation().await?;
        debug!(old_path, new_path, "rename");
        let old_path = clean_lock_path(old_path);
        let new_path = clean_lock_path(new_path);

        if is_descendant_path(&new_path, &old_path) {
            return Err(CrabError::Forbidden {
                path: format!("cannot rename directory into itself: {old_path} -> {new_path}"),
            });
        }

        let lock_set = self.overlay_locks_for(rename_lock_paths(&old_path, &new_path));
        let guards = self.acquire_overlay_locks(&lock_set).await;
        let result = async {
            let view = self.resolver.capture_view();
            let node = self.resolver.resolve_path_in(&view, &old_path)?;
            // Destination admission shares mutation/path locks with publication
            // and all engine writers; checking in FUSE alone would race refresh.
            if !replace {
                match self.resolver.resolve_path_in(&view, &new_path) {
                    Ok(_) => {
                        return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into());
                    }
                    Err(CrabError::NotFound { .. }) => {}
                    Err(error) => return Err(error),
                }
            }
            if old_path == new_path {
                return Ok(());
            }
            match node {
                ResolvedNode::Base(base) => {
                    let entries =
                        self.base_rename_entries(view.generation, &base, &old_path, &new_path)?;
                    ov.rename_base_subtree(&entries)
                }
                ResolvedNode::Overlay(_) => ov.rename(&old_path, &new_path),
            }
        }
        .await;
        drop(guards);
        self.remove_idle_overlay_locks(&lock_set);
        drop(mutation);
        if result.is_ok() {
            self.invalidate_overlay_rename(&old_path, &new_path);
        }
        result
    }

    /// Update the modification time of a file.
    pub async fn set_mtime(&self, path: &str, mtime_ns: i64) -> Result<()> {
        let ov = self.require_overlay()?;
        let mutation = self.begin_overlay_mutation().await?;
        trace!(path, mtime_ns, "set_mtime");
        let lock_set = self.overlay_locks_for(mutation_lock_paths(path));
        let guards = self.acquire_overlay_locks(&lock_set).await;
        let result = async {
            self.ensure_overlay_locked(path, ov).await?;
            ov.set_mtime(path, mtime_ns)
        }
        .await;
        drop(guards);
        self.remove_idle_overlay_locks(&lock_set);
        drop(mutation);
        if result.is_ok() {
            self.invalidate_overlay_path(path);
        }
        result
    }

    /// Update permission bits for a file or directory.
    pub async fn set_mode(&self, path: &str, mode: u32) -> Result<()> {
        let ov = self.require_overlay()?;
        let mutation = self.begin_overlay_mutation().await?;
        trace!(path, mode, "set_mode");
        let lock_set = self.overlay_locks_for(mutation_lock_paths(path));
        let guards = self.acquire_overlay_locks(&lock_set).await;
        let result = async {
            self.ensure_overlay_locked(path, ov).await?;
            ov.set_mode(path, mode)
        }
        .await;
        drop(guards);
        self.remove_idle_overlay_locks(&lock_set);
        drop(mutation);
        if result.is_ok() {
            self.invalidate_overlay_path(path);
        }
        result
    }

    /// Truncate a file to the given size.
    ///
    /// Ensures the file is in the overlay (copy-on-write promotion if
    /// needed), truncates the backing file via `File::set_len`, and
    /// updates the overlay metadata. `set_len` implements POSIX
    /// `ftruncate` semantics: extending fills with zero bytes,
    /// truncating removes bytes beyond `new_size`.
    pub async fn truncate(&self, path: &str, new_size: u64) -> Result<()> {
        let ov = self.require_overlay()?;
        let mutation = self.begin_overlay_mutation().await?;
        let lock_set = self.overlay_locks_for(mutation_lock_paths(path));
        let guards = self.acquire_overlay_locks(&lock_set).await;
        let result = async {
            if new_size == 0
                && ov.get_backing_path(path).is_none()
                && let ResolvedNode::Base(base) = self.resolver.resolve_path(path)?
            {
                Self::promote_empty_base_file_to_overlay(&base, path, ov)?;
                return Ok(());
            }

            self.ensure_overlay_backing_locked(path, ov).await?;
            let backing = ov
                .get_backing_path(path)
                .ok_or_else(|| CrabError::NotFound { path: path.into() })?;
            let file = std::fs::File::options().write(true).open(&backing)?;
            let now_ns = now_nanos();
            ov.mutate_content(Some(path), &file, now_ns, &mut |file| {
                file.set_len(new_size)?;
                Ok(())
            })?;
            Ok(())
        }
        .await;
        drop(guards);
        self.remove_idle_overlay_locks(&lock_set);
        drop(mutation);
        if result.is_ok() {
            self.invalidate_overlay_path(path);
        }
        result
    }

    // -----------------------------------------------------------------------
    // Symlink support
    // -----------------------------------------------------------------------

    pub(crate) fn symlink_target(&self, path: &str) -> Result<String> {
        let view = self.resolver.capture_view();
        match self.resolver.resolve_path_in(&view, path)? {
            ResolvedNode::Base(base) => {
                let oid = base.object_oid.ok_or_else(|| {
                    CrabError::Internal(format!("symlink has no object identity: {path}"))
                })?;
                self.read_symlink_target(&oid)
            }
            ResolvedNode::Overlay(_) => {
                let backing = self
                    .overlay
                    .as_ref()
                    .and_then(|overlay| overlay.get_backing_path(path))
                    .ok_or_else(|| {
                        CrabError::Internal(format!("symlink has no backing: {path}"))
                    })?;
                Ok(std::fs::read_to_string(backing)?)
            }
        }
    }

    /// Read the target of a symlink stored as a git blob.
    ///
    /// The blob content IS the symlink target path (git stores symlink
    /// targets as-is, no newline stripping needed).
    pub fn read_symlink_target(&self, oid: &str) -> Result<String> {
        if let Some(ref reader) = self.odb_reader {
            let blob = reader.read_blob(oid)?;
            Ok(String::from_utf8_lossy(&blob).into_owned())
        } else {
            Err(CrabError::Internal(
                "no ODB reader for symlink target".into(),
            ))
        }
    }

    pub(crate) async fn read_captured_symlink_target(
        &self,
        view: &SnapshotView,
        oid: &str,
    ) -> Result<String> {
        let blob = self.read_captured_git_blob(Some(view), oid, None).await?;
        Ok(String::from_utf8_lossy(&blob).into_owned())
    }

    // -----------------------------------------------------------------------
    // Speculative prefetch
    // -----------------------------------------------------------------------

    /// Enqueue file children for background hydration at lower priority.
    ///
    /// Called from `opendir` in the FUSE layer. Resolves each path to a
    /// pointer (skipping non-pointer files) and delegates to the hydration
    /// service's `prefetch_dir`.
    pub fn prefetch_dir(&self, paths: &[String]) -> Result<()> {
        let view = self.resolver.capture_view();
        let mut to_prefetch = Vec::new();
        for path in paths {
            if let Ok(ResolvedNode::Base(base)) = self.resolver.resolve_path_in(&view, path)
                && let Some(FilePointer::Crab(pointer)) = base.pointer
            {
                to_prefetch.push((path.clone(), pointer));
            }
        }
        if !to_prefetch.is_empty() {
            let hydration = view.hydration.as_ref().ok_or_else(|| {
                CrabError::Internal("prefetch view has no hydration service".into())
            })?;
            hydration.prefetch_dir(to_prefetch);
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // ensure_overlay — copy-on-write promotion
    // -----------------------------------------------------------------------

    /// Ensure a file is in the overlay, promoting from the base snapshot
    /// if necessary (copy-on-write).
    ///
    /// If the path is already in the overlay, this is a no-op. Otherwise:
    /// - For pointer-backed files: hydrate the full content via the
    ///   hydration service, then write it to the overlay backing file.
    /// - For small git-pack files: read the full blob from the ODB via
    ///   `odb_reader`, then promote to the overlay.
    /// - For directories: no-op (directories don't need content promotion).
    ///
    /// Mirrors artifact-fs's `EnsureCopyOnWrite` pattern.
    pub async fn ensure_overlay(&self, path: &str) -> Result<()> {
        let ov = self.require_overlay()?;
        let mutation = self.begin_overlay_mutation().await?;

        // Already in the overlay? Nothing to do.
        if ov.get(path).is_some() {
            drop(mutation);
            return Ok(());
        }

        let lock_set = self.overlay_locks_for(mutation_lock_paths(path));
        let guards = self.acquire_overlay_locks(&lock_set).await;
        let result = async { self.ensure_overlay_locked(path, ov).await }.await;

        drop(guards);
        self.remove_idle_overlay_locks(&lock_set);
        drop(mutation);
        if result.is_ok() {
            self.invalidate_overlay_path(path);
        }
        result
    }

    async fn ensure_overlay_locked(&self, path: &str, ov: &dyn OverlayWriter) -> Result<()> {
        // Another writer may have completed promotion while we waited.
        if ov.get(path).is_some() {
            return Ok(());
        }

        let view = self.resolver.capture_view();
        let node = self.resolver.resolve_path_in(&view, path)?;
        match node {
            ResolvedNode::Base(base) => self.promote_base_to_overlay(&view, &base, path, ov).await,
            ResolvedNode::Overlay(_) => Ok(()),
        }
    }

    async fn ensure_overlay_backing_locked(
        &self,
        path: &str,
        ov: &dyn OverlayWriter,
    ) -> Result<()> {
        if ov.get_backing_path(path).is_some() {
            return Ok(());
        }

        let view = self.resolver.capture_view();
        let node = self.resolver.resolve_path_in(&view, path)?;
        match node {
            ResolvedNode::Base(base) => self.promote_base_to_overlay(&view, &base, path, ov).await,
            ResolvedNode::Overlay(entry) if entry.node_type == NodeType::Dir => Ok(()),
            ResolvedNode::Overlay(_) => Err(CrabError::NotFound { path: path.into() }),
        }
    }

    fn unlink_locked(&self, path: &str, ov: &dyn OverlayWriter) -> Result<()> {
        let node = self.resolver.resolve_path(path)?;
        if node.node_type() == NodeType::Dir {
            return Err(CrabError::Forbidden {
                path: format!("cannot unlink directory: {path}"),
            });
        }
        ov.remove(path)
    }

    fn rmdir_locked(&self, path: &str, ov: &dyn OverlayWriter) -> Result<()> {
        let node = self.resolver.resolve_path(path)?;
        if node.node_type() != NodeType::Dir {
            return Err(CrabError::NotFound { path: path.into() });
        }
        let children = self.resolver.readdir(path)?;
        if !children.is_empty() {
            return Err(CrabError::Forbidden {
                path: format!("directory not empty: {path}"),
            });
        }
        ov.rmdir(path)
    }

    fn overlay_locks_for<I, P>(&self, paths: I) -> OverlayLockSet
    where
        I: IntoIterator<Item = P>,
        P: AsRef<str>,
    {
        let mut deduped = BTreeSet::new();
        for path in paths {
            deduped.insert(clean_lock_path(path.as_ref()));
        }

        let paths = deduped.into_iter().collect::<Vec<_>>();
        let locks = paths.iter().map(|path| self.overlay_lock(path)).collect();
        OverlayLockSet { paths, locks }
    }

    async fn acquire_overlay_locks(&self, lock_set: &OverlayLockSet) -> Vec<OwnedMutexGuard<()>> {
        let mut guards = Vec::with_capacity(lock_set.locks.len());
        for lock in &lock_set.locks {
            guards.push(lock.clone().lock_owned().await);
        }
        guards
    }

    fn overlay_lock(&self, path: &str) -> Arc<AsyncMutex<()>> {
        self.overlay_locks
            .entry(path.to_owned())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    fn remove_idle_overlay_locks(&self, lock_set: &OverlayLockSet) {
        for (path, lock) in lock_set.paths.iter().zip(&lock_set.locks) {
            self.remove_idle_overlay_lock(path, lock);
        }
    }

    fn remove_idle_overlay_lock(&self, path: &str, lock: &Arc<AsyncMutex<()>>) {
        self.overlay_locks.remove_if(path, |_, current| {
            Arc::ptr_eq(current, lock) && Arc::strong_count(current) == 2
        });
    }

    async fn begin_overlay_mutation(&self) -> Result<OverlayMutationGuard> {
        let epoch = self.overlay_reset_epoch.load(Ordering::Acquire);
        let guard = self.overlay_reset_gate.clone().read_owned().await;
        let current = self.overlay_reset_epoch.load(Ordering::Acquire);
        if epoch != current || !current.is_multiple_of(2) {
            return Err(CrabError::Forbidden {
                path: "overlay reset raced with write operation".into(),
            });
        }
        Ok(OverlayMutationGuard { _guard: guard })
    }

    #[cfg(all(test, target_os = "linux", feature = "fuse", feature = "nfs"))]
    pub(crate) fn pause_next_writeback(&self) -> crate::test_support::writeback::Pause {
        let pause = crate::test_support::writeback::Pause::new();
        *self
            .writeback_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(&pause.state);
        pause
    }

    #[cfg(all(test, target_os = "linux", feature = "fuse", feature = "nfs"))]
    async fn pause_writeback(&self) -> Result<()> {
        let pause = self
            .writeback_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .upgrade();
        if let Some(pause) = pause {
            pause.wait().await?;
        }
        Ok(())
    }

    #[cfg(all(test, target_os = "linux", feature = "fuse", feature = "nfs"))]
    fn observe_control_start(&self) {
        if let Some(pause) = self
            .writeback_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .upgrade()
        {
            pause.control_started.notify_one();
        }
    }

    #[cfg(feature = "fuse")]
    pub(crate) async fn namespace_read(&self) -> OwnedRwLockReadGuard<()> {
        self.overlay_reset_gate.clone().read_owned().await
    }

    pub(crate) async fn begin_native_writeback(&self) -> OwnedRwLockReadGuard<()> {
        self.native_writeback_gate.clone().read_owned().await
    }

    pub(crate) async fn quiesce_overlay(
        &self,
    ) -> (OwnedRwLockWriteGuard<()>, OwnedRwLockWriteGuard<()>) {
        // Entered native WRITEs can still be waiting for inode/namespace locks.
        // Drain them before blocking engine mutations, or they cannot finish.
        let writeback = self.native_writeback_gate.clone().write_owned().await;
        let overlay = self.overlay_reset_gate.clone().write_owned().await;
        (overlay, writeback)
    }

    pub async fn begin_overlay_reset(&self) -> OverlayResetGuard<'_> {
        let guard = self.quiesce_overlay().await;
        let previous = self.overlay_reset_epoch.fetch_add(1, Ordering::AcqRel);
        if !previous.is_multiple_of(2) {
            warn!(epoch = previous, "overlay reset epoch was already active");
        }
        OverlayResetGuard {
            engine: self,
            epoch: &self.overlay_reset_epoch,
            _guard: guard,
        }
    }

    /// Promote a base snapshot node into the overlay.
    async fn promote_base_to_overlay(
        &self,
        view: &SnapshotView,
        base: &BaseNode,
        path: &str,
        ov: &dyn OverlayWriter,
    ) -> Result<()> {
        let base = self.classify_unknown_base_node(view, path, base.clone())?;
        match base.node_type {
            NodeType::Dir => {
                // Directories don't need content promotion.
                trace!(path, "directory — no content promotion needed");
                Ok(())
            }
            NodeType::File => {
                if let Some(ref pointer) = base.pointer {
                    // Large file: stream chunks directly to disk.
                    let source_oid = base_source_oid(&base);
                    debug!(
                        path,
                        size = pointer.size(),
                        "promoting pointer-backed file via streaming"
                    );
                    let hydration = view.hydration.as_ref().ok_or_else(|| {
                        CrabError::Internal(
                            "pointer promotion view has no hydration service".into(),
                        )
                    })?;
                    self.promote_pointer_streaming(
                        hydration,
                        path,
                        pointer,
                        base.mode,
                        source_oid.as_deref(),
                        ov,
                    )
                    .await
                } else if let Some(ref oid) = base.object_oid {
                    // Ordinary Git content uses the same verified bytes as range reads.
                    if let Some(ref reader) = self.odb_reader {
                        debug!(path, oid = oid.as_str(), "promoting verified Git blob");
                        self.promote_from_blob(path, oid, base.mode, reader, ov)
                            .await
                    } else {
                        Err(CrabError::Internal(format!(
                            "no ODB reader configured for small-file promotion of {path}"
                        )))
                    }
                } else {
                    // Empty file (no pointer, no OID).
                    ov.promote(path, base.mode, &[], None)?;
                    Ok(())
                }
            }
            NodeType::Symlink => {
                // Symlinks are metadata-only; promote with empty content.
                ov.promote(path, base.mode, &[], None)?;
                Ok(())
            }
        }
    }

    fn promote_empty_base_file_to_overlay(
        base: &BaseNode,
        path: &str,
        ov: &dyn OverlayWriter,
    ) -> Result<()> {
        if base.node_type != NodeType::File {
            return Err(CrabError::NotFound { path: path.into() });
        }

        // Truncation creates locally owned content, not a disposable copy of
        // the old base. Record ownership atomically with the empty promotion.
        ov.promote(path, base.mode, &[], None)?;
        Ok(())
    }

    fn base_rename_entries(
        &self,
        generation: i64,
        base: &BaseNode,
        old_path: &str,
        new_path: &str,
    ) -> Result<Vec<BaseRenameEntry>> {
        let mut entries = vec![base_rename_entry(base, old_path, new_path)];
        if base.node_type != NodeType::Dir {
            return Ok(entries);
        }

        let snapshot = self.snapshot.as_ref().ok_or_else(|| {
            CrabError::Internal("base directory rename requires a snapshot store".into())
        })?;
        let mut stack = vec![(old_path.to_owned(), new_path.to_owned())];
        while let Some((old_parent, new_parent)) = stack.pop() {
            for child in snapshot.list_children(generation, &old_parent)? {
                let name = child
                    .path
                    .rsplit_once('/')
                    .map_or(child.path.as_str(), |(_, name)| name);
                let moved_path = if new_parent.is_empty() {
                    name.to_owned()
                } else {
                    format!("{new_parent}/{name}")
                };
                entries.push(base_rename_entry(&child, &child.path, &moved_path));
                if child.node_type == NodeType::Dir {
                    stack.push((child.path.clone(), moved_path));
                }
            }
        }
        Ok(entries)
    }

    /// Stream chunks from the hydration service directly to a temp file
    /// on disk, then atomic-rename to the final backing path.
    ///
    /// This avoids buffering the entire file in memory — critical for
    /// large pointer-tracked files (10 GB+).
    async fn promote_pointer_streaming(
        &self,
        hydration: &Arc<HydrationService>,
        path: &str,
        pointer: &FilePointer,
        mode: u32,
        source_oid: Option<&str>,
        ov: &dyn OverlayWriter,
    ) -> Result<()> {
        let backing_final = ov.backing_path_for(path);
        let mut temporary = promotion_file(&backing_final)?;
        if let Some(size) = hydration
            .reconstruct_to_path(pointer, temporary.path())
            .await?
        {
            temporary
                .persist(&backing_final)
                .map_err(|error| CrabError::Io(error.error))?;
            ov.promote_from_file(path, mode, size, source_oid)?;
            return Ok(());
        }
        let FilePointer::Crab(pointer) = pointer else {
            return Err(CrabError::Internal(
                "LFS pointer has no configured reader".into(),
            ));
        };
        let terms = hydration.resolve_terms(pointer)?;
        for term in &terms {
            let chunk = hydration.fetch_chunk(term).await?;
            std::io::Write::write_all(temporary.as_file_mut(), &chunk)?;
        }
        temporary.as_file().sync_all()?;
        temporary
            .persist(&backing_final)
            .map_err(|error| CrabError::Io(error.error))?;
        ov.promote_from_file(path, mode, pointer.size, source_oid)?;
        Ok(())
    }

    async fn promote_from_blob(
        &self,
        path: &str,
        oid: &str,
        mode: u32,
        reader: &Arc<OdbReader>,
        ov: &dyn OverlayWriter,
    ) -> Result<()> {
        let backing_final = ov.backing_path_for(path);
        let temporary = promotion_file(&backing_final)?;
        let (temporary, size) = reader.copy_blob(oid, temporary).await?;
        // Publish without another await: cancellation cannot leave a visible
        // backing file between its installation and overlay metadata recording.
        temporary
            .persist(&backing_final)
            .map_err(|error| CrabError::Io(error.error))?;
        ov.promote_from_file(path, mode, size, Some(oid))?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    /// Return a reference to the overlay, or error if writes are not
    /// supported (read-only mount).
    fn require_overlay(&self) -> Result<&dyn OverlayWriter> {
        self.overlay.as_deref().ok_or_else(|| CrabError::Forbidden {
            path: "write operations require an overlay (read-only mount)".into(),
        })
    }

    fn next_overlay_version(&self) -> u64 {
        self.overlay_version.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn overlay_view_version_for_path(&self, path: &str) -> u64 {
        let path = clean_lock_path(path);
        let mut version = self.overlay_reset_version.load(Ordering::Acquire);
        if let Some(path_version) = self.overlay_path_versions.get(&path) {
            version = version.max(*path_version);
        }
        for ancestor in path_and_ancestors(&path) {
            if let Some(subtree_version) = self.overlay_subtree_versions.get(&ancestor) {
                version = version.max(*subtree_version);
            }
        }
        version
    }

    fn invalidate_overlay_path(&self, path: &str) {
        self.apply_invalidation(VfsInvalidation::PathChanged {
            path: path.to_owned(),
        });
    }

    fn invalidate_overlay_subtree(&self, path: &str) {
        self.apply_invalidation(VfsInvalidation::SubtreeRemoved {
            path: path.to_owned(),
        });
    }

    fn invalidate_overlay_rename(&self, old_path: &str, new_path: &str) {
        self.apply_invalidation(VfsInvalidation::SubtreeRenamed {
            old_path: old_path.to_owned(),
            new_path: new_path.to_owned(),
        });
    }

    pub fn apply_invalidation(&self, invalidation: VfsInvalidation) {
        self.read_metrics.record_invalidation(&invalidation);
        match invalidation {
            VfsInvalidation::PathChanged { path } => {
                trace!(path, "applying VFS path invalidation");
                self.apply_path_invalidation(&path);
            }
            VfsInvalidation::SubtreeRemoved { path } => {
                trace!(path, "applying VFS subtree invalidation");
                self.apply_subtree_invalidation(&path);
            }
            VfsInvalidation::SubtreeRenamed { old_path, new_path } => {
                trace!(old_path, new_path, "applying VFS rename invalidation");
                self.apply_rename_invalidation(&old_path, &new_path);
            }
            VfsInvalidation::SnapshotGenerationChanged {
                old_generation,
                new_generation,
            } => {
                trace!(
                    old_generation = ?old_generation,
                    new_generation,
                    "applying VFS generation invalidation"
                );
                self.invalidate_all_read_sources();
            }
            VfsInvalidation::OverlayReset => {
                trace!("applying VFS overlay reset invalidation");
                self.invalidate_all_read_sources();
            }
        }
    }

    fn apply_path_invalidation(&self, path: &str) {
        let path = clean_lock_path(path);
        let version = self.next_overlay_version();
        self.overlay_path_versions.insert(path.clone(), version);
        self.read_source_cache.invalidate_path(&path);
        self.compact_overlay_invalidation_maps();
    }

    fn apply_subtree_invalidation(&self, path: &str) {
        let path = clean_lock_path(path);
        let version = self.next_overlay_version();
        self.overlay_subtree_versions.insert(path.clone(), version);
        self.read_source_cache.invalidate_subtree(&path);
        self.compact_overlay_invalidation_maps();
    }

    fn apply_rename_invalidation(&self, old_path: &str, new_path: &str) {
        let old_path = clean_lock_path(old_path);
        let new_path = clean_lock_path(new_path);
        let version = self.next_overlay_version();
        self.overlay_subtree_versions
            .insert(old_path.clone(), version);
        self.overlay_subtree_versions
            .insert(new_path.clone(), version);
        self.read_source_cache.invalidate_subtree(&old_path);
        self.read_source_cache.invalidate_subtree(&new_path);
        self.compact_overlay_invalidation_maps();
    }

    fn invalidate_all_read_sources(&self) {
        let version = self.next_overlay_version();
        self.overlay_reset_version.store(version, Ordering::Release);
        self.overlay_path_versions.clear();
        self.overlay_subtree_versions.clear();
        self.read_source_cache.invalidate_all();
    }

    fn compact_overlay_invalidation_maps(&self) {
        if self
            .overlay_path_versions
            .len()
            .saturating_add(self.overlay_subtree_versions.len())
            <= MAX_OVERLAY_INVALIDATION_ENTRIES
        {
            return;
        }

        self.read_metrics.record_compacted_full_reset();
        self.invalidate_all_read_sources();
    }
}

// ---------------------------------------------------------------------------
// File I/O helper
// ---------------------------------------------------------------------------

/// Read a byte range from a local file.
///
/// Returns up to `size` bytes starting at `offset`. If the file is shorter
/// than `offset + size`, returns whatever is available past `offset`.
fn promotion_file(backing_final: &Path) -> Result<tempfile::NamedTempFile> {
    let parent = backing_final
        .parent()
        .ok_or_else(|| CrabError::Internal("overlay backing path has no parent".into()))?;
    std::fs::create_dir_all(parent)?;
    // A cancelled writer can still own pending I/O. Unique temporary paths
    // prevent its late writes from touching a later promotion of the same file.
    Ok(tempfile::NamedTempFile::new_in(parent)?)
}

fn read_file_range(path: &Path, offset: u64, size: u32) -> Result<Bytes> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = std::fs::File::open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CrabError::NotFound {
                path: path.display().to_string(),
            }
        } else {
            CrabError::Io(e)
        }
    })?;

    let metadata = file.metadata()?;
    let file_size = metadata.len();

    if offset >= file_size {
        return Ok(Bytes::new());
    }

    file.seek(SeekFrom::Start(offset))?;

    let available = (file_size - offset).min(u64::from(size));
    let mut buf = vec![0u8; available as usize];
    let n = file.read(&mut buf)?;
    buf.truncate(n);

    Ok(Bytes::from(buf))
}

/// Saturating cast from u64 to u32 (caps at `u32::MAX`).
#[cfg(test)]
fn saturating_u32(v: u64) -> u32 {
    if v > u64::from(u32::MAX) {
        u32::MAX
    } else {
        v as u32
    }
}

/// Current time in nanoseconds since the Unix epoch.
fn now_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i64)
}

fn mutation_lock_paths(path: &str) -> Vec<String> {
    let path = clean_lock_path(path);
    path_and_ancestors(&path)
}

fn rename_lock_paths(old_path: &str, new_path: &str) -> Vec<String> {
    let old_path = clean_lock_path(old_path);
    let new_path = clean_lock_path(new_path);
    let mut paths = path_and_ancestors(&old_path);
    paths.extend(path_and_ancestors(&new_path));
    paths
}

fn path_and_ancestors(path: &str) -> Vec<String> {
    if path.is_empty() {
        return Vec::new();
    }

    let mut paths = Vec::new();
    let mut current = String::new();
    for part in path.split('/') {
        if part.is_empty() {
            continue;
        }
        if !current.is_empty() {
            current.push('/');
        }
        current.push_str(part);
        paths.push(current.clone());
    }
    paths
}

fn clean_lock_path(path: &str) -> String {
    path.trim_matches('/').to_owned()
}

fn is_descendant_path(path: &str, parent: &str) -> bool {
    if parent.is_empty() {
        return !path.is_empty();
    }
    path.strip_prefix(parent)
        .is_some_and(|suffix| suffix.starts_with('/'))
}

fn path_is_at_or_under(path: &str, parent: &str) -> bool {
    path == parent || is_descendant_path(path, parent)
}

fn base_rename_entry(base: &BaseNode, old_path: &str, new_path: &str) -> BaseRenameEntry {
    BaseRenameEntry {
        old_path: old_path.to_owned(),
        new_path: new_path.to_owned(),
        node_type: base.node_type,
        mode: base.mode,
        size: base.size,
        source_oid: base_source_oid(base),
    }
}

fn base_source_oid(base: &BaseNode) -> Option<String> {
    base.object_oid.clone()
}

fn ensure_readable_file(node_type: NodeType, path: &str) -> Result<()> {
    if node_type == NodeType::File {
        return Ok(());
    }
    Err(CrabError::Forbidden {
        path: format!("cannot read non-file path: {path}"),
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
#[expect(
    clippy::panic,
    reason = "test assertions reject unexpected result variants"
)]
mod tests;
