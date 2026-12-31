//! Slow coordination is a warning before query traffic can consume an entire
//! serving lease. Existing owners must still be able to checkpoint and release.
use std::{sync::Mutex, time::Duration};
use tokio::time::{Instant, timeout};

use crate::cells::runtime::SERVING_LEASE;

#[derive(Default)]
pub(super) struct Pressure(Mutex<Windows>);

#[derive(Default)]
struct Windows {
    local: Option<Instant>,
    stalled: Option<Instant>,
}

impl Pressure {
    pub(super) fn local_only(&self) -> bool {
        self.0
            .lock()
            .map_or(true, |w| w.local.is_some_and(|t| Instant::now() < t))
    }

    pub(super) fn stalled(&self) -> bool {
        self.0
            .lock()
            .map_or(true, |w| w.stalled.is_some_and(|t| Instant::now() < t))
    }

    // Wait on the observed expiry, then check for extensions. The caller
    // bounds the wait and holds only its per-account queue ticket.
    pub(super) async fn ready(&self, background: bool) -> bool {
        loop {
            let until = {
                let Ok(windows) = self.0.lock() else {
                    return false;
                };
                if background {
                    windows.local
                } else {
                    windows.stalled
                }
            };
            let Some(until) = until.filter(|t| *t > Instant::now()) else {
                return true;
            };
            tokio::time::sleep_until(until).await;
        }
    }

    pub(super) async fn observe<F: Future>(&self, operation: F) -> F::Output {
        let mut operation = std::pin::pin!(operation);
        let step = SERVING_LEASE / 4;
        let start = Instant::now();
        loop {
            // Keep polling the same operation. An ambiguous Cell write must
            // never be retried just because a pressure threshold was crossed.
            if let Ok(result) = timeout(step, operation.as_mut()).await {
                return result;
            }
            if let Ok(mut windows) = self.0.lock() {
                let now = Instant::now();
                windows.local = Some(now + SERVING_LEASE);
                if now.duration_since(start) >= SERVING_LEASE / 2 {
                    windows.stalled = Some(now + step + Duration::from_secs(1));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn slow_coordination_sheds_fanout_then_admission_without_losing_the_write() {
        let pressure = Pressure::default();
        let step = SERVING_LEASE / 4;
        let operation = pressure.observe(async {
            tokio::time::sleep(step * 3).await;
            42
        });
        let observe = async {
            tokio::time::sleep(step + Duration::from_millis(1)).await;
            assert!(pressure.local_only() && !pressure.stalled());
            tokio::time::sleep(step).await;
            assert!(pressure.stalled());
        };
        let (value, ()) = tokio::join!(operation, observe);
        assert_eq!(value, 42);
        tokio::time::advance(SERVING_LEASE).await;
        assert!(!pressure.stalled() && !pressure.local_only());
    }
}
