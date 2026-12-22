use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use bytes::Bytes;
use crab_coordination::{GcFenceHeartbeat, GcFenceLease, PushLock};
use crab_git::incoming_pack::GeneratedObject;
use crab_metadata::git_visibility;
use crab_remote_git::{EntryMode, OperationKind, RemoteGitRepository};
use gix_hash::ObjectId;
use gix_object::{Kind, bstr::BString, tree};
use md5::Digest as _;
use tokio::sync::{Notify, Semaphore, oneshot};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::protocol::lfs_attributes_line;
use crate::{
    attributes,
    gateway::Repository,
    metrics::{Metrics, ScratchFailure, ScratchPurpose},
    repository::CapsuleFrontier,
};

#[cfg(test)]
mod scaling_profile;

#[cfg(test)]
mod manifest_checkpoint_tests;

mod physical_checkpoints;
use physical_checkpoints::revalidate_cached_branch;
mod tree_appends;
use tree_appends::PreparedAppends;

const LOCK_TTL: Duration = Duration::from_secs(300);
const REF_LOCK_TTL: Duration = Duration::from_secs(30);
const MAX_GENERATED_PACK_BYTES: u64 = 512 * 1024 * 1024;
const PACK_SCRATCH_BASE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_QUEUED_WRITES_PER_REF: usize = 64;
const MAX_TRACKED_REFS: usize = 256;
const MAX_WARM_BRANCH_STATE_BYTES: usize = 128 * 1024 * 1024;
const WARM_BRANCH_STATE_EVICTION_BYTES: usize = MAX_WARM_BRANCH_STATE_BYTES * 3 / 4;
const ATTRIBUTE_CHECKPOINT_BATCHES: usize = 64;
const WRITE_QUEUE_TIMEOUT: Duration = Duration::from_secs(60);
const BATCH_COLLECTION_DELAY: Duration = Duration::from_millis(10);
const MAX_MUTATIONS_PER_BATCH: usize = 32;
const MAX_BATCHES_PER_FENCE_BURST: usize = 8;
const MAX_MUTATION_BATCH_BYTES: usize = 32 * 1024 * 1024;
const MAX_REPREPARE_ATTEMPTS: usize = 8;
// Checkpoint the gateway's linked history by count or physical read budget.
const FOREGROUND_CAPSULE_THRESHOLD: u32 = 500;
const FOREGROUND_CAPSULE_BYTES: u64 = MAX_CAPSULE_READ_BYTES / 2;
const TREE_PAGE_SIZE: usize = 4_096;
const CHECKPOINT_PUBLICATION_CONCURRENCY: usize = 4;
// Consolidate before the 8 MiB checkpoint footer forces physical work into
// foreground admission. Small checkpoints benefit from retaining their packs.
const PHYSICAL_CHECKPOINT_CONTROL_BYTES: u64 = 4 * 1024 * 1024;
const PHYSICAL_CHECKPOINT_MIN_PACKS: u32 = 1_024;
const GENERATED_TREE_DELTA_DEPTH: u32 = 8;
const GENERATED_TREE_ANCHOR_REUSE_BATCHES: u32 = 64;
const MAX_GENERATED_TREE_DELTA_BYTES: usize = 32 * 1024 * 1024;
const MAX_CAPSULE_READ_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub(crate) type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("object path resolves through a non-directory")]
    NotDirectory,
    #[error("object path names a directory")]
    IsDirectory,
    #[error("the nearest .gitattributes entry cannot carry an LFS tracking rule")]
    InvalidAttributes,
    #[error("object write precondition failed")]
    PreconditionFailed,
    #[error("conditional delete target does not exist")]
    ConditionalTargetMissing,
    #[error("repository mutation was cancelled")]
    Cancelled,
    #[error("repository write queue is full")]
    Overloaded,
    #[error("repository write queue wait timed out")]
    AdmissionTimeout,
    #[error("repository write admission state is unavailable")]
    AdmissionState,
    #[error("warm branch state does not cover the requested Git path")]
    WarmStateMiss,
    #[error("batched repository mutation failed")]
    Batch(#[source] Arc<Error>),
    #[error("system clock is before the Unix epoch")]
    Clock(#[from] std::time::SystemTimeError),
    #[error("repository read failed")]
    Remote(#[from] crab_remote_git::Error),
    #[error("repository capsule read failed")]
    Read(#[from] crab_read::ReadError),
    #[error("Git object encoding failed")]
    Object(#[from] gix_object::encode::Error),
    #[error("Git object hashing failed")]
    Hash(#[from] gix_hash::hasher::Error),
    #[error("temporary pack I/O failed")]
    Io(#[from] std::io::Error),
    #[error("temporary pack capacity is unavailable")]
    Capacity(#[from] crate::metrics::ScratchCapacityError),
    #[error("generated pack validation failed")]
    Pack(#[from] crab_git::incoming_pack::IncomingPackError),
    #[error("generated pack preparation failed")]
    Prepare(#[from] crab_git::incoming_pack::PreparePackError),
    #[error("repository storage failed")]
    Storage(#[from] crab_storage::StorageError),
    #[error("repository metadata failed")]
    Metadata(#[from] crab_metadata::error::MetadataError),
    #[error("repository coordination failed")]
    Coordination(#[from] crab_coordination::CoordinationError),
    #[error("repository publication admission failed")]
    Publication(#[from] crab_remote::publication::Error),
    #[error("repository publication failed")]
    Write(#[from] crab_write::WriteError),
    #[error("repository capsule checkpoint failed")]
    Checkpoint(#[from] crab_remote::checkpoint::CheckpointError),
    #[error("mutation worker failed")]
    Worker(#[from] tokio::task::JoinError),
    #[error("S3 attribute persistence failed")]
    Attributes(#[source] Box<crate::Error>),
}

impl From<crate::Error> for Error {
    fn from(error: crate::Error) -> Self {
        match error {
            crate::Error::Remote(source) => Self::Remote(source),
            crate::Error::Read(source) => Self::Read(source),
            crate::Error::Metadata(source) => Self::Metadata(source),
            crate::Error::Write(source) => Self::Write(source),
            error => Self::Attributes(Box::new(error)),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Change {
    Put {
        bytes: Bytes,
        // Large S3 bodies are committed as LFS pointers. The same commit must
        // teach Git how to materialize that pointer for ordinary clones.
        track_lfs: bool,
        attributes: Box<attributes::PutAttributes>,
        condition: PutCondition,
    },
    Attributes {
        expected: ObjectId,
        attributes: Box<attributes::PutAttributes>,
    },
    Delete {
        condition: DeleteCondition,
    },
}

#[derive(Clone, Debug, Default)]
pub(crate) enum PutCondition {
    #[default]
    None,
    IfNoneMatchAny,
    IfMatch {
        object: ObjectId,
        etag: String,
        attributes_present: bool,
    },
}

#[derive(Clone, Debug, Default)]
pub(crate) enum DeleteCondition {
    #[default]
    None,
    IfMatchAny {
        missing: MissingDeleteResult,
    },
    IfMatch {
        object: ObjectId,
        etag: String,
        attributes_present: bool,
        missing: MissingDeleteResult,
    },
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum MissingDeleteResult {
    PreconditionFailed,
    NotFound,
}

#[derive(Clone, Debug)]
pub(crate) struct Outcome {
    pub(crate) etag: Option<String>,
}

pub(crate) struct Coordinator {
    runtime: Arc<crab_remote_git::RemoteGitRuntime>,
    options: crab_remote_git::RepositoryOptions,
    admission: WriteAdmission,
    checkpoints: Arc<CheckpointScheduler>,
    tasks: TaskTracker,
    metrics: Metrics,
}

struct BatchContext {
    runtime: Arc<crab_remote_git::RemoteGitRuntime>,
    options: crab_remote_git::RepositoryOptions,
    checkpoints: Arc<CheckpointScheduler>,
    tasks: TaskTracker,
    metrics: Metrics,
}

impl Coordinator {
    pub(crate) fn new(
        runtime: Arc<crab_remote_git::RemoteGitRuntime>,
        options: crab_remote_git::RepositoryOptions,
        cancellation: CancellationToken,
        metrics: Metrics,
    ) -> Self {
        Self {
            runtime,
            options,
            admission: WriteAdmission::default(),
            checkpoints: Arc::new(CheckpointScheduler::new(cancellation, metrics.clone())),
            tasks: TaskTracker::new(),
            metrics,
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.checkpoints.cancellation.cancel();
        self.tasks.close();
        // Workers register maintenance before exiting. Drain that ownership
        // chain before the read runtime or Tokio can close catalog handles.
        self.tasks.wait().await;
        self.checkpoints.shutdown().await;
    }

    pub(crate) async fn apply(
        &self,
        repository: &Repository,
        branch: &str,
        path: &crab_remote_git::GitPath,
        change: Change,
        principal: &str,
        cancel: &CancellationToken,
    ) -> Result<Outcome> {
        // Register before checking shutdown, so a request that can spawn a
        // worker cannot race the tracker's final empty observation.
        let _request = self.tasks.token();
        check_cancelled(&self.checkpoints.cancellation)?;
        async {
            let mutation = Mutation {
                path: path.clone(),
                change,
                principal: principal.to_owned(),
            };
            let mut queued = self
                .admission
                .enqueue(&repository.config.name, branch, mutation)?;
            let deadline = tokio::time::Instant::now() + WRITE_QUEUE_TIMEOUT;
            loop {
                let permit = tokio::select! {
                    result = &mut queued.result => {
                        break result.map_err(|_| Error::AdmissionState)?;
                    }
                    () = cancel.cancelled() => break Err(Error::Cancelled),
                    () = self.checkpoints.cancellation.cancelled() => break Err(Error::Cancelled),
                    () = tokio::time::sleep_until(deadline) => break Err(Error::AdmissionTimeout),
                    permit = Arc::clone(&queued.queue.gate).acquire_owned() => {
                        permit.map_err(|_| Error::AdmissionState)?
                    }
                };
                match queued.result.try_recv() {
                    Ok(result) => break result,
                    Err(oneshot::error::TryRecvError::Closed) => {
                        break Err(Error::AdmissionState);
                    }
                    Err(oneshot::error::TryRecvError::Empty) => {}
                }
                tokio::select! {
                    () = cancel.cancelled() => break Err(Error::Cancelled),
                    () = self.checkpoints.cancellation.cancelled() => break Err(Error::Cancelled),
                    () = tokio::time::sleep_until(deadline) => break Err(Error::AdmissionTimeout),
                    () = tokio::time::sleep(BATCH_COLLECTION_DELAY) => {}
                }
                let batch = queued.queue.take_batch()?;
                if batch.is_empty() {
                    drop(permit);
                    continue;
                }
                let repository = Repository::clone(repository);
                repository.maintenance.begin();
                let context = BatchContext {
                    runtime: Arc::clone(&self.runtime),
                    options: self.options,
                    metrics: self.metrics.clone(),
                    checkpoints: Arc::clone(&self.checkpoints),
                    tasks: self.tasks.clone(),
                };
                let branch = branch.to_owned();
                let queue = Arc::clone(&queued.queue);
                // Renewal loss stops this admitted worker, not the service or
                // sibling queues. Server shutdown still cancels every child.
                let worker_cancel = self.checkpoints.cancellation.child_token();
                // A drained batch owns every accepted mutation. Detaching it
                // prevents one disconnected HTTP caller from cancelling peers.
                self.tasks.spawn(async move {
                    Self::apply_batch(&repository, context, &branch, &queue, batch, &worker_cancel)
                        .await;
                    drop(permit);
                });
            }
        }
        .await
    }

    pub(crate) fn manifest(
        &self,
        repository: &str,
        branch: &str,
        tip: ObjectId,
    ) -> Option<Arc<attributes::Manifest>> {
        self.admission.manifest(repository, branch, Some(tip))
    }

    pub(crate) async fn complete_manifest(
        &self,
        repository: &Repository,
        branch: &str,
        tip: ObjectId,
    ) -> crate::Result<Option<Arc<attributes::Manifest>>> {
        if let Some(manifest) = self.manifest(&repository.config.name, branch, tip) {
            // A mixed Git/S3 namespace still needs canonical tree listing.
            // Its pinned warm manifest already proves this; replaying history
            // cannot make it complete and can stall the first listing page.
            return Ok(manifest.is_complete().then_some(manifest));
        }
        if let Some(manifest) =
            self.admission
                .complete_manifest(&repository.config.name, branch, tip)
        {
            return Ok(Some(manifest));
        }
        let manifest = repository.attributes.load(tip).await?;
        if !manifest.is_complete() {
            return Ok(None);
        }
        self.admission.store_complete_manifest(
            &repository.config.name,
            branch,
            tip,
            Arc::clone(&manifest),
        );
        Ok(Some(manifest))
    }

    async fn apply_batch(
        repository: &Repository,
        context: BatchContext,
        branch: &str,
        queue: &RefQueue,
        mut batch: Vec<PendingMutation>,
        cancel: &CancellationToken,
    ) {
        let mut deferred_planned = None;
        if batch
            .first()
            .is_some_and(|pending| pending.mutation.is_planned())
        {
            Self::apply_one_batch(
                repository,
                &context,
                branch,
                queue,
                batch,
                FenceUse::Acquire,
                cancel,
            )
            .await;
        } else {
            match GcWriterFences::acquire(repository, cancel).await {
                Ok(fences) => {
                    let mut burst_batches = 0usize;
                    for index in 0..MAX_BATCHES_PER_FENCE_BURST {
                        Self::apply_one_batch(
                            repository,
                            &context,
                            branch,
                            queue,
                            batch,
                            FenceUse::Held,
                            cancel,
                        )
                        .await;
                        burst_batches += 1;
                        if index + 1 == MAX_BATCHES_PER_FENCE_BURST {
                            break;
                        }
                        tokio::select! {
                            () = cancel.cancelled() => break,
                            () = tokio::time::sleep(BATCH_COLLECTION_DELAY) => {}
                        }
                        batch = match queue.take_batch() {
                            Ok(batch) if batch.is_empty() => break,
                            Ok(batch) => batch,
                            Err(error) => {
                                tracing::warn!(%error, "S3 write queue could not continue its fence burst");
                                break;
                            }
                        };
                        // Count each publication during retained-fence bursts so a
                        // running maintenance owner observes later writes and
                        // schedules another pass instead of missing that work.
                        repository.maintenance.record_batch();
                        if batch
                            .first()
                            .is_some_and(|pending| pending.mutation.is_planned())
                        {
                            deferred_planned = Some(batch);
                            break;
                        }
                    }
                    fences.release().await;
                    context.metrics.record_mutation_fence_burst(burst_batches);
                    if let Some(batch) = deferred_planned {
                        Self::apply_one_batch(
                            repository,
                            &context,
                            branch,
                            queue,
                            batch,
                            FenceUse::Acquire,
                            cancel,
                        )
                        .await;
                    }
                }
                Err(error) => reject_batch(batch, error),
            }
        }
        let idle_maintenance = repository.maintenance.finish(cancel);
        if let Some((epoch, maintenance_cancel)) = idle_maintenance {
            crate::repository::schedule_readability(
                repository,
                maintenance_cancel,
                epoch,
                &context.tasks,
            );
        }
    }

    async fn apply_one_batch(
        repository: &Repository,
        context: &BatchContext,
        branch: &str,
        queue: &RefQueue,
        batch: Vec<PendingMutation>,
        fences: FenceUse,
        cancel: &CancellationToken,
    ) {
        let input_bytes = batch.iter().fold(0usize, |total, pending| {
            total.saturating_add(pending.mutation.estimated_bytes())
        });
        for pending in &batch {
            context
                .metrics
                .record_mutation_queue_wait(pending.queued_at.elapsed().as_secs_f64());
        }
        let _observation = context
            .metrics
            .start_mutation_batch(batch.len(), input_bytes);
        let mutations = batch
            .iter()
            .map(|pending| pending.mutation.clone())
            .collect::<Vec<_>>();
        let planned = mutations.len() == 1 && mutations[0].is_planned();
        let results = if planned {
            match mutations.into_iter().next() {
                Some(mutation) => Ok(vec![
                    apply_admitted(
                        repository,
                        Arc::clone(&context.runtime),
                        context.options,
                        mutation,
                        ApplyRequest {
                            branch,
                            plan_id: None,
                            metrics: &context.metrics,
                            state: Some(&queue.state),
                            checkpoints: Some(&context.checkpoints),
                        },
                        cancel,
                    )
                    .await,
                ]),
                None => Err(std::io::Error::other("planned mutation batch is empty").into()),
            }
        } else {
            let request = ApplyRequest {
                branch,
                plan_id: None,
                metrics: &context.metrics,
                state: Some(&queue.state),
                checkpoints: Some(&context.checkpoints),
            };
            match fences {
                FenceUse::Acquire => {
                    apply_batch_admitted(
                        repository,
                        Arc::clone(&context.runtime),
                        context.options,
                        mutations,
                        request,
                        cancel,
                    )
                    .await
                }
                FenceUse::Held => {
                    let result = apply_with_fences(
                        repository,
                        Arc::clone(&context.runtime),
                        context.options,
                        mutations,
                        request,
                        cancel,
                    )
                    .await;
                    if result.is_ok() {
                        repository.invalidate_read_views().await;
                    }
                    result
                }
            }
        };
        match results {
            Ok(results) => {
                for (pending, result) in batch.into_iter().zip(results) {
                    let _ = pending.result.send(result);
                }
            }
            Err(error) => {
                let error = Arc::new(error);
                for pending in batch {
                    let _ = pending.result.send(Err(Error::Batch(Arc::clone(&error))));
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum FenceUse {
    Acquire,
    Held,
}

fn reject_batch(batch: Vec<PendingMutation>, error: Error) {
    let error = Arc::new(error);
    for pending in batch {
        let _ = pending.result.send(Err(Error::Batch(Arc::clone(&error))));
    }
}

#[cfg(test)]
async fn apply(
    repository: &Repository,
    runtime: Arc<crab_remote_git::RemoteGitRuntime>,
    options: crab_remote_git::RepositoryOptions,
    branch: &str,
    path: &crab_remote_git::GitPath,
    change: Change,
    principal: &str,
    cancel: &CancellationToken,
) -> Result<Outcome> {
    Coordinator::new(runtime, options, cancel.clone(), Metrics::new().unwrap())
        .apply(repository, branch, path, change, principal, cancel)
        .await
}

#[derive(Default)]
struct WriteAdmission {
    refs: std::sync::Mutex<HashMap<String, Arc<RefQueue>>>,
    complete_manifests: std::sync::Mutex<HashMap<String, CachedCompleteManifest>>,
    warm_bytes: Arc<AtomicUsize>,
}

struct CachedCompleteManifest {
    tip: ObjectId,
    manifest: Arc<attributes::Manifest>,
    bytes: usize,
}

struct RefQueue {
    gate: Arc<Semaphore>,
    admitted: AtomicUsize,
    pending: std::sync::Mutex<VecDeque<PendingMutation>>,
    state: BranchState,
}

struct CachedBranchState {
    tip: Option<ObjectId>,
    transaction: Option<String>,
    manifest: Arc<attributes::Manifest>,
    tree: WarmTree,
    bytes: usize,
    batches_since_checkpoint: usize,
    capsule_frontier: Option<CapsuleFrontier>,
}

struct BranchState {
    cached: std::sync::Mutex<Option<CachedBranchState>>,
    warm_bytes: Arc<AtomicUsize>,
}

struct CheckpointJob {
    repository: Repository,
    branch: String,
    commit: ObjectId,
    manifest: attributes::Manifest,
    manifest_permit: tokio::sync::OwnedSemaphorePermit,
}

struct CheckpointRefState {
    running: bool,
    pending: Option<CheckpointJob>,
}

struct CheckpointScheduler {
    physical_repositories: std::sync::Mutex<HashSet<String>>,
    physical_permits: Arc<Semaphore>,
    refs: std::sync::Mutex<HashMap<String, CheckpointRefState>>,
    permits: Arc<Semaphore>,
    manifest_bytes: Arc<Semaphore>,
    cancellation: CancellationToken,
    active: AtomicUsize,
    idle: Notify,
    metrics: Metrics,
}

impl CheckpointScheduler {
    fn new(cancellation: CancellationToken, metrics: Metrics) -> Self {
        Self {
            refs: std::sync::Mutex::new(HashMap::new()),
            physical_repositories: std::sync::Mutex::new(HashSet::new()),
            physical_permits: Arc::new(Semaphore::new(1)),
            permits: Arc::new(Semaphore::new(CHECKPOINT_PUBLICATION_CONCURRENCY)),
            manifest_bytes: Arc::new(Semaphore::new(MAX_WARM_BRANCH_STATE_BYTES)),
            cancellation,
            active: AtomicUsize::new(0),
            idle: Notify::new(),
            metrics,
        }
    }

    fn schedule(
        self: &Arc<Self>,
        repository: &Repository,
        branch: &str,
        commit: ObjectId,
        manifest: &attributes::Manifest,
    ) {
        if self.cancellation.is_cancelled() {
            return;
        }
        // Charge before copying; queued refs must not retain repository-sized
        // manifests beyond the process pool. A minimum charge also bounds empty jobs.
        let bytes = manifest
            .estimated_bytes()
            .max(MAX_WARM_BRANCH_STATE_BYTES / MAX_TRACKED_REFS);
        let permit = u32::try_from(bytes).ok().and_then(|bytes| {
            Arc::clone(&self.manifest_bytes)
                .try_acquire_many_owned(bytes)
                .ok()
        });
        let Some(manifest_permit) = permit else {
            self.metrics.record_checkpoint_skipped();
            return;
        };
        let job = CheckpointJob {
            repository: repository.clone(),
            branch: branch.to_owned(),
            commit,
            manifest: manifest.clone(),
            manifest_permit,
        };
        let key = format!("{}\0{branch}", repository.config.name);
        let (start, replaced) = {
            let mut refs = self
                .refs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let state = refs.entry(key.clone()).or_insert(CheckpointRefState {
                running: false,
                pending: None,
            });
            let replaced = state.pending.replace(job);
            self.metrics.record_checkpoint_scheduled(replaced.is_some());
            let start = !state.running;
            if start {
                state.running = true;
                self.active.fetch_add(1, Ordering::AcqRel);
            }
            (start, replaced)
        };
        // Both full copies and retirement can be large; neither owns the queue lock.
        drop(replaced);
        if start {
            let scheduler = Arc::clone(self);
            tokio::spawn(async move { scheduler.run_ref(key).await });
        }
    }

    async fn run_ref(self: Arc<Self>, key: String) {
        loop {
            let job = {
                let mut refs = self
                    .refs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match refs.get_mut(&key).and_then(|state| state.pending.take()) {
                    Some(job) => Some(job),
                    None => {
                        refs.remove(&key);
                        self.active.fetch_sub(1, Ordering::AcqRel);
                        self.idle.notify_waiters();
                        None
                    }
                }
            };
            let Some(job) = job else {
                return;
            };
            if self.cancellation.is_cancelled() {
                continue;
            }
            let permit = tokio::select! {
                permit = Arc::clone(&self.permits).acquire_owned() => permit,
                () = self.cancellation.cancelled() => continue,
            };
            let Ok(_permit) = permit else {
                continue;
            };
            let commit = job.commit;
            let repository = job.repository;
            let branch = job.branch;
            let manifest = job.manifest;
            let manifest_permit = job.manifest_permit;
            let preparation = self.metrics.observe_checkpoint_prepare(async {
                tokio::task::spawn_blocking(move || {
                    // The blocking owner retains admission until its decoded copy drops.
                    let prepared = attributes::prepare_checkpoint(&branch, commit, &manifest);
                    drop(manifest);
                    drop(manifest_permit);
                    prepared
                })
                .await
                .map_err(Error::Worker)?
                .map_err(Error::from)
            });
            // A blocking serializer cannot be cancelled by dropping its join
            // handle. Await it so shutdown does not leave detached work behind.
            let prepared = preparation.await;
            let prepared = match prepared {
                Ok(Some(prepared)) => prepared,
                Ok(None) => continue,
                Err(error) => {
                    self.metrics.record_checkpoint_failure();
                    tracing::warn!(%error, "S3 attribute checkpoint preparation failed");
                    continue;
                }
            };
            if self.cancellation.is_cancelled() {
                continue;
            }
            let newer_pending = self
                .refs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&key)
                .is_some_and(|state| state.pending.is_some());
            if newer_pending {
                self.metrics.record_checkpoint_superseded();
                continue;
            }
            let publication = self
                .metrics
                .observe_checkpoint_publish(attributes::publish_checkpoint(&repository, &prepared));
            let result = tokio::select! {
                result = publication => result,
                () = self.cancellation.cancelled() => continue,
            };
            match result {
                Ok(true) => self.metrics.record_checkpoint_published(),
                Ok(false) => self.metrics.record_checkpoint_superseded(),
                Err(error) => {
                    self.metrics.record_checkpoint_failure();
                    tracing::warn!(%error, "S3 attribute checkpoint publication failed");
                }
            }
        }
    }

    async fn wait_idle(&self) {
        loop {
            let notified = self.idle.notified();
            if self.active.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }

    async fn shutdown(&self) {
        self.cancellation.cancel();
        self.wait_idle().await;
    }
}

impl BranchState {
    fn new(warm_bytes: Arc<AtomicUsize>) -> Self {
        Self {
            cached: std::sync::Mutex::new(None),
            warm_bytes,
        }
    }

    #[cfg(test)]
    fn take(&self, tip: Option<ObjectId>) -> Option<CachedBranchState> {
        self.take_latest().filter(|state| state.tip == tip)
    }

    fn take_latest(&self) -> Option<CachedBranchState> {
        let mut cached = self
            .cached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = cached.take();
        if let Some(state) = &state {
            self.warm_bytes.fetch_sub(state.bytes, Ordering::AcqRel);
        }
        state
    }

    fn store(
        &self,
        tip: Option<ObjectId>,
        transaction: Option<String>,
        manifest: attributes::Manifest,
        tree: WarmTree,
        batches_since_checkpoint: usize,
        capsule_frontier: Option<CapsuleFrontier>,
    ) {
        self.clear();
        let bytes = manifest
            .estimated_bytes()
            .saturating_add(tree.estimated_bytes());
        if self
            .warm_bytes
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(bytes)
                    .filter(|next| *next <= MAX_WARM_BRANCH_STATE_BYTES)
            })
            .is_err()
        {
            return;
        }
        let state = CachedBranchState {
            tip,
            transaction,
            manifest: Arc::new(manifest),
            tree,
            bytes,
            batches_since_checkpoint,
            capsule_frontier,
        };
        *self
            .cached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(state);
    }

    fn manifest(&self, tip: Option<ObjectId>) -> Option<Arc<attributes::Manifest>> {
        self.cached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .filter(|state| state.tip == tip)
            .map(|state| Arc::clone(&state.manifest))
    }

    fn clear(&self) {
        let state = self
            .cached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(state) = state {
            self.warm_bytes.fetch_sub(state.bytes, Ordering::AcqRel);
        }
    }
}

impl Drop for BranchState {
    fn drop(&mut self) {
        let state = self
            .cached
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(state) = state {
            self.warm_bytes.fetch_sub(state.bytes, Ordering::AcqRel);
        }
    }
}

struct QueuedMutation {
    queue: Arc<RefQueue>,
    result: oneshot::Receiver<Result<Outcome>>,
}

impl Drop for QueuedMutation {
    fn drop(&mut self) {
        self.queue.admitted.fetch_sub(1, Ordering::AcqRel);
    }
}

struct PendingMutation {
    mutation: Mutation,
    result: oneshot::Sender<Result<Outcome>>,
    queued_at: Instant,
}

#[derive(Clone)]
struct Mutation {
    path: crab_remote_git::GitPath,
    change: Change,
    principal: String,
}

impl Mutation {
    fn is_planned(&self) -> bool {
        matches!(
            &self.change,
            Change::Put { attributes, .. } if attributes.completion_upload_id.is_some()
        )
    }

    fn completion_plan(&self) -> Option<CompletionPlan> {
        match &self.change {
            Change::Put { attributes, .. } => {
                attributes
                    .completion_upload_id
                    .as_deref()
                    .map(|id| CompletionPlan {
                        id: crate::multipart::publication_plan_id(id),
                        etag: attributes.etag_override.clone(),
                    })
            }
            Change::Attributes { .. } | Change::Delete { .. } => None,
        }
    }

    fn estimated_bytes(&self) -> usize {
        match &self.change {
            Change::Put { bytes, .. } => bytes.len(),
            Change::Attributes { .. } | Change::Delete { .. } => 0,
        }
    }
}

impl RefQueue {
    fn take_batch(&self) -> Result<Vec<PendingMutation>> {
        let mut pending = self.pending.lock().map_err(|_| Error::AdmissionState)?;
        while pending.front().is_some_and(|item| item.result.is_closed()) {
            pending.pop_front();
        }
        let planned = pending
            .front()
            .is_some_and(|item| item.mutation.is_planned());
        let mut batch = Vec::new();
        let mut bytes = 0usize;
        while batch.len() < MAX_MUTATIONS_PER_BATCH {
            let Some(next) = pending.front() else {
                break;
            };
            if next.result.is_closed() {
                pending.pop_front();
                continue;
            }
            if !batch.is_empty()
                && (planned
                    || next.mutation.is_planned()
                    || bytes.saturating_add(next.mutation.estimated_bytes())
                        > MAX_MUTATION_BATCH_BYTES)
            {
                break;
            }
            let next = pending
                .pop_front()
                .ok_or_else(|| std::io::Error::other("write queue front disappeared"))?;
            bytes = bytes.saturating_add(next.mutation.estimated_bytes());
            batch.push(next);
            if planned {
                break;
            }
        }
        Ok(batch)
    }
}

impl WriteAdmission {
    fn complete_manifest(
        &self,
        repository: &str,
        branch: &str,
        tip: ObjectId,
    ) -> Option<Arc<attributes::Manifest>> {
        self.complete_manifests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&format!("{repository}\0{branch}"))
            .filter(|cached| cached.tip == tip)
            .map(|cached| Arc::clone(&cached.manifest))
    }

    fn store_complete_manifest(
        &self,
        repository: &str,
        branch: &str,
        tip: ObjectId,
        manifest: Arc<attributes::Manifest>,
    ) {
        let key = format!("{repository}\0{branch}");
        let mut cached = self
            .complete_manifests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(previous) = cached.remove(&key) {
            self.warm_bytes.fetch_sub(previous.bytes, Ordering::AcqRel);
        }
        let bytes = manifest.estimated_bytes();
        if cached.len() >= MAX_TRACKED_REFS
            || self
                .warm_bytes
                .load(Ordering::Acquire)
                .saturating_add(bytes)
                > MAX_WARM_BRANCH_STATE_BYTES
        {
            let removed = cached.drain().fold(0usize, |total, (_, entry)| {
                total.saturating_add(entry.bytes)
            });
            self.warm_bytes.fetch_sub(removed, Ordering::AcqRel);
        }
        if self
            .warm_bytes
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(bytes)
                    .filter(|next| *next <= MAX_WARM_BRANCH_STATE_BYTES)
            })
            .is_ok()
        {
            cached.insert(
                key,
                CachedCompleteManifest {
                    tip,
                    manifest,
                    bytes,
                },
            );
        }
    }

    fn clear_complete_manifest(&self, key: &str) {
        let removed = self
            .complete_manifests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key);
        if let Some(removed) = removed {
            self.warm_bytes.fetch_sub(removed.bytes, Ordering::AcqRel);
        }
    }

    fn clear_complete_manifests(&self) {
        let removed = self
            .complete_manifests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .fold(0usize, |total, (_, entry)| {
                total.saturating_add(entry.bytes)
            });
        self.warm_bytes.fetch_sub(removed, Ordering::AcqRel);
    }

    fn manifest(
        &self,
        repository: &str,
        branch: &str,
        tip: Option<ObjectId>,
    ) -> Option<Arc<attributes::Manifest>> {
        let key = format!("{repository}\0{branch}");
        self.refs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .and_then(|queue| queue.state.manifest(tip))
    }

    fn enqueue(
        &self,
        repository: &str,
        branch: &str,
        mutation: Mutation,
    ) -> Result<QueuedMutation> {
        let key = format!("{repository}\0{branch}");
        self.clear_complete_manifest(&key);
        if self.warm_bytes.load(Ordering::Acquire) > WARM_BRANCH_STATE_EVICTION_BYTES {
            self.clear_complete_manifests();
        }
        let queue = {
            let mut refs = self.refs.lock().map_err(|_| Error::AdmissionState)?;
            if self.warm_bytes.load(Ordering::Acquire) > WARM_BRANCH_STATE_EVICTION_BYTES {
                for (candidate, queue) in refs.iter() {
                    if self.warm_bytes.load(Ordering::Acquire) <= WARM_BRANCH_STATE_EVICTION_BYTES {
                        break;
                    }
                    if candidate != &key && queue.admitted.load(Ordering::Acquire) == 0 {
                        queue.state.clear();
                    }
                }
            }
            match refs.get(&key) {
                Some(queue) => Arc::clone(queue),
                None => {
                    if refs.len() >= MAX_TRACKED_REFS {
                        // The map is only a warm scheduling cache. Retain active
                        // queues and discard every idle derived manifest at once.
                        refs.retain(|_, queue| Arc::strong_count(queue) > 1);
                    }
                    if refs.len() >= MAX_TRACKED_REFS {
                        return Err(Error::Overloaded);
                    }
                    let queue = Arc::new(RefQueue {
                        gate: Arc::new(Semaphore::new(1)),
                        admitted: AtomicUsize::new(0),
                        pending: std::sync::Mutex::new(VecDeque::new()),
                        state: BranchState::new(Arc::clone(&self.warm_bytes)),
                    });
                    refs.insert(key, Arc::clone(&queue));
                    queue
                }
            }
        };
        queue
            .admitted
            .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                (value < MAX_QUEUED_WRITES_PER_REF).then_some(value + 1)
            })
            .map_err(|_| Error::Overloaded)?;
        let (result, receiver) = oneshot::channel();
        let pushed = queue
            .pending
            .lock()
            .map(|mut pending| {
                pending.push_back(PendingMutation {
                    mutation,
                    result,
                    queued_at: Instant::now(),
                })
            })
            .map_err(|_| Error::AdmissionState);
        if let Err(error) = pushed {
            queue.admitted.fetch_sub(1, Ordering::AcqRel);
            return Err(error);
        }
        Ok(QueuedMutation {
            queue,
            result: receiver,
        })
    }
}

struct RefLease {
    stop: CancellationToken,
    worker: tokio::task::JoinHandle<std::result::Result<(), crab_coordination::CoordinationError>>,
}

struct GcWriterFences {
    fences: Vec<(GcFenceLease, GcFenceHeartbeat)>,
}

impl GcWriterFences {
    async fn acquire(repository: &Repository, cancel: &CancellationToken) -> Result<Self> {
        check_cancelled(cancel)?;
        // S3 mutations publish Git refs under the same active content root.
        let leases = GcFenceLease::acquire_writers(
            repository.store.inner(),
            [
                repository.layout.global_prefix(),
                repository.layout.repo_prefix(),
            ],
            LOCK_TTL,
        )
        .await?;
        let fences = leases
            .into_iter()
            .map(|fence| {
                let heartbeat = GcFenceHeartbeat::spawn(&fence, cancel.clone(), LOCK_TTL / 3);
                (fence, heartbeat)
            })
            .collect();
        Ok(Self { fences })
    }

    async fn release(self) {
        for (fence, heartbeat) in self.fences.into_iter().rev() {
            heartbeat.stop().await;
            if let Err(error) = fence.release().await {
                tracing::warn!(%error, "S3 GC fence cleanup failed");
            }
        }
    }
}

impl RefLease {
    async fn acquire(
        repository: &Repository,
        branch: &str,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        check_cancelled(cancel)?;
        let deadline = tokio::time::Instant::now() + WRITE_QUEUE_TIMEOUT;
        let mut attempt = 0u32;
        let mut lock = loop {
            match PushLock::acquire_ref(
                repository.store.inner(),
                repository.layout.repo_prefix(),
                branch,
                REF_LOCK_TTL,
            )
            .await
            {
                Ok(lock) => break lock,
                Err(crab_coordination::CoordinationError::PushLockHeld { .. })
                    if tokio::time::Instant::now() < deadline =>
                {
                    let delay = Duration::from_millis(
                        25u64.saturating_mul(1u64.checked_shl(attempt.min(4)).unwrap_or(16)),
                    );
                    attempt = attempt.saturating_add(1);
                    tokio::select! {
                        () = cancel.cancelled() => return Err(Error::Cancelled),
                        () = tokio::time::sleep(delay) => {}
                    }
                }
                Err(crab_coordination::CoordinationError::PushLockHeld { .. }) => {
                    return Err(Error::AdmissionTimeout);
                }
                Err(error) => return Err(error.into()),
            }
        };
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        let cancel = cancel.clone();
        let worker = tokio::spawn(async move {
            let result = crab_coordination::while_renewing(&mut lock, Some(&cancel), async {
                stopped.cancelled().await;
                Ok::<_, crab_coordination::CoordinationError>(())
            })
            .await;
            result.and(lock.release().await)
        });
        Ok(Self { stop, worker })
    }

    async fn release(self) {
        self.stop.cancel();
        if let result @ (Err(_) | Ok(Err(_))) = self.worker.await {
            tracing::warn!(?result, "S3 ref lease cleanup failed");
        }
    }
}

#[derive(Clone, Copy)]
struct ApplyRequest<'a> {
    branch: &'a str,
    plan_id: Option<&'a str>,
    metrics: &'a Metrics,
    state: Option<&'a BranchState>,
    checkpoints: Option<&'a Arc<CheckpointScheduler>>,
}

async fn apply_admitted(
    repository: &Repository,
    runtime: Arc<crab_remote_git::RemoteGitRuntime>,
    options: crab_remote_git::RepositoryOptions,
    mutation: Mutation,
    request: ApplyRequest<'_>,
    cancel: &CancellationToken,
) -> Result<Outcome> {
    let completion_plan = mutation.completion_plan();
    let Some(completion_plan) = completion_plan else {
        return take_single_result(
            apply_with_gc_fences(
                repository,
                runtime,
                options,
                vec![mutation],
                request,
                cancel,
            )
            .await?,
        );
    };
    crab_metadata::capsule_protocol::load_root(&repository.layout).await?;
    if let Some(outcome) = resolved_completion_plan(repository, &completion_plan).await? {
        return Ok(outcome);
    }
    let executing_plan_id = completion_plan.id.clone();
    let result = crab_remote::publication::with_capsule_plan(
        &repository.store,
        &repository.layout,
        &completion_plan.id,
        LOCK_TTL,
        cancel,
        |scoped| async move {
            apply_with_gc_fences(
                repository,
                runtime,
                options,
                vec![mutation],
                ApplyRequest {
                    plan_id: Some(&executing_plan_id),
                    ..request
                },
                &scoped,
            )
            .await
            .and_then(take_single_result)
        },
    )
    .await;
    match result {
        Err(
            error @ Error::Metadata(crab_metadata::error::MetadataError::PlanAlreadyAttempted {
                ..
            }),
        ) => resolved_completion_plan(repository, &completion_plan)
            .await?
            .ok_or(error),
        result => result,
    }
}

async fn apply_batch_admitted(
    repository: &Repository,
    runtime: Arc<crab_remote_git::RemoteGitRuntime>,
    options: crab_remote_git::RepositoryOptions,
    mutations: Vec<Mutation>,
    request: ApplyRequest<'_>,
    cancel: &CancellationToken,
) -> Result<Vec<Result<Outcome>>> {
    apply_with_gc_fences(repository, runtime, options, mutations, request, cancel).await
}

fn take_single_result(mut results: Vec<Result<Outcome>>) -> Result<Outcome> {
    if results.len() != 1 {
        return Err(
            std::io::Error::other("singleton mutation returned the wrong result count").into(),
        );
    }
    results.pop().ok_or_else(|| {
        Error::Io(std::io::Error::other(
            "singleton mutation result disappeared",
        ))
    })?
}

struct CompletionPlan {
    id: String,
    etag: Option<String>,
}

async fn resolved_completion_plan(
    repository: &Repository,
    plan: &CompletionPlan,
) -> Result<Option<Outcome>> {
    let committed = crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
        &repository.store,
        &repository.layout,
        &plan.id,
    )
    .await?
    .is_some();
    Ok(committed.then(|| Outcome {
        etag: plan.etag.clone(),
    }))
}

async fn apply_with_gc_fences(
    repository: &Repository,
    runtime: Arc<crab_remote_git::RemoteGitRuntime>,
    options: crab_remote_git::RepositoryOptions,
    mutations: Vec<Mutation>,
    request: ApplyRequest<'_>,
    cancel: &CancellationToken,
) -> Result<Vec<Result<Outcome>>> {
    let fences = GcWriterFences::acquire(repository, cancel).await?;
    let result = apply_with_fences(
        repository,
        Arc::clone(&runtime),
        options,
        mutations,
        request,
        cancel,
    )
    .await;
    fences.release().await;
    if result.is_ok() {
        repository.invalidate_read_views().await;
    }
    result
}

async fn apply_with_fences(
    repository: &Repository,
    runtime: Arc<crab_remote_git::RemoteGitRuntime>,
    options: crab_remote_git::RepositoryOptions,
    mutations: Vec<Mutation>,
    request: ApplyRequest<'_>,
    cancel: &CancellationToken,
) -> Result<Vec<Result<Outcome>>> {
    for _ in 0..MAX_REPREPARE_ATTEMPTS {
        check_cancelled(cancel)?;
        let prepared = prepare_and_upload_batch(
            repository,
            Arc::clone(&runtime),
            options,
            &mutations,
            request,
            cancel,
        )
        .await?;
        let Some(publication) = prepared.publication.as_ref() else {
            if prepared.requires_revalidation {
                let lease = RefLease::acquire(repository, request.branch, cancel).await?;
                let current = prepared_parent_is_current(
                    repository,
                    request.branch,
                    prepared.tip,
                    prepared.transaction.as_deref(),
                )
                .await;
                lease.release().await;
                if !current? {
                    repository.invalidate_read_views().await;
                    continue;
                }
            }
            if let Some(state) = request.state {
                state.store(
                    prepared.tip,
                    prepared.transaction,
                    prepared.attributes,
                    prepared.tree,
                    prepared.batches_since_checkpoint,
                    prepared.capsule_frontier,
                );
            }
            request
                .metrics
                .record_mutation_commits(prepared.commit_count);
            return Ok(prepared.outcomes);
        };
        let lease = RefLease::acquire(repository, request.branch, cancel).await?;
        let prior = prepared
            .transaction
            .as_deref()
            .zip(prepared.capsule_frontier)
            .filter(|(_, frontier)| frontier.matches_root(publication.artifacts.base.record()))
            .map(|(id, frontier)| (id, frontier.bytes));
        let published = publish_prepared(
            repository,
            request.branch,
            publication,
            prior,
            request.plan_id,
            cancel,
        )
        .await;
        lease.release().await;
        match published? {
            Publish::Committed(transaction, frontier_bytes) => {
                let checkpoint = prepared.checkpoint;
                let tip = prepared.tip;
                if checkpoint && let (Some(checkpoints), Some(commit)) = (request.checkpoints, tip)
                {
                    checkpoints.schedule(repository, request.branch, commit, &prepared.attributes);
                }
                let frontier = prepared.capsule_frontier.map(|mut frontier| {
                    frontier.bytes = frontier_bytes;
                    frontier
                });
                if let Some(state) = request.state {
                    state.store(
                        tip,
                        Some(transaction),
                        prepared.attributes,
                        prepared.tree,
                        prepared.batches_since_checkpoint,
                        frontier,
                    );
                }
                request
                    .metrics
                    .record_mutation_commits(prepared.commit_count);
                return Ok(prepared.outcomes);
            }
            Publish::Reprepare => repository.invalidate_read_views().await,
        }
    }
    Err(crab_write::WriteError::RefChanged {
        ref_name: request.branch.to_owned(),
        path: repository.layout.repo_prefix().to_owned(),
    }
    .into())
}

struct UploadedMutation {
    parent: Option<ObjectId>,
    commit: ObjectId,
    artifacts: Box<CapsuleMutationArtifacts>,
}

struct CapsuleMutationArtifacts {
    base: crab_metadata::capsule_protocol::RootSnapshot,
    pack: crab_metadata::capsule_protocol::CapsuleGitPack,
    visibility: git_visibility::GitVisibilityEdit,
}

struct PreparedBatch {
    outcomes: Vec<Result<Outcome>>,
    publication: Option<UploadedMutation>,
    commit_count: usize,
    tip: Option<ObjectId>,
    transaction: Option<String>,
    attributes: attributes::Manifest,
    tree: WarmTree,
    batches_since_checkpoint: usize,
    checkpoint: bool,
    requires_revalidation: bool,
    capsule_frontier: Option<CapsuleFrontier>,
}

struct BuiltBatch {
    outcomes: Vec<Result<Outcome>>,
    commits: Vec<BuiltCommit>,
    tip: Option<ObjectId>,
    attributes: attributes::Manifest,
    tree: WarmTree,
    batches_since_checkpoint: usize,
    checkpoint: bool,
}

enum Publish {
    Committed(String, u64),
    Reprepare,
}

async fn prepare_and_upload_batch(
    repository: &Repository,
    runtime: Arc<crab_remote_git::RemoteGitRuntime>,
    options: crab_remote_git::RepositoryOptions,
    mutations: &[Mutation],
    request: ApplyRequest<'_>,
    cancel: &CancellationToken,
) -> Result<PreparedBatch> {
    let mut base = Box::new(crab_metadata::capsule_protocol::load_root(&repository.layout).await?);
    let mut cached = request.state.and_then(BranchState::take_latest);
    if cached.as_ref().is_some_and(|cached| {
        cached
            .capsule_frontier
            .is_none_or(|frontier| !frontier.matches_root(base.record()))
    }) {
        cached = revalidate_cached_branch(repository, request.branch, &base, cached, None).await?;
    }
    let mut current_view = if cached.is_none() {
        Some(
            repository
                .read_views
                .current(repository, Arc::clone(&runtime), options, cancel)
                .await?,
        )
    } else {
        None
    };
    // Restarted and evicted writers must admit the same frontier as warm ones;
    // otherwise their first large upload can exceed the read budget.
    let frontier = cached
        .as_ref()
        .and_then(|cached| cached.capsule_frontier)
        .or_else(|| {
            current_view
                .as_ref()
                .map(|view| view.capsule_frontier(request.branch))
        });
    if frontier.is_some_and(|frontier| {
        frontier.count >= FOREGROUND_CAPSULE_THRESHOLD || frontier.bytes >= FOREGROUND_CAPSULE_BYTES
    }) {
        let checkpointed = crab_remote::checkpoint::publish_capsule_checkpoint_with_receipt(
            &repository.layout,
            // Admission is due by count or bytes. Recheck only that some
            // frontier remains after another writer's concurrent checkpoint.
            1,
            MAX_CAPSULE_READ_BYTES,
            cancel,
        )
        .await?;
        // Charge immutable metadata before the next I/O. Queue retention shares
        // the existing attribute-manifest budget; misses retain the cold path.
        let (published_checkpoint, retained) = match checkpointed.committed {
            Some((root, checkpoint)) => (
                Some(root),
                request
                    .checkpoints
                    .and_then(|scheduler| scheduler.retain_checkpoint(checkpoint)),
            ),
            None => (None, None),
        };
        repository.invalidate_read_views().await;
        current_view = None;
        base = Box::new(crab_metadata::capsule_protocol::load_root(&repository.layout).await?);
        if checkpointed.work.published
            && base.record().root().checkpoint().is_some_and(|pointer| {
                pointer.control_size() >= PHYSICAL_CHECKPOINT_CONTROL_BYTES
                    && pointer.pack_count() >= PHYSICAL_CHECKPOINT_MIN_PACKS
            })
            && let Some(checkpoints) = request.checkpoints
        {
            checkpoints.schedule_physical(repository, (*base).clone(), retained);
        }
        cached = revalidate_cached_branch(
            repository,
            request.branch,
            &base,
            cached,
            published_checkpoint.as_ref(),
        )
        .await?;
    }
    if let Some(cached) = cached {
        // The ref lease revalidates this optimistic parent before publication;
        // a competing process forces a cold rebuild against object-store state.
        match build_batch(
            None,
            None,
            cached.tip,
            Arc::try_unwrap(cached.manifest).unwrap_or_else(|manifest| (*manifest).clone()),
            Some(cached.tree),
            cached.batches_since_checkpoint,
            mutations,
        )
        .await
        {
            Ok(batch) => {
                return upload_batch(
                    repository,
                    batch,
                    BatchUpload {
                        branch: request.branch,
                        expected_transaction: cached.transaction,
                        base,
                        capsule_frontier: cached.capsule_frontier,
                        requires_revalidation: true,
                        cancel,
                        metrics: request.metrics,
                    },
                )
                .await;
            }
            Err(Error::WarmStateMiss) => {}
            Err(error) => return Err(error),
        }
    }
    let view = match current_view {
        Some(view) => view,
        None => {
            repository
                .read_views
                .current(repository, Arc::clone(&runtime), options, cancel)
                .await?
        }
    };
    let branch_exists = view.remote().refs().find(request.branch).is_some();
    let capsule_frontier = Some(view.capsule_frontier(request.branch));
    if !branch_exists {
        // An unborn branch has no Git objects to reconstruct. Publication
        // rechecks absence under the ref lease, so avoid opening the
        // repository-wide locator merely to prove the empty starting tree.
        let batch = build_batch(
            None,
            None,
            None,
            attributes::Manifest::empty_complete(),
            None,
            ATTRIBUTE_CHECKPOINT_BATCHES,
            mutations,
        )
        .await?;
        return upload_batch(
            repository,
            batch,
            BatchUpload {
                branch: request.branch,
                expected_transaction: None,
                base,
                capsule_frontier,
                requires_revalidation: false,
                cancel,
                metrics: request.metrics,
            },
        )
        .await;
    }
    let original_parent = view
        .remote()
        .refs()
        .find(request.branch)
        .map(|reference| reference.target);
    let snapshot = match original_parent {
        Some(parent) => {
            let operation = view
                .remote()
                .operation(OperationKind::Repository, cancel)
                .await?;
            let snapshot = view
                .remote()
                .snapshot(&crab_remote_git::Revision::Commit(parent), &operation)
                .await;
            Some(operation.finish(snapshot).await?)
        }
        None => None,
    };
    let manifest = match original_parent {
        Some(parent) => (*repository.attributes.load(parent).await?).clone(),
        None => attributes::Manifest::default(),
    };
    let batch = build_batch(
        snapshot,
        Some((view.remote(), cancel)),
        original_parent,
        manifest,
        None,
        ATTRIBUTE_CHECKPOINT_BATCHES,
        mutations,
    )
    .await?;
    upload_batch(
        repository,
        batch,
        BatchUpload {
            branch: request.branch,
            expected_transaction: None,
            base,
            capsule_frontier,
            requires_revalidation: false,
            cancel,
            metrics: request.metrics,
        },
    )
    .await
}

async fn build_batch(
    snapshot: Option<crab_remote_git::RemoteGitSnapshot>,
    reads: Option<(&RemoteGitRepository, &CancellationToken)>,
    original_parent: Option<ObjectId>,
    mut manifest: attributes::Manifest,
    warm_tree: Option<WarmTree>,
    batches_since_checkpoint: usize,
    mutations: &[Mutation],
) -> Result<BuiltBatch> {
    let started = Instant::now();
    let mut tree_state = MutableTree::new(snapshot, warm_tree);
    tree_state.prepared_appends = tree_appends::prepare(&tree_state, mutations).await?;
    let mut parent = original_parent;
    let mut outcomes = Vec::with_capacity(mutations.len());
    let mut commits = Vec::with_capacity(mutations.len());
    for mutation in mutations {
        // Batching must not charge independent requests to one read budget.
        // Every context still belongs to the same immutable repository view.
        let operation = match reads {
            Some((repository, cancel)) => Some(
                repository
                    .operation(OperationKind::Repository, cancel)
                    .await?,
            ),
            None => None,
        };
        let result = build_commit(
            &mut tree_state,
            operation.as_ref(),
            parent,
            &mutation.path,
            mutation.change.clone(),
            &mutation.principal,
            &mut manifest,
        )
        .await;
        let result = match (operation, result) {
            (Some(operation), Err(Error::Remote(error))) => {
                operation.finish(Err(error)).await.map_err(Error::from)
            }
            // Read failures precede tree edits. A close or deadline failure
            // after construction must abort the batch so unpublished edits
            // cannot leak into another request's commit.
            (Some(operation), result) => operation.finish(Ok(result)).await?,
            (None, result) => result,
        };
        match result {
            Ok(Build::Noop(outcome)) => outcomes.push(Ok(outcome)),
            Ok(Build::Commit(mut built)) => {
                built.parent = parent;
                parent = Some(built.commit);
                outcomes.push(Ok(Outcome {
                    etag: built.etag.clone(),
                }));
                commits.push(*built);
            }
            Err(Error::WarmStateMiss) => return Err(Error::WarmStateMiss),
            Err(error) => outcomes.push(Err(error)),
        }
    }
    let next_checkpoint = batches_since_checkpoint.saturating_add(1);
    let has_commits = !commits.is_empty();
    let checkpoint = has_commits
        && next_checkpoint >= ATTRIBUTE_CHECKPOINT_BATCHES
        && attributes::checkpoint_eligible(&manifest);
    if checkpoint {
        let commit =
            parent.ok_or_else(|| std::io::Error::other("checkpoint batch has no final commit"))?;
        manifest.mark_checkpoint(commit);
    }
    let batches_since_checkpoint = if !has_commits {
        batches_since_checkpoint
    } else if checkpoint {
        0
    } else {
        next_checkpoint
    };
    tracing::info!(
        phase = "build",
        commits = commits.len(),
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        "Git mutation phase completed"
    );
    Ok(BuiltBatch {
        outcomes,
        commits,
        tip: parent,
        attributes: manifest,
        tree: tree_state.into_warm(),
        batches_since_checkpoint,
        checkpoint,
    })
}

async fn upload_batch(
    repository: &Repository,
    batch: BuiltBatch,
    upload: BatchUpload<'_>,
) -> Result<PreparedBatch> {
    let BatchUpload {
        branch,
        expected_transaction,
        base,
        capsule_frontier,
        requires_revalidation,
        cancel,
        metrics,
    } = upload;
    let BuiltBatch {
        outcomes,
        commits,
        tip,
        attributes,
        mut tree,
        batches_since_checkpoint,
        checkpoint,
    } = batch;
    if commits.is_empty() {
        return Ok(PreparedBatch {
            outcomes,
            publication: None,
            commit_count: 0,
            tip,
            transaction: expected_transaction,
            attributes,
            tree,
            batches_since_checkpoint,
            checkpoint: false,
            requires_revalidation,
            capsule_frontier,
        });
    };
    let commit_count = commits.len();
    let publication = upload_built_batch(
        repository,
        commits,
        &mut tree,
        ArtifactUpload {
            branch,
            base,
            checkpoint,
            cancel,
            metrics,
        },
    )
    .await?;
    Ok(PreparedBatch {
        outcomes,
        publication: Some(publication),
        commit_count,
        tip,
        transaction: expected_transaction,
        attributes,
        tree,
        batches_since_checkpoint,
        checkpoint,
        requires_revalidation,
        capsule_frontier: capsule_frontier.map(|mut frontier| {
            frontier.count = frontier.count.saturating_add(1);
            frontier
        }),
    })
}

async fn prepared_parent_is_current(
    repository: &Repository,
    branch: &str,
    expected_tip: Option<ObjectId>,
    expected_transaction: Option<&str>,
) -> Result<bool> {
    let root = crab_metadata::capsule_protocol::load_root(&repository.layout).await?;
    let view = crab_read::capsule_protocol::open_view_from_root_with_control(
        &repository.layout,
        root,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: MAX_CAPSULE_READ_BYTES,
            max_frontier_bytes: MAX_CAPSULE_READ_BYTES,
        },
    )
    .await?;
    if let Some(expected_transaction) = expected_transaction {
        return Ok(view
            .visible_ref_transactions()
            .get(branch)
            .is_some_and(|current| current == expected_transaction));
    }
    let current = view
        .refs()
        .get(branch)
        .map(|oid| oid.parse::<ObjectId>())
        .transpose()
        .map_err(|_| std::io::Error::other("repository ref contains an invalid object ID"))?;
    Ok(current == expected_tip)
}

struct BatchUpload<'a> {
    branch: &'a str,
    expected_transaction: Option<String>,
    base: Box<crab_metadata::capsule_protocol::RootSnapshot>,
    capsule_frontier: Option<CapsuleFrontier>,
    requires_revalidation: bool,
    cancel: &'a CancellationToken,
    metrics: &'a Metrics,
}

struct ArtifactUpload<'a> {
    branch: &'a str,
    base: Box<crab_metadata::capsule_protocol::RootSnapshot>,
    checkpoint: bool,
    cancel: &'a CancellationToken,
    metrics: &'a Metrics,
}

async fn upload_built_batch(
    repository: &Repository,
    commits: Vec<BuiltCommit>,
    tree: &mut WarmTree,
    upload: ArtifactUpload<'_>,
) -> Result<UploadedMutation> {
    let ArtifactUpload {
        branch,
        base,
        checkpoint,
        cancel,
        metrics,
    } = upload;
    let mut objects = Vec::new();
    let mut seen = HashSet::new();
    let mut repeated_objects = HashSet::new();
    let mut delta_candidates = BTreeMap::<ObjectId, Vec<TreeDeltaBase>>::new();
    let final_commit = commits
        .last()
        .map(|built| built.commit)
        .ok_or_else(|| std::io::Error::other("mutation batch has no commit"))?;
    let parent = commits.first().and_then(|built| built.parent);
    let checkpoint_slot = checkpoint.then(|| attributes::checkpoint_slot(branch));
    let attribute_deltas = commits
        .iter()
        .map(|built| {
            (
                built.commit,
                built.parent,
                built.attribute_changes.clone(),
                built.commit == final_commit && checkpoint,
                (built.commit == final_commit)
                    .then(|| checkpoint_slot.clone())
                    .flatten(),
            )
        })
        .collect::<Vec<_>>();
    for built in commits {
        for candidate in built.tree_delta_bases {
            delta_candidates
                .entry(candidate.object)
                .or_default()
                .push(candidate);
        }
        for object in built.objects {
            if seen.insert(object.oid()) {
                objects.push(object);
            } else {
                repeated_objects.insert(object.oid());
            }
        }
    }
    let mut delta_bases = BTreeMap::new();
    let mut external_delta_bases = BTreeMap::new();
    let mut external_delta_bytes = 0usize;
    for (object, candidates) in delta_candidates {
        // One packed representation must match the final warm lineage. A tree
        // revisited within this batch is therefore emitted as a full entry.
        if repeated_objects.contains(&object) {
            continue;
        }
        let candidate = candidates
            .into_iter()
            .filter(|candidate| seen.contains(&candidate.base) || candidate.external.is_some())
            .min_by_key(|candidate| (!seen.contains(&candidate.base), candidate.base));
        let Some(candidate) = candidate else {
            continue;
        };
        if !seen.contains(&candidate.base) {
            let external = candidate.external.ok_or_else(|| {
                std::io::Error::other("external tree delta base bytes disappeared")
            })?;
            if external.oid() != candidate.base {
                return Err(
                    std::io::Error::other("external tree delta base identity diverged").into(),
                );
            }
            let Some(next_external_bytes) = external_delta_bytes.checked_add(external.data().len())
            else {
                continue;
            };
            if next_external_bytes > MAX_GENERATED_PACK_BYTES as usize {
                continue;
            }
            external_delta_bytes = next_external_bytes;
            external_delta_bases.insert(
                object,
                crab_git::incoming_pack::ExternalDeltaBase::from_generated_object(external, 0),
            );
        }
        delta_bases.insert(object, candidate.base);
    }
    let scratch_bytes = pack_scratch_reservation(&objects);
    let capacity = metrics.reserve_scratch(scratch_bytes)?;
    let mut scratch = metrics.start_scratch(ScratchPurpose::GitPack);
    scratch.reserve(scratch_bytes);
    // Generated objects bind their identities at construction. Preparation
    // verifies current pack targets and raw external bases before publication.
    let visible_objects = seen.iter().map(ToString::to_string).collect();
    let generated_object_bytes = objects.iter().fold(0_usize, |total, object| {
        total.saturating_add(object.data().len())
    });
    let generated_tree_bytes = objects
        .iter()
        .filter(|object| object.kind() == Kind::Tree)
        .fold(0_usize, |total, object| {
            total.saturating_add(object.data().len())
        });
    let upload_attributes = async {
        futures_util::future::try_join_all(attribute_deltas.into_iter().map(
            |(commit, parent, changes, checkpoint, checkpoint_slot)| {
                attributes::save_delta(
                    repository,
                    commit,
                    parent,
                    changes,
                    checkpoint,
                    checkpoint_slot,
                )
            },
        ))
        .await
        .map(|_| ())
        .map_err(Error::from)
    };
    let upload_pack = async {
        let prepared = prepare_pack(objects, delta_bases, external_delta_bases, cancel).await;
        if matches!(
            &prepared,
            Err(Error::Io(_)
                | Error::Pack(crab_git::incoming_pack::IncomingPackError::Io(_))
                | Error::Prepare(crab_git::incoming_pack::PreparePackError::Io(_)))
        ) {
            scratch.record_failure(ScratchFailure::Write);
        }
        let (pack_owner, pack) = prepared?;
        metrics.record_generated_pack(
            generated_object_bytes,
            generated_tree_bytes,
            pack.size(),
            external_delta_bytes,
            pack.external_delta_count(),
        );
        tree.bind_prepared_pack(&pack)?;
        // The prepared files are now reflected by statvfs. Release their
        // conservative pre-write claim while ownership metrics remain live.
        drop(capacity);
        check_cancelled(cancel)?;
        let evidence = match parent {
            Some(parent) => git_visibility::GitVisibilityEdit::from_delta_objects(
                Some(parent.to_string()),
                final_commit.to_string(),
                visible_objects,
                vec![],
            ),
            None => git_visibility::GitVisibilityEdit::from_replacement_objects(
                None,
                final_commit.to_string(),
                visible_objects,
            ),
        };
        let read = |path: &std::path::Path| {
            let path = path.to_owned();
            async move { tokio::fs::read(path).await.map_err(Error::from) }
        };
        let (pack_bytes, index, reverse_index, locator) = tokio::try_join!(
            read(pack.pack_path()),
            read(pack.index_path()),
            read(pack.reverse_path()),
            read(pack.kinds_path()),
        )?;
        // Match native Git publication: readers and checkpoints resolve
        // declared cross-pack bases from the pinned repository view.
        let external_delta_bases = pack
            .external_delta_bases()
            .iter()
            .map(ToString::to_string)
            .collect();
        let artifacts = Box::new(CapsuleMutationArtifacts {
            base: *base,
            pack: crab_metadata::capsule_protocol::CapsuleGitPack::new_with_external_delta_bases(
                Bytes::from(pack_bytes),
                Bytes::from(index),
                Bytes::from(reverse_index),
                Bytes::from(locator),
                pack.git_sha1().to_string(),
                u64::from(pack.object_count()),
                external_delta_bases,
            )?,
            visibility: evidence,
        });
        check_cancelled(cancel)?;
        let uploaded = UploadedMutation {
            parent,
            commit: final_commit,
            artifacts,
        };
        drop(pack);
        drop(pack_owner);
        drop(scratch);
        Ok::<_, Error>(uploaded)
    };
    // Drain both branches even on failure: dropping the pack future would leave
    // its blocking worker writing scratch after the GC fences were released.
    let (uploaded, attributes) = tokio::join!(upload_pack, upload_attributes);
    let uploaded = uploaded?;
    attributes?;
    Ok(uploaded)
}

fn pack_scratch_reservation(objects: &[GeneratedObject]) -> u64 {
    let bytes = objects.iter().fold(0_u64, |total, object| {
        total.saturating_add(object.data().len() as u64)
    });
    let sidecars = (objects.len() as u64).saturating_mul(64);
    // Direct generated-pack preparation retains one decoded spool and one
    // normalized pack. The remaining copies, extra quarter, and fixed
    // allowance conservatively cover indexing and sidecar overhead.
    bytes
        .saturating_mul(4)
        .saturating_add(bytes / 4)
        .saturating_add(sidecars)
        .saturating_add(PACK_SCRATCH_BASE_BYTES)
}

async fn publish_prepared(
    repository: &Repository,
    branch: &str,
    prepared: &UploadedMutation,
    prior: Option<(&str, u64)>,
    plan_id: Option<&str>,
    cancel: &CancellationToken,
) -> Result<Publish> {
    check_cancelled(cancel)?;
    let CapsuleMutationArtifacts {
        base,
        pack,
        visibility,
    } = prepared.artifacts.as_ref();
    let edit = crab_metadata::capsule_protocol::CapsuleRefEdit::new(
        branch,
        prepared.parent.map(|oid| oid.to_string()),
        Some(prepared.commit.to_string()),
        None,
    );
    let transaction = match plan_id {
        Some(plan_id) => crab_metadata::capsule_protocol::CapsuleTransaction::for_plan(
            base.record().digest(),
            plan_id,
            vec![edit],
        )?,
        None => crab_metadata::capsule_protocol::CapsuleTransaction::new(
            base.record().digest(),
            vec![edit],
        )?,
    };
    let transaction_id = transaction.id()?;
    let visibility = crab_metadata::capsule_protocol::CapsuleVisibilityDelta::new(BTreeMap::from(
        [(branch.to_owned(), visibility.clone())],
    ))?;
    let capsule = crab_metadata::capsule_protocol::Capsule::build(
        &transaction,
        vec![pack.clone()],
        vec![crab_metadata::capsule_protocol::CapsuleSection::new(
            crab_metadata::capsule_protocol::CapsuleSectionKind::VisibilityDelta,
            visibility.encode()?,
        )],
    )?;
    let published = if prepared.parent.is_none() {
        let layout = repository.layout.clone();
        let commit_layout = layout.clone();
        let base = base.clone();
        let names = vec![branch.to_owned()];
        crab_write::with_ref_namespaces(
            layout.store(),
            &layout,
            &names,
            LOCK_TTL,
            cancel,
            move |scoped| async move {
                if scoped.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                crab_write::capsule_protocol::validate_ref_namespace(
                    &commit_layout,
                    base.record().root(),
                    transaction.edits(),
                )
                .await?;
                publish_capsule_with_frontier_bytes(
                    &commit_layout,
                    base,
                    &transaction,
                    capsule,
                    branch,
                    None,
                    &scoped,
                )
                .await
            },
        )
        .await
    } else {
        publish_capsule_with_frontier_bytes(
            &repository.layout,
            base.clone(),
            &transaction,
            capsule,
            branch,
            prior,
            cancel,
        )
        .await
    };
    match published {
        Ok(bytes) => Ok(Publish::Committed(transaction_id, bytes)),
        Err(Error::Write(crab_write::WriteError::RefChanged { .. })) => Ok(Publish::Reprepare),
        Err(error) => Err(error),
    }
}

async fn publish_capsule_with_frontier_bytes(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    base: crab_metadata::capsule_protocol::RootSnapshot,
    transaction: &crab_metadata::capsule_protocol::CapsuleTransaction,
    capsule: crab_metadata::capsule_protocol::Capsule,
    branch: &str,
    prior: Option<(&str, u64)>,
    cancel: &CancellationToken,
) -> Result<u64> {
    let prepared =
        crab_write::capsule_protocol::prepare_publication(layout, base, transaction, capsule)
            .await?;
    let bytes = prepared.ref_frontier_bytes(layout, branch, prior).await?;
    if bytes > MAX_CAPSULE_READ_BYTES {
        return Err(crab_read::ReadError::CapsuleReadLimit {
            resource: "ref frontier bytes",
            maximum: MAX_CAPSULE_READ_BYTES,
        }
        .into());
    }
    // Immutable preparation can outlive lease renewal. Once publication starts,
    // await its exact outcome even if cancellation arrives during the CAS.
    check_cancelled(cancel)?;
    crab_write::capsule_protocol::publish_prepared(layout, prepared).await?;
    Ok(bytes)
}

struct BuiltCommit {
    parent: Option<ObjectId>,
    commit: ObjectId,
    etag: Option<String>,
    objects: Vec<GeneratedObject>,
    tree_delta_bases: Vec<TreeDeltaBase>,
    attribute_changes: std::collections::BTreeMap<String, Option<attributes::ObjectAttributes>>,
}

struct TreeDeltaBase {
    object: ObjectId,
    base: ObjectId,
    external: Option<GeneratedObject>,
}

enum Build {
    Noop(Outcome),
    Commit(Box<BuiltCommit>),
}

struct TreeEntryEdit {
    name: Vec<u8>,
    replacement: Option<tree::Entry>,
}

struct DirectoryEdit {
    path: Vec<u8>,
    oid: Option<ObjectId>,
    entries: Vec<TreeEntryEdit>,
    encoding: Option<TreeEncoding>,
    generated_object: Option<GeneratedObject>,
    generated: bool,
    append_only: bool,
    delta_ancestors: Vec<ObjectId>,
}

struct DirectoryState {
    oid: Option<ObjectId>,
    entries: Vec<tree::Entry>,
    encoding: TreeEncoding,
    delta_anchor: Option<TreeDeltaAnchor>,
    pending_object: Option<GeneratedObject>,
    delta_ancestors: Vec<ObjectId>,
    generated_in_batch: bool,
    // Remains true only while the current tree bytes preserve the anchor as a prefix.
    append_only_since_anchor: bool,
}

#[derive(Clone)]
struct TreeEncoding {
    bytes: Bytes,
    offsets: Arc<Vec<usize>>,
    allocated_bytes: usize,
}

impl TreeEncoding {
    fn new(entries: &[tree::Entry]) -> Self {
        let mut encoded = TreeEncodingBuilder {
            bytes: Vec::new(),
            offsets: Vec::with_capacity(entries.len() + 1),
        };
        for entry in entries {
            encoded.push(entry);
        }
        encoded.offsets.push(encoded.bytes.len());
        encoded.finish()
    }

    fn estimated_bytes(&self) -> usize {
        // Charge shared offsets in full, including their Arc and Vec headers.
        self.allocated_bytes.saturating_add(
            self.offsets
                .capacity()
                .saturating_mul(std::mem::size_of::<usize>())
                .saturating_add(std::mem::size_of::<(usize, usize, Vec<usize>)>()),
        )
    }
}

struct TreeEncodingBuilder {
    bytes: Vec<u8>,
    offsets: Vec<usize>,
}

impl TreeEncodingBuilder {
    fn push(&mut self, entry: &tree::Entry) {
        self.offsets.push(self.bytes.len());
        append_tree_entry(&mut self.bytes, entry);
    }

    fn extend(&mut self, original: &TreeEncoding, range: std::ops::Range<usize>) {
        let start = original.offsets[range.start];
        let end = original.offsets[range.end];
        let offset = self.bytes.len();
        self.offsets.extend(
            original.offsets[range]
                .iter()
                .map(|position| offset + position - start),
        );
        self.bytes.extend_from_slice(&original.bytes[start..end]);
    }

    fn finish(self) -> TreeEncoding {
        let allocated_bytes = self.bytes.capacity();
        TreeEncoding {
            bytes: Bytes::from(self.bytes),
            offsets: Arc::new(self.offsets),
            allocated_bytes,
        }
    }
}

// Keep the identity-bound object with cached anchor bytes so reused REF_DELTA
// bases need no repeated full-tree hash on each write.
struct TreeDeltaAnchor {
    object: GeneratedObject,
    reused_batches: u32,
    reuse_limit: u32,
}

fn generated_tree_anchor_reuse_limit(oid: ObjectId, had_anchor: bool) -> u32 {
    if had_anchor {
        return GENERATED_TREE_ANCHOR_REUSE_BATCHES;
    }
    u32::from(oid.as_bytes()[0]) % GENERATED_TREE_ANCHOR_REUSE_BATCHES + 1
}

struct GeneratedAttributeBlob {
    oid: ObjectId,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct WarmTree {
    root_oid: Option<ObjectId>,
    directories: HashMap<Vec<u8>, DirectoryState>,
    generated_attribute_blobs: HashMap<Vec<u8>, GeneratedAttributeBlob>,
    estimated_bytes: usize,
}

impl WarmTree {
    fn estimated_bytes(&self) -> usize {
        self.estimated_bytes
    }

    fn forget_pack_provenance(&mut self) {
        // A checkpoint preserves logical trees but can select different physical
        // delta representations. Reuse entries, never the old anchors/ancestry.
        for directory in self.directories.values_mut() {
            self.estimated_bytes = self
                .estimated_bytes
                .saturating_sub(estimated_tree_provenance_bytes(directory));
            directory.delta_anchor = None;
            directory.pending_object = None;
            directory.delta_ancestors = Vec::new();
            directory.generated_in_batch = false;
            directory.append_only_since_anchor = false;
        }
    }

    fn bind_prepared_pack(&mut self, pack: &crab_git::incoming_pack::PreparedPack) -> Result<()> {
        for directory in self
            .directories
            .values_mut()
            .filter(|directory| directory.generated_in_batch)
        {
            let oid = directory.oid.ok_or_else(|| {
                std::io::Error::other("generated directory has no object identity")
            })?;
            let depth = pack.delta_depth(&oid).ok_or_else(|| {
                std::io::Error::other("generated directory is absent from prepared pack")
            })?;
            let previous_provenance = estimated_tree_provenance_bytes(directory);
            if depth == 0 {
                let had_anchor = directory.delta_anchor.is_some();
                // Reuse a verified full entry across batches; chaining each new
                // tip forces repeated full copies of growing directories.
                let object = directory.pending_object.take().ok_or_else(|| {
                    std::io::Error::other("generated directory lost its verified object")
                })?;
                if object.oid() != oid {
                    return Err(std::io::Error::other(
                        "generated directory object identity diverged",
                    )
                    .into());
                }
                let reuse_limit = generated_tree_anchor_reuse_limit(oid, had_anchor);
                directory.delta_anchor = (object.data().len() <= MAX_GENERATED_TREE_DELTA_BYTES)
                    .then_some(TreeDeltaAnchor {
                        object,
                        reused_batches: 0,
                        reuse_limit,
                    });
                directory.append_only_since_anchor = directory.delta_anchor.is_some();
                directory.delta_ancestors = Vec::new();
            } else {
                directory.pending_object = None;
                if let Some(anchor) = &mut directory.delta_anchor {
                    anchor.reused_batches = anchor.reused_batches.saturating_add(1);
                } else {
                    directory.append_only_since_anchor = false;
                }
            }
            directory.generated_in_batch = false;
            self.estimated_bytes = self
                .estimated_bytes
                .saturating_sub(previous_provenance)
                .saturating_add(estimated_tree_provenance_bytes(directory));
        }
        Ok(())
    }
}

struct MutableTree {
    snapshot: Option<crab_remote_git::RemoteGitSnapshot>,
    root_oid: Option<ObjectId>,
    directories: HashMap<Vec<u8>, DirectoryState>,
    generated_attribute_blobs: HashMap<Vec<u8>, GeneratedAttributeBlob>,
    estimated_bytes: usize,
    prepared_appends: PreparedAppends,
}

impl MutableTree {
    fn new(snapshot: Option<crab_remote_git::RemoteGitSnapshot>, warm: Option<WarmTree>) -> Self {
        let snapshot_root = snapshot.as_ref().map(|value| value.root_tree_oid());
        let warm = warm.filter(|warm| snapshot_root.is_none() || warm.root_oid == snapshot_root);
        let (root_oid, directories, generated_attribute_blobs, estimated_bytes) = match warm {
            Some(warm) => (
                warm.root_oid,
                warm.directories,
                warm.generated_attribute_blobs,
                warm.estimated_bytes,
            ),
            None => (snapshot_root, HashMap::new(), HashMap::new(), 0),
        };
        Self {
            snapshot,
            root_oid,
            directories,
            generated_attribute_blobs,
            estimated_bytes,
            prepared_appends: PreparedAppends::default(),
        }
    }

    fn into_warm(self) -> WarmTree {
        // Retain only applied edits; unused speculative objects expire with the batch.
        WarmTree {
            root_oid: self.root_oid,
            directories: self.directories,
            generated_attribute_blobs: self.generated_attribute_blobs,
            estimated_bytes: self.estimated_bytes,
        }
    }

    async fn paths(
        &mut self,
        directories: &[Vec<u8>],
        operation: Option<&crab_remote_git::OperationContext>,
    ) -> Result<Vec<Vec<u8>>> {
        let mut paths = Vec::with_capacity(directories.len() + 1);
        let mut directory_path = crab_remote_git::GitPath::root();
        let mut directory_oid = self.root_oid;
        for depth in 0..=directories.len() {
            let key = directory_path.as_bytes().to_vec();
            if !self.directories.contains_key(&key) {
                let entries = match (self.snapshot.as_ref(), directory_oid) {
                    (Some(snapshot), Some(_)) => {
                        load_directory(
                            snapshot,
                            &directory_path,
                            operation.ok_or(Error::WarmStateMiss)?,
                        )
                        .await?
                    }
                    (None, None) | (Some(_), None) => Vec::new(),
                    (None, Some(_)) => return Err(Error::WarmStateMiss),
                };
                let state = DirectoryState {
                    oid: directory_oid,
                    encoding: TreeEncoding::new(&entries),
                    entries,
                    delta_anchor: None,
                    pending_object: None,
                    delta_ancestors: Vec::new(),
                    generated_in_batch: false,
                    append_only_since_anchor: false,
                };
                self.estimated_bytes = self
                    .estimated_bytes
                    .saturating_add(estimated_directory_bytes(&key, &state));
                self.directories.insert(key.clone(), state);
            }
            let state = self
                .directories
                .get(&key)
                .ok_or_else(|| std::io::Error::other("mutation directory state disappeared"))?;
            if state.oid != directory_oid {
                return Err(std::io::Error::other("mutation directory state diverged").into());
            }
            paths.push(key);
            if depth == directories.len() {
                break;
            }
            let component = &directories[depth];
            directory_oid = match find_entry(&state.entries, component) {
                Some(entry) if entry.mode == tree::EntryKind::Tree.into() => Some(entry.oid),
                Some(_) => return Err(Error::NotDirectory),
                None => None,
            };
            directory_path = push_component(&directory_path, component)?;
        }
        Ok(paths)
    }

    fn commit(
        &mut self,
        edits: Vec<DirectoryEdit>,
        generated_attributes: Option<(Vec<u8>, Option<GeneratedAttributeBlob>)>,
    ) -> Result<()> {
        if edits
            .iter()
            .any(|edit| !self.directories.contains_key(&edit.path))
        {
            return Err(std::io::Error::other("mutation directory state disappeared").into());
        }
        for edit in edits {
            let Some(state) = self.directories.get_mut(&edit.path) else {
                return Err(std::io::Error::other("mutation directory state disappeared").into());
            };
            for entry in edit.entries {
                if let Some(index) = entry_index(&state.entries, &entry.name) {
                    let previous = state.entries.remove(index);
                    self.estimated_bytes = self
                        .estimated_bytes
                        .saturating_sub(estimated_tree_entry_bytes(&previous));
                }
                if let Some(replacement) = entry.replacement {
                    self.estimated_bytes = self
                        .estimated_bytes
                        .saturating_add(estimated_tree_entry_bytes(&replacement));
                    let index = state
                        .entries
                        .binary_search(&replacement)
                        .unwrap_or_else(|index| index);
                    state.entries.insert(index, replacement);
                }
            }
            state.oid = edit.oid;
            self.estimated_bytes = self
                .estimated_bytes
                .saturating_sub(state.encoding.estimated_bytes());
            if let Some(encoding) = edit.encoding {
                state.encoding = encoding;
            } else if edit.oid.is_none() {
                state.encoding = TreeEncoding::new(&[]);
            }
            self.estimated_bytes = self
                .estimated_bytes
                .saturating_add(state.encoding.estimated_bytes());
            let previous_provenance = estimated_tree_provenance_bytes(state);
            if edit.oid.is_none() {
                state.delta_anchor = None;
                state.pending_object = None;
                state.delta_ancestors = Vec::new();
                state.generated_in_batch = false;
                state.append_only_since_anchor = false;
            } else if edit.generated {
                state.append_only_since_anchor &= edit.append_only;
                state.pending_object = edit.generated_object;
                state.delta_ancestors = edit.delta_ancestors;
                state.generated_in_batch = true;
            }
            self.estimated_bytes = self
                .estimated_bytes
                .saturating_sub(previous_provenance)
                .saturating_add(estimated_tree_provenance_bytes(state));
            if edit.path.is_empty() {
                self.root_oid = edit.oid;
            }
        }
        if let Some((path, replacement)) = generated_attributes {
            self.replace_generated_attributes(path, replacement);
        }
        Ok(())
    }

    fn replace_generated_attributes(
        &mut self,
        path: Vec<u8>,
        replacement: Option<GeneratedAttributeBlob>,
    ) {
        if let Some(previous) = self.generated_attribute_blobs.remove(&path) {
            self.estimated_bytes = self
                .estimated_bytes
                .saturating_sub(estimated_attribute_blob_bytes(&path, &previous));
        }
        if let Some(replacement) = replacement {
            self.estimated_bytes = self
                .estimated_bytes
                .saturating_add(estimated_attribute_blob_bytes(&path, &replacement));
            self.generated_attribute_blobs.insert(path, replacement);
        }
    }

    async fn blob(
        &self,
        path: &crab_remote_git::GitPath,
        oid: ObjectId,
        operation: Option<&crab_remote_git::OperationContext>,
    ) -> Result<Vec<u8>> {
        let directory = path
            .as_bytes()
            .strip_suffix(b"/.gitattributes")
            .or_else(|| (path.as_bytes() == b".gitattributes").then_some(b"".as_slice()))
            .ok_or(Error::WarmStateMiss)?;
        if let Some(blob) = self.generated_attribute_blobs.get(directory)
            && blob.oid == oid
        {
            return Ok(blob.bytes.clone());
        }
        let snapshot = self.snapshot.as_ref().ok_or(Error::WarmStateMiss)?;
        let blob = snapshot
            .read_blob(path, operation.ok_or(Error::WarmStateMiss)?)
            .await?;
        if blob.metadata.oid != oid {
            return Err(std::io::Error::other("mutation blob identity diverged").into());
        }
        Ok(blob.bytes.to_vec())
    }
}

fn estimated_directory_bytes(path: &[u8], directory: &DirectoryState) -> usize {
    directory
        .entries
        .iter()
        .fold(path.len(), |total, entry| {
            total.saturating_add(estimated_tree_entry_bytes(entry))
        })
        .saturating_add(directory.encoding.estimated_bytes())
        .saturating_add(estimated_tree_provenance_bytes(directory))
}

fn estimated_tree_provenance_bytes(directory: &DirectoryState) -> usize {
    directory
        .delta_ancestors
        .capacity()
        .saturating_mul(std::mem::size_of::<ObjectId>())
        .saturating_add(directory.delta_anchor.as_ref().map_or(0, |anchor| {
            std::mem::size_of::<TreeDeltaAnchor>().saturating_add(anchor.object.data().len())
        }))
        .saturating_add(directory.pending_object.as_ref().map_or(0, |object| {
            std::mem::size_of::<GeneratedObject>().saturating_add(object.data().len())
        }))
}

fn estimated_tree_entry_bytes(entry: &tree::Entry) -> usize {
    std::mem::size_of::<tree::Entry>().saturating_add(entry.filename.len())
}

fn estimated_attribute_blob_bytes(path: &[u8], blob: &GeneratedAttributeBlob) -> usize {
    path.len()
        .saturating_add(std::mem::size_of::<ObjectId>())
        .saturating_add(blob.bytes.len())
}

async fn build_commit(
    tree_state: &mut MutableTree,
    operation: Option<&crab_remote_git::OperationContext>,
    parent: Option<ObjectId>,
    path: &crab_remote_git::GitPath,
    change: Change,
    principal: &str,
    manifest: &mut attributes::Manifest,
) -> Result<Build> {
    let components = path.components().map(<[u8]>::to_vec).collect::<Vec<_>>();
    let (name, directories) = components.split_last().ok_or(Error::IsDirectory)?;
    let paths = tree_state.paths(directories, operation).await?;
    let mut directory_path = crab_remote_git::GitPath::root();
    for component in directories {
        directory_path = push_component(&directory_path, component)?;
    }
    let leaf_path = paths
        .last()
        .ok_or_else(|| std::io::Error::other("object path has no parent tree"))?;
    let leaf_entries = &tree_state
        .directories
        .get(leaf_path)
        .ok_or_else(|| std::io::Error::other("object path parent tree disappeared"))?
        .entries;
    let old = match find_entry(leaf_entries, name) {
        Some(entry) if entry.mode == tree::EntryKind::Tree.into() => {
            return Err(Error::IsDirectory);
        }
        Some(entry) => Some((entry.oid, entry_mode(entry.mode)?)),
        None => None,
    };
    let path_string = std::str::from_utf8(path.as_bytes())
        .map_err(|_| std::io::Error::other("S3 object path is not UTF-8"))?;
    let current_attributes = old
        .as_ref()
        .and_then(|(oid, _)| manifest.object(path_string, *oid));
    match &change {
        Change::Put { condition, .. }
            if !put_condition_matches(condition, old.as_ref(), current_attributes) =>
        {
            return Err(Error::PreconditionFailed);
        }
        Change::Delete { condition } => {
            validate_delete_condition(condition, old.as_ref(), current_attributes)?;
        }
        Change::Put { .. } | Change::Attributes { .. } => {}
    }
    let lfs_attributes = match &change {
        Change::Put {
            track_lfs: true, ..
        } if name.as_slice() == b".gitattributes" => return Err(Error::InvalidAttributes),
        Change::Put {
            track_lfs: true, ..
        } => {
            prepare_lfs_attributes(tree_state, &directory_path, leaf_entries, name, operation)
                .await?
        }
        Change::Put { .. } | Change::Attributes { .. } | Change::Delete { .. } => None,
    };
    let mut leaf_edits = Vec::with_capacity(2);
    let (etag, changed, pending_attributes) = match change {
        Change::Put {
            bytes,
            track_lfs: _,
            attributes,
            condition: _,
        } => {
            let object = match tree_state.prepared_appends.blob(&bytes) {
                Some(object) => object,
                None => GeneratedObject::new(Kind::Blob, bytes.clone())?,
            };
            let oid = object.oid();
            let digest = md5::Md5::digest(&bytes);
            let logical_size = attributes.logical_size.unwrap_or(bytes.len() as u64);
            let etag = attributes
                .etag_override
                .clone()
                .unwrap_or_else(|| digest.iter().map(|byte| format!("{byte:02x}")).collect());
            if attributes.completion_upload_id.is_some()
                && old.is_some_and(|(old_oid, mode)| old_oid == oid && mode == EntryMode::Regular)
                && current_attributes
                    .is_some_and(|stored| stored.matches_pending(&attributes, &etag, logical_size))
                && lfs_attributes.is_none()
            {
                return Ok(Build::Noop(Outcome { etag: Some(etag) }));
            }
            leaf_edits.push(TreeEntryEdit {
                name: name.clone(),
                replacement: Some(tree::Entry {
                    mode: tree::EntryKind::Blob.into(),
                    filename: BString::from(name.clone()),
                    oid,
                }),
            });
            let changed = (!old.is_some_and(|(old_oid, _)| old_oid == oid)).then_some(object);
            (Some(etag), changed, Some((oid, attributes, logical_size)))
        }
        Change::Attributes {
            expected,
            attributes,
        } => {
            if old.is_none_or(|(oid, mode)| {
                oid != expected || !matches!(mode, EntryMode::Regular | EntryMode::Executable)
            }) {
                return Err(Error::PreconditionFailed);
            }
            let logical_size = attributes.logical_size.ok_or_else(|| {
                std::io::Error::other("attribute-only mutation is missing object size")
            })?;
            let etag = attributes.etag_override.clone().ok_or_else(|| {
                std::io::Error::other("attribute-only mutation is missing object ETag")
            })?;
            if current_attributes
                .is_some_and(|stored| stored.matches_pending(&attributes, &etag, logical_size))
            {
                return Ok(Build::Noop(Outcome { etag: Some(etag) }));
            }
            (Some(etag), None, Some((expected, attributes, logical_size)))
        }
        Change::Delete { .. } => {
            if old.is_none() {
                return Ok(Build::Noop(Outcome { etag: None }));
            }
            leaf_edits.push(TreeEntryEdit {
                name: name.clone(),
                replacement: None,
            });
            (None, None, None)
        }
    };
    let seconds = now_seconds()?;
    let mut objects = Vec::new();
    let mut tree_delta_bases = Vec::new();
    let mut attribute_changes = std::collections::BTreeMap::new();
    if let Some(object) = changed {
        objects.push(object);
    }
    if let Some(attributes) = lfs_attributes {
        let attributes_path = push_component(&directory_path, b".gitattributes")?;
        let attributes_path = std::str::from_utf8(attributes_path.as_bytes())
            .map_err(|_| std::io::Error::other("S3 attribute path is not UTF-8"))?
            .to_owned();
        let generated_attributes = attributes::ObjectAttributes::new(
            attributes.object.oid(),
            crate::gateway::md5_hex(attributes.object.data()),
            attributes.object.data().len() as u64,
            seconds,
            attributes::PutAttributes::default(),
        );
        leaf_edits.push(TreeEntryEdit {
            name: b".gitattributes".to_vec(),
            replacement: Some(tree::Entry {
                mode: attributes.mode,
                filename: BString::from(b".gitattributes".to_vec()),
                oid: attributes.object.oid(),
            }),
        });
        attribute_changes.insert(attributes_path, Some(generated_attributes));
        objects.push(attributes.object);
    }
    let object_attributes = pending_attributes.map(|(oid, pending, size)| {
        attributes::ObjectAttributes::new(
            oid,
            etag.clone().unwrap_or_default(),
            size,
            seconds,
            *pending,
        )
    });
    attribute_changes.insert(path_string.to_owned(), object_attributes.clone());
    let attribute_identity = serde_json::to_vec(&attribute_changes)
        .map_err(|source| Error::Attributes(Box::new(crate::Error::Attributes { source })))?;
    let attribute_digest = blake3::hash(&attribute_identity).to_hex();

    let generated_attributes =
        generated_attribute_update(tree_state, leaf_path, leaf_entries, &leaf_edits, &objects);
    let mut directory_edits = Vec::with_capacity(paths.len());
    let mut tree_oid = None;
    let mut entries = leaf_edits;
    for depth in (0..paths.len()).rev() {
        let state = tree_state
            .directories
            .get(&paths[depth])
            .ok_or_else(|| std::io::Error::other("mutation directory state disappeared"))?;
        let changed = tree_entries_changed(&state.entries, &entries);
        let empty = tree_entry_count_after_edits(&state.entries, &entries) == 0;
        let (oid, delta_ancestors, encoding, generated_object, append_only) = if !changed {
            (state.oid, Vec::new(), None, None, false)
        } else if depth > 0 && empty {
            (None, Vec::new(), None, None, false)
        } else {
            let (oid, ancestors, encoding, object, append_only) = encode_tree_with_edits(
                state,
                &entries,
                &mut objects,
                &mut tree_delta_bases,
                &tree_state.prepared_appends,
            )?;
            (
                Some(oid),
                ancestors,
                Some(encoding),
                Some(object),
                append_only,
            )
        };
        directory_edits.push(DirectoryEdit {
            path: paths[depth].clone(),
            oid,
            entries,
            encoding,
            generated_object,
            generated: changed && !(depth > 0 && empty),
            append_only,
            delta_ancestors,
        });
        if depth == 0 {
            tree_oid = oid;
            break;
        }
        let directory_name = &directories[depth - 1];
        entries = vec![TreeEntryEdit {
            name: directory_name.clone(),
            replacement: oid.map(|oid| tree::Entry {
                mode: tree::EntryKind::Tree.into(),
                filename: BString::from(directory_name.clone()),
                oid,
            }),
        }];
    }
    let tree = tree_oid.ok_or_else(|| std::io::Error::other("root tree was not encoded"))?;
    let commit_bytes = commit_bytes(tree, parent, principal, seconds, attribute_digest.as_str());
    let object = GeneratedObject::new(Kind::Commit, commit_bytes)?;
    let commit = object.oid();
    objects.push(object);
    tree_state.commit(directory_edits, generated_attributes)?;
    for (path, attributes) in &attribute_changes {
        manifest.update(path.clone(), attributes.clone());
    }
    Ok(Build::Commit(Box::new(BuiltCommit {
        parent,
        commit,
        etag,
        objects,
        tree_delta_bases,
        attribute_changes,
    })))
}

fn put_condition_matches(
    condition: &PutCondition,
    old: Option<&(ObjectId, EntryMode)>,
    current_attributes: Option<&attributes::ObjectAttributes>,
) -> bool {
    match condition {
        PutCondition::None => true,
        PutCondition::IfNoneMatchAny => old.is_none(),
        PutCondition::IfMatch {
            object,
            etag,
            attributes_present,
        } => object_condition_matches(*object, etag, *attributes_present, old, current_attributes),
    }
}

fn validate_delete_condition(
    condition: &DeleteCondition,
    old: Option<&(ObjectId, EntryMode)>,
    current_attributes: Option<&attributes::ObjectAttributes>,
) -> Result<()> {
    match condition {
        DeleteCondition::None => Ok(()),
        DeleteCondition::IfMatchAny { missing } if old.is_none() => {
            Err(missing_delete_error(*missing))
        }
        DeleteCondition::IfMatchAny { .. } => Ok(()),
        DeleteCondition::IfMatch { missing, .. } if old.is_none() => {
            Err(missing_delete_error(*missing))
        }
        DeleteCondition::IfMatch {
            object,
            etag,
            attributes_present,
            missing: _,
        } if object_condition_matches(
            *object,
            etag,
            *attributes_present,
            old,
            current_attributes,
        ) =>
        {
            Ok(())
        }
        DeleteCondition::IfMatch { .. } => Err(Error::PreconditionFailed),
    }
}

fn missing_delete_error(result: MissingDeleteResult) -> Error {
    match result {
        MissingDeleteResult::PreconditionFailed => Error::PreconditionFailed,
        MissingDeleteResult::NotFound => Error::ConditionalTargetMissing,
    }
}

fn object_condition_matches(
    object: ObjectId,
    etag: &str,
    attributes_present: bool,
    old: Option<&(ObjectId, EntryMode)>,
    current_attributes: Option<&attributes::ObjectAttributes>,
) -> bool {
    old.is_some_and(|(oid, _)| *oid == object)
        && match (attributes_present, current_attributes) {
            (_, Some(value)) => value.etag == etag,
            (true, None) => false,
            (false, None) => true,
        }
}

struct LfsAttributesChange {
    object: GeneratedObject,
    mode: gix_object::tree::EntryMode,
}

async fn prepare_lfs_attributes(
    tree_state: &MutableTree,
    directory: &crab_remote_git::GitPath,
    entries: &[tree::Entry],
    filename: &[u8],
    operation: Option<&crab_remote_git::OperationContext>,
) -> Result<Option<LfsAttributesChange>> {
    let attributes_entry = find_entry(entries, b".gitattributes");
    let (mut bytes, mode, old_oid) = match attributes_entry {
        Some(entry) => {
            let mode = entry_mode(entry.mode)?;
            if !matches!(mode, EntryMode::Regular | EntryMode::Executable) {
                return Err(Error::InvalidAttributes);
            }
            let path = push_component(directory, b".gitattributes")?;
            let bytes = tree_state.blob(&path, entry.oid, operation).await?;
            if !matches!(
                crab_git::classify(&bytes),
                crab_git::PointerKind::NotAPointer
            ) {
                return Err(Error::InvalidAttributes);
            }
            (bytes, entry.mode, Some(entry.oid))
        }
        None => (Vec::new(), tree::EntryKind::Blob.into(), None),
    };
    let line = lfs_attributes_line(filename);
    if bytes
        .split(|byte| *byte == b'\n')
        .any(|existing| existing.strip_suffix(b"\r").unwrap_or(existing) == line.as_bytes())
    {
        return Ok(None);
    }
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(line.as_bytes());
    bytes.push(b'\n');
    let object = GeneratedObject::new(Kind::Blob, bytes)?;
    if old_oid == Some(object.oid()) {
        return Ok(None);
    }
    Ok(Some(LfsAttributesChange { object, mode }))
}

async fn load_directory(
    snapshot: &crab_remote_git::RemoteGitSnapshot,
    path: &crab_remote_git::GitPath,
    operation: &crab_remote_git::OperationContext,
) -> Result<Vec<tree::Entry>> {
    let mut cursor = None;
    let mut entries = Vec::new();
    loop {
        let page = snapshot
            .list_directory(
                path,
                &crab_remote_git::PageRequest::new(TREE_PAGE_SIZE, cursor)?,
                operation,
            )
            .await?;
        entries.extend(page.items.into_iter().map(tree_entry));
        let Some(next) = page.next else {
            break;
        };
        cursor = Some(next);
    }
    entries.sort();
    Ok(entries)
}

fn tree_entry(entry: crab_remote_git::TreeEntry) -> tree::Entry {
    let name = entry
        .path
        .components()
        .last()
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    tree::Entry {
        mode: git_entry_mode(entry.mode),
        filename: BString::from(name),
        oid: entry.oid,
    }
}

fn entry_mode(mode: gix_object::tree::EntryMode) -> Result<EntryMode> {
    Ok(match mode.kind() {
        tree::EntryKind::Tree => EntryMode::Tree,
        tree::EntryKind::Blob => EntryMode::Regular,
        tree::EntryKind::BlobExecutable => EntryMode::Executable,
        tree::EntryKind::Link => EntryMode::Symlink,
        tree::EntryKind::Commit => EntryMode::Submodule,
    })
}

fn git_entry_mode(mode: EntryMode) -> gix_object::tree::EntryMode {
    match mode {
        EntryMode::Tree => tree::EntryKind::Tree,
        EntryMode::Regular => tree::EntryKind::Blob,
        EntryMode::Executable => tree::EntryKind::BlobExecutable,
        EntryMode::Symlink => tree::EntryKind::Link,
        EntryMode::Submodule => tree::EntryKind::Commit,
    }
    .into()
}

fn find_entry<'a>(entries: &'a [tree::Entry], name: &[u8]) -> Option<&'a tree::Entry> {
    entry_index(entries, name).map(|index| &entries[index])
}

fn entry_index(entries: &[tree::Entry], name: &[u8]) -> Option<usize> {
    [tree::EntryKind::Blob, tree::EntryKind::Tree]
        .into_iter()
        .find_map(|kind| {
            entries
                .binary_search(&tree::Entry {
                    mode: kind.into(),
                    filename: BString::from(name),
                    oid: ObjectId::empty_blob(gix_hash::Kind::Sha1),
                })
                .ok()
        })
}

fn push_component(
    parent: &crab_remote_git::GitPath,
    component: &[u8],
) -> Result<crab_remote_git::GitPath> {
    let mut path = parent.as_bytes().to_vec();
    if !path.is_empty() {
        path.push(b'/');
    }
    path.extend_from_slice(component);
    crab_remote_git::GitPath::new(path).map_err(Error::Remote)
}

fn tree_entries_changed(entries: &[tree::Entry], edits: &[TreeEntryEdit]) -> bool {
    edits
        .iter()
        .any(|edit| find_entry(entries, &edit.name) != edit.replacement.as_ref())
}

fn tree_entry_count_after_edits(entries: &[tree::Entry], edits: &[TreeEntryEdit]) -> usize {
    edits.iter().fold(entries.len(), |count, edit| {
        match (
            find_entry(entries, &edit.name).is_some(),
            edit.replacement.is_some(),
        ) {
            (true, false) => count.saturating_sub(1),
            (false, true) => count.saturating_add(1),
            (true, true) | (false, false) => count,
        }
    })
}

fn tree_entry_after_edits<'a>(
    entries: &'a [tree::Entry],
    edits: &'a [TreeEntryEdit],
    name: &[u8],
) -> Option<&'a tree::Entry> {
    edits
        .iter()
        .rev()
        .find(|edit| edit.name == name)
        .map_or_else(
            || find_entry(entries, name),
            |edit| edit.replacement.as_ref(),
        )
}

fn generated_attribute_update(
    tree_state: &MutableTree,
    path: &[u8],
    entries: &[tree::Entry],
    edits: &[TreeEntryEdit],
    objects: &[GeneratedObject],
) -> Option<(Vec<u8>, Option<GeneratedAttributeBlob>)> {
    let current = tree_state.generated_attribute_blobs.get(path);
    let Some(attributes) = tree_entry_after_edits(entries, edits, b".gitattributes") else {
        return current.is_some().then(|| (path.to_vec(), None));
    };
    for object in objects {
        if object.kind() == Kind::Blob && object.oid() == attributes.oid {
            return Some((
                path.to_vec(),
                Some(GeneratedAttributeBlob {
                    oid: attributes.oid,
                    bytes: object.data().to_vec(),
                }),
            ));
        }
    }
    match current {
        Some(current) if current.oid == attributes.oid => None,
        Some(_) => Some((path.to_vec(), None)),
        None => None,
    }
}

fn append_only_entries<'a>(
    existing: &[tree::Entry],
    edits: &'a [TreeEntryEdit],
) -> Option<Vec<&'a tree::Entry>> {
    if edits.is_empty() {
        return None;
    }
    let mut appended = Vec::with_capacity(edits.len());
    for edit in edits {
        let replacement = edit.replacement.as_ref()?;
        if replacement.filename.as_slice() != edit.name
            || entry_index(existing, &edit.name).is_some()
        {
            return None;
        }
        appended.push(replacement);
    }
    appended.sort_unstable();
    if appended
        .windows(2)
        .any(|entries| entries[0].filename == entries[1].filename)
        || existing
            .last()
            .is_some_and(|last| appended.first().is_some_and(|first| *first <= last))
    {
        return None;
    }
    Some(appended)
}

fn encoded_tree_entry_bytes(entry: &tree::Entry) -> usize {
    entry.mode.as_bytes(&mut [0; 6]).len() + entry.filename.len() + entry.oid.as_bytes().len() + 2
}

fn encode_appended_tree(
    old: &DirectoryState,
    appended: &[&tree::Entry],
    base: &GeneratedObject,
    prepared: &PreparedAppends,
) -> Result<(TreeEncoding, GeneratedObject)> {
    let inherited_suffix = old
        .encoding
        .bytes
        .get(base.data().len()..)
        .ok_or_else(|| std::io::Error::other("tree delta base exceeds current encoding"))?;
    let appended_bytes = appended
        .iter()
        .map(|entry| encoded_tree_entry_bytes(entry))
        .sum::<usize>();
    let mut suffix = Vec::with_capacity(inherited_suffix.len().saturating_add(appended_bytes));
    suffix.extend_from_slice(inherited_suffix);
    for entry in appended {
        append_tree_entry(&mut suffix, entry);
    }
    let suffix = Bytes::from(suffix);
    let (encoding, object) = match prepared.tree(base.oid(), &suffix) {
        Some(prepared) => prepared,
        None => {
            let object = GeneratedObject::append(base, &suffix)?;
            let mut next_offset = old.encoding.bytes.len();
            let mut offsets = Vec::with_capacity(old.entries.len() + appended.len() + 1);
            offsets.extend_from_slice(&old.encoding.offsets[..old.entries.len()]);
            for entry in appended {
                offsets.push(next_offset);
                next_offset = next_offset.saturating_add(encoded_tree_entry_bytes(entry));
            }
            offsets.push(next_offset);
            let encoding = TreeEncoding {
                bytes: object.shared_data(),
                offsets: Arc::new(offsets),
                allocated_bytes: object.data().len(),
            };
            (encoding, object)
        }
    };
    if object.data().len() != old.encoding.bytes.len().saturating_add(appended_bytes) {
        return Err(std::io::Error::other("appended tree encoding length diverged").into());
    }
    Ok((encoding, object))
}

fn encode_tree_with_edits(
    old: &DirectoryState,
    edits: &[TreeEntryEdit],
    objects: &mut Vec<GeneratedObject>,
    delta_bases: &mut Vec<TreeDeltaBase>,
    prepared: &PreparedAppends,
) -> Result<(ObjectId, Vec<ObjectId>, TreeEncoding, GeneratedObject, bool)> {
    let appended_entries = append_only_entries(&old.entries, edits);
    let append_only = appended_entries.is_some();
    let mut changes = BTreeMap::<usize, (bool, Vec<&tree::Entry>)>::new();
    for edit in edits {
        if let Some(index) = entry_index(&old.entries, &edit.name) {
            changes.entry(index).or_default().0 = true;
        }
        if let Some(replacement) = &edit.replacement {
            let index = old
                .entries
                .binary_search(replacement)
                .unwrap_or_else(|index| index);
            changes.entry(index).or_default().1.push(replacement);
        }
    }
    let append_base = if let Some(entries) = &appended_entries {
        if old.generated_in_batch {
            old.pending_object
                .as_ref()
                .filter(|object| Some(object.oid()) == old.oid)
        } else if old.append_only_since_anchor {
            old.delta_anchor.as_ref().map(|anchor| &anchor.object)
        } else {
            None
        }
        .map(|base| (base, entries.as_slice()))
    } else {
        None
    };
    let (encoding, object) = if let Some((base, appended)) = append_base {
        // Appending from an identity-bound prefix lets pack preparation emit the
        // exact Git delta directly without comparing both complete tree buffers.
        encode_appended_tree(old, appended, base, prepared)?
    } else {
        let added_bytes = edits
            .iter()
            .filter_map(|edit| edit.replacement.as_ref())
            .map(encoded_tree_entry_bytes)
            .sum::<usize>();
        let mut encoding = TreeEncodingBuilder {
            bytes: Vec::with_capacity(old.encoding.bytes.len() + added_bytes),
            offsets: Vec::with_capacity(old.entries.len() + edits.len() + 1),
        };
        // Preserve canonical unchanged byte ranges instead of serializing every
        // sibling for each path-local edit.
        let mut cursor = 0;
        for (index, (remove, mut replacements)) in changes {
            encoding.extend(&old.encoding, cursor..index);
            replacements.sort_unstable();
            for replacement in replacements {
                encoding.push(replacement);
            }
            cursor = index + usize::from(remove);
        }
        encoding.extend(&old.encoding, cursor..old.entries.len());
        encoding.offsets.push(encoding.bytes.len());
        let encoding = encoding.finish();
        let object = GeneratedObject::new(Kind::Tree, encoding.bytes.clone())?;
        (encoding, object)
    };
    let oid = object.oid();
    objects.push(object.clone());
    let mut delta_ancestors = Vec::new();
    let candidate = if old.generated_in_batch {
        old.oid
            .filter(|_| !old.delta_ancestors.contains(&oid))
            .map(|base| (base, None))
    } else {
        // An indefinitely reused full base retransmits every later addition.
        // Renew it periodically while keeping cross-pack delta depth at one.
        old.delta_anchor
            .as_ref()
            .filter(|anchor| anchor.reused_batches < anchor.reuse_limit)
            .map(|anchor| (anchor.object.oid(), Some(anchor.object.clone())))
    };
    if let Some((base, external)) = candidate
        && oid != base
    {
        if old.generated_in_batch {
            delta_ancestors.clone_from(&old.delta_ancestors);
        }
        delta_ancestors.push(base);
        delta_bases.push(TreeDeltaBase {
            object: oid,
            base,
            external,
        });
    }
    Ok((oid, delta_ancestors, encoding, object, append_only))
}

#[cfg(test)]
fn encode_tree(entries: &[tree::Entry]) -> Vec<u8> {
    TreeEncoding::new(entries).bytes.to_vec()
}

fn append_tree_entry(bytes: &mut Vec<u8>, entry: &tree::Entry) {
    let mut mode = [0; 6];
    bytes.extend_from_slice(entry.mode.as_bytes(&mut mode));
    bytes.push(b' ');
    bytes.extend_from_slice(&entry.filename);
    bytes.push(0);
    bytes.extend_from_slice(entry.oid.as_bytes());
}

fn commit_bytes(
    tree: ObjectId,
    parent: Option<ObjectId>,
    principal: &str,
    seconds: u64,
    attribute_digest: &str,
) -> Vec<u8> {
    let name: String = principal
        .chars()
        .filter(|character| !matches!(character, '<' | '>' | '\n' | '\r' | '\0'))
        .take(160)
        .collect();
    let name = if name.trim().is_empty() {
        "Crab S3 user"
    } else {
        name.trim()
    };
    let email = blake3::hash(principal.as_bytes()).to_hex();
    let parent = parent
        .map(|oid| format!("parent {oid}\n"))
        .unwrap_or_default();
    format!(
        "tree {tree}\n{parent}author {name} <{email}@users.crab.invalid> {seconds} +0000\ncommitter {name} <{email}@users.crab.invalid> {seconds} +0000\n\nUpdate object through Crab S3 gateway\n\nCrab-S3-Attributes: {attribute_digest}\n"
    )
    .into_bytes()
}

#[cfg(test)]
fn object_id(kind: Kind, bytes: &[u8]) -> std::result::Result<ObjectId, gix_hash::hasher::Error> {
    gix_object::compute_hash(gix_hash::Kind::Sha1, kind, bytes)
}

async fn prepare_pack(
    objects: Vec<GeneratedObject>,
    delta_bases: BTreeMap<ObjectId, ObjectId>,
    external_delta_bases: BTreeMap<ObjectId, crab_git::incoming_pack::ExternalDeltaBase>,
    cancel: &CancellationToken,
) -> Result<(tempfile::TempDir, crab_git::incoming_pack::PreparedPack)> {
    let cancelled = Arc::new(AtomicBool::new(cancel.is_cancelled()));
    let watched = cancel.clone();
    let flag = Arc::clone(&cancelled);
    let watcher = tokio::spawn(async move {
        watched.cancelled().await;
        flag.store(true, Ordering::Release);
    });
    let worker_flag = Arc::clone(&cancelled);
    let result = tokio::task::spawn_blocking(move || {
        let owner = tempfile::tempdir()?;
        let incoming = crab_git::incoming_pack::IncomingPack::from_verified_objects(
            objects,
            owner.path(),
            crab_git::incoming_pack::ReceiveLimits {
                max_pack_bytes: MAX_GENERATED_PACK_BYTES,
                max_objects: 1_000_000,
                max_object_bytes: 256 * 1024 * 1024,
                max_inflated_bytes: MAX_GENERATED_PACK_BYTES,
                max_delta_depth: 1,
            },
            || worker_flag.load(Ordering::Acquire),
        )?;
        let prepared = incoming
            .prepare_with_external_delta_bases(
                owner.path(),
                MAX_GENERATED_PACK_BYTES,
                &worker_flag,
                &delta_bases,
                &external_delta_bases,
                GENERATED_TREE_DELTA_DEPTH,
                MAX_GENERATED_TREE_DELTA_BYTES,
            )?
            .ok_or_else(|| std::io::Error::other("generated pack contains no objects"))?;
        Ok::<_, Error>((owner, prepared))
    })
    .await?;
    watcher.abort();
    result
}

fn now_seconds() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn check_cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod lease_failure_tests;

#[cfg(test)]
mod tests;
