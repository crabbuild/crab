//! Repository reads, pinned browse snapshots, and maintenance ownership.

pub(crate) mod code_index;
pub(crate) mod commit_closures;
pub(crate) mod development_branches;
pub(crate) mod development_references;
pub(crate) mod maintenance;
pub(crate) mod projection;
pub(crate) mod settings;

use crate::{
    RepositoryConfig, Result, cells::repository::projection::SourceIdentity,
    git::receive::push_log::PushLog, server::Server,
};
use crab_metadata::capsule_protocol::VisibilityReconciliation;
use crab_read::{
    FetchNegotiation,
    capsule_protocol::{CapsuleRepositoryCapture, CapsuleRepositoryView},
};
use crab_remote_git::{RemoteGitRepository, RepositoryIdentity, RepositoryOptions, RepositoryRefs};
use crab_storage::{Store, StoreLayout};
use std::{
    collections::HashSet,
    sync::{Arc, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OnceCell, OwnedSemaphorePermit};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use views::Opened;

pub(crate) mod access;
pub(crate) mod catalog;
pub(crate) mod history;
pub(crate) mod views;
pub(crate) const GIT_VIEW_LIMITS: crab_read::capsule_protocol::CapsuleReadLimits =
    crab_read::capsule_protocol::CapsuleReadLimits {
        max_capsule_bytes: 2 * 1024 * 1024 * 1024,
        max_frontier_bytes: 2 * 1024 * 1024 * 1024,
    };
pub(crate) const BROWSE_PROBE_INTERVAL: Duration = Duration::from_secs(2);
/// How long a fetch can use the refs that a client listed before it.
const LISTED: Duration = Duration::from_secs(10);
/// Refs of all repositories that wait for such a fetch. Each takes about 1 KiB.
pub(crate) const LISTED_REFS: usize = 64 * 1024;
/// Entries in the browser's first directory request, the only early-attributed page.
pub(crate) const FIRST_PAGE_ENTRIES: usize = 100;

/// Invalidations of this process's pinned browse probes.
///
/// Pushes, maintenance and early browse-index publication advance it. A probe
/// that began before the latest invalidation no longer proves current refs or
/// indexes, so the next read probes origin instead of waiting out its window.
/// A first-page read waiting on this server's build wakes on the next one.
#[derive(Clone, Default)]
pub(crate) struct BrowseProbes(tokio::sync::watch::Sender<u64>);

impl BrowseProbes {
    pub(crate) fn invalidate(&self) {
        self.0.send_modify(|count| *count = count.wrapping_add(1));
    }

    /// Observes the invalidations that follow this call.
    pub(crate) fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.0.subscribe()
    }

    fn count(&self) -> u64 {
        *self.0.borrow()
    }
}

/// The origin's refs as clients have listed them.
struct Listed {
    at: Instant,
    refs: Arc<RepositoryRefs>,
    capture: CapsuleRepositoryCapture,
    _room: OwnedSemaphorePermit,
}

type LastListed = std::sync::Mutex<Option<Listed>>;

struct PendingCapture<T>(Mutex<Option<Arc<OnceCell<Arc<T>>>>>);

impl<T> PendingCapture<T> {
    async fn capture(
        &self,
        wait: Duration,
        read: impl Future<Output = Result<Arc<T>>>,
    ) -> Result<Arc<T>> {
        let group = self.0.lock().await.get_or_insert_with(Arc::default).clone();
        group
            .get_or_try_init(|| async {
                if wait.is_zero() {
                    tokio::task::yield_now().await;
                } else {
                    tokio::time::sleep(wait).await;
                }
                {
                    // Close enrollment before the first origin read. A cancelled
                    // leader's replacement must not remove a newer group.
                    let mut pending = self.0.lock().await;
                    if pending
                        .as_ref()
                        .is_some_and(|slot| Arc::ptr_eq(slot, &group))
                    {
                        *pending = None;
                    }
                }
                read.await
            })
            .await
            .cloned()
    }
}

