mod read_flight;
use read_flight::ReadFlights;

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crab_metadata::git_object_locator::GitObjectLocator;
use crab_xet::hash::MerkleHash;
use gix_hash::ObjectId;
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tokio_util::task::task_tracker::TaskTrackerToken;

use crate::budget::BudgetUsage;
use crate::cache::BoundedLru;
use crate::objects::RawTreeEntry;
use crate::reader::{GitObject, PackIndex, PackedEntry, PackedEntryKey};
use crate::{
    AnnotatedTag, Blame, CacheAccess, CacheOutcome, Commit, Error, GeneratedPack,
    GeneratedPackCacheKey, GitPath, MetricKind, NoopMetrics, RemoteGitMetrics, RepositoryIdentity,
    RepositoryOptions, Result, SharedBlame, VersionPair,
};

pub(crate) const PACK_WINDOW_BYTES: u64 = 4 * 1024;
// Handing work on fewer bytes to another thread takes longer than the work. Larger
// work must yield the async executor.
pub(crate) const INLINE_BYTES: u64 = 64 * 1024;
// Pack windows, entries and deltas take this fraction of the object-cache byte budget.
const PACK_WINDOW_SHARE: usize = 8;
// Memory that a cached entry needs beside its bytes. Many entries have fewer.
const PACK_ENTRY_OVERHEAD: usize = 256;

/// Process-wide bounds for remote Git caches and execution admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeOptions {
    /// Maximum concurrent object-store operations.
    pub max_origin_concurrency: usize,
    /// Maximum concurrent blocking decode operations.
    pub max_decode_concurrency: usize,
    /// Maximum distinct immutable object reads executing concurrently.
    pub max_object_flights: usize,
    /// Maximum distinct pack-index loads executing concurrently.
    pub max_pack_index_flights: usize,
    /// Maximum verified Git objects retained in memory.
    pub max_object_cache_entries: usize,
    /// Maximum Git-object payload bytes retained in memory.
    ///
    /// An eighth holds 4-KiB pack windows, pack entries and deltas; verified objects use
    /// the rest.
    pub max_object_cache_bytes: usize,
    /// Maximum verified pack indexes retained in memory.
    pub max_pack_index_cache_entries: usize,
    /// Maximum parsed pack-index bytes retained in memory.
    pub max_pack_index_cache_bytes: usize,
    /// Maximum parsed commits, tags, and trees retained in memory.
    pub max_parsed_cache_entries: usize,
    /// Maximum estimated parsed-object bytes retained in memory.
    pub max_parsed_cache_bytes: usize,
    /// Maximum immutable blame results and blob comparisons retained in memory.
    pub max_blame_cache_entries: usize,
    /// Maximum estimated bytes shared by immutable blame results and blob comparisons.
    pub max_blame_cache_bytes: usize,
    /// Maximum exact misses retained across generations.
    pub max_negative_cache_entries: usize,
    /// Maximum identity-key bytes retained for exact misses.
    pub max_negative_cache_bytes: usize,
    /// Lifetime of one generation-scoped exact miss.
    pub negative_cache_ttl: Duration,
}

/// Low-cardinality occupancy snapshot for readiness and capacity metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeSnapshot {
    /// Retained verified Git objects.
    pub object_entries: usize,
    /// Estimated resident verified-object bytes.
    pub object_bytes: usize,
    /// Retained parsed pack indexes.
    pub pack_index_entries: usize,
    /// Estimated resident parsed pack-index bytes.
    pub pack_index_bytes: usize,
    /// Retained parsed commits, trees, and annotated tags.
    pub parsed_entries: usize,
    /// Estimated resident parsed-object bytes.
    pub parsed_bytes: usize,
    /// Retained immutable blame results and blob comparisons.
    pub blame_entries: usize,
    /// Estimated resident blame-result and blob-comparison bytes.
    pub blame_bytes: usize,
    /// Retained exact negative object results.
    pub negative_entries: usize,
    /// Estimated resident negative-cache bytes.
    pub negative_bytes: usize,
    /// Distinct immutable object reads currently executing.
    pub active_object_flights: usize,
    /// Distinct immutable pack-index loads currently executing.
    pub active_pack_index_flights: usize,
    /// Distinct generated response packs currently executing.
    pub active_generated_pack_flights: usize,
    /// Distinct complete attribution computations currently executing.
    pub active_blame_flights: usize,
    /// Callers currently attached to complete attribution computations.
    pub active_blame_waiters: usize,
    /// Admitted buffer/result capacity, including owners outside cache maps.
    pub resident_bytes: usize,
    /// Maximum admitted buffer/result capacity for this runtime.
    pub resident_capacity_bytes: usize,
    /// Admitted blocking CPU jobs, retained until their actual worker exits.
    pub active_cpu_jobs: usize,
    /// Admitted object-store operations currently in progress.
    pub active_origin_operations: usize,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            max_origin_concurrency: 64,
            max_decode_concurrency: 16,
            max_object_flights: 256,
            max_pack_index_flights: 32,
            max_object_cache_entries: 16_384,
            max_object_cache_bytes: 128 * 1024 * 1024,
            max_pack_index_cache_entries: 4_096,
            max_pack_index_cache_bytes: 64 * 1024 * 1024,
            max_parsed_cache_entries: 16_384,
            max_parsed_cache_bytes: 64 * 1024 * 1024,
            max_blame_cache_entries: 256,
            max_blame_cache_bytes: 32 * 1024 * 1024,
            max_negative_cache_entries: 4_096,
            max_negative_cache_bytes: 1024 * 1024,
            negative_cache_ttl: Duration::from_secs(5),
        }
    }
}

