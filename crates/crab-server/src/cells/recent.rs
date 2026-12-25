//! Shared Cell reads for push authorization and concurrent catalog lookups.
//!
//! A push relies on access and organization policy that it read within the last
//! [`Authority`]. Several pushes can rely on one read, because every change that can
//! refuse a push waits for that time before it reports success.

use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, PoisonError},
};

use bytes::Bytes;
use tokio::sync::OnceCell;

use super::{
    Error, Result, application::Reply, catalog::Partition, repository::git_log::Authority,
};

tokio::task_local! {
    /// How long a push may rely on what this task has read so far.
    static UNTIL: Cell<Authority>;
}

/// Read what authorizes a push, and tell how long the push may rely on it.
///
/// A Cell's answer can come from the read of another push. It can be older than a
/// grant that was just reported, so never refuse a request because of these reads.
/// Repeat them outside this function first.
pub(crate) async fn authorize<T>(reads: impl Future<Output = T>) -> (T, Authority) {
    let reads = async {
        let output = reads.await;
        (output, UNTIL.with(Cell::get))
    };
    UNTIL.scope(Cell::new(Authority::begin()), reads).await
}

struct Answer {
    until: Authority,
    /// Missing after a failure. Its reader reports that to its own push alone.
    reply: Option<Reply>,
}

impl Answer {
    fn is_usable(&self) -> bool {
        self.reply.is_some() && self.until.is_shareable()
    }
}

type Slot = Arc<OnceCell<Answer>>;

#[derive(Default)]
struct CatalogReads {
    active: tokio::sync::Mutex<()>,
    waiting: Mutex<Arc<OnceCell<Reply>>>,
}

impl CatalogReads {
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

/// Push answers by request and pending catalog reads by partition.
#[derive(Default)]
pub(super) struct Recent {
    pushes: Mutex<HashMap<Bytes, Slot>>,
    views: Mutex<BTreeMap<Partition, Arc<CatalogReads>>>,
}

impl Recent {
    /// Whether the current reads authorize a push and may share their answers.
    pub(super) fn applies() -> bool {
        UNTIL.try_with(|_| ()).is_ok()
    }

    /// Only ReadView has no input beyond its partition. Never share push
    /// grants, minimum-revision reads or catalog mutations with these readers.
    pub(super) async fn catalog_view(
        &self,
        partition: Partition,
        ask: impl Future<Output = Result<Reply>>,
    ) -> Result<Reply> {
        let reads = self
            .views
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(partition)
            .or_default()
            .clone();
        reads.read(ask).await
    }

    /// Answer a read from memory, or `ask` once for every push that waits for it.
    pub(super) async fn answer(
        &self,
        request: Bytes,
        ask: impl Future<Output = Result<Reply>>,
    ) -> Result<Reply> {
        let slot = self.slot(request);
        let mut failure = None;
        let read = async {
            let until = Authority::begin();
            let reply = ask.await.map_err(|error| failure = Some(error)).ok();
            Answer { until, reply }
        };
        // Dropping this read elects another push that waits for the answer.
        let answer = slot.get_or_init(|| read).await;
        match &answer.reply {
            Some(reply) => {
                UNTIL.with(|until| until.set(until.get().min(answer.until)));
                Ok(reply.clone())
            }
            None => Err(failure.unwrap_or(Error::Unavailable)),
        }
    }

    fn slot(&self, request: Bytes) -> Slot {
        let mut slots = self.pushes.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = slots.get(&request)
            && slot.get().is_none_or(Answer::is_usable)
        {
            return Arc::clone(slot);
        }
        if slots.len() == slots.capacity() {
            // Only answers that a push can still use make the map grow.
            slots.retain(|_, slot| match slot.get() {
                Some(answer) => answer.is_usable(),
                None => Arc::strong_count(slot) > 1,
            });
        }
        let slot = Slot::default();
        slots.insert(request, Arc::clone(&slot));
        slot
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
        async fn next(&self) -> Result<Reply> {
            tokio::task::yield_now().await;
            Ok(Reply {
                revision: self.0.fetch_add(1, Ordering::Relaxed) + 1,
                rejected: false,
                output: serde_json::Value::Null,
            })
        }

        async fn through(&self, recent: &Recent, request: &'static str) -> u64 {
            let answer = recent.answer(Bytes::from_static(request.as_bytes()), self.next());
            answer.await.unwrap().revision
        }
    }

    #[tokio::test]
    async fn pushes_that_read_at_the_same_time_share_one_read() {
        let (recent, reads) = (Recent::default(), Reads::default());
        let push = || authorize(reads.through(&recent, "access"));
        let ((first, _), (second, _), (third, _)) = tokio::join!(push(), push(), push());
        assert_eq!((first, second, third), (1, 1, 1));
    }

    #[tokio::test]
    async fn a_push_relies_on_a_shared_answer_only_for_the_rest_of_its_time() {
        let (recent, reads) = (Recent::default(), Reads::default());
        let (_, first) = authorize(reads.through(&recent, "access")).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (answer, second) = authorize(reads.through(&recent, "access")).await;
        assert_eq!(answer, 1);
        // The answer was read just after the first push began.
        assert!(second < Authority::begin() && second >= first);
    }

    #[tokio::test]
    async fn an_answer_without_enough_time_left_is_read_again() {
        let (recent, reads) = (Recent::default(), Reads::default());
        let (_, first) = authorize(reads.through(&recent, "access")).await;
        while first.is_shareable() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(first.is_current());
        let (answer, _) = authorize(reads.through(&recent, "access")).await;
        assert_eq!(answer, 2);
    }

    #[tokio::test]
    async fn a_failure_reaches_only_the_pushes_that_wait_for_it() {
        let (recent, reads) = (Recent::default(), Reads::default());
        let request = || Bytes::from_static(b"access");
        let failed = async {
            tokio::task::yield_now().await;
            Err(Error::Expired)
        };
        let (reader, waiting) = tokio::join!(
            authorize(recent.answer(request(), failed)),
            authorize(recent.answer(request(), reads.next())),
        );
        assert!(matches!(reader.0, Err(Error::Expired)));
        assert!(matches!(waiting.0, Err(Error::Unavailable)));
        let (later, _) = authorize(reads.through(&recent, "access")).await;
        assert_eq!(later, 1);
    }

    #[tokio::test]
    async fn a_cancelled_read_leaves_the_answer_to_the_next_push() {
        let (recent, reads) = (Recent::default(), Reads::default());
        let request = Bytes::from_static(b"access");
        let mut cancelled = Box::pin(authorize(
            recent.answer(request, std::future::pending::<Result<Reply>>()),
        ));
        assert!(futures_util::poll!(&mut cancelled).is_pending());
        let mut waiting = Box::pin(authorize(reads.through(&recent, "access")));
        assert!(futures_util::poll!(&mut waiting).is_pending());
        drop(cancelled);
        assert_eq!(waiting.await.0, 1);
    }

    #[tokio::test]
    async fn different_requests_have_their_own_answers() {
        let (recent, reads) = (Recent::default(), Reads::default());
        let (first, _) = authorize(reads.through(&recent, "access")).await;
        let (other, _) = authorize(reads.through(&recent, "policy")).await;
        assert_eq!((first, other), (1, 2));
    }

    #[tokio::test]
    async fn answers_that_no_push_can_use_make_room() {
        let recent = Recent::default();
        for number in 0..10_000 {
            // An abandoned read leaves a slot without an answer.
            drop(recent.slot(Bytes::from(number.to_string())));
        }
        assert!(recent.pushes.lock().unwrap().len() < 10);
    }
}
