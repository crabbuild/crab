//! Maps `object_store::Error` variants to storage-domain errors.

use crate::error::StorageError;

/// Classifies an `object_store::Error` into an auth-specific storage error.
///
/// Returns `None` for errors that are not auth-related. Callers that want
/// auth failures to bypass generic retry handling should call this before
/// falling through to [`map_object_store_error`].
#[must_use]
pub fn classify_auth_error(err: &object_store::Error) -> Option<StorageError> {
    if crate::read_rejection(err).is_some() {
        return None;
    }
    match err {
        object_store::Error::PermissionDenied { path, .. } => {
            Some(StorageError::AuthFailed { path: path.clone() })
        }

        object_store::Error::Unauthenticated { .. } => Some(StorageError::NoCredentials),

        object_store::Error::Generic { source, .. } => {
            let lower = source.to_string().to_lowercase();
            if lower.contains("expired") && lower.contains("token") {
                Some(StorageError::AuthExpired {
                    path: String::new(),
                })
            } else {
                None
            }
        }

        _ => None,
    }
}

/// Classifies an `object_store::Error` into a storage-domain error.
///
/// Variants with an embedded path use that path. The caller-supplied `path`
/// currently adds no context to variants without one. Generic throttling is
/// detected from display text; other generic failures become network errors.
/// This mapping does not run [`classify_auth_error`].
#[must_use]
pub fn map_object_store_error(err: object_store::Error, path: &str) -> StorageError {
    // Wrappers retain typed storage failures; admission rejection must never be
    // mistaken for a transient provider error and retried.
    let err = match err {
        object_store::Error::Generic { store, source } => match source.downcast::<StorageError>() {
            Ok(error) => return *error,
            Err(source) => object_store::Error::Generic { store, source },
        },
        object_store::Error::NotSupported { source } => match source.downcast::<StorageError>() {
            Ok(error) => return *error,
            Err(source) => object_store::Error::NotSupported { source },
        },
        other => other,
    };
    if crate::read_rejection(&err).is_some() {
        return StorageError::ReadRejected {
            source: Box::new(err),
        };
    }
    match err {
        object_store::Error::Precondition { path: p, .. }
        | object_store::Error::AlreadyExists { path: p, .. } => {
            StorageError::StateConflict { path: p }
        }

        object_store::Error::NotFound { path: p, .. } => StorageError::NotFound { path: p },

        object_store::Error::PermissionDenied { path: p, .. } => {
            StorageError::Forbidden { path: p }
        }

        object_store::Error::Unauthenticated { .. } => StorageError::NoCredentials,

        err @ object_store::Error::Generic { .. } => {
            let msg = err.to_string().to_lowercase();
            if msg.contains("<code>expiredtoken</code>") {
                // S3's expired-token response can echo the credential in its
                // body. Keep the typed error without retaining that response.
                StorageError::AuthExpired {
                    path: path.to_owned(),
                }
            } else if is_throttling_message(&msg) {
                StorageError::Throttled {
                    retry_after: None,
                    source: Some(err),
                }
            } else {
                StorageError::NetworkTransient { source: err }
            }
        }

        err @ object_store::Error::NotSupported { .. } => {
            StorageError::NotSupported { source: err }
        }

        err => {
            let _ = path;
            StorageError::ObjectStore { source: err }
        }
    }
}

pub(crate) fn is_throttling_message(message: &str) -> bool {
    message.contains("throttl")
        || message.contains("slowdown")
        || message.contains("slow down")
        || message.contains(" 429")
        || message.contains("too many requests")
        || message.contains(" 503")
        || message.contains("service unavailable")
}

#[cfg(test)]
#[expect(clippy::panic, clippy::expect_used, reason = "test assertions")]
#[path = "error_map_tests.rs"]
mod tests;
