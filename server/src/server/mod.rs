//! Process composition and lifecycle for the repository application.

use crate::{
    Config, Result,
    auth::Authentication,
    catalog::CatalogStore,
    cells::{approvals::Approvals, repository::actions::push::Policy},
    git::{clones::Clones, receive::push_log::LeafMemory, replies::Replies},
    git_import,
    repository::{
        LISTED_REFS, Repository,
        catalog::{RepositoryIndex, RepositorySet},
        history::Histories,
        views::LastViews,
    },
    transfer_admission::{
        GIT_WAIT, INTERACTIVE_WAIT, PUSHES_PER_SLOT, ProjectionAdmission, SPOOLED_PER_SLOT,
        TransferAdmission, TransferPermit,
    },
};
use axum::serve::ListenerExt as _;
use capacity::CellCapacityReport;
use cellule::sdk::NodeOutcome;
use crab_remote_git::{ObjectLimits, OperationLimits, RemoteGitRuntime, RepositoryOptions};
use crab_write::capsule_protocol::OriginWrites;
use futures_util::StreamExt as _;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

mod background;
pub(crate) mod capacity;
pub(crate) mod email;
pub(crate) mod http;
pub(crate) mod management;
pub(crate) mod mentions;
pub(crate) mod organization_membership;
pub(crate) mod repository_route;
pub(crate) mod security_audit;
pub(crate) mod storage;
pub(crate) mod webhooks;

pub(crate) const MAX_RELEASE_ASSET_BYTES: u64 = 512 * 1024 * 1024;
pub(crate) const MAX_BLOB_BYTES: u64 = 256 * 1024 * 1024;
const READ_ADMISSION_CAPACITY: usize = 16;
const BULK_READ_CAPACITY: usize = 12;
const DATASET_READ_CAPACITY: usize = BULK_READ_CAPACITY - 4;
const DATASET_REQUEST_CAPACITY: usize = DATASET_READ_CAPACITY + 32;
const APP_ADMISSION_CAPACITY: usize = 8;
const MAINTENANCE_ADMISSION_CAPACITY: usize = 2;
const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(110);
/// How long a start waits for Cells whose owner ended without handing them over. Other
/// nodes take them once its lease has expired and its log is recovered.
const TAKEOVER_PATIENCE: Duration =
    Duration::from_secs(3 * crate::cells::runtime::SERVING_LEASE.as_secs());
/// Catalog pages that one background pass may search for repositories of this node.
const OWNER_PAGES: usize = 4;
const OWNER_LOOKUPS: usize = 8;

// Keep the captured SDK graph behind this observation-only boundary so every
// HTTP future need not recursively prove its concrete host services Send/Sync.
trait NativeDomain: Send + Sync {
    fn is_closed(&self) -> bool;

    fn metrics(&self) -> String;

    fn can_delegate(&self) -> bool;
}

impl NativeDomain for cellule::sdk::HostServices {
    fn is_closed(&self) -> bool {
        cellule::sdk::HostServices::is_closed(self)
    }

    fn metrics(&self) -> String {
        crate::cells::runtime::metrics(self)
    }

    fn can_delegate(&self) -> bool {
        self.node_load().is_some_and(|load| {
            load.memory_headroom.load(Ordering::Relaxed)
                && !load.pressured.load(Ordering::Relaxed)
                && !load.draining.load(Ordering::Relaxed)
        })
    }
}

/// Counts a push among those in progress until it drops.
pub(crate) struct PushPlace {
    _push: TransferPermit,
    _spool: Option<TransferPermit>,
}

pub(crate) struct Server {
    pub(crate) repositories: RepositorySet,
    pub(crate) runtime: Arc<RemoteGitRuntime>,
    pub(crate) cells: Option<Arc<crate::cells::CellClient>>,
    pub(crate) owner_routing: Option<http::owner::Routing>,
    native_services: Option<Arc<dyn NativeDomain>>,
    graceful_shutdown: AtomicBool,
    #[cfg(test)]
    pub(crate) cell_test_runtime: Option<Arc<dyn crate::cells::runtime::TestShutdown>>,
    pub(crate) shutdown_mode: tokio::sync::watch::Sender<cellule::sdk::ShutdownMode>,
    pub(crate) options: RepositoryOptions,
    pub(crate) cursor_key: [u8; 32],
    pub(crate) download_url: Option<url::Url>,
    pub(crate) code_indexes: crate::repository::code_index::Cache,
    pub(crate) dataset_indexes: crate::api::datasets::IndexService,
    pub(crate) admission: Arc<Semaphore>,
    pub(crate) bulk_reads: Arc<Semaphore>,
    pub(crate) dataset_reads: Arc<Semaphore>,
    pub(crate) dataset_requests: Semaphore,
    pub(crate) git_discovery: Semaphore,
    /// Bounds the large fetch requests that are still arriving.
    pub(crate) git_bodies: Semaphore,
    /// Refs that stay in memory for the fetches after their listings.
    pub(crate) listed_refs: Arc<Semaphore>,
    pub(crate) transfer_admission: TransferAdmission,
    /// Bounds the pushes from their first byte to their report.
    pub(crate) push_admission: TransferAdmission,
    /// Bounds those whose pack is on disk.
    pub(crate) spool_admission: TransferAdmission,
    /// Bounds those that prepare a pack, and the publications of other requests.
    pub(crate) receive_admission: TransferAdmission,
    pub(crate) leaf_memory: LeafMemory,
    /// Shares the origin among the push logs of all repositories.
    pub(crate) origin_writes: Arc<OriginWrites>,
    pub(crate) last_views: Arc<LastViews>,
    pub(crate) histories: Arc<Histories>,
    pub(crate) dataset_projections: ProjectionAdmission,
    /// Memory budget for buffered Hub writes and package registry uploads.
    pub(crate) hub_writes: crate::huggingface::WriteAdmission,
    pub(crate) local_staging: crate::local_disk::LocalStaging,
    #[cfg(feature = "git-assembly-qualification")]
    pub(crate) pack_dispatch: crate::git::dispatch::Dispatch,
    pub(crate) clones: Arc<Clones>,
    pub(crate) replies: Replies,
    #[cfg(feature = "provider-cdn")]
    pub(crate) lfs_read_cache: Option<crab_cache_store::lfs::LfsPayloadCache>,
    pub(crate) content_retention: crab_coordination::read_retention_runtime::ReadRetentionSession,
    pub(crate) app_admission: Semaphore,
    pub(crate) maintenance_admission: Arc<Semaphore>,
    pub(crate) cancellation: CancellationToken,
    pub(crate) lfs_transfers: Option<crate::git::lfs::Transfers>,
    pub(crate) xet_uploads: crate::git::lfs::xet::Sessions,
    pub(crate) receives: tokio_util::task::TaskTracker,
    pub(crate) auth: Option<Authentication>,
    /// The S3 listener's settings, when this server serves S3.
    pub(crate) s3: Option<crate::S3Config>,
    /// The Iceberg catalog's commit turns and admission, served with `[s3]`.
    pub(crate) iceberg: crate::iceberg::State,
    /// The Hugging Face listener's settings, when this server serves Hub clients.
    pub(crate) huggingface: Option<crate::HuggingFaceConfig>,
    pub(crate) package_storage: Option<crate::packages::PackageStorageRoot>,
    pub(crate) oci_token_key: [u8; 32],
    pub(crate) agent_profiles: Vec<crate::AgentProfile>,
    pub(crate) agent_events: crate::api::agents::EventSignals,
    pub(crate) pipelines: crate::api::Pipelines,
    /// Changes when an operator replaces an approval.
    pub(crate) actions_approvals: tokio::sync::watch::Receiver<Arc<Approvals>>,
    pub(crate) webhook_sender: Option<webhooks::Sender>,
    pub(crate) email: Option<email::Sender>,
    pub(crate) billing: Option<Arc<crate::billing::Billing>>,
    pub(crate) git_import: Option<git_import::ImportContext>,
    pub(crate) catalog: Option<CatalogStore>,
    pub(crate) catalog_healthy: AtomicBool,
    pub(crate) node_healthy: AtomicBool,
    pub(crate) cell_capacity: CellCapacityReport,
    pub(crate) metrics: crate::metrics::Metrics,
    pub(crate) security_audit_scan: tokio::sync::Mutex<security_audit::Scan>,
}

