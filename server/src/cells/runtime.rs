#[cfg(test)]
use std::{future::Future, pin::Pin};
use std::{
    net::SocketAddr,
    sync::{Arc, LazyLock},
};

use cellule::{
    bucket::Bucket,
    engine_api::{Compat, WorkerConfigOptions},
    fleet::LoadedDeployment,
    sdk::{
        ActorIdentity, ActorOptions, ActorPolicy, CompiledApplications, DeploymentGraph,
        ExternalNodeServices, LogOptions, LogWindowOptions, Node, NodeConfig, NodeFleet,
        OwnershipOnEvict, PeerAuth, PeerProbeSigner, ReplicaStorage, ReplicaStorageOptions,
        ReplicationOptions, SignedPeerTransport,
    },
};
use tokio::net::TcpListener;

use super::{
    CellClient, Error, Result, actions, agents, application, catalog, directory, organization,
    package_registry, package_registry_catalog, repository, tenant, xet_index,
};
use crate::{CellDurabilityMode, Config};

// Cellar renews on the dedicated core every third of a lease. Keep the
// node fence within the same takeover budget as replayable publications.
pub(crate) const SERVING_LEASE: std::time::Duration = std::time::Duration::from_secs(6);
const INGRESS_CAPACITY: usize = 128;

pub(crate) struct RunningCells {
    pub agent_host: Option<Arc<super::enrollment::AgentHost>>,
    pub executor: Option<Arc<super::enrollment::Enrollment>>,
    pub sql_work: tokio::sync::mpsc::Receiver<repository::iceberg_wakes::Wake>,
    pub source_work: tokio::sync::mpsc::Receiver<crate::cells::repository::actions::push::Work>,
    pub node: Node,
    pub client: Arc<CellClient>,
    pub owner: application::OwnerNode,
    pub fleet: Arc<dyn crate::iceberg::scheduler::Inventory>,
}

pub(crate) fn finish_shutdown(outcome: cellule::sdk::NodeOutcome) -> Result<()> {
    let cellule::sdk::NodeOutcome::Stopped(report) = outcome else {
        return Err(Error::Invalid("Cellar did not stop gracefully"));
    };
    // Stopped also represents a bounded, incomplete stop. Only completed
    // durability phases justify a successful exit or removal of local evidence.
    let complete = report.ingress_drained
        && report.application_work_drained
        && report.pending_application_events == 0
        && report.cells_drained
        && report.pending_dispatches == 0
        && report.log_quiesced
        && report.local_durability_closed
        && !report.drain_timed_out
        && !report.deadline_elapsed;
    tracing::info!(
        complete,
        log_quiesced = report.log_quiesced,
        local_durability_closed = report.local_durability_closed,
        clean_reload_prepared = report.clean_reload_prepared,
        pending_application_events = report.pending_application_events,
        pending_dispatches = report.pending_dispatches,
        deadline_elapsed = report.deadline_elapsed,
        "Cellar shutdown proof"
    );
    if let Some(raft) = report.raft {
        raft.result.map_err(Error::sdk)?;
        if raft.startup_incomplete {
            return Err(Error::Invalid("Cellar Raft startup was incomplete"));
        }
    }
    if !complete {
        return Err(Error::Invalid("Cellar shutdown proof was incomplete"));
    }
    // The clean reload certificate is optional: normal recovery remains valid
    // after a complete drain, and Handoff deliberately does not prepare one.
    Ok(())
}

