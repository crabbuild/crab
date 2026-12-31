//! Advisory manifest preparation leases. Only the Repository Cell may grant a
//! turn, including when a queued request outlives the previous repository owner.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{CLASS, Mutation, MutationResult, Read, Transaction, iceberg_maintenance::Scope};
use crate::cells::Result;

pub(crate) const LIFETIME_MS: i64 = 60_000;
pub(crate) const CAPACITY: usize = 128;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Ticket {
    pub lane: [u8; 32],
    pub actor: [u8; 32],
    pub id: Uuid,
}

#[derive(Serialize, Deserialize)]
struct Grant {
    ticket: Ticket,
    request: Option<Uuid>,
    until: i64,
}

#[derive(Default, Serialize, Deserialize)]
struct Grants(Vec<Grant>);

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    Granted,
    Resumed(Uuid, i64),
    Wait(i64),
    Full,
    Released,
    Stale,
}

impl Grants {
    fn held(&self, ticket: Ticket, request: Option<Uuid>, now: i64) -> Option<Reply> {
        let grant = self
            .0
            .iter()
            .find(|g| g.ticket.lane == ticket.lane && g.until > now)?;
        let remaining = grant.until - now;
        Some(
            if request.is_some() && grant.request == request && grant.ticket.actor == ticket.actor {
                Reply::Resumed(grant.ticket.id, remaining)
            } else {
                Reply::Wait(remaining)
            },
        )
    }

    fn change(&mut self, action: Action, now: i64) -> Reply {
        self.0.retain(|g| g.until > now);
        match action {
            Action::Release(ticket) => {
                let Some(i) = self.0.iter().position(|g| g.ticket == ticket) else {
                    return Reply::Stale;
                };
                self.0.swap_remove(i);
                Reply::Released
            }
            Action::Acquire(ticket, request) => {
                if let Some(reply) = self.held(ticket, request, now) {
                    return reply;
                }
                if self.0.len() >= CAPACITY {
                    return Reply::Full;
                }
                self.0.push(Grant {
                    ticket,
                    request,
                    until: now.saturating_add(LIFETIME_MS),
                });
                Reply::Granted
            }
        }
    }
}

fn key(scope: Scope) -> String {
    format!("iceberg-append/{}/{}", scope.ownership, scope.placement)
}

pub(super) fn active(cx: &Transaction<'_>, scope: Scope) -> Result<usize> {
    let grants: Grants = cx.document(&key(scope))?.unwrap_or_default();
    Ok(grants.0.iter().filter(|g| g.until > cx.now_ms()).count())
}

pub(crate) struct Wait;

impl Read for Wait {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 544;
    type Input = (Scope, Ticket, Option<Uuid>);
    type Output = Option<Reply>;