impl Server {
    #[cfg(test)]
    pub(crate) fn for_test(
        repositories: RepositorySet,
        store: crab_storage::Store,
        transfers: usize,
    ) -> Self {
        let metrics = crate::metrics::Metrics::new().unwrap();
        let package_storage = Some(crate::packages::PackageStorageRoot::new(
            store.clone(),
            "test".into(),
        ));
        let clones = Arc::new(Clones::default());
        let local_staging = crate::local_disk::LocalStaging::for_test().with_clones(&clones);
        let runtime = RemoteGitRuntime::new(Default::default(), Arc::new(metrics.clone()))
            .unwrap()
            .with_pack_space(Arc::new(local_staging.clone()));
        let iceberg =
            crate::iceberg::State::new(local_staging.test_cache_root(), &capacity::for_test());
        #[cfg(feature = "provider-cdn")]
        let lfs_read_cache = lfs_read_cache(
            local_staging.test_cache_root().join("lfs-read-cache"),
            16 * 1024 * 1024,
        );
        Self {
            download_url: None,
            repositories,
            runtime: Arc::new(runtime),
            cells: None,
            owner_routing: None,
            #[cfg(feature = "git-assembly-qualification")]
            pack_dispatch: crate::git::dispatch::Dispatch::new(capacity::for_test().pack_workers()),
            native_services: None,
            graceful_shutdown: AtomicBool::new(false),
            cell_test_runtime: None,
            shutdown_mode: tokio::sync::watch::channel(cellule::sdk::ShutdownMode::Preserve).0,
            options: RepositoryOptions::default(),
            cursor_key: [0; 32],
            code_indexes: Default::default(),
            dataset_indexes: crate::api::datasets::IndexService::new(metrics.clone(), true, 2),
            admission: Arc::new(Semaphore::new(READ_ADMISSION_CAPACITY)),
            bulk_reads: Arc::new(Semaphore::new(BULK_READ_CAPACITY)),
            dataset_reads: Arc::new(Semaphore::new(DATASET_READ_CAPACITY)),
            dataset_requests: Semaphore::new(DATASET_REQUEST_CAPACITY),
            hub_writes: crate::huggingface::WriteAdmission::new(
                capacity::for_test().hub_write_budget_mib(),
            ),
            dataset_projections: ProjectionAdmission::new(
                store,
                "test/.crab/http-server/v1/admission".into(),
                crate::transfer_admission::DATASET_PROJECTION_CAPACITY,
            ),
            git_discovery: Semaphore::new(transfers),
            git_bodies: Semaphore::new(transfers),
            listed_refs: Arc::new(Semaphore::new(LISTED_REFS)),
            transfer_admission: TransferAdmission::new(transfers),
            push_admission: TransferAdmission::new(transfers * PUSHES_PER_SLOT),
            spool_admission: TransferAdmission::new(transfers * SPOOLED_PER_SLOT),
            receive_admission: TransferAdmission::new(transfers),
            leaf_memory: LeafMemory::new(capacity::for_test().leaf_memory_bytes()),
            origin_writes: Default::default(),
            last_views: Arc::new(LastViews::new(capacity::for_test().view_memory_bytes())),
            histories: Default::default(),
            local_staging,
            clones,
            replies: Replies::new(capacity::for_test().reply_memory_bytes()),
            #[cfg(feature = "provider-cdn")]
            lfs_read_cache,
            content_retention: Default::default(),
            app_admission: Semaphore::new(APP_ADMISSION_CAPACITY),
            maintenance_admission: Arc::new(Semaphore::new(MAINTENANCE_ADMISSION_CAPACITY)),
            cancellation: CancellationToken::new(),
            lfs_transfers: None,
            xet_uploads: Default::default(),
            receives: tokio_util::task::TaskTracker::new(),
            auth: None,
            s3: None,
            iceberg,
            huggingface: None,
            package_storage,
            oci_token_key: *blake3::hash(b"crab/test-oci-token-key/v1").as_bytes(),
            agent_profiles: Vec::new(),
            agent_events: Default::default(),
            pipelines: Default::default(),
            actions_approvals: tokio::sync::watch::channel(Default::default()).1,
            webhook_sender: None,
            email: None,
            billing: None,
            git_import: None,
            catalog: None,
            catalog_healthy: AtomicBool::new(false),
            node_healthy: AtomicBool::new(false),
            cell_capacity: capacity::for_test(),
            metrics,
            security_audit_scan: Default::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn query_memory(&mut self, bytes: u64) {
        self.cell_capacity.resources.memory_bytes = bytes;
        self.cell_capacity =
            CellCapacityReport::from_resources(self.cell_capacity.resources, 0).unwrap();
        self.iceberg =
            crate::iceberg::State::new(self.local_staging.test_cache_root(), &self.cell_capacity);
    }

    pub(crate) fn cells(&self) -> Option<Arc<crate::cells::CellClient>> {
        self.cells.clone()
    }

    /// What starts Actions runs of this repository without a request.
    pub(crate) fn actions_policy(&self, repository: Uuid) -> Option<Arc<Policy>> {
        self.actions_approvals.borrow().policy(repository)
    }

    /// The origin of URLs handed to clients: the configured sign-in origin,
    /// else the loopback host that a local-trust request named.
    pub(crate) fn public_origin(&self, host: Option<&str>) -> Option<String> {
        self.auth
            .as_ref()
            .map(crate::auth::Authentication::origin)
            .or_else(|| host.map(|host| format!("http://{host}")))
    }

    pub(crate) fn owns_repository(&self, proof: &crate::cells::application::OwnerProof) -> bool {
        self.owner_routing
            .as_ref()
            .is_some_and(|routing| routing.is_local(proof))
    }

    /// Whether this node owns a repository. The owner reads every push accepted before
    /// this call. Another node must [`Self::catch_up`] before it acts on refs.
    pub(crate) async fn local_repository_owner(&self, repo: &Repository) -> Result<bool> {
        let Some(routing) = &self.owner_routing else {
            return Ok(true);
        };
        let proof = routing.locate(self, repo).await?;
        Ok(routing.is_local(&proof))
    }

    /// Let later reads of a repository on this node see every push accepted before this call.
    ///
    /// Only the owner shows a push before the origin has it.
    pub(crate) async fn catch_up(&self, repo: &Repository) -> Result<()> {
        let Some(routing) = &self.owner_routing else {
            return Ok(());
        };
        let proof = routing.locate(self, repo).await?;
        if routing.is_local(&proof) {
            return Ok(());
        }
        routing.flush(&proof.node, repo.id).await?;
        repo.push_log.caught_up(proof.epoch);
        Ok(())
    }

    /// Next repositories of a background pass that this node owns.
    ///
    /// The other nodes cover the rest. A repository without a confirmed owner waits for
    /// a later pass.
    pub(crate) async fn owned_repositories(
        &self,
        cursor: &mut Option<(String, String)>,
        limit: usize,
    ) -> Vec<Arc<Repository>> {
        let mut owned = Vec::new();
        // Other nodes own most repositories of a page, so read several pages.
        for _ in 0..OWNER_PAGES {
            let page = self.repositories.next_batch(cursor, limit);
            let lookups = page.into_iter().map(|repo| async move {
                match self.local_repository_owner(&repo).await {
                    Ok(local) => local.then_some(repo),
                    Err(error) => {
                        tracing::debug!(repository = %repo.id, ?error, "repository owner lookup deferred");
                        None
                    }
                }
            });
            let found = futures_util::stream::iter(lookups.collect::<Vec<_>>())
                .buffered(OWNER_LOOKUPS)
                .collect::<Vec<_>>();
            tokio::select! {
                () = self.cancellation.cancelled() => return Vec::new(),
                found = found => owned.extend(found.into_iter().flatten()),
            }
            if owned.len() >= limit || cursor.is_none() {
                break;
            }
        }
        owned
    }

    #[cfg(test)]
    pub(crate) fn route_test_repository_owners(
        &mut self,
        node: crate::cells::application::OwnerNode,
    ) {
        self.owner_routing = Some(http::owner::Routing::new(node, reqwest::Client::new()));
    }

    #[cfg(test)]
    pub(crate) fn routes_test_repository_owners(&self) -> bool {
        self.owner_routing.is_some()
    }

    pub(crate) fn catalog(&self) -> Option<CatalogStore> {
        self.catalog.clone()
    }

    pub(crate) async fn initialize_catalog_repository(
        &self,
        id: Uuid,
        pending: crate::catalog::RepositoryApplicationState,
    ) -> Result<()> {
        let catalog = self
            .catalog()
            .ok_or(crate::Error::Config("Repository setup requires a catalog"))?;
        self.prepare_catalog_repository(&catalog, id, pending)
            .await?;
        if pending == crate::catalog::RepositoryApplicationState::EmptyCellPending
            && let Some(billing) = &self.billing
        {
            billing
                .record_repository_inception(self, &catalog, id)
                .await
                .map_err(|error| crate::Error::Billing(Box::new(error)))?;
        }
        catalog.mark_cell_ready(id).await?;
        Ok(())
    }

    pub(crate) async fn prepare_catalog_repository(
        &self,
        catalog: &CatalogStore,
        id: Uuid,
        pending: crate::catalog::RepositoryApplicationState,
    ) -> Result<()> {
        if catalog.needs_cell_initialization(id, pending).await? {
            self.cells()
                .ok_or(crate::cells::Error::Unavailable)?
                .initialize(id)
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn install_catalog(
        &self,
        document: crate::catalog::CatalogDocument,
    ) -> Result<()> {
        if document.version <= self.repositories.version() {
            return Ok(());
        }
        let catalog = self.catalog().ok_or(crate::Error::Config(
            "repository catalog installation requires a catalog",
        ))?;
        let router = self.cells().ok_or(crate::Error::Config(
            "repository catalog installation requires Cell routing",
        ))?;
        self.repositories
            .install_catalog(&catalog, document, &router)
            .await
    }

    pub(crate) fn cleanup_repositories(
        &self,
    ) -> crate::repository::catalog::CleanupRepositories<'_> {
        crate::repository::catalog::CleanupRepositories {
            live: &self.repositories,
            catalog: self.catalog.as_ref(),
        }
    }

    fn native_is_alive(&self) -> bool {
        // Domain closure is permanent and always wins over later stop intent.
        // Admission/maintenance and catalog readiness are deliberately separate.
        self.native_services
            .as_ref()
            .is_some_and(|services| !services.is_closed())
            && (!self.cancellation.is_cancelled() || self.graceful_shutdown.load(Ordering::Acquire))
    }

    fn request_graceful_shutdown(&self, mode: cellule::sdk::ShutdownMode) -> Result<()> {
        if self.cancellation.is_cancelled() {
            return if self.graceful_shutdown.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err(crate::Error::Config("server is stopping after failure"))
            };
        }
        // Only accepted signal/operator requests set this intent. Generic error
        // cleanup also cancels serving and must not make a closed domain healthy.
        // Preserve is the initial mode: a concurrent signal must not downgrade
        // an explicit handoff. Publish the mode before publishing graceful intent.
        match mode {
            cellule::sdk::ShutdownMode::Handoff => {
                self.shutdown_mode.send_replace(mode);
            }
            cellule::sdk::ShutdownMode::Preserve => (),
        }
        self.graceful_shutdown.store(true, Ordering::Release);
        self.cancellation.cancel();
        Ok(())
    }

    pub(crate) fn accepts_query_work(&self) -> bool {
        self.native_services
            .as_ref()
            .is_none_or(|services| services.can_delegate())
    }

    pub(crate) fn iceberg_task_bytes(&self) -> usize {
        if !self.accepts_query_work() {
            return 0;
        }
        self.cell_capacity.iceberg_task_bytes()
    }

    pub(crate) fn accepts_new_cells(&self) -> bool {
        self.node_healthy.load(Ordering::Acquire)
            && !self.cancellation.is_cancelled()
            && self
                .cells
                .as_ref()
                .is_some_and(|router| !router.is_closed())
    }

    pub(crate) async fn acquire_transfer(
        &self,
        cancellation: &CancellationToken,
    ) -> std::result::Result<
        crate::transfer_admission::TransferPermit,
        crate::transfer_admission::Error,
    > {
        let result = self.transfer_admission.try_acquire(cancellation);
        self.observe_transfer_admission(&result);
        result
    }

    pub(crate) async fn acquire_git_transfer(
        &self,
        cancellation: &CancellationToken,
    ) -> std::result::Result<
        crate::transfer_admission::TransferPermit,
        crate::transfer_admission::Error,
    > {
        let result = self
            .transfer_admission
            .wait_for_capacity(GIT_WAIT, cancellation)
            .await;
        self.observe_transfer_admission(&result);
        result
    }

    /// Admit a push before its pack arrives. It takes a slot once it can use one.
    /// A `spooled` pack is too large for memory.
    pub(crate) async fn admit_push(
        &self,
        spooled: bool,
        cancellation: &CancellationToken,
    ) -> std::result::Result<PushPlace, crate::transfer_admission::Error> {
        let deadline = tokio::time::Instant::now() + GIT_WAIT;
        let left = || deadline.saturating_duration_since(tokio::time::Instant::now());
        let result = async {
            // This wait must not take a place from pushes that fit into memory.
            let spool = if spooled {
                let spool = self.spool_admission.wait_for_capacity(left(), cancellation);
                Some(spool.await?)
            } else {
                None
            };
            let push = self.push_admission.wait_for_capacity(left(), cancellation);
            Ok(PushPlace {
                _push: push.await?,
                _spool: spool,
            })
        }
        .await;
        self.observe_transfer_admission(&result);
        result
    }

    /// Take a slot for a push whose pack has arrived.
    ///
    /// This has no limit of its own. The client would have to send its pack again, and
    /// it hears from the server while it waits.
    pub(crate) async fn acquire_push_slot(
        &self,
        cancellation: &CancellationToken,
    ) -> std::result::Result<
        crate::transfer_admission::TransferPermit,
        crate::transfer_admission::Error,
    > {
        let result = self.receive_admission.wait_in_line(cancellation).await;
        self.observe_transfer_admission(&result);
        result
    }

    /// Pushes have their own slots, so that a burst of clones cannot reject them.
    ///
    /// Take one before any lock or lease that a publication holds.
    pub(crate) async fn acquire_receive(
        &self,
        cancellation: &CancellationToken,
    ) -> std::result::Result<
        crate::transfer_admission::TransferPermit,
        crate::transfer_admission::Error,
    > {
        let result = self
            .receive_admission
            .wait_for_capacity(INTERACTIVE_WAIT, cancellation)
            .await;
        self.observe_transfer_admission(&result);
        result
    }

    pub(crate) async fn acquire_dataset_projection(
        &self,
        cancellation: &CancellationToken,
    ) -> std::result::Result<
        crate::transfer_admission::TransferPermit,
        crate::transfer_admission::Error,
    > {
        let result = self
            .dataset_projections
            .wait_for_capacity(cancellation)
            .await;
        self.observe_transfer_admission(&result);
        result
    }

    fn observe_transfer_admission<T>(
        &self,
        result: &std::result::Result<T, crate::transfer_admission::Error>,
    ) {
        match result {
            Err(crate::transfer_admission::Error::Busy) => {
                self.metrics.record_transfer_admission_rejection(false);
            }
            Err(crate::transfer_admission::Error::Coordination(_)) => {
                self.metrics.record_transfer_admission_rejection(true);
            }
            Ok(_) | Err(crate::transfer_admission::Error::Cancelled) => {}
        }
    }

    pub(crate) async fn finish_maintenance(&self) -> Result<()> {
        let mut result = Ok(());
        for repository in self.repositories.values() {
            result = result.and(repository.finish_maintenance().await);
        }
        result
    }

    #[cfg(test)]
    pub(crate) async fn shutdown_runtimes(&self) -> Result<()> {
        self.dataset_projections.close();
        self.dataset_projections.wait().await;
        self.content_retention.shutdown().await?;
        #[cfg(test)]
        if let Some(cells) = &self.cell_test_runtime {
            cells.shutdown().await?;
        }
        self.runtime.shutdown().await;
        Ok(())
    }
}

#[cfg(feature = "provider-cdn")]
fn lfs_read_cache(
    path: std::path::PathBuf,
    bytes: u64,
) -> Option<crab_cache_store::lfs::LfsPayloadCache> {
    (bytes > 0).then(|| {
        let cache = crab_cache::LocalCache::with_limits(path, bytes, Some(bytes));
        crab_cache_store::lfs::LfsPayloadCache::new(Arc::new(cache))
    })
}

pub(crate) fn cell_node_label(address: &url::Url) -> String {
    format!(
        "crab-{}",
        blake3::hash(address.as_str().as_bytes()).to_hex()
    )
}

impl Config {
    // A fleet may share a TLS certificate. Only the peer address names
    // the same logical node across process generations.
    pub(crate) fn cell_node_name(&self) -> String {
        cell_node_label(&self.cells.peer_advertise)
    }

    /// Wait for the previous serving lease to expire after a fenced process exits.
    ///
    /// Fails on a storage error or a lease still current after thirty seconds.
    /// A replacement must still acquire its own authority during normal startup.
    pub async fn wait_for_serving_lease_expiry(&self) -> Result<()> {
        crate::cells::wait_for_lease_expiry(self, &self.cell_node_name()).await
    }
}

/// Serve configured repositories and compiled React assets until shutdown.
pub async fn serve(config: Config) -> Result<()> {
    run(config, Role::Server).await
}

/// Host enrolled Actions sandboxes on a private Cellar peer.
pub async fn runner(config: Config) -> Result<()> {
    if config.cells.local_action_slots() == 0 {
        return Err(crate::Error::Config(
            "runner requires a local cells.actions_executor enrollment",
        ));
    }
    if config.s3.is_some() || config.s3_gateway.is_some() || config.huggingface.is_some() {
        return Err(crate::Error::Config(
            "runner cannot host S3, S3 gateway or Hugging Face listeners",
        ));
    }
    run(config, Role::Runner).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Server,
    Runner,
}

async fn run(config: Config, role: Role) -> Result<()> {
    config.validate()?;
    // Check optional workers before opening listeners or acquiring Cellar ownership.
    let agent_profiles = crate::api::agents::checked_profiles(&config.agent_profiles).await;
    let s3_gateway = config.s3_gateway()?;
    let mut root = crate::storage_root::StorageRoot::build(&config.storage)?;
    let lfs_transfers = config
        .storage
        .lfs_transfer_origin
        .as_ref()
        .map(|origin| {
            crate::git::lfs::Transfers::new(
                &root.bucket_label,
                config.storage.region.as_deref(),
                origin,
            )
        })
        .transpose()?;
    let auth =
        match config.auth.clone() {
            Some(config) => Some(Authentication::new(config, &root).map_err(|source| {
                crate::Error::Identity {
                    source: Box::new(source),
                }
            })?),
            None => None,
        };
    let email = config
        .notification_email
        .as_ref()
        .zip(config.auth.as_ref())
        .map(|(settings, auth)| email::Sender::new(settings, &auth.public_url))
        .transpose()?;
    let (webhook_signing_key, allow_private_webhook_http) = if let Some(auth) = &auth {
        (auth.webhook_key().copied(), false)
    } else {
        let peer_key = std::fs::read(&config.cells.peer_private_key)?;
        (
            Some(blake3::derive_key(
                "crab/local-outbound-webhook-key/v1",
                &peer_key,
            )),
            true,
        )
    };
    let webhook_sender = Some(webhooks::Sender::new(
        &config.outbound_webhooks,
        webhook_signing_key,
        allow_private_webhook_http,
    )?);
    let pipelines = crate::api::Pipelines::load(&config.pipelines).await?;
    std::fs::create_dir_all(&config.cells.data_dir)?;
    let capacity = CellCapacityReport::measure(&config.cells)?;
    let budget = capacity.admission;
    let session_dir = config
        .cells
        .data_dir
        .join("sessions")
        .join(Uuid::now_v7().to_string());
    let clones = Arc::new(Clones::default());
    let local_staging = crate::local_disk::LocalStaging::new_with_restart_inventory(
        session_dir.join("transfers"),
        budget.local_disk(),
        budget.disk_reserve_bytes + budget.lfs_cache_bytes(),
        &config.cells.data_dir,
        &session_dir,
    )
    .map_err(|source| crate::Error::LocalStaging {
        source: Box::new(source),
    })?
    .with_clones(&clones);
    // Without a name, the file ends with this process.
    let blocks = crab_storage::LocalBlocks::new(
        tempfile::tempfile_in(&session_dir)?,
        budget.block_cache_bytes(),
    );
    let local_staging = local_staging.with_blocks(&blocks);
    root.store = root.store.with_local_blocks(blocks);
    if let Some((bytes, sessions)) = local_staging.restart_inventory_usage() {
        tracing::info!(
            retained_bytes = bytes,
            retained_sessions = sessions,
            "accounted for retained local staging"
        );
    }
    let options = RepositoryOptions::new(
        ObjectLimits::for_objects_of(MAX_BLOB_BYTES),
        OperationLimits {
            max_duration: Duration::from_secs(5 * 60),
            max_logical_objects: 5_000_000,
            max_storage_requests: 6_000_000,
            max_fetched_bytes: 4 * 1024 * 1024 * 1024,
            max_inflated_bytes: 4 * 1024 * 1024 * 1024,
            max_entries: 2_000_000,
            max_history_commits: 75_000,
            max_blame_comparison_cells: 64_000_000,
            max_response_bytes: 8 * 1024 * 1024,
            ..Default::default()
        },
    )?;
    let metrics = crate::metrics::Metrics::new()?;
    let runtime = Arc::new(
        RemoteGitRuntime::new(capacity.read_runtime(), Arc::new(metrics.clone()))?
            .with_pack_space(Arc::new(local_staging.clone())),
    );
    let tls = crate::peer::tls::LoadedPeerTls::load(&config.cells)?;
    let node_name = config.cell_node_name();
    let management_listener = tokio::net::TcpListener::bind(config.management_listen).await?;
    // Cellar requires a bound ingress address distinct from its internal
    // listener. Only authenticated peers can reach a runner's ingress.
    let (listener, public_address) = match role {
        Role::Server => {
            let listener = tokio::net::TcpListener::bind(config.listen).await?;
            let address = listener.local_addr()?;
            (Some(listener), address)
        }
        Role::Runner => (None, management_listener.local_addr()?),
    };
    // Bind before Cell startup so a taken port fails fast; accept only after
    // verification, like the public listener.
    let mut s3_listener = match &config.s3 {
        Some(s3) => Some(tokio::net::TcpListener::bind(s3.listen).await?),
        None => None,
    };
    let mut huggingface_listener = match &config.huggingface {
        Some(hub) => Some(tokio::net::TcpListener::bind(hub.listen).await?),
        None => None,
    };
    let internal_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let internal_address = internal_listener.local_addr()?;
    let peer_work = tokio_util::task::TaskTracker::new();
    let management_shutdown = CancellationToken::new();
    let incoming = crate::peer::incoming(
        internal_address,
        peer_work.clone(),
        management_shutdown.clone(),
    )?;
    let transport = crate::peer::PeerTransport::new(&tls)?;
    // Other nodes need this one before it is open, see `while_opening`.
    let management_open = Arc::new(tokio::sync::SetOnce::new());
    let management = crate::peer::while_opening(incoming.clone(), management_open.clone());
    let stopped = management_shutdown.clone();
    let mut management_task = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
        axum::serve(
            tls.listener(management_listener),
            management.into_make_service_with_connect_info::<crate::peer::tls::PeerTlsIdentity>(),
        )
        .with_graceful_shutdown(stopped.cancelled_owned())
        .await
    }));
    let started = crate::cells::runtime::start(
        &config,
        public_address,
        internal_listener,
        node_name,
        transport.http.clone(),
        transport.stream_http.clone(),
        budget,
    )
    .await?;
    let catalog = CatalogStore::with_cells(root, started.client.clone());
    let opened = async {
        let billing = match &config.billing {
            Some(config) => Some(Arc::new(
                crate::billing::Billing::open(config, started.client.clone())
                    .await
                    .map_err(|source| crate::Error::Billing(Box::new(source)))?,
            )),
            None => None,
        };
        let repositories = load_repositories(&catalog).await?;
        Ok::<_, crate::Error>((repositories, billing))
    }
    .await;
    let (repositories, billing) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            if let Some(executor) = &started.executor {
                executor.closing.cancel();
            }
            if let Some(host) = &started.agent_host {
                host.closing.cancel();
            }
            let stopped = started
                .node
                .shutdown(cellule::sdk::ShutdownMode::Preserve)
                .await
                .map_err(crate::cells::Error::sdk)
                .map_err(crate::Error::Cell)
                .and_then(serving_shutdown);
            stopped?;
            return Err(error);
        }
    };
    let mut node = started.node;
    let cancellation = CancellationToken::new();
    #[cfg(feature = "provider-cdn")]
    let lfs_read_cache = lfs_read_cache(
        config.cells.data_dir.join("lfs-read-cache"),
        budget.lfs_cache_bytes(),
    );
    let package_storage = billing.is_none().then(|| {
        crate::packages::PackageStorageRoot::new(
            catalog.root().store.clone(),
            catalog.root().prefix.clone(),
        )
    });
    let oci_token_key = auth
        .as_ref()
        .and_then(Authentication::credential_key)
        .or(webhook_signing_key)
        .map(|secret| blake3::derive_key("crab/oci-bearer-token/v1", &secret))
        .unwrap_or_else(rand::random);
    let transfers = capacity.transfer_slots();
    let dataset_projections =
        storage::dataset_projections(&catalog, capacity.dataset_projection_slots());
    let iceberg = crate::iceberg::State::new(&config.cells.data_dir, &capacity);
    let iceberg = {
        let mut iceberg = iceberg;
        iceberg.fleet = Some(crate::iceberg::scheduler::Fleet::new(
            started.fleet,
            started.owner.clone(),
            transport.stream_http.clone(),
        ));
        iceberg
    };
    let server = Arc::new(Server {
        download_url: config
            .downloads
            .as_ref()
            .map(|downloads| downloads.url.clone()),
        repositories: repositories.into(),
        runtime: runtime.clone(),
        cells: Some(started.client.clone()),
        #[cfg(feature = "git-assembly-qualification")]
        pack_dispatch: crate::git::dispatch::Dispatch::new(capacity.pack_workers()),
        owner_routing: Some(http::owner::Routing::new(
            started.owner,
            transport.stream_http.clone(),
        )),
        native_services: Some(node.services()),
        graceful_shutdown: AtomicBool::new(false),
        shutdown_mode: tokio::sync::watch::channel(cellule::sdk::ShutdownMode::Preserve).0,
        options,
        #[cfg(test)]
        cell_test_runtime: None,
        code_indexes: Default::default(),
        dataset_indexes: crate::api::datasets::IndexService::new(
            metrics.clone(),
            config.cells.durability == crate::CellDurabilityMode::Fleet,
            config.dataset_workers.unwrap_or(2),
        ),
        cursor_key: auth
            .as_ref()
            .map(Authentication::cursor_key)
            .unwrap_or_else(rand::random),
        admission: Arc::new(Semaphore::new(READ_ADMISSION_CAPACITY)),
        bulk_reads: Arc::new(Semaphore::new(BULK_READ_CAPACITY)),
        dataset_reads: Arc::new(Semaphore::new(DATASET_READ_CAPACITY)),
        dataset_requests: Semaphore::new(DATASET_REQUEST_CAPACITY),
        git_discovery: Semaphore::new(transfers),
        git_bodies: Semaphore::new(transfers),
        listed_refs: Arc::new(Semaphore::new(LISTED_REFS)),
        transfer_admission: TransferAdmission::new(transfers),
        push_admission: TransferAdmission::new(transfers * PUSHES_PER_SLOT),
        spool_admission: TransferAdmission::new(transfers * SPOOLED_PER_SLOT),
        receive_admission: TransferAdmission::new(transfers),
        leaf_memory: LeafMemory::new(capacity.leaf_memory_bytes()),
        origin_writes: Default::default(),
        last_views: Arc::new(LastViews::new(capacity.view_memory_bytes())),
        histories: Default::default(),
        dataset_projections,
        hub_writes: crate::huggingface::WriteAdmission::new(capacity.hub_write_budget_mib()),
        local_staging,
        clones,
        replies: Replies::new(capacity.reply_memory_bytes()),
        #[cfg(feature = "provider-cdn")]
        lfs_read_cache,
        content_retention: Default::default(),
        app_admission: Semaphore::new(APP_ADMISSION_CAPACITY),
        maintenance_admission: Arc::new(Semaphore::new(MAINTENANCE_ADMISSION_CAPACITY)),
        cancellation: cancellation.clone(),
        lfs_transfers,
        xet_uploads: Default::default(),
        receives: tokio_util::task::TaskTracker::new(),
        auth,
        s3: config.s3.clone(),
        iceberg,
        huggingface: config.huggingface.clone(),
        package_storage,
        oci_token_key,
        agent_profiles,
        agent_events: Default::default(),
        pipelines,
        actions_approvals: match &started.executor {
            Some(executor) => executor.approvals.subscribe(),
            None => tokio::sync::watch::channel(Default::default()).1,
        },
        webhook_sender,
        email,
        billing,
        git_import: Some(git_import::ImportContext::new(&config, public_address)),
        catalog: Some(catalog),
        catalog_healthy: AtomicBool::new(true),
        node_healthy: AtomicBool::new(false),
        cell_capacity: capacity,
        metrics,
        security_audit_scan: Default::default(),
    });
    if let Some(executor) = &started.executor {
        executor
            .server
            .set(Arc::downgrade(&server))
            .map_err(|_| crate::cells::Error::Invalid("Actions server already installed"))?;
    }
    if let Some(host) = &started.agent_host {
        host.server
            .set(Arc::downgrade(&server))
            .map_err(|_| crate::cells::Error::Invalid("AgentSandbox server already installed"))?;
    }
    let public_app = http::router(server.clone());
    let s3_app = server
        .s3
        .as_ref()
        .map(|_| crate::s3::router(server.clone()));
    let huggingface_app = server
        .huggingface
        .as_ref()
        .map(|_| crate::huggingface::router(server.clone(), public_app.clone()));
    let management = management::router(server.clone(), incoming).merge(http::owner::router(
        server.clone(),
        public_app.clone(),
        s3_app,
        huggingface_app.clone(),
    ));
    let management = management
        .merge(crate::iceberg::scheduler::router(server.clone()))
        .merge(crate::api::datasets::scoring_router(server.clone()));
    #[cfg(feature = "git-assembly-qualification")]
    let management = management.merge(crate::git::dispatch::router(server.clone()));
    management_open
        .set(management)
        .map_err(|_| crate::Error::Config("management listener was opened twice"))?;
    // The hosted gateway owns its listeners, limits, and drain. This
    // lifecycle starts it, stops when it fails, and awaits its drain.
    let mut s3_gateway = s3_gateway.map(|gateway| {
        tokio_util::task::AbortOnDropHandle::new(tokio::spawn(crab_s3_gateway::serve_until(
            gateway,
            cancellation.clone().cancelled_owned(),
        )))
    });
    let mut s3_gateway_ended = false;
    let mut s3: Option<tokio_util::task::AbortOnDropHandle<std::io::Result<()>>> = None;
    let mut s3_ended = false;
    let mut huggingface: Option<tokio_util::task::AbortOnDropHandle<std::io::Result<()>>> = None;
    let mut huggingface_ended = false;
    let mut background = tokio::task::JoinSet::new();
    let stop = cancellation.clone();
    let public = async move {
        match listener {
            Some(listener) => {
                axum::serve(listener.tap_io(crate::peer::send_promptly), public_app)
                    .with_graceful_shutdown(stop.cancelled_owned())
                    .await
            }
            None => {
                stop.cancelled().await;
                Ok(())
            }
        }
    };
    tokio::pin!(public);
    let mut management_ended = false;
    let mut node_ended = false;
    let mut public_ended = false;
    // The block drops an interrupted verification call before shutdown drains
    // ingress; retaining its request would hold that drain open unnecessarily.
    let primary: Result<()> = {
        let recovery = started.client.verify_repositories(
            server
                .repositories
                .values()
                .iter()
                .map(|repository| repository.id)
                .collect(),
            TAKEOVER_PATIENCE,
        );
        let shutdown = shutdown_signal();
        tokio::pin!(recovery, shutdown);
        let mut verified = false;
        let mut sql_work = Some(started.sql_work);
        let mut source_work = Some(started.source_work);
        // Startup participates in the same lifecycle loop as serving. Signals,
        // peer/runtime failures and management cancellation must drain a restoring
        // node too; readiness probes must not launch maintenance before verification.
        loop {
            tokio::select! {
              result = &mut recovery, if !verified => {
                  if let Err(error) = result { break Err(error); }
                  verified = true;
                  crate::api::agents::listen(&server);
                  server.node_healthy.store(true, Ordering::Release);
                  // Either peer can own Repository and ActionRun Cells. Keep
                  // catalog and Actions outboxes live without starting public
                  // services or unrelated maintenance on runner nodes.
                  let refresh = server.clone();
                  let (updates, discovery) = tokio::sync::watch::channel(None);
                  background.spawn(async move { background::refresh_catalog(refresh, updates).await; Ok(()) });
                  if let Some(work) = source_work.take() {
                      background.spawn(management::action_sources::run(server.clone(), work));
                  }
                  if let Some(executor) = &started.executor {
                      let approvals = executor.approvals.clone();
                      let stop = cancellation.clone();
                      background.spawn(async move { approvals.watch(&stop).await; Ok(()) });
                      background.spawn(management::action_sources::report(server.clone()));
                  }
                  if role == Role::Runner {
                      continue;
                  }
                  if let Some(billing) = server.billing.clone() {
                      let service = server.clone();
                      let capture = billing.clone();
                      let capture_service = server.clone();
                      let payloads = billing.clone();
                      let payload_service = server.clone();
                      let delivery = billing.clone();
                      let delivery_cancel = server.cancellation.clone();
                      let storage_coverage = billing.clone();
                      let storage_cancel = server.cancellation.clone();
                      let activation = billing.clone();
                      let activation_service = server.clone();
                      let monitoring = billing.clone();
                      let monitoring_service = server.clone();
                      background.spawn(async move { billing.run(&service).await; Ok(()) });
                      background.spawn(async move { monitoring.run_monitoring(&monitoring_service).await; Ok(()) });
                      background.spawn(async move { delivery.run_delivery_coverage(&delivery_cancel).await; Ok(()) });
                      background.spawn(async move { storage_coverage.run_storage_coverage(&storage_cancel).await; Ok(()) });
                      background.spawn(async move { activation.run_activation(&activation_service).await; Ok(()) });
                      background.spawn(async move { capture.run_asset_capture(&capture_service).await; Ok(()) });
                      background.spawn(async move { payloads.run_payload_capture(&payload_service).await; Ok(()) });
                  }
                  // Dataset SQL shares the private object cleanup alarm even on
                  // installations that do not expose the S3 Tables listener.
                  if let Some(work) = sql_work.take() {
                      background.spawn(crate::iceberg::query::dispatch(server.clone(), work));
                  }
                  if server.s3.is_some() {
                      background.spawn(crate::s3::multipart::sweep(server.clone()));
                      if server.billing.is_none() {
                          background.spawn(crate::iceberg::maintenance::run(server.clone()));
                      }
                  }
                  s3 = s3_listener.take().map(|listener| {
                      tokio_util::task::AbortOnDropHandle::new(tokio::spawn(crate::s3::serve(
                          server.clone(),
                          listener,
                          cancellation.clone().cancelled_owned(),
                      )))
                  });
                  if server.huggingface.is_some() {
                      background.spawn(crate::huggingface::sweep(server.clone()));
                  }
                  if server.package_storage.is_some() {
                      background.spawn(crate::packages::retention::run(server.clone()));
                  }
                  huggingface = huggingface_listener.take().zip(huggingface_app.clone()).map(|(listener, app)| {
                      tokio_util::task::AbortOnDropHandle::new(tokio::spawn(crate::huggingface::serve(
                          app,
                          listener,
                          cancellation.clone().cancelled_owned(),
                      )))
                  });
                  background.spawn(background::sweep_git_publications(server.clone()));
                  background.spawn(crate::api::datasets::recover_lance_publications(server.clone()));
                  let projection = server.clone();
                  background.spawn(async move { background::sweep_projections(projection).await });
                  background.spawn(crate::repository::code_index::run(server.clone()));
                  if server.dataset_indexes.compute.available_permits() > 0 {
                      background.spawn(crate::api::datasets::run(server.clone()));
                  }
                  background.spawn(crate::api::auto_merge::run(server.clone()));
                  if server.auth.as_ref().and_then(|auth| auth.webhook_key()).is_some() {
                      background.spawn(crate::api::pipelines::run(server.clone()));
                  }
                  let attachments = server.clone();
                  background.spawn(async move { crate::api::discussion_attachments::sweep(attachments).await; Ok(()) });
                  let mentions = server.clone();
                  background.spawn(async move { self::mentions::sweep(mentions).await; Ok(()) });
                  background.spawn(background::sweep_notification_filing(server.clone()));
                  background.spawn(background::sweep_provisioning(server.clone()));
                  // Repository outboxes remain deliverable with sign-in disabled.
                  background.spawn(background::sweep_account_audit(server.clone(), discovery));
                  background.spawn(crate::git_import::mirror::run(server.clone()));
                  background.spawn(crate::git_import::cleanup::run(server.clone()));
                  if server.email.is_some() {
                      background.spawn(email::run(server.clone()));
                  }
                  if server.webhook_sender.is_some() {
                      background.spawn(webhooks::run(server.clone()));
                  }
                  let integrity = server.clone();
                  background.spawn(async move { crate::integrity::run(integrity).await; Ok(()) });
              },
              result = &mut public, if verified => {
                  public_ended = true;
                  break result.map_err(crate::Error::from).and_then(|()| {
                      if cancellation.is_cancelled() && server.graceful_shutdown.load(Ordering::Acquire) { Ok(()) }
                      else { Err(crate::Error::Config("public listener stopped unexpectedly")) }
                  });
              },
              result = &mut management_task => {
                  management_ended = true;
                  break result.map_err(crate::Error::from).and_then(|result| result.map_err(Into::into))
                      .and(Err(crate::Error::Config("management listener stopped unexpectedly")));
              },
              result = completion(&mut s3), if !s3_ended => {
                  s3_ended = true;
                  break match result {
                      Ok(Ok(())) if cancellation.is_cancelled() && server.graceful_shutdown.load(Ordering::Acquire) => Ok(()),
                      Ok(Ok(())) => Err(crate::Error::Config("S3 listener stopped unexpectedly")),
                      Ok(Err(error)) => Err(error.into()),
                      Err(error) => Err(error.into()),
                  };
              },
              result = completion(&mut huggingface), if !huggingface_ended => {
                  huggingface_ended = true;
                  break match result {
                      Ok(Ok(())) if cancellation.is_cancelled() && server.graceful_shutdown.load(Ordering::Acquire) => Ok(()),
                      Ok(Ok(())) => Err(crate::Error::Config("Hugging Face listener stopped unexpectedly")),
                      Ok(Err(error)) => Err(error.into()),
                      Err(error) => Err(error.into()),
                  };
              },
              result = completion(&mut s3_gateway), if !s3_gateway_ended => {
                  s3_gateway_ended = true;
                  break match result {
                      Ok(Ok(())) if cancellation.is_cancelled() && server.graceful_shutdown.load(Ordering::Acquire) => Ok(()),
                      Ok(Ok(())) => Err(crate::Error::Config("S3 gateway stopped unexpectedly")),
                      Ok(Err(error)) => Err(error.into()),
                      Err(error) => Err(error.into()),
                  };
              },
              result = node.finished() => {
                  node_ended = true;
                  break match result {
                      Ok(outcome) => Err(crate::Error::CellStopped(outcome)),
                      Err(error) => Err(crate::cells::Error::sdk(error).into()),
                  };
              },
              result = background.join_next(), if verified => {
                  break match result {
                      Some(Ok(Err(error))) => Err(error),
                      Some(Err(error)) => Err(error.into()),
                      // Draining cancels these loops before the Cellar handoff.
                      // Their normal completion must preserve a successful stop.
                      _ if cancellation.is_cancelled() && server.graceful_shutdown.load(Ordering::Acquire) => Ok(()),
                      _ => Err(crate::Error::Config("server background task stopped unexpectedly")),
                  };
              },
              result = &mut shutdown => {
                  break result.map_err(crate::Error::from)
                      .and_then(|()| server.request_graceful_shutdown(cellule::sdk::ShutdownMode::Preserve));
              },
              () = cancellation.cancelled() => {
                  break if server.graceful_shutdown.load(Ordering::Acquire) { Ok(()) }
                      else { Err(crate::Error::Config("server cancelled without a graceful shutdown request")) };
              },
            }
        }
    };
    server.node_healthy.store(false, Ordering::Release);
    cancellation.cancel();
    let deadline = tokio::time::Instant::now() + SHUTDOWN_DEADLINE;
    // Keep the joined node's outcome even if a later peer drain times out.
    let mut cells = Ok(());
    let cleanup = async {
        // HTTP and Git work must finish before Cellar closes its event domain.
        let public_result = if public_ended {
            Ok(())
        } else {
            public.await.map_err(crate::Error::from)
        };
        // S3 writes publish through receives, so S3 drains before they close.
        let s3 = match s3 {
            Some(task) if !s3_ended => task
                .await
                .map_err(crate::Error::from)
                .and_then(|result| result.map_err(Into::into)),
            _ => Ok(()),
        };
        // Hub commits publish through receives too.
        let huggingface = match huggingface {
            Some(task) if !huggingface_ended => task
                .await
                .map_err(crate::Error::from)
                .and_then(|result| result.map_err(Into::into)),
            _ => Ok(()),
        };
        // The gateway drains from the same cancellation as public HTTP.
        let s3_gateway = match s3_gateway {
            Some(task) if !s3_gateway_ended => task
                .await
                .map_err(crate::Error::from)
                .and_then(|result| result.map_err(Into::into)),
            _ => Ok(()),
        };
        server.receives.close();
        server.receives.wait().await;
        server.dataset_projections.close();
        tokio::join!(
            server.transfer_admission.drain(),
            server.receive_admission.drain(),
            server.dataset_projections.wait()
        );
        let retention = server
            .content_retention
            .shutdown()
            .await
            .map_err(crate::Error::from);
        let maintenance = server.finish_maintenance().await;
        let mut background_result = Ok(());
        while let Some(result) = background.join_next().await {
            let result = result.map_err(crate::Error::from).and_then(|result| result);
            background_result = background_result.and(result);
        }
        started.client.close_admission();
        if let Some(executor) = &started.executor {
            executor.closing.cancel();
        }
        if let Some(host) = &started.agent_host {
            host.closing.cancel();
        }
        // Restarts preserve this logical node. Explicit scale-down releases
        // ownership and waits for a successor before the transport closes.
        let shutdown_mode = *server.shutdown_mode.borrow();
        if !node_ended {
            cells = node
                .shutdown(shutdown_mode)
                .await
                .map_err(crate::cells::Error::sdk)
                .map_err(crate::Error::Cell)
                .and_then(serving_shutdown);
        }
        runtime.shutdown().await;
        management_shutdown.cancel();
        let management = if management_ended {
            Ok(())
        } else {
            management_task
                .await
                .map_err(crate::Error::from)
                .and_then(|result| result.map_err(crate::Error::from))
        };
        peer_work.close();
        peer_work.wait().await;
        public_result
            .and(s3)
            .and(huggingface)
            .and(s3_gateway)
            .and(retention)
            .and(maintenance)
            .and(background_result)
            .and(management)
    };
    let cleaned = tokio::time::timeout_at(deadline, cleanup)
        .await
        .unwrap_or(Err(crate::Error::ShutdownTimeout));
    serving_result(primary, cells, cleaned)
}