pub(crate) fn bucket(config: &Config, app: &str) -> Result<Bucket> {
    let selection =
        crate::storage_root::StorageRoot::selection(&config.storage).map_err(Error::sdk)?;
    let prefix = format!("{}/.crab/cellar", selection.repo_prefix);
    let region = config
        .storage
        .region
        .clone()
        .or_else(|| std::env::var("AWS_REGION").ok())
        .or_else(|| std::env::var("AWS_DEFAULT_REGION").ok())
        .unwrap_or_else(|| "us-east-1".into());
    match selection.target {
        crab_storage::StaticEnvStoreTarget::Bucket { provider, bucket } => {
            let scheme = match provider {
                crab_storage::StorageProviderKind::S3 => "s3",
                crab_storage::StorageProviderKind::Gcs => "gs",
                _ => return Err(Error::Invalid("unsupported Cellar bucket provider")),
            };
            let endpoint = (scheme == "s3")
                .then(crab_storage::s3_endpoint_from_env)
                .flatten();
            if scheme == "s3"
                && crab_storage::s3_virtual_hosted_style_from_env()
                    .is_some_and(|requested| requested == endpoint.is_some())
            {
                return Err(Error::Invalid(
                    "Cellar requires path-style S3 with a custom endpoint and virtual-hosted S3 otherwise",
                ));
            }
            let spec = format!("{scheme}://{bucket}/{prefix}");
            let mut storage = Bucket::open(&spec, endpoint.as_deref(), &region, None, Some(app))
                .map_err(Error::sdk)?;
            if let Some(endpoint) = endpoint {
                let app = app.to_owned();
                super::probe::isolate(&mut storage, move || {
                    Bucket::open(&spec, Some(&endpoint), &region, None, Some(&app))
                        .map(|bucket| bucket.cas_store)
                        .map_err(|source| cellule_object_store::Error::Generic {
                            store: "Cellar S3 probe",
                            source: source.into(),
                        })
                });
            }
            Ok(storage)
        }
        crab_storage::StaticEnvStoreTarget::AzureAccountContainer { account, container } => {
            // Crab URLs own the account. Cellar takes it separately; preserve
            // that boundary without changing process-wide credential variables.
            let variables = std::env::vars()
                .filter(|(name, _)| {
                    name.starts_with("AZURE_")
                        && !matches!(
                            name.as_str(),
                            "AZURE_STORAGE_ACCOUNT_NAME" | "AZURE_ACCOUNT_NAME"
                        )
                })
                .chain(std::iter::once((
                    "AZURE_STORAGE_ACCOUNT_NAME".into(),
                    account,
                )));
            Bucket::open_with_sources(
                &format!("az://{container}/{prefix}"),
                None,
                &region,
                None,
                Some(app),
                cellule::bucket::CloudSources {
                    gcs: Default::default(),
                    azure: cellule::bucket::AzureEnv::from_pairs(variables),
                },
            )
            .map_err(Error::sdk)
        }
    }
}

/// Runs Cellar's core on its own thread. The process keeps it, so it outlives every node.
///
/// The core renews this node's lease. Git and file work can occupy every worker of the
/// server, and a node that misses its renewals has to fence itself.
fn core_executor() -> Result<tokio::runtime::Handle> {
    static CORE: LazyLock<std::io::Result<tokio::runtime::Runtime>> = LazyLock::new(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("cellar-core")
            .enable_all()
            .build()
    });
    let core = CORE.as_ref().map_err(Error::sdk)?;
    Ok(core.handle().clone())
}

fn fleet_buckets(config: &Config) -> Result<(Bucket, Bucket)> {
    // A clone shares the HTTP pool. Heartbeats must not queue behind ordinary
    // ownership and replica work while their proven lease authority expires.
    Ok((
        bucket(config, "crab-server")?,
        bucket(config, "crab-server-lease")?,
    ))
}

