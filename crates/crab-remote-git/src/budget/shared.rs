use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

use super::{BudgetDimension, BudgetUsage, OperationBudget};
use crate::{Error, Result};

type Rejection = watch::Receiver<Option<Arc<Error>>>;

struct Participant {
    charged: [u64; 14],
    budget: OperationBudget,
    cancellation: CancellationToken,
    rejection: watch::Sender<Option<Arc<Error>>>,
}

#[derive(Default)]
struct State {
    charged: [u64; 14],
    retired: bool,
    participants: HashMap<u64, Participant>,
}

pub(crate) struct SharedLease {
    budget: Option<Arc<SharedBudget>>,
}

impl SharedLease {
    pub(crate) fn release(&mut self) -> bool {
        let Some(budget) = self.budget.take() else {
            return false;
        };
        // Closing admission and removing the last waiter must be atomic: a new
        // caller must never join a producer whose cancellation is inevitable.
        let previous = budget
            .waiters
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                Some(if count == 1 { usize::MAX } else { count - 1 })
            });
        if previous == Ok(1) {
            budget.cancellation.cancel();
            return true;
        }
        false
    }
}

impl Drop for SharedLease {
    fn drop(&mut self) {
        self.release();
    }
}

pub(crate) struct SharedBudget {
    waiters: AtomicUsize,
    state: Mutex<State>,
    cancellation: CancellationToken,
    maximum_participants: usize,
}

impl SharedBudget {
    pub(crate) fn waiters(&self) -> usize {
        let count = self.waiters.load(Ordering::Acquire);
        if count == usize::MAX { 0 } else { count }
    }

