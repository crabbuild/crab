//! Bind a trusted branch update to the publication decision and durable planning work.
use super::*;

const WAKE: &str = "actions/v1/push-wake/";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Origin {
    pub plan: String,
    pub previous: Option<String>,
    pub comparison: Option<Comparison>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Comparison {
    Previous,
    Empty,
    Ancestor(String),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Push {
    pub binding: Binding,
    pub origin: Origin,
    pub reference: String,
    pub commit: String,
    pub path: String,
    /// A missing approval or a full queue refuses this publication. Any other
    /// one completes and only loses its run.
    pub refusable: bool,
}

impl Push {
    fn skip(&self, ctx: &Transaction<'_>, reason: skips::Reason) -> Result<()> {
        let skip = skips::Skip {
            event: self.binding.submission,
            epoch: self.binding.owner_epoch,
            trigger: "push".into(),
            path: self.path.clone(),
            reference: self.reference.clone(),
            commit: self.commit.clone(),
            pull: None,
            at: ctx.now_ms(),
            reason,
        };
        skip.record(ctx)
    }
}

#[derive(Clone)]
pub(crate) struct Policy {
    pub on_push: bool,
    pub on_pull_request: bool,
    pub include_updates: bool,
    pub merge_group: bool,
    pub repository: Uuid,
    pub epoch: u32,
    pub reference: String,
    pub path: String,
    pub enrollment: String,
    pub expires_ms: i64,
}

impl Policy {
    fn matches(&self, push: &Push, now: i64) -> bool {
        self.on_push
            && self.repository == push.binding.repository
            && self.epoch == push.binding.owner_epoch
            && self.reference == push.reference
            && self.path == push.path
            && self.enrollment == push.binding.fingerprint
            && self.expires_ms > now
    }
}

pub(super) fn key(id: Uuid) -> String {
    format!("actions/v1/push/{id}")
}

fn wake(at: i64, id: Uuid) -> String {
    format!("{WAKE}{at:016x}/{id}")
}

/// Lets a publisher refuse a push before it uploads anything.
pub(crate) struct QueueFull;

impl Read for QueueFull {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6127;
    type Input = ();
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<bool> {
        Ok(state(ctx)?.is_some_and(|ledger| ledger.queued >= MAX_QUEUED))
    }
}

// Decide persists the event and charges capacity before exposing either the
// user's ref or the internal roots. A retry of Decide skips this step.
// Report a refusal as `false`. The publisher keeps its GC pins after an error,
// which would block collection until the Cell gets another owner.
pub(in crate::cells::repository) fn reserve(
    ctx: &mut Transaction<'_>,
    push: &Push,
) -> Result<bool> {
    let binding = &push.binding;
    // Planning checks the approval again before it admits a run.
    let approved = ctx
        .executor
        .and_then(|host| host.automatic_policy())
        .is_some_and(|policy| policy.matches(push, ctx.now_ms()));
    if (push.refusable && (!approved || QueueFull::execute(ctx, ())?))
        || Submission::execute(ctx, binding.clone())?.is_some()
    {
        return Ok(false);
    }
    let mut ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
    // Start identity tracking even when this is the first publication and
    // there has never been a manual dispatch to seed the workflow registry.
    ledger.registry.get_or_insert_with(|| Registry {
        epoch: binding.owner_epoch,
        generation: 0,
        head: None,
        workflows: BTreeMap::new(),
    });
    ledger.queued += 1;
    ctx.put_document(STATE, &ledger)?;
    Ok(true)
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Pending {
    pub push: Push,
    pub transaction: String,
    pub workflow: Option<Uuid>,
    pub deleting: bool,
    pub(super) published_ms: i64,
    at: i64,
}

pub(in crate::cells::repository) fn published(
    ctx: &mut Transaction<'_>,
    push: Push,
    transaction: String,
) -> Result<()> {
    let ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
    // Publications complete one at a time, so a count over the limit includes
    // this event. It keeps its slot until its private refs are gone.
    let full = ledger.queued > MAX_QUEUED;
    if full {
        push.skip(ctx, skips::Reason::QueueFull)?;
    }
    let workflow = ledger
        .registry
        .filter(|r| r.epoch == push.binding.owner_epoch)
        .and_then(|r| r.workflows.get(&push.path).copied());
    let id = push.binding.submission;
    let at = ctx.now_ms();
    ctx.put_document(
        &key(id),
        &Pending {
            push,
            transaction,
            workflow,
            deleting: full,
            published_ms: at,
            at,
        },
    )?;
    ctx.put_document(&wake(at, id), &(at, id))?;
    schedule(ctx)
}

pub(super) fn next(ctx: &Transaction<'_>) -> Result<Option<(i64, Uuid)>> {
    Ok(ctx
        .documents_after(WAKE, None, 1)?
        .into_iter()
        .next()
        .map(|(_, value)| value))
}

pub(crate) enum Work {
    DeleteOutput(crate::cells::action_output::Delete),
    DeleteCache(cache::Collect),
    Expire(Key),
    Capture(Box<captures::Unconfirmed>),
    Plan(Box<Pending>),
    Pull(Box<pull::Pending>),
    Refresh(Box<refresh::Page>),
}

impl Work {
    /// The repository that this work publishes to. Stored outputs expire
    /// without a Git publication.
    pub(crate) fn publishes_to(&self) -> Option<Uuid> {
        match self {
            Self::DeleteOutput(_) | Self::DeleteCache(_) => None,
            Self::Expire(key) => Some(key.repository),
            Self::Capture(pending) => Some(pending.binding.repository),
            Self::Plan(pending) => Some(pending.push.binding.repository),
            Self::Pull(pending) => Some(pending.binding.repository),
            Self::Refresh(page) => Some(page.sweep.repository),
        }
    }
}

pub(in crate::cells) fn due(ctx: &mut Transaction<'_>) -> Result<Option<Work>> {
    let Some((at, id)) = next(ctx)?.filter(|(at, _)| *at <= ctx.now_ms()) else {
        return Ok(None);
    };
    let mut pending = ctx
        .document::<Pending>(&key(id))?
        .filter(|p| p.at == at && p.push.binding.submission == id)
        .ok_or(Error::RequestConflict)?;
    ctx.delete_document(&wake(at, id))?;
    pending.at = ctx.now_ms().saturating_add(30_000);
    ctx.put_document(&wake(pending.at, id), &(pending.at, id))?;
    ctx.put_document(&key(id), &pending)?;
    schedule(ctx)?;
    Ok(Some(Work::Plan(Box::new(pending))))
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Resolve {
    pub event: Uuid,
    pub transaction: String,
    pub outcome: Outcome,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Outcome {
    Planned(skips::Planning),
    Removed(String),
}

impl Mutation for Resolve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6112;
    type Input = Self;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<bool>> {
        let id = input.event;
        let Some(mut pending) = ctx.document::<Pending>(&key(id))? else {
            // A late worker must never remove the roots of an admitted run.
            return Ok(MutationResult::Success(false));
        };
        if pending.transaction != input.transaction {
            return Err(Error::RequestConflict);
        }
        match input.outcome {
            Outcome::Planned(plan) => {
                if pending.deleting {
                    return Ok(MutationResult::Success(true));
                }
                let push = &pending.push;
                // Only the signed approval can still refuse a complete plan.
                let (plan, reason) = match plan {
                    Ok(plan) => (Some(plan), Some(skips::Reason::Unapproved)),
                    Err(reason) => (None, reason),
                };
                let mut accepted = false;
                if let (Some(workflow), Some(plan), Some(host)) =
                    (pending.workflow, plan, ctx.executor)
                    && host
                        .automatic_policy()
                        .is_some_and(|p| p.matches(push, ctx.now_ms()))
                    && !plan.plan.jobs.is_empty()
                {
                    let proof = Admit {
                        binding: push.binding.clone(),
                        commit: push.commit.clone(),
                        transaction: input.transaction,
                    };
                    let decision = proof.enqueue(
                        ctx,
                        workflow,
                        push.reference.clone(),
                        push.path.clone(),
                        *plan,
                        Trigger::Push(push.origin.clone(), pending.published_ms),
                    )?;
                    accepted = matches!(decision, MutationResult::Success(Decision::Accepted(_)));
                }
                if !accepted {
                    if let Some(reason) = reason {
                        push.skip(ctx, reason)?;
                    }
                    // Persist the irrevocable no-run decision before the worker
                    // takes any Git leases to remove this event's private refs.
                    pending.deleting = true;
                    ctx.put_document(&key(id), &pending)?;
                    return Ok(MutationResult::Success(true));
                }
            }
            Outcome::Removed(transaction) => {
                if !pending.deleting || blake3::Hash::from_hex(&transaction).is_err() {
                    return Err(Error::RequestConflict);
                }
                let mut ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
                ledger.queued = ledger.queued.checked_sub(1).ok_or(Error::RequestConflict)?;
                ctx.put_document(STATE, &ledger)?;
            }
        }
        ctx.delete_document(&wake(pending.at, id))?;
        ctx.delete_document(&key(id))?;
        schedule(ctx)?;
        Ok(MutationResult::Success(false))
    }
}
