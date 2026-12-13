//! On-demand chunk-level hydration service for the FUSE mount.
//!
//! Manages a priority queue of hydration tasks processed by a configurable
//! worker pool. The key innovation over artifact-fs: hydration operates at
//! chunk granularity (≈64 KiB) rather than whole-blob level, so a `read()`
//! for 1 KB of a 10 GB file fetches only the covering chunks.
//!
//! Workers loop: wait for `work_ready` notification → pop highest-priority
//! task → fetch chunks via Range GET → cache → notify waiters.
//!
//! Inflight dedup ensures concurrent requests for the same chunk share a
//! single network fetch, inspired by artifact-fs's `inflight[T]` pattern.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};

use bytes::{Bytes, BytesMut};
use dashmap::DashMap;
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{Instrument, debug, trace, warn};

use crate::ChunkCache;
use crate::StoreLayout;
use crate::blob::{FilePointer, PointerIdentity};
use crate::core::error::{CrabError, Result};
use crate::data_plane::{FileIndexResolver, ReconstructionTerm, ShardLoader, XorbFetcher};
use crate::memory_cache::MemoryCache;
use crate::verified_set::VerifiedSet;
use crab_cache::LocalCache;
use crab_types::pointer::Pointer;
use crab_xet::xorb::format::MerkleHash;

// ---------------------------------------------------------------------------
// Priority levels
// ---------------------------------------------------------------------------

/// Explicit read — user is blocked waiting for data.
pub const PRIORITY_EXPLICIT_READ: u8 = 0;
/// Bootstrap manifests (Cargo.toml, package.json, go.mod, etc.).
pub const PRIORITY_BOOTSTRAP: u8 = 1;
/// Source code files (.rs, .go, .py, .ts, .js, etc.).
pub const PRIORITY_CODE: u8 = 2;
/// Nearby text files (default for unrecognized extensions).
pub const PRIORITY_NEARBY: u8 = 3;
/// Binary / ML model files (.safetensors, .gguf, .bin, .ckpt, etc.).
pub const PRIORITY_BINARY: u8 = 4;

/// Default number of hydration worker tasks.
const DEFAULT_CONCURRENCY: usize = 4;
/// Remote read path reconstructs at most this much extra data per cache miss.
const READ_THROUGH_WINDOW_SIZE: u64 = 8 * 1024 * 1024;
const MAX_READ_WINDOW_PREFETCH_KEYS: usize = 4096;
const MAX_READ_WINDOW_BYTES: usize = 64 * 1024 * 1024;
const MAX_READ_WINDOW_ENTRIES: usize = 128;

// ---------------------------------------------------------------------------
// HydrationTask
// ---------------------------------------------------------------------------

/// A pending hydration task in the priority queue.
#[derive(Debug, Clone)]
pub struct HydrationTask {
    /// Path of the file being hydrated (for logging / prefetch context).
    pub path: String,
    /// Crab pointer for the file.
    pub pointer: Pointer,
    /// Priority level (lower = higher priority).
    pub priority: u8,
    /// Monotonic sequence number for FIFO ordering within the same priority.
    pub seq: u64,
}

impl Eq for HydrationTask {}

impl PartialEq for HydrationTask {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.seq == other.seq
    }
}

