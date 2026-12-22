//! Repository-owned intent, quota and durable delivery to ActionRun.
pub(crate) mod cache;
pub(crate) mod caches;
pub(crate) mod gate;
pub(crate) mod permits;
pub(crate) mod publication;
pub(crate) mod pull;
pub(crate) mod push;
pub(crate) mod queue;
pub(crate) mod refresh;
pub(crate) mod reports;
pub(crate) mod rerun;
pub(crate) mod retention;
pub(crate) mod skips;
#[cfg(test)]
pub(super) mod tests;

use crate::actions::plan::Change;

use super::checks::native;
use super::collaboration::lifecycle::{
    LifecycleStatus, PrepareLifecycleInput, PrepareLifecycleOutcome,
};
use super::{CLASS, Mutation, MutationResult, Read, SqlValue, Transaction, schedule};
use crate::cells::{
    Error, Result,
    actions::{Capture, Demand, Grant, JOB_LIMIT, Key, Replay, Run, Scope, Update},
    directory::IdentityKey,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use uuid::Uuid;

const RUN_MS: i64 = 21_600_000;
const SOURCE_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;

const STATE: &str = "actions/v1/state";
const WAKE: &str = "actions/v1/wake/";
const QUEUE_MS: i64 = 3_600_000;

#[derive(Serialize, Deserialize)]
struct State {
    format: u8,
    queued: u32,
    occupied: usize,
    enrolled: usize,
    waiters: VecDeque<Key>,
    registry: Option<Registry>,
}

#[derive(Serialize, Deserialize)]
struct Registry {
    epoch: u32,
    generation: u64,
    head: Option<(String, String)>,
    workflows: BTreeMap<String, Uuid>,
}

impl Registry {
    // A late dispatch cannot resurrect a deleted path. A transfer also starts
    // a new identity set even if every filename survived unchanged.
    fn reconcile(
        previous: Option<Self>,
        epoch: u32,
        generation: u64,
        paths: BTreeSet<String>,
    ) -> Option<Self> {
        if paths.len() > crate::actions::MAX_FILES {
            return None;
        }
        let mut workflows = BTreeMap::new();
        if let Some(prior) = previous {
            if epoch < prior.epoch {
                return None;
            }
            if epoch == prior.epoch {
                if generation < prior.generation
                    || (generation == prior.generation
                        && (prior.head.is_some() || !prior.workflows.is_empty())
                        && !prior.workflows.keys().eq(paths.iter()))
                {
                    return None;
                }
                workflows = prior.workflows;
                workflows.retain(|path, _| paths.contains(path));
            }
        }
        for path in paths {
            workflows.entry(path).or_insert_with(Uuid::now_v7);
        }
        Some(Self {
            epoch,
            generation,
            head: None,
            workflows,
        })
    }
}

pub(super) fn initialize(ctx: &Transaction<'_>) -> Result<()> {
    refresh::install(ctx)?;
    ctx.put_document(
        STATE,
        &State {
            format: 1,
            queued: 0,
            occupied: 0,
            enrolled: 0,
            waiters: VecDeque::new(),
            registry: None,
        },
    )
}

fn state(ctx: &Transaction<'_>) -> Result<Option<State>> {
    let state = ctx.document::<State>(STATE)?;
    if state.as_ref().is_some_and(|s| s.format != 1) {
        return Err(Error::SchemaUnavailable);
    }
    Ok(state)
}

pub(crate) struct GetState;

impl Read for GetState {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6100;
    type Input = ();
    type Output = LifecycleStatus;

    fn execute(ctx: &mut Transaction<'_>, _: ()) -> Result<LifecycleStatus> {
        Ok(if state(ctx)?.is_some() && refresh::installed(ctx)? {
            LifecycleStatus::Ready
        } else {
            LifecycleStatus::Outdated
        })
    }
}

pub(crate) struct Prepare;

impl Mutation for Prepare {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6100;
    type Input = PrepareLifecycleInput;
    type Output = PrepareLifecycleOutcome;

    fn execute(
        ctx: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let existing = state(ctx)?.is_some();
        if !existing || !refresh::installed(ctx)? {
            if input.version != 0 {
                return Ok(MutationResult::Rejected(PrepareLifecycleOutcome::Conflict(
                    LifecycleStatus::Outdated,
                )));
            }
            if existing {
                refresh::install(ctx)?;
            } else {
                initialize(ctx)?;
            }
        }
        Ok(MutationResult::Success(PrepareLifecycleOutcome::Applied(
            LifecycleStatus::Ready,
        )))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Binding {
    pub repository: Uuid,
    pub owner_epoch: u32,
    pub actor: IdentityKey,
    pub submission: Uuid,
    pub fingerprint: String,
}

impl Binding {
    fn validate(&self, ctx: &Transaction<'_>) -> Result<()> {
        self.actor.validate()?;
        if self.submission.is_nil()
            || self.repository.is_nil()
            || self.fingerprint.len() != 64
            || ctx
                .query(
                    "SELECT repository_uuid FROM repository_identity WHERE singleton=1",
                    &[],
                )?
                .rows
                != [vec![SqlValue::Blob(self.repository.as_bytes().to_vec())]]
        {
            return Err(Error::Invalid("Invalid Actions submission"));
        }
        Ok(())
    }

    fn pending(&self) -> String {
        format!("actions/v1/captures/{}", self.submission)
    }
}

fn submission_key(id: Uuid) -> String {
    format!("actions/v1/submissions/{id}")
}

#[derive(Deserialize, Serialize)]
struct Saved {
    binding: Binding,
    run: Run,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct JobTiming {
    started_ms: i64,
    finished_ms: Option<i64>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Entry {
    pub actor: Option<IdentityKey>,
    pub run: Run,
    pub revision: Option<crate::actions::RevisionInfo>,
    #[serde(default)]
    pub timings: BTreeMap<usize, JobTiming>,
    pub pending: bool,
    pub finished_ms: Option<i64>,
    check: Option<u64>,
    status: String,
    pub source: retention::Source,
    source_wake: Option<i64>,
    groups: BTreeMap<String, Option<usize>>,
    unclaimed: BTreeMap<usize, String>,
    waiting: BTreeSet<usize>,
    pub permitted: BTreeSet<usize>,
    pub executing: BTreeSet<usize>,
    leases: BTreeMap<usize, reports::Lease>,
    timeouts: Vec<u64>,
    pub(in crate::cells) grant_at: Option<i64>,
    update: Option<Scope>,
    stop: Option<Stop>,
}

// Keep the first workflow-wide cause after its delivery is acknowledged.
// A later group claim must not relabel a writer's cancellation.
#[derive(Deserialize, Serialize)]
enum Stop {
    Writer,
    Replacement(Uuid),
}

impl Entry {
    pub(crate) fn finished(&self) -> bool {
        self.status != "queued"
    }

    pub(crate) fn phase(&self) -> &str {
        if self.finished() {
            &self.status
        } else if self.cancelling() {
            "cancelling"
        } else if self.pending {
            "pending"
        } else if !self.executing.is_empty() {
            "executing"
        } else {
            "queued"
        }
    }

    pub(crate) fn cancelling(&self) -> bool {
        self.stop.is_some() && !self.finished()
    }

    pub(crate) fn superseded_by(&self) -> Option<Uuid> {
        match self.stop {
            Some(Stop::Replacement(id)) => Some(id),
            _ => None,
        }
    }

    fn clear_grant(&mut self, ctx: &Transaction<'_>) -> Result<()> {
        if let Some(at) = self.grant_at.take() {
            ctx.delete_document(&wake(self.run.key.run, at))?;
        }
        Ok(())
    }

    // One wake per attempt. A larger grant replaces the old delivery, and
    // update takes priority even if a grant RPC is awaiting a reply.
    fn arm_grant(&mut self, ctx: &Transaction<'_>, at: i64) -> Result<()> {
        self.clear_grant(ctx)?;
        let id = self.run.key.run;
        self.grant_at = Some(at);
        ctx.put_document(&wake(id, at), &(at, id))
    }

    fn arm_update(&mut self, ctx: &Transaction<'_>) -> Result<()> {
        // The start wake must create ActionRun before update. Replacements
        // during delivery share its retry and are merged on acknowledgement.
        if !self.pending && self.update.is_none() {
            self.clear_grant(ctx)?;
            let now = ctx.now_ms();
            let id = self.run.key.run;
            ctx.put_document(&wake(id, now), &(now, id))?;
        }
        Ok(())
    }

    fn stop(&mut self, ctx: &Transaction<'_>, cause: Stop) -> Result<()> {
        self.arm_update(ctx)?;
        self.stop = Some(cause);
        self.update = Some(Scope::Workflow);
        Ok(())
    }

    fn claim(&mut self, ctx: &mut Transaction<'_>, group: &str, job: Option<usize>) -> Result<()> {
        let id = self.run.key.run;
        let digest = blake3::hash(group.as_bytes());
        let slot = format!("actions/v1/groups/{}/{digest}", self.run.owner_epoch);
        if let Some(previous) = self.groups.insert(slot.clone(), job) {
            // Matrix expansion order determines the last pending leg in this run.
            self.displace(ctx, previous, id)?;
        } else if let Some(old) = ctx.document::<Uuid>(&slot)? {
            let mut prior =
                Lookup::execute(ctx, old)?.ok_or(Error::Invalid("Missing group owner"))?;
            let previous = prior
                .groups
                .remove(&slot)
                .ok_or(Error::Invalid("Invalid group owner"))?;
            prior.displace(ctx, previous, id)?;
            ctx.put_document(&index(old), &prior)?;
        }
        ctx.put_document(&slot, &id)
    }

    fn displace(&mut self, ctx: &Transaction<'_>, job: Option<usize>, by: Uuid) -> Result<()> {
        if self.finished() {
            return Err(Error::Invalid("Terminal group owner"));
        }
        if self.stop.is_some() {
            return Ok(());
        }
        if let Some(index) = job {
            self.observe(ctx, index, Change::Replaced(by))?;
        } else {
            self.stop(ctx, Stop::Replacement(by))?;
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Decision {
    Reserved(String),
    Accepted(Box<Run>),
    Conflict,
    Full,
    Unprepared,
}

// A lookup can confirm a committed receipt without the input body. Never
// use it for replay, which also requires the exact request fingerprint.
#[derive(Deserialize, Serialize)]
pub(crate) struct Receipt {
    pub repository: Uuid,
    pub owner_epoch: u32,
    pub actor: IdentityKey,
    pub submission: Uuid,
}

impl Read for Receipt {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6118;
    type Input = Self;
    type Output = Option<Key>;

    fn execute(ctx: &mut Transaction<'_>, request: Self) -> Result<Self::Output> {
        request.actor.validate()?;
        let saved = ctx.document::<Saved>(&submission_key(request.submission))?;
        Ok(saved
            .filter(|saved| {
                let binding = &saved.binding;
                binding.actor == request.actor
                    && binding.repository == request.repository
                    && binding.owner_epoch == request.owner_epoch
                    && binding.submission == request.submission
                    && saved.run.key.repository == request.repository
                    && saved.run.owner_epoch == request.owner_epoch
            })
            .map(|saved| saved.run.key))
    }
}

pub(crate) struct Submission;

impl Read for Submission {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6101;
    type Input = Binding;
    type Output = Option<Decision>;

    fn execute(ctx: &mut Transaction<'_>, binding: Binding) -> Result<Self::Output> {
        binding.validate(ctx)?;
        if state(ctx)?.is_none() {
            return Ok(Some(Decision::Unprepared));
        }
        // Manual IDs are caller supplied. The same ID would name the private
        // refs of a push that has left Git publication but has no run yet.
        if ctx
            .document::<push::Pending>(&push::key(binding.submission))?
            .is_some()
            || ctx
                .document::<pull::Pending>(&pull::key(binding.submission))?
                .is_some()
        {
            return Ok(Some(Decision::Conflict));
        }
        if let Some(pending) = ctx.document::<Reservation>(&binding.pending())? {
            return Ok(Some(if pending.intent.binding == binding {
                Decision::Reserved(pending.intent.commit)
            } else {
                Decision::Conflict
            }));
        }
        Ok(ctx
            .document::<Saved>(&submission_key(binding.submission))?
            .map(|saved| {
                if saved.binding == binding {
                    Decision::Accepted(Box::new(saved.run))
                } else {
                    Decision::Conflict
                }
            }))
    }
}

const RUNS: &str = "actions/v1/runs/";

fn automatic_receipt(event: Uuid) -> String {
    format!("actions/v1/push-receipts/{event}")
}

fn index(id: Uuid) -> String {
    format!("{RUNS}{id}")
}

fn outbox(id: Uuid) -> String {
    format!("actions/v1/starts/{id}")
}

fn wake(id: Uuid, at: i64) -> String {
    format!("{WAKE}{at:016x}/{id}")
}

pub(crate) struct Lookup;

impl Read for Lookup {
    const RETRY_UNAVAILABLE: bool = true;
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6102;
    type Input = Uuid;
    type Output = Option<Entry>;

    fn execute(ctx: &mut Transaction<'_>, id: Uuid) -> Result<Self::Output> {
        ctx.document(&index(id))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct History {
    pub repository: Uuid,
    pub epoch: u32,
    pub before: Option<Uuid>,
    pub limit: usize,
    pub workflow: Option<String>,
    pub event: Option<String>,
    pub status: Option<String>,
    pub branch: Option<String>,
    pub q: Option<String>,
}

impl Read for History {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6111;
    type Input = Self;
    // Keep authentication keys separate from the HTTP payload.
    type Output = (serde_json::Value, Vec<Option<IdentityKey>>);

    fn execute(ctx: &mut Transaction<'_>, request: Self) -> Result<Self::Output> {
        if !(1..=20).contains(&request.limit) {
            return Err(Error::Invalid("Invalid Actions history page size"));
        }
        // The existing UUIDv7 index is admission ordered. One reverse page
        // includes the terminal receipts without waking individual ActionRuns.
        let before = request.before.map(index);
        let entries = ctx.documents::<Entry>(RUNS, before.as_deref(), request.limit + 1)?;
        let mut runs = Vec::new();
        let mut actors = Vec::new();
        let mut next = None;
        let mut last = None;
        let search = request
            .q
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        // Bound each request to one index page even for sparse filters.
        // Advance past nonmatches so an empty page still reaches older runs.
        for (offset, (key, entry)) in entries.into_iter().enumerate() {
            let run = &entry.run;
            if key != index(run.key.run) || run.key.repository != request.repository {
                return Err(Error::RequestConflict);
            }
            if run.owner_epoch != request.epoch {
                continue;
            }
            if offset == request.limit {
                next = last;
                break;
            }
            last = Some(run.key.run);
            if request
                .workflow
                .as_ref()
                .is_some_and(|path| *path != run.path)
                || request
                    .event
                    .as_ref()
                    .is_some_and(|event| event != run.trigger())
                || request
                    .status
                    .as_ref()
                    .is_some_and(|status| status != entry.phase())
                || request.branch.as_ref().is_some_and(|branch| {
                    branch != &run.reference
                        && run.reference.strip_prefix("refs/heads/") != Some(branch.as_str())
                })
                || (!search.is_empty()
                    && !run.path.to_ascii_lowercase().contains(&search)
                    && !run.commit.starts_with(&search)
                    && !entry
                        .revision
                        .as_ref()
                        .is_some_and(|r| r.title.to_ascii_lowercase().contains(&search)))
            {
                continue;
            }
            actors.push(entry.actor.clone());
            runs.push(serde_json::json!({
                "id":run.key.run, "attempt":run.key.attempt, "path":run.path,
                "trigger":run.trigger(), "revision":entry.revision,
                "commit":run.commit, "reference":run.reference, "queued_ms":run.queued_ms,
                "finished_ms":entry.finished_ms, "status":entry.phase(), "execution_enabled":run.enrollment.is_some()
            }));
        }
        Ok((serde_json::json!({"runs":runs,"next":next}), actors))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Intent {
    #[cfg(test)]
    pub short_queue: bool,
    #[cfg(test)]
    pub short_source: bool,
    pub binding: Binding,
    pub generation: u64,
    pub head: (String, String),
    pub paths: BTreeSet<String>,
    pub reference: String,
    pub path: String,
    pub commit: String,
    pub plan: crate::actions::plan::Plan,
    pub revision: Option<crate::actions::RevisionInfo>,
}

#[derive(Deserialize, Serialize)]
struct Reservation {
    intent: Intent,
    workflow: Uuid,
}

pub(crate) struct Reserve;

impl Mutation for Reserve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6104;
    type Input = Intent;
    type Output = Decision;

    fn execute(ctx: &mut Transaction<'_>, intent: Intent) -> Result<MutationResult<Decision>> {
        let binding = &intent.binding;
        if let Some(decision) = Submission::execute(ctx, binding.clone())? {
            return Ok(MutationResult::Success(decision));
        }
        let mut ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
        if !intent.plan.matches_catalog() {
            return Err(Error::Invalid("Actions planning catalog mismatch"));
        }
        if ledger.queued >= 100 {
            return Ok(MutationResult::Rejected(Decision::Full));
        }
        ledger.registry = Registry::reconcile(
            ledger.registry,
            binding.owner_epoch,
            intent.generation,
            intent.paths.clone(),
        );
        if let Some(registry) = ledger.registry.as_mut() {
            registry.head = Some(intent.head.clone());
        }
        let Some(&workflow) = ledger
            .registry
            .as_ref()
            .and_then(|r| r.workflows.get(&intent.path))
        else {
            return Ok(MutationResult::Rejected(Decision::Conflict));
        };
        // Unknown publication consumes quota, but cannot displace a group or
        // arm a start. Only the exact Git receipt can promote this intent.
        ledger.queued += 1;
        ctx.put_document(STATE, &ledger)?;
        let commit = intent.commit.clone();
        ctx.put_document(&binding.pending(), &Reservation { intent, workflow })?;
        super::advance_revision(ctx)?;
        Ok(MutationResult::Success(Decision::Reserved(commit)))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Admit {
    pub binding: Binding,
    pub commit: String,
    pub transaction: String,
}

impl Mutation for Admit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6101;
    type Input = Self;
    type Output = Decision;

    fn execute(ctx: &mut Transaction<'_>, proof: Self) -> Result<MutationResult<Decision>> {
        let Self {
            binding,
            commit,
            transaction,
        } = proof;
        binding.validate(ctx)?;
        let key = binding.pending();
        let Some(Reservation { intent, workflow }) = ctx.document::<Reservation>(&key)? else {
            return match Submission::execute(ctx, binding)? {
                Some(Decision::Accepted(run))
                    if run.commit == commit && run.source_transaction == transaction =>
                {
                    Ok(MutationResult::Success(Decision::Accepted(run)))
                }
                _ => Ok(MutationResult::Rejected(Decision::Conflict)),
            };
        };
        if intent.binding != binding
            || intent.commit != commit
            || blake3::Hash::from_hex(&transaction).is_err()
        {
            return Ok(MutationResult::Rejected(Decision::Conflict));
        }
        let trigger = Trigger::Manual {
            #[cfg(test)]
            short_queue: intent.short_queue,
            #[cfg(test)]
            short_source: intent.short_source,
        };
        let Intent {
            revision,
            reference,
            path,
            plan,
            ..
        } = intent;
        ctx.delete_document(&key)?;
        Self {
            binding,
            commit,
            transaction,
        }
        .enqueue(
            ctx,
            workflow,
            reference,
            path,
            crate::actions::Planned { plan, revision },
            trigger,
        )
    }
}

enum Trigger {
    Push(push::Origin),
    Pull(pull::Origin),
    Manual {
        #[cfg(test)]
        short_queue: bool,
        #[cfg(test)]
        short_source: bool,
    },
}

impl Admit {
    fn enqueue(
        self,
        ctx: &mut Transaction<'_>,
        workflow: Uuid,
        reference: String,
        path: String,
        planned: crate::actions::Planned,
        trigger: Trigger,
    ) -> Result<MutationResult<Decision>> {
        let crate::actions::Planned { plan, revision } = planned;
        let Self {
            binding,
            commit,
            transaction,
        } = self;
        let now = ctx.now_ms();
        let id = Uuid::now_v7();
        let retention_ms = SOURCE_RETENTION_MS;
        // Only expiry tests and automatic event fixtures shorten retention.
        #[cfg(test)]
        let retention_ms = if matches!(
            &trigger,
            Trigger::Manual {
                short_source: false,
                ..
            }
        ) {
            retention_ms
        } else {
            1000
        };
        let (push, pull, queue_ms) = match trigger {
            // Only the restart test waits for queue expiry. Shortening other
            // runs can retire them during slow Git operations in HTTP tests.
            #[cfg(test)]
            Trigger::Manual {
                short_queue: true, ..
            } => (None, None, 45_000),
            Trigger::Manual { .. } => (None, None, QUEUE_MS),
            Trigger::Push(push) => (Some(push), None, QUEUE_MS),
            Trigger::Pull(pull) => (None, Some(pull), QUEUE_MS),
        };
        let mut run = Run {
            enrollment: None,
            key: Key {
                repository: binding.repository,
                run: id,
                attempt: 1,
            },
            workflow,
            event: binding.submission,
            source_transaction: transaction,
            push,
            pull,
            reference,
            path,
            commit,
            owner_epoch: binding.owner_epoch,
            plan_digest: plan.digest()?,
            queued_ms: now,
            source_expires_ms: now + retention_ms,
            queue_deadline_ms: now + queue_ms,
            deadline_ms: now + RUN_MS,
        };
        if let Some(host) = ctx.executor
            && let Some(enrollment) = host.approve(&run, now)
            && plan.supports_executor()
        {
            run.enrollment = Some(enrollment.to_owned());
            run.queue_deadline_ms = run.queue_deadline_ms.min(host.expires_ms());
        }
        if run.automatic() && run.enrollment.is_none() {
            return Ok(MutationResult::Rejected(Decision::Conflict));
        }
        Self::queue(ctx, binding, run, plan, revision, Replay::default())
    }

    fn queue(
        ctx: &mut Transaction<'_>,
        binding: Binding,
        mut run: Run,
        plan: crate::actions::plan::Plan,
        revision: Option<crate::actions::RevisionInfo>,
        replay: Replay,
    ) -> Result<MutationResult<Decision>> {
        let states = replay.states(&plan)?;
        let id = run.key.run;
        let now = run.queued_ms;
        let mut check = None;
        if run.automatic() {
            check = native::reserve(ctx, &run)?;
            if check.is_none() {
                run.enrollment = None;
            }
        }
        let mut entry = Entry {
            actor: Some(binding.actor.clone()),
            revision,
            timings: BTreeMap::new(),
            run: run.clone(),
            check,
            pending: true,
            finished_ms: None,
            status: "queued".into(),
            source: retention::Source::Retained,
            source_wake: None,
            groups: BTreeMap::new(),
            unclaimed: BTreeMap::new(),
            waiting: BTreeSet::new(),
            permitted: BTreeSet::new(),
            executing: BTreeSet::new(),
            leases: BTreeMap::new(),
            timeouts: plan.jobs.iter().map(|j| j.timeout_minutes).collect(),
            grant_at: None,
            stop: None,
            update: None,
        };
        // An event names its first attempt. A writer submits every other one.
        let receipt = if run.automatic() && run.key.attempt == 1 {
            automatic_receipt(binding.submission)
        } else {
            submission_key(binding.submission)
        };
        ctx.put_document(
            &receipt,
            &Saved {
                binding,
                run: run.clone(),
            },
        )?;
        if run.automatic() && check.is_none() {
            // Preserve a visible admission failure without displacing another
            // group owner, delivering work or leaving the event charged.
            let mut ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
            ledger.queued = ledger.queued.checked_sub(1).ok_or(Error::RequestConflict)?;
            entry.pending = false;
            entry.status = "check_limit".into();
            entry.finished_ms = Some(now);
            entry.schedule_source(ctx, Some(run.source_expires_ms))?;
            ctx.put_document(STATE, &ledger)?;
            ctx.put_document(&index(id), &entry)?;
            super::advance_revision(ctx)?;
            schedule(ctx)?;
            return Ok(MutationResult::Success(Decision::Accepted(Box::new(run))));
        }
        // A terminal capture has no pending work to replace a group owner.
        if let Some(policy) = &plan.concurrency
            && !plan.all_skipped()
        {
            entry.claim(ctx, &policy.group, None)?;
        }
        // Only ready legs can displace pending work. A skipped job or a leg
        // still waiting for dependencies or max-parallel owns no queue slot.
        for (&i, policy) in &plan.job_groups {
            let state = states.get(i).ok_or(Error::Invalid("Invalid grouped job"))?;
            if state == "queued" {
                entry.claim(ctx, &policy.group, Some(i))?;
            } else if state == "blocked" {
                entry.unclaimed.insert(i, policy.group.clone());
            }
        }
        ctx.put_document(&index(id), &entry)?;
        ctx.put_document(
            &outbox(id),
            &Capture {
                run: run.clone(),
                plan,
                replay,
            },
        )?;
        ctx.put_document(&wake(id, now), &(now, id))?;
        super::advance_revision(ctx)?;
        schedule(ctx)?;
        Ok(MutationResult::Success(Decision::Accepted(Box::new(run))))
    }
}

fn next(ctx: &Transaction<'_>) -> Result<Option<(i64, Uuid)>> {
    Ok(ctx
        .documents_after(WAKE, None, 1)?
        .into_iter()
        .next()
        .map(|(_, value)| value))
}

pub(super) fn deadline(ctx: &Transaction<'_>) -> Result<Option<i64>> {
    Ok(next(ctx)?
        .into_iter()
        .chain(cache::next(ctx)?)
        .chain(retention::next(ctx)?)
        .chain(push::next(ctx)?)
        .chain(pull::next(ctx)?)
        .chain(refresh::next(ctx)?)
        .chain(reports::next(ctx)?)
        .map(|(at, _)| at)
        .min())
}

pub(in crate::cells) enum Delivery {
    Start(Box<Capture>),
    Apply(Update),
    Grant(Grant),
}

pub(in crate::cells) fn due(ctx: &Transaction<'_>) -> Result<Option<(Delivery, i64)>> {
    reports::expire(ctx)?;
    let Some((at, id)) = next(ctx)? else {
        return Ok(None);
    };
    if at > ctx.now_ms() {
        return Ok(None);
    }
    let retry = ctx.now_ms() + 30_000;
    let delivery = match ctx.document::<Box<Capture>>(&outbox(id))? {
        Some(capture) => Delivery::Start(capture),
        None => {
            let mut row = ctx
                .document::<Entry>(&index(id))?
                .filter(|r| !r.pending)
                .ok_or(Error::Invalid("Missing Actions delivery"))?;
            if row.grant_at == Some(at) {
                let eligible = state(ctx)?
                    .ok_or(Error::SchemaUnavailable)?
                    .eligible(&row, ctx.now_ms());
                if eligible {
                    row.arm_grant(ctx, retry)?;
                } else {
                    // Expiry fences delivery. Only the run's receipt releases capacity.
                    row.clear_grant(ctx)?;
                }
                ctx.put_document(&index(id), &row)?;
                schedule(ctx)?;
                return Ok(eligible.then_some((
                    Delivery::Grant(Grant {
                        run: row.run,
                        jobs: row.permitted,
                    }),
                    retry,
                )));
            }
            Delivery::Apply(Update {
                run: row.run,
                scope: row.update.ok_or(Error::Invalid("Missing update"))?,
            })
        }
    };
    ctx.delete_document(&wake(id, at))?;
    ctx.put_document(&wake(id, retry), &(retry, id))?;
    schedule(ctx)?;
    Ok(Some((delivery, retry)))
}

pub(in crate::cells) fn granted(
    ctx: &Transaction<'_>,
    key: Key,
    jobs: &BTreeSet<usize>,
    retry: i64,
) -> Result<()> {
    let mut row = ctx
        .document::<Entry>(&index(key.run))?
        .ok_or(Error::NotInitialized)?;
    if row.run.key == key && row.grant_at == Some(retry) && &row.permitted == jobs {
        row.clear_grant(ctx)?;
        ctx.put_document(&index(key.run), &row)?;
        schedule(ctx)?;
    }
    Ok(())
}

impl State {
    fn eligible(&self, row: &Entry, now: i64) -> bool {
        !row.finished()
            && row.stop.is_none()
            && row.update.is_none()
            && row.run.queue_deadline_ms > now
            && self
                .registry
                .as_ref()
                .is_some_and(|r| r.epoch == row.run.owner_epoch)
    }

    fn release(&mut self, run: &Run, count: usize) -> Result<()> {
        if run.enrollment.is_some() {
            self.enrolled = self
                .enrolled
                .checked_sub(count)
                .ok_or(Error::Invalid("Actions executor slot underflow"))?;
        }
        self.occupied = self
            .occupied
            .checked_sub(count)
            .ok_or(Error::Invalid("Actions permit underflow"))?;
        Ok(())
    }

    // A cancelled job disappears from queue demand while its executor may
    // still own a sandbox. Count the union so cleanup cannot oversubscribe.
    fn reconcile(
        &mut self,
        ctx: &mut Transaction<'_>,
        mut row: Entry,
        mut ready: BTreeSet<usize>,
    ) -> Result<()> {
        let key = row.run.key;
        if self.eligible(&row, ctx.now_ms()) {
            for &i in &ready {
                if let Some(group) = row.unclaimed.remove(&i) {
                    row.claim(ctx, &group, Some(i))?;
                }
            }
        }
        // Terminal jobs release their group and lease even when a sibling
        // remains queued. Capacity still counts a child awaiting retirement.
        for job in row.leases.keys().copied().collect::<Vec<_>>() {
            if !ready.contains(&job) {
                row.clear_lease(ctx, job)?;
            }
        }
        for (slot, job) in &row.groups {
            if job.is_some_and(|i| !ready.contains(&i)) {
                if ctx.document::<Uuid>(slot)? != Some(key.run) {
                    return Err(Error::RequestConflict);
                }
                ctx.delete_document(slot)?;
            }
        }
        row.groups
            .retain(|_, job| job.is_none_or(|i| ready.contains(&i)));
        let previous = row.permitted.union(&row.executing).count();
        row.permitted.retain(|job| ready.remove(job));
        let retained = row.permitted.union(&row.executing).count();
        self.release(&row.run, previous - retained)?;
        row.waiting = ready;
        let eligible = self.eligible(&row, ctx.now_ms());
        // An update may have preempted delivery of surviving reservations.
        if eligible && !row.permitted.is_empty() {
            row.arm_grant(ctx, ctx.now_ms())?;
        }
        if row.waiting.is_empty() || !eligible {
            self.waiters.retain(|k| *k != key);
        } else if !self.waiters.contains(&key) {
            self.waiters.push_back(key);
        }
        ctx.put_document(&index(key.run), &row)?;

        self.refill(ctx)
    }

    fn refill(&mut self, ctx: &mut Transaction<'_>) -> Result<()> {
        // Rotate after one grant. A matrix cannot jump ahead of runs that
        // were already waiting when another slot became available.
        while self.occupied < JOB_LIMIT {
            let Some(next) = self.waiters.pop_front() else {
                break;
            };
            let mut candidate = Lookup::execute(ctx, next.run)?
                .filter(|entry| entry.run.key == next)
                .ok_or(Error::Invalid("Missing Actions waiter"))?;
            if !self.eligible(&candidate, ctx.now_ms()) {
                continue;
            }
            // Planning-only grants consume queue capacity but never open a
            // sandbox. Charge enrolled grants until both owners release them.
            if candidate.run.enrollment.is_some() {
                // Extra capacity belongs only to the currently signed plan.
                // A stale enrollment cannot expand the queue during rotation.
                let slots = ctx
                    .executor
                    .filter(|executor| executor.authorizes(&candidate.run, ctx.now_ms()))
                    .map_or(1, |executor| usize::from(executor.slots()));
                if self.enrolled >= slots {
                    self.waiters.push_front(next);
                    break;
                }
                self.enrolled += 1;
            }
            let job = candidate
                .waiting
                .pop_first()
                .ok_or(Error::Invalid("Empty Actions waiter"))?;
            if !candidate.permitted.insert(job) {
                return Err(Error::Invalid("Duplicate Actions permit"));
            }
            self.occupied += 1;
            candidate.arm_grant(ctx, ctx.now_ms())?;
            if !candidate.waiting.is_empty() {
                self.waiters.push_back(next);
            }
            ctx.put_document(&index(next.run), &candidate)?;
        }
        ctx.put_document(STATE, self)
    }
}

pub(in crate::cells) fn acknowledged(
    ctx: &mut Transaction<'_>,
    Demand { key, ready }: Demand,
    at: i64,
    delivered: Option<Scope>,
) -> Result<()> {
    let id = key.run;
    let mut row = ctx
        .document::<Entry>(&index(id))?
        .ok_or(Error::Invalid("Unknown run"))?;
    if row.run.key != key {
        return Err(Error::RequestConflict);
    }
    // A delayed reply cannot erase the wake owned by a newer delivery.
    if row.grant_at.is_none()
        && row.pending == delivered.is_none()
        && ctx.delete_document(&wake(id, at))?
    {
        if row.pending {
            ctx.delete_document(&outbox(id))?;
            row.pending = false;
        } else if row.update == delivered {
            row.update = None;
        }
        // A newer replacement may have joined the batch during the RPC.
        // Replay the merged scope, which is idempotent at the receiver.
        if row.finished() {
            row.update = None;
        } else if row.update.is_some() {
            let now = ctx.now_ms();
            ctx.put_document(&wake(id, now), &(now, id))?;
        }
        if row.finished() || row.update.is_some() {
            ctx.put_document(&index(id), &row)?;
        } else {
            state(ctx)?
                .ok_or(Error::SchemaUnavailable)?
                .reconcile(ctx, row, ready)?;
        }
        super::advance_revision(ctx)?;
        schedule(ctx)?;
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
pub(crate) struct CancelRun {
    pub attempt: u32,
    pub repository: Uuid,
    pub owner_epoch: u32,
    pub run: Uuid,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum CancelResult {
    Stale,
    Missing,
    Accepted,
    Finished,
}

impl Mutation for CancelRun {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6103;
    type Input = Self;
    type Output = CancelResult;

    fn execute(ctx: &mut Transaction<'_>, request: Self) -> Result<MutationResult<CancelResult>> {
        let Some(mut entry) = Lookup::execute(ctx, request.run)?.filter(|entry| {
            entry.run.key.repository == request.repository
                && entry.run.owner_epoch == request.owner_epoch
        }) else {
            return Ok(MutationResult::Rejected(CancelResult::Missing));
        };
        if entry.run.key.attempt != request.attempt {
            return Ok(MutationResult::Rejected(CancelResult::Stale));
        }
        if entry.finished() {
            return Ok(MutationResult::Success(CancelResult::Finished));
        }
        if !entry.cancelling() {
            entry.stop(ctx, Stop::Writer)?;
            ctx.put_document(&index(request.run), &entry)?;
            super::advance_revision(ctx)?;
            schedule(ctx)?;
        }
        Ok(MutationResult::Success(CancelResult::Accepted))
    }
}

pub(in crate::cells) struct Finish;

impl Mutation for Finish {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6102;
    type Input = (Run, String);
    type Output = Key;

    fn execute(
        ctx: &mut Transaction<'_>,
        (run, status): Self::Input,
    ) -> Result<MutationResult<Key>> {
        let mut entry =
            Lookup::execute(ctx, run.key.run)?.ok_or(Error::Invalid("Unknown terminal run"))?;
        // Finish is retried by the ActionRun alarm. A terminal result alone
        // cannot release groups, quota or source while cleanup is uncertain.
        if entry.run != run
            || !entry.executing.is_empty()
            || !matches!(
                status.as_str(),
                "success" | "failure" | "cancelled" | "invalid_workflow" | "timed_out"
            )
            || (entry.finished() && entry.status != status)
        {
            return Err(Error::RequestConflict);
        }
        if !entry.finished() {
            let mut ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
            ledger.queued = ledger
                .queued
                .checked_sub(1)
                .ok_or(Error::Invalid("Actions quota underflow"))?;
            // Displacement removed the old owner's claim in the same
            // transaction that replaced it. Only release surviving claims.
            for slot in entry.groups.keys() {
                if ctx.document::<Uuid>(slot)? != Some(run.key.run) {
                    return Err(Error::Invalid("Group ownership changed"));
                }
                ctx.delete_document(slot)?;
            }
            entry.groups.clear();
            if let Some(number) = entry.check {
                // An old run can finish after cancellation, grant expiry or
                // path reuse. Preserve its outcome without publishing success.
                let eligible = entry.stop.is_none()
                    && queue::authorized(ctx, &run)?
                    && ledger.registry.as_ref().is_some_and(|registry| {
                        registry.epoch == run.owner_epoch
                            && registry.workflows.get(&run.path) == Some(&run.workflow)
                    })
                    && ctx
                        .executor
                        .is_some_and(|host| host.authorizes(&run, ctx.now_ms()));
                let conclusion = if status == "success" && !eligible {
                    "ineligible"
                } else {
                    status.as_str()
                };
                native::publish(ctx, &run, number, native::Phase::Finished(conclusion))?;
            }
            // Cache objects can outlive the producer and active readers.
            // Only retirement-confirmed attempts may enter collection.
            cache::retire(ctx, run.key)?;
            entry.status = status;
            entry.finished_ms = Some(ctx.now_ms());
            let expires = entry.run.source_expires_ms;
            entry.schedule_source(ctx, Some(expires))?;
            entry.clear_grant(ctx)?;
            ledger.reconcile(ctx, entry, BTreeSet::new())?;
            schedule(ctx)?;
            super::advance_revision(ctx)?;
        }
        Ok(MutationResult::Success(run.key))
    }
}

#[cfg(test)]
#[test]
fn only_continuously_present_paths_keep_their_identity() {
    let paths = |names: &[&str]| names.iter().map(|s| s.to_string()).collect();
    let both = || paths(&["ci.yml", "release.yml"]);
    let initial = Registry::reconcile(None, 1, 1, both()).unwrap();
    let ci = initial.workflows["ci.yml"];
    let release = initial.workflows["release.yml"];
    let removed = Registry::reconcile(Some(initial), 1, 3, paths(&["ci.yml"])).unwrap();
    let restored = Registry::reconcile(Some(removed), 1, 4, both()).unwrap();
    assert_eq!(restored.workflows["ci.yml"], ci);
    assert_ne!(restored.workflows["release.yml"], release);
    let transferred = Registry::reconcile(Some(restored), 2, 4, both()).unwrap();
    assert_ne!(transferred.workflows["ci.yml"], ci);
    assert!(Registry::reconcile(Some(transferred), 2, 3, both()).is_none());
}
