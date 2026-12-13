//! Co-access roll-up and prediction for speculative hydration.
//!
//! [`Predictor`] scans `access_events` for file pairs accessed within a
//! configurable time window, increments `co_access` counters for each
//! observed pair, and provides top-K prediction for likely next files.
//!
//! The roll-up runs as a debounced background task — spawned once on the
//! first filter-process call and persisting for the process lifetime.

use std::sync::Arc;

use tracing::{debug, info, warn};

use crate::core::error::CrabError;
use crate::speculation::access_db::AsyncAccessDb;

type Result<T> = std::result::Result<T, CrabError>;

/// Default co-access window in milliseconds (5 seconds).
pub const DEFAULT_WINDOW_MS: i64 = 5_000;

/// Default number of top co-accessed paths to return.
pub const DEFAULT_TOP_K: usize = 8;

/// Default minimum co-access count threshold.
pub const DEFAULT_MIN_COUNT: i64 = 3;

/// Default debounce interval for the background roll-up task (2 seconds).
pub const DEFAULT_DEBOUNCE_MS: u64 = 2_000;

/// Co-access roll-up and prediction engine.
///
/// Scans `access_events` for pairs of files accessed within `window_ms`
/// and maintains `co_access` counters. On prediction, returns the top-K
/// co-accessed paths above `min_count`.
pub struct Predictor {
    db: AsyncAccessDb,
    window_ms: i64,
    top_k: usize,
    min_count: i64,
}

impl Predictor {
    /// Create a new predictor with the given configuration.
    pub fn new(db: AsyncAccessDb, window_ms: i64, top_k: usize, min_count: i64) -> Self {
        Self {
            db,
            window_ms,
            top_k,
            min_count,
        }
    }

    /// Run the co-access roll-up: scan recent access events and update
    /// co_access counters for pairs within the window.
    ///
    /// Returns the number of pairs processed (upserted).
    pub async fn roll_up(&self) -> Result<u64> {
        let events = self.db.get_recent_events(self.window_ms).await?;

        if events.len() < 2 {
            debug!(
                event_count = events.len(),
                "roll_up: too few events to form pairs"
            );
            return Ok(0);
        }

        let mut pairs_processed: u64 = 0;

        // For each pair (i, j) where i < j and both are within the window,
        // record a co-access edge from events[i] → events[j].
        for i in 0..events.len() {
            for j in (i + 1)..events.len() {
                let a = &events[i];
                let b = &events[j];

                // Skip self-pairs.
                if a.path == b.path {
                    continue;
                }

                // Only pair events within the window of each other.
                let delta = b.ts_ms.saturating_sub(a.ts_ms);
                if delta > self.window_ms {
                    break;
                }

                // Use the later timestamp for the co-access edge.
                self.db
                    .upsert_co_access(a.path.clone(), b.path.clone(), b.ts_ms)
                    .await?;
                pairs_processed += 1;
            }
        }

        debug!(
            pairs_processed,
            event_count = events.len(),
            "roll_up complete"
        );
        Ok(pairs_processed)
    }

    /// Predict which files are likely to be accessed next given path A.
    ///
    /// Returns top-K co-accessed paths above `min_count` threshold,
    /// ordered by descending co-access count.
    pub async fn predict(&self, path: &str) -> Result<Vec<String>> {
        let neighbors = self
            .db
            .top_k(path.to_owned(), self.top_k, self.min_count)
            .await?;

        debug!(
            path,
            neighbor_count = neighbors.len(),
            "prediction complete"
        );
        Ok(neighbors)
    }

    /// Spawn a debounced background roll-up task that runs periodically.
    ///
    /// The task runs `roll_up` at `debounce_ms` intervals. It persists
    /// for the process lifetime (or until the returned handle is aborted).
    pub fn spawn_background_rollup(
        self: Arc<Self>,
        debounce_ms: u64,
    ) -> tokio::task::JoinHandle<()> {
        info!(debounce_ms, "spawning background co-access roll-up task");

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_millis(debounce_ms));

            // The first tick completes immediately; consume it so the
            // first real roll-up happens after one debounce period.
            interval.tick().await;

            loop {
                interval.tick().await;

                match self.roll_up().await {
                    Ok(pairs) => {
                        if pairs > 0 {
                            debug!(pairs, "background roll-up processed pairs");
                        }
                    }
                    Err(e) => {
                        warn!(error = %e, "background roll-up failed; will retry next interval");
                    }
                }
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "predictor_tests.rs"]
mod tests;
