//! Repository capacity remains charged across the executor's start and cleanup gates.
use super::*;
use cellar::sdk::containers::{SandboxAllocation, SandboxAllocationState, SandboxFailureKind};

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Assignment {
    pub run: Run,
    pub job: usize,
    pub executor: String,
    pub manifest: String,
}

impl Assignment {
    pub(in crate::cells) fn name(&self) -> Result<String> {
        Ok(blake3::hash(&serde_json::to_vec(self)?).to_string())
    }
}

// Only the trusted driver can report an open refusal or an observation from
// the parent catalog. A command refusal on a ready child is not an open refusal.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Evidence {
    Open,
    NotStarted,
    OpenRefused(SandboxFailureKind),
    Catalog(SandboxAllocation),
}

impl Evidence {
    fn released(&self) -> bool {
        matches!(self, Self::NotStarted | Self::OpenRefused(_))
            || matches!(self, Self::Catalog(child) if child.state == SandboxAllocationState::Deleted)
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ExecutorPermit {
    pub assignment: Assignment,
    pub evidence: Evidence,
}

// A fresh transport request for an existing intent must observe the named
// child. Only Cellar's own fresh reservation permits creation.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Receipt {
    Reserve(String),
    Reconcile(String),
    Recorded,
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn receipt_key(key: Key, job: usize) -> String {
    // Preserve the original open intent for any first attempt still retiring.
    let id = key.run;
    if key.attempt == 1 {
        format!("actions/v1/executors/{id}/{job}")
    } else {
        format!("actions/v1/executors/{id}/attempts/{}/{job}", key.attempt)
    }
}

pub(in crate::cells) struct Active;

impl Read for Active {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6107;
    type Input = Run;
    type Output = Vec<ExecutorPermit>;

    fn execute(ctx: &mut Transaction<'_>, run: Run) -> Result<Self::Output> {
        let id = run.key.run;
        let entry = Lookup::execute(ctx, id)?
            .filter(|e| e.run == run)
            .ok_or(Error::RequestConflict)?;
        entry
            .executing
            .into_iter()
            .map(|job| {
                ctx.document::<ExecutorPermit>(&receipt_key(run.key, job))?
                    .filter(|p| {
                        p.assignment.run == run && p.assignment.job == job && !p.evidence.released()
                    })
                    .ok_or(Error::Invalid("Missing active executor permit"))
            })
            .collect()
    }
}

// Unlike the cleanup read, this gate requires a current owner, an
// acknowledged grant, and the enrolled host identity on every launch.
pub(in crate::cells) struct Authority;

impl Read for Authority {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6110;
    type Input = Assignment;
    type Output = Option<(Evidence, reports::Lease)>;

    fn execute(ctx: &mut Transaction<'_>, assignment: Assignment) -> Result<Self::Output> {
        let id = assignment.run.key.run;
        let job = assignment.job;
        let row = Lookup::execute(ctx, id)?.ok_or(Error::RequestConflict)?;
        let executor = ctx.executor.ok_or(Error::AccessDenied)?;
        if row.run != assignment.run
            || row.pending
            || row.grant_at.is_some()
            || !row.permitted.contains(&job)
            || !queue::authorized(ctx, &row.run)?
            || !executor.authorizes(&row.run, ctx.now_ms())
            || assignment.executor != executor.executor()
            || !state(ctx)?.is_some_and(|state| state.eligible(&row, ctx.now_ms()))
        {
            return Err(Error::RequestConflict);
        }
        let Some(saved) = ctx.document::<ExecutorPermit>(&receipt_key(assignment.run.key, job))?
        else {
            return Ok(None);
        };
        let lease = row
            .leases
            .get(&job)
            .filter(|l| l.live(ctx.now_ms()))
            .ok_or(Error::RequestConflict)?;
        if saved.assignment != assignment
            || !row.executing.contains(&job)
            || saved.evidence.released()
        {
            return Err(Error::RequestConflict);
        }
        Ok(Some((
            saved.evidence,
            reports::Lease {
                until: lease.until.min(executor.expires_ms()),
                deadline: lease.deadline.min(executor.expires_ms()),
                ..*lease
            },
        )))
    }
}

impl Mutation for ExecutorPermit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6105;
    type Input = Self;
    type Output = Receipt;

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<Receipt>> {
        let assignment = &input.assignment;
        let run = &assignment.run;
        let job = assignment.job;
        let mut row = Lookup::execute(ctx, run.key.run)?
            .filter(|entry| entry.run == *run)
            .ok_or(Error::RequestConflict)?;
        let name = assignment.name()?;
        let receipt = receipt_key(run.key, job);
        let prior = ctx.document::<Self>(&receipt)?;
        if let Some(saved) = prior.as_ref() {
            if saved.assignment != *assignment {
                return Err(Error::RequestConflict);
            }
            if saved.evidence == input.evidence {
                return Ok(MutationResult::Success(
                    if saved.evidence == Evidence::Open {
                        Receipt::Reconcile(name)
                    } else {
                        Receipt::Recorded
                    },
                ));
            }
            if saved.evidence.released() || !row.executing.contains(&job) {
                return Err(Error::RequestConflict);
            }
        }
        match (prior.map(|p| p.evidence), &input.evidence) {
            (None, Evidence::Open) => {
                if run.enrollment.is_some()
                    && ctx.executor.is_none_or(|e| {
                        !e.authorizes(run, ctx.now_ms()) || e.executor() != assignment.executor
                    })
                {
                    return Err(Error::RequestConflict);
                }
                let ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
                if !queue::authorized(ctx, run)?
                    || row.pending
                    || row.grant_at.is_some()
                    || !ledger.eligible(&row, ctx.now_ms())
                    || !row.permitted.contains(&job)
                    || !hex(&assignment.executor, 64)
                    || !hex(&assignment.manifest, 64)
                    || !row.executing.insert(job)
                {
                    return Err(Error::RequestConflict);
                }
                let expiry = ctx
                    .executor
                    .map_or(run.deadline_ms, |host| host.expires_ms());
                row.renew(ctx, job, 0, expiry)?;
                row.timings.insert(
                    job,
                    super::JobTiming {
                        started_ms: ctx.now_ms(),
                        finished_ms: None,
                    },
                );
                if let Some(number) = row.check {
                    native::publish(ctx, run, number, native::Phase::Running)?;
                }
                schedule(ctx)?;
            }
            (Some(Evidence::Open), Evidence::OpenRefused(SandboxFailureKind::Refused)) => {}
            (Some(Evidence::Open), Evidence::NotStarted)
                if run.enrollment.is_some()
                    && (row.stop.is_some()
                        || !row.permitted.contains(&job)
                        || !row.leases.contains_key(&job)) => {}
            // An assignment name is unique to one attempt. A later
            // generation would bind a replacement after an ambiguous open.
            (Some(Evidence::Open), Evidence::Catalog(child))
                if child.name == name
                    && child.generation == 1
                    && child.binding == crate::cells::sandbox::BINDING
                    && child.revision > 0
                    && hex(&child.parent_incarnation, 32)
                    && hex(&child.parameters_digest, 64)
                    && child
                        .execution_name
                        .strip_prefix("sandbox-")
                        .is_some_and(|digest| hex(digest, 64))
                    && child.execution_scope.contains(':')
                    && child.state != SandboxAllocationState::Deleted => {}
            (Some(Evidence::Catalog(original)), Evidence::Catalog(child)) => {
                // An open can persist its reservation before the provider
                // acknowledges readiness. Never accept a different generation.
                let ready = original.state == SandboxAllocationState::Reserved
                    && child.state == SandboxAllocationState::Ready
                    && row
                        .leases
                        .get(&job)
                        .is_some_and(|lease| lease.live(ctx.now_ms()))
                    && row.stop.is_none();
                if (!ready && child.state != SandboxAllocationState::Deleted)
                    || !crate::cells::executor::same_child(original, child)
                {
                    return Err(Error::RequestConflict);
                }
            }
            _ => return Err(Error::RequestConflict),
        }
        let released = input.evidence.released() && row.executing.remove(&job);
        if released && let Some(timing) = row.timings.get_mut(&job) {
            timing.finished_ms = Some(ctx.now_ms());
        }
        if released && row.leases.contains_key(&job) {
            // An open refusal or lost result cannot leave a granted job
            // permanently waiting for an executor that no longer exists.
            row.observe(ctx, job, Change::Expired)?;
            schedule(ctx)?;
        }
        ctx.put_document(&receipt, &input)?;
        // The queue and executor can release in either order. The last one
        // frees the job's slot and hands its concurrency group over.
        if released && !row.permitted.contains(&job) {
            let mut ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
            ledger.release(&row.run, 1)?;
            ledger.settle(ctx, row)?;
            schedule(ctx)?;
        } else {
            ctx.put_document(&index(run.key.run), &row)?;
        }
        super::super::advance_revision(ctx)?;
        Ok(MutationResult::Success(
            if input.evidence == Evidence::Open {
                Receipt::Reserve(name)
            } else {
                Receipt::Recorded
            },
        ))
    }
}
