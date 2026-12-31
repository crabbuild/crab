#![cfg(unix)]

use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

mod automation;
mod catalog_routes;
mod credential_recovery;
mod datasets;
mod deploy_audit;
mod fence_requests;
mod file_recovery;
mod flow_audit;
mod git_publication;
mod huggingface;
mod iceberg;
pub(crate) mod lance_fleet;
mod package_registry;
mod pending_credentials;
mod process;
mod protected_pull;
mod push_log;
mod release_recovery;
mod repository_grants;
mod scim;
mod scim_deletion;

use crate::cells::{application::MutationIdentity, repository::*};
use cellule::{
    bucket::Bucket,
    sdk::{NodeOutcome, ShutdownMode},
};

/// How a host differs from a new node of ordinary size.
#[derive(Clone, Copy, Default)]
struct HostOptions {
    // A subprocess cannot borrow the parent harness. It opens the same
    // fixture catalog and identity provider over the shared storage endpoint.
    external_fixture: bool,
    /// Cells that it keeps open at a time. Without a number, its memory decides.
    open_cells: Option<usize>,
    /// Where peers reached this node before it ended.
    address: Option<SocketAddr>,
    /// How long it relies on a proof of ownership.
    limits: super::http::owner::Limits,
    /// Whether it lets administrators add webhooks.
    webhooks: bool,
}

/// A harness whose accounts a host shares. With a number, the host is a worker with that
/// much memory, and serves the repositories of the harness, too.
type Shared<'a> = (&'a crate::tests::http::Harness, Option<u64>);

pub(crate) struct Host {
    /// Where peers reach this node.
    address: SocketAddr,
    cells: crate::cells::runtime::RunningCells,
    transport: crate::peer::PeerTransport,
    stop: CancellationToken,
    work: tokio_util::task::TaskTracker,
    management: tokio::task::JoinHandle<std::io::Result<()>>,
    public: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    _reserved_public: Option<tokio::net::TcpListener>,
    pub(crate) origin: String,
    pub(crate) server: Option<Arc<super::Server>>,
    owner_requests: Arc<AtomicUsize>,
    pub(crate) lose_partial: Arc<std::sync::atomic::AtomicBool>,
}

impl Host {
    async fn start(
        directory: &std::path::Path,
        name: &str,
        files: &crate::tests::tls::IdentityFiles,
        buckets: (Bucket, Bucket),
        durability: crate::CellDurabilityMode,
    ) -> Self {
        Self::start_with_catalog(directory, name, files, buckets, durability, None).await
    }

    pub(crate) async fn start_with_catalog(
        directory: &std::path::Path,
        name: &str,
        files: &crate::tests::tls::IdentityFiles,
        buckets: (Bucket, Bucket),
        durability: crate::CellDurabilityMode,
        root: Option<crate::storage_root::StorageRoot>,
    ) -> Self {
        let catalog = root.map(|root| (root, None));
        let options = HostOptions::default();
        Self::configured(
            directory, name, files, buckets, durability, catalog, options,
        )
        .await
    }

    /// Create `team/{name}`. Other hosts learn of it when they refresh.
    pub(crate) async fn create_repository(&self, name: &str) -> crate::catalog::CatalogRecord {
        let server = self.server.as_ref().unwrap();
        let catalog = server.catalog().unwrap();
        let record = catalog
            .create_repository(
                "team".into(),
                name.into(),
                format!("team/{name}"),
                "main".into(),
                String::new(),
                Vec::new(),
            )
            .await
            .unwrap();
        catalog.initialize_repository(record.id).await.unwrap();
        let (document, _) = catalog.load().await.unwrap();
        server.install_catalog(document).await.unwrap();
        record
    }

