use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use crab_coordination::{CoordinationError, FixedSlotAdmissionTicket};
use crab_storage::Store;
use tokio::{
    sync::{
        Mutex as AsyncMutex, Notify, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore, oneshot,
    },
    time::Instant,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const RESOURCE_PREFIX: &str = "http-dataset-projection-admission";
pub(crate) const DATASET_PROJECTION_CAPACITY: usize = 8;
const PROBE_RESOURCE_PREFIX: &str = "http-transfer-admission-probe";
const PROBE_CAPACITY: usize = 16;
const LEASE_TTL: Duration = Duration::from_secs(5 * 60);
/// How long a browser or an API client waits for a slot. Its handler has a deadline.
pub(crate) const INTERACTIVE_WAIT: Duration = Duration::from_secs(2);
/// How long a Git client waits for one. Git reports a refusal and does not try again.
/// Proxies commonly allow a minute of silence.
pub(crate) const GIT_WAIT: Duration = Duration::from_secs(30);
/// Pushes in progress for each push slot. All but those that prepare a pack only wait
/// for their client, a slot or the push log, with at most a few MiB in memory.
pub(crate) const PUSHES_PER_SLOT: usize = 8;
/// Those of them whose pack is too large for memory. More would leave none of them
/// enough disk space.
pub(crate) const SPOOLED_PER_SLOT: usize = 2;
const HANDOFF_WINDOW: Duration = Duration::from_secs(2);
const HANDOFF_IDLE_GRACE: Duration = Duration::from_millis(150);

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("transfer capacity is busy")]
    Busy,
    #[error("transfer admission was cancelled")]
    Cancelled,
    #[error("deployment-wide transfer admission failed")]
    Coordination(#[from] CoordinationError),
}

/// Bounds the transfers that share one server's memory, CPU and disk.
pub(crate) struct TransferAdmission {
    pub(crate) local: Arc<Semaphore>,
    capacity: usize,
    /// Held by the first of the transfers that [wait in line](Self::wait_in_line).
    line: AsyncMutex<()>,
}

