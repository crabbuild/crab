use crab_storage::StorageError;
#[cfg(feature = "hydration")]
use std::sync::{Arc, OnceLock};
#[cfg(feature = "hydration")]
use xet_client::ClientError;
#[cfg(feature = "hydration")]
use xet_data::file_reconstruction::FileReconstructionError;

pub type Result<T> = std::result::Result<T, ReadError>;

#[cfg(feature = "hydration")]
pub(crate) fn terminal_read_failure(error: &(dyn std::error::Error + 'static)) -> bool {
    crab_storage::read_rejection(error).is_some()
        || crab_storage::store::cdn_read_rejection(error).is_some()
}

/// Errors from read-side reconstruction and hydration.
#[derive(thiserror::Error, Debug)]
pub enum ReadError {
    #[cfg(feature = "hydration")]
    #[error("captured-read retention failed")]
    Retention(#[from] crab_coordination::CoordinationError),

    #[cfg(feature = "local-staging")]
    #[error("local staging read failed")]
    Staging(#[source] crab_staging::StagingError),

    #[error("pointer parse failed")]
    Pointer(#[from] crab_types::pointer::PointerParseError),

    #[cfg(feature = "hydration")]
    #[error("cache error")]
    Cache(#[from] crab_cache::CacheError),

    #[cfg(feature = "hydration")]
    #[error("cache store error")]
    CacheStore(#[from] crab_cache_store::CacheStoreError),

    #[error("storage error")]
    Storage(#[from] StorageError),

    #[error("metadata error")]
    Metadata(#[from] crab_metadata::error::MetadataError),

    #[cfg(feature = "hydration")]
    #[error("reconstruction failed and captured file lookup could not close: {operation}")]
    CapturedLookupClose {
        operation: Box<ReadError>,
        #[source]
        source: crab_metadata::error::MetadataError,
    },

    #[error("remote Git error: {0}")]
    RemoteGit(#[from] crab_remote_git::Error),

    #[error("Git dependency walk failed")]
    GitWalk(#[from] crab_git::walk::WalkError),

    #[error("Git pack installation failed: {0}")]
    GitPack(#[from] crab_git::pack::PackError),

    #[cfg(feature = "hydration")]
    #[error("LFS dependency verification failed")]
    Lfs(#[from] crab_lfs::LfsError),

    #[cfg(feature = "hydration")]
    #[error("xet data-plane error")]
    Xet(#[from] crab_xet::error::XetError),

    /// An admitted term-resolution worker failed before returning its result.
    #[error("term resolution task failed: {0}")]
    ResolutionTask(#[source] tokio::task::JoinError),

    /// A replica-readiness verifier failed before returning its result.
    #[error("replica readiness task failed: {0}")]
    ReadinessTask(#[source] tokio::task::JoinError),

    /// A captured ref-head cache encoder failed before returning its result.
    #[error("ref-head cache encoding task failed: {0}")]
    RefHeadCacheTask(#[source] tokio::task::JoinError),

    #[cfg(feature = "hydration")]
    #[error("xet runtime error: {0}")]
    Runtime(#[from] xet_runtime::RuntimeError),

    #[cfg(feature = "hydration")]
    #[error("file reconstruction failed for {file_hash}: {source}")]
    Reconstruction {
        file_hash: String,
        #[source]
        source: ReconstructionError,
    },

    #[error("I/O error")]
    Io(#[from] std::io::Error),

    #[error("configuration error in {origin}: {key}")]
    Configuration { key: String, origin: String },

    #[error("not found: {path}")]
    NotFound { path: String },

    #[error("corrupt object at {path}: {reason}")]
    CorruptObject { path: String, reason: String },

    #[error("hash mismatch: requested {requested}, actual {actual}")]
    HashMismatch { requested: String, actual: String },

    #[error("incomplete shard reconstruction for {file_hash}")]
    IncompleteShardReconstruction {
        file_hash: String,
        uncovered_chunks: u64,
        example_chunk_hash: String,
        example_chunk_index: u32,
    },

    #[error("read operation cancelled")]
    Cancelled,

    #[error("xorb availability preparation failed")]
    Availability {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    #[error("requested object is outside the visible generation")]
    UnauthorizedObject,

    #[error("catalog access requires a reconciled metadata view; fetch-only capture is incomplete")]
    IncompleteCatalogView,

    #[error("capsule-protocol read exceeds {resource} limit ({maximum} bytes)")]
    CapsuleReadLimit {
        resource: &'static str,
        maximum: u64,
    },

    #[error("{0}")]
    Internal(String),
}

#[cfg(feature = "local-staging")]
impl From<crab_staging::StagingError> for ReadError {
    fn from(source: crab_staging::StagingError) -> Self {
        match source {
            crab_staging::StagingError::Cancelled => Self::Cancelled,
            source => Self::Staging(source),
        }
    }
}

/// Reconstruction failure with the pinned Xet dependency's nested sources exposed.
#[cfg(feature = "hydration")]
#[derive(Debug)]
pub struct ReconstructionError {
    upstream: FileReconstructionError,
    read: Option<Arc<ClientError>>,
    writer: Option<Arc<std::io::Error>>,
}

#[cfg(feature = "hydration")]
impl From<FileReconstructionError> for ReconstructionError {
    fn from(upstream: FileReconstructionError) -> Self {
        Self {
            upstream,
            read: None,
            writer: None,
        }
    }
}

// Only terminal adapter failures enter this operation-local state. Advisory
// hint/cache failures that recover must never become the operation's cause.
#[cfg(feature = "hydration")]
#[derive(Default)]
pub(crate) struct OperationFailures {
    read: OnceLock<Arc<ClientError>>,
    writer: OnceLock<Arc<std::io::Error>>,
}

#[cfg(feature = "hydration")]
impl OperationFailures {
    pub(crate) fn read_error(&self, error: ClientError) -> ClientError {
        let error = Arc::new(error);
        let _ = self.read.set(Arc::clone(&error));
        ClientError::internal(SharedClientFailure(error))
    }

    pub(crate) fn writer_error(&self, error: std::io::Error) -> std::io::Error {
        // Interrupted is a retry request in Write, not a terminal failure.
        if error.kind() == std::io::ErrorKind::Interrupted {
            return error;
        }
        let error = Arc::new(error);
        let _ = self.writer.set(Arc::clone(&error));
        std::io::Error::new(error.kind(), error)
    }

    pub(crate) fn finish(&self, upstream: FileReconstructionError) -> ReconstructionError {
        ReconstructionError {
            upstream,
            read: self.read.get().cloned(),
            writer: self.writer.get().cloned(),
        }
    }
}

#[cfg(feature = "hydration")]
#[derive(Debug)]
struct SharedClientFailure(Arc<ClientError>);

#[cfg(feature = "hydration")]
impl std::fmt::Display for SharedClientFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, formatter)
    }
}

#[cfg(feature = "hydration")]
impl std::error::Error for SharedClientFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(client_source(&self.0))
    }
}

#[cfg(feature = "hydration")]
fn client_source(error: &ClientError) -> &(dyn std::error::Error + 'static) {
    match error {
        ClientError::InternalError(source) => source.as_ref(),
        other => other,
    }
}

#[cfg(feature = "hydration")]
impl ReconstructionError {
    pub(crate) fn has_writer_error(&self) -> bool {
        self.writer.is_some() || matches!(self.upstream, FileReconstructionError::IoError(_))
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        use std::error::Error;

        let mut current = self.source();
        while let Some(error) = current {
            if matches!(
                error.downcast_ref::<ReadError>(),
                Some(ReadError::Cancelled)
            ) || matches!(
                error.downcast_ref::<StorageError>(),
                Some(StorageError::Cancelled)
            ) {
                return true;
            }
            current = error.source();
        }
        false
    }
}

#[cfg(feature = "hydration")]
impl std::fmt::Display for ReconstructionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(writer) = &self.writer {
            write!(formatter, "{writer}; Xet: {}", self.upstream)
        } else if matches!(self.upstream, FileReconstructionError::IoError(_)) {
            std::fmt::Display::fmt(&self.upstream, formatter)
        } else if let Some(read) = &self.read {
            write!(formatter, "{read}; Xet: {}", self.upstream)
        } else {
            std::fmt::Display::fmt(&self.upstream, formatter)
        }
    }
}

#[cfg(feature = "hydration")]
impl std::error::Error for ReconstructionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        // A completed destination failure is never reclassified as a retryable
        // read error. Retain the upstream and read failures for diagnostics too.
        if let Some(writer) = &self.writer {
            return Some(writer.as_ref());
        }
        if let FileReconstructionError::IoError(source) = &self.upstream {
            return Some(source.as_ref());
        }
        if let Some(read) = &self.read {
            return Some(client_source(read));
        }
        // Xet 1.6 retains these errors but omits their source annotations.
        // Borrow through its Arc: cloning ClientError would stringify the cause.
        match &self.upstream {
            FileReconstructionError::ClientError(error) => Some(client_source(error)),
            FileReconstructionError::IoError(source) => Some(source.as_ref()),
            FileReconstructionError::TaskRuntimeError(source) => Some(source.as_ref()),
            FileReconstructionError::TaskJoinError(source) => Some(source.as_ref()),
            FileReconstructionError::RuntimeError(source) => Some(source.as_ref()),
            other => Some(other),
        }
    }
}

impl ReadError {
    pub(crate) fn internal(message: impl Into<String>) -> Self {
        Self::Internal(message.into())
    }

    pub fn availability(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Availability {
            source: Box::new(error),
        }
    }

    /// Return whether reconstruction failed while creating, writing, or flushing its destination.
    #[must_use]
    #[cfg(feature = "hydration")]
    pub fn is_destination_io(&self) -> bool {
        matches!(self, Self::Io(_))
            || matches!(
                self,
                Self::Reconstruction { source, .. } if source.has_writer_error()
            )
    }
}

#[cfg(all(test, feature = "hydration"))]
#[path = "error_tests.rs"]
mod tests;
