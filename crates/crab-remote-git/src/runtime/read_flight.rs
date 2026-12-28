use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::Arc;

use futures_util::FutureExt;
use tokio::sync::{Mutex, Semaphore, watch};
use tokio_util::sync::CancellationToken;

use super::RemoteGitRuntime;
use crate::budget::{OperationBudget, SharedBudget};
use crate::{Error, Result};

// Followers and departed ledgers need a bound independent of producer slots.
const MAX_SHARED_PARTICIPANTS: usize = 256;

#[derive(Clone)]
struct Flight<T: Clone> {
    receiver: watch::Receiver<Option<std::result::Result<T, Arc<Error>>>>,
    budget: Arc<SharedBudget>,
}

pub(super) struct ReadFlights<K, T: Clone> {
    access: crate::CacheAccess,
    flights: Mutex<HashMap<K, Flight<T>>>,
}

impl<K, T> ReadFlights<K, T>
where
    K: Clone + Eq + Hash + Send + Sync + 'static,
    T: Clone + Send + Sync + 'static,
{
    pub(super) fn new(access: crate::CacheAccess) -> Arc<Self> {
        Arc::new(Self {
            access,
            flights: Mutex::new(HashMap::new()),
        })
    }

    pub(super) async fn len(&self) -> usize {
        self.flights.lock().await.len()
    }

    pub(super) async fn waiters(&self) -> usize {
        self.flights
            .lock()
            .await
            .values()
            .map(|flight| flight.budget.waiters())
            .sum()
    }

    pub(super) async fn run<F, Fut>(
        self: &Arc<Self>,
        runtime: &Arc<RemoteGitRuntime>,
        key: K,
        cancellation: &CancellationToken,
        budget: &OperationBudget,
        admission: &Arc<Semaphore>,
        work: F,
    ) -> Result<T>
    where
        F: FnOnce(CancellationToken, Arc<SharedBudget>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        let mut work = Some(work);
        let (flight, mut rejection, mut lease) = loop {
            let existing = self.flights.lock().await.get(&key).cloned();
            let (flight, registered) = if let Some(flight) = existing {
                (flight, None)
            } else {
                let permit = tokio::select! {
                    biased;
                    () = cancellation.cancelled() => return Err(Error::Cancelled),
                    permit = Arc::clone(admission).acquire_owned() => permit.map_err(|_| Error::Cancelled)?,
                };
                let mut flights = self.flights.lock().await;
                if let Some(flight) = flights.get(&key) {
                    drop(permit);
                    (flight.clone(), None)
                } else {
                    let (sender, receiver) = watch::channel(None);
                    let shared_budget = SharedBudget::new(
                        runtime.background_cancellation(),
                        MAX_SHARED_PARTICIPANTS,
                    );
                    let registered = shared_budget.register(budget, cancellation).await?;
                    let flight = Flight {
                        receiver,
                        budget: shared_budget.clone(),
                    };
                    flights.insert(key.clone(), flight.clone());
                    let registry = self.clone();
                    let task_key = key.clone();
                    let cancellation = shared_budget.cancellation();
                    let task_work = work.take().ok_or(Error::InternalInvariant {
                        invariant: "new immutable read flight has no work",
                    })?;
                    // Callers nest these reads deeply, so their types end here.
                    let mut producer = async move {
                        let result = task_work(cancellation, shared_budget.clone())
                            .await
                            .map_err(Arc::new);
                        // A rejected producer can be replaced before it exits;
                        // retiring it must not remove that replacement flight.
                        registry.retire(&task_key, &shared_budget).await;
                        drop(permit);
                        let _ = sender.send(Some(result));
                    }
                    .boxed();
                    drop(flights);
                    // Memory answers many reads at once. Only one that has to
                    // wait needs a task, so that it can outlive this caller.
                    if futures_util::poll!(&mut producer).is_pending() {
                        runtime.tasks.spawn(producer);
                    }
                    (flight, registered)
                }
            };
            let registered = match registered {
                Some(registered) => Some(registered),
                None => flight.budget.register(budget, cancellation).await?,
            };
            if let Some((rejection, lease)) = registered {
                if work.is_some() {
                    runtime
                        .metrics()
                        .record_cache(self.access, crate::CacheOutcome::Coalesced, 1);
                }
                break (flight, rejection, lease);
            }
            // All previous participants rejected further work. Fresh callers
            // start a producer instead of inheriting another budget's failure.
            self.retire(&key, &flight.budget).await;
        };
        let mut receiver = flight.receiver;
        let mut result = loop {
            if let Some(source) = rejection.borrow().clone() {
                break Err(Error::from_shared(source));
            }
            let completed = receiver.borrow().clone();
            if let Some(result) = completed {
                break Ok(result);
            }
            tokio::select! {
                biased;
                () = cancellation.cancelled() => break Err(Error::Cancelled),
                changed = rejection.changed() => {
                    if changed.is_err() { break Err(Error::Cancelled); }
                }
                changed = receiver.changed() => {
                    if changed.is_err() {
                        break Err(Error::InternalInvariant {
                            invariant: "immutable read flight ended without a result",
                        });
                    }
                }
            }
        };
        // The last live caller owns joining cleanup. Dropped futures cancel via
        // the lease guard; runtime shutdown still tracks and joins that work.
        if lease.release() {
            while receiver.borrow().is_none() {
                if receiver.changed().await.is_err() {
                    break;
                }
            }
            // Draining a cancelled producer must not hide a semantic failure
            // that completed concurrently with the cancellation request.
            if matches!(result, Err(Error::Cancelled))
                && let Some(Err(source)) = receiver.borrow().clone()
            {
                result = Ok(Err(source));
            }
        }
        drop(receiver);
        result?.map_err(Error::from_shared)
    }

    async fn retire(&self, key: &K, budget: &Arc<SharedBudget>) {
        let mut flights = self.flights.lock().await;
        if flights
            .get(key)
            .is_some_and(|flight| Arc::ptr_eq(&flight.budget, budget))
        {
            flights.remove(key);
        }
    }
}

#[cfg(test)]
#[path = "read_flight_tests.rs"]
mod tests;