impl Ord for HydrationTask {
    fn cmp(&self, other: &Self) -> Ordering {
        // Lower priority number = higher urgency → should come first.
        // BinaryHeap is a max-heap, so we reverse the priority comparison.
        other
            .priority
            .cmp(&self.priority)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

impl PartialOrd for HydrationTask {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

// ---------------------------------------------------------------------------
// Inflight entry — notify-based dedup without requiring Clone on errors
// ---------------------------------------------------------------------------

/// Tracks an in-progress chunk fetch. Waiters subscribe to the `done`
/// notification and then re-check the cache. If the fetch failed, the
/// entry is removed from the inflight map and waiters retry or fail.
struct InflightEntry {
    /// Notified once the fetch completes (success or failure).
    done: Notify,
    /// Set to `true` when the fetch succeeded and the chunk is in cache.
    success: Mutex<Option<bool>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ReadWindowKey {
    authority: Option<[u8; 32]>,
    file_hash: PointerIdentity,
    start: u64,
    end: u64,
}

struct ReadWindowInflight {
    lock: Arc<AsyncMutex<()>>,
    readers: usize,
}

struct ReadWindowClaim<'a> {
    inflight: &'a DashMap<ReadWindowKey, ReadWindowInflight>,
    key: ReadWindowKey,
    lock: Arc<AsyncMutex<()>>,
}

impl<'a> ReadWindowClaim<'a> {
    fn new(
        inflight: &'a DashMap<ReadWindowKey, ReadWindowInflight>,
        key: ReadWindowKey,
    ) -> (Self, bool) {
        use dashmap::mapref::entry::Entry;
        let (lock, joined) = match inflight.entry(key) {
            Entry::Occupied(mut occupied) => {
                let entry = occupied.get_mut();
                entry.readers += 1;
                (Arc::clone(&entry.lock), true)
            }
            Entry::Vacant(vacant) => {
                let lock = Arc::new(AsyncMutex::new(()));
                vacant.insert(ReadWindowInflight {
                    lock: Arc::clone(&lock),
                    readers: 1,
                });
                (lock, false)
            }
        };
        (
            Self {
                inflight,
                key,
                lock,
            },
            joined,
        )
    }
}

impl Drop for ReadWindowClaim<'_> {
    fn drop(&mut self) {
        use dashmap::mapref::entry::Entry;
        let Entry::Occupied(mut occupied) = self.inflight.entry(self.key) else {
            return;
        };
        let entry = occupied.get_mut();
        if !Arc::ptr_eq(&entry.lock, &self.lock) {
            return;
        }
        // Count retiring requests under the map lock. Arc strong counts can
        // still include another claim whose destructor has released that lock.
        entry.readers -= 1;
        if entry.readers == 0 {
            occupied.remove();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReadWindow {
    request_start: u64,
    request_end: u64,
    window_start: u64,
    window_end: u64,
}

#[derive(Default)]
struct HydrationReadStats {
    read_range_requests: AtomicU64,
    read_range_requested_bytes: AtomicU64,
    read_range_returned_bytes: AtomicU64,
    read_window_cache_hits: AtomicU64,
    read_window_cache_misses: AtomicU64,
    read_window_inflight_waits: AtomicU64,
    read_window_remote_fetches: AtomicU64,
    read_window_remote_bytes: AtomicU64,
    read_window_prefetch_requests: AtomicU64,
    read_window_prefetch_scheduled: AtomicU64,
    read_window_prefetch_skipped: AtomicU64,
    read_window_prefetch_errors: AtomicU64,
    chunk_cache_hits: AtomicU64,
    chunk_cache_misses: AtomicU64,
    chunk_inflight_waits: AtomicU64,
    chunk_remote_fetches: AtomicU64,
    chunk_remote_bytes: AtomicU64,
}

/// Snapshot of hydration read-path pressure and remote bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HydrationReadStatsSnapshot {
    pub read_range_requests: u64,
    pub read_range_requested_bytes: u64,
    pub read_range_returned_bytes: u64,
    pub read_window_cache_hits: u64,
    pub read_window_cache_misses: u64,
    pub read_window_inflight_waits: u64,
    pub read_window_remote_fetches: u64,
    pub read_window_remote_bytes: u64,
    pub read_window_prefetch_requests: u64,
    pub read_window_prefetch_scheduled: u64,
    pub read_window_prefetch_skipped: u64,
    pub read_window_prefetch_errors: u64,
    pub chunk_cache_hits: u64,
    pub chunk_cache_misses: u64,
    pub chunk_inflight_waits: u64,
    pub chunk_remote_fetches: u64,
    pub chunk_remote_bytes: u64,
}

impl InflightEntry {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            done: Notify::new(),
            success: Mutex::new(None),
        })
    }

    async fn wait(&self) {
        // Subscribe before checking completion: notify_waiters remembers calls
        // after future creation, but not a fetch completed before subscription.
        let notified = self.done.notified();
        if self.succeeded().is_none() {
            notified.await;
        }
    }

    fn complete(&self, ok: bool) {
        if let Ok(mut guard) = self.success.lock() {
            *guard = Some(ok);
        }
        self.done.notify_waiters();
    }

    fn succeeded(&self) -> Option<bool> {
        *self
            .success
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

// ---------------------------------------------------------------------------
// HydrationService
// ---------------------------------------------------------------------------

enum BackgroundState {
    Ready,
    Running,
    Stopped,
}

/// On-demand chunk-level hydration service.
///
/// Foreground reads bypass the queue. Queue workers and read-window prefetch
/// share background task ownership; await [`Self::shutdown`] after unmounting
/// to finish their cache work. Foreground request lifetime belongs to the backend.
pub struct HydrationService {
    pointer_reader: Option<Arc<crab_read::PointerReader>>,
    state: Arc<HydrationState>,
}

struct HydrationState {
    /// Priority queue of pending hydration tasks.
    queue: Mutex<BinaryHeap<HydrationTask>>,
    /// Monotonic counter for FIFO ordering within the same priority.
    seq: Mutex<u64>,
    /// Inflight dedup: chunk_hash → notify entry.
    /// Multiple waiters subscribe to the same notification.
    inflight: DashMap<MerkleHash, Arc<InflightEntry>>,
    /// Local chunk cache (LRU, bounded).
    cache: Arc<ChunkCache>,
    /// Chunk hashes that have passed blake3 verification this session.
    verified: Arc<VerifiedSet>,
    /// Resolves file_hash → shard_hash.
    file_index_resolver: Arc<dyn FileIndexResolver>,
    /// Loads shard → reconstruction terms for a file.
    shard_loader: Arc<dyn ShardLoader>,
    /// Fetches byte ranges from xorbs on object storage.
    xorb_fetcher: Arc<dyn XorbFetcher>,
    /// Immutable verified windows; persistent caching belongs to the shared reader.
    read_windows: Mutex<MemoryCache<ReadWindowKey>>,
    /// Inflight dedup for remote range windows.
    read_range_inflight: DashMap<ReadWindowKey, ReadWindowInflight>,
    /// Read windows already requested speculatively this session.
    read_window_prefetch_seen: DashMap<ReadWindowKey, ()>,
    /// Counters for foreground range reads and cache pressure.
    read_stats: HydrationReadStats,
    /// Per-file reconstruction term cache: file_hash → terms.
    terms_cache: Mutex<HashMap<[u8; 32], Vec<ReconstructionTerm>>>,
    /// Worker count.
    concurrency: usize,
    /// Notify workers of new work.
    work_ready: Arc<Notify>,
    /// Cancellation token for graceful shutdown.
    cancel: CancellationToken,
    /// Serializes task admission with shutdown; never held across an await.
    background_state: Mutex<BackgroundState>,
    background_tasks: TaskTracker,
    /// Stops background queue workers without cancelling foreground reads.
    background_cancel: CancellationToken,
    lfs_session: crab_lfs::LfsReadSession,
}

impl std::fmt::Debug for HydrationService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let queue_depth = self.state.queue.lock().map_or(0, |q| q.len());
        f.debug_struct("HydrationService")
            .field("concurrency", &self.state.concurrency)
            .field("queue_depth", &queue_depth)
            .field("inflight_count", &self.state.inflight.len())
            .finish_non_exhaustive()
    }
}

impl HydrationService {
    /// Create a new hydration service.
    ///
    /// Call [`Self::spawn_workers`] to start the background worker pool.
    pub fn new(
        cache: Arc<ChunkCache>,
        verified: Arc<VerifiedSet>,
        file_index_resolver: Arc<dyn FileIndexResolver>,
        shard_loader: Arc<dyn ShardLoader>,
        xorb_fetcher: Arc<dyn XorbFetcher>,
        pointer_reader: Option<Arc<crab_read::PointerReader>>,
        concurrency: Option<usize>,
        cancel: CancellationToken,
    ) -> Arc<Self> {
        Arc::new(Self {
            pointer_reader,
            state: Arc::new(HydrationState {
                queue: Mutex::new(BinaryHeap::new()),
                seq: Mutex::new(0),
                inflight: DashMap::new(),
                cache,
                verified,
                file_index_resolver,
                shard_loader,
                xorb_fetcher,
                read_windows: Mutex::new(MemoryCache::new(
                    MAX_READ_WINDOW_BYTES,
                    MAX_READ_WINDOW_ENTRIES,
                )),
                read_range_inflight: DashMap::new(),
                read_window_prefetch_seen: DashMap::new(),
                read_stats: HydrationReadStats::default(),
                terms_cache: Mutex::new(HashMap::new()),
                concurrency: concurrency.unwrap_or(DEFAULT_CONCURRENCY),
                work_ready: Arc::new(Notify::new()),
                background_cancel: cancel.child_token(),
                cancel,
                background_state: Mutex::new(BackgroundState::Ready),
                background_tasks: TaskTracker::new(),
                lfs_session: crab_lfs::LfsReadSession::default(),
            }),
        })
    }

