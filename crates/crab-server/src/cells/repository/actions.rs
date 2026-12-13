//! Repository-owned manual intent, quota and durable delivery to ActionRun.
use super::collaboration::lifecycle::{
    LifecycleStatus, PrepareLifecycleInput, PrepareLifecycleOutcome,
};
use super::{CLASS, Mutation, MutationResult, Read, SqlValue, Transaction, schedule};
use crate::cells::{
    Error, Result,
    actions::{Capture, Key, Run},
    directory::IdentityKey,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const STATE: &str = "actions/v1/state";
const WAKE: &str = "actions/v1/wake/";
#[cfg(not(test))]
const QUEUE_MS: i64 = 3_600_000;
// Exercise both native alarms and the terminal receipt without waiting an hour.
#[cfg(test)]
const QUEUE_MS: i64 = 45_000;

#[derive(Serialize, Deserialize)]
struct State {
    format: u8,
    queued: u32,
    registry: Option<Registry>,
}

#[derive(Serialize, Deserialize)]
struct Registry {
    epoch: u32,
    generation: u64,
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
                    || (generation == prior.generation && !prior.workflows.keys().eq(paths.iter()))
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
            workflows,
        })
    }
}

pub(super) fn initialize(ctx: &Transaction<'_>) -> Result<()> {
    ctx.put_document(
        STATE,
        &State {
            format: 1,
            queued: 0,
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
        Ok(if state(ctx)?.is_some() {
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
        if state(ctx)?.is_none() {
            if input.version != 0 {
                return Ok(MutationResult::Rejected(PrepareLifecycleOutcome::Conflict(
                    LifecycleStatus::Outdated,
                )));
            }
            initialize(ctx)?;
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

    fn key(&self) -> String {
        format!("actions/v1/submissions/{}", self.submission)
    }
}

#[derive(Deserialize, Serialize)]
struct Saved {
    binding: Binding,
    run: Run,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Entry {
    pub run: Run,
    pub pending: bool,
    pub finished: bool,
    group: Option<String>,
    pub superseded_by: Option<Uuid>,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Decision {
    Accepted(Run),
    Conflict,
    Full,
    Unprepared,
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
        Ok(ctx.document::<Saved>(&binding.key())?.map(|saved| {
            if saved.binding == binding {
                Decision::Accepted(saved.run)
            } else {
                Decision::Conflict
            }
        }))
    }
}

fn index(id: Uuid) -> String {
    format!("actions/v1/runs/{id}")
}

fn outbox(id: Uuid) -> String {
    format!("actions/v1/starts/{id}")
}

fn wake(id: Uuid, at: i64) -> String {
    format!("{WAKE}{at:016x}/{id}")
}

pub(crate) struct Lookup;

impl Read for Lookup {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6102;
    type Input = Uuid;
    type Output = Option<Entry>;

    fn execute(ctx: &mut Transaction<'_>, id: Uuid) -> Result<Self::Output> {
        ctx.document(&index(id))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Intent {
    pub binding: Binding,
    pub generation: u64,
    pub paths: BTreeSet<String>,
    pub reference: String,
    pub path: String,
    pub commit: String,
    pub plan: crate::actions::plan::Plan,
}

pub(crate) struct Admit;

impl Mutation for Admit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6101;
    type Input = Intent;
    type Output = Decision;

    fn execute(ctx: &mut Transaction<'_>, intent: Intent) -> Result<MutationResult<Decision>> {
        let Intent {
            binding,
            generation,
            paths,
            reference,
            path,
            commit,
            plan,
        } = intent;
        if let Some(decision) = Submission::execute(ctx, binding.clone())? {
            return Ok(MutationResult::Success(decision));
        }
        let mut ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
        if ledger.queued >= 100 {
            return Ok(MutationResult::Rejected(Decision::Full));
        }
        let now = ctx.now_ms();
        let id = Uuid::now_v7();
        ledger.registry =
            Registry::reconcile(ledger.registry, binding.owner_epoch, generation, paths);
        let Some(&workflow) = ledger
            .registry
            .as_ref()
            .and_then(|r| r.workflows.get(&path))
        else {
            return Ok(MutationResult::Rejected(Decision::Conflict));
        };
        let run = Run {
            key: Key {
                repository: binding.repository,
                run: id,
                attempt: 1,
            },
            workflow,
            reference,
            path,
            commit,
            owner_epoch: binding.owner_epoch,
            plan_digest: plan.digest()?,
            queued_ms: now,
            queue_deadline_ms: now + QUEUE_MS,
            deadline_ms: now + 21_600_000,
        };
        // Only pending work exists until execution permits are enabled. Replacing
        // a pending run is independent of the policy for an in-progress run.
        let group = plan.concurrency.as_ref().map(|c| {
            let digest = blake3::hash(c.group.as_bytes());
            format!("actions/v1/groups/{}/{digest}", run.owner_epoch)
        });
        if let Some(slot) = &group {
            if let Some(old) = ctx.document::<Uuid>(slot)? {
                let mut prior =
                    Lookup::execute(ctx, old)?.ok_or(Error::Invalid("Missing group owner"))?;
                if prior.group != group || prior.finished || prior.superseded_by.is_some() {
                    return Err(Error::Invalid("Invalid group owner"));
                }
                prior.superseded_by = Some(id);
                ctx.put_document(&index(old), &prior)?;
                // An outstanding start must initialize the receiver first.
                // Its acknowledgement arms cancellation in the same transaction.
                if !prior.pending {
                    ctx.put_document(&wake(old, now), &(now, old))?;
                }
            }
            ctx.put_document(slot, &id)?;
        }
        ledger.queued += 1;
        ctx.put_document(STATE, &ledger)?;
        ctx.put_document(
            &binding.key(),
            &Saved {
                binding,
                run: run.clone(),
            },
        )?;
        ctx.put_document(
            &index(id),
            &Entry {
                run: run.clone(),
                pending: true,
                finished: false,
                group,
                superseded_by: None,
            },
        )?;
        ctx.put_document(
            &outbox(id),
            &Capture {
                run: run.clone(),
                plan,
            },
        )?;
        ctx.put_document(&wake(id, now), &(now, id))?;
        super::advance_revision(ctx)?;
        schedule(ctx)?;
        Ok(MutationResult::Success(Decision::Accepted(run)))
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
    Ok(next(ctx)?.map(|(at, _)| at))
}

pub(in crate::cells) enum Delivery {
    Start(Capture),
    Cancel(Run),
}

pub(in crate::cells) fn due(ctx: &Transaction<'_>) -> Result<Option<(Delivery, i64)>> {
    let Some((at, id)) = next(ctx)? else {
        return Ok(None);
    };
    if at > ctx.now_ms() {
        return Ok(None);
    }
    let delivery = match ctx.document::<Capture>(&outbox(id))? {
        Some(capture) => Delivery::Start(capture),
        None => {
            let row = ctx
                .document::<Entry>(&index(id))?
                .filter(|r| !r.pending && r.superseded_by.is_some())
                .ok_or(Error::Invalid("Missing Actions delivery"))?;
            Delivery::Cancel(row.run)
        }
    };
    let retry = ctx.now_ms() + 30_000;
    ctx.delete_document(&wake(id, at))?;
    ctx.put_document(&wake(id, retry), &(retry, id))?;
    schedule(ctx)?;
    Ok(Some((delivery, retry)))
}

pub(in crate::cells) fn acknowledged(
    ctx: &Transaction<'_>,
    key: Key,
    at: i64,
    start: bool,
) -> Result<()> {
    let id = key.run;
    let mut row = ctx
        .document::<Entry>(&index(id))?
        .ok_or(Error::Invalid("Unknown run"))?;
    if row.run.key != key {
        return Err(Error::RequestConflict);
    }
    // A delayed reply cannot erase the wake owned by a newer delivery.
    if row.pending == start && ctx.delete_document(&wake(id, at))? {
        if start {
            ctx.delete_document(&outbox(id))?;
            row.pending = false;
            ctx.put_document(&index(id), &row)?;
            if row.superseded_by.is_some() && !row.finished {
                let now = ctx.now_ms();
                ctx.put_document(&wake(id, now), &(now, id))?;
            }
        }
        schedule(ctx)?;
    }
    Ok(())
}

pub(in crate::cells) struct Finish;

impl Mutation for Finish {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6102;
    type Input = Run;
    type Output = Key;

    fn execute(ctx: &mut Transaction<'_>, run: Run) -> Result<MutationResult<Key>> {
        let mut entry =
            Lookup::execute(ctx, run.key.run)?.ok_or(Error::Invalid("Unknown terminal run"))?;
        if entry.run != run {
            return Err(Error::RequestConflict);
        }
        if !entry.finished {
            let mut ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
            ledger.queued = ledger
                .queued
                .checked_sub(1)
                .ok_or(Error::Invalid("Actions quota underflow"))?;
            // A late receipt must never release a newer run's group.
            if let Some(slot) = &entry.group
                && ctx.document::<Uuid>(slot)? == Some(run.key.run)
            {
                ctx.delete_document(slot)?;
            }
            entry.finished = true;
            ctx.put_document(STATE, &ledger)?;
            ctx.put_document(&index(run.key.run), &entry)?;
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
