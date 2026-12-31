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
use crate::cells::{CommandTiming, RepositoryCell, repository::iceberg_query::MAX_ACTIVE};
use tokio::{sync::oneshot, time::Instant};

type Pending = (Input, oneshot::Sender<Reply>);

#[derive(Clone)]
pub(super) struct Command {
    pub start: Instant,
    pub end: Instant,
    pub timing: CommandTiming,
}

struct Reply {
    outcome: Outcome,
    window: Window,
    collected: Option<Instant>,
    command: Command,
}

#[derive(Default, Clone)]
pub(super) struct Window {
    target: usize,
    wait: Duration,
    release_started: Option<Arc<AtomicBool>>,
}

impl Window {
    pub(super) fn claim(server: &Server, shared: bool, siblings: usize) -> Self {
        if !shared || siblings == 0 {
            return Self::default();
        }
        // A split admission serializes an extra durable write ahead of
        // release. Stop collecting as soon as the other opens arrive.
        let full = server.iceberg.queries.available_permits() == 0;
        Self {
            target: siblings + 1,
            wait: Duration::from_millis(if full { 40 } else { 32 }),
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
        // A partial wait just short of the sibling's arrival pays both the
        // timer and a second serialized commit. Grow the window faster
        // once a second write costs more than the typical scan skew.
        let wait = elapsed
            .saturating_sub(Duration::from_millis(30))
            .saturating_mul(2)
            .max(elapsed / 8)
            .min(elapsed);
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
    flush: Option<(usize, oneshot::Sender<Instant>)>,
}

impl Queue {
    fn push(&mut self, entry: Pending) {
        self.pending.push(entry);
        if let Some((_, signal)) = self
            .flush
            .take_if(|(target, _)| self.pending.len() >= *target)
        {
            let _ = signal.send(Instant::now());
        }
    }

    fn collect_until(&mut self, window: Window) -> Option<oneshot::Receiver<Instant>> {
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
    window: impl FnOnce() -> Result<Window, CatalogError>,
) -> Result<(Outcome, Window), CatalogError> {
    let pressure = server.iceberg.pressure.clone();
    let cell = app::repository_cell(server, repo).map_err(super::super::app_failure)?;
    let immediate = async |input| {
        let (mut outcomes, command) = pressure.observe(send(&cell, vec![input])).await?;
        Ok::<_, CatalogError>(Reply {
            outcome: outcomes.pop().ok_or_else(busy)?,
            window: Window::default(),
            collected: None,
            command,
        })
    };
    let timer = match input.action {
        Action::Begin { .. } => Some(timing::Batch::Claim),
        Action::Finish { .. } => Some(timing::Batch::Release),
        Action::Claim { .. } | Action::Release => None,
        _ => {
            let reply = immediate(input).await?;
            return Ok((accepted(reply.outcome)?, reply.window));
        }
    };
    let submitted = Instant::now();
    let finish = |reply: Reply| {
        if let Some(timer) = timer {
            timer.end(submitted, reply.collected, reply.command);
        }
        Ok((accepted(reply.outcome)?, reply.window))
    };
    let (tx, rx) = oneshot::channel();
    let mut pending = Some((input, tx));
    let (first, ready, deadline) = {
        let mut batches = server.iceberg.batches.0.lock().map_err(|_| busy())?;
        // Retire the opening ticket and enqueue under the same lock. Otherwise
        // the last opener can overtake the first and dispatch a singleton.
        let window = window()?;
        let deadline = submitted + window.wait;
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
        (first, ready, deadline)
    };
    if let Some((input, _)) = pending {
        return finish(immediate(input).await?);
    }
    if first {
        // The first HTTP request may disconnect. Flush its siblings under
        // the server tracker, without holding a lock across the Cell call.
        let batches = server.iceberg.batches.clone();
        server.receives.spawn(async move {
            // A delayed wake must not inflate collection. A follower
            // arriving after the signal spends its whole wait in dispatch.
            let mut collected = match ready {
                Some(ready) => Some(collection_end(deadline, ready).await),
                None => None,
            };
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
                let collected = collected.take();
                if let Ok((outcomes, command)) = pressure.observe(send(&cell, inputs)).await {
                    let window = Window::release(&outcomes, command.end - command.start);
                    for (reply, outcome) in replies.into_iter().zip(outcomes) {
                        let _ = reply.send(Reply {
                            outcome,
                            window: window.clone(),
                            collected,
                            command: command.clone(),
                        });
                    }
                }
            }
        });
    }
    finish(rx.await.map_err(|_| busy())?)
}

async fn collection_end(deadline: Instant, ready: oneshot::Receiver<Instant>) -> Instant {
    match tokio::time::timeout_at(deadline, ready).await {
        Ok(Ok(full)) => full.min(deadline),
        _ => deadline,
    }
}

async fn send(
    cell: &RepositoryCell,
    inputs: Vec<Input>,
) -> Result<(Vec<Outcome>, Command), CatalogError> {
    let identity = app::mutation_identity().map_err(super::super::app_failure)?;
    let started = Instant::now();
    let (result, timing) = cell
        .client
        .timed_command::<Change>(&cell.target, identity, inputs)
        .await
        .map_err(app::Error::Cell)
        .map_err(super::super::app_failure)?;
    let command = Command {
        start: started,
        end: Instant::now(),
        timing,
    };
    Ok((result.output, command))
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
        assert!(ready.try_recv().is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn staggered_git_opens_flush_on_arrival_without_waiting_for_idle_slots() {
        let server = crate::tests::server::fixture_without_cells().await;
        let window = Window::claim(&server, true, 1);
        let deadline = Instant::now() + window.wait;
        let mut queue = Queue::default();
        queue.push(release());
        let ready = queue.collect_until(window).unwrap();
        let (end, arrival) = tokio::join!(collection_end(deadline, ready), async {
            tokio::time::sleep(Duration::from_millis(26)).await;
            queue.push(release());
            Instant::now()
        });
        assert_eq!(end, arrival);
        assert!(end < deadline);
    }

    #[tokio::test]
    async fn only_a_full_node_extends_collection_for_shared_claims() {
        let server = crate::tests::server::fixture_without_cells().await;
        // The small fixture normally has a single slot. Exercise two
        // concurrent opens with spare capacity, then saturate the node.
        let queries = &server.iceberg.queries;
        queries.add_permits(2);
        let slots = queries.available_permits();
        let _opening = queries.try_acquire_many(2).unwrap();
        let ordinary = Window::claim(&server, true, 1);
        assert_eq!(ordinary.target, 2);
        let _held = queries.try_acquire_many((slots - 2) as u32).unwrap();
        let full = Window::claim(&server, true, slots - 1);
        assert!(Window::claim(&server, true, 0).wait.is_zero());
        assert_eq!(full.target, slots);
        assert!(full.wait > ordinary.wait);
        assert!(Window::claim(&server, false, 1).wait.is_zero());
    }

    #[test]
    fn cheap_commits_collect_only_near_simultaneous_completions() {
        let siblings = [const { Outcome::Claimed(None) }; 2];
        let window = Window::release(&siblings, Duration::from_millis(32));
        assert_eq!(window.wait, Duration::from_millis(4));
    }

    #[test]
    fn moderately_expensive_writes_cover_mixed_scan_skew_within_one_write() {
        let siblings = [const { Outcome::Claimed(None) }; 2];
        let elapsed = Duration::from_millis(50);
        let window = Window::release(&siblings, elapsed);
        assert!(window.wait > Duration::from_millis(30) && window.wait < elapsed);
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
    async fn delayed_dispatch_excludes_wakeup_lag_and_late_arrivals_from_collection() {
        for delay in [3, 12] {
            let (tx, rx) = oneshot::channel();
            let start = Instant::now();
            let deadline = start + Duration::from_millis(8);
            tokio::time::advance(Duration::from_millis(delay)).await;
            let full = Instant::now();
            tx.send(full).unwrap();
            tokio::time::advance(Duration::from_millis(10)).await;
            let end = collection_end(deadline, rx).await;
            assert_eq!(end - start, Duration::from_millis(delay.min(8)));
            assert_eq!(end.saturating_duration_since(full), Duration::ZERO);
        }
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