    #[cfg(feature = "fuse")]
    pub(crate) fn chunk_cache(&self) -> &Arc<ChunkCache> {
        &self.state.cache
    }

    pub(crate) fn pointer_reader(&self) -> Option<&crab_read::PointerReader> {
        self.pointer_reader.as_deref()
    }

    pub(crate) fn for_reader(&self, reader: Arc<crab_read::PointerReader>) -> Arc<Self> {
        // Catalogs belong to immutable views; admission, retention and shutdown
        // belong to the mount and must not multiply across refreshed views.
        Arc::new(Self {
            pointer_reader: Some(reader),
            state: Arc::clone(&self.state),
        })
    }

    pub(crate) async fn check_read_authority(&self) -> Result<()> {
        if let Some(reader) = &self.pointer_reader {
            reader.check_read_authority(&self.state.cancel).await?;
        }
        Ok(())
    }

    /// Start the owned queue workers once; calls after shutdown do nothing.
    ///
    /// Await [`Self::shutdown`] to finish both workers and read-window prefetch.
    pub fn spawn_workers(self: &Arc<Self>) {
        let mut state = self
            .state
            .background_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(*state, BackgroundState::Ready) || self.state.cancel.is_cancelled() {
            return;
        }
        *state = BackgroundState::Running;
        for worker_id in 0..self.state.concurrency {
            let service = Arc::clone(self);
            self.state.background_tasks.spawn(async move {
                service.worker_loop(worker_id).await;
            });
        }
        debug!(
            workers = self.state.concurrency,
            "hydration workers spawned"
        );
    }

    /// Close background admission and request queue-worker cancellation.
    ///
    /// This synchronous method does not wait for task completion. Use
    /// [`Self::shutdown`] before releasing cache ownership in an async owner.
    pub fn request_shutdown(&self) {
        let mut state = self
            .state
            .background_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *state = BackgroundState::Stopped;
        // TaskTracker::close alone permits new spawns. The admission lock keeps
        // every accepted spawn before closure, so an empty tracker is final.
        self.state.background_tasks.close();
        self.state.background_cancel.cancel();
        self.drain_queue();
    }

    /// Stop background admission and await all admitted background work.
    ///
    /// In-progress reconstruction and blocking cache writes run to completion;
    /// this is not a hard deadline. Owners must separately stop backend requests
    /// before releasing mount/cache state. Concurrent or repeated calls await the
    /// same completion boundary. Dropping this future stops waiting; another call
    /// can resume waiting safely.
    pub async fn shutdown(&self) {
        self.request_shutdown();
        self.state.background_tasks.wait().await;
        self.state.lfs_session.close().await;
    }

    /// Enqueue background hydration unless shutdown has closed admission.
    pub fn enqueue(&self, task: HydrationTask) {
        let state = self
            .state
            .background_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*state, BackgroundState::Stopped) || self.state.cancel.is_cancelled() {
            return;
        }
        if let Ok(mut q) = self.state.queue.lock() {
            trace!(path = %task.path, priority = task.priority, "enqueuing hydration task");
            q.push(task);
        }
        self.state.work_ready.notify_one();
    }

    /// Current queue depth (for metrics / status reporting).
    pub fn queue_depth(&self) -> usize {
        self.state.queue.lock().map_or(0, |q| q.len())
    }

    /// Snapshot foreground hydration read counters for mount diagnostics.
    pub fn read_stats_snapshot(&self) -> HydrationReadStatsSnapshot {
        self.state.read_stats.snapshot()
    }

    /// Number of inflight chunk fetches.
    pub fn inflight_count(&self) -> usize {
        self.state.inflight.len()
    }

    /// Opportunistically cache the next read-through window after a sequential read.
    pub fn prefetch_next_read_window(
        self: &Arc<Self>,
        pointer: FilePointer,
        offset: u64,
        size: u32,
    ) -> bool {
        let window = next_read_window_for_range(pointer.size(), offset, size);
        self.prefetch_read_window_for(pointer, window)
    }

    pub fn prefetch_read_window(
        self: &Arc<Self>,
        pointer: FilePointer,
        offset: u64,
        size: u32,
    ) -> bool {
        let window = read_window_for_range(pointer.size(), offset, size);
        self.prefetch_read_window_for(pointer, window)
    }

