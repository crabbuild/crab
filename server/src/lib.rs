//! Single-process HTTP composition for object-storage-backed Crab repositories.
#![recursion_limit = "256"]
mod actions;
mod api;
mod app;
mod assets;
mod auth;
mod billing;
pub mod catalog;
mod cells;
mod config;
mod git;
mod git_import;
mod github;
mod huggingface;
mod iceberg;
mod integrity;
mod local_disk;
mod markdown;
mod metrics;
mod packages;
mod peer;
mod repository;
mod resources;
mod s3;
mod server;
mod storage_root;
#[cfg(test)]
mod tests;
mod transfer_admission;
#[cfg(test)]
#[path = "../ui_assets.rs"]
mod ui_build_tests;

pub use billing::BillingConfig;
#[doc(hidden)]
pub use cells::actions_guard;
pub use cells::directory::DirectoryState;
pub use cells::organization::membership::OrganizationMembershipState;
pub use cells::organization::teams::OrganizationTeamState;
pub use cells::repository::collaboration::lifecycle::LifecycleStatus;
pub use cells::repository::search::index::{
    RebuildSearchInput, SearchIndexPhase, SearchIndexProgress, SearchIndexStatus,
};
pub use cells::{CELLAR_VERSION, provision_quorum};
pub use config::{
    ActionsExecutorConfig, ActionsPlacement, AgentExecution, AgentExecutorConfig,
    AgentOrganizationBudget, AgentProfile, AgentProvider, AuthProvider, BranchProtection,
    BuildkiteBinding, BuildkiteJob, CellDurabilityMode, CellsConfig, Config, DownloadConfig,
    ExternalBinding, ExternalJob, GitHubActionsBinding, GitHubActionsJob, GitHubConfig,
    HuggingFaceConfig, ImportConfig, NotificationEmailConfig, OidcConfig, PipelineBinding,
    RepositoryAccess, RepositoryConfig, RepositoryGroup, RepositoryMember, S3Config, StorageConfig,
    WebhookDestination,
};
pub use server::organization_membership::OrganizationMembershipStatus;
pub use server::storage::probe_storage;
pub use server::{runner, serve};

/// Returns the resource-derived Cell admission envelope for this process.
pub fn cell_capacity(config: &Config) -> Result<Vec<u8>> {
    config.validate()?;
    Ok(serde_json::to_vec(
        &server::capacity::CellCapacityReport::measure(&config.cells)?,
    )?)
}

/// Initializes the empty application Cell for one newly cataloged repository.
pub async fn initialize_repository_cell(config: &Config, repository: uuid::Uuid) -> Result<()> {
    catalog::CatalogStore::with_config(config, async |catalog| {
        catalog.initialize_repository(repository).await
    })
    .await
}

/// Startup and server lifecycle errors with their original sources retained.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid server configuration: {0}")]
    Config(&'static str),
    #[error("managed billing initialization failed")]
    Billing(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("identity initialization failed")]
    Identity {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("configuration or listener I/O failed")]
    Io(#[from] std::io::Error),
    #[error("invalid TOML configuration")]
    Toml(#[from] toml::de::Error),
    #[error("AWS bucket region discovery failed; check the bucket or set AWS_REGION")]
    BucketRegion(#[source] object_store::Error),
    #[error("JSON encoding failed")]
    Json(#[from] serde_json::Error),
    #[error("object storage configuration failed")]
    Storage(#[from] crab_storage::StorageError),
    #[cfg(feature = "provider-cdn")]
    #[error(transparent)]
    OperatorCdn(#[from] crab_auth_store::operator_cdn::OperatorCdnError),
    #[error("object storage coordination failed")]
    Coordination(#[from] crab_coordination::CoordinationError),
    #[error("embedded Cell runtime initialization failed")]
    Cell(#[from] cells::Error),
    #[error("embedded Cell runtime stopped unexpectedly: {0:?}")]
    CellStopped(cellule::sdk::NodeOutcome),
    #[error("the node that owns this repository is unavailable")]
    RepositoryOwner(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error(
        "repository Cell verification failed for {repository}; inspect private Cell status and Cellar recovery/output-gate timing"
    )]
    CellVerification {
        repository: uuid::Uuid,
        #[source]
        source: cells::Error,
    },
    #[error("private Cell TLS setup failed: {context}")]
    PeerTls {
        context: &'static str,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("peer address discovery failed: {context}")]
    PeerDiscovery {
        context: &'static str,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("object storage preflight failed: {0}")]
    StorageProbe(&'static str),
    #[error("team preflight failed: {0}")]
    TeamPreflight(&'static str),
    #[error("local staging setup failed")]
    LocalStaging {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("repository initialization failed")]
    Remote(#[from] crab_remote_git::Error),
    #[error("capsule repository read failed")]
    Read(#[source] Box<crab_read::ReadError>),
    #[error("repository browse index record is corrupt")]
    BrowseIndexes(#[source] Box<crab_metadata::error::MetadataError>),
    #[error("repository maintenance failed")]
    Maintenance(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("repository catalog operation failed")]
    Catalog(#[from] catalog::CatalogError),
    #[error("server metrics setup failed")]
    Metrics(#[from] metrics_exporter_prometheus::BuildError),
    #[error("repository maintenance task failed")]
    Worker(#[from] tokio::task::JoinError),
    #[error("server shutdown exceeded its 110-second deadline")]
    ShutdownTimeout,
    #[error("repository settings could not be loaded")]
    Settings {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("server logging initialization failed")]
    Logging {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("server readiness check failed")]
    Healthcheck {
        #[source]
        source: reqwest::Error,
    },
    #[error("hosted S3 gateway failed")]
    S3Gateway(#[source] Box<crab_s3_gateway::Error>),
}

/// Server startup or lifecycle result.
pub type Result<T> = std::result::Result<T, Error>;

impl From<crab_read::ReadError> for Error {
    fn from(source: crab_read::ReadError) -> Self {
        Self::Read(Box::new(source))
    }
}

impl From<crab_s3_gateway::Error> for Error {
    fn from(source: crab_s3_gateway::Error) -> Self {
        Self::S3Gateway(Box::new(source))
    }
}

impl From<repository::maintenance::Error> for Error {
    fn from(source: repository::maintenance::Error) -> Self {
        Self::Maintenance(Box::new(source))
    }
}
