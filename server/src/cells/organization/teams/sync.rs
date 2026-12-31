use super::*;

pub(crate) const MAX_GROUP_MEMBERS: usize = 1000;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub group: Uuid,
    pub generation: Uuid,
    pub revision: u64,
    pub name: String,
    pub enrollment: super::super::membership::Enrollment,
}

fn binding_key(team: Uuid) -> String {
    format!("organization/v1/team-groups/{team}")
}

pub(super) fn binding(context: &Transaction<'_>, team: Uuid) -> Result<Option<Binding>> {
    Ok(super::super::membership::binding(context, team)?.map(|row| row.binding))
}

// Only explicit preparation reads the former strict binding format. Serving
// requires native source preparation and never infers enrollment consent.
pub(in crate::cells::organization) fn legacy_binding(
    context: &Transaction<'_>,
    team: Uuid,
) -> Result<Option<Binding>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Legacy {
        group: Uuid,
        generation: Uuid,
        revision: u64,
        name: String,
    }
    Ok(context
        .document::<Legacy>(&binding_key(team))?
        .map(|value| Binding {
            group: value.group,
            generation: value.generation,
            revision: value.revision,
            name: value.name,
            enrollment: super::super::membership::Enrollment::ExistingMembers,
        }))
}

pub(in crate::cells::organization) fn clear_legacy_binding(
    context: &Transaction<'_>,
    team: Uuid,
) -> Result<()> {
    context.delete_document(&binding_key(team))?;
    Ok(())
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Status {
    pub binding: Option<Binding>,
    pub applied_revision: Option<u64>,
    pub applied_at_ms: Option<u64>,
    pub version: u64,
    pub can_link: bool,
    pub can_manage: bool,
}

pub(crate) struct GetSync;

impl Read for GetSync {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 19;
    type Input = Key;
    type Output = Option<Status>;

    fn execute(context: &mut Transaction<'_>, input: Key) -> Result<Self::Output> {
        let Some(view) = view(context, input.actor, input.team)? else {
            return Ok(None);
        };
        let binding = super::super::membership::binding(context, view.team.id)?;
        let applied_revision = binding.as_ref().and_then(|row| row.applied_revision);
        let applied_at_ms = binding
            .as_ref()
            .map(|row| {
                super::super::membership::applied_at(
                    context,
                    input.team,
                    row.binding.generation,
                    applied_revision,
                )
            })
            .transpose()?
            .flatten();
        Ok(Some(Status {
            binding: binding.map(|row| row.binding),
            applied_revision,
            applied_at_ms,
            version: view.team.version,
            can_manage: view.can_manage,
            can_link: member(context, input.actor)?
                .is_some_and(|member| member.active && member.role == OrganizationRole::Owner),
        }))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SyncAction {
    Link { actor: Uuid, version: u64 },
    Refresh,
    Retire,
    Unlink { actor: Uuid, version: u64 },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AuditChange {
    Linked,
    Synchronized,
    Unlinked,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SyncInput {
    pub team: Uuid,
    pub binding: Binding,
    pub members: Vec<Uuid>,
    pub action: SyncAction,
    pub origin: super::super::membership::ProjectionOrigin,
    pub after: Option<Uuid>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SyncOutcome {
    Applied,
    Stale,
    Missing,
}

pub(crate) struct SyncGroup;

impl Mutation for SyncGroup {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 19;
    type Input = SyncInput;
    type Output = super::super::membership::Progress;

    fn execute(
        context: &mut Transaction<'_>,
        input: SyncInput,
    ) -> Result<MutationResult<Self::Output>> {
        use super::super::membership::{Check, CheckOutcome, Finalize, Progress};
        match Check::execute(context, input)? {
            CheckOutcome::Ready(decision) => Finalize::execute(context, *decision),
            CheckOutcome::Applied(progress) => Ok(MutationResult::Success(progress)),
            CheckOutcome::Stale => Ok(MutationResult::Success(Progress {
                outcome: SyncOutcome::Stale,
                next: None,
            })),
            CheckOutcome::Missing => Ok(MutationResult::Success(Progress {
                outcome: SyncOutcome::Missing,
                next: None,
            })),
        }
    }
}