    fn prefetch_read_window_for(
        self: &Arc<Self>,
        pointer: FilePointer,
        window: Option<ReadWindow>,
    ) -> bool {
        self.state.read_stats.record_read_window_prefetch_request();

        let Some(hydrator) = self
            .pointer_reader
            .clone()
            .filter(|reader| reader.has_remote())
        else {
            self.state.read_stats.record_read_window_prefetch_skipped();
            return false;
        };
        let Some(window) = window else {
            self.state.read_stats.record_read_window_prefetch_skipped();
            return false;
        };

        let key = ReadWindowKey {
            authority: hydrator.authorized_cache_namespace(),
            file_hash: pointer.identity(),
            start: window.window_start,
            end: window.window_end,
        };
        let state = self
            .state
            .background_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*state, BackgroundState::Stopped) || self.state.cancel.is_cancelled() {
            self.state.read_stats.record_read_window_prefetch_skipped();
            return false;
        }
        if !self.claim_read_window_prefetch(key) {
            self.state.read_stats.record_read_window_prefetch_skipped();
            return false;
        }
        let service = Arc::clone(self);
        self.state
            .read_stats
            .record_read_window_prefetch_scheduled();
        self.state.background_tasks.spawn(async move {
            if let Err(error) = service
                .read_verified_window(&hydrator, &pointer, &key)
                .await
            {
                service.release_failed_read_window_prefetch(key);
                service.state.read_stats.record_read_window_prefetch_error();
                debug!(
                    error = %error,
                    window_start = key.start,
                    window_end = key.end,
                    "read-window prefetch failed"
                );
            }
        });
        true
    }

    fn claim_read_window_prefetch(&self, key: ReadWindowKey) -> bool {
        if self.state.read_window_prefetch_seen.len() >= MAX_READ_WINDOW_PREFETCH_KEYS {
            self.state.read_window_prefetch_seen.clear();
        }

        use dashmap::mapref::entry::Entry;
        match self.state.read_window_prefetch_seen.entry(key) {
            Entry::Occupied(_) => false,
            Entry::Vacant(vacant) => {
                vacant.insert(());
                true
            }
        }
    }

    fn release_failed_read_window_prefetch(&self, key: ReadWindowKey) {
        self.state.read_window_prefetch_seen.remove(&key);
    }

    // -----------------------------------------------------------------------
    // read_range — the core read path (priority 0, synchronous)
    // -----------------------------------------------------------------------

    /// Read a byte range from a pointer-tracked file.
    ///
    /// This is the hot path for FUSE `read()` calls. It bypasses the queue
    /// and fetches directly at priority 0 (user is blocked).
    ///
    /// 1. Resolve pointer → shard → reconstruction terms (cached per file_hash)
    /// 2. Map byte range `[offset, offset+size)` to chunk indices
    /// 3. For each chunk: cache → inflight → fetch via Range GET
    /// 4. Assemble requested byte range from chunk data, trim to exact range
    pub async fn read_range(&self, pointer: &FilePointer, offset: u64, size: u32) -> Result<Bytes> {
        self.state.read_stats.record_read_range_request(size);
        let span = tracing::debug_span!(
            "hydration_read_range",
            offset,
            size,
            file_size = pointer.size(),
        );

        let result = async move {
            if let Some(hydrator) = &self.pointer_reader {
                return self
                    .read_range_via_hydrator(hydrator, pointer, offset, size)
                    .await;
            }

            let FilePointer::Crab(pointer) = pointer else {
                return Err(CrabError::Configuration {
                    key: "LFS content has no configured reader".into(),
                    origin: "VFS hydration".into(),
                });
            };
            let terms = self.resolve_terms(pointer)?;

            if terms.is_empty() {
                return Err(CrabError::NotFound {
                    path: format!(
                        "reconstruction terms for {}",
                        hex_encode(&pointer.file_hash)
                    ),
                });
            }

            // Map byte range to the chunks that cover it.
            let end = offset.saturating_add(u64::from(size)).min(pointer.size);
            let needed = select_chunks_for_range(&terms, offset, end);

            if needed.is_empty() {
                return Ok(Bytes::new());
            }

            // Fetch all needed chunks concurrently (cache → inflight → network).
            // Sequential fetching would serialize network round-trips; concurrent
            // fetching lets multiple Range GETs overlap.
            let fetch_futures: Vec<_> = needed
                .iter()
                .map(|(chunk_offset, term)| {
                    let offset = *chunk_offset;
                    async move {
                        let data = self.fetch_chunk(term).await?;
                        Ok::<_, CrabError>((offset, data))
                    }
                })
                .collect();

            let mut chunk_data: Vec<(u64, Bytes)> = Vec::with_capacity(fetch_futures.len());
            for fut in fetch_futures {
                chunk_data.push(fut.await?);
            }

            // Assemble the requested byte range from chunk data.
            Ok(assemble_range(&chunk_data, offset, end))
        }
        .instrument(span)
        .await;

        if let Ok(bytes) = &result {
            self.state
                .read_stats
                .record_read_range_response(bytes.len());
        }
        result
    }

    async fn read_range_via_hydrator(
        &self,
        hydrator: &crab_read::PointerReader,
        pointer: &FilePointer,
        offset: u64,
        size: u32,
    ) -> Result<Bytes> {
        let Some(window) = read_window_for_range(pointer.size(), offset, size) else {
            return Ok(Bytes::new());
        };

        if let FilePointer::Crab(pointer) = pointer
            && !hydrator.has_remote()
        {
            // Local staging already supports bounded chunk ranges. Expanding a
            // small read to a remote-size window adds avoidable local I/O.
            return Ok(hydrator
                .read_range(
                    pointer,
                    window.request_start..window.request_end,
                    &self.state.cancel,
                )
                .await?
                .bytes);
        }

        let key = ReadWindowKey {
            authority: hydrator.authorized_cache_namespace(),
            file_hash: pointer.identity(),
            start: window.window_start,
            end: window.window_end,
        };

        let bytes = self.read_verified_window(hydrator, pointer, &key).await?;
        let start = (window.request_start - window.window_start) as usize;
        let end = (window.request_end - window.window_start) as usize;
        // A small kernel reply must not retain an entire evicted window.
        Ok(Bytes::copy_from_slice(&bytes[start..end]))
    }

    async fn read_verified_window(
        &self,
        hydrator: &crab_read::PointerReader,
        pointer: &FilePointer,
        key: &ReadWindowKey,
    ) -> Result<Bytes> {
        if let Some(bytes) = self.cached_read_window(hydrator, key).await? {
            self.state.read_stats.record_read_window_cache_hit();
            return Ok(bytes);
        }
        self.state.read_stats.record_read_window_cache_miss();

        let (claim, joined_inflight) = ReadWindowClaim::new(&self.state.read_range_inflight, *key);
        if joined_inflight {
            self.state.read_stats.record_read_window_inflight_wait();
        }
        // The guard drops before its claim, including cancellation while
        // waiting. Queued readers retain the same lock until the last exits.
        let _guard = claim.lock.lock().await;
        if let Some(bytes) = self.cached_read_window(hydrator, key).await? {
            return Ok(bytes);
        }
        if self.state.cancel.is_cancelled() {
            return Err(CrabError::Cancelled);
        }
        let read = match pointer {
            FilePointer::Crab(pointer) => {
                hydrator
                    .read_range(pointer, key.start..key.end, &self.state.cancel)
                    .await?
            }
            FilePointer::Lfs(pointer) => {
                hydrator
                    .read_lfs_range(
                        pointer,
                        key.start..key.end,
                        &self.state.cancel,
                        &self.state.lfs_session,
                    )
                    .await?
            }
        };
        let expected_len = usize::try_from(key.end - key.start)
            .map_err(|_| CrabError::Internal("read window is too large".into()))?;
        if read.bytes.len() != expected_len {
            return Err(CrabError::CorruptObject {
                path: format!("read window {}", key.file_hash),
                reason: format!("expected {expected_len} bytes, got {}", read.bytes.len()),
            });
        }
        hydrator.check_read_authority(&self.state.cancel).await?;
        if read.from_store {
            self.state
                .read_stats
                .record_read_window_remote_fetch(read.bytes.len());
        }
        self.state
            .read_windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(*key, &read.bytes);
        Ok(read.bytes)
    }

    async fn cached_read_window(
        &self,
        reader: &crab_read::PointerReader,
        key: &ReadWindowKey,
    ) -> Result<Option<Bytes>> {
        let bytes = self
            .state
            .read_windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key);
        if bytes.is_some() {
            // The shared cache outlives individual captured views and grants.
            reader.check_read_authority(&self.state.cancel).await?;
        }
        Ok(bytes)
    }

    pub(crate) async fn pin_file(
        &self,
        pointer: &FilePointer,
    ) -> Result<Option<crab_staging::StagedFilePin>> {
        match &self.pointer_reader {
            Some(reader) => match pointer {
                FilePointer::Crab(pointer) => reader
                    .pin_file_with_cancel(pointer, &self.state.cancel)
                    .await
                    .map_err(Into::into),
                FilePointer::Lfs(_) => Ok(None),
            },
            None => Ok(None),
        }
    }

    /// Reconstruct a complete pointer-backed file to `dest`.
    ///
    /// Returns `Ok(None)` when the legacy term-based path must be used.
    pub async fn reconstruct_to_path(
        &self,
        pointer: &FilePointer,
        dest: &Path,
    ) -> Result<Option<u64>> {
        let Some(hydrator) = &self.pointer_reader else {
            return Ok(None);
        };
        if let FilePointer::Crab(pointer) = pointer {
            let bytes = hydrator
                .reconstruct_to_path(pointer, dest, &self.state.cancel)
                .await?;
            return Ok(Some(bytes));
        }
        use tokio::io::AsyncWriteExt;
        let mut output = tokio::fs::File::create(dest).await?;
        let mut offset = 0;
        while offset < pointer.size() {
            let size = (pointer.size() - offset).min(READ_THROUGH_WINDOW_SIZE) as u32;
            let bytes = self.read_range(pointer, offset, size).await?;
            if bytes.is_empty() {
                return Err(CrabError::CorruptObject {
                    path: pointer.identity().to_string(),
                    reason: "pointer content ended before its declared size".into(),
                });
            }
            output.write_all(&bytes).await?;
            offset += bytes.len() as u64;
        }
        output.sync_all().await?;
        Ok(Some(offset))
    }

    // -----------------------------------------------------------------------
    // Speculative prefetch
    // -----------------------------------------------------------------------

    /// Enqueue file children of a directory for background hydration.
    ///
    /// Called from `opendir` in a background task (non-blocking). Each file
    /// is classified by `classify_priority` and enqueued at that level.
    pub fn prefetch_dir(&self, entries: Vec<(String, Pointer)>) {
        for (path, pointer) in entries {
            let priority = classify_priority(&path);
            let seq = self.next_seq();
            self.enqueue(HydrationTask {
                path,
                pointer,
                priority,
                seq,
            });
        }
    }

    // -----------------------------------------------------------------------
    // Internal: term resolution
    // -----------------------------------------------------------------------

    /// Resolve a pointer to its reconstruction terms, caching the result.
    pub fn resolve_terms(&self, pointer: &Pointer) -> Result<Vec<ReconstructionTerm>> {
        // Check the per-file cache first.
        if let Ok(cache) = self.state.terms_cache.lock()
            && let Some(terms) = cache.get(&pointer.file_hash)
        {
            return Ok(terms.clone());
        }

        // Resolve shard hash.
        let shard_hash = self.resolve_shard(pointer)?;

        // Load reconstruction terms from the shard.
        let terms = self
            .state
            .shard_loader
            .load_reconstruction_terms(&shard_hash, &pointer.file_hash)?;

        if terms.is_empty() {
            return Err(CrabError::NotFound {
                path: format!(
                    "reconstruction terms for {}",
                    hex_encode(&pointer.file_hash)
                ),
            });
        }

        // Cache for subsequent reads of the same file.
        if let Ok(mut cache) = self.state.terms_cache.lock() {
            cache.insert(pointer.file_hash, terms.clone());
        }

        Ok(terms)
    }

    /// Resolve the shard hash for a pointer (file-index with fallback).
    fn resolve_shard(&self, pointer: &Pointer) -> Result<[u8; 32]> {
        if let Some(shard_hash) = self
            .state
            .file_index_resolver
            .resolve_file_index(&pointer.file_hash, pointer.shard_hint.as_ref())?
        {
            return Ok(shard_hash);
        }

        if let Some(shard_hash) = self
            .state
            .file_index_resolver
            .scan_shard_list_for_file(&pointer.file_hash)?
        {
            return Ok(shard_hash);
        }

        Err(CrabError::NotFound {
            path: format!("shard for file-hash {}", hex_encode(&pointer.file_hash)),
        })
    }

    // -----------------------------------------------------------------------
    // Internal: chunk fetching with inflight dedup
    // -----------------------------------------------------------------------

    /// Fetch a single chunk: cache → inflight dedup → network.
    ///
    /// Inflight dedup uses `DashMap::entry()` for atomic check-and-insert,
    /// avoiding the TOCTOU race where two threads both see "no inflight"
    /// and both start fetching. The first thread to enter inserts the
    /// `InflightEntry`; subsequent threads find it and wait.
    pub async fn fetch_chunk(&self, term: &ReconstructionTerm) -> Result<Bytes> {
        use dashmap::mapref::entry::Entry;

        let chunk_hash = MerkleHash::from_slice(&term.chunk_hash)
            .map_err(|_| CrabError::Internal("invalid chunk hash length".into()))?;

        // 1. Check cache. If the hash is in the verified set, the cache's
        //    own blake3 check is redundant — the chunk was already verified
        //    during this process lifetime (V8.3). If not in the verified set,
        //    the cache verifies on first read and we record the result (V8.4).
        if let Some(cached) = self.state.cache.get(&chunk_hash) {
            if !self.state.verified.contains(&chunk_hash) {
                self.state.verified.insert(chunk_hash);
            }
            self.state.read_stats.record_chunk_cache_hit();
            trace!("cache hit for chunk");
            return Ok(cached);
        }

        self.state.read_stats.record_chunk_cache_miss();
        trace!("cache miss for chunk");

        // 2. Atomic check-and-insert via DashMap::entry().
        //    If another thread is already fetching, we get their entry and wait.
        //    If we're first, we insert a new entry and become the fetcher.
        let is_fetcher;
        let entry = match self.state.inflight.entry(chunk_hash) {
            Entry::Occupied(occ) => {
                is_fetcher = false;
                self.state.read_stats.record_chunk_inflight_wait();
                Arc::clone(occ.get())
            }
            Entry::Vacant(vac) => {
                is_fetcher = true;
                let e = InflightEntry::new();
                vac.insert(Arc::clone(&e));
                e
            }
        };

        if !is_fetcher {
            // Wait for the fetcher to complete.
            entry.wait().await;

            if entry.succeeded() == Some(true)
                && let Some(cached) = self.state.cache.get(&chunk_hash)
            {
                return Ok(cached);
            }
            // Fetcher failed — fall through and try ourselves.
            // Re-enter as a new fetcher (rare path).
            let result = self.do_fetch_chunk(term, &chunk_hash);
            return result;
        }

        // 3. We're the fetcher — do the actual network fetch.
        let result = self.do_fetch_chunk(term, &chunk_hash);

        let ok = result.is_ok();
        entry.complete(ok);
        self.state.inflight.remove(&chunk_hash);

        result
    }

    /// Actually fetch a chunk from the xorb via Range GET, verify, and cache.
    fn do_fetch_chunk(&self, term: &ReconstructionTerm, chunk_hash: &MerkleHash) -> Result<Bytes> {
        let raw = self
            .state
            .xorb_fetcher
            .fetch_range(&term.xorb_hash, term.offset..term.offset + term.length)?;
        self.state.read_stats.record_chunk_remote_fetch(raw.len());

        // Blake3 verification.
        let actual = *blake3::hash(&raw).as_bytes();
        if actual != term.chunk_hash {
            return Err(CrabError::HashMismatch {
                requested: hex_encode(&term.chunk_hash),
                actual: hex_encode(&actual),
            });
        }

        // Record as verified for this process lifetime (V8.2).
        self.state.verified.insert(*chunk_hash);

        let data = Bytes::from(raw);

        // Store in cache for reuse.
        self.state.cache.put(*chunk_hash, data.clone());

        Ok(data)
    }

    // -----------------------------------------------------------------------
    // Internal: worker loop
    // -----------------------------------------------------------------------

    /// Worker loop: wait for notification → pop from queue → process.
    async fn worker_loop(&self, worker_id: usize) {
        debug!(worker_id, "hydration worker started");
        loop {
            // Check cancellation between tasks.
            if self.state.background_cancel.is_cancelled() {
                debug!(worker_id, "hydration worker cancelled, draining queue");
                self.drain_queue();
                break;
            }

            tokio::select! {
                () = self.state.background_cancel.cancelled() => {
                    debug!(worker_id, "hydration worker cancelled");
                    self.drain_queue();
                    break;
                }
                () = self.state.work_ready.notified() => {
                    // Drain all available work before waiting again.
                    while self.step_one(worker_id) {
                        if self.state.background_cancel.is_cancelled() {
                            self.drain_queue();
                            return;
                        }
                        // Re-notify so other workers can help if items remain.
                        self.state.work_ready.notify_one();
                    }
                }
            }
        }
        debug!(worker_id, "hydration worker exited");
    }

    /// Pop and process one task from the queue. Returns `true` if work was done.
    fn step_one(&self, worker_id: usize) -> bool {
        let task = {
            let Ok(mut q) = self.state.queue.lock() else {
                return false;
            };
            q.pop()
        };

        let Some(task) = task else {
            return false;
        };

        trace!(
            worker_id,
            path = %task.path,
            priority = task.priority,
            "hydration worker processing task"
        );

        // Resolve and prefetch all chunks for this file.
        if let Err(e) = self.hydrate_file(&task) {
            warn!(
                path = %task.path,
                error = %e,
                "hydration worker: failed to hydrate file"
            );
        }

        true
    }

    /// Hydrate all chunks of a file into the cache (background prefetch path).
    fn hydrate_file(&self, task: &HydrationTask) -> Result<()> {
        if self.pointer_reader.is_some() {
            return Ok(());
        }

        let terms = self.resolve_terms(&task.pointer)?;

        for term in &terms {
            let Ok(chunk_hash) = MerkleHash::from_slice(&term.chunk_hash) else {
                continue;
            };

            // Skip if already cached.
            if self.state.cache.contains(&chunk_hash) {
                continue;
            }

            // Fetch and cache.
            if let Err(e) = self.do_fetch_chunk(term, &chunk_hash) {
                warn!(
                    chunk_hash = %chunk_hash.hex(),
                    error = %e,
                    "failed to prefetch chunk"
                );
            }
        }

        Ok(())
    }

    /// Drain the queue on cancellation.
    fn drain_queue(&self) {
        if let Ok(mut q) = self.state.queue.lock() {
            let count = q.len();
            q.clear();
            if count > 0 {
                debug!(drained = count, "hydration queue drained on cancel");
            }
        }
    }

    /// Get the next monotonic sequence number.
    fn next_seq(&self) -> u64 {
        let mut seq = self
            .state
            .seq
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *seq += 1;
        *seq
    }
}

