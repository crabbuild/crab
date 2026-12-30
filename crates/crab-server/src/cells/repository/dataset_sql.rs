//! One active query per repository. The Cell folds a slice and advances
//! its cursor in one transaction so a lost completion reply cannot double-count.
use super::{
    CLASS, Mutation, MutationResult, Read, Transaction,
    dataset_jobs::{Artifact, Scope, Target, Work},
    iceberg_outputs,
};
use crate::{
    auth::Identity,
    cells::{Error, Result},
    iceberg::scan_plan::Reduction,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) const LANES: usize = 3;
pub(crate) const MAX_ROWS: usize = 256;
pub(crate) const RESULT_BYTES: usize = 64 * 1024;
pub(crate) type Row = Vec<Option<String>>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Batch {
    // Existing scalar checkpoints persist a flat array. An object keeps
    // an empty grouped result distinct from a scalar with no columns.
    Scalar(Row),
    Multiple { rows: Vec<Row> },
}

const LIMIT_MESSAGE: &str =
    "Query exceeds the spill or result budget. Filter the input or select fewer columns.";
const MAX_RUNS: usize = 96;
const MAX_SPILL: usize = 256 << 20;
const RETENTION_MS: i64 = 24 * 60 * 60_000;
const HISTORY: usize = 8;