impl RuntimeOptions {
    fn validate(self) -> Result<Self> {
        for (name, value) in [
            ("max_origin_concurrency", self.max_origin_concurrency),
            ("max_decode_concurrency", self.max_decode_concurrency),
            ("max_object_flights", self.max_object_flights),
            ("max_pack_index_flights", self.max_pack_index_flights),
        ] {
            if value == 0 {
                return Err(Error::InvalidLimit { name });
            }
        }
        if self.max_negative_cache_entries > 0
            && self.max_negative_cache_bytes > 0
            && self.negative_cache_ttl.is_zero()
        {
            return Err(Error::InvalidLimit {
                name: "negative_cache_ttl",
            });
        }
        Ok(self)
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct ObjectCacheKey {
    identity: RepositoryIdentity,
    generation: u64,
    oid: ObjectId,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct PackIndexCacheKey {
    identity: RepositoryIdentity,
    pack_id: MerkleHash,
}

/// Bytes that a pack holds, or that a response pack can hold.
#[derive(Clone, PartialEq, Eq, Hash)]
enum PackBytes {
    /// A window of a pack, by its offset.
    Window(PackIndexCacheKey, u64),
    /// An entry of a pack, by its offset.
    Entry(PackIndexCacheKey, u64),
    /// The older object as a delta of the newer one, see [`sealed`].
    Delta(RepositoryIdentity, VersionPair),
}

/// Put a checksum before a delta, because no pack index has one for it.
fn sealed(entry: &[u8]) -> Vec<u8> {
    let checksum = gix_features::hash::crc32(entry).to_be_bytes();
    [&checksum, entry].concat()
}

/// Return the delta behind its checksum, unless its bytes changed.
fn unsealed(sealed: &bytes::Bytes) -> Option<bytes::Bytes> {
    let (checksum, entry) = sealed.split_first_chunk()?;
    let is_sound = gix_features::hash::crc32(entry) == u32::from_be_bytes(*checksum);
    is_sound.then(|| sealed.slice(checksum.len()..))
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) enum BlameCacheKey {
    Attribution {
        identity: RepositoryIdentity,
        generation: u64,
        commit: ObjectId,
        path: GitPath,
        semantics: u32,
        object_limits: crate::ObjectLimits,
    },
    Comparison {
        identity: RepositoryIdentity,
        parent: ObjectId,
        current: ObjectId,
        semantics: u32,
    },
}

// Increment when first-parent attribution or Myers line-slider semantics change.
pub(crate) const BLAME_SEMANTICS: u32 = 1;

#[derive(Clone)]
enum BlameCacheValue {
    Attribution(CachedBlame),
    Comparison(LineMatches),
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct PackedFlightKey {
    object: ObjectCacheKey,
    max_inflated_bytes: u64,
    max_object_bytes: u64,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct PackIndexFlightKey {
    index: PackIndexCacheKey,
    // An index-only participant must never pay for a response's wider range.
    with_pack: bool,
    max_source_bytes: u64,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct PackIndexBatchFlightKey {
    identity: RepositoryIdentity,
    source_ranges: [u8; 32],
    max_source_bytes: u64,
}

impl PackIndexBatchFlightKey {
    pub(crate) fn new(
        identity: &RepositoryIdentity,
        source_ranges: [u8; 32],
        max_source_bytes: u64,
    ) -> Self {
        Self {
            identity: identity.placement(),
            source_ranges,
            max_source_bytes,
        }
    }
}

pub(crate) type PackIndexes = Vec<(MerkleHash, Arc<PackIndex>)>;

#[derive(Clone, PartialEq, Eq, Hash)]
struct GeneratedPackFlightKey {
    request: GeneratedPackCacheKey,
    options: RepositoryOptions,
}

impl PackIndexCacheKey {
    /// Key what one immutable pack determines. Every push captures a new view,
    /// so a key that named the view would discard all of it with each push.
    pub(crate) fn new(identity: &RepositoryIdentity, pack_id: MerkleHash) -> Self {
        Self {
            identity: identity.placement(),
            pack_id,
        }
    }
}

impl ObjectCacheKey {
    pub(crate) fn new(identity: &RepositoryIdentity, generation: u64, oid: ObjectId) -> Self {
        Self {
            identity: identity.clone(),
            generation,
            oid,
        }
    }
}

pub(crate) type LineMatches = Arc<crate::resident::Retained<Vec<(usize, usize)>>>;

type SharedGeneratedPackResult = std::result::Result<Arc<GeneratedPack>, Arc<Error>>;
type GeneratedPackFlight = watch::Receiver<Option<SharedGeneratedPackResult>>;

#[derive(Clone)]
enum ParsedObject {
    Blob(crate::BlobMetadata),
    Commit {
        value: crate::objects::SharedCommit,
        source_bytes: u64,
    },
    Tag {
        value: Arc<AnnotatedTag>,
        source_bytes: u64,
    },
    Tree {
        value: crate::objects::SharedTree,
        source_bytes: u64,
    },
}

#[derive(Clone)]
pub(crate) struct CachedBlame {
    pub(crate) value: SharedBlame,
    pub(crate) usage: BudgetUsage,
}

/// Cache maps that resident admission clears under pressure.
///
/// Locks cover synchronous map work only, so admission can clear them from
/// async tasks and CPU workers alike without awaiting another owner.
struct DisposableCaches {
    object_cache: std::sync::Mutex<BoundedLru<ObjectCacheKey, Arc<GitObject>>>,
    pack_bytes: std::sync::Mutex<BoundedLru<PackBytes, bytes::Bytes>>,
    pack_index_cache: std::sync::Mutex<BoundedLru<PackIndexCacheKey, Arc<PackIndex>>>,
    parsed_cache: std::sync::Mutex<BoundedLru<ObjectCacheKey, ParsedObject>>,
    blame_cache: std::sync::Mutex<BoundedLru<BlameCacheKey, BlameCacheValue>>,
}

impl crate::resident::Reclaim for DisposableCaches {
    fn reclaim(&self) -> usize {
        // Active caller/worker owners survive eviction and remain charged.
        lock(&self.object_cache).clear()
            + lock(&self.pack_bytes).clear()
            + lock(&self.pack_index_cache).clear()
            + lock(&self.parsed_cache).clear()
            + lock(&self.blame_cache).clear()
    }
}

fn lock<T>(cache: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // Map updates complete before a guard drops; a poisoned map is still sound.
    cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Shared bounded runtime state for filesystem-free repository readers.
///
/// A service constructs one runtime and reuses it across repository handles.
/// Every cache is a disposable accelerator; immutable repository metadata and
/// verified object bytes remain the only correctness authority.
pub struct RemoteGitRuntime {
    options: RuntimeOptions,
    metrics: Arc<dyn RemoteGitMetrics>,
    pack_space: Option<Arc<dyn crate::PackSpace>>,
    origin: Arc<Semaphore>,
    decode: Arc<Semaphore>,
    object_flight_admission: Arc<Semaphore>,
    pack_index_flight_admission: Arc<Semaphore>,
    generated_pack_flight_admission: Arc<Semaphore>,
    caches: Arc<DisposableCaches>,
    pack_window_bytes: usize,
    pack_windows_enabled: AtomicBool,
    packed_flights: Arc<ReadFlights<PackedFlightKey, Arc<PackedEntry>>>,
    pack_index_size_cache: Mutex<BoundedLru<PackIndexCacheKey, u64>>,
    pack_index_size_flights: Arc<ReadFlights<PackIndexCacheKey, u64>>,
    pack_index_flights: Arc<ReadFlights<PackIndexFlightKey, Arc<PackIndex>>>,
    pack_index_batch_flights: Arc<ReadFlights<PackIndexBatchFlightKey, PackIndexes>>,
    generated_pack_flights: Mutex<HashMap<GeneratedPackFlightKey, GeneratedPackFlight>>,
    negative_cache: Mutex<BoundedLru<ObjectCacheKey, Instant>>,
    tasks: TaskTracker,
    shutdown: CancellationToken,
    pub(crate) resident: Arc<crate::resident::ResidentBudget>,
    /// Room for the packed bytes of generated packs, and for objects expanded from
    /// them. A part takes them in this order.
    pub(crate) packed_room: crate::resident::Room,
    pub(crate) expanded_room: crate::resident::Room,
    /// Room for what pages read ahead of their walks along a history.
    pub(crate) ahead_room: crate::resident::Room,
    blame_flights: Arc<ReadFlights<BlameCacheKey, SharedBlame>>,
    blame_flight_admission: Arc<Semaphore>,
}

impl RemoteGitRuntime {
    /// Reserve payload capacity before allocating a retained read buffer.
    ///
    /// Evicts disposable cached owners on pressure, then rejects immediately if
    /// active owners still exhaust the runtime envelope; no output wait queue is created.
    pub async fn reserve_bytes(&self, bytes: usize) -> Result<crate::resident::ReadReservation> {
        self.resident.reserve(bytes)
    }

    pub(crate) async fn read_blame_singleflight<F, Fut>(
        self: &Arc<Self>,
        key: BlameCacheKey,
        operation: &crate::OperationContext,
        work: F,
    ) -> Result<SharedBlame>
    where
        F: FnOnce(CancellationToken, Arc<crate::budget::SharedBudget>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<SharedBlame>> + Send + 'static,
    {
        self.blame_flights
            .run(
                self,
                key,
                operation.cancellation(),
                operation.budget(),
                &self.blame_flight_admission,
                work,
            )
            .await
    }

    /// Apply this runtime's request, byte and cancellation admission to metadata capture.
    /// The returned handle retains counters and metrics without retaining runtime caches.
    pub fn read_admission(
        self: &Arc<Self>,
        limits: crate::OperationLimits,
        cancellation: CancellationToken,
    ) -> Result<Arc<dyn crab_storage::ReadAdmission>> {
        crate::RepositoryOptions::new(crate::ObjectLimits::default(), limits)?;
        Ok(
            crate::budget::OperationBudget::new(limits, Arc::clone(self))
                .read_admission(cancellation),
        )
    }

    /// Construct a validated process runtime and metrics sink.
    ///
    /// Zero object-cache bounds disable that cache. Admission bounds must be
    /// non-zero, and an enabled negative cache requires a non-zero lifetime.
    pub fn new(options: RuntimeOptions, metrics: Arc<dyn RemoteGitMetrics>) -> Result<Self> {
        Ok(Self::from_validated(options.validate()?, metrics))
    }

    /// Admit the local files of response packs through `space`.
    ///
    /// Without it, only the operation limits bound what concurrent responses write.
    #[must_use]
    pub fn with_pack_space(mut self, space: Arc<dyn crate::PackSpace>) -> Self {
        self.pack_space = Some(space);
        self
    }

    pub(crate) fn pack_space(&self) -> Option<&Arc<dyn crate::PackSpace>> {
        self.pack_space.as_ref()
    }

    fn from_validated(options: RuntimeOptions, metrics: Arc<dyn RemoteGitMetrics>) -> Self {
        let cached = [
            options.max_object_cache_bytes,
            options.max_pack_index_cache_bytes,
            options.max_parsed_cache_bytes,
            options.max_blame_cache_bytes,
            options.max_negative_cache_bytes,
        ]
        .into_iter()
        .fold(0usize, usize::saturating_add);
        let transient = usize::try_from(crate::ObjectLimits::default().max_object_bytes)
            .unwrap_or(usize::MAX)
            .saturating_mul(2);
        let resident =
            crate::resident::ResidentBudget::new(cached.saturating_add(transient), metrics.clone());
        // Windows are carved from the object-cache budget, so the resident
        // envelope and callers' memory sizing keep counting the same five caps.
        let windows = if options.max_object_cache_entries == 0 {
            0
        } else {
            options.max_object_cache_bytes / PACK_WINDOW_SHARE / PACK_WINDOW_BYTES as usize
        };
        let pack_window_bytes = windows * PACK_WINDOW_BYTES as usize;
        let caches = Arc::new(DisposableCaches {
            object_cache: std::sync::Mutex::new(BoundedLru::new(
                options.max_object_cache_entries,
                options.max_object_cache_bytes - pack_window_bytes,
            )),
            pack_bytes: std::sync::Mutex::new(BoundedLru::new(
                options.max_object_cache_entries,
                pack_window_bytes,
            )),
            pack_index_cache: std::sync::Mutex::new(BoundedLru::new(
                options.max_pack_index_cache_entries,
                options.max_pack_index_cache_bytes,
            )),
            parsed_cache: std::sync::Mutex::new(BoundedLru::new(
                options.max_parsed_cache_entries,
                options.max_parsed_cache_bytes,
            )),
            blame_cache: std::sync::Mutex::new(BoundedLru::new(
                options.max_blame_cache_entries,
                options.max_blame_cache_bytes,
            )),
        });
        resident.reclaim_from(&caches);
        Self {
            options,
            metrics,
            pack_space: None,
            origin: Arc::new(Semaphore::new(options.max_origin_concurrency)),
            decode: Arc::new(Semaphore::new(options.max_decode_concurrency)),
            object_flight_admission: Arc::new(Semaphore::new(options.max_object_flights)),
            pack_index_flight_admission: Arc::new(Semaphore::new(options.max_pack_index_flights)),
            generated_pack_flight_admission: Arc::new(Semaphore::new(
                options.max_decode_concurrency,
            )),
            caches,
            pack_windows_enabled: AtomicBool::new(true),
            pack_window_bytes,
            packed_flights: ReadFlights::new(CacheAccess::ObjectRead),
            pack_index_size_cache: Mutex::new(BoundedLru::new(
                options.max_pack_index_cache_entries,
                options.max_pack_index_cache_bytes,
            )),
            pack_index_size_flights: ReadFlights::new(CacheAccess::PackIndex),
            pack_index_flights: ReadFlights::new(CacheAccess::PackIndex),
            pack_index_batch_flights: ReadFlights::new(CacheAccess::PackIndex),
            generated_pack_flights: Mutex::new(HashMap::new()),
            negative_cache: Mutex::new(BoundedLru::new(
                options.max_negative_cache_entries,
                options.max_negative_cache_bytes,
            )),
            tasks: TaskTracker::new(),
            shutdown: CancellationToken::new(),
            packed_room: crate::resident::Room::new(resident.maximum()),
            expanded_room: crate::resident::Room::new(resident.maximum()),
            ahead_room: crate::resident::Room::new(resident.maximum()),
            resident,
            blame_flights: ReadFlights::new(CacheAccess::Blame),
            blame_flight_admission: Arc::new(Semaphore::new(options.max_decode_concurrency)),
        }
    }

    /// A runtime whose reads have this many bytes together.
    #[cfg(test)]
    pub(crate) fn with_memory(bytes: usize) -> Self {
        let runtime = Self {
            resident: crate::resident::ResidentBudget::new(bytes, Arc::new(crate::NoopMetrics)),
            packed_room: crate::resident::Room::new(bytes),
            expanded_room: crate::resident::Room::new(bytes),
            ahead_room: crate::resident::Room::new(bytes),
            ..Self::default()
        };
        runtime.resident.reclaim_from(&runtime.caches);
        runtime
    }

    /// Return the validated runtime configuration.
    #[must_use]
    pub const fn options(&self) -> RuntimeOptions {
        self.options
    }

    /// Snapshot bounded cache occupancy and active immutable work.
    pub async fn snapshot(&self) -> RuntimeSnapshot {
        let (object_entries, object_bytes) = {
            let object = lock(&self.caches.object_cache);
            (object.len(), object.resident_bytes())
        };
        let (pack_index_entries, pack_index_bytes) = {
            let pack_index = lock(&self.caches.pack_index_cache);
            (pack_index.len(), pack_index.resident_bytes())
        };
        let (parsed_entries, parsed_bytes) = {
            let parsed = lock(&self.caches.parsed_cache);
            (parsed.len(), parsed.resident_bytes())
        };
        let (blame_entries, blame_bytes) = {
            let blame = lock(&self.caches.blame_cache);
            (blame.len(), blame.resident_bytes())
        };
        let negative = self.negative_cache.lock().await;
        let (negative_entries, negative_bytes) = (negative.len(), negative.resident_bytes());
        drop(negative);
        RuntimeSnapshot {
            object_entries,
            object_bytes,
            pack_index_entries,
            pack_index_bytes,
            parsed_entries,
            parsed_bytes,
            blame_entries,
            blame_bytes,
            negative_entries,
            negative_bytes,
            active_object_flights: self.packed_flights.len().await,
            active_pack_index_flights: self
                .pack_index_size_flights
                .len()
                .await
                .saturating_add(self.pack_index_flights.len().await)
                .saturating_add(self.pack_index_batch_flights.len().await),
            active_generated_pack_flights: self.generated_pack_flights.lock().await.len(),
            active_blame_flights: self.blame_flights.len().await,
            active_blame_waiters: self.blame_flights.waiters().await,
            resident_bytes: self.resident.used(),
            resident_capacity_bytes: self.resident.maximum(),
            active_cpu_jobs: self.options.max_decode_concurrency - self.decode.available_permits(),
            active_origin_operations: self.options.max_origin_concurrency
                - self.origin.available_permits(),
        }
    }

    /// Cancel runtime work and wait for tracked tasks and operation contexts.
    ///
    /// Stop admitting new operations first. Owners must finish or drop active
    /// contexts so their tracker tokens and locator cleanup can drain. Do not
    /// await shutdown in a task that still holds a context it has yet to finish.
    pub async fn shutdown(&self) {
        self.shutdown.cancel();
        self.tasks.close();
        self.tasks.wait().await;
    }

    pub(crate) fn metrics(&self) -> &Arc<dyn RemoteGitMetrics> {
        &self.metrics
    }

    pub(crate) fn background_cancellation(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    pub(crate) fn operation_token(&self) -> TaskTrackerToken {
        self.tasks.token()
    }

    pub(crate) fn track_cleanup<F>(&self, cleanup: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.tasks.spawn(cleanup);
    }

    pub(crate) fn spawn_blocking<F, T>(&self, task: F) -> tokio::task::JoinHandle<T>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        self.tasks.spawn_blocking(task)
    }

    /// Run bounded CPU work, retaining admission until the actual worker exits.
    ///
    /// Jobs must cooperate with cancellation for prompt interruption. Dropping
    /// the waiter never detaches the worker from runtime shutdown or capacity.
    pub async fn run_cpu<F, T>(&self, cancellation: &CancellationToken, task: F) -> Result<T>
    where
        F: FnOnce() -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let lifetime = self.tasks.token();
        let permit = self.decode_permit(cancellation).await?;
        let cancellation = cancellation.clone();
        let observation =
            crate::metrics::WorkObservation::new(self.metrics.clone(), MetricKind::CpuJob, 1);
        let (result, permit, observation, lifetime) = self
            .spawn_blocking(move || {
                let result = if cancellation.is_cancelled() {
                    Err(Error::Cancelled)
                } else {
                    let result = task();
                    if cancellation.is_cancelled() && result.is_ok() {
                        Err(Error::Cancelled)
                    } else {
                        result
                    }
                };
                // A detached JoinHandle may retain its output after the worker
                // exits. Drop output before admission and tracker ownership.
                (result, permit, observation, lifetime)
            })
            .await
            .map_err(|source| Error::DecodeTask { source })?;
        drop((permit, observation, lifetime));
        result
    }

    /// Decode or verify `bytes`, with [`Self::run_cpu`] unless they are few.
    pub(crate) async fn run_sized<F, T>(
        &self,
        bytes: u64,
        cancellation: &CancellationToken,
        task: F,
    ) -> Result<T>
    where
        F: FnOnce() -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        if bytes >= INLINE_BYTES {
            return self.run_cpu(cancellation, task).await;
        }
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        task()
    }

    pub(crate) fn origin_admission(&self) -> Arc<Semaphore> {
        Arc::clone(&self.origin)
    }

    pub(crate) async fn origin_permit(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<OwnedSemaphorePermit> {
        tokio::select! {
            biased;
            () = cancellation.cancelled() => Err(Error::Cancelled),
            permit = Arc::clone(&self.origin).acquire_owned() => permit.map_err(|_| Error::Cancelled),
        }
    }

    pub(crate) async fn decode_permit(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<OwnedSemaphorePermit> {
        tokio::select! {
            biased;
            () = self.shutdown.cancelled() => Err(Error::Cancelled),
            () = cancellation.cancelled() => Err(Error::Cancelled),
            permit = Arc::clone(&self.decode).acquire_owned() => permit.map_err(|_| Error::Cancelled),
        }
    }

    pub(crate) async fn cached_object(&self, key: &ObjectCacheKey) -> Option<Arc<GitObject>> {
        let value = lock(&self.caches.object_cache).get(key);
        let cache_event = if value.is_some() { "hit" } else { "miss" };
        tracing::debug!(
            cache_kind = "object",
            cache_event,
            "remote Git cache lookup"
        );
        self.metrics.record_cache(
            CacheAccess::ObjectRead,
            if value.is_some() {
                CacheOutcome::Hit
            } else {
                CacheOutcome::Miss
            },
            1,
        );
        value
    }

    pub(crate) async fn remove_object(&self, key: &ObjectCacheKey) {
        lock(&self.caches.object_cache).remove(key);
    }

    /// Integration tests count or gate origin reads per object, which windows and
    /// entries retained from earlier reads would serve. No production caller turns
    /// them off.
    #[doc(hidden)]
    pub fn disable_pack_windows(&self) {
        self.pack_windows_enabled.store(false, Ordering::Relaxed);
    }

    pub(crate) fn pack_windows_enabled(&self) -> bool {
        self.pack_window_bytes > 0 && self.pack_windows_enabled.load(Ordering::Relaxed)
    }

    /// Largest origin read whose windows are retained.
    ///
    /// One large entry must not displace the windows that concurrent walks share.
    pub(crate) fn pack_window_retention(&self) -> u64 {
        (self.pack_window_bytes / 4).max(PACK_WINDOW_BYTES as usize) as u64
    }

    /// Return `start..end` when every window it touches is cached.
    pub(crate) async fn cached_pack_range(
        &self,
        identity: &RepositoryIdentity,
        pack_id: MerkleHash,
        start: u64,
        end: u64,
    ) -> Option<bytes::Bytes> {
        let key = PackIndexCacheKey::new(identity, pack_id);
        let first = start / PACK_WINDOW_BYTES * PACK_WINDOW_BYTES;
        let windows = {
            let mut cache = lock(&self.caches.pack_bytes);
            (first..end)
                .step_by(PACK_WINDOW_BYTES as usize)
                .map(|offset| cache.get(&PackBytes::Window(key.clone(), offset)))
                .collect::<Option<Vec<_>>>()?
        };
        let relative = usize::try_from(start - first).ok()?..usize::try_from(end - first).ok()?;
        let joined = match windows.as_slice() {
            [window] => window.clone(),
            // Only a pack's final window may be short; a short inner window
            // would shift every later byte. The copy owns its reservation.
            [inner @ .., _] => {
                if inner
                    .iter()
                    .any(|window| window.len() as u64 != PACK_WINDOW_BYTES)
                {
                    return None;
                }
                let length = windows.iter().map(bytes::Bytes::len).sum();
                let reservation = self.resident.try_reserve(length).ok()?;
                reservation.bind(windows.concat().into()).ok()?
            }
            [] => return None,
        };
        joined.get(relative.clone())?;
        Some(joined.slice(relative))
    }

    /// Retain every complete window inside one length-checked origin read.
    pub(crate) async fn cache_pack_windows(
        &self,
        identity: &RepositoryIdentity,
        pack_id: MerkleHash,
        pack_size: u64,
        start: u64,
        bytes: &bytes::Bytes,
    ) {
        if bytes.len() as u64 > self.pack_window_retention() {
            return;
        }
        let end = start + bytes.len() as u64;
        let mut windows = Vec::new();
        let mut offset = start.div_ceil(PACK_WINDOW_BYTES) * PACK_WINDOW_BYTES;
        while offset < end {
            let window_end = offset.saturating_add(PACK_WINDOW_BYTES).min(pack_size);
            if window_end > end {
                break;
            }
            let range = (offset - start) as usize..(window_end - start) as usize;
            // A slice would keep whatever `bytes` is a part of until the eviction of
            // its window. That can be far more than this read.
            let Ok(window) = self.copy_pack_bytes(&bytes[range]) else {
                break;
            };
            windows.push((offset, window));
            offset = window_end;
        }
        let key = PackIndexCacheKey::new(identity, pack_id);
        let mut cache = lock(&self.caches.pack_bytes);
        for (offset, window) in windows {
            let length = window.len();
            cache.insert(PackBytes::Window(key.clone(), offset), window, length);
        }
    }

    fn copy_pack_bytes(&self, bytes: &[u8]) -> Result<bytes::Bytes> {
        let reservation = self.resident.try_reserve(bytes.len())?;
        reservation.bind(bytes::Bytes::copy_from_slice(bytes))
    }

    /// Return the entries at `locators` that earlier batches read.
    ///
    /// `None` if the batch is too large to retain, because it would displace the
    /// entries that fetches share.
    pub(crate) fn cached_pack_entries(
        &self,
        identity: &RepositoryIdentity,
        locators: &[GitObjectLocator],
    ) -> Option<HashMap<PackedEntryKey, bytes::Bytes>> {
        let bytes = locators.iter().fold(0_u64, |bytes, locator| {
            let entry = locator.location.entry_len;
            bytes.saturating_add(entry.saturating_add(PACK_ENTRY_OVERHEAD as u64))
        });
        if !self.pack_windows_enabled() || bytes > self.pack_window_retention() {
            return None;
        }
        let mut cache = lock(&self.caches.pack_bytes);
        let entries = locators.iter().filter_map(|locator| {
            let (pack_id, offset) = (locator.pack_id, locator.location.pack_offset);
            let key = PackIndexCacheKey::new(identity, pack_id);
            let bytes = cache.get(&PackBytes::Entry(key, offset))?;
            // Read an entry again if a locator gives it another length.
            let is_whole = bytes.len() as u64 == locator.location.entry_len;
            is_whole.then_some(((pack_id, offset), bytes))
        });
        Some(entries.collect())
    }

    /// Retain entries of one batch, without the bytes that its ranges read between them.
    pub(crate) fn cache_pack_entries<'a>(
        &self,
        identity: &RepositoryIdentity,
        entries: impl Iterator<Item = (PackedEntryKey, &'a bytes::Bytes)>,
    ) {
        let mut copies = Vec::new();
        for ((pack_id, offset), bytes) in entries {
            let Ok(bytes) = self.copy_pack_bytes(bytes) else {
                break;
            };
            let key = PackIndexCacheKey::new(identity, pack_id);
            copies.push((PackBytes::Entry(key, offset), bytes));
        }
        let mut cache = lock(&self.caches.pack_bytes);
        for (key, bytes) in copies {
            let length = bytes.len() + PACK_ENTRY_OVERHEAD;
            cache.insert(key, bytes, length);
        }
    }

    /// Return the deltas that earlier responses put between the same objects.
    pub(crate) fn cached_deltas(
        &self,
        identity: &RepositoryIdentity,
        pairs: impl Iterator<Item = VersionPair>,
    ) -> HashMap<VersionPair, bytes::Bytes> {
        let identity = identity.placement();
        let mut cache = lock(&self.caches.pack_bytes);
        let found = pairs.filter_map(|pair| {
            let key = PackBytes::Delta(identity.clone(), pair);
            let delta = unsealed(&cache.get(&key)?);
            if delta.is_none() {
                cache.remove(&key);
            }
            Some((pair, delta?))
        });
        found.collect()
    }

    /// Retain the deltas of one batch, unless they would displace too much else, and return
    /// copies of them. One that finds no memory is missing.
    pub(crate) fn cache_deltas(
        &self,
        identity: &RepositoryIdentity,
        deltas: &[(VersionPair, Vec<u8>)],
    ) -> HashMap<VersionPair, bytes::Bytes> {
        let copies = deltas.iter().map_while(|(pair, entry)| {
            let copy = self.copy_pack_bytes(&sealed(entry)).ok()?;
            Some((*pair, copy))
        });
        let copies = copies.collect::<Vec<_>>();
        let length = |copy: &bytes::Bytes| copy.len() + PACK_ENTRY_OVERHEAD;
        let bytes = copies.iter().map(|(_, copy)| length(copy)).sum::<usize>();
        if bytes as u64 <= self.pack_window_retention() {
            let identity = identity.placement();
            let mut cache = lock(&self.caches.pack_bytes);
            for (pair, copy) in &copies {
                let key = PackBytes::Delta(identity.clone(), *pair);
                cache.insert(key, copy.clone(), length(copy));
            }
        }
        let deltas = copies
            .iter()
            .filter_map(|(pair, copy)| Some((*pair, unsealed(copy)?)));
        deltas.collect()
    }

    pub(crate) async fn discard_pack_bytes(&self) {
        // All of them are disposable. Clear them together so no cached bytes from a
        // corrupt pack survive a later independent retry.
        lock(&self.caches.pack_bytes).clear();
    }

    pub(crate) async fn exact_miss_is_cached(&self, key: &ObjectCacheKey) -> bool {
        let now = Instant::now();
        let mut cache = self.negative_cache.lock().await;
        match cache.get(key) {
            Some(expires) if expires > now => true,
            Some(_) => {
                cache.remove(key);
                false
            }
            None => false,
        }
    }

    pub(crate) async fn cached_commit(
        &self,
        key: &ObjectCacheKey,
        max_source_bytes: u64,
    ) -> Option<crate::objects::SharedCommit> {
        match lock(&self.caches.parsed_cache).get(key) {
            Some(ParsedObject::Commit {
                value,
                source_bytes,
            }) if source_bytes <= max_source_bytes => Some(value),
            _ => None,
        }
    }

    pub(crate) async fn cached_blame(&self, key: &BlameCacheKey) -> Option<CachedBlame> {
        let value = match lock(&self.caches.blame_cache).get(key) {
            Some(BlameCacheValue::Attribution(value)) => Some(value),
            _ => None,
        };
        self.metrics.record_cache(
            CacheAccess::Blame,
            if value.is_some() {
                CacheOutcome::Hit
            } else {
                CacheOutcome::Miss
            },
            1,
        );
        value
    }

    pub(crate) async fn insert_blame(
        &self,
        key: BlameCacheKey,
        value: SharedBlame,
        usage: BudgetUsage,
    ) {
        let bytes = blame_bytes(&value);
        let evicted = lock(&self.caches.blame_cache).insert(
            key,
            BlameCacheValue::Attribution(CachedBlame { value, usage }),
            bytes,
        );
        if evicted > 0 {
            self.metrics
                .record_cache(CacheAccess::Blame, CacheOutcome::Eviction, evicted as u64);
        }
    }

    pub(crate) async fn cached_blame_comparison(
        &self,
        identity: &RepositoryIdentity,
        parent: ObjectId,
        current: ObjectId,
    ) -> Option<LineMatches> {
        let key = BlameCacheKey::Comparison {
            identity: identity.clone(),
            parent,
            current,
            semantics: BLAME_SEMANTICS,
        };
        let value = match lock(&self.caches.blame_cache).get(&key) {
            Some(BlameCacheValue::Comparison(value)) => Some(value),
            _ => None,
        };
        tracing::debug!(target: "crab_remote_git::blame_comparison", cache_hit = value.is_some());
        value
    }

    pub(crate) async fn insert_blame_comparison(
        &self,
        identity: RepositoryIdentity,
        parent: ObjectId,
        current: ObjectId,
        matches: LineMatches,
    ) {
        let bytes = std::mem::size_of_val(matches.as_ref()).saturating_add(
            matches
                .capacity()
                .saturating_mul(std::mem::size_of::<(usize, usize)>()),
        );
        lock(&self.caches.blame_cache).insert(
            BlameCacheKey::Comparison {
                identity,
                parent,
                current,
                semantics: BLAME_SEMANTICS,
            },
            BlameCacheValue::Comparison(matches),
            bytes,
        );
    }

    pub(crate) async fn insert_commit(
        &self,
        key: ObjectCacheKey,
        commit: crate::objects::SharedCommit,
        source_bytes: u64,
    ) {
        let bytes = commit_bytes(&commit);
        lock(&self.caches.parsed_cache).insert(
            key,
            ParsedObject::Commit {
                value: commit,
                source_bytes,
            },
            bytes,
        );
    }

    pub(crate) async fn cached_tag(
        &self,
        key: &ObjectCacheKey,
        max_source_bytes: u64,
    ) -> Option<Arc<AnnotatedTag>> {
        match lock(&self.caches.parsed_cache).get(key) {
            Some(ParsedObject::Tag {
                value,
                source_bytes,
            }) if source_bytes <= max_source_bytes => Some(value),
            _ => None,
        }
    }

    pub(crate) async fn insert_tag(
        &self,
        key: ObjectCacheKey,
        tag: Arc<AnnotatedTag>,
        source_bytes: u64,
    ) {
        let bytes = tag_bytes(&tag);
        lock(&self.caches.parsed_cache).insert(
            key,
            ParsedObject::Tag {
                value: tag,
                source_bytes,
            },
            bytes,
        );
    }

    pub(crate) fn record_directory_cache(&self, hits: usize, misses: usize, evictions: usize) {
        for (outcome, count) in [
            (CacheOutcome::Hit, hits),
            (CacheOutcome::Miss, misses),
            (CacheOutcome::Eviction, evictions),
        ] {
            if count > 0 {
                self.metrics
                    .record_cache(CacheAccess::TreeMetadata, outcome, count as u64);
            }
        }
    }

    pub(crate) fn cached_blob_metadata(&self, key: &ObjectCacheKey) -> Option<crate::BlobMetadata> {
        match lock(&self.caches.parsed_cache).get(key) {
            Some(ParsedObject::Blob(metadata)) => Some(metadata),
            _ => None,
        }
    }

    pub(crate) fn insert_blob_metadata(
        &self,
        key: ObjectCacheKey,
        metadata: crate::BlobMetadata,
    ) -> usize {
        let bytes = std::mem::size_of::<ParsedObject>() + 2 * std::mem::size_of::<ObjectCacheKey>();
        lock(&self.caches.parsed_cache).insert(key, ParsedObject::Blob(metadata), bytes)
    }

    pub(crate) async fn cached_tree(
        &self,
        key: &ObjectCacheKey,
        max_source_bytes: u64,
    ) -> Option<crate::objects::SharedTree> {
        match lock(&self.caches.parsed_cache).get(key) {
            Some(ParsedObject::Tree {
                value,
                source_bytes,
            }) if source_bytes <= max_source_bytes => Some(value),
            _ => None,
        }
    }

    pub(crate) async fn insert_tree(
        &self,
        key: ObjectCacheKey,
        tree: crate::objects::SharedTree,
        source_bytes: u64,
    ) {
        let bytes = tree_bytes(&tree);
        lock(&self.caches.parsed_cache).insert(
            key,
            ParsedObject::Tree {
                value: tree,
                source_bytes,
            },
            bytes,
        );
    }

    /// A pack index that is in memory. An absent one counts as a miss, so ask only
    /// if the caller reads it then.
    pub(crate) async fn cached_pack_index(
        &self,
        key: &PackIndexCacheKey,
        max_source_bytes: u64,
    ) -> Option<Arc<PackIndex>> {
        let index = self.resident_pack_index(key, max_source_bytes);
        if index.is_none() {
            self.record_pack_index(CacheOutcome::Miss, "miss");
        }
        index
    }

    /// A pack index that is in memory, for a caller that does without an absent one.
    pub(crate) fn resident_pack_index(
        &self,
        key: &PackIndexCacheKey,
        max_source_bytes: u64,
    ) -> Option<Arc<PackIndex>> {
        let index = lock(&self.caches.pack_index_cache)
            .get(key)
            .filter(|index| index.source_bytes <= max_source_bytes)?;
        self.record_pack_index(CacheOutcome::Hit, "hit");
        Some(index)
    }

    fn record_pack_index(&self, outcome: CacheOutcome, cache_event: &'static str) {
        self.metrics
            .record_cache(CacheAccess::PackIndex, outcome, 1);
        tracing::debug!(
            cache_kind = "pack_index",
            cache_event,
            "remote Git cache lookup"
        );
    }

    pub(crate) async fn insert_pack_index(&self, key: PackIndexCacheKey, index: Arc<PackIndex>) {
        self.insert_pack_index_source_size(key.clone(), index.source_bytes)
            .await;
        let bytes = index.resident_bytes();
        let evicted = lock(&self.caches.pack_index_cache).insert(key, index, bytes);
        if evicted > 0 {
            self.metrics.record_cache(
                CacheAccess::PackIndex,
                CacheOutcome::Eviction,
                evicted as u64,
            );
        }
    }

    pub(crate) async fn cached_pack_index_source_size(
        &self,
        key: &PackIndexCacheKey,
    ) -> Option<u64> {
        self.pack_index_size_cache.lock().await.get(key)
    }

    pub(crate) async fn insert_pack_index_source_size(
        &self,
        key: PackIndexCacheKey,
        source_bytes: u64,
    ) {
        let _ = self.pack_index_size_cache.lock().await.insert(
            key,
            source_bytes,
            std::mem::size_of::<u64>(),
        );
    }

    pub(crate) async fn load_pack_index_size_singleflight<F, Fut>(
        self: &Arc<Self>,
        key: PackIndexCacheKey,
        cancellation: &CancellationToken,
        budget: &crate::budget::OperationBudget,
        work: F,
    ) -> Result<u64>
    where
        F: FnOnce(CancellationToken, Arc<crate::budget::SharedBudget>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<u64>> + Send + 'static,
    {
        let runtime = self.clone();
        self.pack_index_size_flights
            .run(
                self,
                key.clone(),
                cancellation,
                budget,
                &self.pack_index_flight_admission,
                move |cancellation, budget| async move {
                    // Publish before retiring the producer to prevent duplicate HEADs.
                    if let Some(size) = runtime.cached_pack_index_source_size(&key).await {
                        return Ok(size);
                    }
                    let size = work(cancellation, budget).await?;
                    runtime.insert_pack_index_source_size(key, size).await;
                    Ok(size)
                },
            )
            .await
    }

    pub(crate) async fn load_pack_index_singleflight<F, Fut>(
        self: &Arc<Self>,
        key: PackIndexCacheKey,
        max_source_bytes: u64,
        with_pack: bool,
        cancellation: &CancellationToken,
        budget: &crate::budget::OperationBudget,
        work: F,
    ) -> Result<Arc<PackIndex>>
    where
        F: FnOnce(CancellationToken, Arc<crate::budget::SharedBudget>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<PackIndex>> + Send + 'static,
    {
        let flight_key = PackIndexFlightKey {
            index: key.clone(),
            with_pack,
            max_source_bytes,
        };
        let runtime = self.clone();
        self.pack_index_flights
            .run(
                self,
                flight_key,
                cancellation,
                budget,
                &self.pack_index_flight_admission,
                move |cancellation, budget| async move {
                    // Admission may outlast an earlier producer; reuse only a cache
                    // entry within this caller's source-byte limit.
                    if let Some(index) = runtime.cached_pack_index(&key, max_source_bytes).await {
                        return Ok(index);
                    }
                    let index = Arc::new(work(cancellation, budget).await?);
                    runtime.insert_pack_index(key, index.clone()).await;
                    Ok(index)
                },
            )
            .await
    }

    pub(crate) async fn load_pack_indexes_singleflight<F, Fut>(
        self: &Arc<Self>,
        key: PackIndexBatchFlightKey,
        cancellation: &CancellationToken,
        budget: &crate::budget::OperationBudget,
        work: F,
    ) -> Result<PackIndexes>
    where
        F: FnOnce(CancellationToken, Arc<crate::budget::SharedBudget>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<PackIndexes>> + Send + 'static,
    {
        let runtime = self.clone();
        self.pack_index_batch_flights
            .run(
                self,
                key.clone(),
                cancellation,
                budget,
                &self.pack_index_flight_admission,
                move |cancellation, budget| async move {
                    let indexes = work(cancellation, budget).await?;
                    // Publish only after every member passed its descriptor and
                    // index checks. A corrupt sibling must not populate the cache.
                    for (pack_id, index) in &indexes {
                        runtime
                            .insert_pack_index(
                                PackIndexCacheKey::new(&key.identity, *pack_id),
                                Arc::clone(index),
                            )
                            .await;
                    }
                    Ok(indexes)
                },
            )
            .await
    }

    pub(crate) async fn generate_pack_singleflight<F, Fut>(
        self: &Arc<Self>,
        key: GeneratedPackCacheKey,
        options: RepositoryOptions,
        cancellation: &CancellationToken,
        work: F,
    ) -> Result<Arc<GeneratedPack>>
    where
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<GeneratedPack>> + Send + 'static,
    {
        let flight_key = GeneratedPackFlightKey {
            request: key,
            options,
        };
        let mut work = Some(work);
        let mut coalesced = false;
        let mut receiver = if let Some(receiver) = self
            .generated_pack_flights
            .lock()
            .await
            .get(&flight_key)
            .cloned()
        {
            coalesced = true;
            receiver
        } else {
            let admission = tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                permit = Arc::clone(&self.generated_pack_flight_admission).acquire_owned() => {
                    permit.map_err(|_| Error::Cancelled)?
                }
            };
            let mut flights = self.generated_pack_flights.lock().await;
            if let Some(receiver) = flights.get(&flight_key) {
                coalesced = true;
                drop(admission);
                receiver.clone()
            } else {
                let (sender, receiver) = watch::channel(None);
                flights.insert(flight_key.clone(), receiver.clone());
                let runtime = Arc::clone(self);
                let task_key = flight_key;
                let task_work = work.take().ok_or(Error::InternalInvariant {
                    invariant: "new generated-pack flight has no work",
                })?;
                self.tasks.spawn(async move {
                    let _admission = admission;
                    let result = task_work(runtime.background_cancellation())
                        .await
                        .map(Arc::new)
                        .map_err(Arc::new);
                    runtime
                        .generated_pack_flights
                        .lock()
                        .await
                        .remove(&task_key);
                    let _ = sender.send(Some(result));
                });
                receiver
            }
        };
        if coalesced {
            self.metrics
                .record_cache(CacheAccess::GeneratedPack, CacheOutcome::Coalesced, 1);
        }

        loop {
            let completed = receiver.borrow().clone();
            if let Some(result) = completed {
                drop(receiver);
                return match result {
                    Ok(pack) => Ok(pack),
                    Err(source) => match Arc::try_unwrap(source) {
                        Ok(error) => Err(error),
                        Err(source) => Err(Error::SharedRead { source }),
                    },
                };
            }
            tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                changed = receiver.changed() => {
                    if changed.is_err() {
                        return Err(Error::InternalInvariant {
                            invariant: "generated-pack flight ended without a result",
                        });
                    }
                }
            }
        }
    }

    pub(crate) async fn read_packed_singleflight<F, Fut>(
        self: &Arc<Self>,
        key: ObjectCacheKey,
        max_inflated_bytes: u64,
        max_object_bytes: u64,
        cancellation: &CancellationToken,
        budget: &crate::budget::OperationBudget,
        work: F,
    ) -> Result<Arc<PackedEntry>>
    where
        F: FnOnce(CancellationToken, Arc<crate::budget::SharedBudget>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<PackedEntry>> + Send + 'static,
    {
        let key = PackedFlightKey {
            object: key,
            max_inflated_bytes,
            max_object_bytes,
        };
        self.packed_flights
            .run(
                self,
                key,
                cancellation,
                budget,
                &self.object_flight_admission,
                move |cancellation, budget| async move {
                    work(cancellation, budget).await.map(Arc::new)
                },
            )
            .await
    }

    pub(crate) async fn insert_object(&self, key: ObjectCacheKey, object: Arc<GitObject>) {
        let bytes = object
            .data
            .len()
            .saturating_add(object.chain.as_deref().map_or(0, std::mem::size_of_val))
            .saturating_add(std::mem::size_of::<GitObject>());
        let evicted = lock(&self.caches.object_cache).insert(key, object, bytes);
        if evicted > 0 {
            self.metrics.record_cache(
                CacheAccess::ObjectRead,
                CacheOutcome::Eviction,
                evicted as u64,
            );
        }
    }

    pub(crate) async fn insert_exact_miss(&self, key: ObjectCacheKey) {
        let bytes =
            std::mem::size_of::<ObjectCacheKey>().saturating_add(std::mem::size_of::<Instant>());
        self.negative_cache.lock().await.insert(
            key,
            Instant::now() + self.options.negative_cache_ttl,
            bytes,
        );
    }
}

fn commit_bytes(commit: &Commit) -> usize {
    std::mem::size_of::<Commit>()
        .saturating_add(
            commit
                .parents
                .capacity()
                .saturating_mul(std::mem::size_of::<ObjectId>()),
        )
        .saturating_add(commit.author.name.len())
        .saturating_add(commit.author.email.len())
        .saturating_add(commit.committer.name.len())
        .saturating_add(commit.committer.email.len())
        .saturating_add(commit.encoding.as_ref().map_or(0, bytes::Bytes::len))
        .saturating_add(commit.message.len())
        .saturating_add(
            commit
                .signature_headers
                .iter()
                .map(|header| {
                    std::mem::size_of_val(header)
                        .saturating_add(header.name.len())
                        .saturating_add(header.value.len())
                })
                .sum::<usize>(),
        )
}

pub(crate) fn blame_bytes(blame: &Blame) -> usize {
    std::mem::size_of::<Blame>()
        .saturating_add(blame.path.as_bytes().len())
        .saturating_add(
            blame
                .ranges
                .capacity()
                .saturating_mul(std::mem::size_of::<crate::BlameRange>()),
        )
        .saturating_add(
            blame
                .ranges
                .iter()
                .map(|range| {
                    range
                        .source_path
                        .as_bytes()
                        .len()
                        .saturating_add(commit_bytes(&range.commit))
                })
                .sum::<usize>(),
        )
}

fn tag_bytes(tag: &AnnotatedTag) -> usize {
    std::mem::size_of::<AnnotatedTag>()
        .saturating_add(tag.name.len())
        .saturating_add(tag.message.len())
        .saturating_add(tag.signature.as_ref().map_or(0, bytes::Bytes::len))
        .saturating_add(tag.tagger.as_ref().map_or(0, |tagger| {
            tagger.name.len().saturating_add(tagger.email.len())
        }))
}

fn tree_bytes(tree: &[RawTreeEntry]) -> usize {
    std::mem::size_of::<Vec<RawTreeEntry>>()
        .saturating_add(
            tree.len()
                .saturating_mul(std::mem::size_of::<RawTreeEntry>()),
        )
        .saturating_add(tree.iter().map(|entry| entry.name.len()).sum::<usize>())
}

impl Default for RemoteGitRuntime {
    fn default() -> Self {
        Self::from_validated(RuntimeOptions::default(), Arc::new(NoopMetrics))
    }
}

#[cfg(test)]
mod tests;