pub(crate) async fn start(
    config: &Config,
    public_address: SocketAddr,
    internal_listener: TcpListener,
    node_name: String,
    peer_http: reqwest::Client,
    stream_http: reqwest::Client,
    budget: crate::server::capacity::CellRuntimeBudget,
) -> Result<RunningCells> {
    let buckets = fleet_buckets(config)?;
    start_with_buckets(
        config,
        public_address,
        internal_listener,
        node_name,
        peer_http,
        stream_http,
        budget,
        buckets,
        None,
        #[cfg(test)]
        None,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "native node composition receives independently owned runtime services and application"
)]
pub(crate) async fn start_with_buckets(
    config: &Config,
    public_address: SocketAddr,
    internal_listener: TcpListener,
    node_name: String,
    peer_http: reqwest::Client,
    stream_http: reqwest::Client,
    budget: crate::server::capacity::CellRuntimeBudget,
    buckets: (Bucket, Bucket),
    application: Option<Arc<dyn cellule::sdk::Application>>,
    #[cfg(test)] test_truncate_pages: Option<u32>,
) -> Result<RunningCells> {
    let (bucket, lease_bucket) = buckets;
    let quorum = config.cells.durability == CellDurabilityMode::Quorum;
    let raft_store = if quorum {
        Some((super::quorum::Manifest::load(config).await?, bucket.clone()))
    } else {
        None
    };
    let fleet = Arc::new(cellule::fleet::management::FleetClient::new(
        bucket.clone(),
        false,
    ));
    let bootstrap = cellule::sdk::ExecutionDomain::new(tokio::runtime::Handle::current());
    let key = bootstrap
        .run(async {
            // Validate the root before creating peer keys or claiming a lease.
            if let Some((manifest, _)) = &raft_store {
                manifest.verify_root(&bucket, false).await?;
            } else {
                super::quorum::check_ordinary(&bucket).await?;
            }
            PeerAuth::load_or_create(&bucket).await.map_err(Error::sdk)
        })
        .await;
    bootstrap.shutdown().await;
    let key = key.map_err(Error::sdk)??;
    let peer_auth = Arc::new(PeerAuth::new(key, &node_name).map_err(Error::sdk)?);
    let signer = Arc::new(PeerProbeSigner::generate());
    let advertise =
        &config.cells.peer_advertise[url::Position::BeforeHost..url::Position::AfterPort];
    let owner = application::OwnerNode {
        name: node_name.clone(),
        advertise: advertise.to_owned(),
        generation: signer.public_key_hex(),
    };
    let max_resident = budget.max_active_cells;
    let actor = ActorOptions {
        core: ActorPolicy {
            max_resident,
            max_cached_routes: max_resident.saturating_mul(4),
            max_activations: max_resident.min(16),
            max_evictions: max_resident.min(4),
            max_releases: max_resident.min(8),
            max_outbound_websockets: 1,
            ownership_on_evict: OwnershipOnEvict::Release,
            require_node_lease: true,
            peer_protocol: cellule::peer_auth::PROTOCOL_VERSION,
            operation_deadline_ms: Some(30_000),
            owner_log_recovery_backoff_ms: 1_000,
            owner_log_recovery_attempts: 10,
            alarm_resident_ms: 1_000,
            // Timer eviction repeatedly restores and snapshots cold repositories.
            // Retain them until resource pressure requires shedding instead.
            idle_evict_ms: None,
            pressure: budget.pressure(),
        },
        lease_ttl_ms: SERVING_LEASE.as_millis() as u64,
        placement_weight: 1,
        generation: owner.generation.clone(),
        resume_generation: None,
    };
    // The SDK worker includes the namespace fetch while a cold replica restores.
    // Keep its recovery budget; CellClient separately bounds ordinary calls.
    let mut node_config = NodeConfig::new(
        ActorIdentity {
            node: node_name,
            region: config
                .cells
                .failure_zone
                .clone()
                .unwrap_or_else(|| "local".into()),
            advertise: advertise.to_owned(),
        },
        actor,
        config.cells.data_dir.join("cellar"),
    );
    // A push can still hold a Cell slot for durability as the next owner
    // lookup arrives. A smaller worker pool rejects admitted calls with
    // an ambiguous 503 before they reach the Cell.
    node_config.runtime.max_stateless_requests = Some(INGRESS_CAPACITY);
    node_config.runtime.max_cell_requests = INGRESS_CAPACITY;
    // Large Cells publish handoff snapshots before releasing ownership. Keep
    // the SDK's no-progress bound, with time inside the 110-second server drain.
    node_config.shutdown.total_ms = 90_000;
    let replica_storage = ReplicaStorage::new(
        bucket.store.clone(),
        ReplicaStorageOptions {
            prefix: bucket.prefix.clone(),
            // LTX sends parts serially. Larger bounded parts keep restored
            // snapshots from spending the proof budget on request round trips.
            part_size: 32 * 1024 * 1024,
            timestamp_metadata_key: if bucket.scheme() == "az" {
                cellule::sdk::ReplicaTimestampMetadataKey::Underscore
            } else {
                cellule::sdk::ReplicaTimestampMetadataKey::Litestream
            },
        },
    )
    .map_err(Error::sdk)?;
    let log_transport = Arc::new(SignedPeerTransport::from_clients(
        peer_http.clone(),
        stream_http,
        peer_auth.clone(),
    ));
    let truncate_pages = 4_096;
    #[cfg(test)]
    let truncate_pages = test_truncate_pages.unwrap_or(truncate_pages);
    let mut services = ExternalNodeServices {
        wall_clock: None,
        http_client: None,
        host_executor: tokio::runtime::Handle::current(),
        core_executor: core_executor()?,
        public_address,
        ingress_capacity: INGRESS_CAPACITY,
        internal_listener,
        peer_http,
        peer_auth,
        probe_signer: signer,
        fleet: Some(NodeFleet {
            lease_bucket,
            bucket,
            replica_storage,
            // A restored database's first write captures its complete image.
            // Let proof use the request budget instead of retiring a healthy
            // Cell after the SDK's shorter default while Crab still awaits it.
            replication: ReplicationOptions {
                durability_timeout: super::client::REQUEST_BUDGET,
                // The pinned SDK's prefetcher can dereference an unregistered
                // VFS during shutdown. Keep on-demand paging until its
                // background hydration lifetime is fixed and qualified.
                hydrate_bytes_per_second: 0,
                // Cellar schedules passive checkpoints after 512 pages. Leave
                // room for a busy reader to release the WAL before a forced
                // truncation stalls writers for a full database snapshot.
                truncate_pages,
                ..Default::default()
            },
            log_transport,
            // Followers then flush appends that arrive together at once. The default
            // sends each follower one append at a time, so every push of a busy
            // repository would wait for the flushes of all pushes before it.
            log: LogOptions {
                window: Some(LogWindowOptions {
                    max_appends: 8,
                    max_bytes: 8 * 1024 * 1024,
                }),
                ordered_streams: true,
                ..Default::default()
            },
            fleet_durability: config.cells.durability == CellDurabilityMode::Fleet,
        }),
        containers: None,
        metrics: None,
    };
    let local = application::LocalOwner::new(owner.clone());
    let (sql_sender, sql_work) = tokio::sync::mpsc::channel(128);
    let (sender, source_work) = tokio::sync::mpsc::channel(32);
    let publications = Arc::new(super::loaded::Publications::new(max_resident));
    let agent_host = match &config.cells.agent_executor {
        Some(options) => Some(Arc::new(
            super::enrollment::AgentHost::load(options, &config.agent_profiles).await?,
        )),
        None => None,
    };
    let executor = match &config.cells.actions_executor {
        Some(options) => Some(Arc::new(
            super::enrollment::Enrollment::load(options).await?,
        )),
        None => None,
    };
    let mut graph = graph();
    let mut application = match application {
        Some(application) => application,
        None => application::register(
            Some(Arc::new(application::RepositoryHost {
                local: local.clone(),
                sql_work: sql_sender,
                source_work: sender,
                agent_host: agent_host.clone(),
                executor: executor.clone(),
                publications: publications.clone(),
            })),
            xet_index::INDEX_BYTES,
            quorum,
        )?,
    };
    if let Some(host) = &agent_host {
        application = host.install(&mut services, &mut graph, application).await?;
    }
    if let Some(enrollment) = &executor {
        application = enrollment
            .install(
                &mut services,
                &mut graph,
                application,
                config.cells.local_action_slots() != 0,
            )
            .await?;
    }
    let raft = raft_store.map(|store| (store, application.clone()));
    let applications = CompiledApplications::default()
        .register(application::SCRIPT, application::VERSION, move || {
            Ok(application.clone())
        })
        .map_err(Error::sdk)?;
    let (node, ingress) = Node::start_external(node_config, services, graph, applications)
        .await
        .map_err(Error::sdk)?;
    let quorum = if let Some(((manifest, store), app)) = raft {
        match Box::pin(super::quorum::start(config, manifest, &node, app, store)).await {
            Ok(service) => Some(service),
            Err(error) => {
                let stopped = node
                    .shutdown(cellule::sdk::ShutdownMode::Preserve)
                    .await
                    .map_err(Error::sdk)
                    .and_then(finish_shutdown);
                if let Err(failure) = stopped {
                    tracing::error!(%failure, "Cell shutdown after failed Raft startup");
                }
                return Err(error);
            }
        }
    } else {
        None
    };
    Ok(RunningCells {
        agent_host,
        executor,
        sql_work,
        source_work,
        fleet,
        node,
        client: Arc::new(CellClient::new(
            ingress,
            local,
            publications,
            config.cells.durability,
            quorum,
        )),
        owner,
    })
}

