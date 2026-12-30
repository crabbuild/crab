//! Each run attempt owns its immutable inputs, job queue and terminal delivery.
use super::{
    Error, OperationId, Result,
    application::{
        Mutation, MutationResult, Read, SqlValue, Transaction, invoke_mutation, invoke_read,
    },
    executor::End,
};
use crate::actions::plan::{Admission, Change, Instruction, Job, Outcome, Plan, conclusion};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};
use uuid::Uuid;

pub(in crate::cells) const CLASS: &str = "ActionRun";
pub(in crate::cells) const NAMESPACE: &str = "ACTION_RUNS";
pub(super) const STATE: &str = "actions/v1/run";
const RESULT: &str = "actions/v1/result";
const PLAN: &str = "actions/v1/plan";
const REUSED: &str = "actions/v1/reused";
const OBSERVED: &str = "actions/v1/observed";
const DISPATCH_CURSOR: &str = "actions/v1/dispatch_cursor";
const RETIRING: &str = "actions/v1/retiring";
const PERMITS: &str = "actions/v1/permits";
const OPEN: &str = "actions/v1/open/";
pub(super) const MAX_JOBS: usize = 32;
pub(crate) const JOB_LIMIT: usize = 2;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Key {
    pub repository: Uuid,
    pub run: Uuid,
    pub attempt: u32,
}

impl Key {
    // The HTTP API uses UUIDs. The Actions context needs the same identity
    // as a decimal string, without truncation or another durable counter.
    pub(crate) fn run_id(self) -> String {
        self.run.as_u128().to_string()
    }

    pub(super) fn name(self) -> String {
        format!("{}:{}:{}", self.repository, self.run, self.attempt)
    }