fn serving_shutdown(outcome: NodeOutcome) -> Result<()> {
    if matches!(outcome, NodeOutcome::Fenced { .. }) {
        return Err(crate::Error::CellStopped(outcome));
    }
    crate::cells::runtime::finish_shutdown(outcome).map_err(crate::Error::Cell)
}

fn serving_result(primary: Result<()>, cells: Result<()>, cleanup: Result<()>) -> Result<()> {
    // A failed verification or worker can win the select before finished().
    // Only Cellar's explicit fence authorizes replacement after process exit.
    if matches!(cleanup, Err(crate::Error::ShutdownTimeout)) {
        tracing::error!("server shutdown exceeded its deadline");
    }
    match (primary, cells, cleanup) {
        (Err(fence @ crate::Error::CellStopped(NodeOutcome::Fenced { .. })), _, _)
        | (_, Err(fence @ crate::Error::CellStopped(NodeOutcome::Fenced { .. })), _) => Err(fence),
        (_, _, Err(crate::Error::ShutdownTimeout)) => Err(crate::Error::ShutdownTimeout),
        (primary, cells, cleanup) => primary.and(cleanup).and(cells),
    }
}

/// Read the repositories, and wait for the catalog if its owner has just ended.
async fn load_repositories(catalog: &CatalogStore) -> Result<RepositoryIndex> {
    let read = async || {
        catalog.flush_membership_audit().await?;
        let (document, _) = catalog.load().await?;
        crate::repository::catalog::materialize(catalog, document).await
    };
    let deadline = tokio::time::Instant::now() + TAKEOVER_PATIENCE;
    loop {
        match read().await {
            Err(crate::Error::Catalog(crate::catalog::CatalogError::Cell(
                crate::cells::Error::Unavailable,
            ))) if tokio::time::Instant::now() < deadline => {
                tracing::info!("the repository catalog has no reachable owner yet");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            repositories => return repositories,
        }
    }
}

/// A hosted listener task's completion, or never while it is not running.
async fn completion<T>(
    task: &mut Option<tokio_util::task::AbortOnDropHandle<T>>,
) -> std::result::Result<T, tokio::task::JoinError> {
    match task {
        Some(task) => task.await,
        None => std::future::pending().await,
    }
}

async fn shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            signal = terminate.recv() => signal.ok_or_else(|| std::io::Error::other("SIGTERM signal stream closed")),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await
    }
}

#[cfg(test)]
pub(crate) mod peer_e2e_tests;