    async fn configured(
        directory: &std::path::Path,
        name: &str,
        files: &crate::tests::tls::IdentityFiles,
        buckets: (Bucket, Bucket),
        durability: crate::CellDurabilityMode,
        root: Option<(crate::storage_root::StorageRoot, Option<Shared<'_>>)>,
        options: HostOptions,
    ) -> Self {
        let any = SocketAddr::from(([127, 0, 0, 1], 0));
        let public = tokio::net::TcpListener::bind(any).await.unwrap();
        let management = options.address.unwrap_or(any);
        let management = tokio::net::TcpListener::bind(management).await.unwrap();
        let internal = tokio::net::TcpListener::bind(any).await.unwrap();
        let address = management.local_addr().unwrap();
        let mut cells = files.config(url::Url::parse(&format!("https://{address}")).unwrap());
        cells.peer_tls_server_name = Some("localhost".into());
        cells.data_dir = directory.join(name);
        cells.durability = durability;
        let tls = crate::peer::tls::LoadedPeerTls::load(&cells).unwrap();
        let config = crate::Config {
            listen: public.local_addr().unwrap(),
            management_listen: address,
            storage: crate::StorageConfig {
                #[cfg(feature = "provider-cdn")]
                cdn: Default::default(),
                url: "s3://test/repositories".into(),
                lfs_transfer_origin: None,
                region: None,
            },
            cells,
            import: Default::default(),
            auth: None,
            downloads: None,
            pipelines: Default::default(),
            notification_email: None,
            agent_profiles: vec![],
            outbound_webhooks: vec![],
            s3_gateway: None,
            s3: None,
            huggingface: None,
            dataset_workers: None,
            billing: None,
        };
        let transport = crate::peer::PeerTransport::new(&tls).unwrap();
        let work = tokio_util::task::TaskTracker::new();
        let stop = CancellationToken::new();
        let mut peers =
            crate::peer::incoming(internal.local_addr().unwrap(), work.clone(), stop.clone())
                .unwrap();
        let open = Arc::new(tokio::sync::SetOnce::new());
        let opening = crate::peer::while_opening(peers.clone(), open.clone());
        let stopped = stop.clone();
        let management = tokio::spawn(async move {
            axum::serve(
                tls.listener(management),
                opening.into_make_service_with_connect_info::<crate::peer::tls::PeerTlsIdentity>(),
            )
            .with_graceful_shutdown(stopped.cancelled_owned())
            .await
        });
        let mut budget = crate::server::capacity::CellCapacityReport::from_resources(
            crate::resources::local_resources(directory, config.cells.local_disk_limit_bytes)
                .unwrap(),
            config.cells.local_action_slots(),
        )
        .unwrap()
        .admission;
        budget.max_active_cells = options.open_cells.unwrap_or(budget.max_active_cells);
        let cells = crate::cells::runtime::start_with_buckets(
            &config,
            public.local_addr().unwrap(),
            internal,
            name.into(),
            transport.http.clone(),
            transport.stream_http.clone(),
            budget,
            buckets,
            None,
            None,
        )
        .await
        .unwrap();
        let origin = format!("http://{}", public.local_addr().unwrap());
        let owner_requests = Arc::new(AtomicUsize::new(0));
        let lose_partial = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (server, public, reserved) = if let Some((root, fixture)) = root {
            let auth = if options.external_fixture {
                let issuer = std::env::var("CRAB_TEST_LANCE_ISSUER").unwrap();
                Some(crate::tests::http::Harness::replica_identity(
                    &issuer, &origin, &root,
                ))
            } else {
                fixture.map(|(h, _)| h.replica_auth_at(&origin, &root))
            };
            // A worker with a given memory serves the repositories of its harness. Any
            // other host only has the same accounts.
            let catalog = match fixture {
                Some((h, Some(_))) => h.server.catalog.clone().unwrap(),
                None if options.external_fixture => crate::catalog::CatalogStore::new(root),
                _ => crate::catalog::CatalogStore::with_cells(root, cells.client.clone()),
            };
            let repositories = super::load_repositories(&catalog).await.unwrap();
            let mut server =
                super::Server::for_test(repositories.into(), catalog.root().store.clone(), 4);
            server.auth = auth;
            if let Some((h, Some(memory_bytes))) = fixture {
                server.query_memory(memory_bytes);
                server.agent_profiles = h.server.agent_profiles.clone();
                server.s3 = h.server.s3.clone();
            }
            server.catalog = Some(catalog);
            server.cells = Some(cells.client.clone());
            server.catalog_healthy.store(true, Ordering::Release);
            let mut routing = super::http::owner::Routing::new(
                cells.owner.clone(),
                transport.stream_http.clone(),
            );
            routing.limits = options.limits;
            server.owner_routing = Some(routing);
            if options.webhooks {
                let sender = super::webhooks::Sender::new(&[], Some([1; 32]), true);
                server.webhook_sender = Some(sender.unwrap());
            }
            {
                server.node_healthy.store(true, Ordering::Release);
                server.iceberg.fleet = Some(crate::iceberg::scheduler::Fleet::new(
                    cells.fleet.clone(),
                    cells.owner.clone(),
                    transport.stream_http.clone(),
                ));
            }
            let server = Arc::new(server);
            crate::api::agents::listen(&server);
            {
                let lose = lose_partial.clone();
                peers = peers.merge(
                    crate::iceberg::scheduler::router(server.clone())
                        .merge(crate::api::datasets::scoring_router(server.clone()))
                        .route_layer(axum::middleware::from_fn(
                            move |request, next: axum::middleware::Next| {
                                let lose = lose.clone();
                                async move {
                                    let response = next.run(request).await;
                                    if response.status().is_success()
                                        && lose.swap(false, Ordering::AcqRel)
                                    {
                                        // Lose the reply only after the peer has finished computing.
                                        return axum::response::Response::new(
                                            axum::body::Body::empty(),
                                        );
                                    }
                                    response
                                }
                            },
                        )),
                );
            }
            #[cfg(feature = "git-assembly-qualification")]
            {
                peers = peers.merge(crate::git::dispatch::router(server.clone()));
            }
            let app = super::http::router(server.clone());
            let received = owner_requests.clone();
            let owners = super::http::owner::router(server.clone(), app.clone(), None, None);
            let dispatch = owners.route_layer(axum::middleware::from_fn(
                move |request: axum::extract::Request, next: axum::middleware::Next| {
                    let received = received.clone();
                    async move {
                        // Peers also ask for a proof of ownership without forwarding.
                        if request.headers().contains_key("x-crab-peer-repository") {
                            received.fetch_add(1, Ordering::Relaxed);
                        }
                        next.run(request).await
                    }
                },
            ));
            peers = peers.merge(dispatch);
            let stopped = stop.clone();
            let public = tokio::spawn(async move {
                axum::serve(public, app)
                    .with_graceful_shutdown(stopped.cancelled_owned())
                    .await
            });
            (Some(server), Some(public), None)
        } else {
            (None, None, Some(public))
        };
        open.set(peers).unwrap();
        Self {
            address,
            cells,
            transport,
            stop,
            work,
            management,
            public,
            _reserved_public: reserved,
            origin,
            server,
            owner_requests,
            lose_partial,
        }
    }

    /// End as a crash does: nothing is handed over, and the lease of the node runs out.
    async fn crash(self) {
        self.stop.cancel();
        self.cells.node.cancel().await.unwrap();
        self.management.abort();
        let _ = self.management.await;
    }

    pub(crate) async fn stop(self, mode: ShutdownMode) {
        let outcome = self.cells.node.shutdown(mode).await.unwrap();
        let NodeOutcome::Stopped(report) = outcome else {
            panic!("{} did not drain: {outcome:?}", self.cells.owner.name);
        };
        crate::cells::runtime::finish_shutdown(NodeOutcome::Stopped(report)).unwrap();
        self.stop.cancel();
        self.management.await.unwrap().unwrap();
        if let Some(public) = self.public {
            public.await.unwrap().unwrap();
        }
        self.work.close();
        self.work.wait().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cellar_routes_repository_commands_over_mutual_tls_and_restores_after_owner_stop() {
    let local = tempfile::TempDir::new().unwrap();
    let bucket = Bucket::open_dev(&local.path().join("objects.sqlite")).unwrap();
    qualify_handoff(
        local.path(),
        (bucket.clone(), bucket),
        crate::CellDurabilityMode::Bucket,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated RustFS test bucket and CRAB_HTTP_CELL_TEST_* settings"]
async fn rustfs_cellar_routes_over_mutual_tls_and_recovers_after_handoff() {
    let local = tempfile::TempDir::new().unwrap();
    let buckets = rustfs_buckets();
    qualify_handoff(local.path(), buckets(), crate::CellDurabilityMode::Fleet).await;
}

// Give each load fixture a unique namespace and each node independent
// data and lease clients, matching the server's fleet transport pools.
fn rustfs_buckets() -> impl Fn() -> (Bucket, Bucket) {
    named_buckets(Uuid::now_v7())
}

pub(crate) fn named_buckets(id: Uuid) -> impl Fn() -> (Bucket, Bucket) {
    let bucket = std::env::var("CRAB_HTTP_CELL_TEST_BUCKET").unwrap();
    let endpoint = std::env::var("CRAB_HTTP_CELL_TEST_ENDPOINT").unwrap();
    let prefix = std::env::var("CRAB_HTTP_CELL_TEST_PREFIX").unwrap();
    assert!(!prefix.trim_matches('/').is_empty());
    let specification = format!("s3://{bucket}/{prefix}/cellar-{id}");
    let open = move || {
        Bucket::open(
            &specification,
            Some(&endpoint),
            "us-east-1",
            None,
            Some("crab-server-test"),
        )
        .unwrap()
    };
    move || (open(), open())
}

#[tokio::test(flavor = "multi_thread")]
async fn cellar_fleet_durability_supports_peer_routing_and_handoff() {
    let local = tempfile::TempDir::new().unwrap();
    let bucket = Bucket::open_dev(&local.path().join("objects.sqlite")).unwrap();
    qualify_handoff(
        local.path(),
        (bucket.clone(), bucket),
        crate::CellDurabilityMode::Fleet,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_starting_node_waits_for_the_lease_of_a_stopped_owner() {
    let local = tempfile::TempDir::new().unwrap();
    let bucket = Bucket::open_dev(&local.path().join("objects.sqlite")).unwrap();
    let files = crate::tests::tls::IdentityFiles::generate();
    let start = async |name| {
        let buckets = (bucket.clone(), bucket.clone());
        let durability = crate::CellDurabilityMode::Bucket;
        Host::start(local.path(), name, &files, buckets, durability).await
    };
    let owner = start("stopped-owner").await;
    let node = start("starting-node").await;
    let repository = Uuid::now_v7();
    owner.cells.client.initialize(repository).await.unwrap();
    owner.stop(ShutdownMode::Preserve).await;

    let verify = |patience| {
        let client = node.cells.client.clone();
        async move { client.verify_repositories(vec![repository], patience).await }
    };
    let early = verify(Duration::ZERO).await;
    assert!(matches!(
        early,
        Err(crate::Error::CellVerification {
            source: crate::cells::Error::Unavailable,
            ..
        })
    ));
    verify(crate::cells::runtime::SERVING_LEASE * 3)
        .await
        .unwrap();
    node.stop(ShutdownMode::Preserve).await;
}

async fn qualify_handoff(
    local: &std::path::Path,
    buckets: (Bucket, Bucket),
    durability: crate::CellDurabilityMode,
) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
    let files = crate::tests::tls::IdentityFiles::generate();
    let first = Host::start(local, "crab-peer-one", &files, buckets.clone(), durability).await;
    let second = Host::start(local, "crab-peer-two", &files, buckets.clone(), durability).await;
    let third = if durability == crate::CellDurabilityMode::Fleet {
        Some(Host::start(local, "crab-peer-three", &files, buckets, durability).await)
    } else {
        None
    };
    let repository = Uuid::now_v7();
    let now = crate::cells::unix_now_ms().unwrap();
    let identity = MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: now,
        expires_at_ms: now + 60_000,
    };
    let cell = first.cells.client.repository(repository).unwrap();
    cell.client.initialize(repository).await.unwrap();
    let input = CreateIssueInput {
        metadata: Default::default(),
        submission_id: [1; 16],
        author: RepositoryAuthor {
            issuer: "https://identity.test".into(),
            subject: "alice".into(),
            name: "Alice".into(),
        },
        title: "Remote Cellar issue".into(),
        body: "Published through the mTLS fleet transport".into(),
    };
    use crate::cells::{
        Address,
        directory::{
            CompleteHandles, CreateProfile, CreateProfileInput, GetActor, IdentityKey,
            LookupActors, ProfileOutcome, ResolveHandles,
        },
    };
    first
        .cells
        .client
        .initialize(Address::Directory)
        .await
        .unwrap();
    let profile_input = CreateProfileInput {
        submission_id: Uuid::now_v7(),
        identity: IdentityKey {
            issuer: "https://identity.test".into(),
            subject: "alice".into(),
        },
        handle: "alice".into(),
        name: "Alice".into(),
    };
    let lookup_identity = profile_input.identity.clone();
    // A command ID is scoped to its authority. Reusing it for the repository
    // must neither conflict with nor replay the directory's decision.
    let actor = first
        .cells
        .client
        .command::<CreateProfile>(Address::Directory, identity, profile_input.clone())
        .await
        .unwrap();
    let ProfileOutcome::Saved(profile) = &actor.output else {
        panic!("profile was rejected")
    };
    use crate::cells::organization::{
        self, Bootstrap, BootstrapInput, Caller, ChangeOutcome, GetOrganization,
    };
    let organization_id = Uuid::now_v7();
    let organization = Address::Organization(organization_id);
    first.cells.client.initialize(organization).await.unwrap();
    let organization_input = BootstrapInput {
        actor: profile.id,
        handle: crate::catalog::derive_organization_handle("peer-organization", organization_id),
        name: "Peer organization".into(),
        description: "Independent native authority".into(),
        website: String::new(),
        email: String::new(),
        location: String::new(),
        avatar: None,
    };
    let bootstrapped = first
        .cells
        .client
        .command::<Bootstrap>(organization, identity, organization_input.clone())
        .await
        .unwrap();
    let ChangeOutcome::Applied(organization_record) = &bootstrapped.output else {
        panic!("organization rejected");
    };
    let created = cell
        .client
        .command::<CreateIssue>(&repository, identity, input.clone())
        .await
        .unwrap();
    let CreateIssueOutcome::Created(record) = created.output else {
        panic!("issue was rejected");
    };
    let observer = third.as_ref().unwrap_or(&second);
    let remote = observer.cells.client.repository(repository).unwrap();
    let observed = remote
        .client
        .query::<GetIssue>(&repository, Some(created.receipt), record.number)
        .await
        .unwrap();
    assert_eq!(observed.output.as_ref(), Some(record.as_ref()));
    let actor_read = observer
        .cells
        .client
        .query::<GetActor>(Address::Directory, Some(actor.receipt), profile.id)
        .await
        .unwrap();
    assert_eq!(actor_read.output.as_ref(), Some(profile));
    let organization_read = observer
        .cells
        .client
        .query::<GetOrganization>(
            organization,
            Some(bootstrapped.receipt),
            Caller { actor: profile.id },
        )
        .await
        .unwrap();
    assert_eq!(
        organization_read.output.as_ref().unwrap().organization,
        *organization_record
    );
    first.stop(ShutdownMode::Handoff).await;
    let organization_replay = remote
        .client
        .command::<Bootstrap>(organization, identity, organization_input)
        .await
        .unwrap();
    assert_eq!(organization_replay, bootstrapped);
    let organization_restored = remote
        .client
        .query::<GetOrganization>(
            organization,
            Some(organization_read.receipt),
            Caller { actor: profile.id },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(organization_restored.role, organization::Role::Owner);
    assert_eq!(organization_restored.organization, *organization_record);
    let actor_replay = remote
        .client
        .command::<CreateProfile>(Address::Directory, identity, profile_input)
        .await
        .unwrap();
    assert_eq!(actor_replay, actor);
    let restored_actor = remote
        .client
        .query::<GetActor>(Address::Directory, Some(actor.receipt), profile.id)
        .await
        .unwrap();
    assert_eq!(restored_actor.output.as_ref(), Some(profile));
    let lookup = remote
        .client
        .query::<LookupActors>(
            Address::Directory,
            Some(actor.receipt),
            vec![lookup_identity.clone()],
        )
        .await
        .unwrap();
    assert_eq!(lookup.output, vec![Some(profile.clone().into())]);
    let resolved = remote
        .client
        .query::<ResolveHandles>(
            Address::Directory,
            Some(actor.receipt),
            vec![profile.handle.clone()],
        )
        .await
        .unwrap();
    assert_eq!(resolved.output, vec![Some(lookup_identity.clone())]);
    let completed = remote
        .client
        .query::<CompleteHandles>(Address::Directory, Some(actor.receipt), "al".into())
        .await
        .unwrap();
    assert_eq!(completed.output.items, vec![profile.clone().into()]);
    assert!(!completed.output.truncated);
    use crate::cells::repository::{ListDiscussions, SearchInput, search::people};
    let authored = remote
        .client
        .query::<ListDiscussions>(
            repository,
            Some(created.receipt),
            SearchInput {
                query: Some("author:@me".into()),
                people: vec![people::Binding {
                    name: "@me".into(),
                    identity: Some(
                        people::identity(&lookup_identity.issuer, &lookup_identity.subject)
                            .unwrap(),
                    ),
                    account: None,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(authored.output.matching, 1);
    assert!(authored.output.authored_by_me);

    let replayed = remote
        .client
        .command::<CreateIssue>(&repository, identity, input)
        .await
        .unwrap();
    assert_eq!(replayed.receipt, created.receipt);

    let restored = remote
        .client
        .query::<GetIssue>(&repository, Some(created.receipt), record.number)
        .await
        .unwrap();
    assert_eq!(restored.output.as_ref(), Some(record.as_ref()));
    second.stop(ShutdownMode::Preserve).await;
    if let Some(third) = third {
        third.stop(ShutdownMode::Preserve).await;
    }
}

pub(crate) async fn query_cluster(
    peer_memory: &[u64],
    run: impl AsyncFnOnce(crate::tests::http::Harness, &mut Vec<Host>),
) {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    query_cluster_on(peer_memory, store, false, run).await;
}

pub(crate) async fn query_cluster_on(
    peer_memory: &[u64],
    store: crab_storage::Store,
    rustfs: bool,
    run: impl AsyncFnOnce(crate::tests::http::Harness, &mut Vec<Host>),
) {
    http_cluster(
        peer_memory,
        store,
        rustfs,
        None,
        async move |h, hosts, _| run(h, hosts).await,
    )
    .await
}

pub(crate) async fn http_cluster(
    peer_memory: &[u64],
    store: crab_storage::Store,
    rustfs: bool,
    agent: Option<crate::AgentProfile>,
    run: impl AsyncFnOnce(crate::tests::http::Harness, &mut Vec<Host>, &mut Option<Host>),
) {
    let local = tempfile::tempdir().unwrap();
    let buckets: Box<dyn Fn() -> (Bucket, Bucket) + Send + Sync> = if rustfs {
        Box::new(rustfs_buckets())
    } else {
        let bucket = Bucket::open_dev(&local.path().join("objects.sqlite")).unwrap();
        Box::new(move || (bucket.clone(), bucket.clone()))
    };
    let files = crate::tests::tls::IdentityFiles::generate();
    let mode = if rustfs {
        crate::CellDurabilityMode::Fleet
    } else {
        crate::CellDurabilityMode::Bucket
    };
    let mut first = Host::start(local.path(), "query-owner", &files, buckets(), mode).await;
    let fleet = crate::iceberg::scheduler::Fleet::new(
        first.cells.fleet.clone(),
        first.cells.owner.clone(),
        first.transport.stream_http.clone(),
    );
    let mut harness = crate::tests::http::Harness::with_query_fleet(
        first.cells.client.clone(),
        fleet,
        store,
        agent,
    )
    .await;
    // The coordinator borrows the owner's Cell client. Give it the matching
    // alarm receiver too so load tests can run the real queue dispatcher.
    harness.sql_work = Some(std::mem::replace(
        &mut first.cells.sql_work,
        tokio::sync::mpsc::channel(1).1,
    ));
    let mut hosts = Vec::new();
    for (i, &memory) in peer_memory.iter().enumerate() {
        hosts.push(
            Host::configured(
                local.path(),
                &format!("query-worker-{i}"),
                &files,
                buckets(),
                mode,
                Some((
                    harness.server.catalog.as_ref().unwrap().root().clone(),
                    Some((&harness, Some(memory))),
                )),
                HostOptions::default(),
            )
            .await,
        );
    }
    // An HTTP assertion can unwind with a background scan still running.
    // Drain tracked work before its Cellar owner so a teardown cancellation
    // cannot obscure the original request failure.
    use futures_util::FutureExt;
    let server = harness.server.clone();
    let mut owner = Some(first);
    let result = std::panic::AssertUnwindSafe(run(harness, &mut hosts, &mut owner))
        .catch_unwind()
        .await;
    server.cancellation.cancel();
    server.receives.close();
    server.receives.wait().await;
    for peer in hosts {
        if let Some(server) = &peer.server {
            server.cancellation.cancel();
            server.receives.close();
            server.receives.wait().await;
        }
        peer.stop(ShutdownMode::Preserve).await;
    }
    if let Some(first) = owner {
        first.stop(ShutdownMode::Preserve).await;
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
