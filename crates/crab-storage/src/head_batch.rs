//! Batched resume check: determines which xorbs already exist on the remote.
//!
//! For small batches (below `HeadBatchConfig::threshold`), individual HEAD
//! requests are issued per xorb. For larger batches, xorbs are partitioned
//! by their 2-hex prefix and parallel LIST requests are used instead,
//! intersecting the results with the planned set.
//!
//! If the backend does not support LIST (returns `NotSupported`), the
//! implementation falls back to per-xorb HEADs and logs a one-time warning.
//!
//! Transient errors (5xx, timeouts) are retried according to
//! [`HeadBatchConfig::max_retries`]. After retries are exhausted, the
//! affected xorbs are conservatively treated as not-existing, which
//! causes them to be uploaded. Uploading a xorb that already exists is
//! safe (CAS keyed on content hash); failing to upload a genuinely
//! missing xorb is not, so we always err on the side of re-upload.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::Semaphore;

use crate::error::{Result, StorageError};
use crate::retry::{RetryClass, RetryPolicy, retry, retry_class};

/// Abstraction over the object store for head-batch operations.
///
/// Allows the head-batch logic to be tested independently of the full
/// `Store` implementation.
pub trait HeadBatchStore: Send + Sync {
    /// Returns `true` if the xorb identified by `hash` exists on the remote.
    fn head_exists(&self, hash: &str) -> impl Future<Output = Result<bool>> + Send;

    /// Lists all xorb hashes under the given 2-hex prefix.
    ///
    /// Returns `Err(StorageError::NotSupported)` if the backend
    /// does not support listing.
    fn list_prefix(&self, prefix: &str) -> impl Future<Output = Result<Vec<String>>> + Send;
}

/// Configuration for the batched HEAD resume check.
#[derive(Debug, Clone)]
pub struct HeadBatchConfig {
    /// Below this count, use per-xorb HEADs; at or above, use prefix LIST.
    pub threshold: usize,
    /// Maximum number of concurrent HEAD or LIST requests in flight.
    pub concurrency: usize,
    /// Maximum attempts (including the first) for a single HEAD or LIST
    /// request before the xorb is conservatively treated as needing upload.
    ///
    /// Mirrors `Config::max_retries`; defaults to 5.
    pub max_retries: u32,
}

impl Default for HeadBatchConfig {
    fn default() -> Self {
        Self {
            threshold: 32,
            concurrency: 64,
            max_retries: 5,
        }
    }
}

impl HeadBatchConfig {
    /// Build the [`RetryPolicy`] used when retrying individual HEAD or
    /// LIST calls. Uses `max_retries` for the attempt budget and the
    /// `DEFAULT` backoff shape (100 ms base, 10 s cap).
    fn retry_policy(&self) -> RetryPolicy {
        RetryPolicy {
            max_attempts: self.max_retries.max(1),
            base: Duration::from_millis(100),
            cap: Duration::from_secs(10),
        }
    }
}

/// Result of a batched HEAD resume check.
///
/// `existing` is the set of planned xorbs confirmed present on the remote.
/// `head_check_errors` counts HEAD/LIST requests that exhausted retries
/// on a transient error — those xorbs are *not* in `existing` and will be
/// re-uploaded conservatively. For the LIST path, a single exhausted
/// prefix counts as one error regardless of how many xorbs it covered.
#[derive(Debug, Clone, Default)]
pub struct HeadBatchOutcome {
    /// Planned xorbs confirmed to exist on the remote.
    pub existing: HashSet<String>,
    /// Number of HEAD or LIST requests that exhausted retries on transient
    /// errors and were treated as "unknown → upload".
    pub head_check_errors: u64,
}

/// Returns the set of `xorb_hashes` that already exist on the remote,
/// along with a count of transient failures encountered.
///
/// Dispatches to per-xorb HEADs or prefix-partitioned LISTs based on
/// `config.threshold`. In both paths, in-flight requests are bounded by
/// `config.concurrency`, and each individual HEAD/LIST is retried up
/// to `config.max_retries` on transient failures.
///
/// Xorbs whose HEAD/LIST exhausts retries with a transient error are
/// conservatively excluded from the returned set, causing them to be
/// uploaded; each such request bumps `HeadBatchOutcome::head_check_errors`.
/// Only genuinely fatal errors (auth, config) propagate.
pub async fn head_batch(
    xorb_hashes: &[String],
    store: &(impl HeadBatchStore + ?Sized),
    config: &HeadBatchConfig,
) -> Result<HeadBatchOutcome> {
    if xorb_hashes.is_empty() {
        return Ok(HeadBatchOutcome::default());
    }
    validate_hashes(xorb_hashes)?;

    // Semaphore::new panics on zero permits; clamp to at least 1.
    let permits = config.concurrency.max(1);
    let sem = Arc::new(Semaphore::new(permits));
    let policy = config.retry_policy();

    if xorb_hashes.len() < config.threshold {
        head_batch_point(xorb_hashes, store, &sem, &policy).await
    } else {
        let fell_back = AtomicBool::new(false);
        match head_batch_list(xorb_hashes, store, &sem, &policy, &fell_back).await {
            Ok(outcome) => Ok(outcome),
            Err(_) if fell_back.load(Ordering::Relaxed) => {
                // LIST was not supported; fall back to per-xorb HEADs.
                head_batch_point(xorb_hashes, store, &sem, &policy).await
            }
            Err(e) => Err(e),
        }
    }
}

