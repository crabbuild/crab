//! Cellar host wiring shared by serving and the disposable Linux qualification.
use cellule::sdk::{
    Application, Cell, CellIdentity, Context, DeploymentGraph, HandlerFuture, Invocation, Output,
    containers::SandboxExecutor,
};
use sha2::{Digest, Sha256};
use std::{future::Future, sync::Arc};

pub(super) const CLASS: &str = "ActionSandbox";
pub(super) const BINDING: &str = "SANDBOXES";

/// The label that binds a sandbox to its signed approval.
pub(super) fn approved(digest: &str) -> serde_json::Value {
    serde_json::json!([["approval", digest]])
}

type SdkResult<T> = <HandlerFuture<T> as Future>::Output;

// Cellar refuses every action on a sandbox, also its removal, once this digest
// changes. A new approval must be able to remove the sandboxes of the last one,
// so each start names its approval instead and the host refuses any other.
pub(super) fn configuration() -> String {
    format!("{:x}", Sha256::digest("crab/actions/sandbox/v1"))
}

pub(super) struct Resources {
    pub instance: &'static str,
    pub slots: u64,
    pub memory_bytes: u64,
}

#[derive(Clone, Copy)]
pub(super) struct Pool {
    pub class: &'static str,
    pub binding: &'static str,
}

pub(super) const ACTIONS: Pool = Pool {
    class: CLASS,
    binding: BINDING,
};

pub(super) fn declare(graph: &mut DeploymentGraph, pool: Pool) {
    let options = &mut graph.primary.options;
    options.do_classes.push(pool.class.into());
    options
        .bindings
        .push((pool.binding.into(), pool.class.into()));
}

pub(super) fn engine(
    graph: &mut DeploymentGraph,
    image: String,
    fence: String,
    resources: Resources,
    pool: Pool,
) -> SdkResult<cellule::container::EngineOptions> {
    declare(graph, pool);
    let deployment = &mut graph.primary;
    deployment
        .containers
        .push(cellule::container::ContainerSpec {
            class_name: pool.class.into(),
            image,
            instance_type: Some(resources.instance.into()),
            max_instances: Some(resources.slots),
            runtime: Some("runsc".into()),
            exposed_ports: Vec::new(),
        });
    deployment.fence_image = Some(fence);
    Ok(cellule::container::EngineOptions {
        capacity: Some(cellule::container::CapacityLimits::new(
            resources.slots,
            resources.memory_bytes,
        )?),
        socket: "/var/run/docker.sock".into(),
        namespace: None,
        runtime: None,
        dns: Vec::new(),
        network_helper: None,
    })
}

pub(super) fn application(
    application: Arc<dyn Application>,
    executor: Arc<dyn SandboxExecutor>,
    pool: Pool,
) -> Arc<dyn Application> {
    Arc::new(Enrolled {
        application,
        executor,
        pool,
    })
}

// Cellar's Registry owns the existing business cells. The execution class
// has only a host-authenticated sandbox executor and no fetch factory.
struct Enrolled {
    application: Arc<dyn Application>,
    executor: Arc<dyn SandboxExecutor>,
    pool: Pool,
}

impl Application for Enrolled {
    fn sandbox_executor(&self, class: &str) -> Option<Arc<dyn SandboxExecutor>> {
        (class == self.pool.class).then(|| self.executor.clone())
    }

    fn validate_deployment(&self, deployment: &cellule::fleet::LoadedDeployment) -> SdkResult<()> {
        self.application.validate_deployment(deployment)
    }

    fn rpc_catalog(&self) -> Option<&cellule::sdk::rpc::Catalog> {
        self.application.rpc_catalog()
    }

    fn supports_cell(&self, class: &str) -> bool {
        self.application.supports_cell(class)
    }

    fn create_cell(&self, context: Context, identity: &CellIdentity) -> SdkResult<Arc<dyn Cell>> {
        self.application.create_cell(context, identity)
    }

    fn invoke(self: Arc<Self>, context: Context, event: Invocation) -> HandlerFuture<Output> {
        self.application.clone().invoke(context, event)
    }
}
