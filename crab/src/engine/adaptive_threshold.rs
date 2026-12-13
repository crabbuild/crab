//! Adaptive dedup threshold using EWMA over recent push dedup ratios.
//!
//! The threshold controls how aggressively the packer deduplicates:
//! `effective = clamp(0.25 * (1.0 - ewma), 0.05, 0.50)`.
//!
//! When fewer than 3 samples exist, the threshold degrades to the fixed
//! v1 default of 0.25. State is persisted to `perf-state.json` so it
//! survives across sessions.

use std::path::Path;

use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::core::error::{CrabError, Result};

/// Maximum number of push dedup ratios retained in the EWMA window.
const MAX_SAMPLES: usize = 16;

/// Minimum number of samples before the adaptive threshold activates.
const MIN_SAMPLES_FOR_ADAPTIVE: usize = 3;

/// Fixed v1 dedup threshold ratio (used as fallback).
const FIXED_THRESHOLD: f64 = 0.25;

/// Minimum effective threshold.
const MIN_SAVINGS: f64 = 0.05;

/// Maximum effective threshold.
const MAX_SAVINGS: f64 = 0.50;

/// Persisted state for the adaptive threshold.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PerfState {
    /// Recent push dedup ratios (most recent last).
    samples: Vec<f64>,
}

/// Adaptive dedup threshold using EWMA over recent push dedup ratios.
pub struct AdaptiveThreshold {
    samples: Vec<f64>,
    max_samples: usize,
}

impl Default for AdaptiveThreshold {
    fn default() -> Self {
        Self::new()
    }
}

impl AdaptiveThreshold {
    /// Create a new threshold with no history.
    #[must_use]
    pub fn new() -> Self {
        Self {
            samples: Vec::new(),
            max_samples: MAX_SAMPLES,
        }
    }

    /// Load persisted state from a `perf-state.json` file.
    ///
    /// If the file doesn't exist or is malformed, returns a fresh instance
    /// and logs a warning.
    ///
    /// # Errors
    ///
    /// Returns [`CrabError::Io`] only on unexpected I/O failures (not
    /// file-not-found, which is handled gracefully).
    pub fn load(path: &Path) -> Result<Self> {
        let data = match std::fs::read_to_string(path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                debug!(path = %path.display(), "no perf-state.json, starting fresh");
                return Ok(Self::new());
            }
            Err(e) => return Err(CrabError::Io(e)),
        };

        match serde_json::from_str::<PerfState>(&data) {
            Ok(state) => {
                let mut samples = state.samples;
                samples.truncate(MAX_SAMPLES);
                debug!(
                    path = %path.display(),
                    samples = samples.len(),
                    "loaded adaptive threshold state"
                );
                Ok(Self {
                    samples,
                    max_samples: MAX_SAMPLES,
                })
            }
            Err(e) => {
                warn!(
                    path = %path.display(),
                    error = %e,
                    "corrupt perf-state.json, starting fresh"
                );
                Ok(Self::new())
            }
        }
    }

    /// Persist current state to a `perf-state.json` file.
    ///
    /// Creates parent directories if needed.
    ///
    /// # Errors
    ///
    /// Returns [`CrabError::Io`] on filesystem failure or
    /// [`CrabError::Internal`] on serialization failure.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let state = PerfState {
            samples: self.samples.clone(),
        };
        let json = serde_json::to_string_pretty(&state)
            .map_err(|e| CrabError::Internal(format!("serialize perf-state: {e}")))?;

        // Atomic write via tempfile + rename.
        let parent = path
            .parent()
            .ok_or_else(|| CrabError::Internal("perf-state path has no parent".into()))?;
        let tmp = tempfile::NamedTempFile::new_in(parent)?;
        std::fs::write(tmp.path(), json.as_bytes())?;
        tmp.persist(path)
            .map_err(|e| CrabError::Internal(format!("persist perf-state: {e}")))?;

        debug!(path = %path.display(), samples = self.samples.len(), "saved adaptive threshold state");
        Ok(())
    }

    /// Record a push's dedup ratio (0.0 = no dedup, 1.0 = full dedup).
    pub fn record(&mut self, dedup_ratio: f64) {
        self.samples.push(dedup_ratio.clamp(0.0, 1.0));
        if self.samples.len() > self.max_samples {
            self.samples.remove(0);
        }
    }

    /// Compute the effective dedup threshold.
    ///
    /// `effective = clamp(0.25 * (1.0 - ewma), 0.05, 0.50)`
    ///
    /// Degrades to the fixed 0.25 when fewer than 3 samples exist.
    #[must_use]
    pub fn effective(&self) -> f64 {
        if self.samples.len() < MIN_SAMPLES_FOR_ADAPTIVE {
            return FIXED_THRESHOLD;
        }

        let ewma = self.ewma();
        (FIXED_THRESHOLD * (1.0 - ewma)).clamp(MIN_SAVINGS, MAX_SAVINGS)
    }

    /// Compute the EWMA over the sample window.
    ///
    /// Uses a smoothing factor of `2 / (n + 1)` where `n` is the number
    /// of samples, applied in chronological order.
    #[must_use]
    pub fn ewma(&self) -> f64 {
        if self.samples.is_empty() {
            return 0.0;
        }

        let n = self.samples.len();
        #[expect(
            clippy::cast_precision_loss,
            reason = "sample count is at most 16, well within f64 precision"
        )]
        let alpha = 2.0 / (n as f64 + 1.0);

        let mut ewma = self.samples[0];
        for &sample in &self.samples[1..] {
            ewma = alpha * sample + (1.0 - alpha) * ewma;
        }
        ewma
    }

    /// Number of recorded samples.
    #[must_use]
    pub fn sample_count(&self) -> usize {
        self.samples.len()
    }
}

#[cfg(test)]
#[path = "adaptive_threshold_tests.rs"]
mod tests;