    pub(crate) fn new(cancellation: CancellationToken, maximum_participants: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State::default()),
            waiters: AtomicUsize::new(0),
            cancellation: cancellation.child_token(),
            maximum_participants,
        })
    }

    pub(crate) fn cancellation(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    pub(crate) async fn register(
        self: &Arc<Self>,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<Option<(Rejection, SharedLease)>> {
        match self
            .waiters
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < self.maximum_participants).then(|| count + 1)
            }) {
            Ok(_) => {}
            Err(usize::MAX) => return Ok(None),
            Err(count) => {
                return Err(Error::LimitExceeded {
                    limit: "shared read participants",
                    actual: count.saturating_add(1) as u64,
                    maximum: self.maximum_participants as u64,
                });
            }
        }
        let lease = SharedLease {
            budget: Some(self.clone()),
        };
        let mut state = self.state.lock().await;
        if state.retired {
            return Ok(None);
        }
        // Keep departed ledgers until the flight ends: rejoining the same
        // operation must not replay already charged work. Bound tombstones too.
        if !state.participants.contains_key(&budget.id())
            && state.participants.len() >= self.maximum_participants
        {
            return Err(Error::LimitExceeded {
                limit: "shared read participants",
                actual: state.participants.len().saturating_add(1) as u64,
                maximum: self.maximum_participants as u64,
            });
        }
        let charged = state.charged;
        let participant = state.participants.entry(budget.id()).or_insert_with(|| {
            let (rejection, _) = watch::channel(None);
            Participant {
                charged: [0; 14],
                budget: budget.clone(),
                cancellation: cancellation.clone(),
                rejection,
            }
        });
        let receiver = participant.rejection.subscribe();
        // A late waiter must reserve prior work before receiving the shared
        // result; joining after I/O started cannot bypass its own limits.
        if cancellation.is_cancelled() {
            participant
                .rejection
                .send_replace(Some(Arc::new(Error::Cancelled)));
        }
        for dimension in BudgetDimension::ALL {
            if participant.rejection.borrow().is_some() {
                break;
            }
            let total = charged[dimension as usize];
            let prior = participant.charged[dimension as usize];
            if total == prior {
                continue;
            }
            let amount = if dimension == BudgetDimension::Depth {
                total
            } else {
                total - prior
            };
            if let Err(error) = participant.budget.charge(dimension, amount).await {
                participant.rejection.send_replace(Some(Arc::new(error)));
                break;
            }
            participant.charged[dimension as usize] = charged[dimension as usize];
        }
        Ok(Some((receiver, lease)))
    }

    pub(crate) async fn charge(&self, dimension: BudgetDimension, amount: u64) -> Result<()> {
        let mut state = self.state.lock().await;
        let index = dimension as usize;
        let total = if dimension == BudgetDimension::Depth {
            Some(state.charged[index].max(amount))
        } else {
            state.charged[index].checked_add(amount)
        }
        .ok_or(Error::LimitExceeded {
            limit: dimension.label(),
            actual: u64::MAX,
            maximum: u64::MAX,
        })?;
        // Reserve before awaiting participant locks so cancellation cannot leave
        // a participant's ledger ahead of the replay total for later joiners.
        state.charged[index] = total;
        let mut admitted = false;
        for participant in state.participants.values_mut() {
            if participant.rejection.is_closed() || participant.rejection.borrow().is_some() {
                continue;
            }
            let result = if participant.cancellation.is_cancelled() {
                Err(Error::Cancelled)
            } else {
                let amount = if dimension == BudgetDimension::Depth {
                    total
                } else {
                    total - participant.charged[index]
                };
                participant.budget.charge(dimension, amount).await
            };
            match result {
                Ok(()) => {
                    participant.charged[index] = total;
                    admitted = true;
                }
                Err(error) => {
                    participant.rejection.send_replace(Some(Arc::new(error)));
                }
            }
        }
        if !admitted {
            state.retired = true;
            drop(state);
            // The producer has no remaining participant that can accept this
            // I/O, so provider retries must observe terminal cancellation.
            self.cancellation.cancel();
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    pub(crate) async fn usage(&self) -> BudgetUsage {
        BudgetUsage {
            used: self.state.lock().await.charged,
        }
    }

    pub(crate) async fn remaining(&self, dimension: BudgetDimension) -> u64 {
        let remaining = self.live_remaining(dimension).await;
        remaining.into_iter().max().unwrap_or(0)
    }

    /// What is left to the live participant that has the least.
    pub(crate) async fn remaining_for_all(&self, dimension: BudgetDimension) -> u64 {
        let remaining = self.live_remaining(dimension).await;
        remaining.into_iter().min().unwrap_or(0)
    }

    async fn live_remaining(&self, dimension: BudgetDimension) -> Vec<u64> {
        let state = self.state.lock().await;
        let mut remaining = Vec::with_capacity(state.participants.len());
        for participant in state.participants.values() {
            if participant.cancellation.is_cancelled()
                || participant.rejection.is_closed()
                || participant.rejection.borrow().is_some()
            {
                continue;
            }
            remaining.push(participant.budget.remaining(dimension).await);
        }
        remaining
    }
}

#[async_trait::async_trait]
impl crab_storage::ReadAdmission for SharedBudget {
    fn cancellation(&self) -> &CancellationToken {
        &self.cancellation
    }

    async fn received(&self, bytes: u64) {
        let owner = {
            let state = self.state.lock().await;
            // Budgets charge every participant, but a physical response is
            // observed once. Keep the earliest live owner; never replay old
            // traffic to late joiners or lose a frame after the last cancel.
            state
                .participants
                .values()
                .min_by_key(|participant| {
                    let retired = participant.cancellation.is_cancelled()
                        || participant.rejection.is_closed()
                        || participant.rejection.borrow().is_some();
                    (retired, participant.budget.id())
                })
                .map(|participant| participant.budget.clone())
        };
        if let Some(owner) = owner {
            owner.received(bytes).await;
        }
    }

    async fn request(&self) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.charge(BudgetDimension::StorageRequests, 1).await?;
        Ok(())
    }

    async fn bytes(
        &self,
        bytes: u64,
    ) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.charge(BudgetDimension::FetchedBytes, bytes).await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "shared_tests.rs"]
mod tests;
