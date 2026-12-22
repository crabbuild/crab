use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use crab_coordination::{CoordinationError, FixedSlotAdmissionTicket};
use crab_storage::Store;
use tokio::{
    sync::{
        Mutex as AsyncMutex, Notify, OwnedMutexGuard, OwnedSemaphorePermit, RwLock, Semaphore,
        oneshot,
    },
    time::Instant,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const RESOURCE_PREFIX: &str = "http-transfer-admission";
const DATASET_PROJECTION_RESOURCE_PREFIX: &str = "http-dataset-projection-admission";
pub(crate) const DATASET_PROJECTION_CAPACITY: usize = 8;
const PROBE_RESOURCE_PREFIX: &str = "http-transfer-admission-probe";
const PROBE_CAPACITY: usize = 16;
const LEASE_TTL: Duration = Duration::from_secs(5 * 60);
pub(crate) const INTERACTIVE_WAIT: Duration = Duration::from_secs(2);
const HANDOFF_WINDOW: Duration = Duration::from_secs(2);
const HANDOFF_IDLE_GRACE: Duration = Duration::from_millis(150);

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("deployment-wide transfer capacity is busy")]
    Busy,
    #[error("transfer admission was cancelled")]
    Cancelled,
    #[error("deployment-wide transfer admission failed")]
    Coordination(#[from] CoordinationError),
}

pub(crate) struct TransferAdmission {
    store: Store,
    prefix: String,
    resource_prefix: &'static str,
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

impl TransferAdmission {
    pub(crate) fn new(store: Store, prefix: String, capacity: usize) -> Self {
        Self::with_ttl(store, prefix, capacity, LEASE_TTL)
    }

    #[cfg(test)]
    pub(crate) fn store(&self) -> &Store {
        &self.store
    }

    fn with_ttl(store: Store, prefix: String, capacity: usize, lease_ttl: Duration) -> Self {
        Self {
            store,
            prefix,
            resource_prefix: RESOURCE_PREFIX,
            slots: (0..capacity).map(|_| Arc::default()).collect(),
            local_capacity: capacity,
            lease_ttl,
            local: Arc::new(Semaphore::new(capacity)),
            handoff: Arc::new(TicketHandoff::default()),
            workers: TaskTracker::new(),
        }
    }

