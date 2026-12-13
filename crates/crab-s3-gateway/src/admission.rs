use std::{sync::Arc, time::Duration};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::metrics::Metrics;

const QUEUE_DEPTH_MULTIPLIER: usize = 4;
const QUEUE_WAIT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug)]
pub(crate) enum RequestClass {
    Control,
    Read,
    Transfer,
}

impl RequestClass {
    pub(crate) const ALL: [Self; 3] = [Self::Control, Self::Read, Self::Transfer];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Control => "control",
            Self::Read => "read",
            Self::Transfer => "transfer",
        }
    }

    pub(crate) const fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PoolSnapshot {
    pub(crate) class: RequestClass,
    pub(crate) active: usize,
    pub(crate) active_capacity: usize,
    pub(crate) queued: usize,
    pub(crate) queue_capacity: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum AdmissionOutcome {
    AdmittedImmediate,
    AdmittedQueued,
    Overloaded,
    Timeout,
    Cancelled,
    StateError,
}

impl AdmissionOutcome {
    pub(crate) const COUNT: usize = 6;
    pub(crate) const ALL: [Self; Self::COUNT] = [
        Self::AdmittedImmediate,
        Self::AdmittedQueued,
        Self::Overloaded,
        Self::Timeout,
        Self::Cancelled,
        Self::StateError,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::AdmittedImmediate => "admitted_immediate",
            Self::AdmittedQueued => "admitted_queued",
            Self::Overloaded => "overloaded",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::StateError => "state_error",
        }
    }

    pub(crate) const fn index(self) -> usize {
        self as usize
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(crate) enum Error {
    #[error("request admission queue is full")]
    Overloaded,
    #[error("request admission wait timed out")]
    AdmissionTimeout,
    #[error("request admission was cancelled")]
    Cancelled,
    #[error("request admission state is unavailable")]
    AdmissionState,
}

#[derive(Clone)]
pub(crate) struct Admission {
    control: Pool,
    read: Pool,
    transfer: Pool,
    metrics: Metrics,
    cancellation: CancellationToken,
}

#[derive(Clone)]
struct Pool {
    active: Arc<Semaphore>,
    queued: Arc<Semaphore>,
    active_capacity: usize,
    queue_capacity: usize,
    wait_timeout: Duration,
}

#[derive(Debug)]
pub(crate) struct RequestPermit {
    _active: OwnedSemaphorePermit,
}

impl Admission {
    pub(crate) fn new(
        max_in_flight: usize,
        cancellation: CancellationToken,
        metrics: Metrics,
    ) -> Self {
        Self::with_timeout(max_in_flight, cancellation, QUEUE_WAIT_TIMEOUT, metrics)
    }

    fn with_timeout(
        max_in_flight: usize,
        cancellation: CancellationToken,
        wait_timeout: Duration,
        metrics: Metrics,
    ) -> Self {
        let control = (max_in_flight / 8).max(2);
        let read = (max_in_flight / 4).max(4);
        let transfer = max_in_flight - control - read;
        Self {
            control: Pool::new(control, wait_timeout),
            read: Pool::new(read, wait_timeout),
            transfer: Pool::new(transfer, wait_timeout),
            metrics,
            cancellation,
        }
    }

    pub(crate) async fn acquire(&self, class: RequestClass) -> Result<RequestPermit, Error> {
        let result = self.pool(class).acquire(&self.cancellation).await;
        let outcome = match &result {
            Ok((_, false)) => AdmissionOutcome::AdmittedImmediate,
            Ok((_, true)) => AdmissionOutcome::AdmittedQueued,
            Err(Error::Overloaded) => AdmissionOutcome::Overloaded,
            Err(Error::AdmissionTimeout) => AdmissionOutcome::Timeout,
            Err(Error::Cancelled) => AdmissionOutcome::Cancelled,
            Err(Error::AdmissionState) => AdmissionOutcome::StateError,
        };
        self.metrics.record_admission(class, outcome);
        result.map(|(permit, _)| permit)
    }

    pub(crate) fn snapshot(&self) -> [PoolSnapshot; 3] {
        RequestClass::ALL.map(|class| self.pool(class).snapshot(class))
    }

    fn pool(&self, class: RequestClass) -> &Pool {
        match class {
            RequestClass::Control => &self.control,
            RequestClass::Read => &self.read,
            RequestClass::Transfer => &self.transfer,
        }
    }
}

impl Pool {
    fn new(max_active: usize, wait_timeout: Duration) -> Self {
        let queue_capacity = max_active.saturating_mul(QUEUE_DEPTH_MULTIPLIER);
        Self {
            active: Arc::new(Semaphore::new(max_active)),
            queued: Arc::new(Semaphore::new(queue_capacity)),
            active_capacity: max_active,
            queue_capacity,
            wait_timeout,
        }
    }

    async fn acquire(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<(RequestPermit, bool), Error> {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Ok(active) = Arc::clone(&self.active).try_acquire_owned() {
            return Ok((RequestPermit { _active: active }, false));
        }
        let queued = Arc::clone(&self.queued)
            .try_acquire_owned()
            .map_err(|_| Error::Overloaded)?;
        let acquired = tokio::select! {
            () = cancellation.cancelled() => Err(Error::Cancelled),
            result = tokio::time::timeout(
                self.wait_timeout,
                Arc::clone(&self.active).acquire_owned(),
            ) => {
                match result {
                    Ok(Ok(permit)) => Ok(permit),
                    Ok(Err(_)) => Err(Error::AdmissionState),
                    Err(_) => Err(Error::AdmissionTimeout),
                }
            }
        };
        drop(queued);
        acquired.map(|active| (RequestPermit { _active: active }, true))
    }

    fn snapshot(&self, class: RequestClass) -> PoolSnapshot {
        PoolSnapshot {
            class,
            active: self
                .active_capacity
                .saturating_sub(self.active.available_permits()),
            active_capacity: self.active_capacity,
            queued: self
                .queue_capacity
                .saturating_sub(self.queued.available_permits()),
            queue_capacity: self.queue_capacity,
        }
    }
}

#[cfg(test)]
#[path = "admission_tests.rs"]
mod tests;
