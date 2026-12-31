use super::*;
use crate::cells::organization::teams::sync::{Binding, SyncAction, SyncInput, SyncOutcome};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Progress {
    pub outcome: SyncOutcome,
    pub next: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonDecision {
    pub actor: Uuid,
    pub before: Option<Member>,
    pub after: Option<Member>,
    pub desired: bool,
    pub source_epoch: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    pub organization: Uuid,
    pub input: SyncInput,
    pub digest: String,
    pub previous_generation: Option<Uuid>,
    pub people: Vec<PersonDecision>,
    pub next: Option<Uuid>,
}

impl Decision {
    pub(crate) fn departing(&self) -> impl Iterator<Item = &PersonDecision> {
        self.people.iter().filter(|person| {
            person.before.as_ref().is_some_and(|value| value.active)
                && person.after.as_ref().is_some_and(|value| !value.active)
        })
    }

    pub(crate) fn valid(&self) -> bool {
        let input = &self.input;
        let desired: BTreeSet<_> = input.members.iter().copied().collect();
        if self.organization.is_nil()
            || input.team.is_nil()
            || input.binding.group.is_nil()
            || input.binding.generation.is_nil()
            || !(1..=MAX_VERSION).contains(&input.binding.revision)
            || !input.origin.valid(input.action)
            || input.after == Some(Uuid::nil())
            || self
                .previous_generation
                .is_some_and(|id| id.is_nil() || id == input.binding.generation)
            || self.people.len() > MAX_DEPARTURE_MEMBERS
            || desired.len() != input.members.len()
            || desired.len() > teams::sync::MAX_GROUP_MEMBERS
            || desired.contains(&Uuid::nil())
            || matches!(input.action, SyncAction::Unlink { .. } | SyncAction::Retire)
                && !desired.is_empty()
            || encode(self).is_err()
            || !encode(input)
                .is_ok_and(|bytes| blake3::hash(&bytes).to_hex().as_str() == self.digest)
        {
            return false;
        }
        if let SyncAction::Link { actor, version } | SyncAction::Unlink { actor, version } =
            input.action
            && (actor.is_nil() || !(1..=MAX_VERSION).contains(&version))
        {
            return false;
        }
        let mut after = input.after.unwrap_or_default();
        for person in &self.people {
            if person.actor <= after || person.desired != desired.contains(&person.actor) {
                return false;
            }
            after = person.actor;
            for value in [&person.before, &person.after].into_iter().flatten() {
                if value.actor != person.actor || !(1..=MAX_VERSION).contains(&value.version) {
                    return false;
                }
            }
            let transition = match (&person.before, &person.after) {
                (None, None) => true,
                (None, Some(value)) => {
                    value.active
                        && value.role == Role::Member
                        && value.version == 1
                        && input.binding.enrollment == Enrollment::EnrollMembers
                        && person.desired
                }
                (Some(before), Some(value)) if before == value => true,
                (Some(before), Some(value)) => {
                    before.version.checked_add(1) == Some(value.version)
                        && before.active != value.active
                        && if value.active {
                            value.role == Role::Member
                                && person.desired
                                && input.binding.enrollment == Enrollment::EnrollMembers
                        } else {
                            before.role != Role::Owner && value.role == before.role
                        }
                }
                _ => false,
            };
            if !transition {
                return false;
            }
            let epoch_required =
                person.desired && person.after.as_ref().is_some_and(|value| value.active);
            if person.source_epoch.is_some() != epoch_required
                || person.source_epoch.is_some_and(|epoch| {
                    epoch == 0
                        || person
                            .after
                            .as_ref()
                            .is_none_or(|value| epoch > value.version)
                })
            {
                return false;
            }
        }
        self.next.is_none()
            || self.people.len() == MAX_DEPARTURE_MEMBERS
                && self.next == self.people.last().map(|person| person.actor)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "state",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum CheckOutcome {
    Ready(Box<Decision>),
    Applied(Progress),
    Stale,
    Missing,
}

pub(crate) struct Check;

impl Read for Check {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 112;
    type Input = SyncInput;
    type Output = CheckOutcome;

    fn execute(context: &mut Transaction<'_>, input: SyncInput) -> Result<CheckOutcome> {
        check(context, input)
    }
}

pub(crate) struct Finalize;

impl Mutation for Finalize {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 113;
    type Input = Decision;
    type Output = Progress;

    fn execute(context: &mut Transaction<'_>, input: Decision) -> Result<MutationResult<Progress>> {
        Ok(MutationResult::Success(finalize(context, input)?))
    }
}

pub(in crate::cells::organization) struct BindingRow {
    pub binding: Binding,
    pub applied_revision: Option<u64>,
    revision: Option<u64>,
    digest: Option<Vec<u8>>,
    cursor: Option<Uuid>,
    previous: Option<Uuid>,
}

pub(super) fn current(context: &Transaction<'_>, team: Uuid) -> Result<Option<BindingRow>> {
    let rows = context.query("SELECT binding,applied_revision,pending_revision,pending_digest,cursor,previous_generation FROM organization_membership_bindings WHERE team=? AND active=1", &[blob(team)])?;
    rows.rows
        .first()
        .map(|row| {
            let [
                SqlValue::Blob(bytes),
                applied,
                revision,
                digest,
                cursor,
                previous,
            ] = row.as_slice()
            else {
                return Err(Error::Invalid("membership binding is invalid"));
            };
            Ok(BindingRow {
                binding: serde_json::from_slice(bytes)?,
                applied_revision: optional_uint(applied)?,
                revision: optional_uint(revision)?,
                digest: match digest {
                    SqlValue::Null => None,
                    SqlValue::Blob(value) => Some(value.clone()),
                    _ => return Err(Error::Invalid("membership projection digest is invalid")),
                },
                cursor: optional_uuid(cursor)?,
                previous: optional_uuid(previous)?,
            })
        })
        .transpose()
}

fn optional_uint(value: &SqlValue) -> Result<Option<u64>> {
    match value {
        SqlValue::Null => Ok(None),
        value => Ok(Some(uint(value)?)),
    }
}

fn optional_uuid(value: &SqlValue) -> Result<Option<Uuid>> {
    match value {
        SqlValue::Null => Ok(None),
        value => Ok(Some(uuid(value)?)),
    }
}

pub(super) fn generation_team(context: &Transaction<'_>, generation: Uuid) -> Result<Uuid> {
    let rows = context.query(
        "SELECT team FROM organization_membership_bindings WHERE generation=?",
        &[blob(generation)],
    )?;
    let Some([team]) = rows.rows.first().map(Vec::as_slice) else {
        return Err(Error::Invalid("membership source generation is missing"));
    };
    uuid(team)
}

pub(super) fn prepare_binding(
    context: &Transaction<'_>,
    team: Uuid,
    binding: &Binding,
) -> Result<()> {
    actor(team)?;
    actor(binding.group)?;
    actor(binding.generation)?;
    if binding.revision == 0
        || binding.revision > MAX_VERSION
        || binding.enrollment != Enrollment::ExistingMembers
    {
        return Err(Error::Invalid("legacy membership binding is invalid"));
    }
    let active = teams::team(context, team)?.is_some();
    context.query("INSERT INTO organization_membership_bindings(generation,team,active,enrollment,binding,applied_revision) VALUES (?,?,?,0,?,?)", &[blob(binding.generation), blob(team), SqlValue::Integer(i64::from(active)), SqlValue::Blob(encode(binding)?), integer(binding.revision)?])?;
    Ok(())
}

fn receipt(
    context: &Transaction<'_>,
    input: &SyncInput,
    digest: &blake3::Hash,
) -> Result<Option<(Progress, Vec<u8>)>> {
    let rows = context.query("SELECT digest,decision_digest,outcome FROM organization_membership_projection_receipts WHERE generation=? AND revision=? AND cursor=?", &[blob(input.binding.generation), integer(input.binding.revision)?, blob(input.after.unwrap_or_default())])?;
    let Some(row) = rows.rows.first() else {
        return Ok(None);
    };
    let [
        SqlValue::Blob(saved),
        SqlValue::Blob(decision_digest),
        SqlValue::Blob(outcome),
    ] = row.as_slice()
    else {
        return Err(Error::Invalid("membership projection receipt is invalid"));
    };
    if saved.as_slice() != digest.as_bytes() {
        return Err(Error::Invalid("membership projection identity was reused"));
    }
    Ok(Some((
        serde_json::from_slice(outcome)?,
        decision_digest.clone(),
    )))
}

pub(crate) fn core_digest(input: &SyncInput) -> Result<blake3::Hash> {
    let mut value = input.clone();
    value.after = None;
    Ok(blake3::hash(&encode(&value)?))
}

pub(super) fn check(context: &Transaction<'_>, input: SyncInput) -> Result<CheckOutcome> {
    ensure_ready(context)?;
    let people: BTreeSet<_> = input.members.iter().copied().collect();
    if input.members.len() > teams::sync::MAX_GROUP_MEMBERS
        || people.len() != input.members.len()
        || people.contains(&Uuid::nil())
        || input.team.is_nil()
        || input.binding.group.is_nil()
        || input.binding.generation.is_nil()
        || !(1..=MAX_VERSION).contains(&input.binding.revision)
        || input.after == Some(Uuid::nil())
    {
        return Err(Error::Invalid("membership projection input is invalid"));
    }
    if matches!(input.action, SyncAction::Unlink { .. } | SyncAction::Retire)
        && !input.members.is_empty()
    {
        return Err(Error::Invalid("unlink projection must clear its roster"));
    }
    let digest = blake3::hash(&encode(&input)?);
    if let Some((progress, _)) = receipt(context, &input, &digest)? {
        return Ok(CheckOutcome::Applied(progress));
    }
    if !super::consent::check(context, &input)? {
        return Ok(CheckOutcome::Stale);
    }
    let Some(team) = teams::team(context, input.team)? else {
        return Ok(CheckOutcome::Missing);
    };
    next_version(team.version)?;
    let current = current(context, input.team)?;
    let matching = current.as_ref().is_some_and(|row| {
        row.binding.generation == input.binding.generation
            && row.binding.group == input.binding.group
            && row.binding.enrollment == input.binding.enrollment
    });
    let core = core_digest(&input)?;
    let continuing = current.as_ref().is_some_and(|row| {
        matching
            && row.revision == Some(input.binding.revision)
            && row.digest.as_deref() == Some(core.as_bytes())
            && row.cursor == input.after
    });
    let previous = if continuing {
        current.as_ref().and_then(|row| row.previous)
    } else {
        if input.after.is_some() || current.as_ref().is_some_and(|row| row.revision.is_some()) {
            return Ok(CheckOutcome::Stale);
        }
        match input.action {
            SyncAction::Link { actor, version } => {
                let owner = member(context, actor)?
                    .is_some_and(|member| member.active && member.role == Role::Owner);
                let used = context.query(
                    "SELECT 1 FROM organization_membership_bindings WHERE generation=?",
                    &[blob(input.binding.generation)],
                )?;
                if !owner
                    || team.version != version
                    || !used.rows.is_empty()
                    || current.as_ref().is_some_and(|row| {
                        row.binding.group != input.binding.group
                            || row.binding.enrollment != Enrollment::ExistingMembers
                            || input.binding.enrollment != Enrollment::EnrollMembers
                    })
                {
                    return Ok(CheckOutcome::Stale);
                }
                current.as_ref().map(|row| row.binding.generation)
            }
            SyncAction::Refresh | SyncAction::Retire | SyncAction::Unlink { .. } => {
                if !matching {
                    return Ok(CheckOutcome::Missing);
                }
                if current.as_ref().is_some_and(|row| {
                    row.applied_revision
                        .is_some_and(|applied| input.binding.revision <= applied)
                }) {
                    return Ok(CheckOutcome::Stale);
                }
                if let SyncAction::Unlink { actor, version } = input.action
                    && (team.version != version
                        || !member(context, actor)?
                            .is_some_and(|member| member.active && member.role == Role::Owner))
                {
                    return Ok(CheckOutcome::Stale);
                }
                None
            }
        }
    };
    let after = input.after.unwrap_or_default();
    let mut selected: BTreeSet<_> = people
        .range((std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded))
        .take(MAX_DEPARTURE_MEMBERS + 1)
        .copied()
        .collect();
    // Each stored branch is bounded before merge/sort. Raw roster pages include
    // tombstones so a long inactive history costs frames, never an unbounded scan.
    for generation in [Some(input.binding.generation), previous]
        .into_iter()
        .flatten()
    {
        let rows = context.query("SELECT actor FROM organization_membership_sources WHERE generation=? AND desired=1 AND actor>? ORDER BY actor LIMIT 51", &[blob(generation), blob(after)])?;
        for row in rows.rows {
            let [value] = row.as_slice() else {
                return Err(Error::Invalid("membership source actor is invalid"));
            };
            selected.insert(uuid(value)?);
        }
    }
    let rows = context.query("SELECT actor FROM organization_team_members WHERE team=? AND actor>? ORDER BY actor LIMIT 51", &[blob(input.team), blob(after)])?;
    for row in rows.rows {
        let [value] = row.as_slice() else {
            return Err(Error::Invalid("team roster actor is invalid"));
        };
        selected.insert(uuid(value)?);
    }
    let next = if selected.len() > MAX_DEPARTURE_MEMBERS {
        selected.iter().nth(MAX_DEPARTURE_MEMBERS - 1).copied()
    } else {
        None
    };
    let mut decisions = Vec::new();
    for person in selected.into_iter().take(MAX_DEPARTURE_MEMBERS) {
        let desired = people.contains(&person)
            && !matches!(input.action, SyncAction::Unlink { .. } | SyncAction::Retire);
        let before = member(context, person)?;
        let mut after = before.clone();
        let enrolling = desired && input.binding.enrollment == Enrollment::EnrollMembers;
        if enrolling
            && before.as_ref().is_none_or(|member| !member.active)
            && hold(context, person)?.is_none()
        {
            after = Some(Member {
                actor: person,
                role: Role::Member,
                active: true,
                version: before
                    .as_ref()
                    .map_or(Ok(1), |member| next_version(member.version))?,
            });
        }
        if let Some(old) = before.as_ref().filter(|member| member.active) {
            let epoch = teams::membership_epoch(context, person)?;
            let others = context.query("SELECT 1 FROM organization_membership_sources s JOIN organization_membership_bindings b ON b.generation=s.generation WHERE s.actor=?1 AND s.desired=1 AND s.membership_epoch=?2 AND b.active=1 AND b.enrollment=1 AND s.generation<>?3 AND (?4 IS NULL OR s.generation<>?4) LIMIT 1", &[blob(person), integer(epoch)?, blob(input.binding.generation), previous.map_or(SqlValue::Null, blob)])?;
            if !enrolling
                && old.role != Role::Owner
                && !manual(context, old)?
                && others.rows.is_empty()
            {
                after = Some(Member {
                    active: false,
                    version: next_version(old.version)?,
                    ..old.clone()
                });
            }
        }
        let source_epoch = after
            .as_ref()
            .filter(|member| member.active && desired)
            .map(|member| {
                if before.as_ref().is_some_and(|old| old.active) {
                    teams::membership_epoch(context, person)
                } else {
                    Ok(member.version)
                }
            })
            .transpose()?;
        decisions.push(PersonDecision {
            actor: person,
            before,
            after,
            desired,
            source_epoch,
        });
    }
    let decision = Decision {
        organization: record(context)?
            .ok_or(Error::Invalid("organization is missing"))?
            .id,
        input,
        digest: digest.to_hex().to_string(),
        previous_generation: previous,
        people: decisions,
        next,
    };
    if !decision.valid() {
        return Err(Error::Invalid(
            "membership projection decision is invalid or exceeds its byte budget",
        ));
    }
    Ok(CheckOutcome::Ready(Box::new(decision)))
}

fn next_version(version: u64) -> Result<u64> {
    version
        .checked_add(1)
        .filter(|value| *value <= MAX_VERSION)
        .ok_or(Error::Invalid("membership version limit reached"))
}

pub(super) fn finalize(context: &mut Transaction<'_>, decision: Decision) -> Result<Progress> {
    if !decision.valid() {
        return Err(Error::Invalid("membership decision is invalid"));
    }
    let decision_digest = blake3::hash(&encode(&decision)?);
    let input_digest = blake3::hash(&encode(&decision.input)?);
    if let Some((progress, saved_decision)) = receipt(context, &decision.input, &input_digest)? {
        if saved_decision.as_slice() != decision_digest.as_bytes() {
            return Err(Error::Invalid(
                "membership receipt belongs to a different frozen decision",
            ));
        }
        return Ok(progress);
    }
    match check(context, decision.input.clone())? {
        CheckOutcome::Ready(actual) if *actual == decision => {}
        _ => {
            return Err(Error::Invalid(
                "membership decision changed before finalization",
            ));
        }
    }
    let input = &decision.input;
    let consent_request = match &input.origin {
        super::ProjectionOrigin::Owner { consent, .. } => Some(consent.request_id),
        super::ProjectionOrigin::Automatic { .. } => None,
    };
    let current = current(context, input.team)?;
    let same_generation = current
        .as_ref()
        .is_some_and(|row| row.binding.generation == input.binding.generation);
    if !same_generation {
        if let Some(previous) = decision.previous_generation {
            // The only in-place upgrade is sync-only to enrollment. Sync-only
            // sources never grant organization membership; enrollment removal
            // instead keeps its generation active through the final frame.
            context.query("UPDATE organization_membership_bindings SET active=0 WHERE generation=? AND enrollment=0", &[blob(previous)])?;
        }
        let initial = input.binding.clone();
        context.query("INSERT INTO organization_membership_bindings(generation,team,active,enrollment,binding) VALUES (?,?,1,?,?)", &[blob(initial.generation), blob(input.team), SqlValue::Integer(i64::from(initial.enrollment == Enrollment::EnrollMembers)), SqlValue::Blob(encode(&initial)?)])?;
    }
    if !same_generation && let SyncAction::Link { actor, .. } = input.action {
        super::super::append_event(
            context,
            Some(actor),
            Action::TeamGroupConsent {
                request_id: consent_request
                    .ok_or(Error::Invalid("Owner consent request is missing"))?,
                team: input.team,
                group: input.binding.group,
                generation: input.binding.generation,
                enrollment: input.binding.enrollment,
                linked: true,
            },
        )?;
    }
    let mut joined = 0;
    let mut departed = 0;
    let mut updated = 0;
    let mut removed = 0;
    let mut sources_changed = 0;
    for person in &decision.people {
        if person.after != person.before {
            let Some(value) = &person.after else {
                return Err(Error::Invalid("membership decision lost a member"));
            };
            if !value.active {
                super::super::invitations::remember_removal(context, value.actor, value.version)?;
                super::super::invitations::cancel_issued(context, value.actor)?;
            }
            context.query("INSERT INTO organization_members(actor,role,active,version) VALUES (?,?,?,?) ON CONFLICT(actor) DO UPDATE SET role=excluded.role,active=excluded.active,version=excluded.version", &[blob(value.actor), SqlValue::Text(value.role.name().into()), SqlValue::Integer(i64::from(value.active)), integer(value.version)?])?;
            teams::membership_changed(
                context,
                value,
                person.before.as_ref().map(|member| member.active),
            )?;
            context.query("INSERT INTO organization_membership_control(actor) VALUES (?) ON CONFLICT(actor) DO NOTHING", &[blob(value.actor)])?;
            joined += u64::from(value.active);
            departed += u64::from(!value.active);
        }
        if let Some(previous) = decision.previous_generation {
            sources_changed += context.query("UPDATE organization_membership_sources SET desired=0,membership_epoch=NULL WHERE generation=? AND actor=? AND (desired<>0 OR membership_epoch IS NOT NULL)", &[blob(previous), blob(person.actor)])?.rows_affected;
        }
        if person.desired {
            sources_changed += context.query("INSERT INTO organization_membership_sources(generation,actor,desired,membership_epoch) VALUES (?,?,1,?) ON CONFLICT(generation,actor) DO UPDATE SET desired=1,membership_epoch=excluded.membership_epoch WHERE desired<>1 OR membership_epoch IS NOT excluded.membership_epoch", &[blob(input.binding.generation), blob(person.actor), person.source_epoch.map_or(Ok(SqlValue::Null), integer)?])?.rows_affected;
        } else {
            sources_changed += context.query("UPDATE organization_membership_sources SET desired=0,membership_epoch=NULL WHERE generation=? AND actor=? AND (desired<>0 OR membership_epoch IS NOT NULL)", &[blob(input.binding.generation), blob(person.actor)])?.rows_affected;
        }
        if let Some(epoch) = person.source_epoch {
            updated += context.query("INSERT INTO organization_team_members(team,actor,membership_epoch,role,version) VALUES (?,?,?,'member',1) ON CONFLICT(team,actor) DO UPDATE SET role='member',membership_epoch=excluded.membership_epoch,version=version+1 WHERE role IS NOT 'member' OR membership_epoch<>excluded.membership_epoch", &[blob(input.team), blob(person.actor), integer(epoch)?])?.rows_affected;
        } else {
            removed += context.query("UPDATE organization_team_members SET role=NULL,version=version+1 WHERE team=? AND actor=? AND role IS NOT NULL", &[blob(input.team), blob(person.actor)])?.rows_affected;
        }
    }
    let core = core_digest(input)?;
    let complete = decision.next.is_none();
    if complete {
        super::applied::remember(
            context,
            input.team,
            input.binding.generation,
            input.binding.revision,
        )?;
    }
    let applied_revision = if complete {
        Some(input.binding.revision)
    } else if same_generation {
        current.as_ref().and_then(|row| row.applied_revision)
    } else {
        None
    };
    let binding = input.binding.clone();
    context.query("UPDATE organization_membership_bindings SET active=?,binding=?,applied_revision=?,pending_revision=?,pending_digest=?,cursor=?,previous_generation=? WHERE generation=?", &[SqlValue::Integer(i64::from(!(complete && matches!(input.action, SyncAction::Unlink { .. } | SyncAction::Retire)))), SqlValue::Blob(encode(&binding)?), applied_revision.map_or(Ok(SqlValue::Null), integer)?, if complete { SqlValue::Null } else { integer(input.binding.revision)? }, if complete { SqlValue::Null } else { SqlValue::Blob(core.as_bytes().to_vec()) }, decision.next.map_or(SqlValue::Null, blob), if complete { SqlValue::Null } else { decision.previous_generation.map_or(SqlValue::Null, blob) }, blob(input.binding.generation)])?;
    if complete || !same_generation || updated + removed > 0 {
        let updated = context.query("UPDATE organization_teams SET version=version+1,updated_at_ms=MAX(updated_at_ms,?) WHERE id=? AND version<9007199254740991", &[SqlValue::Integer(context.now_ms()), blob(input.team)])?;
        if updated.rows_affected != 1 {
            return Err(Error::Invalid("team version limit reached"));
        }
    }
    if complete && let SyncAction::Unlink { actor, .. } = input.action {
        super::super::append_event(
            context,
            Some(actor),
            Action::TeamGroupConsent {
                request_id: consent_request
                    .ok_or(Error::Invalid("Owner consent request is missing"))?,
                team: input.team,
                group: input.binding.group,
                generation: input.binding.generation,
                enrollment: input.binding.enrollment,
                linked: false,
            },
        )?;
    }
    if joined + departed + updated + removed + sources_changed > 0 || complete || !same_generation {
        super::super::append_event(
            context,
            None,
            Action::ManagedProjection {
                team: input.team,
                group: input.binding.group,
                generation: input.binding.generation,
                revision: input.binding.revision,
                joined,
                departed,
                updated,
                removed,
                complete,
                sources_changed,
            },
        )?;
    }
    let progress = Progress {
        outcome: SyncOutcome::Applied,
        next: decision.next,
    };
    // Permanent receipts keep only the digest and cursor outcome, never another
    // full provider roster. Exact replay cannot rebase onto current authority.
    context.query("INSERT INTO organization_membership_projection_receipts(generation,revision,cursor,digest,decision_digest,outcome) VALUES (?,?,?,?,?,?)", &[blob(input.binding.generation), integer(input.binding.revision)?, blob(input.after.unwrap_or_default()), SqlValue::Blob(input_digest.as_bytes().to_vec()), SqlValue::Blob(decision_digest.as_bytes().to_vec()), SqlValue::Blob(encode(&progress)?)])?;
    super::consent::remember(context, input, &progress)?;
    Ok(progress)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectionKey {
    pub team: Uuid,
    pub generation: Uuid,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectionState {
    pub known: bool,
    pub requested_binding: Option<Binding>,
    pub active: bool,
    pub current: Option<Binding>,
    pub applied_revision: Option<u64>,
    pub applied_at_ms: Option<u64>,
    pub pending_revision: Option<u64>,
    pub pending_core: Option<String>,
}

pub(crate) struct InspectProjection;

impl Read for InspectProjection {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 117;
    type Input = ProjectionKey;
    type Output = ProjectionState;

    fn execute(context: &mut Transaction<'_>, input: ProjectionKey) -> Result<Self::Output> {
        ensure_ready(context)?;
        actor(input.team)?;
        actor(input.generation)?;
        let rows = context.query(
            "SELECT team,active,binding FROM organization_membership_bindings WHERE generation=?",
            &[blob(input.generation)],
        )?;
        let (known, active, requested_binding) = match rows.rows.first().map(Vec::as_slice) {
            Some([team, active, SqlValue::Blob(binding)]) if uuid(team)? == input.team => (
                true,
                uint(active)? == 1,
                Some(serde_json::from_slice(binding)?),
            ),
            Some(_) => {
                return Err(Error::Invalid(
                    "projection generation belongs to another team",
                ));
            }
            None => (false, false, None),
        };
        let current = current(context, input.team)?;
        let matching = current
            .as_ref()
            .filter(|row| row.binding.generation == input.generation);
        Ok(ProjectionState {
            known,
            active,
            requested_binding,
            applied_revision: matching.and_then(|row| row.applied_revision),
            applied_at_ms: super::applied_at(
                context,
                input.team,
                input.generation,
                matching.and_then(|row| row.applied_revision),
            )?,
            pending_revision: matching.and_then(|row| row.revision),
            pending_core: matching
                .and_then(|row| row.digest.as_deref())
                .map(|bytes| {
                    Ok::<String, Error>(
                        blake3::Hash::from_bytes(
                            bytes
                                .try_into()
                                .map_err(|_| Error::Invalid("projection digest is invalid"))?,
                        )
                        .to_hex()
                        .to_string(),
                    )
                })
                .transpose()?,
            current: current.map(|row| row.binding),
        })
    }
}