// The deployment and test applications that wrap its factories must expose the same cells.
pub(super) const CELL_BINDINGS: &[(&str, &str)] = &[
    (repository::NAMESPACE, repository::CLASS),
    (actions::NAMESPACE, actions::CLASS),
    (agents::NAMESPACE, agents::CLASS),
    (directory::NAMESPACE, directory::CLASS),
    (organization::NAMESPACE, organization::CLASS),
    (tenant::NAMESPACE, tenant::CLASS),
    (super::billing::NAMESPACE, super::billing::CLASS),
    (catalog::NAMESPACE, catalog::CLASS),
    (xet_index::NAMESPACE, xet_index::CLASS),
    (
        package_registry_catalog::NAMESPACE,
        package_registry_catalog::CLASS,
    ),
    (package_registry::NAMESPACE, package_registry::CLASS),
];

pub(super) fn graph() -> DeploymentGraph {
    DeploymentGraph::single(LoadedDeployment {
        event_streams: Vec::new(),
        native: None,
        script_name: application::SCRIPT.into(),
        version: application::VERSION.into(),
        prefix: format!("{}/{}", application::SCRIPT, application::VERSION),
        options: WorkerConfigOptions {
            stream_bindings: Vec::new(),
            src: String::new(),
            script_name: application::SCRIPT.into(),
            do_classes: CELL_BINDINGS
                .iter()
                .map(|&(_, class)| class.to_owned())
                .collect(),
            bindings: CELL_BINDINGS
                .iter()
                .map(|&(namespace, class)| (namespace.to_owned(), class.to_owned()))
                .collect(),
            sql_bindings: Vec::new(),
            kv_bindings: Vec::new(),
            blob_bindings: Vec::new(),
            queue_bindings: Vec::new(),
            queue_consumers: Vec::new(),
            workflow_bindings: Vec::new(),
            vars: Vec::new(),
            node: String::new(),
            modules: Vec::new(),
            compat: Compat::default(),
        },
        asset_binding: None,
        loader_bindings: Vec::new(),
        assets: None,
        services: Vec::new(),
        crons: Vec::new(),
        cron_revision: None,
        containers: Vec::new(),
        fence_image: None,
        container_images: Vec::new(),
    })
}

