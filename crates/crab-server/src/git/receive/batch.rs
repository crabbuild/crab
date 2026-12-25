use std::{sync::Arc, time::Duration};

use crab_coordination::{LFS_LOCKS_RESOURCE, PublicationPin};
use crab_lfs::LockRecord;
use crab_remote::publication::GcWriters;
use crab_write::capsule_protocol::{self, PreparedCapsulePublication};
use futures_util::future::join_all;
use tokio::{
    sync::{Mutex, oneshot, watch},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

use super::{
    ReceiveError, Result,
    publish::{TTL, active_locks, publication_turn},
};
use crate::{
    auth::Principal,
    cells::repository::{
        git_log::Authority,
        git_publication::{DecideBatch, MAX_BATCH, Member},
    },
    repository::{Repository, settings},
    server::Server,
};

#[derive(Default)]
pub(crate) struct Queue {
    ready: Mutex<Vec<oneshot::Sender<Grant>>>,
    preparing: watch::Sender<()>,
}

pub(crate) struct Candidate<'a> {
    queue: &'a Queue,
    preparing: watch::Receiver<()>,
    started: Instant,
}

impl Queue {
    pub(crate) fn has_peers(&self) -> bool {
        self.preparing.receiver_count() > 1
    }

    #[cfg(test)]
    pub(crate) async fn waiting(&self) -> usize {
        self.ready.lock().await.len()
    }

    // Rejection or cancellation drops interest without an async cleanup.
    pub(crate) fn prepare(&self) -> Candidate<'_> {
        Candidate {
            queue: self,
            preparing: self.preparing.subscribe(),
            started: Instant::now(),
        }
    }

    async fn wait_for_preparation(&self, budget: Duration, scope: &CancellationToken) {
        if self.preparing.is_closed() {
            return;
        }
        // Allow one preparation interval, excluding time queued for the turn.
        // A slow pack or another wave cannot extend this one deadline.
        tokio::select! {
            () = self.preparing.closed() => {},
            () = scope.cancelled() => {},
            () = tokio::time::sleep(budget.min(Duration::from_secs(2))) => {},
        }
    }
}

struct Grant {
    ticket: oneshot::Sender<Proposal>,
    locks: Arc<Vec<LockRecord>>,
    scope: CancellationToken,
    drained: oneshot::Sender<()>,
}

struct Proposal {
    writers: GcWriters,
    member: Member,
    prepared: PreparedCapsulePublication,
    pusher: Option<Principal>,
    reply: oneshot::Sender<crab_write::Result<bool>>,
    cancel: CancellationToken,
}

pub(super) struct Ticket {
    send: Mutex<Option<oneshot::Sender<Proposal>>>,
    cancel: CancellationToken,
}

impl Ticket {
    pub(super) async fn submit(
        &self,
        member: Member,
        prepared: PreparedCapsulePublication,
        writers: GcWriters,
        pusher: Option<Principal>,
    ) -> crab_write::Result<bool> {
        let unavailable = || super::fence::authority(crate::cells::Error::Unavailable);
        let (reply, result) = oneshot::channel();
        let sender = self.send.lock().await.take().ok_or_else(unavailable)?;
        sender
            .send(Proposal {
                writers,
                member,
                prepared,
                pusher,
                reply,
                cancel: self.cancel.clone(),
            })
            .map_err(|_| unavailable())?;
        // A lost command response is indeterminate. Only an explicit rejection
        // allows the caller to retire the publication pin.
        result.await.map_err(|_| unavailable())?
    }
}

