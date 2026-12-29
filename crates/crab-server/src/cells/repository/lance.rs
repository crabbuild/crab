//! Repository authority for managed snapshots. A Git file is never a grant.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{CLASS, Mutation, MutationResult, Read, Transaction, dataset_jobs::Scope};
use crate::cells::{Result, directory::IdentityKey};

const LEDGER: &str = "lance/managed/v1";
const DAY: i64 = 86_400_000;
const QUOTA: u64 = 256 << 20;
pub(crate) const PART_BYTES: usize = 4 << 20;

#[derive(Clone, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Part {
    pub bytes: usize,
    pub sha256: String,
}

#[derive(Clone, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    pub scope: Scope,
    pub request_id: Uuid,
    pub table: Uuid,
    pub branch: String,
    pub parent: String,
    pub config: String,
    pub split: String,
    pub version: u64,
    pub manifest_sha256: String,
    pub files: BTreeMap<String, Vec<Part>>,
}

impl Plan {
    pub(crate) fn parts(&self) -> impl Iterator<Item = &Part> {
        self.files.values().flatten()
    }

    pub(crate) fn valid(&self) -> bool {
        let hex = |s: &str, length| {
            s.len() == length
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        };
        !self.request_id.is_nil()
            && !self.table.is_nil()
            && self.branch.starts_with("refs/heads/")
            && self.branch.len() <= 256
            && crab_git::validate_push_refname(&self.branch).is_ok()
            && hex(&self.parent, 40)
            && hex(&self.manifest_sha256, 64)
            && (1..i64::MAX as u64).contains(&self.version)
            && [&self.config, &self.split]
                .iter()
                .all(|s| (1..=128).contains(&s.len()))
            && (self.files.is_empty() || self.files.len() >= 3)
            && self.parts().count() <= 32
            && self.files.iter().all(|(path, parts)| {
                path.len() <= 240
                    && !parts.is_empty()
                    && parts.iter().enumerate().all(|(i, p)| {
                        hex(&p.sha256, 64)
                            && (1..=PART_BYTES).contains(&p.bytes)
                            && (i + 1 == parts.len() || p.bytes == PART_BYTES)
                    })
            })
    }
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Attached,
    Uploading,
    Sealed,
    Publishing,
    Published,
    Aborted,
    Expired,
    Reclaimed,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Entry {
    pub plan: Plan,
    pub digest: String,
    pub actor: IdentityKey,
    pub readers: Vec<IdentityKey>,
    pub expires: i64,
    pub state: State,
    pub uploaded: u32,
    pub commit: Option<String>,
}

impl Entry {
    pub(crate) fn object(&self, index: usize) -> String {
        format!(
            "v2/managed/lance/{}/{}/{}/{index}",
            self.plan.scope.repository, self.plan.table, self.digest
        )
    }

    pub(crate) fn complete(&self) -> bool {
        self.uploaded.count_ones() as usize == self.plan.parts().count()
    }

    pub(crate) fn reclaimable(&self, now: i64) -> bool {
        matches!(self.state, State::Aborted | State::Expired)
            && now >= self.expires.saturating_add(DAY)
    }

    fn expire(&mut self, now: i64) {
        if matches!(self.state, State::Uploading | State::Sealed) && self.expires <= now {
            self.state = State::Expired;
        }
    }