/// Per-xorb HEAD path: issue one HEAD per hash, collect those that exist.
///
/// Each HEAD is retried up to `policy.max_attempts` on transient errors.
/// If retries are exhausted with a transient error, the xorb is omitted
/// from the result (treated as not-existing → will be uploaded). Only
/// fatal errors propagate.
async fn head_batch_point(
    xorb_hashes: &[String],
    store: &(impl HeadBatchStore + ?Sized),
    sem: &Arc<Semaphore>,
    policy: &RetryPolicy,
) -> Result<HeadBatchOutcome> {
    let mut outcome = HeadBatchOutcome::default();
    // Issue HEADs concurrently, bounded by the shared semaphore.
    let futures: Vec<_> = xorb_hashes
        .iter()
        .map(|hash| {
            let sem = sem.clone();
            async move {
                // acquire_owned cannot fail because we never close the semaphore.
                let _permit = match sem.acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => {
                        return (
                            hash.clone(),
                            Err(StorageError::Internal(
                                "head_batch semaphore closed".to_owned(),
                            )),
                        );
                    }
                };
                let result = retry(policy, || store.head_exists(hash)).await;
                (hash.clone(), result)
            }
        })
        .collect();

    let results = futures_util::future::join_all(futures).await;
    for (hash, result) in results {
        match result {
            Ok(true) => {
                outcome.existing.insert(hash);
            }
            // NotFound is expected for missing xorbs.
            Ok(false) | Err(StorageError::NotFound { .. }) => {}
            Err(e) if is_retryable(&e) => {
                // Transient failure after retries exhausted: conservatively
                // treat the xorb as not-existing so it gets uploaded.
                outcome.head_check_errors += 1;
                tracing::warn!(
                    xorb_hash = %hash,
                    error = %e,
                    "HEAD exhausted retries on transient error, will upload conservatively"
                );
            }
            Err(e) => return Err(e),
        }
    }
    Ok(outcome)
}

/// Prefix-partitioned LIST path: group by 2-hex prefix, issue parallel LISTs,
/// intersect with the planned set.
///
/// Each LIST is retried up to `policy.max_attempts` on transient errors.
/// If retries are exhausted for a prefix with a transient error, that
/// prefix contributes nothing to the result set — its xorbs will be
/// uploaded conservatively rather than skipped.
async fn head_batch_list(
    xorb_hashes: &[String],
    store: &(impl HeadBatchStore + ?Sized),
    sem: &Arc<Semaphore>,
    policy: &RetryPolicy,
    fell_back: &AtomicBool,
) -> Result<HeadBatchOutcome> {
    // Build a lookup set for fast intersection.
    let planned: HashSet<String> = xorb_hashes.iter().cloned().collect();

    // Partition by 2-hex prefix (first byte of the hash).
    let mut prefix_groups: HashMap<String, Vec<String>> = HashMap::new();
    for hash in xorb_hashes {
        let prefix = hex_prefix(hash);
        prefix_groups.entry(prefix).or_default().push(hash.clone());
    }

    // Issue one LIST per unique prefix, concurrently, bounded by the shared
    // semaphore.
    let futures: Vec<_> = prefix_groups
        .keys()
        .map(|prefix| {
            let prefix = prefix.clone();
            let sem = sem.clone();
            async move {
                let _permit = match sem.acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => {
                        return (
                            prefix.clone(),
                            Err(StorageError::Internal(
                                "head_batch semaphore closed".to_owned(),
                            )),
                        );
                    }
                };
                let result = retry(policy, || store.list_prefix(&prefix)).await;
                (prefix.clone(), result)
            }
        })
        .collect();

    let results = futures_util::future::join_all(futures).await;

    let mut outcome = HeadBatchOutcome::default();
    for (prefix, result) in results {
        match result {
            Ok(remote_hashes) => {
                for rh in remote_hashes {
                    if planned.contains(&rh) {
                        outcome.existing.insert(rh);
                    }
                }
            }
            Err(StorageError::NotSupported { .. }) => {
                tracing::warn!(
                    prefix = %prefix,
                    "LIST not supported by backend, falling back to per-xorb HEADs"
                );
                fell_back.store(true, Ordering::Relaxed);
                return Err(StorageError::Internal("list not supported".to_owned()));
            }
            Err(e) if is_retryable(&e) => {
                // Transient failure after retries exhausted: contribute
                // nothing for this prefix → its xorbs upload conservatively.
                // A single exhausted prefix counts as one error regardless
                // of how many planned xorbs it covered; the caller uses
                // this as a coarse "something went wrong" signal.
                outcome.head_check_errors += 1;
                tracing::warn!(
                    prefix = %prefix,
                    error = %e,
                    "LIST exhausted retries on transient error, will upload prefix conservatively"
                );
            }
            Err(e) => return Err(e),
        }
    }

    Ok(outcome)
}

/// Extracts the 2-hex-character prefix from a hash string.
fn hex_prefix(hash: &str) -> String {
    hash.chars().take(2).collect()
}

fn validate_hashes(xorb_hashes: &[String]) -> Result<()> {
    for hash in xorb_hashes {
        if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(StorageError::InvalidHash { hash: hash.clone() });
        }
    }
    Ok(())
}

/// Whether an error is the kind we conservatively treat as
/// "xorb unknown → upload" after retries are exhausted.
///
/// Retryable classes (`Transient`, `Throttled`, `StateDependent`,
/// `InspectErrno`) mean the HEAD/LIST couldn't reach a definitive answer.
/// Genuine fatals (auth, config, cancellation) are surfaced instead.
fn is_retryable(err: &StorageError) -> bool {
    !matches!(retry_class(err), RetryClass::Fatal)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]
#[path = "head_batch_tests.rs"]
mod tests;
