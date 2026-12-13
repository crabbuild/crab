//! Background weighted-LRU evictor for cache storage management.
//!
//! Spawns a tokio task that periodically checks cache usage against the
//! high-water mark and evicts down to the low-water mark. The eviction
//! logic itself lives on [`CacheStore::evict_to_budget`] — this module
//! provides the background task wrapper.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use tracing::{debug, info, warn};

use crate::cache_store::CacheStore;

/// Handle for the background evictor task.
///
/// The task retains its own cache-store reference. Await
/// [`EvictorHandle::shutdown`] before releasing service ownership; dropping this
/// handle or external cache-store references does not stop the task.
pub struct EvictorHandle {
    /// Notify the evictor to run immediately (e.g. after a large write).
    notify: Arc<Notify>,
    shutdown_notify: Arc<Notify>,
    /// Join handle for the background task.
    join: tokio::task::JoinHandle<()>,
}

impl EvictorHandle {
    /// Signal the evictor to check immediately rather than waiting for the
    /// next poll interval.
    pub fn nudge(&self) {
        self.notify.notify_one();
    }

    /// Get a clone of the notify handle for sharing with other components.
    pub fn notify_handle(&self) -> Arc<Notify> {
        Arc::clone(&self.notify)
    }

    /// Stop polling and wait for any admitted blocking eviction to finish.
    pub async fn shutdown(self) {
        self.shutdown_notify.notify_one();
        let _ = self.join.await;
    }
}

/// Spawn the background evictor task.
///
/// The task wakes every `poll_interval` (or immediately when nudged) and
/// runs eviction if `current_bytes > max_bytes * high_water_ratio`.
pub fn start_evictor_task(
    cache_store: Arc<CacheStore>,
    high_water_ratio: f64,
    low_water_ratio: f64,
    poll_interval: Duration,
) -> EvictorHandle {
    let notify = Arc::new(Notify::new());
    let notify_clone = Arc::clone(&notify);
    let shutdown_notify = Arc::new(Notify::new());
    let shutdown_clone = Arc::clone(&shutdown_notify);

    let join = tokio::spawn(async move {
        info!(
            high_water_ratio,
            low_water_ratio,
            poll_secs = poll_interval.as_secs(),
            "evictor task started"
        );

        loop {
            tokio::select! {
                biased;
                () = shutdown_clone.notified() => break,
                () = tokio::time::sleep(poll_interval) => {}
                () = notify_clone.notified() => {}
            }

            let high_water = (cache_store.max_bytes() as f64 * high_water_ratio) as u64;
            let current = cache_store.current_bytes();

            if current <= high_water {
                debug!(
                    current,
                    high_water, "below high-water mark, skipping eviction"
                );
                continue;
            }

            debug!(
                current,
                high_water, "above high-water mark, running eviction"
            );

            // Disk and SQLite work can wait on locks. Keep it off async workers,
            // and retain its join handle so shutdown cannot detach a mutation.
            let store = Arc::clone(&cache_store);
            let eviction = tokio::task::spawn_blocking(move || {
                store.evict_to_budget(high_water_ratio, low_water_ratio)
            })
            .await;
            match eviction {
                Ok(Ok(stats)) => {
                    if stats.evicted_count > 0 {
                        info!(
                            evicted_count = stats.evicted_count,
                            evicted_bytes = stats.evicted_bytes,
                            current_bytes = cache_store.current_bytes(),
                            "eviction run complete"
                        );
                    }
                }
                Ok(Err(e)) => {
                    warn!(error = %e, "eviction run failed");
                }
                Err(e) => {
                    warn!(error = %e, "eviction worker failed");
                    break;
                }
            }
        }
    });

    EvictorHandle {
        notify,
        shutdown_notify,
        join,
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "test assertions")]
#[path = "evictor_tests.rs"]
mod tests;