#[cfg(test)]
pub(crate) async fn test_node(
    directory: &std::path::Path,
    public_address: SocketAddr,
) -> RunningCells {
    start_test_node(directory, public_address, None, None, None, None, None).await
}

#[cfg(test)]
pub(crate) async fn test_node_with_application(
    directory: &std::path::Path,
    public_address: SocketAddr,
    application: Arc<dyn cellule::sdk::Application>,
) -> RunningCells {
    start_test_node(
        directory,
        public_address,
        Some(application),
        None,
        None,
        None,
        None,
    )
    .await
}

#[cfg(test)]
pub(super) async fn start_test_node(
    directory: &std::path::Path,
    public_address: SocketAddr,
    application: Option<Arc<dyn cellule::sdk::Application>>,
    actions_executor: Option<crate::ActionsExecutorConfig>,
    agent: Option<(crate::AgentExecutorConfig, crate::AgentProfile)>,
    max_active_cells: Option<usize>,
    truncate_pages: Option<u32>,
) -> RunningCells {
    let internal = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = internal.local_addr().unwrap();
    let config = Config {
        listen: public_address,
        management_listen: address,
        storage: crate::StorageConfig {
            #[cfg(feature = "provider-cdn")]
            cdn: Default::default(),
            url: "s3://test/repositories".into(),
            lfs_transfer_origin: None,
            region: None,
        },
        cells: crate::CellsConfig {
            actions_executor,
            agent_executor: agent.as_ref().map(|(c, _)| c.clone()),
            data_dir: directory.join("node"),
            local_disk_limit_bytes: 32 * 1024 * 1024 * 1024,
            peer_advertise: url::Url::parse(&format!("https://{address}")).unwrap(),
            failure_zone: None,
            peer_tls_server_name: None,
            peer_certificate: directory.join("peer.crt"),
            peer_private_key: directory.join("peer.key"),
            peer_ca: directory.join("ca.crt"),
            quorum: None,
            durability: CellDurabilityMode::Bucket,
        },
        import: Default::default(),
        auth: None,
        downloads: None,
        pipelines: Default::default(),
        notification_email: None,
        agent_profiles: agent.into_iter().map(|(_, p)| p).collect(),
        outbound_webhooks: vec![],
        s3_gateway: None,
        s3: None,
        huggingface: None,
        dataset_workers: None,
        billing: None,
    };
    let bucket = Bucket::open_dev(&directory.join("objects.sqlite")).unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut budget = crate::server::capacity::CellCapacityReport::for_cells(
        crate::resources::local_resources(directory, config.cells.local_disk_limit_bytes).unwrap(),
        &config.cells,
    )
    .unwrap()
    .admission;
    if let Some(limit) = max_active_cells {
        budget.max_active_cells = limit;
    }
    start_with_buckets(
        &config,
        public_address,
        internal,
        "crab-test".into(),
        http.clone(),
        http,
        budget,
        // Local SQLite fixtures have no HTTP pool or provider queue to isolate.
        (bucket.clone(), bucket),
        application,
        truncate_pages,
    )
    .await
    .unwrap()
}

