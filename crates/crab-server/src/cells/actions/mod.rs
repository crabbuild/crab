//! Each run attempt owns its immutable inputs, job queue and terminal delivery.
use super::{
    Error, Result,
    application::{Mutation, MutationResult, Read, SqlValue, Transaction, invoke_read},
};
use crate::actions::plan::{Job, Plan};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub(in crate::cells) const CLASS: &str = "ActionRun";
pub(in crate::cells) const NAMESPACE: &str = "ACTION_RUNS";
const STATE: &str = "actions/v1/run";
const RESULT: &str = "actions/v1/result";
const PLAN: &str = "actions/v1/plan";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Key {
    pub repository: Uuid,
    pub run: Uuid,
    pub attempt: u32,
}
impl Key {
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
    pub path: String,
    pub reference: String,
    pub commit: String,
    pub owner_epoch: u32,
    pub plan_digest: String,
    pub queued_ms: i64,
    pub queue_deadline_ms: i64,
    pub deadline_ms: i64,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Capture {
    pub run: Run,
    pub plan: Plan,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct View {
    pub run: Run,
    pub status: String,
    pub jobs: Vec<Job>,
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
        ctx.install_schema(include_str!("schema.sql"))?;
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

pub(super) struct Start;
impl Mutation for Start {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 1;
    type Input = Capture;
    type Output = Key;
    fn execute(ctx: &mut Transaction<'_>, capture: Capture) -> Result<MutationResult<Key>> {
        let Capture { run, plan } = capture;
        if plan.digest()? != run.plan_digest || plan.jobs.is_empty() || plan.jobs.len() > 32 {
            return Err(Error::Invalid("Invalid ActionRun plan"));
        }
        if let Some(prior) = ctx.document::<Run>(STATE)? {
            if prior != run {
                return Err(Error::RequestConflict);
            }
            return Ok(MutationResult::Success(prior.key));
        }
        ctx.put_document(STATE, &run)?;
        ctx.put_document(PLAN, &plan)?;
        for (i, job) in plan.jobs.iter().enumerate() {
            ctx.put_document(&format!("actions/v1/jobs/{i:02}"), job)?;
        }
        ctx.set_alarm(Some(run.queue_deadline_ms))?;
        Ok(MutationResult::Success(run.key))
    }
}

pub(super) fn write(
    ctx: &mut Transaction<'_>,
    key: Key,
    id: u32,
    input: Value,
) -> Result<MutationResult<Value>> {
    let capture: Capture = serde_json::from_value(input)?;
    if id != Start::ID || capture.run.key != key {
        return Err(Error::Invalid("Invalid ActionRun target"));
    }
    match Start::execute(ctx, capture)? {
        MutationResult::Success(key) => Ok(MutationResult::Success(serde_json::to_value(key)?)),
        MutationResult::Rejected(_) => Err(Error::RequestConflict),
    }
}

pub(crate) struct Inspect;
impl Read for Inspect {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 1;
    type Input = Run;
    type Output = View;
    fn execute(ctx: &mut Transaction<'_>, run: Run) -> Result<View> {
        if ctx.document::<Run>(STATE)?.as_ref() != Some(&run) {
            return Err(Error::Invalid("ActionRun receipt mismatch"));
        }
        let jobs = ctx
            .documents_after::<Job>("actions/v1/jobs/", None, 32)?
            .into_iter()
            .map(|(_, job)| job)
            .collect();
        let status = if ctx.document::<bool>(RESULT)?.is_some() {
            "timed_out"
        } else {
            "queued"
        };
        Ok(View {
            run,
            jobs,
            status: status.into(),
        })
    }
}
pub(super) fn read(ctx: &mut Transaction<'_>, key: Key, id: u32, input: Value) -> Result<Value> {
    if id != Inspect::ID || input["key"] != serde_json::to_value(key)? {
        return Err(Error::Invalid("Invalid ActionRun read"));
    }
    invoke_read::<Inspect>(ctx, input)
}

// A queued planning run never acquires execution authority. Its deadline
// still needs a durable result and a retry until the Repository releases it.
pub(super) fn due(ctx: &Transaction<'_>) -> Result<Option<Run>> {
    let run = ctx.document::<Run>(STATE)?.ok_or(Error::NotInitialized)?;
    if ctx.now_ms() < run.queue_deadline_ms {
        ctx.set_alarm(Some(run.queue_deadline_ms))?;
        return Ok(None);
    }
    match ctx.document::<bool>(RESULT)? {
        Some(true) => {
            ctx.set_alarm(None)?;
            return Ok(None);
        }
        None => {
            for (key, mut job) in ctx.documents_after::<Job>("actions/v1/jobs/", None, 32)? {
                if job.state == "skipped" {
                    continue;
                }
                job.state = "timed_out".into();
                ctx.put_document(&key, &job)?;
            }
            ctx.put_document(RESULT, &false)?;
            ctx.query(
                "UPDATE action_run_identity SET app_revision=app_revision+1",
                &[],
            )?;
        }
        Some(false) => {}
    }
    ctx.set_alarm(Some(ctx.now_ms() + 30_000))?;
    Ok(Some(run))
}
pub(super) fn delivered(ctx: &Transaction<'_>) -> Result<()> {
    ctx.put_document(RESULT, &true)?;
    ctx.set_alarm(None)
}