// Kept in the private Cell only. The per-object key outlives the worker
// and is never exposed in HTTP status, including on unauthenticated hosts.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Blob {
    pub lease: Uuid,
    pub key: [u8; 32],
    pub bytes: usize,
    pub rows: usize,
    #[serde(default)]
    pub preview: Option<usize>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Inspection {
    pub view: View,
    pub object: Option<Blob>,
}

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

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Task {
    pub plan: Plan,
    #[serde(default)]
    pub stripe_small_splits: bool,
    pub lane: usize,
    pub start: Position,
    #[serde(default)]
    pub publish: Option<Vec<Row>>,
    #[serde(default)]
    pub runs: Vec<Blob>,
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
    values: Batch,
    #[serde(default)]
    publish: Option<Lane>,
    #[serde(default)]
    result: Option<Blob>,
    #[serde(default)]
    runs: Vec<Blob>,
    #[serde(default)]
    expires: Option<i64>,
    checkpoints: u64,
    error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct View {
    pub id: Uuid,
    pub commit: String,
    pub config: String,
    pub split: String,
    pub source_rows: u64,
    pub checkpoints: u64,
    pub completed_lanes: usize,
    pub total_lanes: usize,
    pub state: String,
    pub rows: Option<Vec<std::collections::BTreeMap<String, Option<String>>>>,
    pub error: Option<String>,
    pub expires: Option<i64>,
    pub result_rows: Option<usize>,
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
        values: Batch,
    },
    Reserve {
        lease: Uuid,
        bytes: usize,
    },
    Spill {
        object: Blob,
        next: Option<Position>,
    },
    Publish(Blob),
    TooLarge {
        lease: Uuid,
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
    Reserved,
    Spill,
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

// Budget repeated aliases as well as values. The status response
// materializes names for every row even though the Cell stores them once.
pub(crate) fn result_bytes(ops: &[(String, Reduction)], rows: &[Row]) -> Result<usize> {
    let names: Vec<_> = ops.iter().map(|(name, _)| name).collect();
    Ok(serde_json::to_vec(rows)?.len() + rows.len() * serde_json::to_vec(&names)?.len())
}

fn compare(ops: &[(String, Reduction)], left: &Row, right: &Row) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    for ((_, op), (a, b)) in ops.iter().zip(left.iter().zip(right)) {
        let Reduction::Order {
            integer,
            asc,
            nulls_first,
            ..
        } = *op
        else {
            break;
        };
        let order = match (a, b) {
            (Some(a), Some(b)) => {
                let cmp = if integer {
                    a.parse::<i64>().ok().cmp(&b.parse::<i64>().ok())
                } else {
                    a.cmp(b)
                };
                if asc { cmp } else { cmp.reverse() }
            }
            (None, None) => Ordering::Equal,
            (None, Some(_)) if nulls_first => Ordering::Less,
            (Some(_), None) if !nulls_first => Ordering::Less,
            _ => Ordering::Greater,
        };
        if !order.is_eq() {
            return order;
        }
    }
    left.cmp(right)
}

fn merge(ops: &[(String, Reduction)], rows: &mut Vec<Row>, incoming: Vec<Row>) -> Result<()> {
    if incoming.iter().any(|row| row.len() != ops.len()) {
        return Err(Error::Invalid("Invalid SQL row"));
    }
    if let Some((_, Reduction::Order { limit, .. })) = ops.first() {
        // Every omitted row already has at least N predecessors in its
        // slice. Only the N best candidates survive each checkpoint.
        for (i, (_, op)) in ops.iter().enumerate() {
            if matches!(op, Reduction::Order { integer: true, .. })
                && incoming
                    .iter()
                    .any(|row| row[i].as_ref().is_some_and(|n| n.parse::<i64>().is_err()))
            {
                return Err(Error::Invalid("Invalid integer order key"));
            }
        }
        rows.extend(incoming);
        rows.sort_by(|left, right| compare(ops, left, right));
        rows.truncate(*limit);
        return Ok(());
    }
    let key = ops
        .iter()
        .position(|(_, op)| *op == Reduction::Group)
        .ok_or(Error::Invalid("Missing group key"))?;
    for row in incoming {
        match rows.binary_search_by(|old| old[key].cmp(&row[key])) {
            Ok(i) => fold(ops, &mut rows[i], row)?,
            Err(i) => rows.insert(i, row),
        }
    }
    Ok(())
}

pub(crate) fn fold(ops: &[(String, Reduction)], totals: &mut Row, values: Row) -> Result<()> {
    if values.len() != ops.len() || totals.len() != ops.len() {
        return Err(Error::Invalid("Invalid SQL checkpoint"));
    }
    for ((total, value), (_, op)) in totals.iter_mut().zip(values).zip(ops) {
        if *op == Reduction::Group {
            continue;
        }
        let parse = |text: &str| {
            text.parse::<i128>()
                .map_err(|_| Error::Invalid("Invalid integer aggregate"))
        };
        let Some(value) = value else { continue };
        let n = parse(&value)?;
        let merged = match total.as_deref().map(parse).transpose()? {
            None => n,
            Some(old) => match op {
                Reduction::Group | Reduction::Order { .. } | Reduction::Project => {
                    return Err(Error::Invalid("Invalid aggregate"));
                }
                Reduction::Add => old
                    .checked_add(n)
                    .ok_or(Error::Invalid("Aggregate overflow"))?,
                Reduction::Min => old.min(n),
                Reduction::Max => old.max(n),
            },
        };
        *total = Some(merged.to_string());
    }
    Ok(())
}

impl Job {
    fn active(&self) -> bool {
        self.error.is_none() && (self.lanes.iter().any(|l| !l.done) || self.publish.is_some())
    }

    fn available(&self, now: i64) -> Option<usize> {
        self.lanes
            .iter()
            .chain(&self.publish)
            .position(|lane| !lane.done && lane.lease.is_none_or(|(_, expires)| expires <= now))
    }

    fn publisher(&self, lease: Uuid, now: i64) -> bool {
        self.error.is_none()
            && self
                .publish
                .as_ref()
                .and_then(|lane| lane.lease)
                .is_some_and(|(id, until)| id == lease && until > now)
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
            let rows = match self.values {
                Batch::Scalar(row) => vec![row],
                Batch::Multiple { rows } => rows,
            };
            rows.into_iter()
                .map(|row| {
                    self.plan
                        .reductions
                        .iter()
                        .map(|(name, _)| name.clone())
                        .zip(row)
                        .collect()
                })
                .collect()
        });
        View {
            id: self.id,
            commit: self.plan.target.split.commit,
            config: self.plan.target.split.config,
            split: self.plan.target.split.split,
            source_rows: self.plan.rows,
            checkpoints: self.checkpoints,
            completed_lanes: self.lanes.iter().filter(|l| l.done).count(),
            total_lanes: LANES,
            state: state.into(),
            rows,
            error: self.error,
            expires: self.expires,
            result_rows: self.result.as_ref().map(|o| o.rows),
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
                let lane = self
                    .lanes
                    .iter_mut()
                    .chain(&mut self.publish)
                    .nth(index)
                    .ok_or(Error::Invalid("Missing SQL lane"))?;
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
                    runs: if index == LANES {
                        self.runs.clone()
                    } else {
                        Vec::new()
                    },
                    publish: match &self.values {
                        Batch::Multiple { rows } if index == LANES => Some(rows.clone()),
                        _ => None,
                    },
                })));
            }
            Action::Cancel(actor) if self.owned(&actor) => {
                self.error = Some("cancelled".into());
                return Ok(Outcome::Accepted);
            }
            Action::Complete { lease, .. } if self.publisher(lease, now) => {
                return Ok(Outcome::Stale);
            }
            Action::TooLarge { lease }
            | Action::Fail { lease }
            | Action::Complete { lease, .. } => lease,
            _ => return Ok(Outcome::Stale),
        };
        let Some(lane) = self
            .lanes
            .iter_mut()
            .chain(&mut self.publish)
            .find(|l| matches!(l.lease,Some((id,expires)) if id==lease && expires>now))
        else {
            return Ok(Outcome::Stale);
        };
        lane.lease = None;
        if matches!(action, Action::TooLarge { .. }) {
            self.error = Some(LIMIT_MESSAGE.into());
            return Ok(Outcome::Accepted);
        }
        let Action::Complete { next, values, .. } = action else {
            if lane.attempts >= 3 {
                self.error = Some("partition failed or access changed".into())
            }
            return Ok(Outcome::Accepted);
        };
        if next.is_some_and(|pos| pos <= lane.start) {
            return Err(Error::Invalid("Invalid SQL checkpoint"));
        }
        let ops = &self.plan.reductions;
        match (&mut self.values, values) {
            (Batch::Scalar(total), Batch::Scalar(row)) => fold(ops, total, row)?,
            (Batch::Multiple { rows }, Batch::Multiple { rows: incoming }) => {
                merge(ops, rows, incoming)?;
                if rows.len() > MAX_ROWS || result_bytes(ops, rows)? > RESULT_BYTES {
                    if !ops.iter().any(|(_, op)| *op == Reduction::Group) {
                        self.error = Some(LIMIT_MESSAGE.into());
                        return Ok(Outcome::Accepted);
                    }
                    // Reject the transaction, retaining both the original
                    // accumulator and lease until the run is durable.
                    return Ok(Outcome::Spill);
                }
            }
            _ => return Err(Error::Invalid("Invalid SQL batch")),
        }
        if let Some(next) = next {
            lane.start = next
        } else {
            lane.done = true
        }
        lane.attempts = 0;
        self.checkpoints += 1;
        if self.lanes.iter().all(|l| l.done)
            && matches!(&self.values,Batch::Multiple{rows} if !rows.is_empty() || !self.runs.is_empty())
        {
            self.publish = Some(Lane::default());
        }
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

