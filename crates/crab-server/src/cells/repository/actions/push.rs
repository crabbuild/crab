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
    pub workflows: Workflows,
    /// A missing approval or a full queue refuses this publication. Any other
    /// one completes and only loses its runs.
    pub refusable: bool,
}

/// The workflows of one event with their approvals, by path. All of them share
/// what the event keeps in Git, and each charges a queue place.
pub(crate) type Workflows = BTreeMap<String, String>;

/// Names a set of approvals.
pub(crate) fn digest<'a>(approvals: impl IntoIterator<Item = &'a String>) -> String {
    let mut digest = blake3::Hasher::new();
    for approval in approvals {
        digest.update(approval.as_bytes());
    }
    digest.finalize().to_string()
}

impl Push {
    fn skip(&self, ctx: &Transaction<'_>, reasons: BTreeMap<String, skips::Reason>) -> Result<()> {
        let skip = skips::Skip {
            event: self.binding.submission,
            epoch: self.binding.owner_epoch,
            trigger: "push".into(),
            reference: self.reference.clone(),
            commit: self.commit.clone(),
            pull: None,
            at: ctx.now_ms(),
            reasons,
        };
        skip.record(ctx)
    }
}

/// What the approvals of a repository start without a request.
#[derive(Clone)]
pub(crate) struct Policy {
    pub repository: Uuid,
    pub epoch: u32,
    pub reference: String,
    pub workflows: Vec<Workflow>,
}

#[derive(Clone)]
pub(crate) struct Workflow {
    pub path: String,
    pub enrollment: String,
    pub on_push: bool,
    pub on_pull_request: bool,
    pub include_updates: bool,
    pub merge_group: bool,
    pub expires_ms: i64,
}

impl Policy {
    /// The workflows with a current approval that an event selects.
    pub(crate) fn select(&self, now: i64, event: impl Fn(&Workflow) -> bool) -> Workflows {
        let selected = self.workflows.iter();
        selected
            .filter(|workflow| workflow.expires_ms > now && event(workflow))
            .map(|workflow| (workflow.path.clone(), workflow.enrollment.clone()))
            .collect()
    }

    /// Names the approvals that test every update of an open pull request.
    /// Their expiry does not change it, so only a new approval does.
    pub(crate) fn updates(&self) -> Option<String> {
        let updates = self.workflows.iter().filter(|w| w.include_updates);
        let approvals: Vec<_> = updates.map(|w| &w.enrollment).collect();
        (!approvals.is_empty()).then(|| digest(approvals))
    }
}

/// The workflows of an event that the owner of this Cell may start now. An
/// approval names its repository, owner and branch, so its digest is enough.
pub(super) fn approved(ctx: &Transaction<'_>, workflows: &Workflows) -> Workflows {
    let policies = ctx.executor.into_iter().flat_map(|h| h.policies.values());
    let current = |w: &Workflow| workflows.get(&w.path) == Some(&w.enrollment);
    policies
        .flat_map(|policy| policy.select(ctx.now_ms(), current))
        .collect()
}

pub(super) fn key(id: Uuid) -> String {
    format!("actions/v1/push/{id}")
}

fn wake(at: i64, id: Uuid) -> String {
    format!("{WAKE}{at:016x}/{id}")
}

/// Whether the queue has no place for this many runs. Lets a publisher refuse
/// a push before it uploads anything.
pub(crate) struct QueueFull;

impl Read for QueueFull {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6127;
    type Input = usize;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, runs: usize) -> Result<bool> {
        Ok(state(ctx)?.is_some_and(|ledger| ledger.full(runs)))
    }
}

// Decide persists the event and charges capacity before exposing the user's
// ref. A retry of Decide skips this step.
// Report a refusal as `false`. The publisher keeps its GC pins after an error,
// which would block collection until the Cell gets another owner.
pub(in crate::cells::repository) fn reserve(
    ctx: &mut Transaction<'_>,
    push: &Push,
) -> Result<bool> {
    let binding = &push.binding;
    let runs = push.workflows.len();
    // Planning checks the approvals again before it admits a run.
    let current = approved(ctx, &push.workflows) == push.workflows;
    if (push.refusable && (!current || QueueFull::execute(ctx, runs)?))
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
    ledger.queued += runs;
    ctx.put_document(STATE, &ledger)?;
    Ok(true)
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Pending {
    pub push: Push,
    pub transaction: String,
    /// The identities of the workflows that the commit still has.
    pub workflows: BTreeMap<String, Uuid>,
    // What keeps the commits that planning reads. Each run holds them too.
    lines: Vec<Uuid>,
    pub(super) published_ms: i64,
    at: i64,
}

/// Hands a published event to planning. `closed` holds the lines that this
/// publication closed, by branch.
pub(in crate::cells::repository) fn published(
    ctx: &mut Transaction<'_>,
    push: Push,
    transaction: String,
    closed: &BTreeMap<String, Uuid>,
) -> Result<()> {
    let ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
    // Publications complete one at a time, so a count over the limit includes
    // this event. It ends here and gives its places back.
    if ledger.full(0) {
        let paths = push.workflows.keys().cloned();
        let reasons = paths.map(|path| (path, skips::Reason::QueueFull));
        push.skip(ctx, reasons.collect())?;
        return give_back(ctx, push.workflows.len());
    }
    let mut lines = vec![lines::enter(ctx, &push.reference)?];
    // After a rewrite only the closed line still has the previous tip.
    if let Some(&previous) = closed.get(&push.reference) {
        lines::hold(ctx, previous)?;
        lines.push(previous);
    }
    let registry = ledger
        .registry
        .filter(|r| r.epoch == push.binding.owner_epoch);
    let mut workflows = registry.map(|r| r.workflows).unwrap_or_default();
    workflows.retain(|path, _| push.workflows.contains_key(path));
    let id = push.binding.submission;
    let at = ctx.now_ms();
    ctx.put_document(
        &key(id),
        &Pending {
            push,
            transaction,
            workflows,
            lines,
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
    RemoveRoot(Box<lines::Unused>),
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
            Self::RemoveRoot(unused) => Some(unused.root.repository),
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
    pub plans: skips::Plans,
}

impl Mutation for Resolve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6112;
    type Input = Self;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<()>> {
        let id = input.event;
        let Some(pending) = ctx.document::<Pending>(&key(id))? else {
            // Another worker was faster, or an earlier reply was lost.
            return Ok(MutationResult::Success(()));
        };
        if pending.transaction != input.transaction {
            return Err(Error::RequestConflict);
        }
        let push = &pending.push;
        let event = Event {
            binding: &push.binding,
            commit: &push.commit,
            transaction: &pending.transaction,
            reference: push.reference.clone(),
            trigger: Trigger::Push(push.origin.clone(), pending.published_ms),
            lines: &pending.lines,
        };
        let refused = event.start(ctx, &push.workflows, &pending.workflows, input.plans)?;
        let refused = refused.into_iter();
        let reasons = refused.filter_map(|(path, reason)| Some((path, reason?)));
        push.skip(ctx, reasons.collect())?;
        for line in pending.lines {
            lines::leave(ctx, line)?;
        }
        ctx.delete_document(&wake(pending.at, id))?;
        ctx.delete_document(&key(id))?;
        schedule(ctx)?;
        Ok(MutationResult::Success(()))
    }
}
