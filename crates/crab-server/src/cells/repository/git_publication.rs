use crab_coordination::write_coordinator::CoordinatedCapsulePublication;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

use super::git_log::Authority;
use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, Transaction},
};

const CLEANUP: &str = "git/publication/cleanup";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Cleanup {
    pub(crate) attempt: Uuid,
    pub(crate) epoch: u64,
}

const RECENT: &str = "git/publication/recent";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct PolicyVersion {
    pub(crate) protections: u64,
    pub(crate) rulesets: u64,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Admission {
    pub(crate) epoch: u64,
    pub(crate) pending: bool,
    pub(crate) cleanup: Option<Cleanup>,
    pub(crate) protections: Option<super::BranchProtectionSettings>,
    pub(crate) rulesets: super::rulesets::Rulesets,
    pub(crate) auto_merge: bool,
    pub(crate) recent: Vec<String>,
    pub(crate) actions: Interest,
}

/// What Actions needs from the next publication.
#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Interest {
    /// The branches whose previous tip a rewrite or a deletion must keep.
    pub(crate) held: Vec<String>,
    /// Whether to compare the workflow files of the default branch.
    pub(crate) workflows: bool,
}

pub(crate) struct Admit;

impl Read for Admit {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 515;
    type Input = ();
    type Output = Admission;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        let (protections, rulesets) = super::rulesets::GetRefPolicy::execute(context, ())?;
        let decisions = pending(context)?;
        Ok(Admission {
            epoch: context.owner_epoch()?,
            pending: !decisions.is_empty(),
            actions: interest(context, &decisions)?,
            cleanup: context.document(CLEANUP)?,
            protections,
            rulesets,
            auto_merge: super::settings::merge_methods::load(context)?.auto_merge,
            recent: context.document(RECENT)?.unwrap_or_default(),
        })
    }
}

// Only select candidates for verified origin reads. Recovery may have used
// another activation, and a stale or missing hint cannot make a ref visible.
fn remember(context: &Transaction<'_>, id: String) -> Result<()> {
    let mut recent: Vec<String> = context.document(RECENT)?.unwrap_or_default();
    recent.retain(|old| old != &id);
    recent.insert(0, id);
    recent.truncate(64);
    context.put_document(RECENT, &recent)
}

const PENDING: &str = "git/publication/pending";
const PENDING_ROOT: &str = "git/publication/pending-root";
const LAST_REPLACED_ROOT: &str = "git/publication/last-replaced-root";
const BILLING_SEQUENCE: &str = "git/publication/billing-sequence";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    pub(crate) attempt: Uuid,
    pub(crate) epoch: u64,
    pub(crate) placement: u64,
    pub(crate) update: Update,
    pub(crate) materialized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) policy: Option<PolicyVersion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) push: Option<Box<super::actions::push::Push>>,
    /// The private roots of previous tips, by the branch that had them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) kept: BTreeMap<String, super::actions::lines::Root>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) billing_owner: Option<BillingOwner>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) billing_acknowledged_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) billing_sequence: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) billing_activation: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct BillingOwner {
    pub(crate) organization: Uuid,
    pub(crate) ownership_epoch: u32,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BillingCommit {
    pub(crate) owner: BillingOwner,
    pub(crate) placement: u64,
    pub(crate) acknowledged_at_ms: i64,
    pub(crate) sequence: i64,
    pub(crate) capsule: CoordinatedCapsulePublication,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) activation: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Update {
    Capsule(CoordinatedCapsulePublication),
    Head(Head),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Head {
    pub(crate) expected: String,
    pub(crate) branch: String,
    pub(crate) oid: String,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct Events {
    pub(crate) push: Option<Box<super::actions::push::Push>>,
    pub(crate) observed: Observed,
}

/// Ref protections and Actions observations. The Cell saves only what
/// the completion needs, outside of the decision.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observed {
    // Includes deletions and updates for repositories without Actions.
    pub(crate) tag_edits: Vec<super::releases::protection::TagEdit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) tags: Vec<super::actions::push::Push>,
    pub(crate) pulls: Option<super::actions::refresh::Changes>,
    pub(crate) continuity: Option<super::actions::publication::Continuity>,
}

pub(crate) struct Decide;

impl Mutation for Decide {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 490;
    type Input = (Option<Authority>, Decision, Observed);
    type Output = bool;

    fn execute(
        context: &mut Transaction<'_>,
        (granted, decision, observed): Self::Input,
    ) -> Result<MutationResult<bool>> {
        decide(context, granted, vec![decision], vec![observed], Vec::new())
    }
}

