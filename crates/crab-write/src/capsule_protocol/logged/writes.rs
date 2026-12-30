//! How many writes the installations of one process have under way.
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use tokio::{sync::Semaphore, time::Instant};

/// Writes at a time before any answer shows how quick the origin is.
const FIRST: usize = 32;
/// Writes at a time that even a slow origin gets.
const LEAST: usize = 16;
/// Writes at a time that a quick origin gets. If each takes 40 ms, that makes 3,200 a
/// second. S3 refuses more than 3,500 a second with the same prefix.
pub(super) const MOST: usize = 128;
/// An origin that answers later than this has more writes than it can keep up with.
/// Attempts to renew a node's lease end after two seconds, and wait among those writes.
const SLOW: Duration = Duration::from_millis(500);

/// Shares the origin among all log owners of a process.
///
/// Storage that completes a fixed number of writes a second answers each one later the
/// more of them wait. The leases that keep the process in service wait with them, and a
/// process without its lease has to stop. So slow answers leave fewer writes at a time,
/// and quick ones allow more as long as others wait for their turn.
pub struct OriginWrites {
    turns: Semaphore,
    /// Turns that exist, free or taken.
    count: AtomicUsize,
}

impl Default for OriginWrites {
    fn default() -> Self {
        Self {
            turns: Semaphore::new(FIRST),
            count: AtomicUsize::new(FIRST),
        }
    }
}

impl OriginWrites {
    /// Write once it is this one's turn. A single write takes it, because the time of
    /// several says nothing about the origin.
    pub(in crate::capsule_protocol) async fn take<T>(&self, write: impl Future<Output = T>) -> T {
        // Nobody closes the semaphore.
        let turn = self.turns.acquire().await.ok();
        let started = Instant::now();
        let result = write.await;
        if started.elapsed() > SLOW {
            let fewer = |count| (count > LEAST).then(|| count - 1);
            if self.count.try_update(Relaxed, Relaxed, fewer).is_ok()
                && let Some(turn) = turn
            {
                turn.forget();
            }
        } else if self.turns.available_permits() == 0 {
            // A limit that nobody reached says nothing about more writes than there were.
            let more = |count| (count < MOST).then(|| count + 1);
            if self.count.try_update(Relaxed, Relaxed, more).is_ok() {
                self.turns.add_permits(1);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use futures_util::{StreamExt, stream};
    use tokio::time::{sleep, sleep_until};

    use super::*;

    /// Storage that completes one write after another, or all at once.
    struct Origin {
        answer: Duration,
        /// When it has completed all writes so far, unless it takes any number at a time.
        busy_until: Option<Cell<Instant>>,
        waiting: Cell<usize>,
        most: Cell<usize>,
    }

    impl Origin {
        fn new(answer: Duration, is_serial: bool) -> Self {
            Self {
                answer,
                busy_until: is_serial.then(|| Cell::new(Instant::now())),
                waiting: Cell::new(0),
                most: Cell::new(0),
            }
        }

        async fn write(&self) {
            self.waiting.update(|waiting| waiting + 1);
            self.most.update(|most| most.max(self.waiting.get()));
            match &self.busy_until {
                Some(busy_until) => {
                    let end = busy_until.get().max(Instant::now()) + self.answer;
                    busy_until.set(end);
                    sleep_until(end).await;
                }
                None => sleep(self.answer).await,
            }
            self.waiting.update(|waiting| waiting - 1);
        }

        /// Let `count` writes take turns, all of them at once.
        async fn install(&self, writes: &OriginWrites, count: usize) {
            let work = (0..count).map(|_| writes.take(self.write()));
            stream::iter(work).buffer_unordered(count).count().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_lease_gets_its_turn_beside_the_writes_of_a_busy_process() {
        let origin = Origin::new(Duration::from_millis(20), true);
        let writes = OriginWrites::default();
        origin.install(&writes, 500).await;
        let renewal = async {
            // The installation has all of its writes under way by now.
            sleep(Duration::from_millis(1)).await;
            let started = Instant::now();
            origin.write().await;
            started.elapsed()
        };
        let (renewed, ()) = tokio::join!(renewal, origin.install(&writes, 500));
        assert!(renewed < Duration::from_secs(1), "{renewed:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_quick_origin_gets_more_writes_only_while_others_wait() {
        let origin = Origin::new(Duration::from_millis(40), false);
        let writes = OriginWrites::default();
        for _ in 0..20 {
            origin.install(&writes, FIRST - 1).await;
        }
        assert_eq!(writes.count.load(Relaxed), FIRST);
        origin.install(&writes, 1_000).await;
        assert_eq!(origin.most.get(), MOST);
    }
}