pub(crate) struct Repository {
    pub(crate) id: Uuid,
    pub(crate) created_at_ms: Option<u64>,
    pub(crate) organization: Option<Uuid>,
    pub(crate) personal_namespace: Option<String>,
    pub(crate) ownership_epoch: u32,
    pub(crate) property_seed: Option<Uuid>,
    pub(crate) forked_from: Option<Uuid>,
    pub(crate) public_fork: bool,
    /// Upstream clone URL of a read-only pull mirror.
    pub(crate) mirror: Option<String>,
    pub(crate) topics: Vec<String>,
    pub(crate) homepage: String,
    pub(crate) license: String,
    pub(crate) is_template: bool,
    pub(crate) config: RepositoryConfig,
    pub(crate) store: Store,
    pub(crate) layout: StoreLayout<Store>,
    edge_reads: Option<EdgeReads>,
    pub(crate) identity: RepositoryIdentity,
    pending_advertisement: PendingCapture<RepositoryRefs>,
    listed: Arc<LastListed>,
    pending_push: PendingCapture<CapsuleRepositoryView>,
    pub(crate) git_publication: Mutex<()>,
    pub(crate) retired_git_pin: tokio::sync::watch::Sender<Option<Uuid>>,
    pub(crate) git_activations: crab_metadata::capsule_protocol::CommittedActivations,
    pub(crate) git_admission: crab_remote::publication::OwnerAdmission,
    pub(crate) git_batches: crate::git::receive::batch::Queue,
    /// Pushes that this owner accepted. `layout` and `store` also serve their leaves.
    pub(crate) push_log: Arc<PushLog>,
    pinned: Mutex<Option<PinnedRepository>>,
    pub(crate) browse_probes: BrowseProbes,
    pub(crate) index_demand: Arc<maintenance::IndexDemand>,
    pub(crate) projection_source: Mutex<Option<crate::repository::projection::CachedSource>>,
    /// Source tokens the code-search and dataset followers finished. A catalog
    /// change installs a new repository object, so its followers start over.
    pub(crate) code_index_source: Mutex<Option<String>>,
    pub(crate) dataset_source: Mutex<Option<String>>,
    pub(crate) dataset_discovery: Mutex<Option<crate::api::datasets::DiscoveryEntry>>,
    maintenance: Mutex<MaintenanceState>,
    pub(crate) integrity: crate::integrity::Status,
}

#[derive(Default)]
struct MaintenanceState {
    next_move: Option<Instant>,
    wake: Option<tokio::sync::oneshot::Sender<()>>,
    worker: Option<
        tokio::task::JoinHandle<crate::repository::maintenance::Result<Option<SourceIdentity>>>,
    >,
    completed: Option<(SourceIdentity, Instant)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MaintenanceSchedule {
    Started,
    Running,
    Completed,
    Deferred,
}

pub(crate) enum MaintenanceTrigger<'a> {
    BranchMove,
    /// A branch move whose uncheckpointed history should not wait for the next pass.
    Checkpoint,
    Poll(&'a SourceIdentity),
    Repair,
}

struct PinnedRepository {
    checked: Option<Instant>,
    /// Invalidations counted when the `checked` probe began.
    invalidations: u64,
    state_digest: String,
    browse_indexes: Option<crab_metadata::capsule_protocol::BrowseIndexes>,
    // Captured view retained until its state has path state, the last derived
    // index. Earlier index publications at the same state reuse it instead of
    // repeating capture and visibility validation for every reopen.
    view: Option<CapsuleRepositoryView>,
    opened: BrowseRepository,
}

impl PinnedRepository {
    /// When the probe that verified this state began, unless invalidated since.
    fn checked(&self, invalidations: u64) -> Option<Instant> {
        self.checked.filter(|_| self.invalidations == invalidations)
    }
}

struct EdgeReads {
    layout: StoreLayout<Store>,
    identity: RepositoryIdentity,
    pinned: Mutex<Option<PinnedRepository>>,
}

#[derive(Clone)]
pub(crate) struct BrowseRepository {
    pub(crate) git: RemoteGitRepository,
    pub(crate) source: crate::cells::repository::projection::SourceIdentity,
    first_page: Option<Arc<RecordedPage>>,
}

/// First root page that the pinned record names before complete path state.
///
/// Every replica reads the same immutable page, at most once per pinned record.
struct RecordedPage {
    layout: StoreLayout<Store>,
    hash: String,
    page: tokio::sync::OnceCell<Arc<crab_remote::browse_indexes::RootPage>>,
}

impl BrowseRepository {
    /// Return the verified first root page the pinned record names, if any.
    ///
    /// A missing or corrupt page only defers the answer to complete path state.
    pub(crate) async fn first_page(&self) -> Option<Arc<crab_remote::browse_indexes::RootPage>> {
        let recorded = self.first_page.as_ref()?;
        let loaded = recorded
            .page
            .get_or_try_init(|| async {
                crab_remote::browse_indexes::load_root_page(&recorded.layout, &recorded.hash)
                    .await
                    .map(Arc::new)
            })
            .await;
        match loaded {
            Ok(page) => Some(Arc::clone(page)),
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "recorded first page is unreadable; attribution waits for path state"
                );
                None
            }
        }
    }
}

impl Repository {
    pub(crate) fn matches_catalog_origin(
        &self,
        root: &crate::storage_root::StorageRoot,
        placement_generation: u64,
        relative_prefix: &str,
    ) -> bool {
        self.identity.placement_generation() == placement_generation
            && root
                .repository_prefix(relative_prefix)
                .is_ok_and(|prefix| prefix == self.layout.repo_prefix())
            && root.store.bucket_identity() == self.layout.store().bucket_identity()
    }

    /// The address of this repository, `owner/name`.
    pub(crate) fn full_name(&self) -> String {
        format!("{}/{}", self.config.owner, self.config.name)
    }