pub(crate) const MAX_BATCH: usize = crab_metadata::capsule_protocol::MAX_CAPSULE_GROUP_SIZE;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Member {
    pub(crate) hints: Hints,
    pub(crate) transaction: crab_metadata::capsule_protocol::CapsuleTransaction,
    pub(crate) decision: Decision,
    pub(crate) observed: Observed,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Hints {
    pub(crate) recent: Option<super::recent_pushes::RecordInput>,
    pub(crate) attribution: Option<super::push_attribution::Attribution>,
}

impl Hints {
    /// Whether every hint names branches that the planned `transaction` moves.
    pub(super) fn describe(
        &self,
        transaction: &crab_metadata::capsule_protocol::CapsuleTransaction,
    ) -> bool {
        let (Some(plan), Ok(id)) = (transaction.plan_id(), transaction.id()) else {
            return false;
        };
        // A transaction keeps its edits in the order of their names.
        let edits = transaction.edits();
        let tip = |name: &str| {
            let edit = edits.binary_search_by(|edit| edit.ref_name().cmp(name));
            edits[edit.ok()?].new_oid()
        };
        self.attribution.as_ref().is_none_or(|hint| {
            let mut branches = hint.predecessors.keys();
            hint.publication.transaction == id && branches.all(|name| tip(name).is_some())
        }) && self.recent.as_ref().is_none_or(|hint| {
            let mut branches = hint.intent.branches.iter();
            hint.intent.plan == plan
                && branches.all(|branch| tip(&branch.name) == Some(branch.oid.as_str()))
        })
    }

    /// Apply the advisory indexes of a publication that was accepted at `accepted_at`.
    /// Readers still require the visible transaction or receipt.
    pub(super) fn record(self, context: &mut Transaction<'_>, accepted_at: i64) {
        if let Some(recent) = self.recent
            && let Err(error) = super::recent_pushes::record(context, recent, accepted_at)
        {
            tracing::debug!(?error, "Recent push hint was not recorded");
        }
        if let Some(attribution) = self.attribution
            && let Err(error) = super::push_attribution::Record::execute(context, attribution)
        {
            tracing::warn!(?error, "Git push attribution was not recorded");
        }
    }
}

pub(crate) struct DecideBatch;

impl Mutation for DecideBatch {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 513;
    type Input = (Option<Authority>, Vec<Member>);
    type Output = bool;

    fn execute(
        context: &mut Transaction<'_>,
        (granted, batch): Self::Input,
    ) -> Result<MutationResult<bool>> {
        if !(1..=MAX_BATCH).contains(&batch.len()) {
            return Err(Error::Invalid("invalid Git publication batch size"));
        }
        let mut plans = std::collections::BTreeSet::new();
        let mut attempts = std::collections::BTreeSet::new();
        let mut refs = std::collections::BTreeSet::new();
        for Member {
            transaction,
            decision,
            hints,
            ..
        } in &batch
        {
            let Update::Capsule(capsule) = &decision.update else {
                return Err(Error::Invalid("cannot batch HEAD changes"));
            };
            // The durable descriptor commits to these exact plan and branch
            // identities. Recovery extracts both from the immutable leaf.
            let ([edit], Some(plan)) = (transaction.edits(), transaction.plan_id()) else {
                return Err(Error::Invalid("expected a planned Git branch update"));
            };
            let reference = edit.ref_name();
            let transaction_id = transaction
                .id()
                .map_err(|_| Error::Invalid("invalid Git publication transaction"))?;
            if edit.expected_old().is_none()
                || edit.new_oid().is_none()
                || transaction.base_root_digest() != capsule.base_root_digest
                || transaction_id != capsule.transaction_id
                || !plans.insert(plan)
                || !reference.starts_with("refs/heads/")
                || crab_git::refname::validate_push_refname(reference).is_err()
                || !refs.insert(reference)
                || decision.epoch != batch[0].decision.epoch
                || decision.placement != batch[0].decision.placement
                || !decision.kept.is_empty()
                || decision.push.as_ref().is_some_and(|push| {
                    push.reference != reference || Some(push.commit.as_str()) != edit.new_oid()
                })
                || decision.billing_owner.is_some()
                || !attempts.insert(decision.attempt)
                || !hints.describe(transaction)
            {
                return Err(Error::Invalid("incompatible Git publication batch"));
            }
        }
        let batch = batch.into_iter();
        let (members, (observed, hints)) = batch
            .map(|member| (member.decision, (member.observed, member.hints)))
            .unzip();
        decide(context, granted, members, observed, hints)
    }
}

// Keep the on-disk singleton shape. A server without batch support fails
// closed on an outstanding group instead of retiring another member's pins.
#[derive(Deserialize)]
#[serde(untagged)]
enum Pending {
    Single(Box<Decision>),
    Batch(Vec<Decision>),
}

fn pending(context: &Transaction<'_>) -> Result<Vec<Decision>> {
    match context.document(PENDING)? {
        None => Ok(Vec::new()),
        Some(Pending::Single(decision)) => Ok(vec![*decision]),
        Some(Pending::Batch(batch)) if (2..=MAX_BATCH).contains(&batch.len()) => Ok(batch),
        Some(Pending::Batch(_)) => Err(Error::Invalid("invalid pending Git batch")),
    }
}

// Keep the persisted Decision unchanged. Only one publication can be
// pending, and tag updates never join a grouped branch publication.
const TAG_EVENTS: &str = "actions/v1/publication-tags";

fn tag_events(context: &Transaction<'_>) -> Result<Vec<super::actions::push::Push>> {
    Ok(context.document(TAG_EVENTS)?.unwrap_or_default())
}

// Recovery completes a pending push event only after its caller has read this.
fn interest(context: &Transaction<'_>, pending: &[Decision]) -> Result<Interest> {
    let mut held = super::actions::lines::held(context)?;
    let events = pending.iter().filter_map(|decision| decision.push.as_ref());
    held.extend(events.map(|push| push.reference.clone()));
    if !pending.is_empty() {
        held.extend(tag_events(context)?.into_iter().map(|push| push.reference));
    }
    let workflows = super::actions::publication::tracked(context)?;
    Ok(Interest { held, workflows })
}

fn save(context: &Transaction<'_>, members: &[Decision]) -> Result<()> {
    match members {
        [] => context.delete_document(PENDING).map(drop),
        [one] => context.put_document(PENDING, one),
        _ => context.put_document(PENDING, &members),
    }
}

// The decision fences recovery until its publication is complete. Release it
// and hand its events to Actions in one command, or a crash could lose them.
fn release(context: &mut Transaction<'_>, members: Vec<Decision>) -> Result<()> {
    use super::actions::{lines, publication, push, refresh};
    if let Some(first) = members.first() {
        // The events below need the head that this publication made current.
        publication::completed(context, first.attempt)?;
    }
    for member in members {
        let Update::Capsule(capsule) = member.update else {
            continue;
        };
        let transaction = capsule.transaction_id;
        refresh::published(context, member.attempt, &transaction)?;
        // Earlier events rely on the replaced tip. The new one starts another
        // line and only compares with that tip.
        let closed = lines::close(context, &transaction, member.kept)?;
        let tags = tag_events(context)?;
        if !tags.is_empty() {
            for tag in tags {
                push::published(context, tag, transaction.clone(), false, &closed)?;
            }
            context.delete_document(TAG_EVENTS)?;
        }
        if let Some(event) = member.push {
            push::published(context, *event, transaction, false, &closed)?;
        }
        for line in closed.into_values() {
            lines::leave(context, line)?;
        }
    }
    save(context, &[])
}

/// Whether a publication that writes the origin directly still holds the repository.
pub(super) fn undecided(context: &Transaction<'_>) -> Result<bool> {
    Ok(!pending(context)?.is_empty()
        || context.document::<RootReservation>(PENDING_ROOT)?.is_some())
}

/// Policy that a queued owner must have evaluated. Archived repositories have none.
pub(super) fn current_policy(context: &mut Transaction<'_>) -> Result<Option<PolicyVersion>> {
    let (protections, rulesets) = super::rulesets::GetRefPolicy::execute(context, ())?;
    let current = PolicyVersion {
        protections: protections.map_or(0, |p| p.version),
        rulesets: rulesets.version,
    };
    Ok((!super::settings::archived(context)?).then_some(current))
}

fn decide(
    context: &mut Transaction<'_>,
    granted: Option<Authority>,
    members: Vec<Decision>,
    observed: Vec<Observed>,
    hints: Vec<Hints>,
) -> Result<MutationResult<bool>> {
    for decision in &members {
        if decision.attempt.is_nil()
            || decision.placement == 0
            || decision.materialized
            || decision.billing_acknowledged_at_ms.is_some()
            || decision.billing_sequence.is_some()
            || decision.billing_activation.is_some()
            || decision
                .billing_owner
                .is_some_and(|owner| owner.organization.is_nil())
            || matches!(&decision.update, Update::Capsule(capsule) if capsule.run_size == 0)
        {
            return Err(Error::Invalid("invalid Git publication decision"));
        }
    }
    if context.owner_epoch()? != members[0].epoch
        || context.document::<RootReservation>(PENDING_ROOT)?.is_some()
    {
        return Ok(MutationResult::Rejected(false));
    }
    let existing = pending(context)?;
    if !existing.is_empty() {
        return Ok(if existing == members {
            MutationResult::Success(true)
        } else {
            MutationResult::Rejected(false)
        });
    }
    // A queued owner may only commit the exact policy it evaluated. Receipt
    // replay above must still finish if the repository has since been archived.
    for update in &observed {
        for edit in &update.tag_edits {
            if !super::releases::protection::permits(
                context,
                &edit.tag,
                edit.publication.as_ref(),
                true,
            )? {
                return Ok(MutationResult::Rejected(false));
            }
        }
    }
    if members.iter().any(|m| m.policy.is_some()) {
        let current = current_policy(context)?;
        if current.is_none() || members.iter().any(|m| m.policy != current) {
            return Ok(MutationResult::Rejected(false));
        }
    }
    // The origin must show every accepted entry before a direct write builds
    // on it. This also makes a late append from the owner's session fail.
    if !super::git_log::settle(context)? {
        return Ok(MutationResult::Rejected(false));
    }
    // One native output gate covers every prepared capsule. Provider writes
    // that make refs visible are forbidden until the command succeeds.
    let mut continuity = Vec::new();
    for (decision, observed) in members.iter().zip(observed) {
        let capsule = matches!(decision.update, Update::Capsule(_));
        if !capsule && (decision.push.is_some() || !decision.kept.is_empty()) {
            return Err(Error::RequestConflict);
        }
        if let Some(push) = &decision.push
            && !super::actions::push::reserve(context, push)?
        {
            return Ok(MutationResult::Rejected(false));
        }
        if !observed.tags.is_empty() {
            if !capsule || members.len() != 1 || observed.tags.len() > 3 {
                return Err(Error::RequestConflict);
            }
            for tag in &observed.tags {
                if !super::actions::push::reserve(context, tag)? {
                    return Ok(MutationResult::Rejected(false));
                }
            }
            context.put_document(TAG_EVENTS, &observed.tags)?;
        }
        if let Some(changes) = observed.pulls.filter(|_| capsule) {
            super::actions::refresh::capture(context, decision.attempt, changes)?;
        }
        continuity.push(observed.continuity);
    }
    super::actions::publication::decided(context, members[0].attempt, &continuity)?;
    save(context, &members)?;
    let accepted_at = context.now_ms();
    for hint in hints {
        hint.record(context, accepted_at);
    }
    // Everything above took time too, and only the commit makes it count.
    if granted.is_some_and(|granted| !granted.is_current()) {
        return Ok(MutationResult::Rejected(false));
    }
    Ok(MutationResult::Success(true))
}

fn activation(members: &[Decision]) -> Result<String> {
    let capsules = members
        .iter()
        .map(|m| match &m.update {
            Update::Capsule(capsule) => Ok(capsule.clone()),
            Update::Head(_) => Err(Error::Invalid("expected Git capsule decision")),
        })
        .collect::<Result<Vec<_>>>()?;
    match capsules.as_slice() {
        [only] => Ok(only.activation_id.clone()),
        _ => crab_write::capsule_protocol::group_activation_id(&capsules)
            .map_err(|_| Error::Invalid("invalid Git group activation")),
    }
}

pub(crate) struct Finish;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Completion {
    Published {
        attempts: Vec<Uuid>,
        retired: Option<Uuid>,
    },
    Materialized(Uuid),
    Repaired {
        attempt: Uuid,
        activation: String,
    },
    PinsRetired(Uuid),
    GroupMaterialized(Vec<Uuid>),
    GroupPinsRetired(Vec<Uuid>),
}

impl Mutation for Finish {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 491;
    type Input = Completion;
    type Output = Option<BillingCommit>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Completion,
    ) -> Result<MutationResult<Self::Output>> {
        let mut members = pending(context)?;
        // A group must stay intact for recovery, even after some pins retire.
        // Stale completions cannot advance a different decision.
        let retire = matches!(&input, Completion::GroupPinsRetired(_));
        let (attempt, repaired_activation) = match input {
            Completion::Published { attempts, retired } => {
                let Some(first) = members.first() else {
                    return Err(Error::Invalid("no pending Git decision"));
                };
                if !members.iter().map(|m| m.attempt).eq(attempts)
                    || members
                        .iter()
                        .any(|m| m.billing_owner.is_some() || m.materialized)
                {
                    return Err(Error::Invalid("mismatched Git publication completion"));
                }
                // Never overwrite the only durable cleanup identity until a
                // publisher has confirmed both deletes. A stale acknowledgement
                // leaves the full pending decision for ordinary recovery.
                if context.document::<Cleanup>(CLEANUP)?.map(|c| c.attempt) != retired {
                    return Err(Error::Invalid("unconfirmed Git publication cleanup"));
                }
                remember(context, activation(&members)?)?;
                context.put_document(
                    CLEANUP,
                    &Cleanup {
                        attempt: first.attempt,
                        epoch: first.epoch,
                    },
                )?;
                release(context, members)?;
                return Ok(MutationResult::Success(None));
            }
            Completion::GroupMaterialized(ids) | Completion::GroupPinsRetired(ids) => {
                if members.len() > 1
                    && members.iter().map(|m| m.attempt).eq(ids)
                    && members.iter().all(|m| {
                        m.billing_owner.is_none() && matches!(m.update, Update::Capsule(_))
                    })
                {
                    if !retire {
                        remember(context, activation(&members)?)?;
                        for member in &mut members {
                            member.materialized = true;
                        }
                        save(context, &members)?;
                    } else if members.iter().all(|m| m.materialized) {
                        release(context, members)?;
                    }
                }
                return Ok(MutationResult::Success(None));
            }
            _ if members.len() > 1 => return Ok(MutationResult::Success(None)),
            Completion::Materialized(attempt) => (attempt, None),
            Completion::Repaired {
                attempt,
                activation,
            } => (attempt, Some(activation)),
            Completion::PinsRetired(attempt) => {
                if members
                    .iter()
                    .any(|m| m.attempt == attempt && m.materialized)
                {
                    release(context, members)?;
                }
                return Ok(MutationResult::Success(None));
            }
        };
        let Some(index) = members.iter().position(|p| p.attempt == attempt) else {
            return Ok(MutationResult::Success(None));
        };
        let pending = &mut members[index];
        // Persist visibility proof before touching retention. Recovery can
        // then finish cleaning pins even if the committed run was compacted.
        if !pending.materialized {
            pending.materialized = true;
            if pending.policy.is_some()
                && let Update::Capsule(capsule) = &pending.update
            {
                remember(
                    context,
                    repaired_activation
                        .clone()
                        .unwrap_or_else(|| capsule.activation_id.clone()),
                )?;
            }
            if pending.billing_owner.is_some()
                && let Update::Capsule(capsule) = &pending.update
            {
                let activation =
                    repaired_activation.unwrap_or_else(|| capsule.activation_id.clone());
                crab_metadata::capsule_protocol::CapsuleTransactionRecord::preparing(
                    activation.clone(),
                    capsule.transaction_id.clone(),
                )
                .map_err(|_| Error::Invalid("invalid Git publication activation"))?;
                let sequence = context
                    .document::<i64>(BILLING_SEQUENCE)?
                    .unwrap_or(0)
                    .checked_add(1)
                    .ok_or(Error::Invalid("Git billing source sequence overflowed"))?;
                context.put_document(BILLING_SEQUENCE, &sequence)?;
                pending.billing_sequence = Some(sequence);
                pending.billing_acknowledged_at_ms = Some(context.now_ms());
                pending.billing_activation = Some(activation);
            }
            save(context, &members)?;
        } else if let (Some(repaired), Some(saved)) =
            (&repaired_activation, &pending.billing_activation)
            && repaired != saved
        {
            return Err(Error::Invalid(
                "Git publication activation changed after acknowledgement",
            ));
        }
        let pending = members.swap_remove(index);
        if let (Some(owner), Some(acknowledged_at_ms), Some(sequence), Update::Capsule(capsule)) = (
            pending.billing_owner,
            pending.billing_acknowledged_at_ms,
            pending.billing_sequence,
            pending.update,
        ) {
            return Ok(MutationResult::Success(Some(BillingCommit {
                owner,
                placement: pending.placement,
                acknowledged_at_ms,
                sequence,
                capsule,
                activation: pending.billing_activation,
            })));
        }
        Ok(MutationResult::Success(None))
    }
}