#[derive(Serialize, Deserialize)]
pub(crate) struct Saved {
    id: Uuid,
    query: String,
}

pub(crate) struct History;

impl Read for History {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 538;
    type Input = (Target, Identity);
    type Output = Vec<Saved>;

    fn execute(cx: &mut Transaction<'_>, (target, actor): Self::Input) -> Result<Self::Output> {
        target.scope.validate(cx)?;
        let key = prefix(target.scope);
        let ids = cx
            .document::<Vec<Uuid>>(&format!("{key}/history"))?
            .unwrap_or_default();
        let mut results = Vec::new();
        for path in
            std::iter::once(key.clone()).chain(ids.iter().rev().map(|id| format!("{key}/{id}")))
        {
            if let Some(job) = cx.document::<Job>(&path)?
                && job.owned(&actor)
                && job.plan.target == target
                && job.expires.is_none_or(|end| end > cx.now_ms())
                && job.error.is_none()
                && !job.active()
            {
                results.push(Saved {
                    id: job.id,
                    query: job.plan.sql,
                });
            }
        }
        Ok(results)
    }
}

pub(crate) struct Inspect;

impl Read for Inspect {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 511;
    type Input = (Scope, Uuid, Identity);
    type Output = Option<Inspection>;

    fn execute(cx: &mut Transaction<'_>, (scope, id, actor): Self::Input) -> Result<Self::Output> {
        scope.validate(cx)?;
        let key = prefix(scope);
        let job = match cx.document::<Job>(&key)? {
            Some(job) if job.id == id => Some(job),
            _ => cx.document::<Job>(&format!("{key}/{id}"))?,
        };
        Ok(job
            .filter(|j| j.owned(&actor) && j.expires.is_none_or(|end| end > cx.now_ms()))
            .map(|job| Inspection {
                object: job.result.clone(),
                view: job.view(),
            }))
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
                    let expired = ids.remove(0);
                    let path = format!("{key}/{expired}");
                    if let Some(object) = cx.document::<Job>(&path)?.and_then(|j| j.result) {
                        iceberg_outputs::retire(cx, expired, [object.lease])?;
                    }
                    cx.delete_document(&path)?;
                }
                ids.push(old.id);
                cx.put_document(&format!("{key}/{}", old.id), &old)?;
                cx.put_document(&history, &ids)?;
            }
            (
                Job {
                    id,
                    values: if plan
                        .reductions
                        .iter()
                        .any(|(_, op)| matches!(op, Reduction::Group | Reduction::Order { .. }))
                    {
                        Batch::Multiple { rows: Vec::new() }
                    } else {
                        Batch::Scalar(vec![None; plan.reductions.len()])
                    },
                    plan,
                    stripe_small_splits: true,
                    lanes: Default::default(),
                    publish: None,
                    result: None,
                    runs: Vec::new(),
                    expires: None,
                    checkpoints: 0,
                    error: None,
                },
                Outcome::Accepted,
            )
        } else {
            let Some(mut job) = current.filter(|j| j.id == id) else {
                return Ok(MutationResult::Rejected(Outcome::Stale));
            };
            let now = cx.now_ms();
            let scanning = |lease| {
                job.active()
                    && job
                        .lanes
                        .iter()
                        .any(|lane| matches!(lane.lease,Some((id,until)) if id==lease && until>now))
            };
            let outcome = match action {
                Action::Reserve { lease, bytes }
                    if job.publisher(lease, now) || scanning(lease) =>
                {
                    if !job.publisher(lease, now)
                        && (job.runs.len() >= MAX_RUNS
                            || job
                                .runs
                                .iter()
                                .map(|o| o.bytes)
                                .sum::<usize>()
                                .saturating_add(bytes)
                                > MAX_SPILL)
                    {
                        job.error = Some(LIMIT_MESSAGE.into());
                        Outcome::Accepted
                    } else if iceberg_outputs::reserve(cx, id, lease, 0, bytes)? {
                        Outcome::Reserved
                    } else {
                        job.error = Some("SQL result storage quota exceeded".into());
                        Outcome::Accepted
                    }
                }
                Action::Spill { object, next } if scanning(object.lease) => {
                    let lease = object.lease;
                    iceberg_outputs::seal_parts(
                        cx,
                        id,
                        lease,
                        object.bytes,
                        1,
                        Some(now.saturating_add(RETENTION_MS)),
                    )?;
                    job.runs.push(object);
                    job.apply(
                        Action::Complete {
                            lease,
                            next,
                            values: Batch::Multiple { rows: Vec::new() },
                        },
                        now,
                    )?
                }
                Action::Publish(object) if job.publisher(object.lease, now) => {
                    let expires = now.saturating_add(RETENTION_MS);
                    iceberg_outputs::seal_parts(
                        cx,
                        id,
                        object.lease,
                        object.bytes,
                        1,
                        Some(expires),
                    )?;
                    job.publish = None;
                    job.result = Some(object);
                    job.values = Batch::Multiple { rows: Vec::new() };
                    job.expires = Some(expires);
                    Outcome::Accepted
                }
                other => job.apply(other, now)?,
            };
            if matches!(outcome, Outcome::Stale | Outcome::Spill) {
                return Ok(MutationResult::Rejected(outcome));
            }
            if !job.active() && !job.runs.is_empty() {
                iceberg_outputs::retire(cx, id, job.runs.drain(..).map(|run| run.lease))?;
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
