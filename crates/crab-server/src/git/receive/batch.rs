use std::sync::Arc;

use crab_coordination::{LFS_LOCKS_RESOURCE, PublicationPin};
use crab_lfs::LockRecord;
use crab_remote::publication::GcWriters;
use crab_write::capsule_protocol::{self, PreparedCapsulePublication};
use futures_util::future::join_all;
use tokio::sync::{Mutex, oneshot};
use tokio_util::sync::CancellationToken;

use super::{
    ReceiveError, Result,
    publish::{TTL, active_locks, publication_turn},
};
use crate::{
    cells::repository::git_publication::{Decide, DecideBatch, MAX_BATCH, Member},
    repository::{Repository, settings},
    server::Server,
};

#[derive(Default)]
pub(crate) struct Queue(Mutex<Vec<oneshot::Sender<Grant>>>);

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
    reply: oneshot::Sender<bool>,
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
    ) -> crab_write::Result<bool> {
        let unavailable = || super::fence::authority(crate::cells::Error::Unavailable);
        let (reply, result) = oneshot::channel();
        let sender = self.send.lock().await.take().ok_or_else(unavailable)?;
        sender
            .send(Proposal {
                writers,
                member,
                prepared,
                reply,
                cancel: self.cancel.clone(),
            })
            .map_err(|_| unavailable())?;
        // A lost command response is indeterminate. Only an explicit rejection
        // allows the caller to retire the publication pin.
        result.await.map_err(|_| unavailable())
    }
}

async fn decide(
    server: &Server,
    repo: &Repository,
    submissions: Vec<oneshot::Receiver<Proposal>>,
) -> Result<()> {
    // A member that fails its own policy or dependency checks drops its ticket
    // without submitting. Never include a rejected member in the decision.
    let proposals = join_all(submissions)
        .await
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    if proposals.is_empty() {
        return Ok(());
    }
    let client = server.cells().ok_or(ReceiveError::Cancelled)?;
    let identity = crate::app::mutation_identity()?;
    let pins = proposals
        .iter()
        .map(|p| {
            (
                &p.writers,
                PublicationPin {
                    repository: repo.id,
                    epoch: p.member.decision.epoch,
                    attempt: p.member.decision.attempt,
                },
            )
        })
        .collect::<Vec<_>>();
    if let Err(error) = GcWriters::pin_group(&pins).await {
        // No Cell command has started. Explicit rejection lets every member
        // retire any partial pins, including the global discovery copy.
        for proposal in proposals {
            let _ = proposal.reply.send(false);
        }
        return Err(error.into());
    }
    let mut members = Vec::new();
    let mut publications = Vec::new();
    let mut replies = Vec::new();
    for proposal in proposals {
        // Recheck cancellation after all pin I/O, before durable dispatch.
        if proposal.cancel.is_cancelled() {
            let _ = proposal.reply.send(false);
            continue;
        }
        publications.push(proposal.prepared);
        members.push(proposal.member);
        replies.push(proposal.reply);
    }
    let decisions = members
        .iter()
        .map(|m| m.decision.clone())
        .collect::<Vec<_>>();
    let count = members.len();
    let accepted = match count {
        0 => return Ok(()),
        1 => {
            client
                .command::<Decide>(repo.id, identity, members.remove(0).decision)
                .await
        }
        _ => {
            client
                .command::<DecideBatch>(repo.id, identity, members)
                .await
        }
    }
    .map_err(super::fence::authority)?
    .output;
    if count > 1 {
        tracing::info!(repository = %repo.id, count, accepted, "Git publication group decision");
    }
    if accepted {
        // A positive reply releases the member's leases. Keep every sender
        // until the object store, including the shared marker, has committed.
        Box::pin(capsule_protocol::publish_authorized_group(
            &repo.layout,
            publications,
        ))
        .await?;
        if let Err(error) = super::fence::finish_group(server, repo, &decisions).await {
            tracing::warn!(repository = %repo.id, %error, "Git group acknowledgement will be recovered");
        }
    }
    for reply in replies {
        let _ = reply.send(accepted);
    }
    Ok(())
}

impl Queue {
    pub(super) async fn run<T, F, Fut>(
        &self,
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
        {
            let mut queue = self.0.lock().await;
            queue.retain(|sender| !sender.is_closed());
            queue.push(sender);
        }
        // Every waiter can lead. Losing a leader before dispatch leaves the
        // remaining requests queued for the next turn, without a batch timer.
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
                        let waiters = {
                            let mut queue = self.0.lock().await;
                            queue.retain(|sender| !sender.is_closed());
                            let n = queue.len().min(MAX_BATCH - 1);
                            queue.drain(..n).collect::<Vec<_>>()
                        };
                        let mut proposals = Vec::new();
                        let mut drains = Vec::new();
                        for sender in waiters {
                            let (send, proposal) = oneshot::channel();
                            let (drained, drain) = oneshot::channel();
                            if sender.send(Grant {
                                ticket: send,
                                locks: Arc::clone(&locks),
                                scope: scope.clone(),
                                drained,
                            }).is_ok() {
                                proposals.push(proposal);
                                drains.push(drain);
                            }
                        }
                        let (ticket, proposal) = oneshot::channel();
                        proposals.push(proposal);
                        let leader = member(ticket, locks, scope);
                        let coordinator = async {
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
