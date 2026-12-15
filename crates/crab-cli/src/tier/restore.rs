//! Restore orchestrator for archive-class objects.
//!
//! [`RestoreOrchestrator`] manages the lifecycle of archive restore
//! requests across providers. It implements a per-object state machine:
//!
//! ```text
//! initial → query state()
//!   Ready           → return Ready
//!   InProgress      → poll loop (exponential backoff with full jitter)
//!   NotRequested    → issue restore(); transition to InProgress → poll
//!   Failed          → if retryable && budget left, retry; else propagate
//! ```
//!
//! Concurrency is bounded by a [`tokio::sync::Semaphore`]. Active
//! restores are tracked in a [`DashMap`] so that dropping a future
//! mid-poll does NOT cancel the provider-side restore — the next
//! `ensure_warm` call observes `InProgress` and resumes polling.

use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use rand::Rng;
use tokio::sync::Semaphore;
use tokio::time::sleep;

use crate::core::error::{CrabError, Result};
use crate::tier::provider::{
    ObjectPath, RestoreBackend, RestoreHandle, RestoreState, RestoreTier, StorageClass,
};

// ── Backoff constants ───────────────────────────────────────────────

/// Initial poll interval for the exponential backoff.
const BACKOFF_INITIAL: Duration = Duration::from_secs(30);

/// Multiplier applied to the backoff interval on each poll iteration.
/// Stored as a rational (3/2) to avoid floating-point in duration math.
const BACKOFF_MULTIPLIER_NUM: u32 = 3;
const BACKOFF_MULTIPLIER_DEN: u32 = 2;

/// Maximum poll interval (cap).
const BACKOFF_CAP: Duration = Duration::from_secs(600);

/// Maximum number of retry attempts for retryable `Failed` states.
const MAX_RETRIES: u32 = 3;

// ── RestoreOrchestrator ─────────────────────────────────────────────

/// Orchestrates archive-class restore requests with concurrency
/// limiting, exponential backoff polling, and drop-safe tracking.
pub struct RestoreOrchestrator {
    backend: Arc<dyn RestoreBackend>,
    semaphore: Arc<Semaphore>,
    active: DashMap<String, RestoreHandle>,
    timeout: Duration,
    options: RestoreOptions,
}

/// Per-request archive restore options.
#[derive(Debug, Clone, Copy)]
pub struct RestoreOptions {
    /// Provider restore speed tier.
    pub tier: RestoreTier,
    /// How long the temporary restored copy should remain readable.
    pub duration: Duration,
}

impl Default for RestoreOptions {
    fn default() -> Self {
        Self {
            tier: RestoreTier::Standard,
            duration: Duration::from_secs(7 * 86_400),
        }
    }
}

impl RestoreOrchestrator {
    /// Create a new orchestrator.
    ///
    /// `max_concurrency` bounds the number of concurrent restore
    /// submissions via a semaphore. `timeout` is the maximum wall-clock
    /// time to wait for a single object's restore to complete.
    pub fn new(backend: Arc<dyn RestoreBackend>, max_concurrency: u32, timeout: Duration) -> Self {
        Self::with_options(backend, max_concurrency, timeout, RestoreOptions::default())
    }

    /// Create a new orchestrator with explicit restore options.
    pub fn with_options(
        backend: Arc<dyn RestoreBackend>,
        max_concurrency: u32,
        timeout: Duration,
        options: RestoreOptions,
    ) -> Self {
        Self {
            backend,
            semaphore: Arc::new(Semaphore::new(max_concurrency as usize)),
            active: DashMap::new(),
            timeout,
            options,
        }
    }

    /// Ensure the object at `path` is warm (readable).
    ///
    /// Implements the per-object state machine described in the module
    /// docs. Returns `RestoreState::Ready` on success, or propagates
    /// a non-retryable error.
    pub async fn ensure_warm(&self, path: &ObjectPath) -> Result<RestoreState> {
        #[cfg(feature = "otlp")]
        let _span = tracing::info_span!(
            "tier.restore",
            object_path = %path,
        )
        .entered();

        let deadline = tokio::time::Instant::now() + self.timeout;
        let mut retries: u32 = 0;

        loop {
            let state = self.backend.state(path).await?;

            match state {
                RestoreState::Ready => {
                    self.active.remove(path);
                    return Ok(RestoreState::Ready);
                }

                RestoreState::InProgress { .. } => {
                    return self.poll_until_ready(path, deadline).await;
                }

                RestoreState::NotRequested => {
                    self.issue_restore(path).await?;
                    return self.poll_until_ready(path, deadline).await;
                }

                RestoreState::Failed { retryable, reason } => {
                    if retryable && retries < MAX_RETRIES {
                        retries += 1;
                        self.issue_restore(path).await?;
                        // Loop back to poll — poll_until_ready may
                        // return a retryable Failed, which re-enters
                        // this loop.
                        match self.poll_until_ready(path, deadline).await? {
                            RestoreState::Ready => return Ok(RestoreState::Ready),
                            // poll_until_ready returned a retryable
                            // failure; continue the outer retry loop.
                            other => {
                                if let RestoreState::Failed {
                                    retryable: false, ..
                                } = &other
                                {
                                    return Ok(other);
                                }
                                // Retryable failure — loop again.
                                continue;
                            }
                        }
                    }

                    return Err(CrabError::ArchiveRestoreRequired {
                        xorb: path.clone(),
                        class: String::new(),
                        estimated_eta: Some(reason),
                    });
                }
            }
        }
    }

