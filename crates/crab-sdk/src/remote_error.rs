use crate::{Error, ErrorKind};

pub(crate) fn remote_error(source: crab_remote_git::Error) -> Error {
    match source {
        crab_remote_git::Error::Consumer { source } => match source.downcast::<Error>() {
            Ok(error) => *error,
            Err(source) => Error::with_source(
                ErrorKind::Io,
                "remote read consumer failed",
                crab_remote_git::Error::Consumer { source },
            ),
        },
        crab_remote_git::Error::CloseAfterFailure { operation, close } => remote_error(*operation)
            .with_cleanup(remote_error(crab_remote_git::Error::Metadata(close))),
        source => Error::with_source(kind(&source), "remote repository operation failed", source),
    }
}

pub(crate) fn read_error(source: crab_read::ReadError) -> Error {
    let mut kind = ErrorKind::Io;
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(&source);
    while let Some(error) = current {
        if let Some(error) = error.downcast_ref::<crab_remote_git::Error>() {
            kind = self::kind(error);
            break;
        }
        if let Some(error) = error.downcast_ref::<crab_metadata::error::MetadataError>() {
            kind = metadata_kind(error);
            break;
        }
        if let Some(error) = error.downcast_ref::<crab_storage::StorageError>() {
            kind = storage_kind(error);
            break;
        }
        #[cfg(feature = "files")]
        if matches!(
            error.downcast_ref::<crab_cache_store::CacheStoreError>(),
            Some(crab_cache_store::CacheStoreError::OriginIntegrity { .. })
        ) {
            kind = ErrorKind::Corruption;
            break;
        }
        if let Some(error) = error.downcast_ref::<crab_read::ReadError>() {
            use crab_read::ReadError as R;
            let category = match error {
                R::Cancelled => Some(ErrorKind::Cancelled),
                R::Pointer(_)
                | R::CorruptObject { .. }
                | R::HashMismatch { .. }
                | R::IncompleteShardReconstruction { .. } => Some(ErrorKind::Corruption),
                R::CapsuleReadLimit { .. } => Some(ErrorKind::LimitExceeded),
                R::IncompleteCatalogView | R::GitPack(_) => Some(ErrorKind::Corruption),
                R::NotFound { .. } => Some(ErrorKind::NotFound),
                R::UnauthorizedObject => Some(ErrorKind::Authorization),
                R::Configuration { .. } => Some(ErrorKind::InvalidInput),
                _ => None,
            };
            if let Some(category) = category {
                kind = category;
                break;
            }
        }
        // std::io::Error::source skips its boxed payload. Inspect that payload
        // so the bridge's typed cancellation survives the writer-error boundary.
        current = error
            .downcast_ref::<std::io::Error>()
            .and_then(|error| {
                error
                    .get_ref()
                    .map(|source| source as &(dyn std::error::Error + 'static))
            })
            .or_else(|| error.source());
    }
    Error::with_source(kind, "repository read failed", source)
}

pub(crate) fn consumer_error(source: Error) -> crab_remote_git::Error {
    crab_remote_git::Error::Consumer {
        source: Box::new(source),
    }
}

pub(crate) fn kind(error: &crab_remote_git::Error) -> ErrorKind {
    use crab_remote_git::{Error as E, RevisionError as R};
    match error {
        E::InvalidRepositoryIdentity { .. }
        | E::InvalidPath { .. }
        | E::InvalidCursor { .. }
        | E::InvalidLimit { .. }
        | E::Revision {
            reason:
                R::InvalidReference
                | R::AbbreviatedObjectId
                | R::MalformedObjectId
                | R::AmbiguousReference,
        } => ErrorKind::InvalidInput,
        E::PathNotFound
        | E::ObjectNotFound { .. }
        | E::EmptyRepository
        | E::SnapshotUnavailable
        | E::Revision {
            reason: R::NotFound | R::NotReachable,
        } => ErrorKind::NotFound,
        E::PathComponentNotTree { .. }
        | E::EntryNotBlob { .. }
        | E::EntryNotSymlink { .. }
        | E::EntryNotSubmodule { .. }
        | E::BlameUnsupported { .. }
        | E::UnsupportedObjectFormat
        | E::Revision {
            reason: R::NotCommit,
        } => ErrorKind::UnsupportedCapability,
        E::RepositoryIndexing { .. } | E::PathStateIndexing { .. } => ErrorKind::Indexing,
        E::LimitExceeded { .. }
        | E::Allocation { .. }
        | E::Revision {
            reason: R::TagDepth,
        } => ErrorKind::LimitExceeded,
        E::Cancelled => ErrorKind::Cancelled,
        E::AuthorizationDenied => ErrorKind::Authorization,
        E::Timeout { .. } => ErrorKind::Timeout,
        E::SharedRead { source } => kind(source),
        E::CloseAfterFailure { operation, .. } => kind(operation),
        E::Storage(source) => storage_kind(source),
        E::Metadata(source) | E::Manifest { source } | E::Inventory { source } => {
            metadata_kind(source)
        }
        E::DecodeTask { .. } | E::InternalInvariant { .. } => ErrorKind::Io,
        E::GeneratedPackLease { .. } => ErrorKind::Transport,
        E::InvalidTreeMode { .. }
        | E::RepositoryState { .. }
        | E::ObjectKind { .. }
        | E::CommitParse { .. }
        | E::TreeParse { .. }
        | E::TagParse { .. }
        | E::Corrupt { .. }
        | E::PackedEntryCrcMismatch { .. }
        | E::ObjectIdMismatch { .. }
        | E::CacheCorrupt { .. }
        | E::PackEntry { .. }
        | E::Inflate { .. }
        | E::InvalidInflatedEntry { .. }
        | E::InvalidDelta { .. }
        | E::DeltaBaseNotFound { .. }
        | E::PackIndex { .. }
        | E::ResponsePackConsolidation { .. }
        | E::Revision {
            reason: R::TagCycle,
        } => ErrorKind::Corruption,
        _ => ErrorKind::Io,
    }
}

pub(crate) fn metadata_kind(error: &crab_metadata::error::MetadataError) -> ErrorKind {
    use crab_metadata::error::MetadataError as E;
    if let Some(kind) = wrapped_storage_kind(error) {
        return kind;
    }
    match error {
        E::RepositoryFormatUpgradeRequired { .. } => ErrorKind::UnsupportedCapability,
        #[cfg(any(feature = "files", feature = "publish"))]
        E::FileLookupLimit { .. } => ErrorKind::LimitExceeded,
        E::CapsulePlanSize { .. } | E::VisibilityProofLimit { .. } => ErrorKind::LimitExceeded,
        E::Storage { source } => storage_kind(source),
        E::CorruptObject { .. }
        | E::BrowseIndexRecord { .. }
        | E::GitObjectIndexRecord { .. }
        | E::PointerCatalogRecord { .. }
        | E::RefHeadCacheRecord { .. }
        | E::RefHeadCacheCodec { .. }
        | E::CapsuleVisibilityRecord { .. } => ErrorKind::Corruption,
        E::Io { source } if source.kind() == std::io::ErrorKind::InvalidData => {
            ErrorKind::Corruption
        }
        E::RefJournalCancelled | E::CapsuleHintCancelled => ErrorKind::Cancelled,
        E::ManifestCasConflict { .. } => ErrorKind::Conflict,
        E::ObjectStore { source } => object_store_kind(source),
        _ => ErrorKind::Io,
    }
}

#[cfg(any(feature = "files", feature = "publish"))]
pub(crate) fn lfs_kind(source: &crab_lfs::LfsError) -> ErrorKind {
    use crab_lfs::LfsError as E;
    match source {
        E::ObjectCorrupt { .. } => ErrorKind::Corruption,
        E::ObjectMissing { .. } => ErrorKind::NotFound,
        E::Storage { source } => storage_kind(source),
        E::Io { source } => match source.kind() {
            std::io::ErrorKind::Unsupported => ErrorKind::UnsupportedCapability,
            std::io::ErrorKind::InvalidInput => ErrorKind::InvalidInput,
            _ => ErrorKind::Io,
        },
    }
}

// Metadata and cache wrappers preserve typed storage sources, including
// terminal admission/framing failures carried by a NotSupported envelope.
fn wrapped_storage_kind(error: &(dyn std::error::Error + 'static)) -> Option<ErrorKind> {
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(error) = error.downcast_ref::<crab_storage::StorageError>() {
            return Some(storage_kind(error));
        }
        current = error
            .downcast_ref::<std::io::Error>()
            .and_then(|error| {
                error
                    .get_ref()
                    .map(|source| source as &(dyn std::error::Error + 'static))
            })
            .or_else(|| error.source());
    }
    None
}

pub(crate) fn object_store_kind(error: &object_store::Error) -> ErrorKind {
    if let Some(kind) = wrapped_storage_kind(error) {
        return kind;
    }
    match error {
        object_store::Error::NotFound { .. } => ErrorKind::NotFound,
        object_store::Error::PermissionDenied { .. } => ErrorKind::Authorization,
        object_store::Error::Unauthenticated { .. } => ErrorKind::Authentication,
        object_store::Error::NotSupported { .. } | object_store::Error::NotImplemented { .. } => {
            ErrorKind::UnsupportedCapability
        }
        object_store::Error::Precondition { .. } | object_store::Error::AlreadyExists { .. } => {
            ErrorKind::Conflict
        }
        _ => ErrorKind::Transport,
    }
}

pub(crate) fn storage_kind(error: &crab_storage::StorageError) -> ErrorKind {
    use crab_storage::StorageError as E;
    match error {
        E::AuthFailed { .. } | E::AuthExpired { .. } | E::NoCredentials => {
            ErrorKind::Authentication
        }
        E::Forbidden { .. } => ErrorKind::Authorization,
        E::StateConflict { .. } => ErrorKind::Conflict,
        E::NotFound { .. } => ErrorKind::NotFound,
        E::CorruptObject { .. } => ErrorKind::Corruption,
        E::Cancelled => ErrorKind::Cancelled,
        E::NotSupported { .. } | E::UnsupportedProvider { .. } => ErrorKind::UnsupportedCapability,
        E::InvalidHash { .. }
        | E::InvalidStaticEnvTarget { .. }
        | E::StaticEnvProviderMismatch { .. }
        | E::ProviderConfig { .. }
        | E::InvalidObjectStoreUrl { .. }
        | E::UrlStoreConfig { .. } => ErrorKind::InvalidInput,
        E::Io { .. } | E::Internal(_) | E::MultipartJournal { .. } => ErrorKind::Io,
        E::ObjectStore { source } | E::NetworkTransient { source } => object_store_kind(source),
        E::Throttled { .. } => ErrorKind::Transport,
        E::ReadRejected { source } => {
            let mut current: Option<&(dyn std::error::Error + 'static)> = Some(source.as_ref());
            while let Some(error) = current {
                if let Some(error) = error.downcast_ref::<crab_remote_git::Error>() {
                    return kind(error);
                }
                if let Some(error) = error.downcast_ref::<crab_storage::StorageError>() {
                    return storage_kind(error);
                }
                current = error
                    .downcast_ref::<std::io::Error>()
                    .and_then(|error| {
                        error
                            .get_ref()
                            .map(|source| source as &(dyn std::error::Error + 'static))
                    })
                    .or_else(|| error.source());
            }
            ErrorKind::Io
        }
    }
}

#[cfg(test)]
#[path = "remote_error_tests.rs"]
mod tests;
