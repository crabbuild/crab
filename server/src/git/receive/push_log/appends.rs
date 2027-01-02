//! Lets pushes that wait at the same time enter the log with one request.
//!
//! A repository's Cell runs one request after another. Each costs a transaction and a
//! round to the followers, whether it commits one push or many.

use std::{sync::Mutex, time::Duration};

use crab_git::receive_wire::MAX_COMMANDS;
use tokio::sync::{
    Semaphore,
    oneshot::{self, error::RecvError},
};

use super::lock;
use crate::cells::{
    Error, Result,
    repository::git_log::{MAX_GROUP, Outcome},
};

/// Requests of a session on their way at a time. A push that finds all of them taken
/// shares the next one with every other push that waits by then.
const REQUESTS: usize = 4;
/// Leaf text of one group. A Cell takes requests of up to 4 MiB.
const GROUP_BYTES: usize = 2 * 1024 * 1024;
/// What a ref counts beside the leaf text of its push, which is more than its names and
/// object IDs take. A group then changes no more refs than one push can, and holds up the
/// Cell no longer.
pub(super) const REF_BYTES: usize = GROUP_BYTES / MAX_COMMANDS;

pub(super) struct Appends<T> {
    requests: Semaphore,
    coalesce: bool,
    waiting: Mutex<Waiting<T>>,
}

struct Waiting<T> {
    next: u64,
    pushes: Vec<Member<T>>,
}

struct Member<T> {
    number: u64,
    push: T,
    bytes: usize,
    /// Takes the outcome, or nothing if the group failed as a whole.
    answer: oneshot::Sender<Option<Outcome>>,
}

impl<T> Appends<T> {
    pub(super) fn new(mode: crate::CellDurabilityMode) -> Self {
        // A Raft Cell serializes commands. Keep the backlog here so the
        // next command carries the whole waiting group through consensus.
        let requests = match mode {
            crate::CellDurabilityMode::Quorum => 1,
            _ => REQUESTS,
        };
        Self {
            requests: Semaphore::new(requests),
            coalesce: mode == crate::CellDurabilityMode::Bucket,
            waiting: Mutex::new(Waiting {
                next: 0,
                pushes: Vec::new(),
            }),
        }
    }

