//! Background speculative hydration launcher.
//!
//! [`SpeculativeDriver`] queries a [`Predictor`] for likely-next files
//! and spawns background hydrate tasks, capped by a tokio semaphore so
//! speculative work never starves foreground requests.
//!
//! The actual hydration callback is injected as a trait object
//! ([`HydrateFn`]) so the driver is testable without real S3 access.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tokio::sync::{Mutex, Semaphore};
use tracing::{debug, warn};

use crate::core::error::CrabError;
use crate::core::metrics::Metrics;
use crate::speculation::predictor::Predictor;

type Result<T> = std::result::Result<T, CrabError>;

/// Default number of concurrent speculative hydrations.
pub const DEFAULT_SPECULATIVE_CONCURRENCY: usize = 2;

/// Async hydration callback.
///
/// Accepts a path and returns a future that completes when the file is
/// hydrated. Boxed so the driver can store it as a trait object.
pub trait HydrateFn: Send + Sync + 'static {
    fn hydrate(&self, path: String) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'static>>;
}

/// Blanket impl: any `Fn(String) -> Future<Output = Result<()>>` works.
impl<F, Fut> HydrateFn for F
where
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    fn hydrate(&self, path: String) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'static>> {
        Box::pin((self)(path))
    }
}

/// Background speculative hydration driver.
///
/// Holds a predictor, a semaphore for concurrency control, and a set of
/// in-flight paths to avoid duplicate launches.
pub struct SpeculativeDriver {
    predictor: Arc<Predictor>,
    semaphore: Arc<Semaphore>,
    in_flight: Arc<Mutex<HashSet<String>>>,
    hydrate_fn: Arc<dyn HydrateFn>,
    /// Callback to check whether a path is already hydrated on disk.
    is_hydrated_fn: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// Optional callback that returns `true` when the chunk cache is
    /// under pressure (≥80% full). When set and returning `true`, all
    /// speculative hydrations are skipped to avoid evicting useful
    /// cached data.
    cache_pressure_fn: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// Paths that have been speculatively hydrated in this session.
    /// Used to detect speculation hits when a user later explicitly
    /// opens one of these files.
    speculatively_hydrated: Arc<Mutex<HashSet<String>>>,
    /// Shared metrics counters for observability.
    metrics: Option<Arc<Metrics>>,
}

impl SpeculativeDriver {
    /// Create a new driver.
    ///
    /// `concurrency` controls the maximum number of simultaneous
    /// speculative hydrations (maps to `[hydrate].speculative_concurrency`).
    ///
    /// `cache_pressure_fn`, when provided, is called before launching
    /// any speculative hydrations. If it returns `true` (cache ≥80%
    /// full), all predictions are skipped for that invocation.
    pub fn new(
        predictor: Arc<Predictor>,
        concurrency: usize,
        hydrate_fn: Arc<dyn HydrateFn>,
        is_hydrated_fn: Arc<dyn Fn(&str) -> bool + Send + Sync>,
        cache_pressure_fn: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    ) -> Self {
        Self {
            predictor,
            semaphore: Arc::new(Semaphore::new(concurrency)),
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            hydrate_fn,
            is_hydrated_fn,
            cache_pressure_fn,
            speculatively_hydrated: Arc::new(Mutex::new(HashSet::new())),
            metrics: None,
        }
    }

    /// Create a new driver with metrics support.
    ///
    /// Same as [`new`](Self::new) but attaches shared metrics counters
    /// for `speculation_hydrates_total`, `speculation_hits_total`, and
    /// `speculation_evictions_total`.
    pub fn with_metrics(
        predictor: Arc<Predictor>,
        concurrency: usize,
        hydrate_fn: Arc<dyn HydrateFn>,
        is_hydrated_fn: Arc<dyn Fn(&str) -> bool + Send + Sync>,
        cache_pressure_fn: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
        metrics: Arc<Metrics>,
    ) -> Self {
        Self {
            predictor,
            semaphore: Arc::new(Semaphore::new(concurrency)),
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            hydrate_fn,
            is_hydrated_fn,
            cache_pressure_fn,
            speculatively_hydrated: Arc::new(Mutex::new(HashSet::new())),
            metrics: Some(metrics),
        }
    }