impl TransferAdmission {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            local: Arc::new(Semaphore::new(capacity)),
            capacity,
            line: AsyncMutex::default(),
        }
    }

    pub(crate) fn try_acquire(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<TransferPermit, Error> {
        if cancellation.is_cancelled() || self.local.is_closed() {
            return Err(Error::Cancelled);
        }
        let permit = Arc::clone(&self.local)
            .try_acquire_owned()
            .map_err(|_| Error::Busy)?;
        Ok(TransferPermit::local(permit))
    }

    pub(crate) async fn wait_for_capacity(
        &self,
        patience: Duration,
        cancellation: &CancellationToken,
    ) -> Result<TransferPermit, Error> {
        let permit = Arc::clone(&self.local).acquire_owned();
        tokio::select! {
            biased;
            () = cancellation.cancelled() => Err(Error::Cancelled),
            permit = tokio::time::timeout(patience, permit) => permit
                .map_err(|_| Error::Busy)?
                .map(TransferPermit::local)
                .map_err(|_| Error::Cancelled),
        }
    }

    /// Wait for a slot however long that takes, behind the others that do so.
    ///
    /// Slots go to transfers in the order in which they ask. Only the first in this
    /// line asks, so a long line does not hold up one that can wait only briefly.
    pub(crate) async fn wait_in_line(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<TransferPermit, Error> {
        let permit = async {
            let _first = self.line.lock().await;
            Arc::clone(&self.local).acquire_owned().await
        };
        tokio::select! {
            biased;
            () = cancellation.cancelled() => Err(Error::Cancelled),
            permit = permit => permit
                .map(TransferPermit::local)
                .map_err(|_| Error::Cancelled),
        }
    }

    pub(crate) fn available_permits(&self) -> usize {
        self.local.available_permits()
    }

    pub(crate) fn local_capacity(&self) -> usize {
        self.capacity
    }

    /// Wait until every transfer has ended, then refuse new ones.
    pub(crate) async fn drain(&self) {
        let capacity = u32::try_from(self.capacity).unwrap_or(u32::MAX);
        let _all = self.local.acquire_many(capacity).await;
        self.local.close();
    }
}

/// Bounds dataset projections across every replica of a deployment.
pub(crate) struct ProjectionAdmission {
    store: Store,
    prefix: String,
    slots: Vec<Arc<AsyncMutex<()>>>,
    local_capacity: usize,
    lease_ttl: Duration,
    pub(crate) local: Arc<Semaphore>,
    handoff: Arc<TicketHandoff>,
    workers: TaskTracker,
}

enum AvailableTransfer {
    Local(OwnedSemaphorePermit),
    HandedOff(TransferPermit),
}

impl ProjectionAdmission {
    /// Replica budgets vary. Only the local semaphore can vary because all
    /// replicas must contend for the same fixed deployment slot inventory.
    pub(crate) fn new(store: Store, prefix: String, local_capacity: usize) -> Self {
        let local_capacity = local_capacity.clamp(1, DATASET_PROJECTION_CAPACITY);
        Self::with_ttl(store, prefix, local_capacity, LEASE_TTL)
    }

    fn with_ttl(store: Store, prefix: String, local_capacity: usize, lease_ttl: Duration) -> Self {
        Self {
            store,
            prefix,
            slots: (0..DATASET_PROJECTION_CAPACITY)
                .map(|_| Arc::default())
                .collect(),
            local_capacity,
            lease_ttl,
            local: Arc::new(Semaphore::new(local_capacity)),
            handoff: Arc::new(TicketHandoff::default()),
            workers: TaskTracker::new(),
        }
    }

    pub(crate) async fn probe(&self) -> Result<(), CoordinationError> {
        let mut ticket = FixedSlotAdmissionTicket::new(
            self.store.inner(),
            &self.prefix,
            PROBE_RESOURCE_PREFIX,
            PROBE_CAPACITY,
            self.lease_ttl,
        )?;
        for _ in 0..PROBE_CAPACITY {
            if ticket.try_admit().await? {
                return ticket.release().await;
            }
        }
        Err(CoordinationError::Configuration {
            key: self.prefix.clone(),
            origin: "all startup transfer-admission probes are busy".to_owned(),
        })
    }

    pub(crate) async fn wait_for_capacity(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<TransferPermit, Error> {
        let deadline = Instant::now() + INTERACTIVE_WAIT;
        let mut backoff = Duration::from_millis(20);
        loop {
            let capacity = tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                capacity = tokio::time::timeout_at(deadline, self.available_transfer(cancellation)) => {
                    capacity.map_err(|_| Error::Busy)??
                }
            };
            let local = match capacity {
                AvailableTransfer::Local(local) => local,
                AvailableTransfer::HandedOff(permit) => return Ok(permit),
            };
            match self.claim(local, cancellation).await {
                Err(Error::Busy) => {}
                result => return result,
            }
            // Other replicas can own the deployment inventory. Back off
            // without occupying a node slot while waiting for their releases.
            let wake = Instant::now() + backoff;
            if wake >= deadline {
                return Err(Error::Busy);
            }
            tokio::select! {
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                () = tokio::time::sleep_until(wake) => {}
            }
            backoff = (backoff * 2).min(Duration::from_millis(160));
        }
    }

    async fn available_transfer(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<AvailableTransfer, Error> {
        let acquire = || async {
            self.local
                .clone()
                .acquire_owned()
                .await
                .map(AvailableTransfer::Local)
                .map_err(|_| Error::Cancelled)
        };
        let pool = &self.handoff;
        // A single replica-local queue selects either source of capacity.
        // Returning a local permit releases the turn before the provider CAS.
        let _turn = pool.turn.lock().await;
        loop {
            // Register first so a ticket parked before the first poll can
            // still wake this reader after it has looked at the pool.
            let ready = pool.ready.notified();
            if let Some(permit) = self.take_handoff(cancellation)? {
                return Ok(AvailableTransfer::HandedOff(permit));
            }
            tokio::select! {
                biased;
                () = ready => {},
                local = acquire() => return local,
            }
        }
    }

    fn take_handoff(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<Option<TransferPermit>, Error> {
        if cancellation.is_cancelled() || self.local.is_closed() {
            return Err(Error::Cancelled);
        }
        Ok(self
            .handoff
            .take()
            .map(|(lease, local)| TransferPermit::start(local, lease, cancellation, self)))
    }

    async fn claim(
        &self,
        local: OwnedSemaphorePermit,
        cancellation: &CancellationToken,
    ) -> Result<TransferPermit, Error> {
        if cancellation.is_cancelled() || self.local.is_closed() {
            return Err(Error::Cancelled);
        }
        let mut ticket = FixedSlotAdmissionTicket::new(
            self.store.inner(),
            &self.prefix,
            RESOURCE_PREFIX,
            self.slots.len(),
            self.lease_ttl,
        )?;
        // Spread probes across replicas. Locally reserve each candidate before
        // its CAS and keep it through handoff and the remote release.
        let start = rand::random_range(0..self.slots.len());
        for slot in (start..self.slots.len()).chain(0..start) {
            let Ok(reservation) = self.slots[slot].clone().try_lock_owned() else {
                continue;
            };
            let issued = Instant::now();
            let admitted = tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                result = ticket.try_admit_slot(slot) => result?,
            };
            if admitted {
                let lease = Lease {
                    ticket,
                    issued,
                    _reservation: reservation,
                };
                return Ok(TransferPermit::start(local, lease, cancellation, self));
            }
        }
        Err(Error::Busy)
    }

    pub(crate) fn available_permits(&self) -> usize {
        self.local.available_permits() + self.handoff.available()
    }

    pub(crate) fn local_capacity(&self) -> usize {
        self.local_capacity
    }

    pub(crate) fn close(&self) {
        self.local.close();
        self.handoff.closed.cancel();
        self.workers.close();
    }

    pub(crate) async fn wait(&self) {
        self.workers.wait().await;
    }
}

struct Lease {
    _reservation: OwnedMutexGuard<()>,
    ticket: FixedSlotAdmissionTicket,
    issued: Instant,
}

struct IdleTicket {
    lease: Lease,
    local: OwnedSemaphorePermit,
    until: Instant,
    taken: Arc<Notify>,
}

#[derive(Default)]
struct TicketHandoff {
    idle: Mutex<Vec<IdleTicket>>,
    ready: Notify,
    turn: AsyncMutex<()>,
    closed: CancellationToken,
}

impl TicketHandoff {
    fn available(&self) -> usize {
        if self.closed.is_cancelled() {
            return 0;
        }
        let now = Instant::now();
        self.idle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|entry| entry.until > now)
            .count()
    }

    fn take(&self) -> Option<(Lease, OwnedSemaphorePermit)> {
        let mut idle = self
            .idle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.is_cancelled() {
            return None;
        }
        let now = Instant::now();
        let index = idle.iter().position(|entry| entry.until > now)?;
        let entry = idle.swap_remove(index);
        entry.taken.notify_one();
        Some((entry.lease, entry.local))
    }

    async fn park(
        &self,
        lease: Lease,
        local: OwnedSemaphorePermit,
    ) -> Option<(Lease, OwnedSemaphorePermit)> {
        let now = Instant::now();
        let window = HANDOFF_WINDOW.min(lease.ticket.ttl() / 3);
        let until = (now + HANDOFF_IDLE_GRACE).min(lease.issued + window);
        if until <= now || self.closed.is_cancelled() {
            return Some((lease, local));
        }
        let taken = Arc::new(Notify::new());
        self.idle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(IdleTicket {
                lease,
                local,
                until,
                taken: Arc::clone(&taken),
            });
        // Park the local slot with its ticket. A waiter takes both together
        // instead of racing to claim a deployment slot during remote release.
        self.ready.notify_waiters();
        tokio::select! {
            () = taken.notified() => return None,
            () = self.closed.cancelled() => {},
            () = tokio::time::sleep_until(until) => {},
        }
        let mut idle = self
            .idle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let index = idle
            .iter()
            .position(|entry| Arc::ptr_eq(&entry.taken, &taken))?;
        let entry = idle.swap_remove(index);
        Some((entry.lease, entry.local))
    }
}

pub(crate) struct TransferPermit {
    /// Asks the worker to return its deployment slot without a handoff.
    released: Option<oneshot::Sender<()>>,
    _local: Option<OwnedSemaphorePermit>,
    worker: Option<tokio::task::JoinHandle<()>>,
}

impl TransferPermit {
    fn local(permit: OwnedSemaphorePermit) -> Self {
        Self {
            released: None,
            _local: Some(permit),
            worker: None,
        }
    }

    fn start(
        local: OwnedSemaphorePermit,
        mut lease: Lease,
        cancellation: &CancellationToken,
        admission: &ProjectionAdmission,
    ) -> Self {
        let (released, mut stopped) = oneshot::channel();
        let operation = cancellation.clone();
        let handoff = Arc::clone(&admission.handoff);
        let worker = admission.workers.spawn(async move {
            let interval = (lease.ticket.ttl() / 3).max(Duration::from_secs(1));
            let mut ticker = tokio::time::interval_at(lease.issued + interval, interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let reusable = loop {
                tokio::select! {
                    biased;
                    signal = &mut stopped => break signal.is_err(),
                    _ = ticker.tick() => {
                        if let Err(error) = lease.ticket.renew().await {
                            operation.cancel();
                            tracing::warn!(error = %error, "deployment-wide projection admission lease was lost");
                            // The projection still owns its node slot until cancelled
                            // workers have drained, even after the global lease is lost.
                            let _ = stopped.await;
                            break false;
                        }
                    }
                }
            };
            let (lease, _local) = if reusable {
                let Some(parked) = handoff.park(lease, local).await else {
                    return;
                };
                parked
            } else {
                (lease, local)
            };
            if let Err(error) = lease.ticket.release().await {
                tracing::warn!(error = %error, "deployment-wide projection admission release failed");
            }
        });
        Self {
            released: Some(released),
            _local: None,
            worker: Some(worker),
        }
    }

    pub(crate) async fn release(mut self) {
        if let Some(released) = self.released.take() {
            let _ = released.send(());
        }
        // A projection's worker owns its local slot through lease retirement.
        if let Some(worker) = self.worker.take() {
            let _ = worker.await;
        }
    }
}

#[cfg(test)]
#[path = "transfer_admission_tests.rs"]
mod tests;