impl HydrationReadStats {
    fn record_read_range_request(&self, requested_bytes: u32) {
        self.read_range_requests
            .fetch_add(1, AtomicOrdering::Relaxed);
        self.read_range_requested_bytes
            .fetch_add(u64::from(requested_bytes), AtomicOrdering::Relaxed);
    }

    fn record_read_range_response(&self, returned_bytes: usize) {
        self.read_range_returned_bytes
            .fetch_add(returned_bytes as u64, AtomicOrdering::Relaxed);
    }

    fn record_read_window_cache_hit(&self) {
        self.read_window_cache_hits
            .fetch_add(1, AtomicOrdering::Relaxed);
    }

    fn record_read_window_cache_miss(&self) {
        self.read_window_cache_misses
            .fetch_add(1, AtomicOrdering::Relaxed);
    }

    fn record_read_window_inflight_wait(&self) {
        self.read_window_inflight_waits
            .fetch_add(1, AtomicOrdering::Relaxed);
    }

    fn record_read_window_remote_fetch(&self, bytes: usize) {
        self.read_window_remote_fetches
            .fetch_add(1, AtomicOrdering::Relaxed);
        self.read_window_remote_bytes
            .fetch_add(bytes as u64, AtomicOrdering::Relaxed);
    }

    fn record_read_window_prefetch_request(&self) {
        self.read_window_prefetch_requests
            .fetch_add(1, AtomicOrdering::Relaxed);
    }

