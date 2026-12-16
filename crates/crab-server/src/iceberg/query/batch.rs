//! Coalesce overlapping admissions and releases into one Repository Cell
//! commit. Task payloads and recovery transitions always travel individually.
use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use super::*;
use crate::cells::{RepositoryCell, repository::iceberg_query::MAX_ACTIVE};
use tokio::{sync::oneshot, time::Instant};

type Pending = (Input, oneshot::Sender<(Outcome, Window)>);

#[derive(Default, Clone)]
pub(super) struct Window {
    target: usize,
    wait: Duration,
    release_started: Option<Arc<AtomicBool>>,
}

impl Window {
    pub(super) fn claim(server: &Server, shared: bool) -> Self {
        if !shared {
            return Self::default();
        }
        // At capacity a split admission can block the first releases
        // behind a second durable claim. Give concurrent Git opens time
        // to catch up, but never wait for unoccupied slots.
        let available = server.iceberg.queries.available_permits();
        Self {
            target: server
                .cell_capacity
                .iceberg_slots()
                .saturating_sub(available),
            wait: Duration::from_millis(if available == 0 { 20 } else { 4 }),
            release_started: None,
        }
    }

    fn release(outcomes: &[Outcome], elapsed: Duration) -> Self {
        // Only siblings actually admitted together are likely to finish
        // together. Bound the wait by the cost of a real Cell round trip.
        let target = outcomes
            .iter()
            .filter(|outcome| matches!(outcome, Outcome::Claimed(_)))
            .count();
        if target < 2 {
            return Self::default();
        }
        // Mixed scans often finish about 30 ms apart. On fast storage
        // collecting near-simultaneous completions is cheaper than waiting
        // almost that long and still paying for a second commit.
        let wait = elapsed
            .saturating_sub(Duration::from_millis(30))
            .max(elapsed / 8);
        Self {
            target,
            wait: wait.min(Duration::from_millis(20 * target as u64)),
            release_started: Some(Arc::new(AtomicBool::new(false))),
        }
    }

    fn begin(&self) -> bool {
        // The first submission consumes the group's only collection window,
        // even if another commit is already collecting arrivals. A straggler
        // must never start a second timer for siblings that already left.
        self.release_started
            .as_ref()
            .is_none_or(|started| !started.swap(true, Ordering::Relaxed))
    }
}

#[derive(Default)]
struct Queue {
    pending: Vec<Pending>,
    flush: Option<(usize, oneshot::Sender<()>)>,
}

impl Queue {
    fn push(&mut self, entry: Pending) {
        self.pending.push(entry);
        if let Some((_, signal)) = self
            .flush
            .take_if(|(target, _)| self.pending.len() >= *target)
        {
            let _ = signal.send(());
        }
    }

    fn collect_until(&mut self, window: Window) -> Option<oneshot::Receiver<()>> {
        if window.target <= self.pending.len() || window.wait < Duration::from_millis(1) {
            return None;
        }
        let (signal, ready) = oneshot::channel();
        self.flush = Some((window.target, signal));
        Some(ready)
    }
}

#[derive(Default)]
pub(in crate::iceberg) struct Batches(Mutex<HashMap<Uuid, Queue>>);

pub(super) async fn submit(
    server: &Server,
    repo: &Repository,
    input: Input,
    window: Window,
) -> Result<(Outcome, Window), CatalogError> {
    let pressure = server.iceberg.pressure.clone();
    let cell = app::repository_cell(server, repo).map_err(super::super::app_failure)?;
    let immediate = async |input| {
        let outcome = pressure
            .observe(send(&cell, vec![input]))
            .await?
            .pop()
            .ok_or_else(busy)?;
        Ok((accepted(outcome)?, Window::default()))
    };
    if !matches!(
        input.action,
        Action::Claim { .. } | Action::Release | Action::Begin { .. } | Action::Finish { .. }
    ) {
        return immediate(input).await;
    }
    let (tx, rx) = oneshot::channel();
    let mut pending = Some((input, tx));
    let deadline = Instant::now() + window.wait;
    let (first, ready) = {
        let mut batches = server.iceberg.batches.0.lock().map_err(|_| busy())?;
        let first = !batches.contains_key(&repo.id);
        let queue = batches.entry(repo.id).or_default();
        if queue.pending.len() < MAX_ACTIVE
            && let Some(entry) = pending.take()
        {
            queue.push(entry);
        }
        let ready = if window.begin() && first {
            queue.collect_until(window)
        } else {
            None
        };
        (first, ready)
    };
    if let Some((input, _)) = pending {
        return immediate(input).await;
    }
    if first {
        // The first HTTP request may disconnect. Flush its siblings under
        // the server tracker, without holding a lock across the Cell call.
        let batches = server.iceberg.batches.clone();
        server.receives.spawn(async move {
            if let Some(ready) = ready {
                let _ = tokio::time::timeout_at(deadline, ready).await;
            }
            loop {
                // The Cell serializes commits. Collect arrivals during that
                // round trip, with no batching timer on the isolated path.
                let batch = {
                    let Ok(mut pending) = batches.0.lock() else {
                        return;
                    };
                    let Some(queued) = pending.get_mut(&cell.target) else {
                        return;
                    };
                    if queued.pending.is_empty() {
                        pending.remove(&cell.target);
                        return;
                    }
                    std::mem::take(queued).pending
                };
                let (inputs, replies): (Vec<_>, Vec<_>) = batch.into_iter().unzip();
                let started = Instant::now();
                if let Ok(outcomes) = pressure.observe(send(&cell, inputs)).await {
                    let release = Window::release(&outcomes, started.elapsed());
                    for (reply, outcome) in replies.into_iter().zip(outcomes) {
                        let _ = reply.send((outcome, release.clone()));
                    }
                }
            }
        });
    }
    let (outcome, window) = rx.await.map_err(|_| busy())?;
    Ok((accepted(outcome)?, window))
}

