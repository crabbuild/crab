mod read_flight;
use read_flight::ReadFlights;

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crab_xet::hash::MerkleHash;
use gix_hash::ObjectId;
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tokio_util::task::task_tracker::TaskTrackerToken;

use crate::budget::BudgetUsage;
use crate::cache::BoundedLru;
use crate::objects::RawTreeEntry;
use crate::reader::{GitObject, PackIndex, PackedEntry};
use crate::{
    AnnotatedTag, Blame, CacheOutcome, Commit, Error, GeneratedPack, GeneratedPackCacheKey,
    GitPath, MetricKind, MetricObservation, NoopMetrics, RemoteGitMetrics, RepositoryIdentity,
    RepositoryOptions, Result, SharedBlame,
};

pub(crate) const PACK_WINDOW_BYTES: u64 = 4 * 1024;
// Raw pack windows take this fraction of the object-cache byte budget.
const PACK_WINDOW_SHARE: usize = 8;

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
    /// An eighth holds raw 4-KiB pack windows; verified objects use the rest.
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
            max_pack_index_cache_entries: 256,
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
            identity: identity.clone(),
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
    pub(crate) fn new(identity: &RepositoryIdentity, pack_id: MerkleHash) -> Self {
        Self {
            identity: identity.clone(),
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
    pack_windows: std::sync::Mutex<BoundedLru<(PackIndexCacheKey, u64), bytes::Bytes>>,
    pack_index_cache: std::sync::Mutex<BoundedLru<PackIndexCacheKey, Arc<PackIndex>>>,
    parsed_cache: std::sync::Mutex<BoundedLru<ObjectCacheKey, ParsedObject>>,
    blame_cache: std::sync::Mutex<BoundedLru<BlameCacheKey, BlameCacheValue>>,
}

impl crate::resident::Reclaim for DisposableCaches {
    fn reclaim(&self) -> usize {
        // Active caller/worker owners survive eviction and remain charged.
        lock(&self.object_cache).clear()
            + lock(&self.pack_windows).clear()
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
            pack_windows: std::sync::Mutex::new(BoundedLru::new(windows, pack_window_bytes)),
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
            packed_flights: ReadFlights::new(),
            pack_index_size_cache: Mutex::new(BoundedLru::new(
                options.max_pack_index_cache_entries,
                options.max_pack_index_cache_bytes,
            )),
            pack_index_size_flights: ReadFlights::new(),
            pack_index_flights: ReadFlights::new(),
            pack_index_batch_flights: ReadFlights::new(),
            generated_pack_flights: Mutex::new(HashMap::new()),
            negative_cache: Mutex::new(BoundedLru::new(
                options.max_negative_cache_entries,
                options.max_negative_cache_bytes,
            )),
            tasks: TaskTracker::new(),
            shutdown: CancellationToken::new(),
            resident,
            blame_flights: ReadFlights::new(),
            blame_flight_admission: Arc::new(Semaphore::new(options.max_decode_concurrency)),
        }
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
        self.metrics.record(MetricObservation {
            kind: MetricKind::Cache,
            value: u64::from(value.is_some()),
            duration: None,
            outcome: None,
            cache: Some(if value.is_some() {
                CacheOutcome::Hit
            } else {
                CacheOutcome::Miss
            }),
        });
        value
    }

    pub(crate) async fn remove_object(&self, key: &ObjectCacheKey) {
        lock(&self.caches.object_cache).remove(key);
    }

    /// Integration tests count or gate origin reads per object, which windows
    /// retained from earlier reads would serve. No production caller turns
    /// windows off.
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
            let mut cache = lock(&self.caches.pack_windows);
            (first..end)
                .step_by(PACK_WINDOW_BYTES as usize)
                .map(|offset| cache.get(&(key.clone(), offset)))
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
            // A slice would pin the whole read buffer past its window's
            // eviction, so a partial window is copied under its own reservation.
            let window = if range.len() == bytes.len() {
                bytes.clone()
            } else {
                let Ok(window) = self
                    .resident
                    .try_reserve(range.len())
                    .and_then(|reservation| {
                        reservation.bind(bytes::Bytes::copy_from_slice(&bytes[range]))
                    })
                else {
                    break;
                };
                window
            };
            windows.push((offset, window));
            offset = window_end;
        }
        let key = PackIndexCacheKey::new(identity, pack_id);
        let mut cache = lock(&self.caches.pack_windows);
        for (offset, window) in windows {
            let length = window.len();
            cache.insert((key.clone(), offset), window, length);
        }
    }

    pub(crate) async fn discard_pack_windows(&self) {
        // All windows are disposable. Clear them together so no cached bytes
        // from a corrupt pack survive a later independent retry.
        lock(&self.caches.pack_windows).clear();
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
        self.metrics.record(MetricObservation {
            kind: MetricKind::Cache,
            value: u64::from(value.is_some()),
            duration: None,
            outcome: None,
            cache: Some(if value.is_some() {
                CacheOutcome::Hit
            } else {
                CacheOutcome::Miss
            }),
        });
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
            self.metrics.record(MetricObservation {
                kind: MetricKind::Cache,
                value: evicted as u64,
                duration: None,
                outcome: None,
                cache: Some(CacheOutcome::Eviction),
            });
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

    pub(crate) async fn cached_pack_index(
        &self,
        key: &PackIndexCacheKey,
        max_source_bytes: u64,
    ) -> Option<Arc<PackIndex>> {
        let value = lock(&self.caches.pack_index_cache)
            .get(key)
            .filter(|index| index.source_bytes <= max_source_bytes);
        let cache_event = if value.is_some() { "hit" } else { "miss" };
        tracing::debug!(
            cache_kind = "pack_index",
            cache_event,
            "remote Git cache lookup"
        );
        value
    }

    pub(crate) async fn insert_pack_index(&self, key: PackIndexCacheKey, index: Arc<PackIndex>) {
        self.insert_pack_index_source_size(key.clone(), index.source_bytes)
            .await;
        let bytes = index.resident_bytes();
        let evicted = lock(&self.caches.pack_index_cache).insert(key, index, bytes);
        if evicted > 0 {
            self.metrics.record(MetricObservation {
                kind: MetricKind::Cache,
                value: evicted as u64,
                duration: None,
                outcome: None,
                cache: Some(CacheOutcome::Eviction),
            });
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
            self.metrics.record(MetricObservation {
                kind: MetricKind::Cache,
                value: 1,
                duration: None,
                outcome: None,
                cache: Some(CacheOutcome::Coalesced),
            });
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
            .saturating_add(std::mem::size_of::<GitObject>());
        let evicted = lock(&self.caches.object_cache).insert(key, object, bytes);
        if evicted > 0 {
            self.metrics.record(MetricObservation {
                kind: MetricKind::Cache,
                value: evicted as u64,
                duration: None,
                outcome: None,
                cache: Some(CacheOutcome::Eviction),
            });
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
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use bytes::Bytes;
    use gix_pack::data::entry::Header;

    use super::*;

    #[test]
    fn runtime_rejects_zero_admission_and_zero_enabled_negative_ttl() {
        for options in [
            RuntimeOptions {
                max_origin_concurrency: 0,
                ..RuntimeOptions::default()
            },
            RuntimeOptions {
                max_decode_concurrency: 0,
                ..RuntimeOptions::default()
            },
            RuntimeOptions {
                negative_cache_ttl: Duration::ZERO,
                ..RuntimeOptions::default()
            },
        ] {
            assert!(RemoteGitRuntime::new(options, Arc::new(NoopMetrics)).is_err());
        }
    }

    #[test]
    fn zero_cache_bounds_are_a_supported_disabled_mode() {
        let options = RuntimeOptions {
            max_object_cache_entries: 0,
            max_object_cache_bytes: 0,
            max_negative_cache_entries: 0,
            max_negative_cache_bytes: 0,
            negative_cache_ttl: Duration::ZERO,
            ..RuntimeOptions::default()
        };
        assert!(RemoteGitRuntime::new(options, Arc::new(NoopMetrics)).is_ok());
    }

    #[tokio::test]
    async fn blame_comparisons_preserve_direction_and_repository_scope() {
        let runtime = RemoteGitRuntime::default();
        let identity = RepositoryIdentity::new("memory", "repo", 1).unwrap();
        let other = RepositoryIdentity::new("memory", "other", 1).unwrap();
        let parent = ObjectId::empty_blob(gix_hash::Kind::Sha1);
        let current = ObjectId::empty_tree(gix_hash::Kind::Sha1);
        let matches = Arc::new(crate::resident::Retained::new(
            vec![(0, 1)],
            runtime.resident.reserve(128).unwrap(),
        ));
        runtime
            .insert_blame_comparison(identity.clone(), parent, current, matches.clone())
            .await;
        let cached = runtime
            .cached_blame_comparison(&identity, parent, current)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&matches, &cached));
        assert!(
            runtime
                .cached_blame_comparison(&identity, current, parent)
                .await
                .is_none()
        );
        assert!(
            runtime
                .cached_blame_comparison(&other, parent, current)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn evicted_results_remain_charged_until_their_last_owner_exits() {
        let runtime = RemoteGitRuntime {
            resident: crate::resident::ResidentBudget::new(4096, Arc::new(NoopMetrics)),
            ..RemoteGitRuntime::default()
        };
        runtime.resident.reclaim_from(&runtime.caches);
        let identity = RepositoryIdentity::new("memory", "repo", 1).unwrap();
        let parent = ObjectId::empty_blob(gix_hash::Kind::Sha1);
        let current = ObjectId::empty_tree(gix_hash::Kind::Sha1);
        let retained = Arc::new(crate::resident::Retained::new(
            vec![(0, 0)],
            runtime.resident.reserve(1024).unwrap(),
        ));
        runtime
            .insert_blame_comparison(identity.clone(), parent, current, retained.clone())
            .await;
        assert!(matches!(
            runtime.reserve_bytes(3000).await,
            Err(Error::LimitExceeded {
                limit: "resident read bytes",
                ..
            })
        ));
        assert!(
            runtime
                .cached_blame_comparison(&identity, parent, current)
                .await
                .is_none()
        );
        assert_eq!(runtime.resident.used(), 1152);
        drop(retained);
        let bytes = runtime
            .reserve_bytes(3000)
            .await
            .unwrap()
            .bind(Bytes::from(vec![0; 3000]))
            .unwrap();
        let clone = bytes.clone();
        drop(bytes);
        assert_eq!(runtime.resident.used(), 3128);
        drop(clone);
        assert_eq!(runtime.resident.used(), 0);
    }

    #[tokio::test]
    async fn worker_admission_evicts_cached_objects_under_pressure() {
        let runtime = RemoteGitRuntime::default();
        let identity = RepositoryIdentity::new("memory", "repo", 1).unwrap();
        let oid = ObjectId::empty_blob(gix_hash::Kind::Sha1);
        let key = ObjectCacheKey::new(&identity, 1, oid);
        let data = runtime
            .resident
            .reserve(1024)
            .unwrap()
            .bind(Bytes::from(vec![0; 1024]))
            .unwrap();
        runtime
            .insert_object(
                key.clone(),
                Arc::new(GitObject {
                    oid,
                    kind: gix_object::Kind::Blob,
                    data,
                }),
            )
            .await;
        // Delta resolution admits its results on blocking CPU workers.
        let resident = runtime.resident.clone();
        let admitted = tokio::task::spawn_blocking(move || {
            resident
                .reserve(resident.maximum() - crate::resident::OWNER_BYTES)
                .is_ok()
        })
        .await
        .unwrap();
        assert_eq!(
            (admitted, runtime.cached_object(&key).await.is_none()),
            (true, true)
        );
    }

    #[tokio::test]
    async fn blame_results_and_comparisons_share_one_capacity() {
        let runtime = Arc::new(
            RemoteGitRuntime::new(
                RuntimeOptions {
                    max_blame_cache_entries: 1,
                    ..RuntimeOptions::default()
                },
                Arc::new(NoopMetrics),
            )
            .unwrap(),
        );
        let identity = RepositoryIdentity::new("memory", "repo", 1).unwrap();
        let parent = ObjectId::empty_blob(gix_hash::Kind::Sha1);
        let current = ObjectId::empty_tree(gix_hash::Kind::Sha1);
        let path = GitPath::new(Bytes::from_static(b"file")).unwrap();
        runtime
            .insert_blame_comparison(
                identity.clone(),
                parent,
                current,
                Arc::new(crate::resident::Retained::new(
                    vec![(0, 0)],
                    runtime.resident.reserve(128).unwrap(),
                )),
            )
            .await;
        let key = BlameCacheKey::Attribution {
            identity: identity.clone(),
            generation: 1,
            commit: current,
            path: path.clone(),
            semantics: BLAME_SEMANTICS,
            object_limits: crate::ObjectLimits::default(),
        };
        let usage =
            crate::budget::OperationBudget::new(crate::OperationLimits::default(), runtime.clone())
                .usage()
                .await;
        runtime
            .insert_blame(
                key.clone(),
                SharedBlame::new(
                    Blame {
                        commit: current,
                        path: path.clone(),
                        ranges: Vec::new(),
                    },
                    runtime.resident.reserve(1024).unwrap(),
                ),
                usage,
            )
            .await;
        assert!(
            runtime
                .cached_blame_comparison(&identity, parent, current)
                .await
                .is_none()
        );
        assert_eq!(runtime.snapshot().await.blame_entries, 1);
        runtime
            .insert_blame_comparison(
                identity.clone(),
                parent,
                current,
                Arc::new(crate::resident::Retained::new(
                    vec![(0, 0)],
                    runtime.resident.reserve(128).unwrap(),
                )),
            )
            .await;
        assert!(runtime.cached_blame(&key).await.is_none());
        assert_eq!(runtime.snapshot().await.blame_entries, 1);
    }

    #[tokio::test]
    async fn object_cache_isolates_provider_repository_and_placement_generation() {
        let runtime = RemoteGitRuntime::default();
        let oid = ObjectId::empty_blob(gix_hash::Kind::Sha1);
        let object = Arc::new(GitObject {
            oid,
            kind: gix_object::Kind::Blob,
            data: Bytes::new(),
        });
        let source =
            RepositoryIdentity::new("provider-a", "repository-a", 1).expect("source identity");
        let other_provider =
            RepositoryIdentity::new("provider-b", "repository-a", 1).expect("provider identity");
        let other_repository =
            RepositoryIdentity::new("provider-a", "repository-b", 1).expect("repository identity");
        let other_placement =
            RepositoryIdentity::new("provider-a", "repository-a", 2).expect("placement identity");
        runtime
            .insert_object(ObjectCacheKey::new(&source, 7, oid), object)
            .await;
        assert!(
            runtime
                .cached_object(&ObjectCacheKey::new(&source, 7, oid))
                .await
                .is_some()
        );
        for identity in [other_provider, other_repository, other_placement] {
            assert!(
                runtime
                    .cached_object(&ObjectCacheKey::new(&identity, 7, oid))
                    .await
                    .is_none()
            );
        }
        assert!(
            runtime
                .cached_object(&ObjectCacheKey::new(&source, 8, oid))
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn disabled_object_cache_never_retains_verified_bytes() {
        let options = RuntimeOptions {
            max_object_cache_entries: 0,
            max_object_cache_bytes: 0,
            ..RuntimeOptions::default()
        };
        let runtime = RemoteGitRuntime::new(options, Arc::new(NoopMetrics)).expect("runtime");
        let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
        let oid = ObjectId::empty_blob(gix_hash::Kind::Sha1);
        let key = ObjectCacheKey::new(&identity, 1, oid);
        runtime
            .insert_object(
                key.clone(),
                Arc::new(GitObject {
                    oid,
                    kind: gix_object::Kind::Blob,
                    data: Bytes::new(),
                }),
            )
            .await;
        assert!(runtime.cached_object(&key).await.is_none());
    }

    #[tokio::test]
    async fn parsed_cache_does_not_bypass_a_stricter_object_limit() {
        let runtime = RemoteGitRuntime::default();
        let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
        let oid = ObjectId::empty_tree(gix_hash::Kind::Sha1);
        let key = ObjectCacheKey::new(&identity, 1, oid);
        runtime
            .insert_tree(
                key.clone(),
                Arc::new(crate::resident::Retained::new(
                    Vec::new(),
                    runtime.resident.reserve(128).unwrap(),
                )),
                10,
            )
            .await;

        assert!(runtime.cached_tree(&key, 9).await.is_none());
        assert!(runtime.cached_tree(&key, 10).await.is_some());
    }

    #[tokio::test]
    async fn pack_index_cache_retains_multiple_packs_and_evicts_by_lru_order() {
        let options = RuntimeOptions {
            max_pack_index_cache_entries: 2,
            max_pack_index_cache_bytes: 4_096,
            ..RuntimeOptions::default()
        };
        let runtime = RemoteGitRuntime::new(options, Arc::new(NoopMetrics)).expect("runtime");
        let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
        let pack_ids = [
            crab_xet::hash::compute_data_hash(b"pack-one"),
            crab_xet::hash::compute_data_hash(b"pack-two"),
            crab_xet::hash::compute_data_hash(b"pack-three"),
        ];
        let keys = pack_ids.map(|pack_id| PackIndexCacheKey::new(&identity, pack_id));
        for key in keys.iter().take(2) {
            runtime
                .insert_pack_index(
                    key.clone(),
                    Arc::new(PackIndex {
                        _reservation: None,
                        object_ids: Vec::new(),
                        pack_offsets: Vec::new(),
                        crc32: Vec::new(),
                        offset_order: Vec::new(),
                        pack_data_end: 0,
                        pack_checksum: [0; 20],
                        external_delta_bases: Vec::new(),
                        source_bytes: 32,
                    }),
                )
                .await;
        }
        assert!(runtime.cached_pack_index(&keys[0], 32).await.is_some());
        assert!(runtime.cached_pack_index(&keys[1], 32).await.is_some());
        runtime
            .insert_pack_index(
                keys[2].clone(),
                Arc::new(PackIndex {
                    _reservation: None,
                    object_ids: Vec::new(),
                    pack_offsets: Vec::new(),
                    crc32: Vec::new(),
                    offset_order: Vec::new(),
                    pack_data_end: 0,
                    pack_checksum: [0; 20],
                    external_delta_bases: Vec::new(),
                    source_bytes: 32,
                }),
            )
            .await;

        assert!(runtime.cached_pack_index(&keys[0], 32).await.is_none());
        assert!(runtime.cached_pack_index(&keys[1], 32).await.is_some());
        assert!(runtime.cached_pack_index(&keys[2], 32).await.is_some());
    }

    #[tokio::test]
    async fn pack_index_size_singleflight_coalesces_concurrent_heads() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
        let key = PackIndexCacheKey::new(
            &identity,
            crab_xet::hash::compute_data_hash(b"pack-index-size"),
        );
        let starts = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let first_runtime = Arc::clone(&runtime);
        let first_starts = Arc::clone(&starts);
        let first_gate = Arc::clone(&gate);
        let first_key = key.clone();
        let first = tokio::spawn(async move {
            first_runtime
                .load_pack_index_size_singleflight(
                    first_key,
                    &CancellationToken::new(),
                    &crate::budget::OperationBudget::new(
                        crate::OperationLimits::default(),
                        first_runtime.clone(),
                    ),
                    move |_, _| async move {
                        first_starts.fetch_add(1, Ordering::SeqCst);
                        let permit = first_gate.acquire().await.expect("size gate open");
                        permit.forget();
                        Ok(128)
                    },
                )
                .await
        });
        while starts.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }

        let second_runtime = Arc::clone(&runtime);
        let second = tokio::spawn(async move {
            second_runtime
                .load_pack_index_size_singleflight(
                    key,
                    &CancellationToken::new(),
                    &crate::budget::OperationBudget::new(
                        crate::OperationLimits::default(),
                        second_runtime.clone(),
                    ),
                    |_, _| async { Ok(256) },
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        gate.add_permits(1);
        assert_eq!(first.await.expect("first joins").expect("first size"), 128);
        assert_eq!(
            second.await.expect("second joins").expect("second size"),
            128
        );
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn completed_size_flight_publishes_cache_before_retirement() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
        let key = PackIndexCacheKey::new(&identity, crab_xet::hash::compute_data_hash(b"index"));
        let cancel = CancellationToken::new();
        let first = runtime
            .load_pack_index_size_singleflight(
                key.clone(),
                &cancel,
                &crate::budget::OperationBudget::new(
                    crate::OperationLimits::default(),
                    runtime.clone(),
                ),
                |_, _| async { Ok(128) },
            )
            .await
            .unwrap();
        let second = runtime
            .load_pack_index_size_singleflight(
                key,
                &cancel,
                &crate::budget::OperationBudget::new(
                    crate::OperationLimits::default(),
                    runtime.clone(),
                ),
                |_, _| async { Ok(256) },
            )
            .await
            .unwrap();
        assert_eq!((first, second), (128, 128));
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn retired_index_flight_reuses_only_cache_within_the_source_limit() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
        let key = PackIndexCacheKey::new(&identity, crab_xet::hash::compute_data_hash(b"index"));
        let index = Arc::new(PackIndex {
            _reservation: None,
            object_ids: Vec::new(),
            pack_offsets: Vec::new(),
            crc32: Vec::new(),
            offset_order: Vec::new(),
            pack_data_end: 0,
            pack_checksum: [0; 20],
            external_delta_bases: Vec::new(),
            source_bytes: 128,
        });
        runtime
            .insert_pack_index(key.clone(), Arc::clone(&index))
            .await;
        let cancel = CancellationToken::new();
        let reused = runtime
            .load_pack_index_singleflight(
                key.clone(),
                128,
                &cancel,
                &crate::budget::OperationBudget::new(
                    crate::OperationLimits::default(),
                    runtime.clone(),
                ),
                |_, _| async {
                    Err(Error::InternalInvariant {
                        invariant: "cached index must not be fetched twice",
                    })
                },
            )
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&index, &reused));
        let strict = runtime
            .load_pack_index_singleflight(
                key,
                64,
                &cancel,
                &crate::budget::OperationBudget::new(
                    crate::OperationLimits::default(),
                    runtime.clone(),
                ),
                |_, _| async {
                    Err(Error::LimitExceeded {
                        limit: "pack index bytes",
                        actual: 128,
                        maximum: 64,
                    })
                },
            )
            .await
            .err()
            .unwrap();
        let error = match &strict {
            Error::SharedRead { source } => source.as_ref(),
            error => error,
        };
        assert!(matches!(
            error,
            Error::LimitExceeded {
                limit: "pack index bytes",
                ..
            }
        ));
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn negative_cache_is_generation_scoped_and_expires() {
        let options = RuntimeOptions {
            negative_cache_ttl: Duration::from_millis(1),
            ..RuntimeOptions::default()
        };
        let runtime = RemoteGitRuntime::new(options, Arc::new(NoopMetrics)).expect("runtime");
        let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
        let oid = ObjectId::empty_blob(gix_hash::Kind::Sha1);
        let first = ObjectCacheKey::new(&identity, 1, oid);
        let next = ObjectCacheKey::new(&identity, 2, oid);
        runtime.insert_exact_miss(first.clone()).await;

        assert!(runtime.exact_miss_is_cached(&first).await);
        assert!(!runtime.exact_miss_is_cached(&next).await);
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert!(!runtime.exact_miss_is_cached(&first).await);
    }

    #[tokio::test]
    async fn packed_singleflight_separates_incompatible_decode_limits() {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
        let key = ObjectCacheKey::new(&identity, 1, ObjectId::empty_blob(gix_hash::Kind::Sha1));
        let starts = Arc::new(AtomicUsize::new(0));
        let first_starts = Arc::clone(&starts);
        let first_cancellation = CancellationToken::new();
        let first_budget =
            crate::budget::OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
        let first = runtime.read_packed_singleflight(
            key.clone(),
            1,
            1,
            &first_cancellation,
            &first_budget,
            move |_, _| async move {
                first_starts.fetch_add(1, Ordering::SeqCst);
                tokio::task::yield_now().await;
                Ok(PackedEntry {
                    header: Header::Blob,
                    inflated: Bytes::new(),
                })
            },
        );
        let second_starts = Arc::clone(&starts);
        let second_cancellation = CancellationToken::new();
        let second_budget =
            crate::budget::OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
        let second = runtime.read_packed_singleflight(
            key,
            2,
            2,
            &second_cancellation,
            &second_budget,
            move |_, _| async move {
                second_starts.fetch_add(1, Ordering::SeqCst);
                tokio::task::yield_now().await;
                Ok(PackedEntry {
                    header: Header::Blob,
                    inflated: Bytes::new(),
                })
            },
        );

        let (first, second) = tokio::join!(first, second);
        assert!(first.is_ok());
        assert!(second.is_ok());
        assert_eq!(starts.load(Ordering::SeqCst), 2);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn distinct_object_flights_wait_at_the_configured_admission_bound() {
        let options = RuntimeOptions {
            max_object_flights: 1,
            ..RuntimeOptions::default()
        };
        let runtime = Arc::new(
            RemoteGitRuntime::new(options, Arc::new(NoopMetrics)).expect("bounded runtime"),
        );
        let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
        let first_key =
            ObjectCacheKey::new(&identity, 1, ObjectId::empty_blob(gix_hash::Kind::Sha1));
        let second_key =
            ObjectCacheKey::new(&identity, 1, ObjectId::empty_tree(gix_hash::Kind::Sha1));
        let started = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let first_runtime = Arc::clone(&runtime);
        let first_started = Arc::clone(&started);
        let first_gate = Arc::clone(&gate);
        let first = tokio::spawn(async move {
            first_runtime
                .read_packed_singleflight(
                    first_key,
                    1,
                    1,
                    &CancellationToken::new(),
                    &crate::budget::OperationBudget::new(
                        crate::OperationLimits::default(),
                        first_runtime.clone(),
                    ),
                    move |_, _| async move {
                        first_started.fetch_add(1, Ordering::SeqCst);
                        let permit = first_gate.acquire().await.expect("gate open");
                        permit.forget();
                        Ok(PackedEntry {
                            header: Header::Blob,
                            inflated: Bytes::new(),
                        })
                    },
                )
                .await
        });
        while started.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        let second_runtime = Arc::clone(&runtime);
        let second_started = Arc::clone(&started);
        let second = tokio::spawn(async move {
            second_runtime
                .read_packed_singleflight(
                    second_key,
                    1,
                    1,
                    &CancellationToken::new(),
                    &crate::budget::OperationBudget::new(
                        crate::OperationLimits::default(),
                        second_runtime.clone(),
                    ),
                    move |_, _| async move {
                        second_started.fetch_add(1, Ordering::SeqCst);
                        Ok(PackedEntry {
                            header: Header::Tree,
                            inflated: Bytes::new(),
                        })
                    },
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(started.load(Ordering::SeqCst), 1);
        gate.add_permits(1);
        assert!(first.await.expect("first joins").is_ok());
        assert!(second.await.expect("second joins").is_ok());
        assert_eq!(started.load(Ordering::SeqCst), 2);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_cancels_and_joins_tracked_blocking_work() {
        let runtime = RemoteGitRuntime::default();
        let cancellation = runtime.background_cancellation();
        let finished = Arc::new(AtomicBool::new(false));
        let worker_finished = Arc::clone(&finished);
        let (entered_sender, entered_receiver) = tokio::sync::oneshot::channel();
        let worker = runtime.spawn_blocking(move || {
            let _ = entered_sender.send(());
            while !cancellation.is_cancelled() {
                std::thread::yield_now();
            }
            worker_finished.store(true, Ordering::SeqCst);
        });
        entered_receiver.await.expect("worker starts");

        tokio::time::timeout(Duration::from_secs(1), runtime.shutdown())
            .await
            .expect("shutdown joins blocking work");
        assert!(finished.load(Ordering::SeqCst));
        worker.await.expect("blocking worker joins without panic");
    }
}
