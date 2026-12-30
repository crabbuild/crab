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
    // The original plan and digest still identify both the command and its parts.
    pub scope: Scope,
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

    pub(crate) fn binding(&self, prefix: String) -> super::file_commands::Binding {
        use super::file_commands::{Binding, Kind, Target};
        Binding {
            id: self.plan.request_id,
            repository: self.plan.scope.repository,
            reference: self.plan.branch.clone(),
            actor: self.actor.clone(),
            digest: *blake3::hash(self.digest.as_bytes()).as_bytes(),
            kind: Kind::Lance,
            target: Target {
                ownership_epoch: self.plan.scope.ownership_epoch,
                placement_generation: self.plan.scope.placement_generation,
                prefix,
            },
        }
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

// Resolve a private chain in one bounded ledger read. Only a receipt can
// name a parent. A copied Git marker never adds files to an overlay.
fn ancestors(entries: &[Entry], plan: &Plan, required: Option<Scope>) -> Option<Vec<Entry>> {
    let mut chain = Vec::new();
    let mut current = plan;
    while let Some(parent) = entries.iter().find(|e| {
        e.state == State::Published
            && e.plan.table == plan.table
            && e.commit.as_deref() == Some(&current.parent)
    }) {
        let version = current.version;
        if required.is_some_and(|scope| parent.scope != scope)
            || parent.plan.branch != plan.branch
            || parent.plan.config != plan.config
            || parent.plan.split != plan.split
            || parent.plan.version.checked_add(1) != Some(version)
            || plan.files.is_empty()
            || chain.len() >= entries.len()
            || parent
                .plan
                .files
                .keys()
                .any(|path| plan.files.contains_key(path))
        {
            return None;
        }
        let manifest = parent
            .plan
            .files
            .get(&format!("_versions/{version}.manifest"))
            .or_else(|| {
                parent
                    .plan
                    .files
                    .get(&format!("_versions/{:020}.manifest", u64::MAX - version))
            })?;
        if !matches!(manifest.as_slice(), [part] if part.sha256 == current.manifest_sha256 && part.bytes <= 1 << 20)
        {
            return None;
        }
        chain.push(parent.clone());
        current = &parent.plan;
    }
    Some(chain)
}

pub(crate) struct Ancestors;

impl Read for Ancestors {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 542;
    type Input = (Scope, Plan);
    type Output = Option<Vec<Entry>>;

    fn execute(cx: &mut Transaction<'_>, (scope, plan): Self::Input) -> Result<Self::Output> {
        scope.validate(cx)?;
        plan.scope.validate(cx)?;
        let entries = cx.document::<Vec<Entry>>(LEDGER)?.unwrap_or_default();
        Ok(ancestors(&entries, &plan, Some(scope)))
    }
}

impl Entry {
    fn recoverable(&self, scope: Scope) -> bool {
        self.scope.repository == scope.repository
            && self.scope.ownership_epoch <= scope.ownership_epoch
            && self.scope.placement_generation <= scope.placement_generation
            && matches!(self.state, State::Publishing | State::Published)
            && self.complete()
    }

    fn reconcile(&mut self, scope: Scope, oid: String, now: i64) -> bool {
        if !self.recoverable(scope) || !self.change(Action::Receipt(oid), now) {
            return false;
        }
        if self.scope != scope {
            // A concurrent replay in the destination must preserve fresh grants.
            self.readers.clear();
            self.scope = scope;
        }
        true
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Publication {
    pub entry: Entry,
    pub binding: super::file_commands::Binding,
    pub intended: super::file_commands::Intended,
}

pub(crate) struct Pending;

impl Read for Pending {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 540;
    type Input = (Scope, Option<Uuid>);
    type Output = Vec<Publication>;

    fn execute(cx: &mut Transaction<'_>, (scope, id): Self::Input) -> Result<Self::Output> {
        scope.validate(cx)?;
        let entries = cx.document::<Vec<Entry>>(LEDGER)?.unwrap_or_default();
        // Reservations are appended in parent order. A targeted retry need
        // only recheck the requested intent and its still-unverified parents.
        let entries = if let Some(id) = id {
            let Some(entry) = entries
                .iter()
                .find(|e| e.plan.request_id == id && e.recoverable(scope))
            else {
                return Ok(Vec::new());
            };
            let Some(mut chain) = ancestors(&entries, &entry.plan, None) else {
                return Ok(Vec::new());
            };
            chain.reverse();
            chain.push(entry.clone());
            chain
        } else {
            entries
        };
        let mut pending = Vec::new();
        for entry in entries {
            if !entry.recoverable(scope)
                || (entry.scope == scope
                    && entry.state == State::Published
                    && id != Some(entry.plan.request_id))
            {
                continue;
            }
            let Some((binding, intended)) = super::file_commands::lance_command(cx, &entry)? else {
                return Err(crate::cells::Error::Invalid("Missing frozen Lance command"));
            };
            pending.push(Publication {
                entry,
                binding,
                intended,
            });
        }
        Ok(pending)
    }
}

// Internal only. The receiver has checked the destination capsule and parts.
// Re-read the frozen command so a late worker cannot change the published OID.
pub(crate) struct Reconcile;

impl Mutation for Reconcile {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 540;
    type Input = (Scope, Uuid, String);
    type Output = Option<Entry>;

    fn execute(
        cx: &mut Transaction<'_>,
        (scope, id, oid): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        scope.validate(cx)?;
        let mut entries = cx.document::<Vec<Entry>>(LEDGER)?.unwrap_or_default();
        let Some(i) = entries.iter().position(|e| e.plan.request_id == id) else {
            return Ok(MutationResult::Rejected(None));
        };
        if ancestors(&entries, &entries[i].plan, Some(scope)).is_none() {
            return Ok(MutationResult::Rejected(None));
        }
        let entry = &mut entries[i];
        if !super::file_commands::lance_command(cx, entry)?
            .is_some_and(|(_, intent)| intent.new == oid)
            || !entry.reconcile(scope, oid, cx.now_ms())
        {
            return Ok(MutationResult::Rejected(None));
        }
        let saved = entry.clone();
        cx.put_document(LEDGER, &entries)?;
        Ok(MutationResult::Success(Some(saved)))
    }
}

pub(crate) struct Inspect;

impl Read for Inspect {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 539;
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
        let output = if let Some(index) = entries.iter().position(|e| e.plan.request_id == id) {
            let intent = &entries[index];
            // Serialize contenders before receive. A losing writer must still be
            // able to abort, even if both writers have already frozen commands.
            if matches!(action, Action::Publish)
                && entries.iter().any(|other| {
                    other.plan.request_id != id
                        && other.plan.branch == intent.plan.branch
                        && other.plan.parent == intent.plan.parent
                        && matches!(other.state, State::Publishing | State::Published)
                })
            {
                return reject();
            }
            let entry = &mut entries[index];
            let allowed = entry.scope == scope
                && match &action {
                    Action::Readers(_) => entry.actor == actor || entry.scope != entry.plan.scope,
                    _ => entry.plan.scope == scope && entry.actor == actor,
                };
            if !allowed || !entry.change(action, now) {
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
                scope,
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
