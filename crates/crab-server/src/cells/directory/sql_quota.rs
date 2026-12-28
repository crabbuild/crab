//! Serialize both SQL coordinator limits in one Directory transaction.
use std::collections::BTreeMap;

use super::{CLASS, Mutation, MutationResult, Result, Transaction};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) const ACCOUNT_LIMIT: usize = 2;
pub(crate) const ORG_LIMIT: usize = 3;
const LEASE_MS: i64 = 90_000;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Reservation {
    pub account: [u8; 32],
    pub organization: Option<Uuid>,
    pub attempt: Uuid,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) enum Action {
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
                Action::Reserve if holds.len() >= limit => {
                    return Ok(MutationResult::Rejected(false));
                }
                // A delayed renewal must never recreate an expired slot.
                Action::Renew if !held => return Ok(MutationResult::Rejected(false)),
                Action::Reserve | Action::Renew => {
                    holds.insert(ticket.attempt, now + LEASE_MS);
                }
                Action::Release => {
                    holds.remove(&ticket.attempt);
                }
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
        Ok(MutationResult::Success(true))
    }
}
