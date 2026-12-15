//! Coalesce overlapping admissions and releases into one Repository Cell
//! commit. Task payloads and recovery transitions always travel individually.
use std::{collections::HashMap, sync::Mutex};

use super::*;
use crate::cells::{RepositoryCell, repository::iceberg_query::MAX_ACTIVE};
use tokio::sync::oneshot;

type Pending = (Input, oneshot::Sender<(Outcome, Window)>);

#[derive(Default, Clone, Copy)]
pub(super) struct Window {
    target: usize,
    wait: Duration,
}

impl Window {
    pub(super) fn claim(shared: bool) -> Self {
        if shared {
            Self {
                target: MAX_ACTIVE,
                wait: Duration::from_millis(4),
            }
        } else {
            Self::default()
        }
    }

    fn release(outcomes: &[Outcome], elapsed: Duration) -> Self {
        // Only siblings actually admitted together are likely to finish
        // together. Bound the wait by the cost of a real Cell round trip.
        let target = outcomes
            .iter()
            .filter(|outcome| matches!(outcome, Outcome::Claimed(_)))
            .count();
        Self {
            target,
            wait: (elapsed / 4).min(Duration::from_millis(40)),
        }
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
    let (first, ready) = {
        let mut batches = server.iceberg.batches.0.lock().map_err(|_| busy())?;
        let first = !batches.contains_key(&repo.id);
        let queue = batches.entry(repo.id).or_default();
        if queue.pending.len() < MAX_ACTIVE
            && let Some(entry) = pending.take()
        {
            queue.push(entry);
        }
        let ready = if first {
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
                let _ = tokio::time::timeout(window.wait, ready).await;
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
                let started = tokio::time::Instant::now();
                if let Ok(outcomes) = pressure.observe(send(&cell, inputs)).await {
                    let release = Window::release(&outcomes, started.elapsed());
                    for (reply, outcome) in replies.into_iter().zip(outcomes) {
                        let _ = reply.send((outcome, release));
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
}