async fn decide(server: &Server, repo: &Repository, mut proposals: Vec<Proposal>) -> Result<()> {
    let client = server.cells().ok_or(ReceiveError::Cancelled)?;
    // A decision owns exactly one pair, named by its first attempt. A
    // cancelled writer must never retire pins that surviving members need.
    let reject_cancelled = |proposals: Vec<Proposal>| {
        proposals
            .into_iter()
            .filter_map(|p| {
                if p.cancel.is_cancelled() {
                    let _ = p.reply.send(Ok(false));
                    None
                } else {
                    Some(p)
                }
            })
            .collect::<Vec<_>>()
    };
    proposals = reject_cancelled(proposals);
    let pin = loop {
        let Some(first) = proposals.first() else {
            return Ok(());
        };
        let pin = PublicationPin {
            repository: repo.id,
            epoch: first.member.decision.epoch,
            attempt: first.member.decision.attempt,
        };
        let claims = proposals.iter().map(|p| &p.writers).collect::<Vec<_>>();
        if let Some(owned) = repo.git_admission.take_group_pin(&claims, pin) {
            break owned;
        }
        if let Err(error) = GcWriters::pin_group(&claims, pin).await {
            super::fence::retire_fenced_pin(repo, pin).await;
            for proposal in proposals {
                let _ = proposal.reply.send(Ok(false));
            }
            return Err(error.into());
        }
        proposals = reject_cancelled(proposals);
        if proposals
            .first()
            .is_some_and(|p| p.member.decision.attempt == pin.attempt)
        {
            break pin;
        }
        super::fence::retire_fenced_pin(repo, pin).await;
    };
    let mut accepted = false;
    for _ in 0..super::fence::DECISION_ATTEMPTS {
        let access = proposals.iter().map(|p| p.pusher.as_ref());
        let access = access.map(|pusher| super::fence::admit(server, repo, pusher));
        let access = join_all(access).await;
        let mut granted: Option<Authority> = None;
        let mut admitted = Vec::with_capacity(proposals.len());
        for (proposal, access) in proposals.into_iter().zip(access) {
            match access {
                Ok(until) => {
                    granted = [granted, until].into_iter().flatten().min();
                    admitted.push(proposal);
                }
                Err(error) => {
                    let _ = proposal.reply.send(Err(super::fence::authority(error)));
                }
            }
        }
        proposals = admitted;
        let Some(first) = proposals.first_mut() else {
            super::fence::retire_fenced_pin(repo, pin).await;
            return Ok(());
        };
        // The pin passes on to the next writer if the one that named it has left.
        first.member.decision.attempt = pin.attempt;
        let mut members: Vec<_> = proposals.iter().map(|p| p.member.clone()).collect();
        if members.len() > 1 {
            // Queue pressure on one branch must not reject unrelated pushes.
            for push in members.iter_mut().filter_map(|m| m.decision.push.as_mut()) {
                push.refusable = false;
            }
        }
        let identity = crate::app::mutation_identity()?;
        accepted = client
            .command::<DecideBatch>(repo.id, identity, (granted, members))
            .await
            .map_err(super::fence::authority)?
            .output;
        if accepted || granted.is_none_or(Authority::is_current) {
            break;
        }
    }
    let mut decisions = Vec::new();
    let mut publications = Vec::new();
    let mut replies = Vec::new();
    for proposal in proposals {
        publications.push(proposal.prepared);
        decisions.push(proposal.member.decision);
        replies.push(proposal.reply);
    }
    let count = decisions.len();
    if count > 1 {
        tracing::info!(repository = %repo.id, count, accepted, "Git publication group decision");
    }
    if accepted {
        // A positive reply releases the member's leases. Keep every sender
        // until the object store, including the shared marker, has committed.
        Box::pin(capsule_protocol::publish_authorized_group(
            &repo.layout,
            &repo.git_activations,
            publications,
        ))
        .await?;
        if let Err(error) = super::fence::finish_published(server, repo, &decisions).await {
            tracing::warn!(repository = %repo.id, %error, "Git group acknowledgement will be recovered");
        }
    } else {
        super::fence::retire_fenced_pin(repo, pin).await;
    }
    for reply in replies {
        let _ = reply.send(Ok(accepted));
    }
    Ok(())
}