    fn change(&mut self, action: Action, now: i64) -> bool {
        use State::*;
        self.expire(now);
        match action {
            Action::Reserve(plan) => return self.plan == *plan,
            Action::Uploaded(index)
                if self.state == Uploading && index < self.plan.parts().count() =>
            {
                self.uploaded |= 1 << index;
            }
            Action::Seal if matches!(self.state, Uploading | Sealed) && self.complete() => {
                self.state = Sealed
            }
            // Once a ref may have moved, only the file-command receipt can
            // advance this entry. Neither expiry nor abort can release bytes.
            Action::Publish if matches!(self.state, Sealed | Publishing | Published) => {
                if self.state == Sealed {
                    self.state = Publishing;
                }
            }
            Action::Receipt(oid) if self.state == Publishing => {
                self.commit = Some(oid);
                self.state = Published;
            }
            Action::Receipt(oid) if self.state == Published => {
                return self.commit.as_ref() == Some(&oid);
            }
            Action::Readers(readers)
                if matches!(self.state, Attached | Published)
                    && readers.len() <= 8
                    && readers.iter().all(|key| key.validate().is_ok()) =>
            {
                self.readers = readers
            }
            Action::Abort if matches!(self.state, Uploading | Sealed | Aborted | Expired) => {
                if matches!(self.state, Uploading | Sealed) {
                    self.state = Aborted;
                    self.expires = now;
                }
            }
            Action::Reclaim if self.reclaimable(now) => self.state = Reclaimed,
            _ => return false,
        }
        true
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Action {
    Reserve(Box<Plan>),
    Uploaded(usize),
    Seal,
    Publish,
    Receipt(String),
    Readers(Vec<IdentityKey>),
    Abort,
    Reclaim,
}

pub(crate) struct Inspect;

impl Read for Inspect {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 537;
    type Input = (Scope, Uuid);
    type Output = Option<(Entry, bool)>;

    fn execute(cx: &mut Transaction<'_>, (scope, id): Self::Input) -> Result<Self::Output> {
        scope.validate(cx)?;
        let entries = cx.document::<Vec<Entry>>(LEDGER)?.unwrap_or_default();
        let now = cx.now_ms();
        Ok(entries
            .into_iter()
            .find(|e| e.plan.request_id == id && e.plan.scope.repository == scope.repository)
            .map(|mut e| {
                e.expire(now);
                let ready = e.reclaimable(now);
                (e, ready)
            }))
    }
}

pub(crate) struct Change;

impl Mutation for Change {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 537;
    type Input = (Scope, Uuid, IdentityKey, Action);
    type Output = Option<Entry>;

    fn execute(
        cx: &mut Transaction<'_>,
        (scope, id, actor, action): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        scope.validate(cx)?;
        actor.validate()?;
        let mut entries = cx.document::<Vec<Entry>>(LEDGER)?.unwrap_or_default();
        let now = cx.now_ms();
        let reject = || Ok(MutationResult::Rejected(None));
        let output = if let Some(entry) = entries.iter_mut().find(|e| e.plan.request_id == id) {
            if entry.plan.scope != scope || entry.actor != actor || !entry.change(action, now) {
                return reject();
            }
            entry.clone()
        } else {
            let Action::Reserve(plan) = action else {
                return reject();
            };
            if plan.scope != scope || plan.request_id != id || !plan.valid() || entries.len() >= 32
            {
                return reject();
            }
            let used = entries
                .iter()
                .filter(|e| e.state != State::Reclaimed)
                .flat_map(|e| e.plan.parts());
            if used
                .chain(plan.parts())
                .map(|part| part.bytes as u64)
                .sum::<u64>()
                > QUOTA
            {
                return reject();
            }
            if entries.iter().any(|e| {
                e.plan.table == plan.table
                    && (e.plan.config != plan.config || e.plan.split != plan.split)
            }) {
                return reject();
            }
            let digest = blake3::hash(&serde_json::to_vec(&("crab-lance-v1", &actor, &plan))?)
                .to_hex()
                .to_string();
            let attached = plan.files.is_empty();
            let entry = Entry {
                digest,
                actor,
                readers: vec![],
                expires: now.saturating_add(DAY),
                state: if attached {
                    State::Attached
                } else {
                    State::Uploading
                },
                uploaded: 0,
                commit: attached.then(|| plan.parent.clone()),
                plan: *plan,
            };
            entries.push(entry.clone());
            entry
        };
        if serde_json::to_vec(&entries)?.len() > 120 * 1024 {
            return reject();
        }
        cx.put_document(LEDGER, &entries)?;
        Ok(MutationResult::Success(Some(output)))
    }
}

#[cfg(test)]
#[path = "lance_tests.rs"]
mod tests;