    /// Launch speculative hydrations for predicted neighbors of `path`.
    ///
    /// Returns immediately — background tasks are spawned via
    /// `tokio::spawn`. If the semaphore is full, predictions are
    /// skipped. If the predictor returns an error, it is logged and
    /// swallowed so the foreground request is never blocked.
    ///
    /// When a `cache_pressure_fn` is set and returns `true`, all
    /// predictions are skipped to avoid evicting useful cached data.
    pub async fn launch_speculative(&self, path: &str) {
        // Check cache pressure before doing any work.
        if let Some(ref pressure_fn) = self.cache_pressure_fn {
            if pressure_fn() {
                debug!(path, "cache under pressure, skipping speculation");
                if let Some(ref m) = self.metrics {
                    m.inc_speculation_evictions_total();
                }
                return;
            }
        }

        let neighbors = match self.predictor.predict(path).await {
            Ok(n) => n,
            Err(e) => {
                warn!(path, error = %e, "speculation prediction failed");
                return;
            }
        };

        if neighbors.is_empty() {
            debug!(path, "no speculative neighbors predicted");
            return;
        }

        debug!(
            path,
            neighbor_count = neighbors.len(),
            "launching speculative hydrations"
        );

        for neighbor in neighbors {
            // Skip already-hydrated files.
            if (self.is_hydrated_fn)(&neighbor) {
                debug!(path = %neighbor, "already hydrated, skipping speculation");
                continue;
            }

            // Skip if already in-flight.
            {
                let mut guard = self.in_flight.lock().await;
                if guard.contains(&neighbor) {
                    debug!(path = %neighbor, "already in-flight, skipping speculation");
                    continue;
                }
                guard.insert(neighbor.clone());
            }

            // Non-blocking semaphore acquire — skip if all permits taken.
            let Ok(permit) = self.semaphore.clone().try_acquire_owned() else {
                debug!(
                    path = %neighbor,
                    "semaphore full, skipping speculative hydration"
                );
                // Remove from in-flight since we won't actually launch.
                let mut guard = self.in_flight.lock().await;
                guard.remove(&neighbor);
                continue;
            };

            let hydrate_fn = Arc::clone(&self.hydrate_fn);
            let in_flight = Arc::clone(&self.in_flight);
            let speculatively_hydrated = Arc::clone(&self.speculatively_hydrated);
            let metrics = self.metrics.clone();
            let neighbor_clone = neighbor.clone();

            // Count every spawned speculative hydration.
            if let Some(ref m) = self.metrics {
                m.inc_speculation_hydrates_total();
            }

            tokio::spawn(async move {
                // Hold the permit for the duration of the hydration.
                let _permit = permit;

                match hydrate_fn.hydrate(neighbor_clone.clone()).await {
                    Ok(()) => {
                        debug!(path = %neighbor_clone, "speculative hydration complete");
                        // Track successfully hydrated paths for hit detection.
                        speculatively_hydrated
                            .lock()
                            .await
                            .insert(neighbor_clone.clone());
                    }
                    Err(e) => {
                        warn!(path = %neighbor_clone, error = %e, "speculative hydration failed");
                    }
                }

                // Remove from in-flight set when done.
                let mut guard = in_flight.lock().await;
                guard.remove(&neighbor_clone);

                // Prevent unused-variable warning when metrics are not wired.
                drop(metrics);
            });
        }
    }

    /// Number of currently in-flight speculative hydrations.
    ///
    /// Useful for metrics and testing.
    pub async fn in_flight_count(&self) -> usize {
        self.in_flight.lock().await.len()
    }

    /// Check whether `path` was speculatively hydrated and record a hit
    /// if so.
    ///
    /// Returns `true` when the path was in the speculatively-hydrated
    /// set (and the hit counter was bumped). The path is removed from
    /// the set so each file counts as at most one hit.
    pub async fn record_hit_if_speculative(&self, path: &str) -> bool {
        let removed = self.speculatively_hydrated.lock().await.remove(path);
        if removed {
            if let Some(ref m) = self.metrics {
                m.inc_speculation_hits_total();
            }
        }
        removed
    }

    /// Number of paths currently tracked as speculatively hydrated.
    ///
    /// Useful for testing.
    pub async fn speculatively_hydrated_count(&self) -> usize {
        self.speculatively_hydrated.lock().await.len()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "driver_tests.rs"]
mod tests;
