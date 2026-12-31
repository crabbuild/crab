//! Rank live offers across hosts and reserve both coordinator quotas in
//! one Directory transaction. The Repository remains the durable queue.
use std::collections::BTreeMap;

use super::{CLASS, Mutation, MutationResult, Result, Transaction};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) const ACCOUNT_LIMIT: usize = 2;
pub(crate) const ORG_LIMIT: usize = 3;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Share {
    pub weight: u8,
    pub inputs: u8,
    pub submitted: i64,
}

impl Default for Share {
    fn default() -> Self {
        Self {
            weight: 1,
            inputs: 1,
            submitted: 0,
        }
    }
}

const LEASE_MS: i64 = 90_000;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Reservation {
    pub account: [u8; 32],
    pub organization: Option<Uuid>,
    pub attempt: Uuid,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) enum Action {
    Offer(Share),
    Promote,
    Withdraw,
    Settle { ran: bool },
    Reserve,
    Renew,
    Release,
}

pub(crate) struct Change;

impl Mutation for Change {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 89;
    type Input = (Reservation, Action);
    type Output = bool;

    fn execute(
        cx: &mut Transaction<'_>,
        (ticket, action): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let now = cx.now_ms();
        match action {
            Action::Offer(share) => {
                if !capacity(cx, ticket, action)? {
                    return Ok(MutationResult::Rejected(false));
                }
                let mut board = Board::load(cx)?;
                if !board.offer(ticket, share, now) {
                    return Ok(MutationResult::Rejected(false));
                }
                cx.put_document(BOARD, &board)?;
            }
            Action::Promote | Action::Withdraw => {
                let mut board = Board::load(cx)?;
                let Some(i) = board.waiting.iter().position(|j| j.ticket == ticket) else {
                    return Ok(MutationResult::Rejected(false));
                };
                let best = board.next(now);
                let mut job = board.waiting.remove(i);
                // Drop the offer even on refusal. A stale or saturated head
                // must not block another host until the next alarm.
                let won = matches!(action, Action::Promote)
                    && best == Some(i)
                    && board.active.len() < ACTIVE
                    && capacity(cx, ticket, Action::Reserve)?;
                if won {
                    job.at = now;
                    board.debit(job, job.estimate(), now);
                    board.active.push(job);
                }
                cx.put_document(BOARD, &board)?;
                return Ok(MutationResult::Success(won));
            }
            Action::Settle { ran } => {
                let mut board = Board::load(cx)?;
                if let Some(i) = board.active.iter().position(|j| j.ticket == ticket) {
                    let job = board.active.swap_remove(i);
                    board.finish(job, now, ran);
                }
                cx.put_document(BOARD, &board)?;
                capacity(cx, ticket, Action::Release)?;
            }
            _ if !capacity(cx, ticket, action)? => return Ok(MutationResult::Rejected(false)),
            _ => {}
        }
        Ok(MutationResult::Success(true))
    }
}

fn capacity(cx: &mut Transaction<'_>, ticket: Reservation, action: Action) -> Result<bool> {
    let account = blake3::Hash::from(ticket.account);
    let mut scopes = vec![(format!("sql-quota/account/{account}"), ACCOUNT_LIMIT)];
    if let Some(org) = ticket.organization {
        scopes.push((format!("sql-quota/organization/{org}"), ORG_LIMIT));
    }
    let mut writes = Vec::new();
    let now = cx.now_ms();
    for (key, limit) in scopes {
        let mut holds = cx
            .document::<BTreeMap<Uuid, i64>>(&key)?
            .unwrap_or_default();
        holds.retain(|_, until| *until > now);
        let held = holds.contains_key(&ticket.attempt);
        match action {
            Action::Reserve if held => continue,
            Action::Offer(_) | Action::Reserve if holds.len() >= limit => {
                return Ok(false);
            }
            Action::Offer(_) => continue,
            // A delayed renewal must never recreate an expired slot.
            Action::Renew if !held => return Ok(false),
            Action::Reserve | Action::Renew => {
                holds.insert(ticket.attempt, now + LEASE_MS);
            }
            Action::Release => {
                holds.remove(&ticket.attempt);
            }
            _ => return Err(super::Error::Invalid("Invalid quota action")),
        }
        writes.push((key, holds));
    }
    // A rejection on the second scope must not debit the first scope.
    for (key, holds) in writes {
        if holds.is_empty() {
            cx.delete_document(&key)?;
        } else {
            cx.put_document(&key, &holds)?;
        }
    }
    Ok(true)
}