    pub(super) fn parse(name: &str) -> Result<Self> {
        let invalid = Error::Invalid("Invalid ActionRun identity");
        let mut parts = name.split(':');
        let mut uuid = || {
            parts
                .next()
                .and_then(|id| Uuid::parse_str(id).ok())
                .filter(|id| !id.is_nil())
                .ok_or(Error::Invalid("Invalid ActionRun ID"))
        };
        let key = Self {
            repository: uuid()?,
            run: uuid()?,
            attempt: parts
                .next()
                .and_then(|v| v.parse().ok())
                .filter(|n| *n > 0)
                .ok_or(invalid)?,
        };
        if key.name() != name {
            return Err(Error::Invalid("Noncanonical ActionRun identity"));
        }
        Ok(key)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Run {
    pub key: Key,
    pub workflow: Uuid,
    pub event: Uuid,
    pub source_transaction: String,
    pub push: Option<super::repository::actions::push::Origin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pull: Option<super::repository::actions::pull::Origin>,
    /// The cron line that started this run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    /// `owner/name` when Crab planned the first attempt. The catalog owns it.
    pub full_name: String,
    pub path: String,
    pub reference: String,
    pub commit: String,
    pub owner_epoch: u32,
    pub plan_digest: String,
    pub enrollment: Option<String>,
    pub queued_ms: i64,
    pub source_expires_ms: i64,
    pub queue_deadline_ms: i64,
    pub deadline_ms: i64,
}

impl Run {
    /// When this run ends, whatever is left of it. The queue deadline counts
    /// only until the first job starts.
    pub(super) fn expires_ms(&self, started: bool) -> i64 {
        if started {
            self.deadline_ms
        } else {
            self.queue_deadline_ms
        }
    }

    /// No work outlives the approval that admitted it.
    pub(super) fn limit(&mut self, expires_ms: i64) {
        self.queue_deadline_ms = self.queue_deadline_ms.min(expires_ms);
        self.deadline_ms = self.deadline_ms.min(expires_ms);
    }

    /// Whether Git started this run. Such a run has a check of its commit.
    pub(crate) fn automatic(&self) -> bool {
        self.push.is_some() || self.pull.is_some()
    }

    /// Whether a person asked for this run.
    pub(crate) fn requested(&self) -> bool {
        !self.automatic() && self.schedule.is_none()
    }

    pub(crate) fn trigger(&self) -> &'static str {
        if self.pull.as_ref().is_some_and(|p| p.group().is_some()) {
            "merge_group"
        } else if self.pull.is_some() {
            "pull_request"
        } else if self.push.is_some() {
            "push"
        } else if self.schedule.is_some() {
            "schedule"
        } else {
            "workflow_dispatch"
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Capture {
    pub run: Run,
    pub plan: Plan,
    #[serde(default)]
    pub replay: Replay,
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Replay {
    changes: BTreeMap<usize, Change>,
    artifacts: Vec<super::action_artifacts::Artifact>,
}

impl Capture {
    // Repository concurrency and ActionRun delivery must see the same ready
    // set. This binds the plan to the run, so store the approved plan first.
    pub(super) fn admit(&mut self) -> std::result::Result<Admission, &'static str> {
        self.plan.bind(&self.run);
        self.plan.admit(&self.replay.changes)
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct View {
    #[serde(default)]
    pub artifacts: Vec<super::action_artifacts::Artifact>,
    pub run: Run,
    pub status: String,
    pub jobs: Vec<Job>,
    pub reused_jobs: BTreeMap<String, u32>,
    pub permits: BTreeSet<usize>,
}

pub(super) fn initialize(ctx: &Transaction<'_>, key: Key, create: bool) -> Result<()> {
    let name = key.name();
    if ctx
        .query(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='action_run_identity'",
            &[],
        )?
        .rows
        .is_empty()
    {
        // Only delivery from the Repository's durable start record creates a run.
        if !create {
            return Err(Error::NotInitialized);
        }
        ctx.install_schema(include_str!("actions/schema.sql"))?;
        ctx.query(
            "INSERT INTO action_run_identity(singleton,name) VALUES(1,?)",
            &[SqlValue::Text(name.clone())],
        )?;
    }
    if ctx
        .query(
            "SELECT name FROM action_run_identity WHERE singleton=1",
            &[],
        )?
        .rows
        != [vec![SqlValue::Text(name)]]
    {
        return Err(Error::Invalid("ActionRun identity mismatch"));
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
pub(super) struct Demand {
    pub key: Key,
    pub ready: BTreeSet<usize>,
}

// A retry must report current demand, including any promotion that
// committed before the original reply was lost.
fn demand(ctx: &Transaction<'_>, key: Key) -> Result<MutationResult<Demand>> {
    let ready = ctx
        .documents_after::<Job>("actions/v1/jobs/", None, 32)?
        .iter()
        .enumerate()
        .filter_map(|(i, (_, job))| (job.state == "queued").then_some(i))
        .collect();
    Ok(MutationResult::Success(Demand { key, ready }))
}

pub(super) struct Start;

impl Mutation for Start {
    const CLASS: &'static str = CLASS;
    type Input = Capture;
    type Output = Demand;

    fn execute(ctx: &mut Transaction<'_>, mut capture: Capture) -> Result<MutationResult<Demand>> {
        let Capture { run, plan, .. } = &capture;
        if plan.digest()? != run.plan_digest || plan.jobs.is_empty() || plan.jobs.len() > MAX_JOBS {
            return Err(Error::Invalid("Invalid ActionRun plan"));
        }
        if let Some(prior) = ctx.document::<Run>(STATE)? {
            if prior != *run {
                return Err(Error::RequestConflict);
            }
            return demand(ctx, prior.key);
        }
        ctx.put_document(STATE, run)?;
        ctx.put_document(PLAN, plan)?;
        ctx.put_document(PERMITS, &BTreeSet::<usize>::new())?;
        let admission = capture.admit();
        let Capture { run, plan, replay } = capture;
        if !replay.changes.is_empty() {
            // Status polling only needs provenance, never the full job outputs.
            let mut origins = BTreeMap::new();
            for (&i, change) in &replay.changes {
                if let Change::Reused { attempt, .. } = change {
                    let job = plan.jobs.get(i).ok_or(Error::RequestConflict)?;
                    origins.insert(&job.id, *attempt);
                }
            }
            ctx.put_document(REUSED, &origins)?;
            ctx.put_document(OBSERVED, &replay.changes)?;
            super::action_artifacts::inherit(ctx, &replay.artifacts)?;
        }
        // A run can start with nothing left to do, or with values that break
        // one of its expressions. Neither would ever reach another job.
        let states = admission.map(|a| a.states).unwrap_or_default();
        let status = if states.is_empty() {
            Some("invalid_workflow")
        } else {
            conclusion(&states)
        };
        for (i, mut job) in plan.jobs.into_iter().enumerate() {
            if let Some(state) = states.get(i) {
                job.state = (*state).into();
            }
            ctx.put_document(&format!("actions/v1/jobs/{i:02}"), &job)?;
        }
        if let Some(status) = status {
            finish(ctx, status)?;
            ctx.set_alarm(Some(ctx.now_ms()))?;
        } else {
            ctx.set_alarm(Some(run.queue_deadline_ms))?;
        }
        demand(ctx, run.key)
    }
}

#[derive(Deserialize, Serialize)]
struct Terminal {
    status: String,
    delivered: bool,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Grant {
    pub run: Run,
    pub jobs: BTreeSet<usize>,
}

pub(super) fn permits(ctx: &Transaction<'_>) -> Result<BTreeSet<usize>> {
    ctx.document(PERMITS)?.ok_or(Error::NotInitialized)
}

/// When and why a job ended without a result from its runner.
pub(super) fn lost(ctx: &Transaction<'_>, job: usize) -> Result<Option<(i64, End)>> {
    let mut changes: BTreeMap<usize, Change> = ctx.document(OBSERVED)?.unwrap_or_default();
    Ok(match changes.remove(&job) {
        Some(Change::Expired { at, lost: true }) => Some((at, End::Lost)),
        Some(Change::Expired { at, lost: false }) => Some((at, End::Expired)),
        _ => None,
    })
}

pub(super) fn opening_key(job: usize) -> String {
    format!("{OPEN}{job:02}")
}

fn expires_ms(ctx: &Transaction<'_>, run: &Run) -> Result<i64> {
    let started = !ctx.documents_after::<String>(OPEN, None, 1)?.is_empty();
    Ok(run.expires_ms(started))
}

// An alarm may lose the grant while awaiting the Repository. Persist
// entry into the provider gate before opening. A revoked job without this
// marker can release an unbound claim without inferring anything from RPCs.
pub(super) fn begin_open(ctx: &Transaction<'_>, job: usize, name: &str) -> Result<()> {
    if !permits(ctx)?.contains(&job) {
        return Err(Error::RequestConflict);
    }
    let key = opening_key(job);
    match ctx.document::<String>(&key)? {
        Some(saved) if saved != name => Err(Error::RequestConflict),
        Some(_) => Ok(()),
        None => ctx.put_document(&key, &name),
    }
}

pub(super) fn revoked_opening(ctx: &Transaction<'_>, job: usize) -> Result<Option<String>> {
    if permits(ctx)?.contains(&job) {
        return Err(Error::RequestConflict);
    }
    ctx.document(&opening_key(job))
}

/// Another run has given up a sandbox, so this one looks for its turn.
pub(super) struct Wake;

impl Mutation for Wake {
    const CLASS: &'static str = CLASS;
    type Input = Key;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, _: Key) -> Result<MutationResult<()>> {
        if ctx.document::<Terminal>(RESULT)?.is_none() {
            ctx.set_alarm(Some(ctx.now_ms()))?;
        }
        Ok(MutationResult::Success(()))
    }
}

impl Mutation for Grant {
    const CLASS: &'static str = CLASS;
    type Input = Self;
    type Output = Key;

    fn execute(ctx: &mut Transaction<'_>, grant: Self) -> Result<MutationResult<Key>> {
        let Grant { run, jobs } = grant;
        if ctx.document::<Run>(STATE)?.as_ref() != Some(&run)
            || jobs.is_empty()
            || jobs.len() > JOB_LIMIT
        {
            return Err(Error::RequestConflict);
        }
        // The repository may have reassigned a cancelled slot before an old
        // grant arrives. Only cancellation can shrink the accepted set.
        let held = permits(ctx)?;
        if !held.is_subset(&jobs) || ctx.now_ms() >= expires_ms(ctx, &run)? {
            return Err(Error::RequestConflict);
        }
        for job in &jobs {
            if ctx
                .document::<Job>(&format!("actions/v1/jobs/{job:02}"))?
                .is_none_or(|row| row.state != "queued")
            {
                return Err(Error::RequestConflict);
            }
        }
        if held != jobs {
            ctx.put_document(PERMITS, &jobs)?;
            if run.enrollment.is_some() {
                ctx.set_alarm(Some(ctx.now_ms()))?;
            }
            advance_revision(ctx)?;
        }
        Ok(MutationResult::Success(run.key))
    }
}

fn finish(ctx: &Transaction<'_>, status: &str) -> Result<()> {
    for (key, mut job) in ctx.documents_after::<Job>("actions/v1/jobs/", None, 32)? {
        if matches!(job.state.as_str(), "queued" | "blocked") {
            job.state = status.into();
            ctx.put_document(&key, &job)?;
        }
    }
    // The Repository holds active claims until the parent proves retirement.
    ctx.put_document(PERMITS, &BTreeSet::<usize>::new())?;
    ctx.put_document(
        RESULT,
        &Terminal {
            status: status.into(),
            delivered: false,
        },
    )?;
    advance_revision(ctx)
}

fn advance_revision(ctx: &Transaction<'_>) -> Result<()> {
    ctx.query(
        "UPDATE action_run_identity SET app_revision=app_revision+1",
        &[],
    )?;
    Ok(())
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) enum Scope {
    Workflow,
    Jobs(BTreeMap<usize, Change>),
}

#[derive(Deserialize, Serialize)]
pub(super) struct Update {
    pub run: Run,
    pub scope: Scope,
}

pub(super) struct Apply;

impl Mutation for Apply {
    const CLASS: &'static str = CLASS;
    type Input = Update;
    type Output = Demand;

    fn execute(ctx: &mut Transaction<'_>, cancel: Update) -> Result<MutationResult<Demand>> {
        let Update { run, scope } = cancel;
        if ctx.document::<Run>(STATE)?.as_ref() != Some(&run) {
            return Err(Error::RequestConflict);
        }
        // A retried cancellation must preserve a committed timeout or receipt.
        if ctx.document::<Terminal>(RESULT)?.is_some() {
            return demand(ctx, run.key);
        }
        if let Scope::Jobs(targets) = scope {
            let mut jobs = ctx.documents_after::<Job>("actions/v1/jobs/", None, 32)?;
            if targets.is_empty() {
                return Err(Error::Invalid("Invalid cancellation target"));
            }
            let mut held = permits(ctx)?;
            let mut retiring = ctx
                .document::<BTreeSet<usize>>(RETIRING)?
                .unwrap_or_default();
            let mut changes = ctx
                .document::<BTreeMap<usize, Change>>(OBSERVED)?
                .unwrap_or_default();
            let mut changed = false;
            for (i, observation) in targets {
                if matches!(
                    observation,
                    Change::Reused { .. } | Change::Skipped | Change::Cancelled
                ) {
                    return Err(Error::RequestConflict);
                }
                let (_, job) = jobs
                    .get_mut(i)
                    .ok_or(Error::Invalid("Invalid job target"))?;
                if let Some(prior) = changes.get(&i) {
                    if prior != &observation {
                        return Err(Error::RequestConflict);
                    }
                    continue;
                }
                // A previous delivery can fail-fast a sibling before this
                // merged batch arrives. Never reopen a cancelled sibling.
                if job.state == "cancelled" {
                    continue;
                }
                if job.state != "queued"
                    || (matches!(observation, Change::Completed(_)) && !held.contains(&i))
                {
                    return Err(Error::RequestConflict);
                }
                if let Change::Replaced(by) = &observation {
                    job.superseded_by = Some(*by);
                }
                changes.insert(i, observation);
                changed = true;
            }
            if !changed {
                return demand(ctx, run.key);
            }
            ctx.put_document(OBSERVED, &changes)?;
            let plan = runtime_plan(ctx, &run)?;
            let Ok(states) = plan.schedule(&changes) else {
                // Deferred input can make an expression invalid only once a
                // dependency settles. Do not retry a deterministic error forever.
                finish(ctx, "invalid_workflow")?;
                ctx.set_alarm(Some(ctx.now_ms()))?;
                return demand(ctx, run.key);
            };
            if states.len() != jobs.len() {
                return Err(Error::Invalid("Missing ActionRun jobs"));
            }
            for (i, ((key, job), state)) in jobs.iter_mut().zip(states).enumerate() {
                if matches!(job.state.as_str(), "queued" | "blocked") && state != job.state {
                    if held.remove(&i) {
                        retiring.insert(i);
                    }
                    job.state = state.into();
                    ctx.put_document(key, job)?;
                }
            }
            let states: Vec<_> = jobs.iter().map(|(_, job)| job.state.as_str()).collect();
            let Some(status) = conclusion(&states) else {
                if !retiring.is_empty() {
                    ctx.put_document(RETIRING, &retiring)?;
                    ctx.set_alarm(Some(ctx.now_ms()))?;
                }
                ctx.put_document(PERMITS, &held)?;
                advance_revision(ctx)?;
                return demand(ctx, run.key);
            };
            finish(ctx, status)?;
        } else {
            finish(ctx, "cancelled")?;
        }
        ctx.set_alarm(Some(ctx.now_ms()))?;
        demand(ctx, run.key)
    }
}

// Key guards split dispatch by input shape. Claim every ActionRun ID before those guards.
super::operation::register! {
    Mutation;
    Start => "action_run.start",
    Apply => "action_run.apply",
    Grant => "action_run.grant",
    Wake => "action_run.wake",
}
super::operation::register! {
    Read;
    RetainedPlan => "action_run.retained_plan",
    Inspect => "action_run.inspect",
    super::action_logs::Page => "action_run.action_logs.page",
    PrepareStep => "action_run.prepare_step",
}

pub(super) fn write(
    ctx: &mut Transaction<'_>,
    key: Key,
    id: u32,
    input: Value,
) -> Result<MutationResult<Value>> {
    let target = serde_json::to_value(key)?;
    match id {
        Start::ID if input["run"]["key"] == target => invoke_mutation::<Start>(ctx, input),
        Apply::ID if input["run"]["key"] == target => invoke_mutation::<Apply>(ctx, input),
        Grant::ID if input["run"]["key"] == target => invoke_mutation::<Grant>(ctx, input),
        Wake::ID if input == target => invoke_mutation::<Wake>(ctx, input),
        _ => Err(Error::Invalid("Invalid ActionRun target")),
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) enum RerunScope {
    All,
    Failed,
    Job(String),
}

pub(crate) struct RetainedPlan;

impl Read for RetainedPlan {
    const RETRY_UNAVAILABLE: bool = true;
    const CLASS: &'static str = CLASS;
    type Input = (Run, RerunScope);
    type Output = Option<(Plan, Replay)>;

    fn execute(ctx: &mut Transaction<'_>, (run, scope): Self::Input) -> Result<Self::Output> {
        // The terminal job result can precede executor retirement and the
        // Repository receipt. Neither permits a second attempt by itself.
        if ctx.document::<Run>(STATE)?.as_ref() != Some(&run)
            || !ctx.document::<Terminal>(RESULT)?.is_some_and(|t| {
                t.delivered
                    && match &scope {
                        RerunScope::All => true,
                        RerunScope::Failed => t.status == "failure",
                        RerunScope::Job(_) => matches!(t.status.as_str(), "success" | "failure"),
                    }
            })
        {
            return Ok(None);
        }
        let Some(plan) = ctx.document::<Plan>(PLAN)? else {
            return Ok(None);
        };
        let mut replay = Replay::default();
        if !matches!(scope, RerunScope::All) {
            let target = match &scope {
                RerunScope::Job(id) => Some(id.as_str()),
                _ => None,
            };
            let observed = ctx.document(OBSERVED)?.unwrap_or_default();
            let Ok(changes) =
                runtime_plan(ctx, &run)?.reuse_other_jobs(&observed, run.key.attempt, target)
            else {
                return Ok(None);
            };
            replay.changes = changes;
            for mut artifact in super::action_artifacts::visible(ctx)? {
                if let Some(Change::Reused { attempt, .. }) = replay.changes.get(&artifact.job) {
                    artifact.source_attempt = Some(*attempt);
                    replay.artifacts.push(artifact);
                }
            }
        }
        Ok(Some((plan, replay)))
    }
}

pub(crate) struct Inspect;

impl Read for Inspect {
    const RETRY_UNAVAILABLE: bool = true;
    const CLASS: &'static str = CLASS;
    type Input = Run;
    type Output = View;

    fn execute(ctx: &mut Transaction<'_>, run: Run) -> Result<View> {
        if ctx.document::<Run>(STATE)?.as_ref() != Some(&run) {
            return Err(Error::Invalid("ActionRun receipt mismatch"));
        }
        let jobs: Vec<Job> = ctx
            .documents_after::<Job>("actions/v1/jobs/", None, 32)?
            .into_iter()
            .map(|(_, job)| job)
            .collect();
        let status = ctx
            .document::<Terminal>(RESULT)?
            .map_or_else(|| "queued".into(), |t| t.status);
        let reused_jobs = if run.key.attempt > 1 {
            ctx.document(REUSED)?.unwrap_or_default()
        } else {
            BTreeMap::new()
        };
        Ok(View {
            reused_jobs,
            artifacts: super::action_artifacts::visible(ctx)?,
            run,
            jobs,
            status,
            permits: permits(ctx)?,
        })
    }
}

// This read resolves data only. Launch authority and the current lease
// belong to the Repository and must be checked before dispatch.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrepareStep {
    pub run: Run,
    pub job: usize,
    pub step: usize,
    pub observation: crate::actions::plan::Observation,
}

impl Read for PrepareStep {
    const CLASS: &'static str = CLASS;
    type Input = Self;
    type Output = Option<serde_json::Map<String, Value>>;

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<Self::Output> {
        input.instruction(ctx).map(|instruction| instruction.step)
    }
}

// Load a fresh copy for both step and output evaluation. Never write the
// attempt-specific values back into the approved definition or its digest.
fn runtime_plan(ctx: &Transaction<'_>, run: &Run) -> Result<Plan> {
    let mut plan = ctx.document::<Plan>(PLAN)?.ok_or(Error::NotInitialized)?;
    plan.bind(run);
    Ok(plan)
}

impl PrepareStep {
    fn load(&self, ctx: &Transaction<'_>) -> Result<(Plan, BTreeMap<usize, Change>)> {
        if ctx.document::<Run>(STATE)?.as_ref() != Some(&self.run)
            || ctx.now_ms() >= expires_ms(ctx, &self.run)?
            || !permits(ctx)?.contains(&self.job)
            || serde_json::to_vec(&self.observation)?.len() > super::executor::OBSERVATION_BYTES
        {
            return Err(Error::RequestConflict);
        }
        let changes = ctx.document(OBSERVED)?.unwrap_or_default();
        Ok((runtime_plan(ctx, &self.run)?, changes))
    }

    pub(super) fn instruction(self, ctx: &Transaction<'_>) -> Result<Instruction> {
        let (plan, changes) = self.load(ctx)?;
        plan.prepare_step(&changes, self.job, self.step, &self.observation)
            .map_err(Error::Invalid)
    }

    /// Closes the local actions that end with this step, and the job after its
    /// last step.
    pub(super) fn finish(self, ctx: &Transaction<'_>, last: bool) -> Result<Finished> {
        let mut finished = Finished {
            observation: self.observation.clone(),
            ..Default::default()
        };
        if self.observation.calls.is_empty() && !last {
            return Ok(finished);
        }
        let (plan, changes) = self.load(ctx)?;
        let (mut observation, reason) = plan
            .settle(&changes, self.job, self.step, &self.observation)
            .map_err(Error::Invalid)?;
        finished.problem =
            reason.map(|reason| format!("The action could not pass on its outputs: {reason}."));
        if last {
            let outputs = plan.job_outputs(&changes, self.job, &observation);
            // As on GitHub, a broken output fails the job.
            if let Err(reason) = outputs
                && !observation.failed
            {
                let problem = format!("A job output could not be evaluated: {reason}.");
                finished.problem.get_or_insert(problem);
            }
            finished.outcome = Some(Outcome {
                failed: observation.failed || outputs.is_err(),
                outputs: outputs.unwrap_or_default(),
            });
        }
        // The outputs of an action can take the room of the inventory. The next
        // hashFiles call then fails, as when the runner had to leave it out.
        if serde_json::to_vec(&observation)?.len() > super::executor::OBSERVATION_BYTES {
            observation.files = None;
        }
        finished.observation = observation;
        Ok(finished)
    }
}

/// What a step leaves to the next one, or to the job after the last one.
#[derive(Default)]
pub(super) struct Finished {
    pub observation: crate::actions::plan::Observation,
    pub outcome: Option<Outcome>,
    /// Why the workflow's own expressions failed. The log shows it.
    pub problem: Option<String>,
}

pub(super) fn read(ctx: &mut Transaction<'_>, key: Key, id: u32, input: Value) -> Result<Value> {
    let target = serde_json::to_value(key)?;
    match id {
        RetainedPlan::ID if input[0]["key"] == target => invoke_read::<RetainedPlan>(ctx, input),
        Inspect::ID if input["key"] == target => invoke_read::<Inspect>(ctx, input),
        super::action_logs::Page::ID if input["run"]["key"] == target => {
            invoke_read::<super::action_logs::Page>(ctx, input)
        }
        PrepareStep::ID if input["run"]["key"] == target => invoke_read::<PrepareStep>(ctx, input),
        _ => Err(Error::Invalid("Invalid ActionRun read")),
    }
}

/// The time between two alarms that drive the jobs of a run.
pub(super) const TURN_MS: i64 = 3000;

pub(super) enum Work {
    Purge(Key, Vec<super::action_output::Target>),
    Dispatch(Run, BTreeSet<usize>),
    Retire(Run, BTreeSet<usize>),
    Finish(Run, String),
}

// The held jobs that have a sandbox or can start one now. A job that waits has
// claimed nothing, so its time limit has not started either.
fn in_turn(
    ctx: &Transaction<'_>,
    run: &Run,
    held: &BTreeSet<usize>,
    retiring: Option<&BTreeSet<usize>>,
) -> Result<BTreeSet<usize>> {
    // Dispatch ends a run that no approval covers any more, so it needs no turn.
    let host = ctx.executor.filter(|h| !h.revoked(run, ctx.now_ms()));
    let Some(host) = host else {
        return Ok(held.clone());
    };
    let mut jobs = BTreeMap::new();
    for &job in held.iter().chain(retiring.into_iter().flatten()) {
        let opened = ctx.document::<String>(&opening_key(job))?.is_some();
        jobs.insert(job, opened);
    }
    Ok(&host.turns.ask(run.key, &jobs, Instant::now()) & held)
}

// All outcomes retain their retry until the Repository releases the slot.
pub(super) fn due(ctx: &Transaction<'_>) -> Result<Option<Work>> {
    let run = ctx.document::<Run>(STATE)?.ok_or(Error::NotInitialized)?;
    let expires = expires_ms(ctx, &run)?;
    let status = match ctx.document::<Terminal>(RESULT)? {
        Some(result) if result.delivered => {
            let (wake, logs) = super::action_logs::cleanup(ctx, &run)?;
            let artifact = super::action_artifacts::schedule(ctx, wake)?
                .map(super::action_output::Target::Artifact);
            // Let either namespace make progress even if the other fails.
            let targets: Vec<_> = logs.into_iter().chain(artifact).collect();
            return Ok((!targets.is_empty()).then_some(Work::Purge(run.key, targets)));
        }
        Some(result) => result.status,
        None if ctx.now_ms() < expires => {
            let retiring: Option<BTreeSet<usize>> = ctx.document(RETIRING)?;
            let held = if run.enrollment.is_some() {
                permits(ctx)?
            } else {
                BTreeSet::new()
            };
            if held.len() > JOB_LIMIT {
                return Err(Error::RequestConflict);
            }
            let ready = in_turn(ctx, &run, &held, retiring.as_ref())?;
            // Alternate retirement with the whole dispatch batch. Persist the
            // turn before I/O so a failed retirement cannot starve renewals.
            let dispatch = if !ready.is_empty() && retiring.is_some() {
                let turn = ctx.document::<usize>(DISPATCH_CURSOR)?.unwrap_or(0) % 2;
                ctx.put_document(DISPATCH_CURSOR, &(1 - turn))?;
                turn == 0
            } else {
                !ready.is_empty()
            };
            if dispatch {
                ctx.set_alarm(Some(expires.min(ctx.now_ms() + TURN_MS)))?;
                return Ok(Some(Work::Dispatch(run, ready)));
            }
            if let Some(jobs) = retiring {
                let retry = if ready.is_empty() { 30_000 } else { TURN_MS };
                ctx.set_alarm(Some(expires.min(ctx.now_ms() + retry)))?;
                return Ok(Some(Work::Retire(run, jobs)));
            }
            let wait = if held.is_empty() {
                expires
            } else {
                expires.min(ctx.now_ms() + super::turns::WAIT_MS)
            };
            ctx.set_alarm(Some(wait))?;
            return Ok(None);
        }
        None => {
            finish(ctx, "timed_out")?;
            "timed_out".into()
        }
    };
    ctx.set_alarm(Some(ctx.now_ms() + 30_000))?;
    Ok(Some(Work::Finish(run, status)))
}

/// End a run that no host can start or finish any more.
pub(super) fn revoke(ctx: &Transaction<'_>) -> Result<()> {
    if ctx.document::<Terminal>(RESULT)?.is_none() {
        finish(ctx, "cancelled")?;
        ctx.set_alarm(Some(ctx.now_ms()))?;
    }
    Ok(())
}

pub(super) fn retired(ctx: &Transaction<'_>, jobs: &BTreeSet<usize>, run: &Run) -> Result<()> {
    // A cancellation can add another target or finish the run during the RPC.
    if ctx.document::<Terminal>(RESULT)?.is_none()
        && ctx.document::<BTreeSet<usize>>(RETIRING)?.as_ref() == Some(jobs)
    {
        ctx.delete_document(RETIRING)?;
        let wake = if run.enrollment.is_some() {
            ctx.now_ms()
        } else {
            run.queue_deadline_ms
        };
        ctx.set_alarm(Some(wake))?;
    }
    Ok(())
}

pub(super) fn delivered(ctx: &Transaction<'_>) -> Result<()> {
    let mut result = ctx
        .document::<Terminal>(RESULT)?
        .ok_or(Error::NotInitialized)?;
    super::action_artifacts::release_caches(ctx)?;
    result.delivered = true;
    ctx.delete_document(RETIRING)?;
    ctx.put_document(RESULT, &result)?;
    super::action_logs::schedule(ctx)
}
