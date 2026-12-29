use std::sync::{
    Arc, OnceLock, Weak,
    atomic::{AtomicUsize, Ordering},
};

use bytes::Bytes;
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::{Error, Result};

pub(crate) const OWNER_BYTES: usize = 128;
/// Share of the memory that one [`Room`] gives to all of its holders. Packed parts,
/// their expanded objects and reads ahead have one each, and other reads the rest.
const ROOM_SHARE: usize = 4;
/// Share up to which a part goes ahead, so that small fetches pass large clones.
const SMALL_SHARE: usize = 256;
/// Name of the limit that a read exceeds when active owners leave no room for it.
pub(crate) const LIMIT: &str = "resident read bytes";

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

/// A share of the read memory for the parts of generated packs, or for reads ahead.
///
/// A read that finds no memory fails at once. So a large part waits here for its
/// turn before it reads. The holder of a room never waits for the same room.
pub(crate) struct Room {
    permits: Arc<Semaphore>,
    capacity: u32,
    small: u64,
}

/// `None` for a part that needed no room.
pub(crate) type RoomPermit = Option<OwnedSemaphorePermit>;

impl Room {
    pub(crate) fn new(maximum: usize) -> Self {
        let capacity = u32::try_from(maximum / ROOM_SHARE).unwrap_or(u32::MAX);
        Self {
            permits: Arc::new(Semaphore::new(capacity as usize)),
            capacity,
            small: (maximum / SMALL_SHARE) as u64,
        }
    }

    /// What all of its holders have together.
    pub(crate) fn capacity(&self) -> u64 {
        u64::from(self.capacity)
    }

    /// Wait for `bytes`, or for the whole room if they need more.
    pub(crate) async fn take(
        &self,
        bytes: u64,
        cancellation: &CancellationToken,
    ) -> Result<RoomPermit> {
        if bytes <= self.small {
            return Ok(None);
        }
        let bytes = u32::try_from(bytes).unwrap_or(u32::MAX).min(self.capacity);
        let permit = Arc::clone(&self.permits).acquire_many_owned(bytes);
        let permit = cancellation.run_until_cancelled(permit).await;
        permit
            .and_then(|permit| permit.ok())
            .map(Some)
            .ok_or(Error::Cancelled)
    }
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
                    self.metrics.record_cache(
                        crate::CacheAccess::ResidentReclaim,
                        crate::CacheOutcome::Eviction,
                        evicted as u64,
                    );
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
                limit: LIMIT,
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
            limit: LIMIT,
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
                limit: LIMIT,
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
#[path = "resident_tests.rs"]
mod tests;
