use std::{
    collections::HashMap,
    hash::Hash,
    sync::{
        Arc, Mutex as StdMutex, MutexGuard,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use crab_remote_git::{
    OperationContext, RemoteGitRepository, RemoteGitRuntime, RemoteGitSnapshot, RepositoryOptions,
    Revision,
};
use crab_storage::{Store, StoreLayout};
use tokio::sync::{Mutex, OnceCell, RwLock};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{gateway::Repository, metrics::Metrics};

const FULL_MAINTENANCE_IDLE_DELAY: Duration = Duration::from_secs(5);
const MAX_CACHED_SNAPSHOTS: usize = 64;
const MAX_CAPSULE_READ_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const CAPSULE_CHECKPOINT_THRESHOLD: u32 = 32;

struct CachedReadView {
    observed_at: tokio::time::Instant,
    view: Arc<ReadView>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct CapsuleFrontier {
    pub count: u32,
    pub bytes: u64,
    root_digest: [u8; 32],
}

impl CapsuleFrontier {
    // This is the folded position, not a capture of subsequent ref-head writes.
    // Publication must still validate the optimistic parent under its ref lease.
    pub(crate) fn from_checkpoint(
        root: &crab_metadata::capsule_protocol::RootRecord,
    ) -> Option<Self> {
        (root.root().checkpoint().is_some() && root.root().capsule_frontier().is_empty()).then(
            || Self {
                root_digest: *blake3::hash(root.digest().as_bytes()).as_bytes(),
                ..Self::default()
            },
        )
    }

    pub(crate) fn from_view(
        view: &crab_read::capsule_protocol::CapsuleRepositoryView,
        branch: &str,
    ) -> Self {
        Self {
            count: view.ref_capsule_count(branch),
            bytes: view.ref_frontier_bytes(branch),
            root_digest: *blake3::hash(view.root().digest().as_bytes()).as_bytes(),
        }
    }

    pub(crate) fn matches_root(&self, root: &crab_metadata::capsule_protocol::RootRecord) -> bool {
        self.root_digest == *blake3::hash(root.digest().as_bytes()).as_bytes()
    }
}

/// Immutable Capsule repository state shared by requests.
pub(crate) struct ReadView {
    state_digest: String,
    root_digest: [u8; 32],
    remote: RemoteGitRepository,
    capsule_frontiers: HashMap<String, CapsuleFrontier>,
    snapshots: Mutex<HashMap<String, Arc<OnceCell<RemoteGitSnapshot>>>>,
}

impl ReadView {
    pub(crate) fn remote(&self) -> &RemoteGitRepository {
        &self.remote
    }

    pub(crate) fn capsule_frontier(&self, ref_name: &str) -> CapsuleFrontier {
        self.capsule_frontiers
            .get(ref_name)
            .copied()
            .unwrap_or(CapsuleFrontier {
                root_digest: self.root_digest,
                ..CapsuleFrontier::default()
            })
    }

    pub(crate) async fn snapshot(
        &self,
        revision: &str,
        operation: &OperationContext,
    ) -> crate::Result<RemoteGitSnapshot> {
        let cell = {
            let mut snapshots = self.snapshots.lock().await;
            bounded_cell(&mut snapshots, revision.to_owned(), MAX_CACHED_SNAPSHOTS)
        };
        cell.get_or_try_init(|| async {
            self.remote
                .snapshot(&Revision::parse(revision)?, operation)
                .await
                .map_err(Into::into)
        })
        .await
        .cloned()
    }
}

fn bounded_cell<K, V>(
    cache: &mut HashMap<K, Arc<OnceCell<V>>>,
    key: K,
    capacity: usize,
) -> Arc<OnceCell<V>>
where
    K: Eq + Hash,
{
    if !cache.contains_key(&key) && cache.len() >= capacity {
        cache.clear();
    }
    Arc::clone(
        cache
            .entry(key)
            .or_insert_with(|| Arc::new(OnceCell::new())),
    )
}

/// Singleflight refresh and immutable generation reuse for one repository.
pub(crate) struct ReadViewCache {
    cached: RwLock<Option<CachedReadView>>,
    refresh: Mutex<()>,
}

/// Coalesces repository maintenance until the local write burst is idle.
pub(crate) struct WriteMaintenance {
    epoch: AtomicU64,
    active: AtomicUsize,
    state: StdMutex<MaintenanceState>,
}

struct MaintenanceState {
    scheduled: CancellationToken,
    running: bool,
}

impl WriteMaintenance {
    pub(crate) fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            active: AtomicUsize::new(0),
            state: StdMutex::new(MaintenanceState {
                scheduled: CancellationToken::new(),
                running: false,
            }),
        }
    }

    pub(crate) fn begin(&self) {
        self.record_batch();
        self.active.fetch_add(1, Ordering::AcqRel);
        self.state().scheduled.cancel();
    }

    pub(crate) fn record_batch(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn finish(&self, parent: &CancellationToken) -> Option<(u64, CancellationToken)> {
        if self.active.fetch_sub(1, Ordering::AcqRel) != 1 {
            return None;
        }
        let epoch = self.epoch.load(Ordering::Acquire);
        if !self.is_idle_at(epoch) {
            return None;
        }
        let token = parent.child_token();
        self.state().scheduled = token.clone();
        Some((epoch, token))
    }

    fn start(&self, epoch: u64) -> bool {
        let mut state = self.state();
        if state.running || state.scheduled.is_cancelled() || !self.is_idle_at(epoch) {
            return false;
        }
        state.running = true;
        state.scheduled = CancellationToken::new();
        true
    }

    fn complete_pass(&self, epoch: u64) -> Option<u64> {
        let mut state = self.state();
        let next = self.epoch.load(Ordering::Acquire);
        if next != epoch && self.is_idle_at(next) {
            state.scheduled.cancel();
            state.scheduled = CancellationToken::new();
            return Some(next);
        }
        state.running = false;
        None
    }

    fn stop(&self) {
        self.state().running = false;
    }

    #[cfg(test)]
    pub(crate) fn current_epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    fn is_idle_at(&self, epoch: u64) -> bool {
        self.active.load(Ordering::Acquire) == 0 && self.epoch.load(Ordering::Acquire) == epoch
    }

    fn state(&self) -> MutexGuard<'_, MaintenanceState> {
        match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

impl ReadViewCache {
    pub(crate) fn new() -> Self {
        Self {
            cached: RwLock::new(None),
            refresh: Mutex::new(()),
        }
    }

    pub(crate) async fn current(
        &self,
        repository: &Repository,
        runtime: Arc<RemoteGitRuntime>,
        options: RepositoryOptions,
        cancel: &CancellationToken,
    ) -> crate::Result<Arc<ReadView>> {
        self.current_from(
            &repository.layout,
            &repository.layout,
            &repository.identity,
            runtime,
            options,
            cancel,
        )
        .await
    }

    async fn current_from(
        &self,
        origin: &StoreLayout<Store>,
        read_layout: &StoreLayout<Store>,
        identity: &crab_remote_git::RepositoryIdentity,
        runtime: Arc<RemoteGitRuntime>,
        options: RepositoryOptions,
        cancel: &CancellationToken,
    ) -> crate::Result<Arc<ReadView>> {
        let requested_at = tokio::time::Instant::now();
        let _refresh = self.refresh.lock().await;
        if let Some(view) = self.observed_since(requested_at).await {
            return Ok(view);
        }
        // Coalesce only requests that began before this observation started.
        // A write can finish while immutable metadata is being assembled.
        let observed_at = tokio::time::Instant::now();
        let root = crab_metadata::capsule_protocol::load_root(origin).await?;
        let cached = self
            .cached
            .read()
            .await
            .as_ref()
            .map(|cached| Arc::clone(&cached.view));
        if let Some(view) = cached {
            let activity =
                crab_read::capsule_protocol::read_activity_from_root(origin, &root).await?;
            // The owner fingerprint covers the root and every visible
            // ref transaction. Recheck it on every request; a TTL would
            // hide another gateway's acknowledged publication.
            if view.state_digest == activity.state_digest() {
                *self.cached.write().await = Some(CachedReadView {
                    observed_at,
                    view: Arc::clone(&view),
                });
                return Ok(view);
            }
        }
        let capsule = crab_read::capsule_protocol::open_git_view_from_root(
            read_layout,
            root,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: MAX_CAPSULE_READ_BYTES,
                max_frontier_bytes: MAX_CAPSULE_READ_BYTES,
            },
        )
        .await?;
        let state_digest = capsule.state_digest();
        let root_digest = *blake3::hash(capsule.root().digest().as_bytes()).as_bytes();
        let capsule_frontiers = capsule
            .refs()
            .keys()
            .map(|name| (name.clone(), CapsuleFrontier::from_view(&capsule, name)))
            .collect();
        let remote = capsule
            .git_repository_from_store(
                read_layout.clone(),
                identity.clone(),
                runtime,
                options,
                MAX_CAPSULE_READ_BYTES,
                cancel,
                None,
            )
            .await?;
        let view = Arc::new(ReadView {
            state_digest,
            root_digest,
            remote,
            capsule_frontiers,
            snapshots: Mutex::new(HashMap::new()),
        });
        *self.cached.write().await = Some(CachedReadView {
            observed_at,
            view: Arc::clone(&view),
        });
        Ok(view)
    }

    pub(crate) async fn invalidate(&self) {
        *self.cached.write().await = None;
    }

    async fn observed_since(&self, requested_at: tokio::time::Instant) -> Option<Arc<ReadView>> {
        self.cached
            .read()
            .await
            .as_ref()
            .filter(|cached| cached.observed_at >= requested_at)
            .map(|cached| Arc::clone(&cached.view))
    }
}

impl Repository {
    pub(crate) async fn client_read_view(
        &self,
        runtime: Arc<RemoteGitRuntime>,
        options: RepositoryOptions,
        cancel: &CancellationToken,
    ) -> crate::Result<Arc<ReadView>> {
        let Some(reader) = &self.edge_reader else {
            return self
                .read_views
                .current(self, runtime, options, cancel)
                .await;
        };
        reader
            .views
            .current_from(
                &self.layout,
                &reader.layout,
                &reader.identity,
                runtime,
                options,
                cancel,
            )
            .await
    }

    pub(crate) async fn invalidate_read_views(&self) {
        self.read_views.invalidate().await;
        if let Some(reader) = &self.edge_reader {
            reader.views.invalidate().await;
        }
    }
}

pub(crate) fn schedule_readability(
    repository: &Repository,
    cancel: CancellationToken,
    epoch: u64,
    tasks: &TaskTracker,
    metrics: Metrics,
) {
    let layout = repository.layout.clone();
    let maintenance = Arc::clone(&repository.maintenance);
    tasks.spawn(async move {
        let mut epoch = epoch;
        if !wait_for_idle(&maintenance, &cancel, epoch).await || !maintenance.start(epoch) {
            return;
        }
        loop {
            // A disk that cannot be measured has no room for merges.
            let scratch = crate::mutation::background_scratch(&metrics).unwrap_or_default();
            let result = crab_remote::checkpoint::maintain_capsule_repository(
                &layout,
                CAPSULE_CHECKPOINT_THRESHOLD,
                MAX_CAPSULE_READ_BYTES,
                scratch,
                &cancel,
            )
            .await;
            if let Err(error) = result {
                maintenance.stop();
                match error {
                    crab_remote::checkpoint::CheckpointError::Cancelled
                        if cancel.is_cancelled() => {}
                    error => {
                        tracing::warn!(%error, "S3 repository background read maintenance failed");
                    }
                }
                return;
            }
            let Some(next) = maintenance.complete_pass(epoch) else {
                return;
            };
            epoch = next;
            if !wait_for_idle(&maintenance, &cancel, epoch).await {
                maintenance.stop();
                return;
            }
        }
    });
}

async fn wait_for_idle(
    maintenance: &WriteMaintenance,
    cancel: &CancellationToken,
    epoch: u64,
) -> bool {
    // Let a short write burst accumulate in Capsule ref state so one owner
    // can checkpoint it instead of racing every acknowledgement with maintenance.
    tokio::select! {
        () = cancel.cancelled() => false,
        () = tokio::time::sleep(FULL_MAINTENANCE_IDLE_DELAY) => maintenance.is_idle_at(epoch),
    }
}

#[cfg(test)]
#[path = "repository_tests.rs"]
mod tests;