    fn record_read_window_prefetch_scheduled(&self) {
        self.read_window_prefetch_scheduled
            .fetch_add(1, AtomicOrdering::Relaxed);
    }

    fn record_read_window_prefetch_skipped(&self) {
        self.read_window_prefetch_skipped
            .fetch_add(1, AtomicOrdering::Relaxed);
    }

    fn record_read_window_prefetch_error(&self) {
        self.read_window_prefetch_errors
            .fetch_add(1, AtomicOrdering::Relaxed);
    }

    fn record_chunk_cache_hit(&self) {
        self.chunk_cache_hits.fetch_add(1, AtomicOrdering::Relaxed);
    }

    fn record_chunk_cache_miss(&self) {
        self.chunk_cache_misses
            .fetch_add(1, AtomicOrdering::Relaxed);
    }

    fn record_chunk_inflight_wait(&self) {
        self.chunk_inflight_waits
            .fetch_add(1, AtomicOrdering::Relaxed);
    }

    fn record_chunk_remote_fetch(&self, bytes: usize) {
        self.chunk_remote_fetches
            .fetch_add(1, AtomicOrdering::Relaxed);
        self.chunk_remote_bytes
            .fetch_add(bytes as u64, AtomicOrdering::Relaxed);
    }

    fn snapshot(&self) -> HydrationReadStatsSnapshot {
        HydrationReadStatsSnapshot {
            read_range_requests: self.read_range_requests.load(AtomicOrdering::Relaxed),
            read_range_requested_bytes: self
                .read_range_requested_bytes
                .load(AtomicOrdering::Relaxed),
            read_range_returned_bytes: self.read_range_returned_bytes.load(AtomicOrdering::Relaxed),
            read_window_cache_hits: self.read_window_cache_hits.load(AtomicOrdering::Relaxed),
            read_window_cache_misses: self.read_window_cache_misses.load(AtomicOrdering::Relaxed),
            read_window_inflight_waits: self
                .read_window_inflight_waits
                .load(AtomicOrdering::Relaxed),
            read_window_remote_fetches: self
                .read_window_remote_fetches
                .load(AtomicOrdering::Relaxed),
            read_window_remote_bytes: self.read_window_remote_bytes.load(AtomicOrdering::Relaxed),
            read_window_prefetch_requests: self
                .read_window_prefetch_requests
                .load(AtomicOrdering::Relaxed),
            read_window_prefetch_scheduled: self
                .read_window_prefetch_scheduled
                .load(AtomicOrdering::Relaxed),
            read_window_prefetch_skipped: self
                .read_window_prefetch_skipped
                .load(AtomicOrdering::Relaxed),
            read_window_prefetch_errors: self
                .read_window_prefetch_errors
                .load(AtomicOrdering::Relaxed),
            chunk_cache_hits: self.chunk_cache_hits.load(AtomicOrdering::Relaxed),
            chunk_cache_misses: self.chunk_cache_misses.load(AtomicOrdering::Relaxed),
            chunk_inflight_waits: self.chunk_inflight_waits.load(AtomicOrdering::Relaxed),
            chunk_remote_fetches: self.chunk_remote_fetches.load(AtomicOrdering::Relaxed),
            chunk_remote_bytes: self.chunk_remote_bytes.load(AtomicOrdering::Relaxed),
        }
    }
}