#[cfg(test)]
pub(crate) struct TestRuntime {
    pub agent_host: Option<Arc<super::enrollment::AgentHost>>,
    // Only a local engine leaves host resources to check after shutdown.
    #[cfg(target_os = "linux")]
    engine: bool,
    pub executor: Option<Arc<super::enrollment::Enrollment>>,
    pub client: Arc<CellClient>,
    node: tokio::sync::Mutex<Option<Node>>,
    directory: Option<tempfile::TempDir>,
    closed: std::sync::atomic::AtomicBool,
}

#[cfg(test)]
impl TestRuntime {
    pub(crate) async fn start(public_address: SocketAddr) -> Arc<Self> {
        Self::start_with_source_work(public_address, None, None)
            .await
            .0
    }

    /// Starts a node that has to unload Cells to load others.
    pub(crate) async fn start_full(max_active_cells: usize) -> Arc<Self> {
        let address = "127.0.0.1:8788".parse().unwrap();
        Self::start_limited(address, None, None, Some(max_active_cells))
            .await
            .0
    }

    pub(crate) async fn start_with_source_work(
        public_address: SocketAddr,
        executor: Option<crate::ActionsExecutorConfig>,
        agent: Option<(crate::AgentExecutorConfig, crate::AgentProfile)>,
    ) -> (
        Arc<Self>,
        tokio::sync::mpsc::Receiver<crate::cells::repository::actions::push::Work>,
        tokio::sync::mpsc::Receiver<repository::iceberg_wakes::Wake>,
    ) {
        Self::start_limited(public_address, executor, agent, None).await
    }

    async fn start_limited(
        public_address: SocketAddr,
        executor: Option<crate::ActionsExecutorConfig>,
        agent: Option<(crate::AgentExecutorConfig, crate::AgentProfile)>,
        max_active_cells: Option<usize>,
    ) -> (
        Arc<Self>,
        tokio::sync::mpsc::Receiver<crate::cells::repository::actions::push::Work>,
        tokio::sync::mpsc::Receiver<repository::iceberg_wakes::Wake>,
    ) {
        let directory = tempfile::TempDir::new().unwrap();
        #[cfg(target_os = "linux")]
        let engine = agent.is_some()
            || executor
                .as_ref()
                .is_some_and(|executor| executor.placement == crate::ActionsPlacement::Local);
        let started = start_test_node(
            directory.path(),
            public_address,
            None,
            executor,
            agent,
            max_active_cells,
            None,
        )
        .await;
        (
            Arc::new(Self {
                #[cfg(target_os = "linux")]
                engine,
                executor: started.executor,
                agent_host: started.agent_host,
                client: started.client,
                node: tokio::sync::Mutex::new(Some(started.node)),
                directory: Some(directory),
                closed: std::sync::atomic::AtomicBool::new(false),
            }),
            started.source_work,
            started.sql_work,
        )
    }

