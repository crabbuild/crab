use std::time::{SystemTime, UNIX_EPOCH};

/// Version of the Cellar runtime this server links, as reported to operators.
pub const CELLAR_VERSION: &str = env!("CRAB_CELLAR_VERSION");

pub(crate) mod action_artifacts;
pub(crate) mod action_logs;
pub(crate) mod action_output;
pub(crate) mod actions;
pub(crate) mod agents;
pub(crate) use crab_server_cell_protocol::Address;
pub(crate) mod application;
pub(crate) mod approvals;
pub(crate) mod billing;
pub(crate) mod catalog;
mod checkout;
mod client;
pub(crate) mod directory;
pub(crate) mod enrollment;
pub(crate) use enrollment::ActionCapacity;
mod executor;
mod initializer;
pub(crate) mod loaded;
mod network;
mod operation;
pub(crate) use operation::OperationId;
pub(crate) mod organization;
pub(crate) mod package_registry;
pub(crate) mod package_registry_catalog;
pub(crate) mod planning;
mod probe;
mod quorum;
pub(crate) mod recent;
pub use quorum::provision_quorum;
mod timing;
pub(crate) use timing::CommandTiming;
pub(crate) mod runtime;
mod sandbox;
pub(crate) mod tenant;
mod turns;
mod watchdog;
pub use watchdog::actions_guard;
pub(crate) mod xet_index;
pub(crate) use initializer::{wait_for_lease_expiry, with_maintenance};
pub(crate) mod repository;

pub(crate) use application::MutationIdentity;
pub(crate) use client::{CellClient, Committed, Observed, Receipt, RepositoryCell};

/// Cell execution and transport failures with original error sources.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid Cell request: {0}")]
    Invalid(&'static str),
    #[error("an attachment is unavailable or the discussion attachment limit was exceeded")]
    AttachmentUnavailable,
    #[error("Cell operation failed")]
    Runtime {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("Cell JSON encoding failed")]
    Json(#[from] serde_json::Error),
    #[error("Cell request ID was reused with another payload")]
    RequestConflict,
    #[error("Cell request has expired")]
    Expired,
    #[error("Cell is unavailable")]
    Unavailable,
    #[error("Cell requires explicit initialization")]
    NotInitialized,
    #[error("Cell schema requires explicit migration")]
    SchemaUnavailable,
    #[error("Xet index Cell has reached its byte budget")]
    XetIndexFull,
    #[error("discussion index requires explicit preparation")]
    IndexUnavailable,
    #[error("Cell command may have committed; retry with the same submission ID")]
    Pending {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("Current Cell membership does not permit this operation")]
    AccessDenied,
    #[error("Cell has not reached the requested revision")]
    StaleRead,
    #[error("discussion cursor no longer matches the index snapshot or query")]
    StaleSearch,
}

impl Error {
    pub(crate) fn sdk(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self::Runtime {
            source: error.into(),
        }
    }
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

pub(crate) fn unix_now_ms() -> Result<i64> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(Error::sdk)?;
    i64::try_from(now.as_millis())
        .map_err(|_| Error::Invalid("system clock exceeds timestamp range"))
}

#[cfg(test)]
mod native_tests;
