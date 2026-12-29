//! One active query per repository. The Cell folds a slice and advances
//! its cursor in one transaction so a lost completion reply cannot double-count.
use super::{
    CLASS, Mutation, MutationResult, Read, Transaction,
    dataset_jobs::{Artifact, Scope, Target, Work},
};
use crate::{
    auth::Identity,
    cells::{Error, Result},
    iceberg::scan_plan::Reduction,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) const LANES: usize = 3;
const HISTORY: usize = 8;
const LEASE_MS: i64 = 180_000;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct Plan {
    pub target: Target,
    pub root: Artifact,
    pub rows: u64,
    pub actor: Identity,
    pub local: bool,
    pub sql: String,
    pub reductions: Vec<(String, Reduction)>,
}

#[derive(Default, Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Position {
    pub page: usize,
    pub shard: usize,
    pub group: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Task {
    pub plan: Plan,
    #[serde(default)]
    pub stripe_small_splits: bool,
    pub lane: usize,
    pub start: Position,
}

#[derive(Serialize, Deserialize, Default)]
struct Lane {
    start: Position,
    lease: Option<(Uuid, i64)>,
    attempts: u8,
    done: bool,
}

#[derive(Serialize, Deserialize)]
struct Job {
    id: Uuid,
    plan: Plan,
    // Persist assignment with the cursor. Switching an in-flight shard
    // scan to row groups would double-count previously reduced groups.
    #[serde(default)]
    stripe_small_splits: bool,
    lanes: [Lane; LANES],
    values: Vec<Option<String>>,
    checkpoints: u64,
    error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct View {
    pub id: Uuid,
    pub commit: String,
    pub source_rows: u64,
    pub checkpoints: u64,
    pub completed_lanes: usize,
    pub total_lanes: usize,
    pub state: String,
    pub rows: Option<Vec<std::collections::BTreeMap<String, Option<String>>>>,
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Action {
    Submit(Box<Plan>),
    Claim {
        lease: Uuid,
    },
    Complete {
        lease: Uuid,
        next: Option<Position>,
        values: Vec<Option<String>>,
    },
    Fail {
        lease: Uuid,
    },
    Cancel(Identity),
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Command {
    pub scope: Scope,
    pub id: Uuid,
    pub action: Action,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Outcome {
    Accepted,
    Busy,
    Conflict,
    Stale,
    Claimed(Box<Task>),
}

fn prefix(scope: Scope) -> String {
    format!(
        "dataset-sql/{}/{}",
        scope.ownership_epoch, scope.placement_generation
    )
}

impl Job {
    fn active(&self) -> bool {
        self.error.is_none() && self.lanes.iter().any(|l| !l.done)
    }

    fn available(&self, now: i64) -> Option<usize> {
        self.lanes
            .iter()
            .position(|lane| !lane.done && lane.lease.is_none_or(|(_, expires)| expires <= now))
    }

    fn owned(&self, actor: &Identity) -> bool {
        self.plan.actor.subject == actor.subject && self.plan.actor.issuer == actor.issuer
    }

    fn view(self) -> View {
        let state = match self.error.as_deref() {
            Some("cancelled") => "cancelled",
            Some(_) => "failed",
            None if self.active() => "running",
            None => "complete",
        };
        let rows = (state == "complete").then(|| {
            vec![
                self.plan
                    .reductions
                    .into_iter()
                    .map(|(name, _)| name)
                    .zip(self.values)
                    .collect(),
            ]
        });
        View {
            id: self.id,
            commit: self.plan.target.split.commit,
            source_rows: self.plan.rows,
            checkpoints: self.checkpoints,
            completed_lanes: self.lanes.iter().filter(|l| l.done).count(),
            total_lanes: LANES,
            state: state.into(),
            rows,
            error: self.error,
        }
    }

    fn apply(&mut self, action: Action, now: i64) -> Result<Outcome> {
        if !self.active() {
            return Ok(Outcome::Stale);
        }
        let lease = match action {
            Action::Claim { lease } => {
                let Some(index) = self.available(now) else {
                    return Ok(Outcome::Stale);
                };
                let lane = &mut self.lanes[index];
                if lane.attempts >= 3 {
                    self.error = Some("partition retry limit exceeded".into());
                    return Ok(Outcome::Accepted);
                }
                lane.attempts += 1;
                lane.lease = Some((
                    lease,
                    now.checked_add(LEASE_MS)
                        .ok_or(Error::Invalid("Invalid SQL lease"))?,
                ));
                return Ok(Outcome::Claimed(Box::new(Task {
                    plan: self.plan.clone(),
                    stripe_small_splits: self.stripe_small_splits,
                    lane: index,
                    start: lane.start,
                })));
            }
            Action::Cancel(actor) if self.owned(&actor) => {
                self.error = Some("cancelled".into());
                return Ok(Outcome::Accepted);
            }
            Action::Fail { lease } | Action::Complete { lease, .. } => lease,
            _ => return Ok(Outcome::Stale),
        };
        let Some(lane) = self
            .lanes
            .iter_mut()
            .find(|l| matches!(l.lease,Some((id,expires)) if id==lease && expires>now))
        else {
            return Ok(Outcome::Stale);
        };
        lane.lease = None;
        let Action::Complete { next, values, .. } = action else {
            if lane.attempts >= 3 {
                self.error = Some("partition failed or access changed".into())
            }
            return Ok(Outcome::Accepted);
        };
        if values.len() != self.values.len() || next.is_some_and(|pos| pos <= lane.start) {
            return Err(Error::Invalid("Invalid SQL checkpoint"));
        }
        for ((total, value), (_, op)) in self
            .values
            .iter_mut()
            .zip(values)
            .zip(&self.plan.reductions)
        {
            let parse = |text: &str| {
                text.parse::<i128>()
                    .map_err(|_| Error::Invalid("Invalid integer aggregate"))
            };
            let Some(value) = value else { continue };
            let n = parse(&value)?;
            let merged = match total.as_deref().map(parse).transpose()? {
                None => n,
                Some(old) => match op {
                    Reduction::Add => old
                        .checked_add(n)
                        .ok_or(Error::Invalid("Aggregate overflow"))?,
                    Reduction::Min => old.min(n),
                    Reduction::Max => old.max(n),
                },
            };
            *total = Some(merged.to_string());
        }
        if let Some(next) = next {
            lane.start = next
        } else {
            lane.done = true
        }
        lane.attempts = 0;
        self.checkpoints += 1;
        Ok(Outcome::Accepted)
    }
}

pub(super) fn pending(cx: &Transaction<'_>, scope: Scope) -> Result<Option<Work>> {
    let Some(job) = cx.document::<Job>(&prefix(scope))? else {
        return Ok(None);
    };
    Ok(
        (job.active() && job.available(cx.now_ms()).is_some()).then_some(Work {
            target: job.plan.target,
            offer: None,
            query: Some(job.id),
            export: None,
        }),
    )
}

pub(crate) struct Inspect;

impl Read for Inspect {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 511;
    type Input = (Scope, Uuid, Identity);
    type Output = Option<View>;

    fn execute(cx: &mut Transaction<'_>, (scope, id, actor): Self::Input) -> Result<Self::Output> {
        scope.validate(cx)?;
        let key = prefix(scope);
        let job = match cx.document::<Job>(&key)? {
            Some(job) if job.id == id => Some(job),
            _ => cx.document::<Job>(&format!("{key}/{id}"))?,
        };
        Ok(job.filter(|j| j.owned(&actor)).map(Job::view))
    }
}

pub(crate) struct Change;

impl Mutation for Change {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 511;
    type Input = Command;
    type Output = Outcome;

    fn execute(cx: &mut Transaction<'_>, cmd: Command) -> Result<MutationResult<Outcome>> {
        let Command { scope, id, action } = cmd;
        scope.validate(cx)?;
        let key = prefix(scope);
        let current = cx.document::<Job>(&key)?;
        let (job, outcome) = if let Action::Submit(plan) = action {
            let plan = *plan;
            if plan.target.scope != scope
                || plan.sql.len() > 2048
                || !(1..=32).contains(&plan.reductions.len())
                || serde_json::to_vec(&plan)?.len() > 32 * 1024
            {
                return Err(Error::Invalid("Invalid SQL plan"));
            }
            let previous = if current.as_ref().is_some_and(|j| j.id == id) {
                current.as_ref().map(|j| j.plan.clone())
            } else {
                cx.document::<Job>(&format!("{key}/{id}"))?.map(|j| j.plan)
            };
            if let Some(old) = previous {
                return Ok(MutationResult::Rejected(if old == plan {
                    Outcome::Accepted
                } else {
                    Outcome::Conflict
                }));
            }
            if let Some(old) = current {
                if old.active() {
                    return Ok(MutationResult::Rejected(Outcome::Busy));
                }
                let history = format!("{key}/history");
                let mut ids = cx.document::<Vec<Uuid>>(&history)?.unwrap_or_default();
                if ids.len() >= HISTORY {
                    cx.delete_document(&format!("{key}/{}", ids.remove(0)))?;
                }
                ids.push(old.id);
                cx.put_document(&format!("{key}/{}", old.id), &old)?;
                cx.put_document(&history, &ids)?;
            }
            (
                Job {
                    id,
                    values: vec![None; plan.reductions.len()],
                    plan,
                    stripe_small_splits: true,
                    lanes: Default::default(),
                    checkpoints: 0,
                    error: None,
                },
                Outcome::Accepted,
            )
        } else {
            let Some(mut job) = current.filter(|j| j.id == id) else {
                return Ok(MutationResult::Rejected(Outcome::Stale));
            };
            let outcome = job.apply(action, cx.now_ms())?;
            if matches!(outcome, Outcome::Stale) {
                return Ok(MutationResult::Rejected(outcome));
            }
            (job, outcome)
        };
        cx.put_document(&key, &job)?;
        Ok(MutationResult::Success(outcome))
    }
}

#[cfg(test)]
#[path = "dataset_sql_tests.rs"]
mod tests;