    fn execute(
        cx: &mut Transaction<'_>,
        (scope, ticket, request): Self::Input,
    ) -> Result<Self::Output> {
        let grants: Grants = cx.document(&key(scope))?.unwrap_or_default();
        Ok(grants.held(ticket, request, cx.now_ms()))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Action {
    Acquire(Ticket, Option<Uuid>),
    Release(Ticket),
}

pub(crate) struct Change;

impl Mutation for Change {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 544;
    type Input = (Scope, Action);
    type Output = Reply;

    fn execute(
        cx: &mut Transaction<'_>,
        (scope, action): Self::Input,
    ) -> Result<MutationResult<Reply>> {
        let key = key(scope);
        let mut grants: Grants = cx.document(&key)?.unwrap_or_default();
        let reply = grants.change(action, cx.now_ms());
        if !matches!(reply, Reply::Granted | Reply::Released) {
            return Ok(MutationResult::Rejected(reply));
        }
        if grants.0.is_empty() {
            cx.delete_document(&key)?;
        } else {
            cx.put_document(&key, &grants)?;
        }
        Ok(MutationResult::Success(reply))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn competing_writers_recover_only_the_winning_turn_after_restart() {
        use crate::{app, cells::runtime};
        use cellule::sdk::ShutdownMode;

        let path = tempfile::tempdir().unwrap();
        let address = "127.0.0.1:8788".parse().unwrap();
        let node = runtime::test_node(path.path(), address).await;
        let repo = Uuid::now_v7();
        node.client.initialize(repo).await.unwrap();
        let scope = Scope {
            ownership: 1,
            placement: 1,
        };
        let a = Ticket {
            lane: [1; 32],
            actor: [2; 32],
            id: Uuid::now_v7(),
        };
        let b = Ticket {
            actor: [3; 32],
            id: Uuid::now_v7(),
            ..a
        };
        let nonce = Some(Uuid::new_v4());
        let claim = |ticket| {
            node.client.command::<Change>(
                repo,
                app::mutation_identity().unwrap(),
                (scope, Action::Acquire(ticket, nonce)),
            )
        };
        let (left, right) = tokio::join!(claim(a), claim(b));
        let (winner, other) = match (left.unwrap().output, right.unwrap().output) {
            (Reply::Granted, Reply::Wait(_)) => (a, b),
            (Reply::Wait(_), Reply::Granted) => (b, a),
            unexpected => panic!("expected one grant: {unexpected:?}"),
        };
        runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap())
            .unwrap();

        let next = runtime::test_node(path.path(), address).await;
        let held = next
            .client
            .query::<Wait>(repo, None, (scope, winner, nonce))
            .await
            .unwrap()
            .output;
        assert!(
            matches!(held, Some(Reply::Resumed(id, remaining)) if id == winner.id && remaining > 0)
        );
        let change = |action| {
            next.client
                .command::<Change>(repo, app::mutation_identity().unwrap(), (scope, action))
        };
        assert_eq!(
            change(Action::Release(other)).await.unwrap().output,
            Reply::Stale
        );
        assert!(matches!(
            change(Action::Acquire(other, nonce)).await.unwrap().output,
            Reply::Wait(_)
        ));
        assert_eq!(
            change(Action::Release(winner)).await.unwrap().output,
            Reply::Released
        );
        assert_eq!(
            change(Action::Acquire(other, nonce)).await.unwrap().output,
            Reply::Granted
        );
        runtime::finish_shutdown(next.node.shutdown(ShutdownMode::Preserve).await.unwrap())
            .unwrap();
    }

    #[test]
    fn replacement_owner_honors_expiry_and_fences_late_release() {
        let mut grants = Grants::default();
        let first = Ticket {
            lane: [1; 32],
            actor: [2; 32],
            id: Uuid::now_v7(),
        };
        let other = Ticket {
            actor: [3; 32],
            ..first
        };
        let next = Ticket {
            id: Uuid::now_v7(),
            ..first
        };
        let key = Some(Uuid::now_v7());
        assert_eq!(
            grants.change(Action::Acquire(first, key), 0),
            Reply::Granted
        );
        let mut restored: Grants =
            serde_json::from_slice(&serde_json::to_vec(&grants).unwrap()).unwrap();
        assert_eq!(restored.change(Action::Release(other), 1), Reply::Stale);
        assert_eq!(
            restored.change(Action::Acquire(other, key), 1),
            Reply::Wait(LIFETIME_MS - 1)
        );
        assert_eq!(
            restored.change(Action::Acquire(next, key), 2),
            Reply::Resumed(first.id, LIFETIME_MS - 2)
        );
        assert_eq!(
            restored.change(Action::Acquire(next, None), LIFETIME_MS - 1),
            Reply::Wait(1)
        );
        assert_eq!(
            restored.change(Action::Acquire(next, None), LIFETIME_MS),
            Reply::Granted
        );
        assert_eq!(
            restored.change(Action::Release(first), LIFETIME_MS),
            Reply::Stale
        );
        assert_eq!(
            restored.held(next, None, LIFETIME_MS),
            Some(Reply::Wait(LIFETIME_MS))
        );
        assert_eq!(
            restored.change(Action::Release(next), LIFETIME_MS),
            Reply::Released
        );
    }

    #[test]
    fn admission_is_bounded_and_expired_turns_free_capacity() {
        let mut grants = Grants::default();
        let ticket = |i| Ticket {
            lane: [i; 32],
            actor: [255; 32],
            id: Uuid::now_v7(),
        };
        for i in 0..CAPACITY {
            assert_eq!(
                grants.change(Action::Acquire(ticket(i as u8), None), 0),
                Reply::Granted
            );
        }
        assert!(serde_json::to_vec(&grants).unwrap().len() < 128 * 1024);
        assert_eq!(
            grants.change(Action::Acquire(ticket(255), None), 1),
            Reply::Full
        );
        assert_eq!(
            grants.change(Action::Acquire(ticket(255), None), LIFETIME_MS),
            Reply::Granted
        );
    }
}
