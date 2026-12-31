use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::application::{Mutation, MutationResult, Read, SqlValue, Transaction};
use super::{Error, OperationId, Result};

pub(super) use crab_server_cell_protocol::bindings::{
    DIRECTORY_CLASS as CLASS, DIRECTORY_NAMESPACE as NAMESPACE,
};
const MAX_VERSION: u64 = 9_007_199_254_740_991;
const COLUMNS: &str = "p.id, p.handle, p.name, p.version, p.created_at_ms, p.updated_at_ms";

mod accounts;
pub(crate) mod security_audit;
pub(crate) mod sql_quota;
pub(crate) use accounts::RegisterAccounts;
pub(crate) mod avatar;
mod migration;
pub use migration::DirectoryState;
pub(crate) use migration::{GetDirectoryState, MigrateDirectory};
mod lookup;
mod search;
pub(crate) use search::{
    CompleteHandles, MentionCandidate, MentionCandidates, MentionSearch, ResolveHandles,
    validate_handle_prefix,
};
pub(crate) mod issue_views;
pub(crate) mod notifications;
pub(crate) mod organizations;
mod profiles;
pub(crate) mod review_availability;
pub(crate) mod saved_replies;
pub(crate) use lookup::{
    AccountsExist, ActorSummary, LookupAccounts, LookupActors, LookupIdentities, LookupProfiles,
    LookupRoutingIdentities, RoutingLookup,
};
pub(crate) use profiles::{
    CreateProfile, CreateProfileInput, EditProfile, EditProfileInput, ProfileOutcome,
    validate_handle, validate_profile,
};

// Authentication keys stay private to native commands. Public records expose
// only the randomly allocated actor ID and the actor's chosen profile fields.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct IdentityKey {
    pub issuer: String,
    pub subject: String,
}