    pub(crate) async fn shutdown(&self) -> crate::Result<()> {
        let Some(node) = self.node.lock().await.take() else {
            return Ok(());
        };
        #[cfg(target_os = "linux")]
        let host = self.engine.then(|| node.info().clone());
        if let Some(host) = &self.agent_host {
            host.closing.cancel();
        }
        if let Some(executor) = &self.executor {
            executor.closing.cancel();
        }
        let outcome = node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .map_err(Error::sdk)?;
        finish_shutdown(outcome)?;
        // Only this disposable host has no restart. Keep its recovery
        // directory until the SDK drain and container checks both succeed.
        #[cfg(target_os = "linux")]
        if let Some(info) = host {
            crate::tests::actions::finish_host(info).await;
        }
        self.closed
            .store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }
}

#[cfg(test)]
impl Drop for TestRuntime {
    fn drop(&mut self) {
        if !self.closed.load(std::sync::atomic::Ordering::Acquire)
            && let Some(directory) = self.directory.take()
        {
            // Forced closure cannot prove that begun blocking work has joined.
            // Retain its directory rather than remove live recovery evidence.
            let _retained = directory.keep();
        }
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::finish_shutdown;
    use cellule::sdk::{NodeOutcome, ShutdownMode, ShutdownReport};

    fn completed() -> ShutdownReport {
        ShutdownReport {
            raft: None,
            mode: ShutdownMode::Preserve,
            ingress_drained: true,
            application_work_drained: true,
            pending_application_events: 0,
            cells_drained: true,
            pending_dispatches: 0,
            log_quiesced: true,
            local_durability_closed: true,
            clean_reload_prepared: false,
            drain_timed_out: false,
            deadline_elapsed: false,
            node_lease_expires_ms: None,
        }
    }

    #[test]
    fn incomplete_shutdown_phases_never_report_success() {
        for phase in 0..9 {
            let mut report = completed();
            match phase {
                0 => report.ingress_drained = false,
                1 => report.application_work_drained = false,
                2 => report.pending_application_events = 1,
                3 => report.cells_drained = false,
                4 => report.pending_dispatches = 1,
                5 => report.log_quiesced = false,
                6 => report.local_durability_closed = false,
                7 => report.drain_timed_out = true,
                _ => report.deadline_elapsed = true,
            }
            assert!(
                finish_shutdown(NodeOutcome::Stopped(report)).is_err(),
                "phase {phase}"
            );
        }
    }

    #[test]
    fn complete_preserve_and_handoff_do_not_require_a_reload_certificate() {
        for mode in [ShutdownMode::Preserve, ShutdownMode::Handoff] {
            let report = ShutdownReport {
                mode,
                ..completed()
            };
            finish_shutdown(NodeOutcome::Stopped(report)).unwrap();
        }
    }
}

// Capture SDK services behind one metrics callback so handler thread-safety
// checks do not traverse the execution domain and its recursive worker graph.
pub(crate) fn metrics(services: &cellule::sdk::HostServices) -> String {
    use std::sync::atomic::Ordering;
    let mut body = String::new();
    let work = services.application_work();
    let resources = services.sample_metrics();
    body.push_str(&services.event_metrics().prometheus());
    body.push_str(&format!("# TYPE crab_cellar_pending_events gauge\ncrab_cellar_pending_events {}\n# TYPE crab_cellar_retired_events_total counter\ncrab_cellar_retired_events_total {}\n# TYPE crab_cellar_rss_bytes gauge\ncrab_cellar_rss_bytes {}\n# TYPE crab_cellar_open_file_descriptors gauge\ncrab_cellar_open_file_descriptors {}\n", work.pending_events, work.retired_events, resources.rss_bytes, resources.open_fds));
    if let Some(load) = services.node_load() {
        for (name, kind, value) in [
            (
                "owned_cells",
                "gauge",
                load.owned_cells.load(Ordering::Acquire).to_string(),
            ),
            (
                "resident_cells",
                "gauge",
                load.resident_cells.load(Ordering::Acquire).to_string(),
            ),
            (
                "restoring_cells",
                "gauge",
                load.restoring.load(Ordering::Acquire).to_string(),
            ),
            (
                "ownership_confirmed",
                "gauge",
                u8::from(load.ownership_confirmed.load(Ordering::Acquire)).to_string(),
            ),
            (
                "memory_pressured",
                "gauge",
                u8::from(load.pressured.load(Ordering::Acquire)).to_string(),
            ),
            (
                "native_draining",
                "gauge",
                u8::from(load.draining.load(Ordering::Acquire)).to_string(),
            ),
            (
                "shed_cells_total",
                "counter",
                load.shed_cells.load(Ordering::Acquire).to_string(),
            ),
        ] {
            body.push_str(&format!(
                "# TYPE crab_cellar_{name} {kind}\ncrab_cellar_{name} {value}\n"
            ));
        }
    }
    body
}

// Fixtures retain native drain without exposing the SDK node graph to every
// handler thread-safety proof. The runtime remains the shutdown owner.
#[cfg(test)]
pub(crate) trait TestShutdown: Send + Sync {
    fn shutdown<'life0, 'async_trait>(
        &'life0 self,
    ) -> Pin<Box<dyn Future<Output = crate::Result<()>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait;
}

#[cfg(test)]
#[async_trait::async_trait]
impl TestShutdown for TestRuntime {
    async fn shutdown(&self) -> crate::Result<()> {
        TestRuntime::shutdown(self).await
    }
}

#[cfg(test)]
mod lease_tests {
    use std::time::Duration;

