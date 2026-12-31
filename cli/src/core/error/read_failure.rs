use std::error::Error;
use std::fmt;

use crab_read::ReadError;
use crab_storage::StorageError;
use crab_types::error::ErrorCategory;

use super::CrabError;
use crate::storage::retry::{RetryClass, retry_class};

/// Source-preserving diagnostics for failures returned through shared reconstruction.
#[derive(Debug)]
pub struct ReadFailure(pub(super) ReadError);

enum Cause<'a> {
    Product(&'a CrabError),
    OriginIntegrity {
        path: &'a str,
        source: &'a crab_cache::CacheError,
    },
    Io(&'a std::io::Error),
    Network(&'a object_store::Error),
    Store {
        display: &'a dyn fmt::Display,
        retry: RetryClass,
    },
    Other,
}

impl ReadFailure {
    fn with_cause<T>(&self, diagnostic: impl FnOnce(Cause<'_>) -> T) -> T {
        let mut current: Option<&(dyn Error + 'static)> = Some(&self.0);
        let mut remote_context = None;
        while let Some(error) = current {
            if let Some(error) = error.downcast_ref::<CrabError>() {
                return diagnostic(Cause::Product(error));
            }
            if let Some(crab_cache_store::CacheStoreError::OriginIntegrity { path, source }) =
                error.downcast_ref::<crab_cache_store::CacheStoreError>()
            {
                return diagnostic(Cause::OriginIntegrity { path, source });
            }
            if let Some(error) = error.downcast_ref::<StorageError>() {
                // Reuse product policy without taking ownership of Xet's shared
                // source. Only diagnostic fields are copied; opaque SDK errors
                // stay borrowed and the original chain remains in self.0.
                let product = match error {
                    StorageError::NetworkTransient { source } => {
                        return diagnostic(Cause::Network(source));
                    }
                    StorageError::NotSupported { source }
                    | StorageError::ObjectStore { source } => {
                        return diagnostic(Cause::Store {
                            display: source,
                            retry: crate::storage::retry::classify_storage(source),
                        });
                    }
                    StorageError::MultipartJournal { source, .. } => {
                        // Direct conversion wraps this in object_store::Generic.
                        // Borrow its display without replacing the opaque source
                        // or bypassing that wrapper for a nested journal I/O error.
                        let display = format_args!("Generic multipart journal error: {source}");
                        return diagnostic(Cause::Store {
                            display: &display,
                            retry: RetryClass::Transient,
                        });
                    }
                    StorageError::ReadRejected { .. } => {
                        let display = format_args!("Generic crab-storage error: {error}");
                        return diagnostic(Cause::Store {
                            display: &display,
                            retry: RetryClass::Fatal,
                        });
                    }
                    StorageError::Io { source } => return diagnostic(Cause::Io(source)),
                    StorageError::Throttled { retry_after, .. } => {
                        // This temporary value formats the product diagnostic;
                        // the provider cause stays in the original ReadError chain.
                        CrabError::Throttled {
                            retry_after: *retry_after,
                            source: None,
                        }
                    }
                    StorageError::StateConflict { path } => CrabError::CasConflict {
                        path: path.clone(),
                        expected_etag: None,
                    },
                    StorageError::NotFound { path } => CrabError::NotFound { path: path.clone() },
                    StorageError::InvalidHash { hash } => {
                        CrabError::Internal(format!("invalid storage object hash: {hash}"))
                    }
                    StorageError::CorruptObject { path, reason } => CrabError::CorruptObject {
                        path: path.clone(),
                        reason: reason.clone(),
                    },
                    StorageError::UnsupportedProvider { provider } => CrabError::Configuration {
                        key: format!(
                            "unsupported storage provider for object-store construction: {provider:?}"
                        ),
                        origin: "storage provider".into(),
                    },
                    StorageError::InvalidStaticEnvTarget { target, reason } => {
                        CrabError::Configuration {
                            key: target.clone(),
                            origin: reason.clone(),
                        }
                    }
                    StorageError::StaticEnvProviderMismatch {
                        expected,
                        actual,
                        bucket,
                    } => CrabError::Configuration {
                        key: format!("static-env provider for {bucket}"),
                        origin: format!("expected {expected:?}, got {actual:?}"),
                    },
                    StorageError::ProviderConfig {
                        provider,
                        bucket,
                        source,
                    } => CrabError::Configuration {
                        key: format!("failed to build {provider:?} object store: {source}"),
                        origin: bucket.clone(),
                    },
                    StorageError::InvalidObjectStoreUrl { url, source } => {
                        CrabError::Configuration {
                            key: format!("invalid object-store URL {url:?}: {source}"),
                            origin: "object-store URL".into(),
                        }
                    }
                    StorageError::UrlStoreConfig { url, source } => CrabError::Configuration {
                        key: format!("failed to build object store from URL {url:?}: {source}"),
                        origin: "object-store URL".into(),
                    },
                    StorageError::Forbidden { path } => CrabError::Forbidden { path: path.clone() },
                    StorageError::NoCredentials => CrabError::NoCredentials,
                    StorageError::AuthFailed { path } => {
                        CrabError::AuthFailed { path: path.clone() }
                    }
                    StorageError::AuthExpired { path } => {
                        CrabError::AuthExpired { path: path.clone() }
                    }
                    StorageError::Cancelled => CrabError::Cancelled,
                    StorageError::Internal(message) => CrabError::Internal(message.clone()),
                };
                return diagnostic(Cause::Product(&product));
            }
            if let Some(crab_metadata::error::MetadataError::CorruptObject { path, reason }) =
                error.downcast_ref::<crab_metadata::error::MetadataError>()
            {
                let product = CrabError::CorruptObject {
                    path: path.clone(),
                    reason: reason.clone(),
                };
                return diagnostic(Cause::Product(&product));
            }
            if let Some(remote) = error.downcast_ref::<crab_remote_git::Error>() {
                use crab_remote_git::{Error as Remote, RevisionError};
                remote_context = Some(remote);
                let product = match remote {
                    // Transparent source adapters can omit the typed inner error
                    // from Error::source(); retain its diagnostic contract explicitly.
                    Remote::Storage(source) => {
                        current = Some(source);
                        continue;
                    }
                    Remote::Metadata(source)
                    | Remote::Manifest { source }
                    | Remote::Inventory { source } => {
                        current = Some(source);
                        continue;
                    }
                    // Borrow diagnostic facts; self.0 retains the complete typed
                    // failure, including coalesced reads and failed close operations.
                    Remote::SharedRead { source } => {
                        current = Some(source.as_ref());
                        continue;
                    }
                    Remote::CloseAfterFailure { operation, .. } => {
                        current = Some(operation.as_ref());
                        continue;
                    }
                    Remote::Corrupt { .. }
                    | Remote::RepositoryState { .. }
                    | Remote::ObjectKind { .. }
                    | Remote::CommitParse { .. }
                    | Remote::TreeParse { .. }
                    | Remote::TagParse { .. }
                    | Remote::PackedEntryCrcMismatch { .. }
                    | Remote::ObjectIdMismatch { .. }
                    | Remote::CacheCorrupt { .. }
                    | Remote::PackEntry { .. }
                    | Remote::Inflate { .. }
                    | Remote::InvalidInflatedEntry { .. }
                    | Remote::InvalidDelta { .. }
                    | Remote::DeltaBaseNotFound { .. }
                    | Remote::PackIndex {
                        source:
                            gix_pack::index::init::Error::Corrupt { .. }
                            | gix_pack::index::init::Error::UnsupportedVersion { .. },
                        ..
                    }
                    | Remote::Revision {
                        reason: RevisionError::TagCycle,
                    } => Some(CrabError::CorruptObject {
                        path: "remote Git".to_owned(),
                        reason: remote.to_string(),
                    }),
                    Remote::Cancelled => Some(CrabError::Cancelled),
                    _ if remote.source().is_none() => Some(CrabError::Protocol(remote.to_string())),
                    _ => None,
                };
                if let Some(product) = product {
                    return diagnostic(Cause::Product(&product));
                }
            }
            if let Some(error) = error.downcast_ref::<std::io::Error>() {
                return diagnostic(Cause::Io(error));
            }
            current = error.source();
        }
        if let Some(remote) = remote_context {
            let product = CrabError::Protocol(remote.to_string());
            return diagnostic(Cause::Product(&product));
        }
        diagnostic(Cause::Other)
    }

    pub(crate) fn code(&self) -> &'static str {
        self.with_cause(|cause| match cause {
            Cause::Product(error) => error.code(),
            Cause::OriginIntegrity { .. } => "CRAB-E0020",
            Cause::Io(_) => "CRAB-E0070",
            Cause::Network(_) => "CRAB-E0001",
            Cause::Store { .. } => "CRAB-E0071",
            Cause::Other => "CRAB-E0099",
        })
    }

    pub(super) fn exit_code(&self) -> u8 {
        self.with_cause(|cause| match cause {
            Cause::Product(error) => error.exit_code(),
            Cause::OriginIntegrity { .. } => 4,
            Cause::Io(_) | Cause::Store { .. } => 5,
            Cause::Network(_) => 1,
            Cause::Other => 9,
        })
    }

    pub(super) fn category(&self) -> ErrorCategory {
        self.with_cause(|cause| match cause {
            Cause::Product(error) => error.category(),
            Cause::OriginIntegrity { .. } => ErrorCategory::Integrity,
            Cause::Io(_) | Cause::Store { .. } => ErrorCategory::Transport,
            Cause::Network(_) => ErrorCategory::Transient,
            Cause::Other => ErrorCategory::Internal,
        })
    }

    pub(super) fn is_retryable(&self) -> bool {
        self.with_cause(|cause| match cause {
            Cause::Product(error) => error.is_retryable(),
            Cause::Network(_) => true,
            _ => false,
        })
    }

    pub(crate) fn retry_class(&self) -> RetryClass {
        self.with_cause(|cause| match cause {
            Cause::Product(error) => match retry_class(error) {
                RetryClass::InspectErrno => RetryClass::Fatal,
                class => class,
            },
            Cause::Network(_) => RetryClass::Transient,
            Cause::Store { retry, .. } => retry,
            // Origin verification exhausted cache repair. Writer failures can
            // follow partial output; replaying that writer is not safe.
            Cause::OriginIntegrity { .. } | Cause::Io(_) | Cause::Other => RetryClass::Fatal,
        })
    }

    pub(super) fn details_json(&self) -> serde_json::Value {
        self.with_cause(|cause| match cause {
            Cause::Product(error) => error.details_json(),
            Cause::OriginIntegrity { path, source } => serde_json::json!({
                "path": path,
                "reason": source.to_string(),
                "origin": "object-store",
            }),
            Cause::Io(error) => serde_json::json!({ "message": error.to_string() }),
            Cause::Network(source) => {
                serde_json::json!({ "source": source.to_string() })
            }
            Cause::Store { display, .. } => serde_json::json!({ "source": display.to_string() }),
            Cause::Other => serde_json::json!({ "message": self.0.to_string() }),
        })
    }

    pub(super) fn hint(&self) -> Option<&'static str> {
        self.with_cause(|cause| match cause {
            Cause::Product(error) => error.hint(),
            Cause::Store { .. } => Some(super::STORAGE_HINT),
            _ => None,
        })
    }

    pub(super) fn docs_anchor(&self) -> Option<&'static str> {
        self.with_cause(|cause| match cause {
            Cause::Product(error) => error.docs_anchor(),
            Cause::Store { .. } => Some(super::STORAGE_DOCS_ANCHOR),
            _ => None,
        })
    }
}

impl fmt::Display for ReadFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.with_cause(|cause| match cause {
            Cause::Product(error) => error.fmt(f),
            Cause::OriginIntegrity { path, source } => write!(
                f,
                "origin object at {path} failed integrity verification [{}]: {source}",
                self.code()
            ),
            Cause::Io(error) => write!(f, "I/O error [{}]: {error}", self.code()),
            Cause::Network(source) => {
                write!(f, "network transient error [{}]: {source}", self.code())
            }
            Cause::Store { display, .. } => {
                write!(f, "object store error [{}]: {display}", self.code())
            }
            Cause::Other => write!(f, "{} [{}]", self.0, self.code()),
        })
    }
}

impl Error for ReadFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.0)
    }
}

#[cfg(test)]
#[path = "read_failure_tests.rs"]
mod tests;
