//! Bounded per-repository export ledger. Data stays outside the Cell.
//! Revocation takes effect before the worker removes the object.
use super::{
    CLASS, Mutation, MutationResult, Read, Transaction,
    dataset_jobs::{Artifact, Scope, Target, Work},
};
use crate::{
    auth::Identity,
    cells::{Error, Result},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const KEY: &str = "dataset-exports/v1";
const RETENTION_MS: i64 = 86_400_000;
const LEASE_MS: i64 = 180_000;
pub(crate) const MAX_BYTES: u64 = 16 << 20;
pub(crate) const MAX_ROWS: usize = 10_000;
pub(crate) const PART_ROWS: usize = 50_000;
pub(crate) const PARTITIONED_ROWS: usize = 40 * PART_ROWS;
const MAX_PARTS: usize = 64;
// Reserve room in the 128 KiB Cell document for four 64-part jobs,
// including full digests, alongside retained request IDs and their plans.
const HISTORY: usize = 12;
pub(crate) const VIEW_ROWS: usize = 100_000;
pub(crate) const VIEW_BYTES: u64 = 64 << 20;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Format {
    Jsonl,
    Csv,
    Parquet,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct View {
    #[serde(default)]
    pub partitioned: bool,
    pub format: Format,
    pub query: Option<String>,
    pub conditions: Option<String>,
    pub sort: Option<String>,
    pub descending: Option<bool>,
    pub columns: Option<String>,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum Field {
    Null,
    Bool,
    Int,
    UInt,
    Double,
    Text,
    Json,
}

pub(crate) type Schema = std::collections::BTreeMap<String, Field>;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct Plan {
    pub target: Target,
    pub actor: Identity,
    pub local: bool,
    pub offset: u64,
    pub count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<View>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Schema>,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Queued,
    Running,
    Ready,
    Failed,
    Revoked,
    Expired,
    Removed,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Part {
    pub artifact: Option<Artifact>,
    pub matched: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    range: Option<std::ops::Range<usize>>,
    attempts: u8,
    lease: Option<(Uuid, i64)>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Job {
    pub id: Uuid,
    pub object: Uuid,
    pub plan: Plan,
    pub created: i64,
    pub expires: i64,
    pub state: State,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Part>,
    pub artifact: Option<Artifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched: Option<usize>,
    pub attempts: u16,
    pub releases: u32,
    pub last_release: Option<i64>,
    pub revoked: Option<i64>,
    lease: Option<(Uuid, i64)>,
}

impl Job {
    pub(crate) fn partition(&self, lease: Uuid) -> Option<usize> {
        self.parts
            .iter()
            .position(|part| part.lease.is_some_and(|(key, _)| key == lease))
    }

    pub(crate) fn range(&self, index: usize) -> std::ops::Range<usize> {
        self.parts[index]
            .range
            .clone()
            .unwrap_or_else(|| index * PART_ROWS..((index + 1) * PART_ROWS).min(self.plan.count))
    }

    // Object slots stay fixed across splits so a concurrent writer's lease
    // and cleanup path never change. Present the final files in source order.
    pub(crate) fn order(&self) -> Vec<usize> {
        let mut indices = (0..self.parts.len()).collect::<Vec<_>>();
        indices.sort_by_key(|&i| self.range(i).start);
        indices
    }

    fn split(&mut self, lease: Uuid, now: i64) -> Outcome {
        let Some(index) = self.partition(lease) else {
            return Outcome::Unavailable;
        };
        if self.parts[index]
            .lease
            .is_none_or(|(_, until)| until <= now)
        {
            return Outcome::Unavailable;
        }
        let range = self.range(index);
        if range.len() < 2 || self.parts.len() >= MAX_PARTS {
            self.parts[index].lease = None;
            self.state = State::Failed;
            return Outcome::Accepted;
        }
        let mid = range.start + range.len() / 2;
        let child = |range| Part {
            range: Some(range),
            ..Part::default()
        };
        self.parts[index] = child(range.start..mid);
        self.parts.push(child(mid..range.end));
        Outcome::Accepted
    }

    fn next(&self, now: i64) -> Option<usize> {
        self.parts.iter().position(|part| {
            part.artifact.is_none() && part.lease.is_none_or(|(_, until)| until <= now)
        })
    }

    fn due(&self, now: i64, current: bool) -> bool {
        if self.state == State::Removed || self.lease.is_some_and(|(_, until)| until > now) {
            return false;
        }
        let active = self
            .parts
            .iter()
            .filter(|part| part.lease.is_some_and(|(_, until)| until > now))
            .count();
        // Cleanup must wait for expired, revoked or failed writers to stop
        // before deleting every possible object for the job.
        if !current
            || self.expires <= now
            || matches!(self.state, State::Revoked | State::Failed | State::Expired)
        {
            return active == 0;
        }
        self.state != State::Ready
            && (self.parts.is_empty() || active < 3 && self.next(now).is_some())
    }

    fn claim(&mut self, lease: Uuid, now: i64, current: bool) -> Outcome {
        if !current || self.expires <= now {
            self.state = State::Expired;
        }
        if matches!(self.state, State::Queued | State::Running) {
            if let Some(index) = self.next(now) {
                let part = &mut self.parts[index];
                if part.attempts >= 3 {
                    self.state = State::Failed;
                    return Outcome::Accepted;
                }
                part.attempts += 1;
                part.lease = Some((lease, now + LEASE_MS));
                self.attempts += 1;
                self.state = State::Running;
                return Outcome::Task(Box::new(self.clone()));
            }
            if self.attempts >= 3 {
                self.state = State::Failed;
            } else {
                self.attempts += 1;
                self.state = State::Running;
            }
        }
        self.lease = Some((lease, now + LEASE_MS));
        Outcome::Task(Box::new(self.clone()))
    }

    fn finish_part(
        &mut self,
        lease: Uuid,
        now: i64,
        result: Option<(Artifact, usize)>,
    ) -> Result<Outcome> {
        let Some(index) = self.partition(lease) else {
            return Ok(Outcome::Unavailable);
        };
        let count = self.range(index).len();
        let part = &mut self.parts[index];
        if part.lease.is_none_or(|(_, until)| until <= now) {
            return Ok(Outcome::Unavailable);
        }
        part.lease = None;
        let Some((artifact, matched)) = result else {
            self.state = State::Failed;
            return Ok(Outcome::Accepted);
        };
        if artifact.bytes > VIEW_BYTES || matched > count || (matched == 0) != (artifact.bytes == 0)
        {
            return Err(Error::Invalid("Invalid export part"));
        }
        part.artifact = Some(artifact);
        part.matched = matched;
        if self.parts.iter().all(|p| p.artifact.is_some()) {
            self.state = State::Ready;
            self.matched = Some(self.parts.iter().map(|p| p.matched).sum());
        }
        Ok(Outcome::Accepted)
    }

    fn owned(&self, actor: &Identity) -> bool {
        actor.subject == self.plan.actor.subject && actor.issuer == self.plan.actor.issuer
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Action {
    Submit(Box<Plan>, Uuid),
    Claim(Uuid),
    Finish(Uuid, Option<(Artifact, usize)>),
    Split(Uuid),
    Remove(Uuid),
    Release(Identity),
    Revoke(Identity),
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Outcome {
    Accepted,
    Conflict,
    Unavailable,
    Task(Box<Job>),
    Busy,
}

pub(super) fn pending(cx: &Transaction<'_>, scope: Scope) -> Result<Option<Work>> {
    let jobs = cx.document::<Vec<Job>>(KEY)?.unwrap_or_default();
    Ok(jobs
        .into_iter()
        .find(|j| j.due(cx.now_ms(), j.plan.target.scope == scope))
        .map(|j| Work {
            target: Target {
                scope,
                split: j.plan.target.split,
            },
            query: None,
            offer: None,
            export: Some(j.id),
        }))
}

pub(crate) struct Inspect;

impl Read for Inspect {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 512;
    type Input = (Scope, Identity);
    type Output = Vec<Job>;

    fn execute(cx: &mut Transaction<'_>, (scope, actor): Self::Input) -> Result<Self::Output> {
        scope.validate(cx)?;
        let mut jobs = cx.document::<Vec<Job>>(KEY)?.unwrap_or_default();
        jobs.retain(|j| j.plan.target.scope == scope && j.owned(&actor));
        for j in &mut jobs {
            if j.expires <= cx.now_ms() && !matches!(j.state, State::Removed | State::Revoked) {
                j.state = State::Expired;
            }
        }
        Ok(jobs)
    }
}

pub(crate) struct Change;

impl Mutation for Change {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 512;
    type Input = (Scope, Uuid, Action);
    type Output = Outcome;

    fn execute(
        cx: &mut Transaction<'_>,
        (scope, id, action): Self::Input,
    ) -> Result<MutationResult<Outcome>> {
        scope.validate(cx)?;
        let now = cx.now_ms();
        let mut jobs = cx.document::<Vec<Job>>(KEY)?.unwrap_or_default();
        let reject = |o| Ok(MutationResult::Rejected(o));
        let outcome = if let Action::Submit(plan, object) = action {
            let plan = *plan;
            plan.target.key()?;
            let needs_schema = plan
                .view
                .as_ref()
                .is_some_and(|v| v.partitioned && v.format != Format::Jsonl);
            if needs_schema != plan.schema.is_some()
                || plan.target.scope != scope
                || if plan.view.as_ref().is_some_and(|v| v.partitioned) {
                    plan.offset != 0
                        || !(1..=PARTITIONED_ROWS).contains(&plan.count)
                        || plan.view.as_ref().is_some_and(|v| v.sort.is_some())
                } else if plan.view.is_some() {
                    plan.offset != 0 || plan.count != VIEW_ROWS
                } else {
                    !(1..=MAX_ROWS).contains(&plan.count)
                }
                || serde_json::to_vec(&plan)?.len() > 4096
            {
                return Err(Error::Invalid("Invalid dataset export"));
            }
            if let Some(old) = jobs.iter().find(|j| j.id == id) {
                return reject(if old.plan == plan {
                    Outcome::Accepted
                } else {
                    Outcome::Conflict
                });
            }
            if jobs.iter().filter(|j| j.state != State::Removed).count() >= 4
                || jobs
                    .iter()
                    .any(|j| matches!(j.state, State::Queued | State::Running))
            {
                return reject(Outcome::Busy);
            }
            while jobs.len() >= HISTORY {
                let Some(pos) = jobs.iter().position(|j| j.state == State::Removed) else {
                    return reject(Outcome::Busy);
                };
                jobs.remove(pos);
            }
            let parts = if plan.view.as_ref().is_some_and(|v| v.partitioned) {
                vec![Part::default(); plan.count.div_ceil(PART_ROWS)]
            } else {
                Vec::new()
            };
            jobs.push(Job {
                parts,
                id,
                object,
                plan,
                created: now,
                expires: now + RETENTION_MS,
                state: State::Queued,
                artifact: None,
                matched: None,
                attempts: 0,
                releases: 0,
                last_release: None,
                revoked: None,
                lease: None,
            });
            Outcome::Accepted
        } else {
            let Some(job) = jobs.iter_mut().find(|j| j.id == id) else {
                return reject(Outcome::Unavailable);
            };
            let current = job.plan.target.scope == scope;
            let leased = |lease| {
                job.lease
                    .is_some_and(|(key, until)| key == lease && now < until)
            };
            match action {
                Action::Claim(lease) if job.due(now, current) => job.claim(lease, now, current),
                Action::Split(lease)
                    if current && job.state == State::Running && now < job.expires =>
                {
                    let outcome = job.split(lease, now);
                    if matches!(outcome, Outcome::Unavailable) {
                        return reject(outcome);
                    }
                    outcome
                }
                Action::Finish(lease, result)
                    if current
                        && !job.parts.is_empty()
                        && job.state == State::Running
                        && now < job.expires =>
                {
                    let outcome = job.finish_part(lease, now, result)?;
                    if matches!(&outcome, Outcome::Unavailable) {
                        return reject(outcome);
                    }
                    outcome
                }
                Action::Finish(lease, artifact)
                    if current
                        && leased(lease)
                        && job.state == State::Running
                        && now < job.expires =>
                {
                    job.lease = None;
                    job.state = if artifact.is_some() {
                        State::Ready
                    } else {
                        State::Failed
                    };
                    if let Some((artifact, matched)) = artifact {
                        if matched > job.plan.count
                            || artifact.bytes
                                > if job.plan.view.is_some() {
                                    VIEW_BYTES
                                } else {
                                    MAX_BYTES
                                }
                        {
                            return Err(Error::Invalid("Invalid export size"));
                        }
                        job.artifact = Some(artifact);
                        job.matched = Some(matched);
                    }
                    Outcome::Accepted
                }
                Action::Remove(lease)
                    if leased(lease)
                        && matches!(job.state, State::Expired | State::Failed | State::Revoked) =>
                {
                    job.lease = None;
                    job.parts.clear();
                    job.state = State::Removed;
                    Outcome::Accepted
                }
                Action::Release(actor)
                    if current
                        && job.owned(&actor)
                        && job.state == State::Ready
                        && now < job.expires =>
                {
                    job.releases = job.releases.saturating_add(1);
                    job.last_release = Some(now);
                    Outcome::Accepted
                }
                Action::Revoke(actor)
                    if current && job.owned(&actor) && job.state != State::Removed =>
                {
                    job.revoked = Some(now);
                    job.state = State::Revoked;
                    Outcome::Accepted
                }
                _ => return reject(Outcome::Unavailable),
            }
        };
        cx.put_document(KEY, &jobs)?;
        Ok(MutationResult::Success(outcome))
    }
}

#[cfg(test)]
#[path = "dataset_exports_tests.rs"]
mod tests;
