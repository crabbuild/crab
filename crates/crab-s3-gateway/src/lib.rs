//! S3 protocol composition for logical Crab repositories.

mod admission;
mod attributes;
mod auth;
mod config;
mod content;
mod gateway;
mod logging;
mod metrics;
mod multipart;
mod mutation;
pub mod namespace;
pub mod protocol;
mod repository;
mod server;
mod setup;

pub use config::{
    Config, CredentialConfig, LocalCacheConfig, RepositoryAccess, RepositoryConfig,
    RepositoryMember,
};
pub use logging::log_event_is_safe;
pub use server::{check_liveness, check_readiness, initialize, serve, serve_until};
pub use setup::setup_container;

/// Gateway startup, configuration, and runtime failures.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid gateway configuration: {0}")]
    Config(&'static str),
    #[error("gateway configuration I/O failed")]
    Io(#[from] std::io::Error),
    #[error("invalid gateway TOML configuration")]
    Toml(#[from] toml::de::Error),
    #[error("gateway configuration serialization failed")]
    TomlSerialize(#[from] toml::ser::Error),
    #[error("gateway credential generation failed")]
    Random(#[from] getrandom::Error),
    #[error("AWS bucket region discovery failed; check the bucket or set AWS_REGION")]
    BucketRegion(#[source] object_store::Error),
    #[error("invalid S3 endpoint domain")]
    Host(#[from] s3s::host::DomainError),
    #[error("object storage configuration failed")]
    Storage(#[from] crab_storage::StorageError),
    #[cfg(feature = "provider-cdn")]
    #[error(transparent)]
    OperatorCdn(#[from] crab_auth_store::operator_cdn::OperatorCdnError),
    #[error("repository reader configuration failed")]
    Remote(#[from] crab_remote_git::Error),
    #[error("repository read publication failed")]
    Write(#[from] crab_write::WriteError),
    #[error("repository metadata failed")]
    Metadata(#[from] crab_metadata::error::MetadataError),
    #[error("repository cache setup failed")]
    Cache(#[from] crab_cache_store::CacheStoreError),
    #[error("local cache filesystem setup failed")]
    LocalCache(#[from] crab_cache::CacheError),
    #[error("gateway metrics setup failed")]
    Metrics(#[from] metrics_exporter_prometheus::BuildError),
    #[error("repository hydration failed")]
    Read(#[from] crab_read::ReadError),
    #[error("Git LFS hydration failed")]
    Lfs(#[from] crab_lfs::LfsError),
    #[error("S3 object attributes are corrupt")]
    Attributes {
        #[source]
        source: serde_json::Error,
    },
    #[error("gateway worker failed")]
    Worker(#[from] tokio::task::JoinError),
    #[error("gateway logging initialization failed")]
    Logging {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("gateway management probe failed")]
    Healthcheck {
        #[source]
        source: reqwest::Error,
    },
}

/// Gateway result retaining original sources.
pub type Result<T> = std::result::Result<T, Error>;
