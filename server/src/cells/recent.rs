//! Shared Cell reads for Git authorization and concurrent catalog lookups.
//!
//! A push or fetch relies on access and organization policy that it read within the
//! last [`Authority`]. Several requests can rely on one read, because every change that
//! can refuse one of them waits for that time before it reports success.

use std::{
    cell::Cell,
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

use bytes::Bytes;
use tokio::sync::OnceCell;

use super::{Error, Result, application::Reply, repository::git_log::Authority};

tokio::task_local! {
    /// How long a request may rely on what this task has read so far.
    static UNTIL: Cell<Authority>;
}

/// Read what authorizes a push or fetch, and tell how long it may rely on that.
///
/// A Cell's answer can come from the read of another request. It can be older than a
/// grant that was just reported, so never refuse a request because of these reads.
/// Repeat them outside this function first. Do the same if this returns nothing: one of
/// the reads began so long ago that it can lack a removal that was reported since.
pub(crate) async fn authorize<T>(reads: impl Future<Output = T>) -> Option<(T, Authority)> {
    let reads = async {
        let output = reads.await;
        (output, UNTIL.with(Cell::get))
    };
    let read = UNTIL.scope(Cell::new(Authority::begin()), reads).await;
    Some(read).filter(|(_, until)| until.is_current())
}

struct Answer {
    until: Authority,
    /// Missing after a failure. Its reader reports that to its own request alone.
    reply: Option<Reply>,
}

impl Answer {
    fn is_usable(&self) -> bool {
        self.reply.is_some() && self.until.is_shareable()
    }
}

type Slot = Arc<OnceCell<Answer>>;

/// Whether a request can still use `slot` or waits for it.
fn is_needed(slot: &Slot) -> bool {
    match slot.get() {
        Some(answer) => answer.is_usable(),
        None => Arc::strong_count(slot) > 1,
    }
}

/// What requests that ask the same share.
#[derive(Default)]
struct Shared {
    current: Slot,
    /// Read in the background, so that frequent requests never wait for a Cell.
    next: Option<Slot>,
}

impl Shared {
    /// Turn to the next answer once it arrived, or once the current one is too old.
    fn advance(&mut self) {
        let is_usable = |slot: &Slot| slot.get().is_some_and(Answer::is_usable);
        let is_over = self.current.get().is_some() && !is_usable(&self.current);
        if (is_over || self.next.as_ref().is_some_and(is_usable))
            && let Some(next) = self.next.take()
        {
            self.current = next;
        }
    }

    fn is_needed(&self) -> bool {
        is_needed(&self.current) || self.next.as_ref().is_some_and(is_needed)
    }
}

#[derive(Default)]
struct FreshReads {
    active: tokio::sync::Mutex<()>,
    waiting: Mutex<Arc<OnceCell<Reply>>>,
}

impl FreshReads {
    async fn read(&self, ask: impl Future<Output = Result<Reply>>) -> Result<Reply> {
        let waiting = || self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        let batch = Arc::clone(&waiting());
        let read = async {
            let _active = self.active.lock().await;
            {
                // Close enrollment before dispatch. A later reader must see any
                // completed revocation. A cancelled leader can leave a detached
                // batch whose replacement must not displace the next batch.
                let mut next = waiting();
                if Arc::ptr_eq(&batch, &next) {
                    *next = Arc::default();
                }
            }
            ask.await
        };
        batch.get_or_try_init(|| read).await.cloned()
    }
}

/// Authorization answers and pending fresh reads have separate lifetimes.
#[derive(Default)]
pub(super) struct Recent {
    answers: Mutex<HashMap<Bytes, Shared>>,
    pending: Mutex<HashMap<Bytes, Arc<FreshReads>>>,
}

impl Recent {
    /// Whether the current reads authorize a request and may share their answers.
    pub(super) fn applies() -> bool {
        UNTIL.try_with(|_| ()).is_ok()
    }

    /// Only combine identical reads that have yet to start. The key includes
    /// the Cell address, operation and the complete serialized input.
    pub(super) async fn fresh(
        &self,
        request: Bytes,
        ask: impl Future<Output = Result<Reply>>,
    ) -> Result<Reply> {
        let reads = {
            let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            if pending.len() == pending.capacity() {
                pending.retain(|_, reads| Arc::strong_count(reads) > 1);
            }
            Arc::clone(pending.entry(request).or_default())
        };
        reads.read(ask).await
    }

    /// Answer a read from memory, or `ask` once for every request that waits for it.
    pub(super) async fn answer<F>(&self, request: Bytes, ask: impl Fn() -> F) -> Result<Reply>
    where
        F: Future<Output = Result<Reply>> + Send + 'static,
    {
        let (slot, next) = self.slot(request);
        if let Some(next) = next {
            let ask = ask();
            tokio::spawn(async move {
                let read = async {
                    let until = Authority::begin();
                    let reply = ask.await.ok();
                    Answer { until, reply }
                };
                next.get_or_init(|| read).await;
            });
        }
        let mut failure = None;
        let read = async {
            let until = Authority::begin();
            let reply = ask().await.map_err(|error| failure = Some(error)).ok();
            Answer { until, reply }
        };
        // Dropping this read elects another request that waits for the answer.
        let answer = slot.get_or_init(|| read).await;
        match &answer.reply {
            Some(reply) => {
                UNTIL.with(|until| until.set(until.get().min(answer.until)));
                Ok(reply.clone())
            }
            None => Err(failure.unwrap_or(Error::Unavailable)),
        }
    }

    /// Choose the answer for a request, and a slot to fill for later ones if it ages.
    fn slot(&self, request: Bytes) -> (Slot, Option<Slot>) {
        let mut answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(shared) = answers.get_mut(&request) {
            shared.advance();
            let current = Arc::clone(&shared.current);
            match current.get() {
                Some(answer) if answer.is_usable() => {
                    let is_due = answer.until.is_aging() && shared.next.is_none();
                    let next = is_due.then(Slot::default);
                    if is_due {
                        shared.next.clone_from(&next);
                    }
                    return (current, next);
                }
                Some(_) => {}
                None => return (current, None),
            }
        }
        if answers.len() == answers.capacity() {
            // Only answers that a request can still use make the map grow.
            answers.retain(|_, shared| shared.is_needed());
        }
        let shared = Shared::default();
        let slot = Arc::clone(&shared.current);
        answers.insert(request, shared);
        (slot, None)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicU64, Ordering},
        time::Duration,
    };

    use super::*;

    /// A Cell that answers each read with the number of reads so far.
    #[derive(Default)]
    struct Reads(AtomicU64);

    impl Reads {
        async fn next(self: Arc<Self>) -> Result<Reply> {
            tokio::task::yield_now().await;
            Ok(Reply {
                revision: self.0.fetch_add(1, Ordering::Relaxed) + 1,
                rejected: false,
                output: serde_json::Value::Null,
            })
        }

        async fn through(self: &Arc<Self>, recent: &Recent, request: &'static str) -> u64 {
            let ask = || Arc::clone(self).next();
            let answer = recent.answer(Bytes::from_static(request.as_bytes()), ask);
            answer.await.unwrap().revision
        }
    }

    async fn authorized<T>(reads: impl Future<Output = T>) -> (T, Authority) {
        authorize(reads).await.unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fresh_reads_share_only_the_next_dispatch_after_cancellation() {
        let recent = Recent::default();
        let reads = Arc::<Reads>::default();
        let key = Bytes::from_static(b"policy");
        let mut active = Box::pin(recent.fresh(key.clone(), std::future::pending()));
        assert!(futures_util::poll!(&mut active).is_pending());
        let read = || recent.fresh(key.clone(), Arc::clone(&reads).next());
        let mut waiting = Box::pin(futures_util::future::join_all((0..12).map(|_| read())));
        assert!(futures_util::poll!(&mut waiting).is_pending());
        drop(active);
        assert!(waiting.await.into_iter().all(|r| r.unwrap().revision == 1));
        assert_eq!(read().await.unwrap().revision, 2);
    }

    #[tokio::test]
    async fn pushes_that_read_at_the_same_time_share_one_read() {
        let (recent, reads) = (Recent::default(), Arc::<Reads>::default());
        let push = || authorized(reads.through(&recent, "access"));
        let ((first, _), (second, _), (third, _)) = tokio::join!(push(), push(), push());
        assert_eq!((first, second, third), (1, 1, 1));
    }

    #[tokio::test]
    async fn a_push_relies_on_a_shared_answer_only_for_the_rest_of_its_time() {
        let (recent, reads) = (Recent::default(), Arc::<Reads>::default());
        let (_, first) = authorized(reads.through(&recent, "access")).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (answer, second) = authorized(reads.through(&recent, "access")).await;
        assert_eq!(answer, 1);
        // The answer was read just after the first push began.
        assert!(second < Authority::begin() && second >= first);
    }

    #[tokio::test]
    async fn an_answer_that_took_too_long_authorizes_nothing() {
        let (recent, reads) = (Recent::default(), Arc::<Reads>::default());
        let arrival = Arc::new(tokio::sync::Notify::new());
        let slow = || {
            let (arrival, reads) = (Arc::clone(&arrival), Arc::clone(&reads));
            async move {
                arrival.notified().await;
                reads.next().await
            }
        };
        let mut first = Box::pin(authorize(
            recent.answer(Bytes::from_static(b"access"), slow),
        ));
        assert!(futures_util::poll!(&mut first).is_pending());
        tokio::time::sleep(Duration::from_millis(300)).await;
        // This one began in time, but the read that it joins did not.
        let mut later = Box::pin(authorize(reads.through(&recent, "access")));
        assert!(futures_util::poll!(&mut later).is_pending());
        tokio::time::sleep(Duration::from_millis(300)).await;
        arrival.notify_one();
        assert!(tokio::join!(first, later).1.is_none());
    }

    #[tokio::test]
    async fn an_answer_without_enough_time_left_is_read_again() {
        let (recent, reads) = (Recent::default(), Arc::<Reads>::default());
        let (_, first) = authorized(reads.through(&recent, "access")).await;
        while first.is_shareable() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(first.is_current());
        let (answer, _) = authorized(reads.through(&recent, "access")).await;
        assert_eq!(answer, 2);
    }

    #[tokio::test]
    async fn frequent_requests_use_newer_answers_without_waiting_for_them() {
        let (recent, reads) = (Recent::default(), Arc::<Reads>::default());
        let (_, first) = authorized(reads.through(&recent, "access")).await;
        while !first.is_aging() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let push = || authorized(reads.through(&recent, "access"));
        // Only one of them has it read again, and neither waits.
        let ((aging, _), (other, _)) = tokio::join!(push(), push());
        assert_eq!((aging, other), (1, 1));
        while reads.0.load(Ordering::Relaxed) < 2 {
            tokio::task::yield_now().await;
        }
        tokio::task::yield_now().await;
        let (newer, until) = push().await;
        assert_eq!((newer, until > first), (2, true));
    }

    #[tokio::test]
    async fn a_failed_read_in_the_background_leaves_the_current_answer_in_use() {
        let (recent, reads) = (Recent::default(), Arc::<Reads>::default());
        let (_, first) = authorized(reads.through(&recent, "access")).await;
        while !first.is_aging() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let request = Bytes::from_static(b"access");
        let failing = || async { Err(Error::Expired) };
        let (reply, _) = authorized(recent.answer(request, failing)).await;
        assert_eq!(reply.unwrap().revision, 1);
        tokio::task::yield_now().await;
        assert_eq!(authorized(reads.through(&recent, "access")).await.0, 1);
        while first.is_shareable() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(authorized(reads.through(&recent, "access")).await.0, 2);
    }

    #[tokio::test]
    async fn a_failure_reaches_only_the_pushes_that_wait_for_it() {
        let (recent, reads) = (Recent::default(), Arc::<Reads>::default());
        let request = || Bytes::from_static(b"access");
        let failed = || async {
            tokio::task::yield_now().await;
            Err(Error::Expired)
        };
        let (reader, waiting) = tokio::join!(
            authorized(recent.answer(request(), failed)),
            authorized(recent.answer(request(), || Arc::clone(&reads).next())),
        );
        assert!(matches!(reader.0, Err(Error::Expired)));
        assert!(matches!(waiting.0, Err(Error::Unavailable)));
        let (later, _) = authorized(reads.through(&recent, "access")).await;
        assert_eq!(later, 1);
    }

    #[tokio::test]
    async fn a_cancelled_read_leaves_the_answer_to_the_next_push() {
        let (recent, reads) = (Recent::default(), Arc::<Reads>::default());
        let request = Bytes::from_static(b"access");
        let mut cancelled = Box::pin(authorized(
            recent.answer(request, std::future::pending::<Result<Reply>>),
        ));
        assert!(futures_util::poll!(&mut cancelled).is_pending());
        let mut waiting = Box::pin(authorized(reads.through(&recent, "access")));
        assert!(futures_util::poll!(&mut waiting).is_pending());
        drop(cancelled);
        assert_eq!(waiting.await.0, 1);
    }

    #[tokio::test]
    async fn different_requests_have_their_own_answers() {
        let (recent, reads) = (Recent::default(), Arc::<Reads>::default());
        let (first, _) = authorized(reads.through(&recent, "access")).await;
        let (other, _) = authorized(reads.through(&recent, "policy")).await;
        assert_eq!((first, other), (1, 2));
    }

    #[tokio::test]
    async fn answers_that_no_request_can_use_make_room() {
        let recent = Recent::default();
        for number in 0..10_000 {
            // An abandoned read leaves a slot without an answer.
            drop(recent.slot(Bytes::from(number.to_string())));
        }
        assert!(recent.answers.lock().unwrap().len() < 10);
    }
}