async fn send(cell: &RepositoryCell, inputs: Vec<Input>) -> Result<Vec<Outcome>, CatalogError> {
    let identity = app::mutation_identity().map_err(super::super::app_failure)?;
    app::command_output(
        cell.client
            .command::<Change>(&cell.target, identity, inputs)
            .await,
    )
    .map_err(super::super::app_failure)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release() -> Pending {
        let attempt = Attempt {
            request: Uuid::now_v7(),
            lease: Uuid::now_v7(),
        };
        (
            Input {
                attempt,
                action: Action::Release,
            },
            oneshot::channel().0,
        )
    }

    #[test]
    fn releases_flush_as_soon_as_admitted_siblings_arrive() {
        let mut queue = Queue::default();
        queue.push(release());
        let claimed = || Outcome::Claimed(Some("commit".into()));
        let single = Window::release(&[claimed(), Outcome::Busy], Duration::from_secs(1));
        assert!(queue.collect_until(single).is_none());
        let siblings = [claimed(), Outcome::Conflict, claimed()];
        let window = Window::release(&siblings, Duration::from_secs(1));
        assert_eq!(window.wait, Duration::from_millis(40));
        let mut ready = queue.collect_until(window).unwrap();
        assert_eq!(ready.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        queue.push(release());
        assert_eq!(ready.try_recv(), Ok(()));
    }

    #[tokio::test]
    async fn only_a_full_node_extends_collection_for_shared_claims() {
        let server = crate::tests::server::fixture_without_cells().await;
        let slots = server.iceberg.queries.available_permits();
        let ordinary = Window::claim(&server, true);
        let _held = server
            .iceberg
            .queries
            .try_acquire_many(slots as u32)
            .unwrap();
        let full = Window::claim(&server, true);
        assert_eq!(full.target, slots);
        assert!(full.wait > ordinary.wait);
        assert!(Window::claim(&server, false).wait.is_zero());
    }

    #[test]
    fn cheap_commits_collect_only_near_simultaneous_completions() {
        let siblings = [const { Outcome::Claimed(None) }; 2];
        let window = Window::release(&siblings, Duration::from_millis(32));
        assert_eq!(window.wait, Duration::from_millis(4));
    }

    #[tokio::test(start_paused = true)]
    async fn mixed_scans_join_the_first_release_before_the_deadline() {
        let outcomes = [const { Outcome::Claimed(None) }; MAX_ACTIVE];
        let window = Window::release(&outcomes, Duration::from_millis(60));
        let sibling = window.clone();
        let mut queue = Queue::default();
        let started = Instant::now();
        let deadline = started + window.wait;
        queue.push(release());
        assert!(window.begin());
        let ready = queue.collect_until(window).unwrap();
        queue.push(release());
        let (flushed, ()) = tokio::join!(tokio::time::timeout_at(deadline, ready), async {
            tokio::time::sleep(Duration::from_millis(26)).await;
            assert!(!sibling.begin());
            queue.push(release());
            queue.push(release());
        });
        flushed.unwrap().unwrap();
        assert!(Instant::now() < deadline);
    }

    #[tokio::test(start_paused = true)]
    async fn late_release_cannot_reopen_an_expired_collection_window() {
        let outcomes = [const { Outcome::Claimed(None) }; MAX_ACTIVE];
        let window = Window::release(&outcomes, Duration::from_secs(1));
        let late = window.clone();
        let mut queue = Queue::default();
        queue.push(release());
        let deadline = Instant::now() + window.wait;
        assert!(window.begin());
        let ready = queue.collect_until(window).unwrap();
        // A delayed dispatcher must not add another full wait.
        tokio::time::advance(Duration::from_millis(90)).await;
        let resumed = Instant::now();
        assert!(tokio::time::timeout_at(deadline, ready).await.is_err());
        assert_eq!(Instant::now(), resumed);
        assert!(!late.begin());
        assert!(Window::release(&outcomes, Duration::from_secs(1)).begin());
    }
}
