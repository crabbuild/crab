//! Native organization authority, independent of repository routing and grants.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{
    Error, OperationId, Result,
    application::{Mutation, MutationResult, Read, SqlValue, Transaction},
};

pub(super) use crab_server_cell_protocol::bindings::{
    ORGANIZATION_CLASS as CLASS, ORGANIZATION_NAMESPACE as NAMESPACE,
};
const SCHEMA_FORMAT: u64 = 3;
pub(crate) const MAX_VERSION: u64 = 9_007_199_254_740_991;

pub(crate) mod agent_budget;
pub(crate) mod automation;
mod commands;
pub(crate) mod dataset_admission;
pub(crate) mod development;
pub(crate) mod discovery;
pub(crate) mod integrations;
mod invitations;
pub(crate) mod issue_types;
pub(crate) mod membership;
pub(crate) mod projects;
pub(crate) mod properties;
mod reads;
pub(crate) mod repositories;
pub(crate) mod repository_policy;
pub(crate) mod rulesets;
pub(crate) mod tenant;
use teams::repository_access::{
    CodeOwnerTeams, InspectMemberRepositoryRoles, RepositoryTeamNames, RepositoryTeamRoster,
    RepositoryTeamsForActor,
};
pub(crate) mod teams;
pub(crate) use commands::{
    Bootstrap, BootstrapInput, ChangeMember, ChangeOutcome, CheckDeparture, CheckMemberChange,
    Departure, DepartureMember, DepartureMode, Edit, EditInput, FinalizeDeparture,
    MAX_DEPARTURE_MEMBERS, MemberChange, RecoverMemberChange,
};
#[cfg(test)]
pub(crate) use invitations::Reinstatement;
pub(crate) use invitations::{
    CancelInvitation, DecideInvitation, Decision, FindInvitations, GetInvitation, Invitation,
    InvitationKey, InvitationState, InvitationView, Invite, InviteInput, ListInvitations,
};
pub(crate) use reads::{
    ActiveMembers, ActivityQuery, Caller, Collection, FindMembers, GetMember, GetOrganization,
    ListActivity, ListMembers, MemberBatch, MemberKey, Page, PageCursor, PageQuery, PeopleQuery,
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "OrganizationRole"))]
pub(crate) enum Role {
    Member,
    Owner,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::Member => "member",
            Self::Owner => "owner",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "member" => Ok(Self::Member),
            "owner" => Ok(Self::Owner),
            _ => Err(Error::Invalid("organization role is invalid")),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct Organization {
    pub id: Uuid,
    pub handle: String,
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub website: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub email: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub location: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub avatar: Option<super::directory::avatar::AvatarConfig>,
    pub version: u64,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

pub(super) const PROFILE_DOC_KEY: &str = "organization/v1/profile";

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct OrganizationProfileExtras {
    pub handle: String,
    #[serde(default)]
    pub website: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub avatar: Option<super::directory::avatar::AvatarConfig>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Member {
    pub actor: Uuid,
    pub role: Role,
    pub active: bool,
    pub version: u64,
}

fn actor(id: Uuid) -> Result<()> {
    if id.is_nil() {
        return Err(Error::Invalid("organization actor ID is invalid"));
    }
    Ok(())
}

fn integer(value: u64) -> Result<SqlValue> {
    if value > MAX_VERSION {
        return Err(Error::Invalid("organization version is invalid"));
    }
    Ok(SqlValue::Integer(value as i64))
}

fn blob(id: Uuid) -> SqlValue {
    SqlValue::Blob(id.as_bytes().to_vec())
}

fn uint(value: &SqlValue) -> Result<u64> {
    match value {
        SqlValue::Integer(value) => {
            u64::try_from(*value).map_err(|_| Error::Invalid("organization integer is negative"))
        }
        _ => Err(Error::Invalid("organization integer is invalid")),
    }
}

fn uuid(value: &SqlValue) -> Result<Uuid> {
    match value {
        SqlValue::Blob(value) => Uuid::from_slice(value).map_err(Error::sdk),
        _ => Err(Error::Invalid("organization ID is invalid")),
    }
}

fn text(value: &SqlValue) -> Result<String> {
    match value {
        SqlValue::Text(value) => Ok(value.clone()),
        _ => Err(Error::Invalid("organization text is invalid")),
    }
}

fn member(context: &Transaction<'_>, id: Uuid) -> Result<Option<Member>> {
    actor(id)?;
    context
        .query(
            "SELECT actor, role, active, version FROM organization_members WHERE actor = ?",
            &[blob(id)],
        )?
        .rows
        .first()
        .map(|row| member_row(row))
        .transpose()
}

fn member_row(row: &[SqlValue]) -> Result<Member> {
    let [id, role, active, version] = row else {
        return Err(Error::Invalid("organization member record is invalid"));
    };
    Ok(Member {
        actor: uuid(id)?,
        role: Role::parse(&text(role)?)?,
        active: uint(active)? == 1,
        version: uint(version)?,
    })
}

fn record(context: &Transaction<'_>) -> Result<Option<Organization>> {
    let rows = context.query("SELECT i.id, d.name, d.description, i.app_revision, d.created_at_ms, d.updated_at_ms FROM organization_identity i JOIN organization_details d ON d.singleton = i.singleton WHERE i.singleton = 1", &[])?;
    rows.rows
        .first()
        .map(|row| {
            let [id, name, description, version, created, updated] = row.as_slice() else {
                return Err(Error::Invalid("organization record is invalid"));
            };
            let id = uuid(id)?;
            let name = text(name)?;
            let extras = context
                .document::<OrganizationProfileExtras>(PROFILE_DOC_KEY)?
                .unwrap_or_else(|| OrganizationProfileExtras {
                    handle: crate::catalog::derive_organization_handle(&name, id),
                    ..Default::default()
                });
            Ok(Organization {
                id,
                handle: extras.handle,
                name,
                description: text(description)?,
                website: extras.website,
                email: extras.email,
                location: extras.location,
                avatar: extras.avatar,
                version: uint(version)?,
                created_at_ms: uint(created)?,
                updated_at_ms: uint(updated)?,
            })
        })
        .transpose()
}

pub(in crate::cells) fn schedule_alarm(context: &Transaction<'_>) -> Result<()> {
    let deadline = [
        projects::next_recovery(context)?,
        dataset_admission::next_wake(context)?,
    ]
    .into_iter()
    .flatten()
    .min();
    context.set_alarm(deadline)
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    TenantBound {
        tenant: Uuid,
    },
    Created,
    MemberConverted {
        member: Uuid,
        version: u64,
        cancelled_invitations: u64,
    },
    Automation {
        identity: Uuid,
        action: automation::Audit,
    },
    RulesetsChanged {
        version: u64,
    },
    RepositoryPropertiesChanged {
        repository: Option<Uuid>,
        version: u64,
    },
    IssueTypesChanged {
        version: u64,
    },
    ProjectChanged {
        project: Uuid,
    },
    TeamCreated {
        team: Uuid,
    },
    TeamEdited {
        team: Uuid,
    },
    TeamGroupConsent {
        request_id: Uuid,
        team: Uuid,
        group: Uuid,
        generation: Uuid,
        enrollment: membership::Enrollment,
        linked: bool,
    },
    ManagedProjection {
        team: Uuid,
        group: Uuid,
        generation: Uuid,
        revision: u64,
        joined: u64,
        departed: u64,
        updated: u64,
        removed: u64,
        complete: bool,
        sources_changed: u64,
    },
    TeamGroupSync {
        team: Uuid,
        group: Uuid,
        group_revision: u64,
        change: teams::sync::AuditChange,
        updated: u64,
        removed: u64,
    },
    TeamDeleted {
        team: Uuid,
    },
    TeamMembership {
        team: Uuid,
        member: Uuid,
        role: Option<teams::Role>,
    },
    TeamCreationPolicy {
        member_creation: bool,
    },
    RepositoryPolicyChanged,
    ProjectPolicyChanged {
        before: projects::AccessRole,
        after: projects::AccessRole,
        affected_projects: usize,
    },
    Edited {
        name: bool,
        description: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        handle: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        profile: bool,
    },
    Membership {
        member: Uuid,
        role: Option<Role>,
        version: u64,
        cancelled_invitations: u64,
    },
    Invitation {
        recipient: Uuid,
        role: Role,
        version: u64,
        state: InvitationState,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        reinstates: bool,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    pub revision: u64,
    pub actor: Option<Uuid>,
    pub action: Action,
    pub created_at_ms: u64,
}

const EVENTS: &str = "organization/v1/events/";

fn advance(context: &Transaction<'_>, actor: Uuid, action: Action) -> Result<()> {
    append_event(context, Some(actor), action)
}

fn append_event(context: &Transaction<'_>, actor: Option<Uuid>, action: Action) -> Result<()> {
    let result = context.query("UPDATE organization_identity SET app_revision = app_revision + 1 WHERE singleton = 1 AND app_revision < 9007199254740991 RETURNING app_revision", &[])?;
    let Some([value]) = result.rows.first().map(Vec::as_slice) else {
        return Err(Error::Invalid("organization revision limit reached"));
    };
    let revision = uint(value)?;
    let created_at_ms = u64::try_from(context.now_ms())
        .map_err(|_| Error::Invalid("organization clock is negative"))?;
    context.put_document(
        &format!("{EVENTS}{revision:016x}"),
        &Event {
            revision,
            actor,
            action,
            created_at_ms,
        },
    )
}

pub(crate) fn validate_profile(
    handle: &str,
    name: &str,
    description: &str,
    website: &str,
    email: &str,
    location: &str,
    avatar: Option<&super::directory::avatar::AvatarConfig>,
) -> std::result::Result<(), &'static str> {
    if !crate::catalog::valid_organization_handle(handle) {
        return Err(
            "Organization handle must contain 1–39 lowercase letters, digits or single hyphens and cannot use a reserved name",
        );
    }
    if name.is_empty()
        || name.trim() != name
        || name.chars().count() > 100
        || name.chars().any(char::is_control)
        || description.len() > 4000
        || description.contains('\0')
    {
        return Err("Organization name or description is invalid");
    }
    if !website.is_empty() {
        let valid_scheme = website.starts_with("https://") || website.starts_with("http://");
        if !valid_scheme
            || website.chars().count() > 256
            || website
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err("Website URL must start with http:// or https:// without whitespace");
        }
    }
    if !email.is_empty()
        && (email.trim() != email
            || email.chars().count() > 254
            || email
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
            || !email.contains('@')
            || !email
                .split('@')
                .nth(1)
                .is_some_and(|host| host.contains('.')))
    {
        return Err("Organization contact email must be a valid email address");
    }
    if !location.is_empty()
        && (location.trim() != location
            || location.chars().count() > 100
            || location.chars().any(char::is_control))
    {
        return Err("Organization location must be 1–100 characters without control characters");
    }
    if let Some(avatar) = avatar {
        avatar.validate()?;
    }
    Ok(())
}

pub(in crate::cells) fn initialize(
    context: &Transaction<'_>,
    id: Uuid,
    create: bool,
) -> Result<()> {
    actor(id)?;
    let table = context.query(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'organization_identity'",
        &[],
    )?;
    if table.rows.is_empty() {
        if !create {
            return Err(Error::NotInitialized);
        }
        context.install_schema(include_str!("schema.sql"))?;
        context.query(
            "INSERT INTO organization_identity(singleton, id, format) VALUES (1, ?, ?)",
            &[blob(id), integer(SCHEMA_FORMAT)?],
        )?;
    }
    let rows = context.query(
        "SELECT id, format FROM organization_identity WHERE singleton = 1",
        &[],
    )?;
    let Some([stored, format]) = rows.rows.first().map(Vec::as_slice) else {
        return Err(Error::Invalid("organization identity is missing"));
    };
    if uuid(stored)? != id {
        return Err(Error::Invalid(
            "organization identity does not match its native target",
        ));
    }
    if uint(format)? != SCHEMA_FORMAT {
        return if create {
            Err(Error::Invalid(
                "bootstrap with a fresh organization UUID for this schema",
            ))
        } else {
            // Directory candidates can outlive development-only organizations.
            Err(Error::NotInitialized)
        };
    }
    Ok(())
}

// Current membership protects organization content and authority before receipt
// replay. Teams separately permit actor-bound minimal acknowledgements after
// revocation; their exception cannot replay privileged content or grants.
pub(in crate::cells) fn authorize(
    context: &Transaction<'_>,
    operation: u32,
    mutation: bool,
    input: &Value,
) -> Result<()> {
    #[cfg(test)]
    if mutation && operation == dataset_admission::Expire::ID {
        return Ok(());
    }
    if mutation && operation == agent_budget::Bill::ID {
        // Private gateway command. The repository grants the writer access,
        // including direct collaborators who are not organization members.
        return Ok(());
    }
    if mutation
        && matches!(
            operation,
            dataset_admission::Reserve::ID | dataset_admission::Release::ID
        )
    {
        // Only the internal dataset dispatcher and recovery issue these commands.
        return Ok(());
    }
    // Repository authorization and private binding use a typed, bounded read.
    // The private result contains only matching team IDs and the current owner bit.
    if !mutation && operation == teams::GetRepositoryTeamAccess::ID {
        return Ok(());
    }
    if !mutation && matches!(operation, CheckMemberChange::ID | RecoverMemberChange::ID) {
        // The admission read checks current owner authority. Only trusted
        // catalog recovery can read a receipt after a prepared edit revokes it.
        return Ok(());
    }
    if projects::handles(operation, mutation) {
        return projects::authorize(context, operation, mutation, input);
    }
    if matches!(
        (operation, mutation),
        (membership::Check::ID, false)
            | (membership::InspectProjection::ID, false)
            | (membership::OwnerRequestStatus::ID, false)
            | (membership::CaptureOwnerConsent::ID, false)
            | (membership::RequireReady::ID, false)
            | (membership::Finalize::ID, true)
            | (membership::FinishOwnerNoEffect::ID, true)
    ) {
        // Provisioning decisions are submitted only by trusted journal recovery.
        // The transaction revalidates the captured generation and source state.
        return Ok(());
    }
    if operation == membership::InspectSources::ID && !mutation {
        let input: membership::SourceQuery = serde_json::from_value(input.clone())?;
        if !member(context, input.actor)?.is_some_and(|value| {
            value.active && (value.role == Role::Owner || input.actor == input.member)
        }) {
            return Err(Error::AccessDenied);
        }
        return Ok(());
    }
    if matches!(
        (operation, mutation),
        (membership::GetPreparation::ID, false) | (membership::Prepare::ID, true)
    ) {
        #[derive(Deserialize)]
        struct Owner {
            actor: Uuid,
        }
        let caller: Owner = serde_json::from_value(input.clone())?;
        if !member(context, caller.actor)?
            .is_some_and(|value| value.active && value.role == Role::Owner)
        {
            return Err(Error::AccessDenied);
        }
        return Ok(());
    }
    if mutation && operation == teams::sync::SyncGroup::ID {
        // Only the durable SCIM reconciler submits this native operation.
        // Owner link edits check active ownership inside the same transaction.
        return Ok(());
    }
    if teams::handles(operation, mutation) {
        return teams::authorize(context, operation, mutation, input);
    }
    if mutation && operation == properties::SetValues::ID {
        return properties::authorize_save(context, input);
    }
    if mutation
        && matches!(
            operation,
            repositories::AuthorizeImportPublication::ID | properties::InitializeImportValues::ID
        )
    {
        #[derive(Deserialize)]
        struct ImportCaller {
            actor: Uuid,
            visibility: crate::catalog::visibility::Visibility,
        }
        let caller: ImportCaller = serde_json::from_value(input.clone())?;
        actor(caller.actor)?;
        return repositories::require_import(context, caller.actor, caller.visibility);
    }
    let owner = match (operation, mutation) {
        // The private repository reads use catalog-bound team IDs. The public
        // repository boundary authorizes their callers before it returns data.
        (
            repositories::Owners::ID
            | RepositoryTeamsForActor::ID
            | teams::review_routing::ReviewRoster::ID
            | RepositoryTeamRoster::ID
            | RepositoryTeamNames::ID
            | CodeOwnerTeams::ID
            | rulesets::Applicable::ID
            | rulesets::NameProtection::ID
            | properties::GetValues::ID
            | properties::search::MatchRepositories::ID
            | properties::search::Fields::ID
            | integrations::Providers::ID
            | integrations::Credential::ID
            | integrations::List::ID
            | integrations::Configuration::ID
            | issue_types::Active::ID
            | automation::Verify::ID,
            false,
        ) => return Ok(()),
        // Linked work is governed by the two repository grants. The trusted
        // HTTP caller checks both before using this organization-owned index.
        (
            development::List::ID
            | development::Get::ID
            | development::descriptions::Pulls::ID
            | development::branches::Candidates::ID,
            false,
        )
        | (
            development::Set::ID
            | development::descriptions::Replace::ID
            | development::branches::Track::ID
            | development::branches::Promote::ID,
            true,
        ) => {
            return Ok(());
        }
        (tenant::GetBinding::ID, false) => return Ok(()),
        (tenant::Bind::ID, true) => true,
        (discovery::GetLanding::ID, false) => return Ok(()),
        // Only trusted catalog recovery finalizes a prepared departure.
        // Self-removal may already have ended the original owner's access.
        (CheckDeparture::ID, false) | (FinalizeDeparture::ID, true) => return Ok(()),
        (GetOrganization::ID | ListMembers::ID | FindMembers::ID, false) => false,
        // A member reads their own record for the version that leaving names.
        (GetMember::ID, false) => {
            let key: MemberKey = serde_json::from_value(input.clone())?;
            key.actor != key.member
        }
        (
            ListActivity::ID
            | ListInvitations::ID
            | FindInvitations::ID
            | rulesets::Get::ID
            | properties::GetSchema::ID
            | properties::GetSelection::ID
            | issue_types::Get::ID
            | InspectMemberRepositoryRoles::ID
            | ActiveMembers::ID
            | automation::List::ID
            | repository_policy::Get::ID,
            false,
        )
        | (
            Bootstrap::ID
            | Edit::ID
            | ChangeMember::ID
            | Invite::ID
            | CancelInvitation::ID
            | repository_policy::Set::ID
            | rulesets::Replace::ID
            | properties::SetSchema::ID
            | properties::SetSelection::ID
            | properties::PrepareTransferValues::ID
            | integrations::Edit::ID
            | issue_types::Replace::ID
            | automation::Change::ID,
            true,
        ) => true,
        (
            repositories::AuthorizeCreation::ID | repositories::InitializeCreationProperties::ID,
            true,
        )
        | (repositories::GetCreationOptions::ID, false) => {
            let caller: Caller = serde_json::from_value(input.clone())?;
            actor(caller.actor)?;
            let policy = repository_policy::load(context)?;
            return if member(context, caller.actor)?
                .is_some_and(|member| member.active && policy.can_create(member.role))
            {
                Ok(())
            } else {
                Err(Error::AccessDenied)
            };
        }
        // Invitations belong to the organization. Their recipient can inspect
        // and decide an offer without already holding organization membership.
        (GetInvitation::ID, false) => {
            let key: MemberKey = serde_json::from_value(input.clone())?;
            actor(key.actor)?;
            actor(key.member)?;
            if key.actor == key.member {
                return Ok(());
            }
            true
        }
        (DecideInvitation::ID, true) => {
            let decision: Decision = serde_json::from_value(input.clone())?;
            return actor(decision.actor);
        }
        #[cfg(test)]
        (
            teams::tests::WithoutTeams::ID
            | teams::tests::FailedStep::ID
            | teams::tests::WithoutSources::ID
            | teams::tests::FailedSourceStep::ID
            | teams::tests::MaximumTeamVersion::ID
            | crate::tests::organization_sources::WithoutMembershipSources::ID
            | crate::tests::organization_sources::SetInvitationDeadline::ID
            | projects::tests::WithoutProjects::ID,
            true,
        ) => true,
        _ => return Err(Error::Invalid("unknown organization operation")),
    };
    #[derive(Deserialize)]
    struct Caller {
        actor: Uuid,
    }
    let caller: Caller = serde_json::from_value(input.clone())?;
    actor(caller.actor)?;
    if operation == Bootstrap::ID && mutation && record(context)?.is_none() {
        return Ok(());
    }
    let allowed = member(context, caller.actor)?
        .is_some_and(|member| member.active && (!owner || member.role == Role::Owner));
    if !allowed {
        return Err(Error::AccessDenied);
    }
    Ok(())
}

crate::cells::operation::dispatch! {
    Read dispatch_read, "unknown organization query";
    teams::GetRepositoryTeamAccess => "organization.teams.get_repository_team_access",
    projects::GetPreparation => "organization.projects.get_preparation",
    projects::GetHistory => "organization.projects.get_history",
    projects::GetAccess => "organization.projects.get_access",
    projects::GetDefaultAccess => "organization.projects.get_default_access",
    projects::GetWorkspace => "organization.projects.get_workspace",
    projects::InspectCollaborators => "organization.projects.inspect_collaborators",
    projects::List => "organization.projects.list",
    development::List => "organization.development.list",
    development::Get => "organization.development.get",
    development::descriptions::Pulls => "organization.development.descriptions.pulls",
    development::branches::Candidates => "organization.development.branches.candidates",
    projects::Get => "organization.projects.get",
    projects::Items => "organization.projects.items",
    projects::BulkSources => "organization.projects.bulk_sources",
    projects::Sources => "organization.projects.sources",
    projects::GetAttachmentSources => "organization.projects.get_attachment_sources",
    CheckMemberChange => "organization.check_member_change",
    RecoverMemberChange => "organization.recover_member_change",
    membership::RequireReady => "organization.membership.require_ready",
    membership::GetPreparation => "organization.membership.get_preparation",
    membership::InspectSources => "organization.membership.inspect_sources",
    membership::Check => "organization.membership.check",
    membership::InspectProjection => "organization.membership.inspect_projection",
    membership::OwnerRequestStatus => "organization.membership.owner_request_status",
    membership::CaptureOwnerConsent => "organization.membership.capture_owner_consent",
    teams::GetPreparation => "organization.teams.get_preparation",
    teams::CheckChange => "organization.teams.check_change",
    teams::List => "organization.teams.list",
    teams::hierarchy_requests::List => "organization.teams.hierarchy_requests.list",
    teams::ResolveReviewTeams => "organization.teams.resolve_review_teams",
    teams::Get => "organization.teams.get",
    teams::sync::GetSync => "organization.teams.sync.get_sync",
    teams::Members => "organization.teams.members",
    teams::GetMembership => "organization.teams.get_membership",
    teams::Candidates => "organization.teams.candidates",
    teams::GetPolicy => "organization.teams.get_policy",
    RepositoryTeamsForActor => "organization.repository_teams_for_actor",
    teams::review_routing::ReviewRoster => "organization.teams.review_routing.review_roster",
    teams::review_routing::GetSettings => "organization.teams.review_routing.get_settings",
    RepositoryTeamRoster => "organization.repository_team_roster",
    RepositoryTeamNames => "organization.repository_team_names",
    CodeOwnerTeams => "organization.code_owner_teams",
    InspectMemberRepositoryRoles => "organization.inspect_member_repository_roles",
    rulesets::Get => "organization.rulesets.get",
    rulesets::Applicable => "organization.rulesets.applicable",
    rulesets::NameProtection => "organization.rulesets.name_protection",
    properties::GetSchema => "organization.properties.get_schema",
    integrations::Providers => "organization.integrations.providers",
    integrations::Credential => "organization.integrations.credential",
    integrations::List => "organization.integrations.list",
    integrations::Configuration => "organization.integrations.configuration",
    issue_types::Get => "organization.issue_types.get",
    issue_types::Active => "organization.issue_types.active",
    properties::GetValues => "organization.properties.get_values",
    properties::search::MatchRepositories => "organization.properties.search.match_repositories",
    properties::search::Fields => "organization.properties.search.fields",
    properties::GetSelection => "organization.properties.get_selection",
    repositories::GetCreationOptions => "organization.repositories.get_creation_options",
    repositories::Owners => "organization.repositories.owners",
    repository_policy::Get => "organization.repository_policy.get",
    teams::MentionMembers => "organization.teams.mention_members",
    automation::List => "organization.automation.list",
    automation::Verify => "organization.automation.verify",
    tenant::GetBinding => "organization.tenant.get_binding",
    GetOrganization => "organization.get_organization",
    discovery::GetLanding => "organization.discovery.get_landing",
    ListMembers => "organization.list_members",
    FindMembers => "organization.find_members",
    ActiveMembers => "organization.active_members",
    CheckDeparture => "organization.check_departure",
    GetMember => "organization.get_member",
    ListActivity => "organization.list_activity",
    GetInvitation => "organization.get_invitation",
    ListInvitations => "organization.list_invitations",
    FindInvitations => "organization.find_invitations",
}

crate::cells::operation::dispatch! {
    Mutation dispatch_mutation, "unknown organization command";
    agent_budget::Bill => "organization.agent_budget.bill",
    tenant::Bind => "organization.tenant.bind",
    #[cfg(test)]
    dataset_admission::Expire => "organization.dataset_admission.expire",
    dataset_admission::Reserve => "organization.dataset_admission.reserve",
    dataset_admission::Release => "organization.dataset_admission.release",
    #[cfg(test)]
    projects::tests::WithoutProjects => "organization.projects.tests.without_projects",
    projects::Prepare => "organization.projects.prepare",
    projects::Change => "organization.projects.change",
    development::Set => "organization.development.set",
    development::descriptions::Replace => "organization.development.descriptions.replace",
    development::branches::Track => "organization.development.branches.track",
    development::branches::Promote => "organization.development.branches.promote",
    projects::ResolveIssue => "organization.projects.resolve_issue",
    #[cfg(test)]
    crate::tests::organization_sources::WithoutMembershipSources => "organization.tests.organization_sources.without_membership_sources",
    #[cfg(test)]
    crate::tests::organization_sources::SetInvitationDeadline => "organization.tests.organization_sources.set_invitation_deadline",
    #[cfg(test)]
    teams::tests::MaximumTeamVersion => "organization.teams.tests.maximum_team_version",
    #[cfg(test)]
    teams::tests::WithoutSources => "organization.teams.tests.without_sources",
    #[cfg(test)]
    teams::tests::FailedSourceStep => "organization.teams.tests.failed_source_step",
    #[cfg(test)]
    teams::tests::WithoutTeams => "organization.teams.tests.without_teams",
    #[cfg(test)]
    teams::tests::FailedStep => "organization.teams.tests.failed_step",
    teams::Prepare => "organization.teams.prepare",
    teams::Change => "organization.teams.change",
    membership::Prepare => "organization.membership.prepare",
    membership::Finalize => "organization.membership.finalize",
    membership::FinishOwnerNoEffect => "organization.membership.finish_owner_no_effect",
    teams::sync::SyncGroup => "organization.teams.sync.sync_group",
    teams::Cancel => "organization.teams.cancel",
    Bootstrap => "organization.bootstrap",
    repository_policy::Set => "organization.repository_policy.set",
    repositories::AuthorizeCreation => "organization.repositories.authorize_creation",
    repositories::InitializeCreationProperties => "organization.repositories.initialize_creation_properties",
    repositories::AuthorizeImportPublication => "organization.repositories.authorize_import_publication",
    rulesets::Replace => "organization.rulesets.replace",
    properties::SetSchema => "organization.properties.set_schema",
    integrations::Edit => "organization.integrations.edit",
    issue_types::Replace => "organization.issue_types.replace",
    properties::SetValues => "organization.properties.set_values",
    properties::InitializeImportValues => "organization.properties.initialize_import_values",
    properties::PrepareTransferValues => "organization.properties.prepare_transfer_values",
    properties::SetSelection => "organization.properties.set_selection",
    automation::Change => "organization.automation.change",
    Edit => "organization.edit",
    ChangeMember => "organization.change_member",
    FinalizeDeparture => "organization.finalize_departure",
    Invite => "organization.invite",
    CancelInvitation => "organization.cancel_invitation",
    DecideInvitation => "organization.decide_invitation",
}

#[cfg(test)]
mod tests;