pub(crate) struct Get;

impl Read for Get {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 492;
    type Input = ();
    type Output = Option<Decision>;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Option<Decision>> {
        Ok(pending(context)?.into_iter().next())
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Recovery {
    pub(crate) pending: Vec<Decision>,
    pub(crate) cleanup: Option<Cleanup>,
    pub(crate) actions: Interest,
}

pub(crate) struct GetPending;

impl Read for GetPending {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 514;
    type Input = ();
    type Output = Recovery;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        let pending = pending(context)?;
        Ok(Recovery {
            actions: interest(context, &pending)?,
            pending,
            cleanup: context.document(CLEANUP)?,
        })
    }
}

pub(crate) struct BillingPosition;

impl Read for BillingPosition {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 507;
    type Input = ();
    type Output = Option<i64>;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        // Native visibility can precede receipt acknowledgement, including when
        // recovery has to finish a prepared activation on another replica.
        if context.document::<Pending>(PENDING)?.is_some()
            || context.document::<RootReservation>(PENDING_ROOT)?.is_some()
        {
            return Ok(None);
        }
        Ok(Some(
            context.document::<i64>(BILLING_SEQUENCE)?.unwrap_or(0),
        ))
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RootChange {
    pub(crate) owner: BillingOwner,
    pub(crate) placement: i64,
    pub(crate) before_digest: String,
    pub(crate) after_digest: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RootReservation {
    pub(crate) attempt: Uuid,
    pub(crate) change: RootChange,
    pub(crate) sequence: i64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RootRequest {
    pub(crate) attempt: Uuid,
    pub(crate) change: RootChange,
}

pub(crate) struct ReserveRoot;

impl Mutation for ReserveRoot {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 508;
    type Input = RootRequest;
    type Output = Option<RootReservation>;

    fn execute(
        context: &mut Transaction<'_>,
        input: RootRequest,
    ) -> Result<MutationResult<Self::Output>> {
        let digest = |value: &str| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        };
        let RootRequest { attempt, change } = input;
        if attempt.is_nil()
            || change.owner.organization.is_nil()
            || change.placement <= 0
            || !digest(&change.before_digest)
            || !digest(&change.after_digest)
            || change.before_digest == change.after_digest
        {
            return Err(Error::Invalid("invalid Git billing root reservation"));
        }
        if let Some(pending) = context.document::<RootReservation>(PENDING_ROOT)? {
            return Ok(if pending.change == change {
                MutationResult::Success(Some(pending))
            } else {
                MutationResult::Rejected(None)
            });
        }
        // Maintenance can finish preparing a competing checkpoint just after
        // recovery releases the winner. Its stale CAS would strand a new reservation.
        if context.document::<Pending>(PENDING)?.is_some()
            || context.document::<String>(LAST_REPLACED_ROOT)?.as_ref()
                == Some(&change.before_digest)
        {
            return Ok(MutationResult::Rejected(None));
        }
        // The checkpoint CAS and Git activation have independent storage keys.
        // Their native decisions must share an authority to order both effects.
        let pending = RootReservation {
            attempt,
            change,
            sequence: context.document::<i64>(BILLING_SEQUENCE)?.unwrap_or(0),
        };
        context.put_document(PENDING_ROOT, &pending)?;
        Ok(MutationResult::Success(Some(pending)))
    }
}

pub(crate) struct ReservedRoot;

impl Read for ReservedRoot {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 509;
    type Input = ();
    type Output = Option<RootReservation>;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        context.document(PENDING_ROOT)
    }
}

pub(crate) struct ReleaseRoot;

impl Mutation for ReleaseRoot {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 510;
    type Input = (RootReservation, bool);
    type Output = ();

    fn execute(
        context: &mut Transaction<'_>,
        (reservation, confirmed): Self::Input,
    ) -> Result<MutationResult<()>> {
        if context.document::<RootReservation>(PENDING_ROOT)?.as_ref() == Some(&reservation) {
            // A superseded CAS may leave the same bytes under a new provider token.
            // Only a confirmed transition proves the predecessor was replaced.
            if confirmed {
                context.put_document(LAST_REPLACED_ROOT, &reservation.change.before_digest)?;
            }
            context.delete_document(PENDING_ROOT)?;
        }
        Ok(MutationResult::Success(()))
    }
}
