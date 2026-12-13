//! Retry policy for storage-domain operations.

use std::future::Future;
use std::io::ErrorKind;
use std::time::Duration;

use rand::Rng;
use tokio::time::sleep;

use crate::error::{Result, StorageError};

/// How aggressively to retry a fallible storage operation.
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    /// Maximum number of attempts including the first try.
    pub max_attempts: u32,
    /// Base delay used to compute exponential backoff.
    pub base: Duration,
    /// Upper bound on any single backoff delay.
    pub cap: Duration,
}

impl RetryPolicy {
    /// Default policy for transient storage errors.
    pub const DEFAULT: Self = Self {
        max_attempts: 5,
        base: Duration::from_millis(100),
        cap: Duration::from_secs(10),
    };

    /// Policy for state-dependent storage conflicts.
    pub const STATE_DEPENDENT: Self = Self {
        max_attempts: 10,
        base: Duration::from_millis(100),
        cap: Duration::from_secs(10),
    };
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// How the retry loop should handle a storage error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryClass {
    /// Retry with exponential backoff and jitter.
    Transient,
    /// Honor a retry hint as a lower bound before jitter.
    Throttled { retry_after: Option<Duration> },
    /// Re-read state and retry with the state-dependent attempt budget.
    StateDependent,
    /// Inspect the local errno and retry only interrupt-style failures.
    InspectErrno,
    /// Retry once to cover a transient corrupted read, then surface.
    FatalAfterOneRetry,
    /// No retry.
    Fatal,
}

/// Classifies a storage-domain error for retry.
#[must_use]
pub fn retry_class(err: &StorageError) -> RetryClass {
    match err {
        StorageError::NetworkTransient { .. } => RetryClass::Transient,
        StorageError::Throttled { retry_after, .. } => RetryClass::Throttled {
            retry_after: *retry_after,
        },
        StorageError::StateConflict { .. } => RetryClass::StateDependent,
        StorageError::Io { source } => {
            if matches!(
                source.kind(),
                ErrorKind::Interrupted | ErrorKind::WouldBlock
            ) {
                RetryClass::InspectErrno
            } else {
                RetryClass::Fatal
            }
        }
        StorageError::CorruptObject { .. } => RetryClass::FatalAfterOneRetry,
        StorageError::ObjectStore { source } => classify_object_store(source),
        StorageError::ReadRejected { .. }
        | StorageError::NotFound { .. }
        | StorageError::InvalidHash { .. }
        | StorageError::NotSupported { .. }
        | StorageError::UnsupportedProvider { .. }
        | StorageError::InvalidStaticEnvTarget { .. }
        | StorageError::StaticEnvProviderMismatch { .. }
        | StorageError::ProviderConfig { .. }
        | StorageError::InvalidObjectStoreUrl { .. }
        | StorageError::UrlStoreConfig { .. }
        | StorageError::AuthFailed { .. }
        | StorageError::AuthExpired { .. }
        | StorageError::NoCredentials
        | StorageError::Forbidden { .. }
        | StorageError::Cancelled
        | StorageError::MultipartJournal { .. }
        | StorageError::Internal(_) => RetryClass::Fatal,
    }
}

fn classify_object_store(err: &object_store::Error) -> RetryClass {
    if crate::read_rejection(err).is_some() {
        return RetryClass::Fatal;
    }
    match err {
        object_store::Error::Generic { source, .. } => source
            .downcast_ref::<StorageError>()
            .map_or(RetryClass::Transient, retry_class),
        object_store::Error::Precondition { .. } | object_store::Error::AlreadyExists { .. } => {
            RetryClass::StateDependent
        }
        _ => RetryClass::Fatal,
    }
}

/// Runs `op` with retries according to `policy`.
pub async fn retry<F, Fut, T>(policy: &RetryPolicy, op: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    retry_with_cancel(policy, None, op).await
}

pub(crate) async fn retry_with_cancel<F, Fut, T>(
    policy: &RetryPolicy,
    cancel: Option<&tokio_util::sync::CancellationToken>,
    mut op: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut attempt: u32 = 0;
    loop {
        if cancel.is_some_and(|cancel| cancel.is_cancelled()) {
            return Err(StorageError::Cancelled);
        }
        // The operation owns cleanup; cancellation may stop its network waits,
        // but must not drop file writes or other work requiring an explicit drain.
        let err = match op().await {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };

        let delay = match retry_class(&err) {
            RetryClass::Fatal => return Err(err),
            RetryClass::InspectErrno | RetryClass::Transient => {
                if attempt + 1 >= policy.max_attempts {
                    return Err(err);
                }
                backoff_delay(policy, attempt)
            }
            RetryClass::FatalAfterOneRetry => {
                if attempt >= 1 {
                    return Err(err);
                }
                small_jitter(policy.base)
            }
            RetryClass::Throttled { retry_after } => {
                if attempt + 1 >= policy.max_attempts {
                    return Err(err);
                }
                let jitter = backoff_delay(policy, attempt);
                match retry_after {
                    Some(retry_after) => retry_after.saturating_add(jitter),
                    None => jitter,
                }
            }
            RetryClass::StateDependent => {
                let budget = RetryPolicy::STATE_DEPENDENT.max_attempts;
                if attempt + 1 >= budget {
                    return Err(err);
                }
                small_jitter(policy.base)
            }
        };
        match cancel {
            Some(cancel) => tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(StorageError::Cancelled),
                () = sleep(delay) => {},
            },
            None => sleep(delay).await,
        }
        attempt += 1;
    }
}

fn backoff_delay(policy: &RetryPolicy, attempt: u32) -> Duration {
    let shift = 1u32.checked_shl(attempt).unwrap_or(u32::MAX);
    let exp = policy.base.saturating_mul(shift);
    let bound = exp.min(policy.cap);
    let bound_nanos = u64::try_from(bound.as_nanos()).unwrap_or(u64::MAX);
    if bound_nanos == 0 {
        return Duration::ZERO;
    }
    Duration::from_nanos(rand::rng().random_range(0..=bound_nanos))
}

fn small_jitter(base: Duration) -> Duration {
    let base_nanos = u64::try_from(base.as_nanos()).unwrap_or(u64::MAX);
    if base_nanos == 0 {
        return Duration::ZERO;
    }
    Duration::from_nanos(rand::rng().random_range(0..=base_nanos))
}

#[cfg(test)]
#[path = "retry_tests.rs"]
mod tests;