    pub(crate) fn dataset_projections(&self, local_capacity: usize) -> Self {
        let local_capacity = local_capacity.clamp(1, DATASET_PROJECTION_CAPACITY);
        // Replica budgets vary. Only the local semaphore can vary because all
        // replicas must contend for the same fixed deployment slot inventory.
        Self {
            store: self.store.clone(),
            prefix: self.prefix.clone(),
            resource_prefix: DATASET_PROJECTION_RESOURCE_PREFIX,
            slots: (0..DATASET_PROJECTION_CAPACITY)
                .map(|_| Arc::default())
                .collect(),
            local_capacity,
            lease_ttl: self.lease_ttl,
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

    pub(crate) async fn try_acquire(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<TransferPermit, Error> {
        // Immediate requests can select distinct tickets at the same time.
        // A queued Git transfer takes the exclusive turn, blocking new readers
        // until it has selected a parked ticket or a local slot.
        let turn = self.handoff.turn.try_read().map_err(|_| Error::Busy)?;
        // A non-queued transfer can consume a parked Git slot but keeps its
        // original synchronous local release on drop.
        let recycle = self.resource_prefix == DATASET_PROJECTION_RESOURCE_PREFIX;
        if let Some(permit) = self.take_handoff(cancellation, recycle)? {
            return Ok(permit);
        }
        let local = Arc::clone(&self.local)
            .try_acquire_owned()
            .map_err(|_| Error::Busy)?;
        drop(turn);
        self.claim(local, cancellation, recycle).await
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
            match self.claim(local, cancellation, true).await {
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
        let _turn = pool.turn.write().await;
        loop {
            // Register first so a ticket parked before the first poll can
            // still wake this reader after it has looked at the pool.
            let ready = pool.ready.notified();
            if let Some(permit) = self.take_handoff(cancellation, true)? {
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
        recycle: bool,
    ) -> Result<Option<TransferPermit>, Error> {
        if cancellation.is_cancelled() || self.local.is_closed() {
            return Err(Error::Cancelled);
        }
        Ok(self
            .handoff
            .take()
            .map(|(lease, local)| TransferPermit::start(local, lease, cancellation, self, recycle)))
    }

    async fn claim(
        &self,
        local: OwnedSemaphorePermit,
        cancellation: &CancellationToken,
        recycle: bool,
    ) -> Result<TransferPermit, Error> {
        if cancellation.is_cancelled() || self.local.is_closed() {
            return Err(Error::Cancelled);
        }
        let mut ticket = FixedSlotAdmissionTicket::new(
            self.store.inner(),
            &self.prefix,
            self.resource_prefix,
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
                    after_receive: false,
                };
                return Ok(TransferPermit::start(
                    local,
                    lease,
                    cancellation,
                    self,
                    recycle,
                ));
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
    after_receive: bool,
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
    turn: RwLock<()>,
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
        mut lease: Lease,
        local: OwnedSemaphorePermit,
        receive: bool,
    ) -> Option<(Lease, OwnedSemaphorePermit)> {
        // A completed receive can outlast the negotiation window. Offer one
        // final handoff before the original renewal deadline, then return
        // the slot to the deployment even under continuous local traffic.
        if lease.after_receive {
            return Some((lease, local));
        }
        lease.after_receive = receive;
        let now = Instant::now();
        let renewal = lease.ticket.ttl() / 3;
        // A new push also negotiates refs. Bound idle retention to a quarter
        // of the interactive admission wait, including across replicas.
        let (idle, window) = if receive {
            (INTERACTIVE_WAIT / 4, renewal)
        } else {
            (HANDOFF_IDLE_GRACE, HANDOFF_WINDOW.min(renewal))
        };
        let until = (now + idle).min(lease.issued + window);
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

enum Finish {
    Release,
    Receive,
}

pub(crate) struct TransferPermit {
    finished: Option<oneshot::Sender<Finish>>,
    local: Option<OwnedSemaphorePermit>,
    _worker: Option<tokio::task::JoinHandle<()>>,
}

impl TransferPermit {
    fn start(
        local: OwnedSemaphorePermit,
        mut lease: Lease,
        cancellation: &CancellationToken,
        admission: &TransferAdmission,
        recycle: bool,
    ) -> Self {
        let (finished, mut stopped) = oneshot::channel();
        let operation = cancellation.clone();
        let (local, handoff) = if recycle {
            (None, Some((Arc::clone(&admission.handoff), local)))
        } else {
            (Some(local), None)
        };
        let worker = admission.workers.spawn(async move {
            let interval = (lease.ticket.ttl() / 3).max(Duration::from_secs(1));
            let mut ticker = tokio::time::interval_at(lease.issued + interval, interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let finish = loop {
                tokio::select! {
                    biased;
                    signal = &mut stopped => break signal.ok(),
                    _ = ticker.tick() => {
                        if let Err(error) = lease.ticket.renew().await {
                            operation.cancel();
                            tracing::warn!(error = %error, "deployment-wide transfer admission lease was lost");
                            // A queued transfer still owns its node slot until cancelled
                            // workers have drained, even after the global lease is lost.
                            if handoff.is_some() {
                                let _ = stopped.await;
                            }
                            break Some(Finish::Release);
                        }
                    }
                }
            };
            let (lease, _local) = match handoff {
                Some((handoff, local)) if !matches!(finish, Some(Finish::Release)) => {
                    let receive = matches!(finish, Some(Finish::Receive));
                    let Some((lease, local)) = handoff.park(lease, local, receive).await else {
                        return;
                    };
                    (lease, Some(local))
                }
                Some((_, local)) => (lease, Some(local)),
                None => (lease, None),
            };
            if let Err(error) = lease.ticket.release().await {
                tracing::warn!(error = %error, "deployment-wide transfer admission release failed");
            }
        });
        Self {
            finished: Some(finished),
            local,
            _worker: Some(worker),
        }
    }

    pub(crate) fn finish_receive(mut self) {
        // The tracked worker retains both permits until handoff or release.
        if let Some(finished) = self.finished.take() {
            let _ = finished.send(Finish::Receive);
        }
    }

    pub(crate) async fn release(mut self) {
        if let Some(finished) = self.finished.take() {
            let _ = finished.send(Finish::Release);
        }
        // Ordinary transfers release their local slot independently. A
        // queued transfer's worker owns its local slot through lease retirement.
        self.local.take();
        if let Some(worker) = self._worker.take() {
            let _ = worker.await;
        }
    }
}

#[cfg(test)]
#[path = "transfer_admission_tests.rs"]
mod tests;