    /// Submit restores for multiple paths under the concurrency cap.
    ///
    /// Each path is processed concurrently; the semaphore inside
    /// `issue_restore` bounds the number of concurrent provider-side
    /// restore submissions.
    pub async fn ensure_warm_batch(&self, paths: &[ObjectPath]) -> Result<Vec<RestoreState>> {
        futures_util::future::try_join_all(paths.iter().map(|path| self.ensure_warm(path))).await
    }

    /// Acquire a semaphore permit, issue the restore, and track it in
    /// the active map for drop-safety.
    async fn issue_restore(&self, path: &ObjectPath) -> Result<()> {
        match self.active.entry(path.clone()) {
            dashmap::mapref::entry::Entry::Occupied(_) => return Ok(()),
            dashmap::mapref::entry::Entry::Vacant(slot) => {
                slot.insert(RestoreHandle {
                    id: "pending".into(),
                });
            }
        }

        let _permit = self.semaphore.acquire().await.map_err(|_| {
            self.active.remove(path);
            CrabError::Internal("restore semaphore closed".into())
        })?;

        let restore_result = self
            .backend
            .restore(path, self.options.tier, self.options.duration)
            .await;

        let handle = match restore_result {
            Ok(handle) => handle,
            Err(err) => {
                self.active.remove(path);
                return Err(err);
            }
        };

        // Track the active restore so drop-safety is maintained:
        // even if the caller drops this future, the DashMap entry
        // persists and the next ensure_warm call sees InProgress.
        self.active.insert(path.clone(), handle);
        Ok(())
    }

    /// Poll the backend until the object is `Ready` or the deadline
    /// expires.
    ///
    /// Uses exponential backoff: 30s initial, 1.5× multiplier, 10min
    /// cap, full jitter.
    async fn poll_until_ready(
        &self,
        path: &ObjectPath,
        deadline: tokio::time::Instant,
    ) -> Result<RestoreState> {
        let mut interval = BACKOFF_INITIAL;

        loop {
            if tokio::time::Instant::now() >= deadline {
                return Err(CrabError::ArchiveRestoreTimeout {
                    xorb: path.clone(),
                    class: String::new(),
                    elapsed_secs: self.timeout.as_secs(),
                });
            }

            // Full jitter: sleep a random duration in [0, interval].
            let jittered = full_jitter(interval);
            sleep(jittered).await;

            let state = self.backend.state(path).await?;

            match state {
                RestoreState::Ready => {
                    self.active.remove(path);
                    return Ok(RestoreState::Ready);
                }
                RestoreState::InProgress { .. } => {
                    interval = advance_backoff(interval);
                }
                RestoreState::NotRequested => {
                    // Unexpected: the restore may have expired or been
                    // cancelled provider-side. Return so the caller's
                    // state machine can re-issue.
                    return Ok(RestoreState::NotRequested);
                }
                RestoreState::Failed { retryable, reason } => {
                    // Surface to the caller's retry loop.
                    return Ok(RestoreState::Failed { retryable, reason });
                }
            }
        }
    }
}

/// Validate that a restore tier is supported for the given storage class.
///
/// Returns `Ok(())` if the tier is in the backend's supported list for
/// the class, or `RestoreTierUnsupported` otherwise.
pub fn validate_restore_tier(
    backend: &dyn RestoreBackend,
    class: &StorageClass,
    tier: RestoreTier,
) -> Result<()> {
    let supported = backend.supported_tiers(class);
    if supported.contains(&tier) {
        Ok(())
    } else {
        Err(CrabError::RestoreTierUnsupported {
            tier: format!("{tier:?}"),
            class: format!("{class:?}"),
            supported: supported.iter().map(|t| format!("{t:?}")).collect(),
        })
    }
}

/// Full jitter: uniform random in `[0, interval]`.
fn full_jitter(interval: Duration) -> Duration {
    let nanos = u64::try_from(interval.as_nanos()).unwrap_or(u64::MAX);
    if nanos == 0 {
        return Duration::ZERO;
    }
    let pick = rand::rng().random_range(0..=nanos);
    Duration::from_nanos(pick)
}

/// Advance the backoff interval: `min(cap, interval * 3/2)`.
fn advance_backoff(current: Duration) -> Duration {
    let next = current
        .saturating_mul(BACKOFF_MULTIPLIER_NUM)
        .checked_div(BACKOFF_MULTIPLIER_DEN)
        .unwrap_or(current);
    next.min(BACKOFF_CAP)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]
#[path = "restore_tests.rs"]
mod tests;
