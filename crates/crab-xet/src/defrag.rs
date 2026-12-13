//! Rolling fragmentation estimation for xorb packing.

use std::collections::VecDeque;

/// Rolling fragmentation estimator with hysteresis.
///
/// Tracks chunks-per-range over a sliding window and decides whether dedup
/// should be allowed on the next range. Suppressing dedup can keep chunks from
/// the same source range together when fragmentation is already high.
pub struct DefragPrevention {
    rolling_last_nranges: VecDeque<usize>,
    rolling_nranges_chunks: usize,
    window_size: usize,
    defrag_at_low_threshold: bool,
    min_chunks_per_range: f32,
    hysteresis_factor: f32,
}

impl DefragPrevention {
    /// Create a new estimator with explicit parameters.
    #[must_use]
    pub fn new(window_size: usize, min_chunks_per_range: f32, hysteresis_factor: f32) -> Self {
        Self {
            rolling_last_nranges: VecDeque::with_capacity(window_size),
            rolling_nranges_chunks: 0,
            window_size,
            defrag_at_low_threshold: true,
            min_chunks_per_range,
            hysteresis_factor,
        }
    }

    /// Record a completed range with `nchunks` chunks.
    pub fn add_range_to_fragmentation_estimate(&mut self, nchunks: usize) {
        self.rolling_last_nranges.push_back(nchunks);
        self.rolling_nranges_chunks += nchunks;
        if self.rolling_last_nranges.len() > self.window_size
            && let Some(evicted) = self.rolling_last_nranges.pop_front()
        {
            self.rolling_nranges_chunks -= evicted;
        }
    }

    fn rolling_chunks_per_range(&self) -> Option<f32> {
        if self.rolling_last_nranges.len() < self.window_size {
            None
        } else {
            Some(self.rolling_nranges_chunks as f32 / self.rolling_last_nranges.len() as f32)
        }
    }

    /// Decide whether dedup should be allowed for the next range.
    pub fn allow_dedup_on_next_range(&mut self, dedup_range_size: usize) -> bool {
        let Some(chunks_per_range) = self.rolling_chunks_per_range() else {
            return true;
        };

        let target_cpr = if self.defrag_at_low_threshold {
            self.min_chunks_per_range * self.hysteresis_factor
        } else {
            self.min_chunks_per_range
        };

        if chunks_per_range < target_cpr {
            if (dedup_range_size as f32) < chunks_per_range {
                self.defrag_at_low_threshold = false;
                return false;
            }
        } else {
            self.defrag_at_low_threshold = true;
        }

        true
    }
}

impl Default for DefragPrevention {
    fn default() -> Self {
        Self::new(10, 16.0, 0.5)
    }
}

#[cfg(test)]
#[path = "defrag_tests.rs"]
mod tests;
