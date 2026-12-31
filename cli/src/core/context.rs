//! Application-wide context threaded through the call graph.
//!
//! `AppContext` is the single struct that carries configuration and shared
//! state into every subsystem. It is cheaply cloneable (`Arc`-backed
//! internals) so async tasks can hold their own handle.

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::config::{Config, EngineConfig};
use super::error::{CrabError, Result};
use super::metrics::Metrics;

/// Shared application context passed through the entire call graph.
///
/// Cheap to clone — all interior data is behind `Arc`. Construct via
/// [`AppContext::new`] at startup and hand a clone to each subsystem.
#[derive(Debug, Clone)]
pub struct AppContext {
    inner: Arc<AppContextInner>,
}

#[derive(Debug)]
struct AppContextInner {
    config: Config,
    metrics: Arc<Metrics>,
    cancel: CancellationToken,
}

impl AppContext {
    /// Build a new context from the resolved configuration and a
    /// cancellation token (created in `main()` and wired to the signal
    /// handler).
    #[must_use]
    pub fn new(config: Config, cancel: CancellationToken) -> Self {
        Self {
            inner: Arc::new(AppContextInner {
                config,
                metrics: Arc::new(Metrics::new()),
                cancel,
            }),
        }
    }

    /// Full resolved configuration for the current session.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.inner.config
    }

    /// Performance configuration for the current session.
    ///
    /// Shorthand for `self.config().perf` — keeps existing call sites
    /// working without a two-level dereference.
    #[must_use]
    pub fn perf(&self) -> &EngineConfig {
        &self.inner.config.perf
    }

    /// Cache service configuration for the current session.
    ///
    /// Shorthand for `self.config().cache`. Use this to construct a
    /// [`CachingStore`](crab_cache_store::CachingStore)
    /// from the bootstrap path.
    #[must_use]
    pub fn cache_config(&self) -> &super::config::CacheConfig {
        &self.inner.config.cache
    }

    /// Shared perf counters for the current session.
    #[must_use]
    pub fn metrics(&self) -> &Metrics {
        &self.inner.metrics
    }

    /// Shared perf counters as an `Arc`, for handing to subsystems that
    /// need an owned handle (e.g. background tasks, speculation driver).
    #[must_use]
    pub fn metrics_arc(&self) -> &Arc<Metrics> {
        &self.inner.metrics
    }

    /// Returns a clone of the cancellation token.
    ///
    /// Subsystems observe this token to unwind cleanly on SIGINT/SIGTERM.
    #[must_use]
    pub fn cancel_token(&self) -> CancellationToken {
        self.inner.cancel.clone()
    }

    /// Check whether the cancellation token has been triggered.
    ///
    /// Long-running operations call this between phases to bail out
    /// early on SIGINT/SIGTERM. Returns `Err(CrabError::Cancelled)`
    /// when the token is cancelled, `Ok(())` otherwise.
    ///
    /// # Errors
    ///
    /// Returns [`CrabError::Cancelled`] when the token has been triggered.
    pub fn check_cancelled(&self) -> Result<()> {
        if self.inner.cancel.is_cancelled() {
            return Err(CrabError::Cancelled);
        }
        Ok(())
    }
}

impl Default for AppContext {
    fn default() -> Self {
        Self::new(Config::default(), CancellationToken::new())
    }
}

#[cfg(test)]
#[path = "context_tests.rs"]
mod tests;