    /// Commit a push of `bytes` with `send`, or let another push take it along.
    ///
    /// `send` commits all of its pushes or none, and answers in their order. Returns
    /// nothing if it failed for a group: one of the others can be the reason, so the
    /// push then has to go alone.
    pub(super) async fn commit(
        &self,
        push: T,
        bytes: usize,
        send: impl AsyncFnOnce(Vec<T>) -> Result<Vec<Outcome>>,
    ) -> Result<Option<Outcome>> {
        // A sender that got no reply drops the answers of its group.
        let unknown = |lost: RecvError| Error::Pending {
            source: lost.into(),
        };
        let (answer, mut answered) = oneshot::channel();
        let number = lock(&self.waiting).add(push, bytes, answer);
        // A single yield misses writers on other HTTP connections. Overlap a
        // short gathering window with an outstanding Bucket commit. Neither
        // the idle path nor an already full pipeline needs an extra wait.
        if self.coalesce && (1..REQUESTS).contains(&self.requests.available_permits()) {
            tokio::select! {
                answer = &mut answered => return answer.map_err(unknown),
                () = tokio::time::sleep(Duration::from_millis(1)) => {}
            }
        }
        let request = tokio::select! {
            biased;
            answer = &mut answered => return answer.map_err(unknown),
            request = self.requests.acquire() => request.map_err(Error::sdk)?,
        };
        let Some(group) = lock(&self.waiting).group(number) else {
            drop(request);
            return answered.await.map_err(unknown);
        };
        let count = group.len();
        let group = group.into_iter().map(|member| (member.push, member.answer));
        let (pushes, answers): (Vec<_>, Vec<_>) = group.unzip();
        let sent = send(pushes).await;
        drop(request);
        match sent {
            Ok(outcomes) => {
                for (answer, outcome) in answers.into_iter().zip(outcomes) {
                    let _ = answer.send(Some(outcome));
                }
                answered.await.map_err(unknown)
            }
            Err(error) if count == 1 || matches!(error, Error::Pending { .. }) => Err(error),
            Err(error) => {
                tracing::warn!(%error, pushes = count, "Git pushes could not commit together");
                for answer in answers {
                    let _ = answer.send(None);
                }
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
impl<T> Appends<T> {
    /// Let `count` pushes arrive and then `change` end before any of them is sent.
    pub(super) async fn gather(&self, count: usize, change: impl Future<Output = ()>) {
        let requests = self
            .requests
            .acquire_many(self.requests.available_permits() as u32)
            .await;
        while lock(&self.waiting).pushes.len() < count {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        change.await;
        drop(requests);
    }
}

impl<T> Waiting<T> {
    fn add(&mut self, push: T, bytes: usize, answer: oneshot::Sender<Option<Outcome>>) -> u64 {
        let number = self.next;
        self.next += 1;
        self.pushes.push(Member {
            number,
            push,
            bytes,
            answer,
        });
        number
    }

    /// Take a push and the oldest others that fit, unless one of them took it along.
    fn group(&mut self, number: u64) -> Option<Vec<Member<T>>> {
        let own = self.pushes.iter().position(|push| push.number == number)?;
        let own = self.pushes.remove(own);
        let mut bytes = own.bytes;
        let others = self.pushes.extract_if(.., |push| {
            let fits = bytes + push.bytes <= GROUP_BYTES;
            bytes += if fits { push.bytes } else { 0 };
            fits
        });
        let others = others.take(MAX_GROUP - 1);
        Some(std::iter::once(own).chain(others).collect())
    }
}

#[cfg(test)]
mod tests {
    use futures_util::future::join_all;

    use super::*;

    fn accepted(sequence: u64) -> Outcome {
        Outcome::Accepted {
            sequence,
            delivers: false,
        }
    }

    /// Commit pushes that all arrive while the first requests are on their way.
    /// Returns their answers with the pushes of each request.
    async fn commit(
        mode: crate::CellDurabilityMode,
        pushes: Vec<(u64, usize)>,
        send: impl Fn(&[u64]) -> Result<()>,
    ) -> (Vec<Result<Option<Outcome>>>, Vec<Vec<u64>>) {
        let appends = Appends::new(mode);
        let (replies, groups) = (Semaphore::new(0), Mutex::new(Vec::new()));
        let commits = pushes.into_iter().map(|(push, bytes)| {
            appends.commit(push, bytes, async |pushes: Vec<u64>| {
                lock(&groups).push(pushes.clone());
                replies.acquire().await.unwrap().forget();
                send(&pushes)?;
                Ok(pushes.into_iter().map(accepted).collect())
            })
        });
        let reply = async { replies.add_permits(1_000) };
        let (answers, ()) = tokio::join!(join_all(commits), reply);
        (answers, groups.into_inner().unwrap())
    }

    #[tokio::test]
    async fn an_idle_bucket_accepts_a_single_writer_without_waiting() {
        use futures_util::FutureExt;

        let appends = Appends::new(crate::CellDurabilityMode::Bucket);
        let sent = appends.commit(0, 1, async |_| Ok(vec![accepted(0)]));
        assert_eq!(sent.now_or_never().unwrap().unwrap(), Some(accepted(0)));
    }

    #[tokio::test]
    async fn bucket_groups_ready_writers_while_the_first_command_is_in_flight() {
        let pushes = (0..4).map(|push| (push, 1)).collect();
        let (answers, groups) = commit(crate::CellDurabilityMode::Bucket, pushes, |_| Ok(())).await;
        assert_eq!(groups, [vec![0], vec![1, 2, 3]]);
        for (sequence, answer) in (0..).zip(answers) {
            assert_eq!(answer.unwrap(), Some(accepted(sequence)));
        }
    }

    #[tokio::test]
    async fn quorum_waiters_share_the_next_commit_in_order() {
        let pushes = (0..12).map(|push| (push, 1)).collect();
        let (answers, groups) = commit(crate::CellDurabilityMode::Quorum, pushes, |_| Ok(())).await;
        assert_eq!(groups.iter().map(Vec::len).collect::<Vec<_>>(), [1, 11]);
        for (sequence, answer) in (0..).zip(answers) {
            assert_eq!(answer.unwrap(), Some(accepted(sequence)));
        }
    }

    #[tokio::test]
    async fn pushes_that_wait_share_the_next_request() {
        let pushes = REQUESTS as u64 + MAX_GROUP as u64 + 3;
        let (answers, groups) = commit(
            crate::CellDurabilityMode::Fleet,
            (0..pushes).map(|push| (push, 1)).collect(),
            |_| Ok(()),
        )
        .await;
        for (sequence, answer) in (0..).zip(answers) {
            assert_eq!(answer.unwrap(), Some(accepted(sequence)));
        }
        let sizes = groups.iter().map(Vec::len).collect::<Vec<_>>();
        assert_eq!(sizes, [1, 1, 1, 1, MAX_GROUP, 3]);
    }

    #[tokio::test]
    async fn a_large_push_goes_without_those_that_do_not_fit() {
        let small = (0..REQUESTS as u64).map(|push| (push, 1));
        let large = [(10, GROUP_BYTES), (11, 1), (12, GROUP_BYTES - 1), (13, 1)];
        let (answers, groups) = commit(
            crate::CellDurabilityMode::Fleet,
            small.chain(large).collect(),
            |_| Ok(()),
        )
        .await;
        assert!(answers.iter().all(Result::is_ok));
        assert_eq!(groups[REQUESTS..], [vec![10], vec![11, 12], vec![13]]);
    }

    #[tokio::test]
    async fn a_group_that_fails_does_not_blame_its_pushes() {
        let invalid = |pushes: &[u64]| match pushes.contains(&0) || pushes.contains(&5) {
            true => Err(Error::Invalid("a push is wrong")),
            false => Ok(()),
        };
        let (answers, groups) = commit(
            crate::CellDurabilityMode::Fleet,
            (0..7).map(|push| (push, 1)).collect(),
            invalid,
        )
        .await;
        assert_eq!(groups.last().unwrap(), &[4, 5, 6]);
        // A push that went alone learns its own error.
        assert!(matches!(answers[0], Err(Error::Invalid(_))));
        assert!(answers[4..].iter().all(|answer| matches!(answer, Ok(None))));
    }

    #[tokio::test]
    async fn a_request_without_a_reply_leaves_its_whole_group_pending() {
        let lost = |pushes: &[u64]| match pushes.contains(&5) {
            true => Err(Error::Pending {
                source: "the connection closed".into(),
            }),
            false => Ok(()),
        };
        let (answers, _) = commit(
            crate::CellDurabilityMode::Fleet,
            (0..7).map(|push| (push, 1)).collect(),
            lost,
        )
        .await;
        assert!(answers[..4].iter().all(Result::is_ok));
        let pending = |answer: &Result<_>| matches!(answer, Err(Error::Pending { .. }));
        assert!(answers[4..].iter().all(pending));
    }
}