    pub(crate) fn is_personal(&self) -> bool {
        self.personal_namespace.is_some()
            || (self.organization.is_none()
                && crate::catalog::is_personal_namespace(&self.config.owner))
    }

    pub(crate) fn belongs_to_personal_namespace(&self, namespace: &str) -> bool {
        self.owning_organization().is_none()
            && (self.personal_namespace.as_deref() == Some(namespace)
                || self.config.owner == namespace)
    }

    pub(crate) fn owning_organization(&self) -> Option<Uuid> {
        // A personal fork uses its upstream organization's live authority
        // while its address belongs to the member's repository namespace.
        self.organization
            .filter(|_| self.forked_from.is_none() || self.personal_namespace.is_none())
    }

    pub(crate) fn fork_source(&self, server: &Server) -> Option<Arc<Self>> {
        if self.public_fork {
            return server
                .repositories
                .by_id(self.forked_from?)
                .filter(|source| source.forked_from.is_none());
        }
        let organization = self.organization?;
        server
            .repositories
            .by_id(self.forked_from?)
            .filter(|source| {
                source.organization.is_some()
                    && source.forked_from.is_none()
                    && (source.organization == Some(organization)
                        || self.owning_organization().is_some())
            })
    }

    pub(crate) fn new(
        id: Uuid,
        config: RepositoryConfig,
        layout: StoreLayout<Store>,
        identity: RepositoryIdentity,
    ) -> Self {
        let push_log = PushLog::new(layout.clone());
        Self {
            id,
            created_at_ms: None,
            organization: None,
            personal_namespace: None,
            ownership_epoch: 0,
            property_seed: None,
            forked_from: None,
            public_fork: false,
            mirror: None,
            topics: Vec::new(),
            homepage: String::new(),
            license: String::new(),
            is_template: false,
            config,
            store: layout.store().clone(),
            edge_reads: None,
            git_activations: Default::default(),
            git_admission: Default::default(),
            layout,
            identity,
            pending_advertisement: PendingCapture(Mutex::new(None)),
            listed: Default::default(),
            pending_push: PendingCapture(Mutex::new(None)),
            git_publication: Mutex::new(()),
            retired_git_pin: Default::default(),
            git_batches: Default::default(),
            push_log,
            pinned: Mutex::new(None),
            browse_probes: BrowseProbes::default(),
            index_demand: Default::default(),
            projection_source: Mutex::new(None),
            code_index_source: Mutex::new(None),
            dataset_source: Mutex::new(None),
            dataset_discovery: Mutex::new(None),
            maintenance: Mutex::new(MaintenanceState::default()),
            integrity: crate::integrity::Status::default(),
        }
    }

    /// Continue the log of the object this one replaces after a catalog change.
    pub(crate) fn continuing(mut self, previous: Option<&Self>) -> Self {
        if let Some(previous) = previous.filter(|previous| previous.identity == self.identity) {
            self.push_log = Arc::clone(&previous.push_log);
        }
        self
    }

    pub(crate) fn with_read_layout(
        mut self,
        read_layout: Option<(StoreLayout<Store>, RepositoryIdentity)>,
    ) -> Self {
        self.edge_reads = read_layout.map(|(layout, identity)| EdgeReads {
            layout,
            identity,
            pinned: Mutex::new(None),
        });
        self
    }