    use cellule::{fleet::management::FleetClient, sdk::ExecutionDomain};

    use super::*;

    #[test]
    fn occupied_workers_do_not_stop_lease_renewal() {
        let runtime = || {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap()
        };
        let (server, observer) = (runtime(), runtime());
        let directory = tempfile::tempdir().unwrap();
        let address = "127.0.0.1:1".parse().unwrap();
        let node = server.block_on(test_node(directory.path(), address)).node;

        let bucket = Bucket::open_dev(&directory.path().join("objects.sqlite")).unwrap();
        let fleet = FleetClient::new(bucket, false);
        let domain = ExecutionDomain::new(observer.handle().clone());
        let expiry = async || {
            let node = domain.run(fleet.node("crab-test")).await;
            node.unwrap().unwrap().lease_expires_at
        };

        let (release, occupied) = std::sync::mpsc::channel::<()>();
        let work = server.spawn(async move { occupied.recv() });
        let renewed = observer.block_on(async {
            // A renewal that began before the worker was occupied has landed by now.
            tokio::time::sleep(Duration::from_millis(500)).await;
            let before = expiry().await;
            let renewal = async {
                while expiry().await == before {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            };
            tokio::time::timeout(SERVING_LEASE * 2 / 3, renewal).await
        });

        drop(release);
        server.block_on(async {
            let _ = work.await.unwrap();
            let _ = node.shutdown(cellule::sdk::ShutdownMode::Preserve).await;
        });
        observer.block_on(domain.shutdown());
        assert!(renewed.is_ok(), "a blocked worker stopped lease renewal");
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;

    #[test]
    fn the_reported_runtime_version_is_the_workspace_pin() {
        let manifest = include_str!("../../../Cargo.toml");
        let (_, revision) = crate::CELLAR_VERSION.split_once('+').unwrap();
        let pin = format!(r#"crabbuild/cellar", rev = "{revision}"#);
        let pins = manifest.matches(&pin).count();
        assert_eq!(pins, 2, "one for the SDK and one for its container adapter");
    }

    #[tokio::test]
    async fn heartbeat_transport_is_independent_for_the_same_storage_root() {
        let config: Config = toml::from_str(
            r#"
listen = "127.0.0.1:8788"
management_listen = "127.0.0.1:8789"
[storage]
url = "s3://transport-test/repositories"
region = "us-east-1"
[cells]
data_dir = "unused"
local_disk_limit_bytes = 34359738368
peer_advertise = "https://127.0.0.1:8789"
peer_certificate = "unused.crt"
peer_private_key = "unused.key"
peer_ca = "unused-ca.crt"
"#,
        )
        .unwrap();
        let (ordinary, lease) = fleet_buckets(&config).unwrap();
        assert!(
            ordinary.name == lease.name
                && ordinary.prefix == lease.prefix
                && ordinary.backend() == lease.backend()
                && !Arc::ptr_eq(&ordinary.store, &lease.store)
                && !Arc::ptr_eq(&ordinary.cas_store, &lease.cas_store)
        );
    }
}