impl IdentityKey {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.issuer.is_empty()
            || self.issuer.chars().count() > 4096
            || self.subject.is_empty()
            || self.subject.chars().count() > 1024
            || self.issuer.chars().any(char::is_control)
            || self.subject.chars().any(char::is_control)
        {
            return Err(Error::Invalid("actor identity is invalid"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct ActorProfile {
    pub id: Uuid,
    pub handle: String,
    pub name: String,
    pub version: u64,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub avatar: Option<avatar::AvatarConfig>,
}

impl TryFrom<&[SqlValue]> for ActorProfile {
    type Error = Error;

    fn try_from(row: &[SqlValue]) -> Result<Self> {
        let [
            SqlValue::Blob(id),
            SqlValue::Text(handle),
            SqlValue::Text(name),
            SqlValue::Integer(version),
            SqlValue::Integer(created),
            SqlValue::Integer(updated),
        ] = row
        else {
            return Err(Error::Invalid("actor profile record is invalid"));
        };
        Ok(Self {
            id: Uuid::from_slice(id).map_err(Error::sdk)?,
            handle: handle.clone(),
            name: name.clone(),
            version: u64::try_from(*version)
                .map_err(|_| Error::Invalid("actor version is negative"))?,
            created_at_ms: u64::try_from(*created)
                .map_err(|_| Error::Invalid("actor timestamp is negative"))?,
            updated_at_ms: u64::try_from(*updated)
                .map_err(|_| Error::Invalid("actor timestamp is negative"))?,
            avatar: None,
        })
    }
}

pub(crate) struct GetOwnProfile;

impl Read for GetOwnProfile {
    const CLASS: &'static str = CLASS;
    type Input = IdentityKey;
    type Output = Option<ActorProfile>;

    fn execute(context: &mut Transaction<'_>, identity: IdentityKey) -> Result<Self::Output> {
        identity.validate()?;
        own_profile(context, &identity)
    }
}

pub(crate) struct GetActor;

impl Read for GetActor {
    const CLASS: &'static str = CLASS;
    type Input = Uuid;
    type Output = Option<ActorProfile>;

    fn execute(context: &mut Transaction<'_>, id: Uuid) -> Result<Self::Output> {
        if id.is_nil() {
            return Err(Error::Invalid("actor ID is invalid"));
        }
        profile(context, id)
    }
}

pub(crate) struct GetActorByHandle;

impl Read for GetActorByHandle {
    const CLASS: &'static str = CLASS;
    type Input = String;
    type Output = Option<ActorProfile>;

    fn execute(context: &mut Transaction<'_>, handle: String) -> Result<Self::Output> {
        validate_handle(&handle).map_err(Error::Invalid)?;
        profile_by_handle(context, &handle)
    }
}

pub(crate) struct GetDirectoryRevision;

impl Read for GetDirectoryRevision {
    const CLASS: &'static str = CLASS;
    type Input = ();
    type Output = u64;

    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<Self::Output> {
        let row = context.query(
            "SELECT app_revision FROM directory_identity WHERE singleton = 1",
            &[],
        )?;
        match row.rows.first().map(Vec::as_slice) {
            Some([SqlValue::Integer(value)]) => {
                u64::try_from(*value).map_err(|_| Error::Invalid("directory revision is negative"))
            }
            _ => Err(Error::Invalid("directory revision is missing")),
        }
    }
}

pub(in crate::cells) fn initialize(
    context: &Transaction<'_>,
    create: bool,
    operation: u32,
    mutation: bool,
) -> Result<()> {
    let tables = context.query(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'directory_identity'",
        &[],
    )?;
    if tables.rows.is_empty() {
        if !create {
            return Err(Error::NotInitialized);
        }
        context.install_schema(include_str!("identity.sql"))?;
        context.install_schema(include_str!("schema.sql"))?;
        context.install_schema(include_str!("accounts/schema.sql"))?;
        context.install_schema(include_str!("profiles/schema.sql"))?;
    }
    let maintenance = matches!(
        (operation, mutation),
        (GetDirectoryState::ID, false) | (MigrateDirectory::ID, true)
    );
    #[cfg(test)]
    let maintenance = maintenance || (operation == migration::InspectSource::ID && !mutation);
    if format(context)? != 2 && !maintenance {
        return Err(Error::SchemaUnavailable);
    }
    Ok(())
}

fn format(context: &Transaction<'_>) -> Result<u64> {
    let rows = context.query(
        "SELECT format FROM directory_identity WHERE singleton = 1",
        &[],
    )?;
    match rows.rows.first().map(Vec::as_slice) {
        Some([SqlValue::Integer(format)]) => u64::try_from(*format)
            .map_err(|_| Error::Invalid("directory schema identity is invalid")),
        _ => Err(Error::Invalid("directory schema identity is invalid")),
    }
}

fn profile(context: &Transaction<'_>, id: Uuid) -> Result<Option<ActorProfile>> {
    let rows = context.query(
        &format!("SELECT {COLUMNS} FROM profiles p WHERE p.id = ?"),
        &[SqlValue::Blob(id.as_bytes().to_vec())],
    )?;
    let Some(row) = rows.rows.first() else {
        return Ok(None);
    };
    let mut actor = ActorProfile::try_from(row.as_slice())?;
    actor.avatar = avatar::load(context, actor.id)?;
    Ok(Some(actor))
}

fn profile_by_handle(context: &Transaction<'_>, handle: &str) -> Result<Option<ActorProfile>> {
    let rows = context.query(
        &format!("SELECT {COLUMNS} FROM profiles p WHERE p.handle = ?"),
        &[SqlValue::Text(handle.into())],
    )?;
    let Some(row) = rows.rows.first() else {
        return Ok(None);
    };
    let mut actor = ActorProfile::try_from(row.as_slice())?;
    actor.avatar = avatar::load(context, actor.id)?;
    Ok(Some(actor))
}

fn own_profile(context: &Transaction<'_>, identity: &IdentityKey) -> Result<Option<ActorProfile>> {
    let rows = context.query(
        &format!("SELECT {COLUMNS} FROM profiles p JOIN accounts a ON a.id = p.id WHERE a.issuer = ? AND a.subject = ?"),
        &[
            SqlValue::Text(identity.issuer.clone()),
            SqlValue::Text(identity.subject.clone()),
        ],
    )?;
    let Some(row) = rows.rows.first() else {
        return Ok(None);
    };
    let mut actor = ActorProfile::try_from(row.as_slice())?;
    actor.avatar = avatar::load(context, actor.id)?;
    Ok(Some(actor))
}

fn advance(context: &Transaction<'_>) -> Result<()> {
    let result = context.query("UPDATE directory_identity SET app_revision = app_revision + 1 WHERE singleton = 1 AND app_revision < 9007199254740991", &[])?;
    if result.rows_affected != 1 {
        return Err(Error::Invalid("directory revision limit reached"));
    }
    Ok(())
}

crate::cells::operation::dispatch! {
    Read dispatch_read, "unknown directory query";
    security_audit::GetStatus => "directory.security_audit.get_status",
    security_audit::Export => "directory.security_audit.export",
    AccountsExist => "directory.accounts_exist",
    LookupAccounts => "directory.lookup_accounts",
    LookupProfiles => "directory.lookup_profiles",
    LookupIdentities => "directory.lookup_identities",
    LookupRoutingIdentities => "directory.lookup_routing_identities",
    review_availability::GetAvailability => "directory.review_availability.get_availability",
    avatar::Portraits => "directory.avatar.portraits",
    avatar::GetOwnAvatar => "directory.avatar.get_own_avatar",
    #[cfg(test)]
    migration::InspectSource => "directory.migration.inspect_source",
    GetDirectoryState => "directory.get_directory_state",
    GetOwnProfile => "directory.get_own_profile",
    GetActor => "directory.get_actor",
    GetActorByHandle => "directory.get_actor_by_handle",
    GetDirectoryRevision => "directory.get_directory_revision",
    LookupActors => "directory.lookup_actors",
    ResolveHandles => "directory.resolve_handles",
    CompleteHandles => "directory.complete_handles",
    MentionCandidates => "directory.mention_candidates",
    notifications::List => "directory.notifications.list",
    notifications::filters::ListFilters => "directory.notifications.filters.list_filters",
    notifications::email::ReadEmail => "directory.notifications.email.read_email",
    notifications::email::MailPending => "directory.notifications.email.mail_pending",
    notifications::email::MailDestination => "directory.notifications.email.mail_destination",
    #[cfg(test)]
    notifications::InspectFiled => "directory.notifications.inspect_filed",
    notifications::CheckSelection => "directory.notifications.check_selection",
    notifications::ResolveHandlesAt => "directory.notifications.resolve_handles_at",
    issue_views::ListViews => "directory.issue_views.list_views",
    saved_replies::ListSavedReplies => "directory.saved_replies.list_saved_replies",
    organizations::Candidates => "directory.organizations.candidates",
    organizations::ResolveOrganizationHandle => "directory.organizations.resolve_organization_handle",
    organizations::GetOrganizationHandle => "directory.organizations.get_organization_handle",
}

crate::cells::operation::dispatch! {
    Mutation dispatch_mutation, "unknown directory command";
    sql_quota::Change => "directory.sql_quota.change",
    security_audit::Prepare => "directory.security_audit.prepare",
    security_audit::Append => "directory.security_audit.append",
    #[cfg(test)]
    migration::SeedVersionOne => "directory.migration.seed_version_one",
    MigrateDirectory => "directory.migrate_directory",
    RegisterAccounts => "directory.register_accounts",
    organizations::RecordCandidate => "directory.organizations.record_candidate",
    organizations::ClaimOrganizationHandle => "directory.organizations.claim_organization_handle",
    CreateProfile => "directory.create_profile",
    EditProfile => "directory.edit_profile",
    review_availability::SetAvailability => "directory.review_availability.set_availability",
    avatar::SetPhoto => "directory.avatar.set_photo",
    avatar::SetOwnAvatar => "directory.avatar.set_own_avatar",
    notifications::Deliver => "directory.notifications.deliver",
    notifications::filters::UpdateFilters => "directory.notifications.filters.update_filters",
    notifications::email::BindEmail => "directory.notifications.email.bind_email",
    notifications::email::SetEmail => "directory.notifications.email.set_email",
    notifications::email::ClaimMail => "directory.notifications.email.claim_mail",
    notifications::email::FinishMail => "directory.notifications.email.finish_mail",
    notifications::email::QueueTransferMail => "directory.notifications.email.queue_transfer_mail",
    notifications::email::QueueInvitationMail => "directory.notifications.email.queue_invitation_mail",
    notifications::SetState => "directory.notifications.set_state",
    notifications::SweepFiling => "directory.notifications.sweep_filing",
    #[cfg(test)]
    notifications::AgeFiled => "directory.notifications.age_filed",
    issue_views::ReplaceViews => "directory.issue_views.replace_views",
    saved_replies::PutSavedReply => "directory.saved_replies.put_saved_reply",
    saved_replies::DeleteSavedReply => "directory.saved_replies.delete_saved_reply",
}

#[cfg(test)]
mod tests;