    pub(crate) async fn finish_maintenance(&self) -> Result<()> {
        // Keep scheduling serialized until the worker joins, so shutdown
        // cannot release ownership while the previous job is still active.
        let mut state = self.maintenance.lock().await;
        // Draining must not wait for a scheduled burst window to expire.
        state.wake.take();
        let Some(task) = state.worker.take() else {
            return Ok(());
        };
        match task.await {
            Ok(Ok(_)) | Ok(Err(maintenance::Error::Cancelled)) => Ok(()),
            Ok(Err(error)) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }

    #[cfg(test)]
    pub(crate) async fn expire_browse_probe(&self) {
        self.browse_probes.invalidate();
    }

    pub(crate) async fn invalidate(&self) {
        // Maintenance can finish without changing Git state. Keep verified
        // data while forcing the next read to check ref and index authority.
        self.browse_probes.invalidate();
        *self.projection_source.lock().await = None;
        self.maintenance.lock().await.completed = None;
    }

    pub(crate) async fn maintenance_running(&self) -> bool {
        self.maintenance
            .lock()
            .await
            .worker
            .as_ref()
            .is_some_and(|job| !job.is_finished())
    }

    pub(crate) async fn schedule_maintenance(
        &self,
        server: &Server,
        trigger: MaintenanceTrigger<'_>,
    ) -> Result<MaintenanceSchedule> {
        let mut state = self.maintenance.lock().await;
        let checkpoint = matches!(trigger, MaintenanceTrigger::Checkpoint);
        let branch_move = checkpoint || matches!(trigger, MaintenanceTrigger::BranchMove);
        let is_repair = matches!(trigger, MaintenanceTrigger::Repair);
        if is_repair {
            // A reader waiting for an index or a namespace change takes
            // priority over coalescing optional work after branch moves.
            state.next_move = None;
        }
        if !matches!(trigger, MaintenanceTrigger::Poll(_)) {
            state.completed = None;
        }
        if state
            .worker
            .as_ref()
            .is_some_and(tokio::task::JoinHandle::is_finished)
        {
            let mut lacks_indexes = false;
            if let Some(worker) = state.worker.take() {
                let completed = worker.await??;
                lacks_indexes = completed.is_none();
                if matches!(trigger, MaintenanceTrigger::Poll(_)) {
                    state.completed = completed.map(|source| (source, Instant::now()));
                }
            }
            *self.projection_source.lock().await = None;
            // The worker's exit already forced a control/index probe. Retain the
            // completed source; invalidate would erase completion and reschedule
            // the same epoch. A pass can leave the indexes out, so a reader that
            // waits for them needs another one.
            if !(branch_move || is_repair && lacks_indexes) {
                return Ok(MaintenanceSchedule::Completed);
            }
        }
        if is_repair {
            self.index_demand.ask();
        }
        if is_repair || checkpoint {
            state.wake.take();
        }
        if state.worker.is_some() {
            return Ok(MaintenanceSchedule::Running);
        }
        if let MaintenanceTrigger::Poll(source) = trigger
            && state.completed.as_ref().is_some_and(|(complete, checked)| {
                complete.source_token == source.source_token
                    && checked.elapsed() < crate::integrity::SCRUB_INTERVAL
            })
        {
            return Ok(MaintenanceSchedule::Completed);
        }
        // A burst gets one immediate build and at most one queued rebuild.
        // Its deadline never slides on new pushes. Waiting uses no permit.
        let now = Instant::now();
        // A poll can reap a finished job between pushes. It must respect the
        // same deadline as the next push or it can restart the whole build.
        let delayed = state.next_move.filter(|at| *at > now && !checkpoint);
        let (wake, wait) = if delayed.is_some() {
            let (tx, rx) = tokio::sync::oneshot::channel();
            (Some(tx), Some(rx))
        } else if server.maintenance_admission.available_permits() == 0
            || matches!(trigger, MaintenanceTrigger::Poll(_)) && self.index_demand.rests()
        {
            return Ok(MaintenanceSchedule::Deferred);
        } else {
            (None, None)
        };
        let cancel = server.cancellation.clone();
        let probes = self.browse_probes.clone();
        let push_log = Arc::clone(&self.push_log);
        let histories = Arc::clone(&server.histories);
        let identity = self.identity.clone();
        let layout = self.layout.clone();
        let admission = Arc::clone(&server.maintenance_admission);
        let observer = crate::billing::root_transitions::observer(server, self)?;
        let projection = maintenance::ProjectionContext {
            repository_id: self.id,
            client: server.cells().map(|router| (*router).clone()),
            metrics: server.metrics.clone(),
            identity: identity.clone(),
            runtime: Arc::clone(&server.runtime),
            options: server.options,
            probes: probes.clone(),
            push_log: Arc::clone(&push_log),
            demand: Arc::clone(&self.index_demand),
        };
        *state = MaintenanceState {
            completed: None,
            wake,
            next_move: (branch_move || delayed.is_some())
                .then(|| delayed.unwrap_or(now) + maintenance::BRANCH_MOVE_INTERVAL),
            worker: Some(tokio::spawn(async move {
                if let (Some(at), Some(wait)) = (delayed, wait) {
                    tokio::select! {
                        () = cancel.cancelled() => return Err(maintenance::Error::Cancelled),
                        _ = wait => {},
                        () = tokio::time::sleep_until(at.into()) => {},
                    }
                }
                // This pass reads the origin, so the push that scheduled it must
                // be there first. One stuck repository would block the others if
                // it held a permit meanwhile.
                let history = histories.recordable(&identity);
                tokio::select! {
                    () = cancel.cancelled() => return Err(maintenance::Error::Cancelled),
                    () = push_log.flushed() => {},
                }
                let result = maintenance::run(
                    layout,
                    admission,
                    cancel,
                    maintenance::Pass::BackgroundMaintenance,
                    observer,
                    history,
                    Some(projection),
                )
                .await;
                push_log.rebase().await;
                // However the build ended, readers re-probe what it left, and
                // first-page reads waiting on it stop waiting.
                probes.invalidate();
                result
            })),
        };
        Ok(MaintenanceSchedule::Started)
    }

    /// Checkpoint the pending pushes of `view`, unless another pass already did.
    pub(crate) async fn checkpoint_now(
        &self,
        server: &Server,
        view: &crab_read::capsule_protocol::CapsuleRepositoryView,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        // A few large pushes can fill a repository, too.
        let pending = u32::try_from(view.capsule_count()?).unwrap_or(u32::MAX);
        let least = pending.min(maintenance::CAPSULE_THRESHOLD);
        let result = crate::repository::maintenance::run(
            self.layout.clone(),
            Arc::clone(&server.maintenance_admission),
            cancellation.clone(),
            crate::repository::maintenance::Pass::ForegroundCheckpoint(least),
            crate::billing::root_transitions::observer(server, self)?,
            server.histories.recordable(&self.identity),
            None,
        )
        .await;
        result.map(drop).map_err(Into::into)
    }

    /// Extend the upload-to-publication window under repository GC writer admission.
    pub(crate) async fn mark_iceberg_write(&self, table: &str) -> crab_storage::Result<()> {
        self.store
            .put(
                &self.layout.table_gc_identity_path(),
                bytes::Bytes::copy_from_slice(self.id.as_bytes()),
            )
            .await?;
        // Same-content retries do not necessarily change the uploaded object's age.
        // This separate marker records activity using the provider's clock.
        self.store
            .put_overwrite(
                &self.layout.table_write_marker(table),
                bytes::Bytes::from_static(b"1"),
            )
            .await?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn open_view(&self) -> Result<CapsuleRepositoryView> {
        crab_read::capsule_protocol::open_view(
            &self.layout,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: 2 * 1024 * 1024 * 1024,
                max_frontier_bytes: 2 * 1024 * 1024 * 1024,
            },
        )
        .await
        .map_err(Into::into)
    }

    pub(crate) async fn ref_oid(&self, name: &str) -> Result<Option<String>> {
        let names = std::collections::BTreeSet::from([name.to_owned()]);
        Ok(self.ref_oids(&names).await?.remove(name))
    }

    pub(crate) async fn ref_oids(
        &self,
        names: &std::collections::BTreeSet<String>,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        Ok(self.ref_view_for_refs(names).await?.refs().clone())
    }

    pub(crate) async fn ref_view_for_refs(
        &self,
        names: &std::collections::BTreeSet<String>,
    ) -> Result<crab_read::capsule_protocol::CapsuleRefView> {
        if let Some(live) = self.push_log.capture()? {
            return Ok(live.selected_ref_view(names)?);
        }
        let root = crab_metadata::capsule_protocol::load_root(&self.layout)
            .await
            .map_err(|source| crate::Error::Settings {
                source: Box::new(source),
            })?;
        // Capture selected heads from one authoritative view. List and review
        // freshness need no packs, browse indexes, or unrelated branches.
        Ok(
            crab_read::capsule_protocol::open_ref_view_from_root_for_refs(
                &self.layout,
                root,
                names,
            )
            .await?,
        )
    }

    pub(crate) async fn advertised_refs(&self, server: &Server) -> Result<Arc<RepositoryRefs>> {
        self.pending_advertisement
            .capture(Duration::ZERO, async {
                let last = server.last_views.of(self.read_source().1);
                let capture = self.capture(&self.layout, last.as_ref()).await?;
                let view = capture.ref_view()?;
                let refs = RepositoryRefs::from_maps(view.head(), view.refs(), view.peeled_refs())?;
                let refs = Arc::new(refs);
                self.expect_fetch(server, capture, &refs);
                Ok(refs)
            })
            .await
    }

    /// Keep these refs for the fetch that usually follows their list.
    fn expect_fetch(
        &self,
        server: &Server,
        capture: CapsuleRepositoryCapture,
        refs: &Arc<RepositoryRefs>,
    ) {
        if self.push_log.is_open() {
            // Its view needs no requests and has the latest pushes.
            return;
        }
        let (layout, identity) = self.read_source();
        let views = &server.last_views;
        views.prepare(identity, capture.with_layout(layout.clone()));
        let count = u32::try_from(refs.entries.len()).unwrap_or(u32::MAX);
        let Ok(room) = Arc::clone(&server.listed_refs).try_acquire_many_owned(count) else {
            // The fetch reads them again.
            return;
        };
        let at = Instant::now();
        *self.listed.lock().unwrap_or_else(PoisonError::into_inner) = Some(Listed {
            at,
            refs: Arc::clone(refs),
            capture,
            _room: room,
        });
        let listed = Arc::downgrade(&self.listed);
        tokio::spawn(async move {
            tokio::time::sleep(LISTED).await;
            if let Some(listed) = listed.upgrade() {
                let mut listed = listed.lock().unwrap_or_else(PoisonError::into_inner);
                listed.take_if(|listed| listed.at <= at);
            }
        });
    }

    /// The refs that a client listed within [`LISTED`], if they have each of `wants`.
    fn listed(&self, wants: &[gix_hash::ObjectId]) -> Option<CapsuleRepositoryCapture> {
        if wants.is_empty() || self.push_log.is_open() {
            return None;
        }
        let listed = self.listed.lock().unwrap_or_else(PoisonError::into_inner);
        let listed = listed.as_ref()?;
        let tips = listed.refs.entries.iter().map(|entry| entry.target);
        let tips = tips.collect::<HashSet<_>>();
        let complete = wants.iter().all(|want| tips.contains(want));
        complete.then(|| listed.capture.with_layout(self.read_layout().clone()))
    }

    #[cfg(test)]
    pub(crate) fn forget_listed(&self) {
        *self.listed.lock().unwrap() = None;
        self.push_log.forget_clients();
    }

    pub(crate) async fn push_view(&self, server: &Server) -> Result<Arc<CapsuleRepositoryView>> {
        // Every caller already holds its own ref lease and GC admission.
        // Only wait for siblings while multiple native pushes are preparing.
        if !self.git_batches.has_peers() {
            return self.open_git_view(server).await;
        }
        self.pending_push
            .capture(Duration::from_millis(3), self.open_git_view(server))
            .await
    }

    pub(crate) async fn open_ref_view(
        &self,
    ) -> Result<crab_read::capsule_protocol::CapsuleRefView> {
        Ok(self.capture(&self.layout, None).await?.ref_view()?)
    }

    /// Capture current refs, at less cost if they are still those of the `last` view.
    ///
    /// Ref authority comes from the origin even if `layout` reads immutable payloads
    /// through a CDN.
    async fn capture(
        &self,
        layout: &StoreLayout<Store>,
        last: Option<&Opened>,
    ) -> Result<CapsuleRepositoryCapture> {
        if let Some(live) = self.push_log.capture()? {
            return Ok(live.with_layout(layout.clone()));
        }
        let last = last.map(|last| &*last.refs);
        let recent = Some(&self.git_activations);
        Ok(CapsuleRepositoryCapture::current(layout.clone(), last, recent).await?)
    }

    pub(crate) async fn default_ref(&self) -> Result<String> {
        if let Some(live) = self.push_log.capture()? {
            return Ok(live.root_snapshot().record().root().head().to_owned());
        }
        let root = crab_metadata::capsule_protocol::load_root(&self.layout)
            .await
            .map_err(|source| crate::Error::Settings {
                source: Box::new(source),
            })?;
        Ok(root.record().root().head().to_owned())
    }

    pub(crate) async fn open_git_view(
        &self,
        server: &Server,
    ) -> Result<Arc<CapsuleRepositoryView>> {
        self.current_view(server, &self.layout, &self.identity)
            .await
    }

    /// Open the current Git view through `layout`, reading only what the last one lacks.
    async fn current_view(
        &self,
        server: &Server,
        layout: &StoreLayout<Store>,
        identity: &RepositoryIdentity,
    ) -> Result<Arc<CapsuleRepositoryView>> {
        // Views of the push log read from the origin, and `layout` may read through a CDN.
        if *identity == self.identity
            && let Some(view) = self.push_log.git_view().await?
        {
            return Ok(view);
        }
        let last = server.last_views.of(identity);
        let capture = self.capture(layout, last.as_ref()).await?;
        Ok(server.last_views.open(identity, capture).await?)
    }

    /// Open the Git view of `capture`, reading only what the view of an open push log
    /// session or the `last` one lacks.
    async fn continued_view(
        &self,
        capture: &CapsuleRepositoryCapture,
        last: Option<Opened>,
    ) -> Result<CapsuleRepositoryView> {
        // Views of the push log read from the origin, and `capture` may read through a CDN.
        let live = match self.edge_reads {
            Some(_) => None,
            None => self.push_log.git_view().await?,
        };
        Ok(match live.or(last.map(|last| last.view)) {
            Some(last) => capture.git_view_after(&last, GIT_VIEW_LIMITS).await?,
            None => capture.git_view(GIT_VIEW_LIMITS).await?,
        })
    }

    pub(crate) async fn open_capsule_repository(
        &self,
        server: &Server,
        options: RepositoryOptions,
        cancellation: &CancellationToken,
    ) -> Result<(Arc<CapsuleRepositoryView>, RemoteGitRepository)> {
        let (layout, identity) = (&self.layout, &self.identity);
        self.open_repository(server, layout, identity, options, cancellation)
            .await
    }

    async fn open_repository(
        &self,
        server: &Server,
        layout: &StoreLayout<Store>,
        identity: &RepositoryIdentity,
        options: RepositoryOptions,
        cancellation: &CancellationToken,
    ) -> Result<(Arc<CapsuleRepositoryView>, RemoteGitRepository)> {
        let view = self.current_view(server, layout, identity).await?;
        let repository =
            Self::repository_for_view(&view, layout, identity, server, options, cancellation)
                .await?;
        Ok((view, repository))
    }

    pub(crate) async fn open_capsule_read_repository(
        &self,
        server: &Server,
        options: RepositoryOptions,
        cancellation: &CancellationToken,
    ) -> Result<(Arc<CapsuleRepositoryView>, RemoteGitRepository)> {
        let (layout, identity) = self.read_source();
        self.open_repository(server, layout, identity, options, cancellation)
            .await
    }

    /// Open the repository for a client that asks for `wants`.
    ///
    /// A push can take away what the client listed a moment ago. The view before that
    /// push then still answers, as stock Git would.
    pub(crate) async fn open_listed_repository(
        &self,
        server: &Server,
        wants: &[gix_hash::ObjectId],
        options: RepositoryOptions,
        cancellation: &CancellationToken,
    ) -> Result<(Arc<CapsuleRepositoryView>, RemoteGitRepository)> {
        if let Some(capture) = self.listed(wants) {
            let (layout, identity) = self.read_source();
            let view = server.last_views.open(identity, capture).await?;
            let repository =
                Self::repository_for_view(&view, layout, identity, server, options, cancellation)
                    .await?;
            return Ok((view, repository));
        }
        let latest = self
            .open_capsule_read_repository(server, options, cancellation)
            .await?;
        let replaced = self.push_log.replaced();
        if replaced.is_empty() || shows(&latest, wants, cancellation).await? {
            return Ok(latest);
        }
        // A branch can grow and then go away, so none of these views needs to have a
        // wanted commit as the tip of a ref.
        let (layout, identity) = (&self.layout, &self.identity);
        for view in replaced {
            let repository =
                Self::repository_for_view(&view, layout, identity, server, options, cancellation)
                    .await?;
            let earlier = (view, repository);
            if shows(&earlier, wants, cancellation).await? {
                return Ok(earlier);
            }
        }
        Ok(latest)
    }

    pub(crate) async fn repository_for_view(
        view: &CapsuleRepositoryView,
        layout: &StoreLayout<Store>,
        identity: &RepositoryIdentity,
        server: &Server,
        options: RepositoryOptions,
        cancellation: &CancellationToken,
    ) -> Result<RemoteGitRepository> {
        Ok(view
            .git_repository_from_store(
                layout.clone(),
                identity.clone(),
                Arc::clone(&server.runtime),
                options,
                2 * 1024 * 1024 * 1024,
                cancellation,
                None,
            )
            .await?)
    }

    pub(crate) async fn open(
        &self,
        server: &Server,
        cancellation: &CancellationToken,
    ) -> Result<BrowseRepository> {
        self.open_within(server, BROWSE_PROBE_INTERVAL, cancellation)
            .await
    }

    /// Reuse a snapshot that a probe verified within `window`, else probe origin.
    pub(crate) async fn open_within(
        &self,
        server: &Server,
        window: Duration,
        cancellation: &CancellationToken,
    ) -> Result<BrowseRepository> {
        self.open_pinned(
            &self.layout,
            &self.identity,
            &self.pinned,
            server,
            cancellation,
            window,
        )
        .await
    }

    /// Return only an already verified source for background followers.
    ///
    /// A missing or invalidated probe is never proof of completion. Let the
    /// follower's own read establish freshness without a preliminary capture.
    pub(crate) async fn observed_source(&self) -> Option<String> {
        let pinned = self.pinned.lock().await;
        let invalidations = self.browse_probes.count();
        pinned
            .as_ref()
            .filter(|cached| cached.checked(invalidations).is_some())
            .map(|cached| cached.opened.source.source_token.clone())
    }

    pub(crate) async fn revalidate(
        &self,
        server: &Server,
        cancellation: &CancellationToken,
    ) -> Result<BrowseRepository> {
        // A 304 reuses browser-held bytes as a current response. The browse
        // freshness window cannot authorize it after a ref or epoch change.
        // Share only an origin probe that began after this call started.
        self.open_pinned(
            &self.layout,
            &self.identity,
            &self.pinned,
            server,
            cancellation,
            Duration::ZERO,
        )
        .await
    }

    pub(crate) async fn open_read(
        &self,
        server: &Server,
        cancellation: &CancellationToken,
    ) -> Result<BrowseRepository> {
        use crab_storage::cdn::CdnConsumer;

        let Some(reader) = &self.edge_reads else {
            self.layout.observe_cdn_read_target(CdnConsumer::Server);
            return self.open(server, cancellation).await;
        };
        reader.layout.observe_cdn_read_target(CdnConsumer::Server);
        self.open_pinned(
            &reader.layout,
            &reader.identity,
            &reader.pinned,
            server,
            cancellation,
            BROWSE_PROBE_INTERVAL,
        )
        .await
    }

    pub(crate) fn read_layout(&self) -> &StoreLayout<Store> {
        self.read_source().0
    }

    /// Where clients' reads get immutable payloads from, which can be a CDN.
    fn read_source(&self) -> (&StoreLayout<Store>, &RepositoryIdentity) {
        match &self.edge_reads {
            Some(reader) => (&reader.layout, &reader.identity),
            None => (&self.layout, &self.identity),
        }
    }

    async fn open_pinned(
        &self,
        layout: &StoreLayout<Store>,
        identity: &RepositoryIdentity,
        pinned: &Mutex<Option<PinnedRepository>>,
        server: &Server,
        cancellation: &CancellationToken,
        reuse: Duration,
    ) -> Result<BrowseRepository> {
        let requested_at = Instant::now();
        let mut pinned = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(crab_remote_git::Error::Cancelled.into()),
            pinned = pinned.lock() => pinned,
        };
        let probe_started = Instant::now();
        let invalidations = self.browse_probes.count();
        // A probe must start after a queued call to cover ref and index
        // changes that could predate that call.
        if let Some(cached) = pinned.as_ref()
            && cached
                .checked(invalidations)
                .is_some_and(|checked| checked > requested_at || checked.elapsed() < reuse)
        {
            return Ok(cached.opened.clone());
        }

        // The index record names its own state digest, so its GET can overlap
        // ref capture. Both reader reuse and construction check that digest.
        let last = server.last_views.of(identity);
        let captured = async {
            tokio::try_join!(
                self.capture(layout, last.as_ref()),
                projection::load_browse_indexes(layout)
            )
        };
        let (capture, mut indexes) = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(crab_remote_git::Error::Cancelled.into()),
            result = captured => result?,
        };
        // A ref can move without changing the root ETag. If it moved, build
        // from the probe's verified heads instead of listing them again.
        let mut retained = None;
        if let Some(cached) = pinned.as_mut()
            && capture.activity()?.state_digest() == cached.state_digest
        {
            indexes = indexes.filter(|value| value.state_digest() == cached.state_digest);
            if indexes == cached.browse_indexes {
                cached.checked = Some(probe_started);
                cached.invalidations = invalidations;
                return Ok(cached.opened.clone());
            }
            retained = cached.view.take();
        }
        let rebuild = async {
            let view = match retained {
                Some(view) => view,
                None => self.continued_view(&capture, last).await?,
            };
            Self::open_browse(
                view.with_browse_indexes(indexes),
                layout,
                identity,
                server,
                cancellation,
            )
            .await
        };
        let mut cached = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(crab_remote_git::Error::Cancelled.into()),
            cached = rebuild => cached?,
        };
        cached.checked = Some(probe_started);
        cached.invalidations = invalidations;
        let opened = cached.opened.clone();
        *pinned = Some(cached);
        Ok(opened)
    }

    pub(crate) async fn open_current(
        &self,
        server: &Server,
        options: RepositoryOptions,
        cancellation: &CancellationToken,
    ) -> Result<RemoteGitRepository> {
        // Native Git and mutation validation must not depend on optional browse
        // indexes or pay their origin requests on the foreground push path.
        self.open_capsule_repository(
            server,
            options.without_ref_namespace(crate::git::ACTIONS_EVENTS),
            cancellation,
        )
        .await
        .map(|(_, repository)| repository)
    }

    async fn open_browse(
        view: CapsuleRepositoryView,
        layout: &StoreLayout<Store>,
        identity: &RepositoryIdentity,
        server: &Server,
        cancellation: &CancellationToken,
    ) -> Result<PinnedRepository> {
        let state_digest = view.state_digest();
        let browse_indexes = view.browse_indexes().cloned();
        let source = crate::repository::projection::source_identity(&view.git_snapshot()?)?;
        let git = view
            .git_repository_from_store(
                layout.clone(),
                identity.clone(),
                Arc::clone(&server.runtime),
                server
                    .options
                    .without_ref_namespace(crate::git::ACTIONS_EVENTS),
                2 * 1024 * 1024 * 1024,
                cancellation,
                None,
            )
            .await?;
        let complete = browse_indexes
            .as_ref()
            .is_some_and(|indexes| indexes.path_state_hash().is_some());
        let first_page = browse_indexes
            .as_ref()
            .and_then(crab_metadata::capsule_protocol::BrowseIndexes::first_page_hash)
            .map(|hash| {
                Arc::new(RecordedPage {
                    layout: layout.clone(),
                    hash: hash.to_owned(),
                    page: tokio::sync::OnceCell::new(),
                })
            });
        Ok(PinnedRepository {
            checked: None,
            invalidations: 0,
            state_digest,
            browse_indexes,
            view: (!complete).then_some(view),
            opened: BrowseRepository {
                git,
                source,
                first_page,
            },
        })
    }
}

/// Whether the refs that a client sees in an opened repository reach each of `wants`.
async fn shows(
    (view, repository): &(Arc<CapsuleRepositoryView>, RemoteGitRepository),
    wants: &[gix_hash::ObjectId],
    cancellation: &CancellationToken,
) -> Result<bool> {
    let VisibilityReconciliation::Paged(closures) = view.git_visibility().await? else {
        // Only views for maintenance hold their closures in another form.
        return Ok(false);
    };
    // The options of the repository can hide refs, and such a ref shows a client nothing.
    let refs = repository.refs();
    match FetchNegotiation::open(&closures, refs, wants, &[], cancellation).await {
        Ok(_) => Ok(true),
        Err(crab_read::ReadError::UnauthorizedObject) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests;
