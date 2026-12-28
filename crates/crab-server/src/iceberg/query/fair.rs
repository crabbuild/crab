//! Share a host's background slots across the live heads of durable queues.
use crate::cells::repository::iceberg_queue::Share;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use uuid::Uuid;

type Account = [u8; 32];

#[derive(Default)]
pub(in crate::iceberg) struct Scheduler(Mutex<Queue>);

#[derive(Default)]
struct Queue {
    waiting: Vec<Waiter>,
    spent: HashMap<Scope, (i64, Instant)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Scope {
    Organization(Uuid),
    Account(Account),
}

#[derive(Clone, Copy)]
struct Job {
    id: Uuid,
    org: Option<Uuid>,
    account: Account,
    share: Share,
}

struct Waiter {
    job: Job,
    send: oneshot::Sender<OwnedSemaphorePermit>,
}

impl Job {
    // Input count is known without opening a manifest. Reconcile the
    // provisional charge with occupied worker time on release.
    fn estimate(self) -> i64 {
        1000 * i64::from(self.share.inputs.clamp(1, 2))
    }

    fn weighted(self, ms: i64) -> i64 {
        ms * 8 / i64::from(self.share.weight.clamp(1, 8))
    }
}

impl Queue {
    fn debit(&mut self, job: Job, ms: i64) {
        let now = Instant::now();
        let mut add = |scope: Scope, cost: i64| {
            if self.spent.len() >= 512
                && !self.spent.contains_key(&scope)
                && let Some(old) = self
                    .spent
                    .iter()
                    .min_by_key(|(_, (_, at))| *at)
                    .map(|(k, _)| *k)
            {
                self.spent.remove(&old);
            }
            let value = self.spent.entry(scope).or_insert((0, now));
            *value = ((value.0 + cost).max(0), now);
        };
        if let Some(org) = job.org {
            add(Scope::Organization(org), ms * 8);
        }
        add(Scope::Account(job.account), job.weighted(ms));
    }

    fn next(&self, now: i64) -> Option<usize> {
        let used = |scope| self.spent.get(&scope).map_or(0, |v| v.0);
        self.waiting
            .iter()
            .enumerate()
            .min_by_key(|(_, w)| {
                let j = w.job;
                let at = j.share.submitted;
                // No weight can starve a job past half the queue lifetime.
                if now.saturating_sub(at) >= 60_000 {
                    return (0, at, 0, at);
                }
                let account = used(Scope::Account(j.account)) + j.weighted(j.estimate());
                let tenant = j
                    .org
                    .map_or(account, |org| used(Scope::Organization(org)) + 8000);
                (1, tenant, account, at)
            })
            .map(|(i, _)| i)
    }

    fn prune(&mut self) {
        self.waiting.retain(|w| !w.send.is_closed());
        self.spent
            .retain(|_, (_, at)| at.elapsed() < Duration::from_secs(120));
    }
}

impl Scheduler {
    pub(super) async fn acquire(
        &self,
        slots: &Arc<Semaphore>,
        org: Option<Uuid>,
        account: Account,
        id: Uuid,
        share: Share,
    ) -> Option<Turn<'_>> {
        let job = Job {
            id,
            org,
            account,
            share,
        };
        let (send, mut recv) = oneshot::channel();
        {
            let mut q = self.0.lock().ok()?;
            q.prune();
            if q.waiting.len() >= 64 || q.waiting.iter().any(|w| w.job.id == id) {
                return None;
            }
            q.waiting.push(Waiter { job, send });
        }
        // All contenders donate their semaphore acquisition to the best
        // eligible waiter. No worker or Directory reservation while waiting.
        let grant = async {
            tokio::task::yield_now().await;
            loop {
                tokio::select! {
                    biased;
                    result=&mut recv=>return result.ok(),
                    permit=slots.clone().acquire_owned()=>{
                        let mut q=self.0.lock().ok()?;
                        q.prune();
                        let i=q.next(crate::cells::unix_now_ms().ok()?)?;
                        let winner=q.waiting.remove(i);
                        if winner.send.send(permit.ok()?).is_ok(){q.debit(winner.job,winner.job.estimate());}
                    }
                }
            }
        };
        // The durable alarm retries after ten seconds. Do not accumulate
        // overlapping waiters or hold up later repository wakes indefinitely.
        let permit = tokio::time::timeout(Duration::from_secs(9), grant)
            .await
            .ok()??;
        Some(Turn {
            scheduler: self,
            job,
            start: None,
            _permit: permit,
        })
    }
}

pub(super) struct Turn<'a> {
    scheduler: &'a Scheduler,
    job: Job,
    start: Option<Instant>,
    _permit: OwnedSemaphorePermit,
}

impl Turn<'_> {
    pub(super) fn started(&mut self) {
        self.start = Some(Instant::now());
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        // Quota refusals and fenced deliveries consumed no execution share.
        let measured = self
            .start
            .map_or(0, |t| t.elapsed().as_millis().clamp(100, 60_000) as i64);
        if let Ok(mut q) = self.scheduler.0.lock() {
            q.debit(self.job, measured - self.job.estimate());
        }
    }
}

#[cfg(test)]
#[path = "fair_tests.rs"]
mod tests;