impl Candidate<'_> {
    pub(super) async fn run<T, F, Fut>(
        self,
        server: &Server,
        repo: &Repository,
        cancel: &CancellationToken,
        work: F,
    ) -> Result<T>
    where
        F: FnOnce(Ticket, Arc<Vec<LockRecord>>, CancellationToken) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let member = |sender: oneshot::Sender<Proposal>, locks, scope: CancellationToken| async move {
            let linked = scope.child_token();
            if cancel.is_cancelled() {
                return Err(ReceiveError::Cancelled);
            }
            let ticket = Ticket {
                send: Mutex::new(Some(sender)),
                cancel: linked.clone(),
            };
            let commit = work(ticket, locks, linked.clone());
            tokio::pin!(commit);
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    linked.cancel();
                    commit.await
                }
                result = &mut commit => result,
            }
        };
        let (sender, mut receiver) = oneshot::channel();
        let batches = self.queue;
        let budget = self.started.elapsed();
        {
            let mut queue = batches.ready.lock().await;
            queue.retain(|sender| !sender.is_closed());
            queue.push(sender);
            // A leader awakened by the final departure must see this grant.
            drop(self.preparing);
        }
        // Every waiter can lead. Losing a leader before dispatch leaves the
        // remaining requests queued for the next turn.
        let _turn = tokio::select! {
            biased;
            grant = &mut receiver => {
                let Grant { ticket, locks, scope, drained } = grant.map_err(|_| ReceiveError::Cancelled)?;
                let result = member(ticket, locks, scope).await;
                drop(drained);
                return result;
            }
            turn = publication_turn(repo, cancel) => turn?,
        };
        receiver.close();
        // The group owns these leases. Each member still owns its plan, ref
        // and GC leases, and must finish before the shared leases are released.
        crab_remote::publication::with_internal_lease(
            &repo.store, &repo.layout, LFS_LOCKS_RESOURCE, TTL, &server.cancellation,
            |lease| async move {
                let locks = Arc::new(active_locks(repo, &lease).await?);
                settings::with_ruleset_lease_for(
                    server, settings::RulesetScope::Repository(repo), TTL, &lease,
                    move |scope| async move {
                        let _guard = scope.clone().drop_guard();
                        let (ticket, proposal) = oneshot::channel();
                        let leader = member(ticket, Arc::clone(&locks), scope.clone());
                        let coordinator = async {
                            let mut pending = vec![proposal];
                            let mut proposals = Vec::new();
                            let mut drains = Vec::new();
                            for wave in 0..2 {
                                if wave == 1 {
                                    batches.wait_for_preparation(budget, &scope).await;
                                }
                                let mut queue = batches.ready.lock().await;
                                queue.retain(|sender| !sender.is_closed());
                                let n = queue.len().min(MAX_BATCH - pending.len() - proposals.len());
                                for sender in queue.drain(..n) {
                                    let (send, proposal) = oneshot::channel();
                                    let (drained, drain) = oneshot::channel();
                                    if sender.send(Grant {
                                        ticket: send,
                                        locks: Arc::clone(&locks),
                                        scope: scope.clone(),
                                        drained,
                                    }).is_ok() {
                                        pending.push(proposal);
                                        drains.push(drain);
                                    }
                                }
                                drop(queue);
                                // Rejected writers drop their tickets. No Cell
                                // decision may include one of those writers.
                                proposals.extend(join_all(pending.drain(..)).await.into_iter().flatten());
                                if proposals.len() == MAX_BATCH || scope.is_cancelled() {
                                    break;
                                }
                            }
                            if let Err(error) = decide(server, repo, proposals).await {
                                tracing::warn!(repository = %repo.id, %error, "Git group publication unavailable");
                            }
                            join_all(drains).await;
                        };
                        tokio::join!(leader, coordinator).0
                    },
                ).await
            },
        ).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn only_in_flight_peers_can_delay_the_second_snapshot() {
        let queue = Queue::default();
        let scope = CancellationToken::new();
        let budget = Duration::from_millis(50);
        let start = Instant::now();
        queue.wait_for_preparation(budget, &scope).await;
        assert_eq!(start.elapsed(), Duration::ZERO);

        let pending = queue.prepare();
        let wait = queue.wait_for_preparation(budget, &scope);
        tokio::pin!(wait);
        assert!(futures_util::poll!(&mut wait).is_pending());
        drop(pending);
        wait.await;
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_validation_cannot_keep_the_shared_leases_indefinitely() {
        let queue = Queue::default();
        let _pending = queue.prepare();
        let scope = CancellationToken::new();
        for (preparation_ms, expected_ms) in [(50, 50), (5000, 2000)] {
            let start = Instant::now();
            queue
                .wait_for_preparation(Duration::from_millis(preparation_ms), &scope)
                .await;
            assert_eq!(start.elapsed(), Duration::from_millis(expected_ms));
        }
        scope.cancel();
        let start = Instant::now();
        queue
            .wait_for_preparation(Duration::from_secs(1), &scope)
            .await;
        assert_eq!(start.elapsed(), Duration::ZERO);
    }
}
