use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::application::{
    Mutation, MutationResult, Read, SqlValue, Transaction, invoke_mutation, invoke_read,
};
use super::{Error, Result};

pub(in crate::cells) const CLASS: &str = "Directory";
pub(in crate::cells) const NAMESPACE: &str = "DIRECTORY";
const MAX_VERSION: u64 = 9_007_199_254_740_991;
const SCHEMA_FORMAT: u64 = 3;
const COLUMNS: &str = "p.id, p.handle, p.name, p.version, p.created_at_ms, p.updated_at_ms";

mod accounts;
pub(crate) mod connections;
pub(crate) mod identities;
#[cfg(test)]
pub(crate) mod testing;
pub(crate) use accounts::RegisterAccounts;
pub(crate) mod avatar;
mod migration;
pub use migration::DirectoryState;
pub(crate) use migration::{GetDirectoryState, MigrateDirectory};
mod lookup;
mod search;
pub(crate) use search::{
    CompleteHandles, MentionCandidates, ResolveHandleAccounts, validate_handle_prefix,
};
pub(crate) mod issue_views;
pub(crate) mod notifications;
pub(crate) mod organizations;
mod profiles;
pub(crate) mod review_availability;
pub(crate) mod saved_replies;
pub(crate) use lookup::{
    AccountsExist, ActorSummary, LookupAccounts, LookupActors, LookupIdentities, LookupProfiles,
    LookupRoutingAccounts, RoutingLookup,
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
    const ID: u32 = 3;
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
    const ID: u32 = 4;
    type Input = Uuid;
    type Output = Option<ActorProfile>;
    fn execute(context: &mut Transaction<'_>, id: Uuid) -> Result<Self::Output> {
        if id.is_nil() {
            return Err(Error::Invalid("actor ID is invalid"));
        }
        profile(context, id)
    }
}
pub(crate) struct GetDirectoryRevision;
impl Read for GetDirectoryRevision {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 5;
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
        notifications::email::preparation::initialize(context)?;
    }
    let maintenance = matches!(
        (operation, mutation),
        (GetDirectoryState::ID, false) | (MigrateDirectory::ID, true)
    );
    #[cfg(test)]
    let maintenance = maintenance
        || (operation == migration::tests::InspectSource::ID && !mutation)
        || (operation == migration::tests::MarkPriorMigration::ID && mutation);
    if format(context)? != SCHEMA_FORMAT && !maintenance {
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
fn own_profile(context: &Transaction<'_>, identity: &IdentityKey) -> Result<Option<ActorProfile>> {
    let rows = context.query(
        &format!("SELECT {COLUMNS} FROM profiles p JOIN account_origins a ON a.account_id = p.id WHERE a.issuer = ? AND a.subject = ?"),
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

fn validate_operator_attribution(
    context: &Transaction<'_>,
    actor: Uuid,
    reason: &str,
) -> Result<()> {
    // Private management supplies attribution, not fresh login proof. Keep
    // the actor reference durable and the operator's reason explicit.
    if actor.is_nil()
        || reason.is_empty()
        || reason.trim() != reason
        || reason.chars().count() > 1000
        || reason.chars().any(char::is_control)
    {
        return Err(Error::Invalid(
            "Operator attribution needs an account and a 1–1000 character reason",
        ));
    }
    let rows = context.query(
        "SELECT 1 FROM accounts WHERE id = ?",
        &[SqlValue::Blob(actor.as_bytes().to_vec())],
    )?;
    if rows.rows.is_empty() {
        return Err(Error::Invalid(
            "Register the operator account before preparing identity state",
        ));
    }
    Ok(())
}

pub(in crate::cells) fn dispatch_read(
    context: &mut Transaction<'_>,
    id: u32,
    input: Value,
) -> Result<Value> {
    match id {
        connections::oidc_applications::GetOwner::ID => {
            invoke_read::<connections::oidc_applications::GetOwner>(context, input)
        }
        notifications::email::GetConsent::ID => {
            invoke_read::<notifications::email::GetConsent>(context, input)
        }
        notifications::email::preparation::GetState::ID => {
            invoke_read::<notifications::email::preparation::GetState>(context, input)
        }
        notifications::email::preparation::Inspect::ID => {
            invoke_read::<notifications::email::preparation::Inspect>(context, input)
        }
        #[cfg(test)]
        notifications::email::preparation::tests::ReadOriginal::ID => {
            invoke_read::<notifications::email::preparation::tests::ReadOriginal>(context, input)
        }

        identities::preparation::Status::ID => {
            invoke_read::<identities::preparation::Status>(context, input)
        }
        connections::platform::lifecycle::GetTestReceipt::ID => {
            invoke_read::<connections::platform::lifecycle::GetTestReceipt>(context, input)
        }
        connections::platform::lifecycle::GetTestCandidate::ID => {
            invoke_read::<connections::platform::lifecycle::GetTestCandidate>(context, input)
        }
        connections::platform::lifecycle::ListRuntime::ID => {
            invoke_read::<connections::platform::lifecycle::ListRuntime>(context, input)
        }
        connections::platform::lifecycle::GetRuntime::ID => {
            invoke_read::<connections::platform::lifecycle::GetRuntime>(context, input)
        }
        connections::platform::lifecycle::GetLifecycle::ID => {
            invoke_read::<connections::platform::lifecycle::GetLifecycle>(context, input)
        }
        connections::platform::lifecycle::ReadLifecycleAudit::ID => {
            invoke_read::<connections::platform::lifecycle::ReadLifecycleAudit>(context, input)
        }
        connections::platform::GetDraft::ID => {
            invoke_read::<connections::platform::GetDraft>(context, input)
        }
        connections::platform::ReadAudit::ID => {
            invoke_read::<connections::platform::ReadAudit>(context, input)
        }
        identities::GetBinding::ID => invoke_read::<identities::GetBinding>(context, input),
        identities::LookupIdentity::ID => invoke_read::<identities::LookupIdentity>(context, input),
        identities::ListAccountBindings::ID => {
            invoke_read::<identities::ListAccountBindings>(context, input)
        }
        identities::linking::ReadLinkResult::ID => {
            invoke_read::<identities::linking::ReadLinkResult>(context, input)
        }
        identities::linking::ReadLinkAudit::ID => {
            invoke_read::<identities::linking::ReadLinkAudit>(context, input)
        }
        identities::ReadAudit::ID => invoke_read::<identities::ReadAudit>(context, input),
        connections::GetConnectionOwner::ID => {
            invoke_read::<connections::GetConnectionOwner>(context, input)
        }
        <AccountsExist as Read>::ID => invoke_read::<AccountsExist>(context, input),
        <LookupAccounts as Read>::ID => invoke_read::<LookupAccounts>(context, input),
        <LookupProfiles as Read>::ID => invoke_read::<LookupProfiles>(context, input),
        <LookupIdentities as Read>::ID => invoke_read::<LookupIdentities>(context, input),
        LookupRoutingAccounts::ID => invoke_read::<LookupRoutingAccounts>(context, input),
        review_availability::GetAvailability::ID => {
            invoke_read::<review_availability::GetAvailability>(context, input)
        }
        avatar::GetOwnAvatar::ID => invoke_read::<avatar::GetOwnAvatar>(context, input),
        #[cfg(test)]
        migration::tests::InspectSource::ID => {
            invoke_read::<migration::tests::InspectSource>(context, input)
        }
        GetDirectoryState::ID => invoke_read::<GetDirectoryState>(context, input),
        GetOwnProfile::ID => invoke_read::<GetOwnProfile>(context, input),
        GetActor::ID => invoke_read::<GetActor>(context, input),
        GetDirectoryRevision::ID => invoke_read::<GetDirectoryRevision>(context, input),
        LookupActors::ID => invoke_read::<LookupActors>(context, input),
        ResolveHandleAccounts::ID => invoke_read::<ResolveHandleAccounts>(context, input),
        CompleteHandles::ID => invoke_read::<CompleteHandles>(context, input),
        MentionCandidates::ID => invoke_read::<MentionCandidates>(context, input),
        notifications::List::ID => invoke_read::<notifications::List>(context, input),
        notifications::filters::ListFilters::ID => {
            invoke_read::<notifications::filters::ListFilters>(context, input)
        }
        notifications::email::ReadEmail::ID => {
            invoke_read::<notifications::email::ReadEmail>(context, input)
        }
        notifications::email::MailPending::ID => {
            invoke_read::<notifications::email::MailPending>(context, input)
        }
        notifications::email::MailDestination::ID => {
            invoke_read::<notifications::email::MailDestination>(context, input)
        }
        #[cfg(test)]
        notifications::InspectFiled::ID => {
            invoke_read::<notifications::InspectFiled>(context, input)
        }
        notifications::CheckSelection::ID => {
            invoke_read::<notifications::CheckSelection>(context, input)
        }
        notifications::ResolveHandlesAt::ID => {
            invoke_read::<notifications::ResolveHandlesAt>(context, input)
        }
        issue_views::ListViews::ID => invoke_read::<issue_views::ListViews>(context, input),
        saved_replies::ListSavedReplies::ID => {
            invoke_read::<saved_replies::ListSavedReplies>(context, input)
        }
        organizations::Candidates::ID => invoke_read::<organizations::Candidates>(context, input),
        organizations::ResolveOrganizationHandle::ID => {
            invoke_read::<organizations::ResolveOrganizationHandle>(context, input)
        }
        organizations::GetOrganizationHandle::ID => {
            invoke_read::<organizations::GetOrganizationHandle>(context, input)
        }
        _ => Err(Error::Invalid("unknown directory query")),
    }
}
pub(in crate::cells) fn dispatch_mutation(
    context: &mut Transaction<'_>,
    id: u32,
    input: Value,
) -> Result<MutationResult<Value>> {
    match id {
        #[cfg(test)]
        testing::RemoveAccountRow::ID => {
            invoke_mutation::<testing::RemoveAccountRow>(context, input)
        }
        notifications::email::preparation::Prepare::ID => {
            invoke_mutation::<notifications::email::preparation::Prepare>(context, input)
        }
        #[cfg(test)]
        notifications::email::preparation::tests::SeedPriorPreparation::ID => {
            invoke_mutation::<notifications::email::preparation::tests::SeedPriorPreparation>(
                context, input,
            )
        }
        #[cfg(test)]
        notifications::email::preparation::tests::SeedRetained::ID => invoke_mutation::<
            notifications::email::preparation::tests::SeedRetained,
        >(context, input),

        identities::preparation::Prepare::ID => {
            invoke_mutation::<identities::preparation::Prepare>(context, input)
        }
        #[cfg(test)]
        connections::oidc_applications::tests::ForgetReservation::ID => invoke_mutation::<
            connections::oidc_applications::tests::ForgetReservation,
        >(context, input),
        connections::oidc_applications::Reserve::ID => {
            invoke_mutation::<connections::oidc_applications::Reserve>(context, input)
        }
        connections::platform::lifecycle::RecordTest::ID => {
            invoke_mutation::<connections::platform::lifecycle::RecordTest>(context, input)
        }
        connections::platform::lifecycle::Activate::ID => {
            invoke_mutation::<connections::platform::lifecycle::Activate>(context, input)
        }
        connections::platform::lifecycle::Disable::ID => {
            invoke_mutation::<connections::platform::lifecycle::Disable>(context, input)
        }
        connections::platform::SetDraft::ID => {
            invoke_mutation::<connections::platform::SetDraft>(context, input)
        }
        identities::login::RegisterVerified::ID => {
            invoke_mutation::<identities::login::RegisterVerified>(context, input)
        }
        identities::RegisterProvisioned::ID => {
            invoke_mutation::<identities::RegisterProvisioned>(context, input)
        }
        identities::linking::LinkVerified::ID => {
            invoke_mutation::<identities::linking::LinkVerified>(context, input)
        }
        identities::OperatorSetBinding::ID => {
            invoke_mutation::<identities::OperatorSetBinding>(context, input)
        }
        connections::ClaimConnection::ID => {
            invoke_mutation::<connections::ClaimConnection>(context, input)
        }
        #[cfg(test)]
        migration::tests::SeedVersionOne::ID => {
            invoke_mutation::<migration::tests::SeedVersionOne>(context, input)
        }
        #[cfg(test)]
        migration::tests::SeedVersionTwo::ID => {
            invoke_mutation::<migration::tests::SeedVersionTwo>(context, input)
        }
        #[cfg(test)]
        migration::tests::MarkPriorMigration::ID => {
            invoke_mutation::<migration::tests::MarkPriorMigration>(context, input)
        }
        MigrateDirectory::ID => invoke_mutation::<MigrateDirectory>(context, input),
        RegisterAccounts::ID => invoke_mutation::<RegisterAccounts>(context, input),
        organizations::RecordCandidate::ID => {
            invoke_mutation::<organizations::RecordCandidate>(context, input)
        }
        organizations::ClaimOrganizationHandle::ID => {
            invoke_mutation::<organizations::ClaimOrganizationHandle>(context, input)
        }
        CreateProfile::ID => invoke_mutation::<CreateProfile>(context, input),
        EditProfile::ID => invoke_mutation::<EditProfile>(context, input),
        review_availability::SetAvailability::ID => {
            invoke_mutation::<review_availability::SetAvailability>(context, input)
        }
        avatar::SetOwnAvatar::ID => invoke_mutation::<avatar::SetOwnAvatar>(context, input),
        notifications::Deliver::ID => invoke_mutation::<notifications::Deliver>(context, input),
        notifications::filters::UpdateFilters::ID => {
            invoke_mutation::<notifications::filters::UpdateFilters>(context, input)
        }
        notifications::email::BindEmail::ID => {
            invoke_mutation::<notifications::email::BindEmail>(context, input)
        }
        notifications::email::SetEmail::ID => {
            invoke_mutation::<notifications::email::SetEmail>(context, input)
        }
        notifications::email::ClaimMail::ID => {
            invoke_mutation::<notifications::email::ClaimMail>(context, input)
        }
        notifications::email::FinishMail::ID => {
            invoke_mutation::<notifications::email::FinishMail>(context, input)
        }
        notifications::email::QueueTransferMail::ID => {
            invoke_mutation::<notifications::email::QueueTransferMail>(context, input)
        }
        notifications::email::QueueInvitationMail::ID => {
            invoke_mutation::<notifications::email::QueueInvitationMail>(context, input)
        }
        notifications::SetState::ID => invoke_mutation::<notifications::SetState>(context, input),
        notifications::SweepFiling::ID => {
            invoke_mutation::<notifications::SweepFiling>(context, input)
        }
        #[cfg(test)]
        notifications::AgeFiled::ID => invoke_mutation::<notifications::AgeFiled>(context, input),
        issue_views::ReplaceViews::ID => {
            invoke_mutation::<issue_views::ReplaceViews>(context, input)
        }
        saved_replies::PutSavedReply::ID => {
            invoke_mutation::<saved_replies::PutSavedReply>(context, input)
        }
        saved_replies::DeleteSavedReply::ID => {
            invoke_mutation::<saved_replies::DeleteSavedReply>(context, input)
        }
        _ => Err(Error::Invalid("unknown directory command")),
    }
}

#[cfg(test)]
mod tests;

pub(in crate::cells) fn authorize(
    context: &mut Transaction<'_>,
    operation: u32,
    mutation: bool,
    input: &Value,
) -> Result<()> {
    if mutation && operation == connections::oidc_applications::Reserve::ID {
        connections::oidc_applications::authorize(
            context,
            &serde_json::from_value(input.clone())?,
        )?;
    }
    if mutation && operation == identities::linking::LinkVerified::ID {
        identities::linking::authorize(context, &serde_json::from_value(input.clone())?)?;
    }
    Ok(())
}
