//! Bind a trusted branch update to the publication decision and durable planning work.
use super::*;

const WAKE: &str = "actions/v1/push-wake/";
pub(super) const UNAPPROVED: &str = "actions/v1/unapproved-push";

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
    // Only tag events carry this field. The receipt names the original
    // object, while checkout and checks use its peeled commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag_oid: Option<String>,
    pub workflows: Workflows,
    /// A full queue refuses this publication. Any other one completes and only
    /// loses its runs.
    pub refusable: bool,
}

/// The paths of the workflows of one event. All of them share what the event
/// keeps in Git, and each charges a queue place. Planning finds the approval of
/// each run, because an operator can replace approvals at any time.
pub(crate) type Workflows = BTreeSet<String>;

/// Names a set of workflows or approvals.
pub(crate) fn digest<'a>(names: impl IntoIterator<Item = &'a String>) -> String {
    let mut digest = blake3::Hasher::new();
    for name in names {
        digest.update(name.as_bytes());
        digest.update(b"\n");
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
pub(crate) struct Policy {
    pub repository: Uuid,
    pub epoch: u32,
    pub reference: String,
    /// One for each approval, so a path can occur more than once.
    pub workflows: Vec<Workflow>,
}

pub(crate) struct Workflow {
    pub path: String,
    pub enrollment: String,
    pub on_push: bool,
    pub on_pull_request: bool,
    pub include_updates: bool,
    pub merge_group: bool,
    /// The cron lines that start it.
    pub schedule: Vec<String>,
    pub tags: Vec<crate::actions::plan::TagPattern>,
    pub expires_ms: i64,
}

/// Names the current approvals of a repository by what they start. A renewal
/// keeps a name unless the approval has expired meanwhile.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Names {
    pub pushes: Option<String>,
    /// Every update of a pull request.
    pub updates: Option<String>,
    pub schedules: Option<String>,
}

impl Policy {
    /// The workflows with a current approval that an event selects.
    pub(crate) fn select(&self, now: i64, event: impl Fn(&Workflow) -> bool) -> Workflows {
        let selected = self.workflows.iter();
        selected
            .filter(|workflow| workflow.expires_ms > now && event(workflow))
            .map(|workflow| workflow.path.clone())
            .collect()
    }

    pub(crate) fn names(&self, now: i64) -> Names {
        let named = |event: fn(&Workflow) -> bool| {
            let selected = self.workflows.iter();
            let selected = selected.filter(|w| w.expires_ms > now && event(w));
            let approvals: BTreeSet<_> = selected.map(|w| &w.enrollment).collect();
            (!approvals.is_empty()).then(|| digest(approvals))
        };
        Names {
            pushes: named(|w| w.on_push),
            updates: named(|w| w.include_updates),
            schedules: named(|w| !w.schedule.is_empty()),
        }
    }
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
    if (push.refusable && QueueFull::execute(ctx, runs)?)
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
    /// Append checked the transaction itself and committed the event with it.
    #[serde(default)]
    pub logged: bool,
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
    logged: bool,
    closed: &BTreeMap<String, Uuid>,
) -> Result<()> {
    let ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
    // Publications complete one at a time, so a count over the limit includes
    // this event. It ends here and gives its places back.
    if ledger.full(0) {
        let paths = push.workflows.iter().cloned();
        let reasons = paths.map(|path| (path, skips::Reason::QueueFull));
        push.skip(ctx, reasons.collect())?;
        return give_back(ctx, push.workflows.len());
    }
    let mut lines = vec![lines::enter(ctx, &push.reference)?];
    // After a rewrite only the closed line still has the previous tip.
    if push.tag_oid.is_none()
        && let Some(&previous) = closed.get(&push.reference)
    {
        lines::hold(ctx, previous)?;
        lines.push(previous);
    }
    let registry = ledger
        .registry
        .filter(|r| r.epoch == push.binding.owner_epoch);
    let mut workflows = registry.map(|r| r.workflows).unwrap_or_default();
    workflows.retain(|path, _| push.workflows.contains(path));
    let id = push.binding.submission;
    let at = ctx.now_ms();
    ctx.put_document(
        &key(id),
        &Pending {
            push,
            transaction,
            workflows,
            logged,
            lines,
            published_ms: at,
            at,
        },
    )?;
    ctx.put_document(&wake(at, id), &(at, id))?;
    schedule(ctx)
}

/// The last push that lacked an approval for one of its workflows.
#[derive(Deserialize, Serialize)]
pub(super) struct Unapproved {
    // Only the workflows that got no run.
    push: Push,
    transaction: String,
    #[serde(default)]
    logged: bool,
    /// The approvals that did not cover it.
    pub approvals: Option<String>,
}

/// Plans that push again once other approvals could cover it. A branch that
/// has moved since has a newer push.
pub(super) fn approved(ctx: &mut Transaction<'_>, policy: &Policy) -> Result<()> {
    let approvals = policy.names(ctx.now_ms()).pushes;
    let last = ctx.document::<Unapproved>(UNAPPROVED)?;
    let Some(last) = last.filter(|last| approvals.is_some() && last.approvals != approvals) else {
        return Ok(());
    };
    ctx.delete_document(UNAPPROVED)?;
    let push = last.push;
    let mut ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
    let registry = ledger.registry.as_ref();
    let current = registry.filter(|r| r.epoch == push.binding.owner_epoch);
    let tip = current.and_then(|r| r.head.as_ref());
    // Publishers keep the replaced tips of the trusted branch only.
    if policy.reference != push.reference
        || tip.is_none_or(|(name, oid)| *name != push.reference || *oid != push.commit)
    {
        return Ok(());
    }
    ledger.queued += push.workflows.len();
    ctx.put_document(STATE, &ledger)?;
    skips::retract(ctx, push.binding.submission)?;
    published(ctx, push, last.transaction, last.logged, &BTreeMap::new())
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
    RetireAgent(crate::cells::repository::agents::Pin),
    Capture(Box<captures::Unconfirmed>),
    Schedule(Box<schedules::Due>),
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
            Self::RetireAgent(pin) => Some(pin.key.repository),
            Self::RemoveRoot(unused) => Some(unused.root.repository),
            Self::Capture(pending) => Some(pending.binding.repository),
            Self::Schedule(due) => Some(due.binding.repository),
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
        let reasons: BTreeMap<_, _> = reasons.collect();
        // Nothing keeps the previous tip of a rewritten branch until then, and
        // path filters need it.
        if push.tag_oid.is_none()
            && reasons.values().any(skips::Reason::unapproved)
            && pending.lines.len() == 1
        {
            let policy = pull::configured(ctx)?;
            let unapproved = Unapproved {
                push: Push {
                    workflows: reasons.keys().cloned().collect(),
                    ..push.clone()
                },
                transaction: pending.transaction.clone(),
                logged: pending.logged,
                approvals: policy.and_then(|p| p.names(ctx.now_ms()).pushes),
            };
            ctx.put_document(UNAPPROVED, &unapproved)?;
        }
        push.skip(ctx, reasons)?;
        for line in pending.lines {
            lines::leave(ctx, line)?;
        }
        ctx.delete_document(&wake(pending.at, id))?;
        ctx.delete_document(&key(id))?;
        schedule(ctx)?;
        Ok(MutationResult::Success(()))
    }
}
