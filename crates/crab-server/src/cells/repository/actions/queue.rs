//! One durable native submission per verified queue publication and PR result.
use super::*;
use crate::cells::repository::{PullState, pull_auto_merge, pulls::storage::load_pull};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Publication {
    pub commit: String,
    pub transaction: String,
    pub prefix: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Target {
    pub publication: Publication,
    attempt: pull_auto_merge::Attempt,
    head_event: Uuid,
}

#[derive(Deserialize, Serialize)]
struct Slot {
    event: Uuid,
    target: Target,
}

fn key(number: u64) -> String {
    format!("actions/v1/queue/{number:016x}")
}

pub(in crate::cells::repository) fn invalidate(ctx: &Transaction<'_>, number: u64) -> Result<()> {
    let Some(slot) = ctx.document::<Slot>(&key(number))? else {
        return Ok(());
    };
    ctx.delete_document(&key(number))?;
    // Pending workers observe the lost slot before admission. An executing
    // attempt still needs normal stop delivery and confirmed retirement.
    for (_, saved) in ctx.documents_after::<Saved>(&event_runs(slot.event), None, 50)? {
        let id = saved.run.key.run;
        if let Some(mut entry) = ctx.document::<Entry>(&index(id))?
            && !entry.finished()
            && !entry.cancelling()
        {
            entry.stop(ctx, Stop::Writer)?;
            ctx.put_document(&index(id), &entry)?;
            schedule(ctx)?;
        }
    }
    Ok(())
}

pub(super) fn record(
    ctx: &Transaction<'_>,
    number: u64,
    event: Uuid,
    target: &Target,
) -> Result<()> {
    invalidate(ctx, number)?;
    ctx.put_document(
        &key(number),
        &Slot {
            event,
            target: target.clone(),
        },
    )
}

fn latest(ctx: &Transaction<'_>, number: u64) -> Result<Option<Uuid>> {
    Ok(ctx
        .document::<(Uuid, Option<Uuid>)>(&pull::latest(number))?
        .map(|(id, _)| id))
}

impl Target {
    fn live(&self, ctx: &Transaction<'_>, number: u64, head: &str) -> Result<bool> {
        Ok(latest(ctx, number)? == Some(self.head_event)
            && pull_auto_merge::attempt(ctx, number, &self.publication.prefix, head)?.as_ref()
                == Some(&self.attempt))
    }
}

pub(super) fn current(ctx: &Transaction<'_>, origin: &pull::Origin, event: Uuid) -> Result<bool> {
    let Some(group) = origin.group() else {
        return Ok(latest(ctx, origin.number)? == Some(event));
    };
    Ok(ctx
        .document::<Slot>(&key(origin.number))?
        .is_some_and(|s| s.event == event && s.target == *group)
        && group.live(ctx, origin.number, &origin.head_oid)?
        && origin.policy_revision == gate::revision(ctx)?)
}

pub(super) fn authorized(ctx: &Transaction<'_>, run: &Run) -> Result<bool> {
    match &run.pull {
        Some(origin) if origin.group().is_some() => current(ctx, origin, run.event),
        _ => Ok(true),
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Request {
    pub workflow: Uuid,
    number: u64,
    version: u64,
    target: Target,
}

impl Request {
    pub(crate) fn matches(&self, candidate: Uuid) -> bool {
        self.target.attempt.candidate == candidate
    }
}

pub(super) enum Selection {
    Current(Uuid, Target),
    Needed(Request),
    Unavailable,
}

pub(super) fn select(
    ctx: &Transaction<'_>,
    number: u64,
    version: u64,
    workflow: Uuid,
    head: &str,
    publication: &Publication,
) -> Result<Selection> {
    let Some(head_event) = latest(ctx, number)? else {
        return Ok(Selection::Unavailable);
    };
    let Some(attempt) = pull_auto_merge::attempt(ctx, number, &publication.prefix, head)? else {
        return Ok(Selection::Unavailable);
    };
    let target = Target {
        publication: publication.clone(),
        head_event,
        attempt,
    };
    if let Some(slot) = ctx
        .document::<Slot>(&key(number))?
        .filter(|s| s.target == target)
    {
        return Ok(Selection::Current(slot.event, target));
    }
    Ok(Selection::Needed(Request {
        number,
        version,
        workflow,
        target,
    }))
}

impl Mutation for Request {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6116;
    type Input = Self;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<()>> {
        let done = MutationResult::Success(());
        let Some(policy) = pull::policy(ctx)? else {
            return Ok(done);
        };
        // One candidate event covers every workflow that tests the queue.
        let workflows = policy.select(ctx.now_ms(), |w| w.merge_group);
        let target = input.target;
        let receipt = automatic_receipt(target.head_event, input.workflow);
        let Some(saved) = ctx.document::<Saved>(&receipt)? else {
            return Ok(done);
        };
        let Some(mut origin) = saved.run.pull else {
            return Ok(done);
        };
        if origin.group().is_some()
            || origin.number != input.number
            || origin.policy_revision != gate::revision(ctx)?
            || workflows.get(&saved.run.path) != Some(&saved.binding.fingerprint)
            || !target.live(ctx, input.number, &origin.head_oid)?
            || ctx
                .document::<Slot>(&key(input.number))?
                .is_some_and(|s| s.target == target)
            || !load_pull(ctx, input.number)?.is_some_and(|p| {
                p.state == PullState::Open
                    && p.version == input.version
                    && p.merge_pending.is_none()
                    && !p.draft
                    && p.head_repository.is_none()
                    && p.base_ref == origin.base_ref
                    && p.head_ref == origin.head_ref
            })
        {
            return Ok(done);
        }
        origin.version = input.version;
        origin.activity = pull::Activity::MergeGroup(Box::new(target));
        origin.transaction = None;
        pull::reserve(ctx, &policy, workflows, saved.binding.actor, origin)?;
        Ok(done)
    }
}