const BOARD: &str = "sql-quota/service";
const ACTIVE: usize = 128;
const OFFERS: usize = 64;
const SCORES: usize = 256;

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Job {
    ticket: Reservation,
    share: Share,
    at: i64,
}

impl Job {
    fn estimate(self) -> i64 {
        1000 * i64::from(self.share.inputs.clamp(1, 2))
    }

    fn weighted(self, ms: i64) -> i64 {
        ms * 8 / i64::from(self.share.weight.clamp(1, 8))
    }

    fn account(self) -> String {
        blake3::Hash::from(self.ticket.account).to_hex().to_string()
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Board {
    waiting: Vec<Job>,
    active: Vec<Job>,
    spent: BTreeMap<String, (i64, i64)>,
}

impl Board {
    fn load(cx: &Transaction<'_>) -> Result<Self> {
        let mut board = cx.document::<Self>(BOARD)?.unwrap_or_default();
        board.prune(cx.now_ms());
        Ok(board)
    }

    fn prune(&mut self, now: i64) {
        self.waiting.retain(|j| now.saturating_sub(j.at) < 3000);
        // Once execution reaches the charge cap, a late release cannot
        // change its cost. The separate hard quota still needs renewals.
        let mut i = 0;
        while i < self.active.len() {
            if now.saturating_sub(self.active[i].at) >= 60_000 {
                let job = self.active.swap_remove(i);
                self.finish(job, job.at + 60_000, true);
            } else {
                i += 1;
            }
        }
        self.spent
            .retain(|_, (_, at)| now.saturating_sub(*at) < 120_000);
    }

    fn offer(&mut self, ticket: Reservation, share: Share, now: i64) -> bool {
        if self.waiting.len() >= OFFERS
            || self
                .waiting
                .iter()
                .chain(&self.active)
                .any(|j| j.ticket.attempt == ticket.attempt)
        {
            return false;
        }
        self.waiting.push(Job {
            ticket,
            share,
            at: now,
        });
        true
    }

    fn debit(&mut self, job: Job, ms: i64, now: i64) {
        let mut add = |scope: String, cost: i64| {
            if self.spent.len() >= SCORES
                && !self.spent.contains_key(&scope)
                && let Some(old) = self
                    .spent
                    .iter()
                    .min_by_key(|(_, (_, at))| *at)
                    .map(|(k, _)| k.clone())
            {
                self.spent.remove(&old);
            }
            let value = self.spent.entry(scope).or_default();
            *value = ((value.0 + cost).max(0), now.max(value.1));
        };
        if let Some(org) = job.ticket.organization {
            add(org.to_string(), ms * 8);
        }
        add(job.account(), job.weighted(ms));
    }

    fn finish(&mut self, job: Job, now: i64, ran: bool) {
        let cost = if ran {
            now.saturating_sub(job.at).clamp(100, 60_000)
        } else {
            0
        };
        self.debit(job, cost - job.estimate(), now);
    }

    fn next(&self, now: i64) -> Option<usize> {
        let used = |key: &str| self.spent.get(key).map_or(0, |v| v.0);
        self.waiting
            .iter()
            .enumerate()
            .min_by_key(|(_, j)| {
                let at = j.share.submitted;
                if now.saturating_sub(at) >= 60_000 {
                    return (0, at, 0, at);
                }
                let account = used(&j.account()) + j.weighted(j.estimate());
                let tenant = j
                    .ticket
                    .organization
                    .map_or(account, |org| used(&org.to_string()) + 8000);
                (1, tenant, account, at)
            })
            .map(|(i, _)| i)
    }
}

#[cfg(test)]
#[path = "sql_quota_tests.rs"]
mod tests;
