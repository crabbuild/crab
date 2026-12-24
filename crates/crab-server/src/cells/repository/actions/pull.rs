//! Reserve an exact same-repository comparison with its canonical PR or Git update.
use super::push::{Policy, Workflow, Workflows};
use super::*;
use crate::cells::repository::{PullRecord, PullState, pulls::storage::load_pull};
use std::sync::Arc;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Activity {
    Opened,
    Reopened,
    Synchronize,
    BaseRefresh,
    MergeGroup(Box<queue::Target>),
}

impl Activity {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::MergeGroup(_) => "checks_requested",
            Self::Opened => "opened",
            Self::Reopened => "reopened",
            Self::Synchronize | Self::BaseRefresh => "synchronize",
        }
    }
}

const WAKE: &str = "actions/v1/pull-wake/";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Origin {
    pub activity: Activity,
    pub policy_revision: Option<Uuid>,
    pub parents: Option<gate::Parents>,
    pub transaction: Option<String>,
    pub number: u64,
    pub version: u64,
    pub base_ref: String,
    pub base_oid: String,
    pub head_ref: String,
    pub head_oid: String,
}

impl Origin {
    pub(crate) fn group(&self) -> Option<&queue::Target> {
        match &self.activity {
            Activity::MergeGroup(target) => Some(target),
            _ => None,
        }
    }

    pub(crate) fn reference(&self) -> String {
        if self.group().is_some() {
            return crate::git::receive::merge_candidate_ref(self.number);
        }
        format!("refs/pull/{}/merge", self.number)
    }

