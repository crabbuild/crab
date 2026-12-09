use std::sync::{
    Arc, OnceLock, Weak,
    atomic::{AtomicUsize, Ordering},
};

use bytes::Bytes;
use std::time::{Duration, Instant};

use crate::{Error, Result};

pub(crate) const OWNER_BYTES: usize = 128;

/// Disposable cached owners that admission may clear under resident pressure.
pub(crate) trait Reclaim: Send + Sync {
    /// Drop every disposable entry and return how many were evicted.
    fn reclaim(&self) -> usize;
}

pub(crate) struct ResidentBudget {
    maximum: usize,
    used: AtomicUsize,
    metrics: Arc<dyn crate::RemoteGitMetrics>,
    // Weak: cached entries own reservations, which own this budget.
    disposable: OnceLock<Weak<dyn Reclaim>>,
}

/// Reserved resident bytes for one retained read allocation.
///
/// Reserve before allocating. Binding transfers the charge to the returned
/// Bytes, whose clones and slices retain it until their last owner drops.
#[must_use]
pub struct ReadReservation {
    budget: Arc<ResidentBudget>,
    amount: usize,
    started: Instant,
}

pub(crate) struct Retained<T> {
    pub(crate) value: T,
    _reservation: ReadReservation,
}

impl<T> Retained<T> {
    pub(crate) fn new(value: T, reservation: ReadReservation) -> Self {
        Self {
            value,
            _reservation: reservation,
        }
    }
}

impl<T> std::ops::Deref for Retained<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for Retained<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.value.fmt(f)
    }
}

struct ReservedBytes<R> {
    bytes: Bytes,
    _reservation: R,
}

impl<R> AsRef<[u8]> for ReservedBytes<R> {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl ResidentBudget {
    pub(crate) fn new(maximum: usize, metrics: Arc<dyn crate::RemoteGitMetrics>) -> Arc<Self> {
        Arc::new(Self {
            maximum,
            used: AtomicUsize::new(0),
            metrics,
            disposable: OnceLock::new(),
        })
    }

    /// Name the disposable caches that admission clears under pressure.
    pub(crate) fn reclaim_from<R: Reclaim + 'static>(&self, disposable: &Arc<R>) {
        let disposable: Weak<dyn Reclaim> = Arc::<R>::downgrade(disposable);
        // The runtime installs its caches once, during construction.
        let _ = self.disposable.set(disposable);
    }

    /// Admit an active owner before allocating its bytes.
    ///
    /// Evicts disposable cached owners on pressure, from async tasks and CPU
    /// workers alike, then rejects immediately with a typed limit error if
    /// active owners still exhaust the envelope.
    pub(crate) fn reserve(self: &Arc<Self>, bytes: usize) -> Result<ReadReservation> {
        let amount = owner_amount(bytes, self.maximum)?;
        self.admit(amount)?;
        Ok(self.reservation(amount))
    }

    /// Admit speculative or cache-fill bytes without evicting cached owners.
    ///
    /// Speculation must fit current capacity; clearing other cached owners to
    /// retain more cache would only churn the caches it fills.
    pub(crate) fn try_reserve(self: &Arc<Self>, bytes: usize) -> Result<ReadReservation> {
        let amount = owner_amount(bytes, self.maximum)?;
        self.acquire(amount)?;
        Ok(self.reservation(amount))
    }

    fn reservation(self: &Arc<Self>, amount: usize) -> ReadReservation {
        ReadReservation {
            budget: self.clone(),
            amount,
            started: Instant::now(),
        }
    }

    fn admit(&self, amount: usize) -> Result<()> {
        match self.acquire(amount) {
            Err(_) if amount <= self.maximum => {
                let evicted = self
                    .disposable
                    .get()
                    .and_then(Weak::upgrade)
                    .map_or(0, |disposable| disposable.reclaim());
                if evicted > 0 {
                    self.metrics.record(crate::MetricObservation {
                        kind: crate::MetricKind::Cache,
                        value: evicted as u64,
                        duration: None,
                        outcome: None,
                        cache: Some(crate::CacheOutcome::Eviction),
                    });
                }
                self.acquire(amount)
            }
            result => result,
        }
    }

    fn acquire(&self, amount: usize) -> Result<()> {
        self.used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(amount)
                    .filter(|total| *total <= self.maximum)
            })
            .map_err(|used| Error::LimitExceeded {
                limit: "resident read bytes",
                actual: (used as u64).saturating_add(amount as u64),
                maximum: self.maximum as u64,
            })?;
        self.observe(amount, None);
        Ok(())
    }

    fn observe(&self, amount: usize, duration: Option<Duration>) {
        self.metrics.record(crate::MetricObservation {
            kind: crate::MetricKind::ResidentBytes,
            value: amount as u64,
            duration,
            outcome: None,
            cache: None,
        });
    }

    pub(crate) fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }

    pub(crate) fn maximum(&self) -> usize {
        self.maximum
    }
}

fn owner_amount(payload: usize, maximum: usize) -> Result<usize> {
    payload
        .checked_add(OWNER_BYTES)
        .ok_or(Error::LimitExceeded {
            limit: "resident read bytes",
            actual: u64::MAX,
            maximum: maximum as u64,
        })
}

