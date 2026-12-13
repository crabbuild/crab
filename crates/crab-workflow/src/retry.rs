//! Retry decisioning for failed stage attempts.
//!
//! Classifies each failure against a stage retry policy and decides whether
//! the executor should retry or surface the original error.

use std::time::Duration;

use crate::RetryPolicy;

/// How a stage attempt failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The user command exited non-zero.
    ExitCode(i32),
    /// The child was killed by a signal.
    Signal(i32),
    /// The stage exceeded its declared timeout.
    Timeout,
}

/// Decision returned by the retry planner for a failed attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryDecision {
    /// Retry after the computed backoff.
    Retry {
        /// Delay before the next attempt.
        backoff: Duration,
    },
    /// No more attempts.
    Exhausted,
}

/// Decides whether to retry a failed attempt.
///
/// `attempt` is one-indexed: the first attempt is `attempt == 1`.
pub fn should_retry(policy: &RetryPolicy, kind: &FailureKind, attempt: u32) -> RetryDecision {
    if attempt >= policy.max_attempts {
        return RetryDecision::Exhausted;
    }

    let qualifies = match kind {
        FailureKind::ExitCode(code) => policy.on_exit_codes.contains(code),
        FailureKind::Signal(signal) => policy.on_signals.contains(signal),
        FailureKind::Timeout => policy.on_timeout,
    };
    if !qualifies {
        return RetryDecision::Exhausted;
    }

    RetryDecision::Retry {
        backoff: compute_backoff(policy, attempt),
    }
}

fn compute_backoff(policy: &RetryPolicy, attempt: u32) -> Duration {
    if policy.initial_backoff.is_zero() {
        return Duration::ZERO;
    }

    let exponent = attempt.saturating_sub(1);
    let base_ms = policy.initial_backoff.as_millis() as f64;
    let factor = policy.backoff_multiplier.max(1.0).powi(exponent as i32);
    let computed_ms = base_ms * factor;
    let computed = if computed_ms.is_finite() && computed_ms >= 0.0 {
        Duration::from_millis(computed_ms.min(u64::MAX as f64) as u64)
    } else {
        policy.max_backoff
    };
    computed.min(policy.max_backoff)
}

#[cfg(test)]
#[path = "retry_tests.rs"]
mod tests;