// ---------------------------------------------------------------------------
// Store-backed trait implementations for global prefix routing
// ---------------------------------------------------------------------------

/// Xorb fetcher that reads byte ranges from the object store via
/// `StoreLayout::xorb_path()`, routing to the global `.crab/xorbs/` prefix.
///
/// Uses `tokio::task::block_in_place` to bridge the sync `XorbFetcher` trait
/// with the async `Store::range_get` call. This is safe because the VFS
/// hydration workers run on a multi-threaded tokio runtime.
pub struct StoreBackedXorbFetcher {
    router: StoreLayout,
    rt: tokio::runtime::Handle,
    cache: Arc<LocalCache>,
}

impl StoreBackedXorbFetcher {
    /// Create a new store-backed xorb fetcher.
    pub fn new(router: StoreLayout, rt: tokio::runtime::Handle) -> Self {
        Self::with_cache(
            router,
            rt,
            Arc::new(LocalCache::new(crab_cache::default_cache_root())),
        )
    }

    /// Create a store-backed xorb fetcher with an explicit local cache.
    #[must_use]
    pub fn with_cache(
        router: StoreLayout,
        rt: tokio::runtime::Handle,
        cache: Arc<LocalCache>,
    ) -> Self {
        Self { router, rt, cache }
    }
}