impl ReadReservation {
    pub(crate) fn grow(&mut self, bytes: usize) -> Result<()> {
        self.budget.admit(bytes)?;
        // This guard is part of the admitted total, whose checked sum cannot
        // exceed the usize-sized capacity.
        self.amount += bytes;
        Ok(())
    }

    /// Return admitted capacity above `payload` bytes once the exact size is known.
    ///
    /// Admission may have to cover a maximum before a response reveals its
    /// size; retaining that maximum would charge memory nothing occupies.
    pub(crate) fn shrink_to(&mut self, payload: usize) {
        let amount = payload.saturating_add(OWNER_BYTES);
        let Some(excess) = self.amount.checked_sub(amount).filter(|excess| *excess > 0) else {
            return;
        };
        self.budget.used.fetch_sub(excess, Ordering::AcqRel);
        self.amount = amount;
        // Gauges pair each admitted byte with a release of the same bytes.
        self.budget.observe(excess, Some(self.started.elapsed()));
    }

    /// Bind bytes no larger than the admitted payload and retain their charge.
    ///
    /// Returns a resource limit error if the supplied payload exceeds admission.
    pub fn bind(self, bytes: Bytes) -> Result<Bytes> {
        self.check_payload(&bytes)?;
        // Bytes owns this guard through the last clone or slice, including
        // transport-held frames after the handler has returned.
        Ok(Bytes::from_owner(ReservedBytes {
            bytes,
            _reservation: self,
        }))
    }

    pub(crate) fn bind_shared(self: &Arc<Self>, bytes: Bytes) -> Result<Bytes> {
        self.check_payload(&bytes)?;
        Ok(Bytes::from_owner(ReservedBytes {
            bytes,
            _reservation: Arc::clone(self),
        }))
    }

    fn check_payload(&self, bytes: &Bytes) -> Result<()> {
        let maximum = self.amount - OWNER_BYTES;
        if bytes.len() > maximum {
            return Err(Error::LimitExceeded {
                limit: "resident read bytes",
                actual: bytes.len() as u64,
                maximum: maximum as u64,
            });
        }
        Ok(())
    }
}

impl Drop for ReadReservation {
    fn drop(&mut self) {
        self.budget.used.fetch_sub(self.amount, Ordering::AcqRel);
        self.budget
            .observe(self.amount, Some(self.started.elapsed()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrinking_releases_only_the_excess_until_drop() {
        let budget = ResidentBudget::new(1024, Arc::new(crate::NoopMetrics));
        let mut reservation = budget.reserve(512).unwrap();
        reservation.shrink_to(64);
        let shrunk = budget.used();
        reservation.shrink_to(256);
        let regrown = budget.used();
        drop(reservation);
        assert_eq!(
            (shrunk, regrown, budget.used()),
            (64 + OWNER_BYTES, 64 + OWNER_BYTES, 0)
        );
    }

    #[test]
    fn returned_clones_and_slices_retain_the_byte_reservation() {
        let budget = ResidentBudget::new(1024, Arc::new(crate::NoopMetrics));
        let bytes = budget
            .reserve(32)
            .unwrap()
            .bind(Bytes::from(vec![1; 32]))
            .unwrap();
        let clone = bytes.clone();
        let slice = clone.slice(2..4);
        drop(bytes);
        drop(clone);
        assert_eq!(budget.used(), 32 + OWNER_BYTES);
        drop(slice);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn holding_output_cannot_deadlock_a_second_admission() {
        let budget = ResidentBudget::new(160, Arc::new(crate::NoopMetrics));
        let held = budget.reserve(32).unwrap();
        assert!(matches!(
            budget.reserve(1),
            Err(Error::LimitExceeded {
                limit: "resident read bytes",
                maximum: 160,
                ..
            })
        ));
        drop(held);
        assert!(budget.reserve(32).is_ok());
    }

    struct CachedOwners(std::sync::Mutex<Vec<ReadReservation>>);

    impl Reclaim for CachedOwners {
        fn reclaim(&self) -> usize {
            let mut owners = self.0.lock().unwrap();
            let evicted = owners.len();
            owners.clear();
            evicted
        }
    }

    #[test]
    fn active_admission_evicts_cached_owners_and_speculation_does_not() {
        let budget = ResidentBudget::new(2 * (64 + OWNER_BYTES), Arc::new(crate::NoopMetrics));
        let cached = Arc::new(CachedOwners(std::sync::Mutex::new(vec![
            budget.reserve(64).unwrap(),
        ])));
        budget.reclaim_from(&cached);
        let _active = budget.reserve(64).unwrap();
        let speculation = budget.try_reserve(64).is_err();
        let retained = cached.0.lock().unwrap().len();
        let admission = budget.reserve(64).is_ok();
        assert_eq!(
            (
                speculation,
                retained,
                admission,
                cached.0.lock().unwrap().len()
            ),
            (true, 1, true, 0)
        );
    }

    #[test]
    fn small_buffers_charge_owner_overhead_and_overflow_is_rejected() {
        let budget = ResidentBudget::new(3 * (1 + OWNER_BYTES), Arc::new(crate::NoopMetrics));
        let held = (0..3)
            .map(|_| budget.reserve(1).unwrap())
            .collect::<Vec<_>>();
        assert!(budget.reserve(1).is_err());
        assert!(budget.reserve(usize::MAX).is_err());
        drop(held);
        assert_eq!(budget.used(), 0);
    }
}