    fn skip(
        &self,
        ctx: &Transaction<'_>,
        event: Uuid,
        epoch: u32,
        reasons: BTreeMap<String, skips::Reason>,
    ) -> Result<()> {
        let trigger = match self.group() {
            Some(_) => "merge_group",
            None => "pull_request",
        };
        let skip = skips::Skip {
            event,
            epoch,
            trigger: trigger.into(),
            reference: self.base_ref.clone(),
            commit: self.head_oid.clone(),
            pull: Some(self.number),
            at: ctx.now_ms(),
            reasons,
        };
        skip.record(ctx)
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Pending {
    // A lost worker hint must not carry its interruption into durable retries.
    #[cfg(test)]
    #[serde(skip)]
    pub interrupt_after_capture: bool,
    pub binding: Binding,
    pub origin: Origin,
    pub workflows: Workflows,
    pub commit: Option<String>,
    /// When Crab received the comparison that this event tests.
    pub received_ms: i64,
    at: i64,
}

pub(super) fn latest(number: u64) -> String {
    format!("actions/v1/pull-latest/{number:016x}")
}

pub(super) fn key(id: Uuid) -> String {
    format!("actions/v1/pull/{id}")
}

fn wake(at: i64, id: Uuid) -> String {
    format!("{WAKE}{at:016x}/{id}")
}

/// What the approvals of this server start in this repository.
pub(super) fn configured(ctx: &Transaction<'_>) -> Result<Option<Arc<Policy>>> {
    let approvals = ctx.executor.map(|host| host.approvals.current());
    let Some(approvals) = approvals.filter(|a| a.policies().next().is_some()) else {
        return Ok(None);
    };
    let identity = ctx.query(
        "SELECT repository_uuid FROM repository_identity WHERE singleton=1",
        &[],
    )?;
    let Some([SqlValue::Blob(id)]) = identity.rows.first().map(Vec::as_slice) else {
        return Err(Error::NotInitialized);
    };
    let repository = Uuid::from_slice(id).map_err(Error::sdk)?;
    Ok(approvals.policy(repository))
}

pub(super) fn policy(ctx: &Transaction<'_>) -> Result<Option<Arc<Policy>>> {
    let Some(policy) = configured(ctx)? else {
        return Ok(None);
    };
    // An approval names one owner. It reserves nothing for the next one.
    let owned = state(ctx)?.is_none_or(|ledger| ledger.epoch() <= policy.epoch);
    Ok(owned.then_some(policy))
}

pub(in crate::cells::repository) fn changed(
    ctx: &Transaction<'_>,
    pull: &PullRecord,
    activity: Activity,
    base: &str,
    head: &str,
) -> Result<()> {
    // Even a full queue or disabled executor must invalidate the old
    // comparison on a reopen or route change back to the same tips.
    if activity != Activity::Opened {
        queue::invalidate(ctx, pull.number)?;
        ctx.delete_document(&latest(pull.number))?;
    }
    let Some(policy) = policy(ctx)? else {
        return Ok(());
    };
    let opened = activity == Activity::Opened;
    let workflows = policy.select(ctx.now_ms(), |w| {
        w.on_pull_request && (opened || w.include_updates)
    });
    if pull.state != PullState::Open
        || pull.head_repository.is_some()
        || pull.base_ref != policy.reference
        || pull.merge_pending.is_some()
    {
        return Ok(());
    }
    let actor = IdentityKey {
        issuer: pull.author.issuer.clone(),
        subject: pull.author.subject.clone(),
    };
    let origin = Origin {
        activity,
        policy_revision: gate::revision(ctx)?,
        parents: None,
        transaction: None,
        number: pull.number,
        version: pull.version,
        base_ref: pull.base_ref.clone(),
        base_oid: base.to_owned(),
        head_ref: pull.head_ref.clone(),
        head_oid: head.to_owned(),
    };
    reserve(ctx, &policy, workflows, actor, origin)
}

pub(super) fn reserve(
    ctx: &Transaction<'_>,
    policy: &Policy,
    workflows: Workflows,
    actor: IdentityKey,
    origin: Origin,
) -> Result<()> {
    if workflows.is_empty() || origin.head_oid == origin.base_oid {
        return Ok(());
    }
    let number = origin.number;
    let Some(mut ledger) = state(ctx)? else {
        return Ok(());
    };
    let id = Uuid::now_v7();
    // Advisory admission must never make an overloaded runner block PR creation.
    if ledger.full(workflows.len()) {
        // The merge queue worker requests a missing candidate again by itself.
        // Any other event replaces the old result. Its missing sweep mark lets
        // a running base sweep still schedule this pull request.
        if origin.group().is_none() {
            queue::invalidate(ctx, number)?;
            ctx.put_document(&latest(number), &(id, None::<Uuid>))?;
            let paths = workflows.into_iter();
            let reasons = paths.map(|path| (path, skips::Reason::QueueFull));
            origin.skip(ctx, id, policy.epoch, reasons.collect())?;
        }
        return Ok(());
    }
    let binding = Binding {
        repository: policy.repository,
        owner_epoch: policy.epoch,
        actor,
        submission: id,
        fingerprint: push::digest(&workflows),
    };
    // Candidate work must never overwrite the PR result that let the
    // head enter the queue. Its source is already a published Git object.
    let commit = if let Some(group) = origin.group() {
        queue::record(ctx, number, id, group)?;
        Some(group.publication.commit.clone())
    } else {
        queue::invalidate(ctx, number)?;
        ctx.put_document(&latest(number), &(id, refresh::active(ctx)?))?;
        None
    };
    ledger.queued += workflows.len();
    let mut pending = Pending {
        #[cfg(test)]
        interrupt_after_capture: false,
        binding,
        origin,
        workflows,
        commit,
        received_ms: ctx.now_ms(),
        at: 0,
    };
    // The private merge publication will observe the default branch even
    // for repositories with no previous dispatch or workflow registry.
    let registry = ledger.registry.get_or_insert_with(|| Registry {
        epoch: policy.epoch,
        generation: 0,
        head: None,
        workflows: BTreeMap::new(),
    });
    // The approval names the current owner. A Cell that missed its restore
    // would pause this event and never publish the merge.
    if registry.epoch < policy.epoch {
        registry.published(policy.epoch, None);
    }
    ctx.put_document(STATE, &ledger)?;
    pending.arm(ctx, ctx.now_ms())
}

pub(super) fn next(ctx: &Transaction<'_>) -> Result<Option<(i64, Uuid)>> {
    Ok(ctx
        .documents_after(WAKE, None, 1)?
        .into_iter()
        .next()
        .map(|(_, value)| value))
}

pub(in crate::cells) fn due(ctx: &mut Transaction<'_>) -> Result<Option<push::Work>> {
    let Some((at, id)) = next(ctx)?.filter(|(at, _)| *at <= ctx.now_ms()) else {
        return Ok(None);
    };
    let mut pending = ctx
        .document::<Pending>(&key(id))?
        .filter(|p| p.at == at && p.binding.submission == id)
        .ok_or(Error::RequestConflict)?;
    pending.arm(ctx, ctx.now_ms().saturating_add(30_000))?;
    Ok(Some(push::Work::Pull(Box::new(pending))))
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Step {
    Prepare(String),
    Absent {
        commit: Option<String>,
        reason: Option<skips::Reason>,
        // The base and head that replaced the recorded comparison.
        moved: Option<(String, String)>,
    },
    Published {
        commit: String,
        transaction: String,
        parents: Option<gate::Parents>,
        plans: skips::Plans,
    },
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Resolve {
    pub event: Uuid,
    pub step: Step,
}

// The open pull request an event still describes. Title, label and review
// edits advance the version without changing what its run tests. They reserve
// no event of their own, so comparing versions here would drop the only run.
pub(super) fn subject(
    ctx: &Transaction<'_>,
    origin: &Origin,
    event: Uuid,
) -> Result<Option<PullRecord>> {
    if !queue::current(ctx, origin, event)? {
        return Ok(None);
    }
    Ok(load_pull(ctx, origin.number)?.filter(|p| {
        p.state == PullState::Open
            && p.merge_pending.is_none()
            && p.head_repository.is_none()
            && p.base_ref == origin.base_ref
            && p.head_ref == origin.head_ref
    }))
}

impl Pending {
    fn arm(&mut self, ctx: &Transaction<'_>, at: i64) -> Result<()> {
        let id = self.binding.submission;
        ctx.delete_document(&wake(self.at, id))?;
        self.at = at;
        ctx.put_document(&wake(at, id), &(at, id))?;
        ctx.put_document(&key(id), self)?;
        schedule(ctx)
    }

    // The workflows of this event that an approval still starts. An approval
    // for openings does not cover commits pushed later.
    fn approved(&self, ctx: &Transaction<'_>, moved: bool) -> Result<Workflows> {
        let Some(policy) = configured(ctx)?.filter(|policy| {
            policy.epoch == self.binding.owner_epoch && policy.reference == self.origin.base_ref
        }) else {
            return Ok(Workflows::new());
        };
        let starts = |w: &Workflow| match &self.origin.activity {
            Activity::MergeGroup(_) => w.merge_group,
            Activity::Opened if !moved => w.on_pull_request,
            _ => w.include_updates,
        };
        Ok(policy.select(ctx.now_ms(), |w| {
            self.workflows.contains(&w.path) && starts(w)
        }))
    }

    // A push can settle after an event read its tips and before the event was
    // recorded. Nothing else tests the tips that its worker finds, so ending
    // the newest event here would leave the pull request without a result.
    fn retarget(&mut self, ctx: &Transaction<'_>, (base, head): (String, String)) -> Result<bool> {
        let covered = self.approved(ctx, head != self.origin.head_oid)?;
        if self.commit.is_some() || base == head || covered.is_empty() || !self.current(ctx)? {
            return Ok(false);
        }
        give_back(ctx, self.workflows.len() - covered.len())?;
        self.workflows = covered;
        self.origin.base_oid = base;
        self.origin.head_oid = head;
        self.origin.transaction = None;
        self.received_ms = ctx.now_ms();
        // A running base sweep need not reserve this comparison again.
        let newest = (self.binding.submission, refresh::active(ctx)?);
        ctx.put_document(&latest(self.origin.number), &newest)?;
        self.arm(ctx, ctx.now_ms())?;
        Ok(true)
    }

    fn current(&self, ctx: &Transaction<'_>) -> Result<bool> {
        let origin = &self.origin;
        Ok(!self.approved(ctx, false)?.is_empty()
            && !super::super::settings::archived(ctx)?
            && origin.policy_revision == gate::revision(ctx)?
            && subject(ctx, origin, self.binding.submission)?.is_some())
    }

    // The workflows of the base commit, while it is the tip that Crab observed.
    fn identities(&self, ctx: &Transaction<'_>) -> Result<Option<BTreeMap<String, Uuid>>> {
        let base = (&self.origin.base_ref, &self.origin.base_oid);
        let registry = state(ctx)?.and_then(|s| s.registry).filter(|r| {
            let head = r.head.as_ref().map(|(name, oid)| (name, oid));
            r.epoch == self.binding.owner_epoch && head == Some(base)
        });
        Ok(registry.map(|r| r.workflows))
    }

    // Records why these workflows start no run.
    fn skip(
        &self,
        ctx: &Transaction<'_>,
        refused: BTreeMap<String, Option<skips::Reason>>,
    ) -> Result<()> {
        let Binding {
            submission,
            owner_epoch,
            ..
        } = self.binding;
        // A late worker must not hide the reason of the event that replaced it.
        if !queue::current(ctx, &self.origin, submission)? {
            return Ok(());
        }
        let approved = self.approved(ctx, false)?;
        let archived = super::super::settings::archived(ctx)?;
        let mut reasons = BTreeMap::new();
        for (path, reason) in refused {
            let refusal = if approved.contains(&path) {
                archived.then_some(skips::Reason::Archived)
            } else {
                Some(skips::Reason::Unapproved)
            };
            if let Some(reason) = reason.or(refusal) {
                reasons.insert(path, reason);
            } else if self.origin.group().is_none() {
                // A pending merge or a new policy revision stopped the event.
                // Whatever follows them must find that this pull request has
                // no result.
                ctx.delete_document(&latest(self.origin.number))?;
            }
        }
        self.origin.skip(ctx, submission, owner_epoch, reasons)
    }
}

impl Mutation for Resolve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6113;
    type Input = Self;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<bool>> {
        let id = input.event;
        let Some(mut pending) = ctx.document::<Pending>(&key(id))? else {
            return Ok(MutationResult::Success(false));
        };
        match input.step {
            Step::Prepare(commit) => {
                if pending.commit.as_ref().is_some_and(|c| *c != commit) {
                    return Ok(MutationResult::Success(false));
                }
                // Freeze the exact generated SHA before Git can write anything.
                // Recovery can find its receipt even after both branches move.
                pending.commit = Some(commit);
                ctx.put_document(&key(id), &pending)?;
                return Ok(MutationResult::Success(pending.current(ctx)?));
            }
            Step::Absent {
                commit,
                reason,
                moved,
            } => {
                // An unprepared worker may lose a race to the plan lease holder.
                if pending.commit != commit {
                    return Ok(MutationResult::Success(false));
                }
                if let Some(tips) = moved
                    && pending.retarget(ctx, tips)?
                {
                    return Ok(MutationResult::Success(false));
                }
                let paths = pending.workflows.iter().cloned();
                pending.skip(ctx, paths.map(|path| (path, reason.clone())).collect())?;
                give_back(ctx, pending.workflows.len())?;
            }
            Step::Published {
                commit,
                transaction,
                parents,
                mut plans,
            } => {
                if pending.commit.as_ref() != Some(&commit)
                    || blake3::Hash::from_hex(&transaction).is_err()
                {
                    return Err(Error::RequestConflict);
                }
                pending.origin.parents = parents;
                // A comparison that has moved since starts nothing. A workflow
                // that could not run anyway still says why.
                let current = pending.current(ctx)?;
                let identities = pending.identities(ctx)?.filter(|_| current);
                if identities.is_none() {
                    plans.retain(|_, plan| plan.is_err());
                }
                // The message of a test merge says nothing about the change.
                if pending.origin.group().is_none()
                    && let Some(pull) = load_pull(ctx, pending.origin.number)?
                {
                    let planned = plans.values_mut().flatten();
                    for revision in planned.filter_map(|p| p.revision.as_mut()) {
                        revision.title.clone_from(&pull.title);
                    }
                }
                // Every run of the event tests this merge. Its ref goes with
                // the last of them, and at once if there is none.
                let root = lines::Root::source(&pending.binding, &commit);
                let line = lines::keep(ctx, root, &transaction)?;
                let event = Event {
                    binding: &pending.binding,
                    commit: &commit,
                    transaction: &transaction,
                    reference: pending.origin.reference(),
                    trigger: Trigger::Pull(pending.origin.clone(), pending.received_ms),
                    lines: &[line],
                };
                let identities = identities.unwrap_or_default();
                let refused = event.start(ctx, &pending.workflows, &identities, plans)?;
                pending.skip(ctx, refused)?;
                lines::leave(ctx, line)?;
            }
        }
        ctx.delete_document(&wake(pending.at, id))?;
        ctx.delete_document(&key(id))?;
        schedule(ctx)?;
        Ok(MutationResult::Success(false))
    }
}