impl XorbFetcher for StoreBackedXorbFetcher {
    fn fetch_range(&self, xorb_hash: &[u8; 32], range: std::ops::Range<u64>) -> Result<Vec<u8>> {
        let hash = MerkleHash::from(*xorb_hash);
        let path = self.router.xorb_path(&hash);
        let store = self.router.store().clone();
        let cache = Arc::clone(&self.cache);

        let data = tokio::task::block_in_place(|| {
            self.rt.block_on(async move {
                if let Some(bytes) = cache.get_xorb_range_if_present(&hash, range.clone()).await {
                    return Ok::<Vec<u8>, CrabError>(bytes.to_vec());
                }

                let data = store.range_get(&path, range).await?;
                Ok::<Vec<u8>, CrabError>(data.to_vec())
            })
        })?;

        Ok(data)
    }
}

// ---------------------------------------------------------------------------
// Priority classification
// ---------------------------------------------------------------------------

/// Classify a file path into a hydration priority level.
///
/// Lower number = higher priority (fetched first).
///
/// - 0: explicit read (assigned directly, not by this function)
/// - 1: bootstrap manifests (Cargo.toml, package.json, etc.)
/// - 2: code files (.rs, .go, .py, .ts, .js, etc.)
/// - 3: nearby text files (default)
/// - 4: binary / ML model files (.safetensors, .gguf, .bin, .ckpt, etc.)
pub fn classify_priority(path: &str) -> u8 {
    let file_path = Path::new(path);
    let base = file_path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let ext = file_path.extension().and_then(|e| e.to_str()).unwrap_or("");

    if is_manifest(base) {
        return PRIORITY_BOOTSTRAP;
    }
    if is_code_extension(ext) {
        return PRIORITY_CODE;
    }
    if is_ml_binary(ext) {
        return PRIORITY_BINARY;
    }

    PRIORITY_NEARBY
}

fn is_manifest(name: &str) -> bool {
    matches!(
        name,
        "Cargo.toml"
            | "Cargo.lock"
            | "package.json"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "go.mod"
            | "go.sum"
            | "pyproject.toml"
            | "requirements.txt"
            | "setup.py"
            | "Makefile"
            | "CMakeLists.txt"
            | "README.md"
            | "README"
            | "LICENSE"
            | ".gitignore"
            | ".gitattributes"
    )
}

fn is_code_extension(ext: &str) -> bool {
    matches!(
        ext,
        "rs" | "go"
            | "py"
            | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "java"
            | "c"
            | "cc"
            | "cpp"
            | "h"
            | "hpp"
            | "zig"
            | "rb"
            | "swift"
            | "kt"
            | "scala"
            | "sh"
            | "bash"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "md"
            | "html"
            | "css"
            | "scss"
            | "sql"
    )
}

fn is_ml_binary(ext: &str) -> bool {
    matches!(
        ext,
        "safetensors"
            | "gguf"
            | "bin"
            | "ckpt"
            | "pt"
            | "pth"
            | "h5"
            | "pb"
            | "onnx"
            | "parquet"
            | "tar"
            | "gz"
            | "zip"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "mp4"
            | "mov"
            | "avi"
            | "pdf"
    )
}

// ---------------------------------------------------------------------------
// Chunk range selection
// ---------------------------------------------------------------------------

/// Given reconstruction terms (ordered chunks composing the file) and a byte
/// range `[start, end)`, return the terms whose chunks overlap the range,
/// along with each chunk's starting byte offset within the file.
fn select_chunks_for_range(
    terms: &[ReconstructionTerm],
    start: u64,
    end: u64,
) -> Vec<(u64, ReconstructionTerm)> {
    if start >= end {
        return Vec::new();
    }

    let mut result = Vec::new();
    let mut file_offset: u64 = 0;

    for term in terms {
        let chunk_start = file_offset;
        let chunk_end = file_offset + term.length;

        // Does this chunk overlap [start, end)?
        if chunk_end > start && chunk_start < end {
            result.push((chunk_start, term.clone()));
        }

        // Past the requested range — no need to continue.
        if chunk_start >= end {
            break;
        }

        file_offset = chunk_end;
    }

    result
}

/// Assemble the requested byte range from fetched chunk data.
///
/// Each entry in `chunk_data` is `(chunk_file_offset, chunk_bytes)`.
/// Returns exactly the bytes in `[start, end)`.
fn assemble_range(chunk_data: &[(u64, Bytes)], start: u64, end: u64) -> Bytes {
    let total = (end - start) as usize;
    let mut buf = BytesMut::with_capacity(total);

    for (chunk_offset, data) in chunk_data {
        let chunk_start = *chunk_offset;
        let chunk_end = chunk_start + data.len() as u64;

        // Compute the overlap between this chunk and [start, end).
        let overlap_start = start.max(chunk_start);
        let overlap_end = end.min(chunk_end);

        if overlap_start >= overlap_end {
            continue;
        }

        let local_start = (overlap_start - chunk_start) as usize;
        let local_end = (overlap_end - chunk_start) as usize;
        buf.extend_from_slice(&data[local_start..local_end]);
    }

    buf.freeze()
}

fn read_window_for_range(file_size: u64, offset: u64, size: u32) -> Option<ReadWindow> {
    if size == 0 || offset >= file_size {
        return None;
    }

    let request_end = offset.saturating_add(u64::from(size)).min(file_size);
    if offset >= request_end {
        return None;
    }

    let window_start = (offset / READ_THROUGH_WINDOW_SIZE) * READ_THROUGH_WINDOW_SIZE;
    let default_window_end = window_start.saturating_add(READ_THROUGH_WINDOW_SIZE);
    let window_end = default_window_end.max(request_end).min(file_size);

    Some(ReadWindow {
        request_start: offset,
        request_end,
        window_start,
        window_end,
    })
}

fn next_read_window_for_range(file_size: u64, offset: u64, size: u32) -> Option<ReadWindow> {
    let current = read_window_for_range(file_size, offset, size)?;
    read_window_for_range(file_size, current.window_end, size.max(1))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Encode a 32-byte hash as lowercase hex.
fn hex_encode(bytes: &[u8; 32]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
#[path = "hydration_tests.rs"]
mod tests;
