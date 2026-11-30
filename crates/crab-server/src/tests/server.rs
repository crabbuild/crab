use std::{collections::BTreeMap, sync::Arc};

use crab_remote_git::RepositoryIdentity;
use crab_storage::{Store, StoreLayout};

use crate::{RepositoryConfig, repository::Repository, server::Server};

pub(crate) async fn fixture_without_cells() -> Arc<Server> {
    fixture_with_store(Store::new(Arc::new(object_store::memory::InMemory::new()))).await
}

pub(crate) async fn fixture_with_store(store: Store) -> Arc<Server> {
    let store = super::storage::bind_origin(store);
    let admission_store = store.clone();
    let layout = StoreLayout::new(store.clone(), "maintenance".into());
    crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    // Lock preparation writes certificates; the capsule owner must claim the
    // empty repository prefix before any dependent fixture metadata is stored.
    super::storage::prepare_empty_locks(&store, "maintenance").await;
    Arc::new({
        Server::for_test(
            BTreeMap::from([(
                ("team".into(), "repo".into()),
                Repository::new(
                    uuid::Uuid::from_bytes([1; 16]),
                    RepositoryConfig {
                        groups: Vec::new(),
                        owner: "team".into(),
                        name: "repo".into(),
                        bucket: "memory".into(),
                        prefix: "maintenance".into(),
                        default_branch: "main".into(),
                        description: String::new(),
                        members: vec![],
                        protected_branches: vec![],
                    },
                    layout,
                    RepositoryIdentity::new("memory", "maintenance", 1).unwrap(),
                ),
            )])
            .into(),
            crate::transfer_admission::TransferAdmission::new(
                admission_store,
                "test/.crab/http-server/v1/admission".into(),
                4,
            ),
        )
    })
}

/// Surfaces Cell runtime warnings in this crate's test output.
///
/// Test binaries install no subscriber, so a fail-closed library warning (for
/// example a host outliving its Cell runtime) would otherwise be invisible in
/// the very runs that hit it.
pub(crate) fn init_test_tracing() {
    static INIT: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    INIT.get_or_init(|| {
        let _ = tracing_subscriber::fmt()
            .with_env_filter("cellar=warn,crab_server=warn")
            .with_test_writer()
            .try_init();
    });
}

pub(crate) async fn fixture() -> Arc<Server> {
    init_test_tracing();
    let mut server = fixture_without_cells().await;
    let cells = crate::cells::runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    for repository in server.repositories.values() {
        cells
            .client
            .repository(repository.id)
            .unwrap()
            .client
            .initialize(repository.id)
            .await
            .unwrap();
    }
    let mutable = Arc::get_mut(&mut server).unwrap();
    mutable.cells = Some(cells.client.clone());
    mutable.cell_test_runtime = Some(cells);
    server
}

pub(crate) async fn close(server: &Server) {
    server.cancellation.cancel();
    server.finish_maintenance().await.unwrap();
    server.shutdown_runtimes().await.unwrap();
}

pub(crate) fn lose_responses(
    remaining: Arc<std::sync::atomic::AtomicUsize>,
) -> Arc<dyn cellar::sdk::Application> {
    let application = crate::cells::application::compiled().unwrap();
    let cells = application.clone();
    let mut registry = cellar::sdk::Registry::new(move |context, invocation| {
        let application = application.clone();
        let remaining = remaining.clone();
        Box::pin(async move {
            // Lose the reply after the actual Cell and its output durability gate
            // succeed. A retry must recover the receipt, not apply another write.
            let output = application.invoke(context.clone(), invocation).await?;
            let lose_response = remaining
                .try_update(
                    std::sync::atomic::Ordering::SeqCst,
                    std::sync::atomic::Ordering::SeqCst,
                    |value| value.checked_sub(1),
                )
                .is_ok();
            if lose_response {
                return Ok(cellar::sdk::Output::Http(
                    cellar::sdk::http::Response::new(503, "response lost", vec![])
                        .into_http(&context)?,
                ));
            }
            Ok(output)
        })
    });
    for address in [
        crate::cells::Address::Repository(uuid::Uuid::nil()),
        crate::cells::Address::Directory,
        crate::cells::Address::Organization(uuid::Uuid::nil()),
        crate::cells::Address::Tenant(uuid::Uuid::nil()),
    ] {
        let cells = cells.clone();
        registry = registry
            .cell(address.class(), move |context, identity| {
                cells.create_cell(context, identity)
            })
            .unwrap();
    }
    Arc::new(registry)
}
