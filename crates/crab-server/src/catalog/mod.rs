pub(crate) mod attributes;
pub(crate) mod audit;
pub(crate) mod collaborators;
pub(crate) mod deletion;
pub(crate) mod description;
pub(crate) mod forking;
pub mod import_recovery;
pub(crate) mod membership_changes;
pub(crate) mod outside_removal;
mod read;
mod rename;
pub(crate) mod topics;
pub(crate) mod transfer;
pub(crate) mod visibility;
pub(crate) use rename::Rename;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::RwLock;

#[cfg(test)]
use bytes::Bytes;
use crab_storage::{ETag, StorageError};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    BranchProtection, RepositoryAccess, RepositoryConfig, RepositoryGroup, RepositoryMember,
    storage_root::{POLICY_LEASE_RESOURCE, POLICY_LEASE_TTL, StorageRoot},
};

mod cellar;

fn stable_identity(value: &ETag) -> bool {
    value
        .e_tag
        .as_deref()
        .is_some_and(|s| !s.is_empty() && !s.starts_with("W/"))
        || value
            .version
            .as_deref()
            .is_some_and(|s| !s.is_empty() && s != "null")
}

const SCHEMA_VERSION: u32 = 3;
#[cfg(test)]
const MAX_CATALOG_BYTES: u64 = 8 * 1024 * 1024;
const MAX_REPOSITORIES: usize = 10_000;
pub(crate) const MAX_CAS_ATTEMPTS: usize = 8;
#[cfg(test)]
const CATALOG_FIXTURE_PATH: &str = ".crab/http-server/v1/catalog.json";
const MEMBERSHIP_AUDIT_RELATIVE_PREFIX: &str = ".crab/http-server/v1/audit/membership";

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("offline import recovery was cancelled")]
    RecoveryCancelled,
    #[error("repository coordination failed")]
    RecoveryCoordination(#[from] crab_coordination::CoordinationError),
    #[error("durable import recovery evidence could not be read")]
    ImportJob(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("repository catalog storage failed")]
    Storage(#[from] StorageError),
    #[error("repository catalog encoding failed")]
    Json(#[from] serde_json::Error),
    #[error("repository catalog Cellar operation failed")]
    Cell(#[from] crate::cells::Error),
    #[error("repository catalog is invalid: {0}")]
    Invalid(&'static str),
    #[error("repository destination is already in use")]
    NameUnavailable,
    #[error("repository catalog changed concurrently")]
    Conflict,
    #[error("repository is not present in the catalog")]
    NotFound,
    #[error("repository initialization failed")]
    Initialize(#[from] crab_write::WriteError),
    #[error("repository metadata validation failed")]
    Metadata(#[from] crab_metadata::error::MetadataError),
    #[error("repository content validation failed")]
    Read(#[from] crab_read::ReadError),
    #[error("repository format upgrade failed")]
    FormatUpgrade(#[source] Box<crab_remote::checkpoint::CheckpointError>),
    #[error(
        "repository has no existing Git root; restore it or resume repository creation/import before retrying"
    )]
    UpgradeRootMissing(#[source] StorageError),
    #[error("organization access publication lease failed")]
    AccessLease(#[source] crab_remote::publication::Error),
}

/// Proof required when registering an existing storage placement.
pub enum Adoption<'a> {
    /// The operator has stopped publication and GC.
    Offline(Option<&'a str>),
    /// The enrolled direct publisher remains authoritative until explicit activation.
    Live(Uuid),
}

impl From<crab_remote::checkpoint::CheckpointError> for CatalogError {
    fn from(source: crab_remote::checkpoint::CheckpointError) -> Self {
        Self::FormatUpgrade(Box::new(source))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CatalogRecord {
    pub id: Uuid,
    pub owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) created_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) metadata_updated_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) import_published_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) billing_transfer: Option<transfer::BillingTransfer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<Uuid>,
    #[serde(
        default,
        skip_serializing_if = "RepositoryBaseline::inherits_organization"
    )]
    fork_baseline: RepositoryBaseline,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) fork_owner: Option<MembershipActor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) personal_owner: Option<MembershipActor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) fork_creator: Option<MembershipActor>,
    pub name: String,
    pub prefix: String,
    pub placement_generation: u64,
    #[serde(default, skip_serializing_if = "ownership_epoch_is_initial")]
    pub(crate) ownership_epoch: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) property_seed: Option<Uuid>,
    pub application: RepositoryApplicationState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hub_reservation: Option<HubReservation>,
    // The creation request matches the original description on replay.
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description_edit: Option<description::Description>,
    #[serde(default, skip_serializing_if = "topics::Topics::is_initial")]
    pub(crate) topics: topics::Topics,
    #[serde(default, skip_serializing_if = "attributes::Attributes::is_initial")]
    pub(crate) attributes: attributes::Attributes,
    #[serde(default, skip_serializing_if = "forking::Forking::is_initial")]
    pub(crate) forking: forking::Forking,
    // The immutable reservation intent survives later visibility changes.
    #[serde(default, skip_serializing_if = "visibility::Visibility::is_private")]
    pub(crate) creation_visibility: visibility::Visibility,
    #[serde(default, skip_serializing_if = "visibility::Setting::is_initial")]
    pub(crate) visibility: visibility::Setting,
    pub members: Vec<RepositoryMember>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<RepositoryGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) organization: Option<OrganizationAccess>,
    pub protected_branches: Vec<BranchProtection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    naming: Option<rename::Naming>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) transfer: Option<transfer::Offer>,
    // Set only when an import reserves the record, so a mirror is read-only
    // from the moment its refs become visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mirror: Option<PullMirror>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct HubReservation {
    request_id: Uuid,
    actor: MembershipActor,
}

/// Upstream whose branches and tags a read-only pull mirror follows.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PullMirror {
    /// Normalized credential-free clone URL from the import allowlist.
    pub(crate) source: String,
}

pub(crate) const MAX_TEAM_GRANTS: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct OrganizationAccess {
    pub id: Uuid,
    pub teams: Vec<TeamGrant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct TeamGrant {
    pub team: Uuid,
    pub access: crate::RepositoryAccess,
}

impl OrganizationAccess {
    pub(crate) fn validate(&self) -> Result<(), CatalogError> {
        let mut unique = HashSet::new();
        if self.id.is_nil()
            || self.teams.len() > MAX_TEAM_GRANTS
            || self
                .teams
                .iter()
                .any(|grant| grant.team.is_nil() || !unique.insert(grant.team))
        {
            return Err(CatalogError::Invalid(
                "team grants need a valid organization and at most 100 unique teams",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RepositoryApplicationState {
    EmptyCellPending,
    GitImportPending,
    CellReady,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CatalogDocument {
    pub schema_version: u32,
    pub version: u64,
    pub repositories: Vec<CatalogRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) deleted_repositories: Vec<deletion::DeletedRepository>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) retired_imports: Vec<import_recovery::RetiredImport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub membership_audit_head: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    organization_audit_heads: BTreeMap<Uuid, audit::Position>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pending_membership_audit: Option<audit::AccessAudit>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) pending_membership_changes: BTreeMap<Uuid, membership_changes::Pending>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    former_repository_grants: BTreeMap<Uuid, BTreeMap<Uuid, membership_changes::FormerGrants>>,
}

/// Revision-bound replacement of direct members and OIDC group grants.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AccessUpdate {
    pub expected_revision: u64,
    pub members: Vec<RepositoryMember>,
    pub groups: Vec<RepositoryGroup>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MembershipActor {
    pub issuer: String,
    pub subject: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MembershipSnapshot {
    pub repository_id: Uuid,
    pub revision: u64,
    #[serde(skip)]
    pub(crate) renamed: bool,
    #[serde(skip)]
    pub(crate) ownership_epoch: u32,
    #[serde(skip)]
    pub(crate) placement_generation: u64,
    #[serde(skip)]
    pub(crate) storage_prefix: String,
    #[serde(skip)]
    pub(crate) name: String,
    #[serde(skip)]
    pub(crate) visibility: visibility::Visibility,
    #[serde(skip)]
    pub(crate) forked_from: Option<Uuid>,
    #[serde(skip)]
    pub(crate) fork_owner: Option<MembershipActor>,
    #[serde(skip)]
    pub(crate) fork_destination: Option<Uuid>,
    #[serde(skip)]
    pub(crate) fork_creator: Option<ForkCreatorAccess>,
    #[serde(skip)]
    pub(crate) baseline: RepositoryBaseline,
    pub members: Vec<RepositoryMember>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<RepositoryGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) organization: Option<OrganizationAccess>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ForkCreatorAccess {
    pub(crate) actor: MembershipActor,
    pub(crate) source_baseline: RepositoryBaseline,
    pub(crate) source_member: Option<RepositoryMember>,
    pub(crate) source_groups: Vec<RepositoryGroup>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RepositoryBaseline {
    #[default]
    Organization,
    None,
    Read,
    Write,
    Admin,
}

impl RepositoryBaseline {
    pub(crate) fn capture(access: Option<RepositoryAccess>) -> Result<Self, CatalogError> {
        match access {
            None => Ok(Self::None),
            Some(RepositoryAccess::Read) => Ok(Self::Read),
            Some(RepositoryAccess::Write) => Ok(Self::Write),
            Some(RepositoryAccess::Admin) => Ok(Self::Admin),
            _ => Err(CatalogError::Invalid("invalid base repository permission")),
        }
    }

    fn inherits_organization(&self) -> bool {
        *self == Self::Organization
    }

    pub(crate) fn resolve(
        self,
        organization: Option<RepositoryAccess>,
    ) -> Option<RepositoryAccess> {
        match self {
            Self::Organization => organization,
            Self::None => None,
            Self::Read => Some(RepositoryAccess::Read),
            Self::Write => Some(RepositoryAccess::Write),
            Self::Admin => Some(RepositoryAccess::Admin),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MembershipAuditEvent {
    pub id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<Uuid>,
    pub actor: MembershipActor,
    pub previous_members_digest: String,
    pub new_members_digest: String,
    pub repository_version: u64,
    pub occurred_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    organizations: Vec<audit::Scope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outside_grants: Option<audit::OutsideGrantChange>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    lifecycle: Vec<audit::RepositoryEpoch>,
}

impl Default for CatalogDocument {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            version: 0,
            repositories: Vec::new(),
            deleted_repositories: Vec::new(),
            retired_imports: Vec::new(),
            membership_audit_head: None,
            organization_audit_heads: BTreeMap::new(),
            pending_membership_audit: None,
            pending_membership_changes: BTreeMap::new(),
            former_repository_grants: BTreeMap::new(),
        }
    }
}

impl CatalogDocument {
    fn matches_repository_context(&self, authorized: &Self, repository: Uuid) -> bool {
        let current = self.repository_by_id(repository);
        if current != authorized.repository_by_id(repository) {
            return false;
        }
        current
            .and_then(|record| record.forked_from)
            .is_none_or(|id| self.repository_by_id(id) == authorized.repository_by_id(id))
    }

    /// Whether every repository at this owner address belongs to `expected`.
    ///
    /// `expected` identifies the single owning account, organization, or
    /// unmanaged scope. An unused address is available.
    pub(crate) fn namespace_bound_to(&self, owner: &str, expected: &NamespaceOwner) -> bool {
        self.repositories
            .iter()
            .filter(|record| record.owner.eq_ignore_ascii_case(owner))
            .all(|record| &record.namespace_owner() == expected)
    }

    pub(crate) fn membership_snapshot(
        &self,
        record: &CatalogRecord,
    ) -> Result<MembershipSnapshot, CatalogError> {
        let source = record.access_record(
            record
                .forked_from
                .and_then(|id| self.repositories.iter().find(|source| source.id == id)),
        )?;
        Ok(record.access_snapshot(self.version, source))
    }

    fn validate(&self, root: &StorageRoot) -> Result<(), CatalogError> {
        if self.schema_version != SCHEMA_VERSION
            || self.repositories.len()
                + self.deleted_repositories.len()
                + self.retired_imports.len()
                > MAX_REPOSITORIES
            || self
                .pending_membership_changes
                .iter()
                .any(|(organization, pending)| {
                    organization.is_nil() || !pending.valid(*organization)
                })
            || self
                .former_repository_grants
                .iter()
                .any(|(organization, members)| {
                    organization.is_nil()
                        || members.is_empty()
                        || members
                            .iter()
                            .any(|(actor, grants)| actor.is_nil() || !grants.valid())
                })
        {
            return Err(CatalogError::Invalid(
                "unsupported schema or repository count",
            ));
        }
        if let Some(event) = &self.pending_membership_audit {
            if !event.position().valid(self.version)
                || !event.valid()
                || !self.valid_pending_scopes(event)
                || event.previous() != self.membership_audit_head.as_deref()
            {
                return Err(CatalogError::Invalid("membership audit event is invalid"));
            }
            event.validate_catalog(self)?;
        }
        if self
            .membership_audit_head
            .as_ref()
            .is_some_and(|path| !valid_audit_path(path))
        {
            return Err(CatalogError::Invalid("membership audit chain is invalid"));
        }
        if self
            .organization_audit_heads
            .iter()
            .any(|(owner, position)| owner.is_nil() || !position.valid(self.version))
        {
            return Err(CatalogError::Invalid("organization audit chain is invalid"));
        }
        let records: HashMap<_, _> = self
            .repositories
            .iter()
            .map(|record| (record.id, record))
            .collect();
        if records.len() != self.repositories.len() {
            return Err(CatalogError::Invalid("repository IDs must be unique"));
        }
        let mut names = HashSet::new();
        let mut prefixes = HashSet::new();
        let mut namespaces = HashMap::new();
        for record in &self.repositories {
            if record.placement_generation == 0
                || !record.timestamps_valid()
                || record.ownership_epoch > record.name_version()
                || !record.property_seed_valid()
                || !record.fork_baseline_valid()
                || !record.fork_creator_valid()
                || !record.hub_reservation_valid()
                || (record.visibility.value.is_public()
                    && record.application != RepositoryApplicationState::CellReady)
                || !names.insert((record.owner.to_lowercase(), record.name.to_lowercase()))
                || !prefixes.insert(record.prefix.clone())
            {
                return Err(CatalogError::Invalid(
                    "repository IDs, names, prefixes, and placement generations must be valid and unique",
                ));
            }
            if let Some(owner) = &record.fork_owner
                && (record.forked_from.is_none()
                    || !valid_actor(owner)
                    || !valid_account_address(&record.owner))
            {
                return Err(CatalogError::Invalid("personal fork owner is invalid"));
            }
            if let Some(owner) = &record.personal_owner
                && (record.organization.is_some()
                    || !valid_actor(owner)
                    || !valid_account_address(&record.owner))
            {
                return Err(CatalogError::Invalid(
                    "personal repository owner is invalid",
                ));
            }
            // A username or organization handle can change. One owner address
            // must never mix repositories from different owners.
            let namespace_owner = record.namespace_owner();
            if *namespaces
                .entry(record.owner.to_lowercase())
                .or_insert_with(|| namespace_owner.clone())
                != namespace_owner
            {
                return Err(CatalogError::Invalid(
                    "an owner namespace belongs to one account or organization",
                ));
            }
            if record
                .description_edit
                .as_ref()
                .is_some_and(|edit| !edit.valid_saved())
                || !record.topics.valid_saved()
                || !record.attributes.valid_saved()
                || !record.forking.valid_saved()
                || !record.visibility.valid_saved()
            {
                return Err(CatalogError::Invalid("repository metadata is invalid"));
            }
            if let Some(upstream) = record.forked_from {
                record.access_record(records.get(&upstream).copied())?;
                if record.is_public_fork() {
                    if record.fork_owner.is_some()
                        || record.fork_creator.is_some()
                        || !record.fork_baseline.inherits_organization()
                        || (record.application == RepositoryApplicationState::CellReady
                            && !record.visibility.value.is_public())
                    {
                        return Err(CatalogError::Invalid(
                            "Public forks must retain their own access",
                        ));
                    }
                } else if record.visibility.value.is_public()
                    || !record.members.is_empty()
                    || !record.groups.is_empty()
                    || record
                        .organization
                        .as_ref()
                        .is_some_and(|access| !access.teams.is_empty())
                {
                    return Err(CatalogError::Invalid(
                        "forks must inherit repository access",
                    ));
                }
            }
            let runtime = record.runtime_config(root, "main")?;
            if let Some(organization) = &record.organization {
                organization.validate()?;
            }
            crate::config::validate_repository(&runtime)
                .map_err(|_| CatalogError::Invalid("repository record failed validation"))?;
        }
        self.validate_renames(&mut names)?;
        self.validate_transfers()?;
        self.validate_deletions(root, &records, &mut prefixes)?;
        self.validate_retired_imports(root, &mut prefixes)?;
        if prefixes.iter().any(|prefix| {
            prefix
                .match_indices('/')
                .any(|(end, _)| prefixes.contains(&prefix[..end]))
        }) {
            return Err(CatalogError::Invalid("repository storage prefixes overlap"));
        }
        Ok(())
    }

    fn normalize(&mut self) {
        self.repositories.sort_by(|left, right| {
            (left.owner.to_lowercase(), left.name.to_lowercase())
                .cmp(&(right.owner.to_lowercase(), right.name.to_lowercase()))
        });
    }
}

fn ownership_epoch_is_initial(epoch: &u32) -> bool {
    *epoch == 0
}

fn catalog_time_ms() -> Result<u64, CatalogError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| CatalogError::Invalid("system clock is before epoch"))?;
    u64::try_from(now.as_millis())
        .map_err(|_| CatalogError::Invalid("repository timestamp overflowed"))
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn valid_actor(actor: &MembershipActor) -> bool {
    [&actor.issuer, &actor.subject].iter().all(|value| {
        !value.is_empty() && value.chars().count() <= 512 && !value.chars().any(char::is_control)
    })
}

pub(crate) fn personal_namespace(issuer: &str, subject: &str) -> String {
    let identity = format!("{issuer}\0{subject}");
    let digest = blake3::derive_key("crab personal repository namespace v1", identity.as_bytes());
    let hex = blake3::Hash::from_bytes(digest).to_hex();
    format!("user-{}", &hex[..32])
}

/// The one personal namespace of a local server, which has no accounts.
pub(crate) const LOCAL_NAMESPACE: &str = "local";

/// Whether an owner address can hold an account's personal repositories.
///
/// Server routes and organization namespaces never name a personal account.
fn valid_account_address(owner: &str) -> bool {
    crate::config::valid_repository_component(owner)
        && !crate::config::reserved_owner(owner)
        && !is_organization_namespace(owner)
}

/// Whether a profile username can address its account's personal repositories.
///
/// Account-derived and local namespaces stay reserved for their own fallbacks.
pub(crate) fn valid_account_namespace(username: &str) -> bool {
    valid_account_address(username)
        && !is_personal_namespace(username)
        && username != LOCAL_NAMESPACE
}

pub(crate) fn is_personal_namespace(owner: &str) -> bool {
    owner
        .to_ascii_lowercase()
        .strip_prefix("user-")
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

pub(crate) fn organization_namespace(id: Uuid) -> String {
    format!("org-{}", id.simple())
}

pub(crate) fn is_organization_namespace(owner: &str) -> bool {
    owner
        .to_ascii_lowercase()
        .strip_prefix("org-")
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Whether an organization handle can address an organization page and its repositories.
pub(crate) fn valid_organization_handle(handle: &str) -> bool {
    crate::cells::directory::validate_handle(handle).is_ok() && valid_account_namespace(handle)
}

/// Derives a fallback handle from an organization's name when an existing cell predates handles.
pub(crate) fn derive_organization_handle(name: &str, id: Uuid) -> String {
    let mut slug = String::new();
    let mut prev_hyphen = true;
    for ch in name.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            slug.push(lower);
            prev_hyphen = false;
        } else if !prev_hyphen {
            slug.push('-');
            prev_hyphen = true;
        }
        if slug.len() >= 39 {
            break;
        }
    }
    let trimmed = slug.trim_end_matches('-');
    if valid_organization_handle(trimmed) {
        trimmed.to_owned()
    } else {
        organization_namespace(id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NamespaceOwner {
    Personal(String),
    Organization(Uuid),
    Unmanaged,
}

pub(crate) enum BrowserNamespace {
    Personal(String),
    ManagedPersonal {
        owner: String,
        actor: MembershipActor,
    },
    Organization {
        id: Uuid,
        owner: String,
    },
    PersonalFork {
        organization: Uuid,
        owner: MembershipActor,
        address: String,
    },
}

impl BrowserNamespace {
    fn personal_owner(&self) -> Option<MembershipActor> {
        match self {
            Self::ManagedPersonal { actor, .. } => Some(actor.clone()),
            _ => None,
        }
    }

    fn reservation_owner(
        self,
        actor: &MembershipActor,
        members: &[RepositoryMember],
    ) -> Result<(String, Option<OrganizationAccess>), CatalogError> {
        if matches!(&self, Self::Organization { .. }) {
            if !members.is_empty()
                && (members.len() != 1
                    || members[0].subject != actor.subject
                    || members[0].access != RepositoryAccess::Admin)
            {
                return Err(CatalogError::Invalid(
                    "Organization creation can grant Admin only to its creator",
                ));
            }
            return self.catalog_owner(&[]);
        }
        self.catalog_owner(members)
    }

    fn catalog_owner(
        self,
        members: &[RepositoryMember],
    ) -> Result<(String, Option<OrganizationAccess>), CatalogError> {
        match self {
            Self::Personal(owner) | Self::ManagedPersonal { owner, .. } => Ok((owner, None)),
            Self::PersonalFork {
                organization,
                address,
                ..
            } if members.is_empty() => Ok((
                address,
                Some(OrganizationAccess {
                    id: organization,
                    teams: Vec::new(),
                }),
            )),
            Self::Organization { id, owner } if members.is_empty() => {
                if !valid_organization_handle(&owner) && owner != organization_namespace(id) {
                    return Err(CatalogError::Invalid(
                        "organization handle must be a valid URL slug",
                    ));
                }
                Ok((
                    owner,
                    Some(OrganizationAccess {
                        id,
                        teams: Vec::new(),
                    }),
                ))
            }
            Self::Organization { .. } | Self::PersonalFork { .. } => Err(CatalogError::Invalid(
                "organization repositories inherit their initial administrators",
            )),
        }
    }
}

fn valid_audit_path(path: &str) -> bool {
    let prefix = format!("{MEMBERSHIP_AUDIT_RELATIVE_PREFIX}/");
    let Some(file) = path
        .strip_prefix(&prefix)
        .and_then(|path| path.strip_suffix(".json"))
    else {
        return false;
    };
    let Some((version, id)) = file.split_once('-') else {
        return false;
    };
    version.parse::<u64>().is_ok_and(|value| value > 0) && Uuid::parse_str(id).is_ok()
}

fn membership_digest(
    members: &[RepositoryMember],
    groups: &[RepositoryGroup],
    organization: Option<&OrganizationAccess>,
) -> Result<String, CatalogError> {
    let mut canonical = members.to_vec();
    canonical.sort_by(|a, b| (&a.subject, &a.name, a.access).cmp(&(&b.subject, &b.name, b.access)));
    let bytes = serde_json::to_vec(&canonical)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"crab membership digest v1");
    hasher.update(&bytes);
    if !groups.is_empty() {
        let mut groups = groups.to_vec();
        groups.sort_by(|a, b| a.group.cmp(&b.group));
        hasher.update(b"oidc-groups\0");
        hasher.update(&serde_json::to_vec(&groups)?);
    }
    if let Some(organization) = organization {
        let mut canonical = organization.clone();
        canonical.teams.sort_by_key(|grant| grant.team);
        hasher.update(b"organization\0");
        hasher.update(&serde_json::to_vec(&canonical)?);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

impl CatalogRecord {
    pub(crate) fn personal_namespace(&self) -> Option<String> {
        self.personal_owner
            .as_ref()
            .or(self.fork_owner.as_ref())
            .map(|actor| personal_namespace(&actor.issuer, &actor.subject))
            .or_else(|| {
                (self.organization.is_none() && is_personal_namespace(&self.owner))
                    .then(|| self.owner.clone())
            })
    }

    pub(crate) fn is_personal_repository(&self) -> bool {
        self.personal_namespace().is_some()
    }

    pub(crate) fn namespace_owner(&self) -> NamespaceOwner {
        if let Some(personal) = self.personal_namespace() {
            return NamespaceOwner::Personal(personal);
        }
        if let Some(organization) = self.organization_id() {
            return NamespaceOwner::Organization(organization);
        }
        NamespaceOwner::Unmanaged
    }

    fn hub_reservation_valid(&self) -> bool {
        self.hub_reservation.as_ref().is_none_or(|reservation| {
            let organization = self.organization_id().map(organization_namespace);
            let namespace = organization.as_deref().unwrap_or(&self.owner);
            self.application == RepositoryApplicationState::EmptyCellPending
                && !reservation.request_id.is_nil()
                && valid_actor(&reservation.actor)
                && self.id == browser_repository_id(namespace, reservation.request_id)
                && self
                    .personal_owner
                    .as_ref()
                    .is_none_or(|owner| owner == &reservation.actor)
        })
    }

    fn fork_creator_valid(&self) -> bool {
        self.fork_creator.as_ref().is_none_or(|creator| {
            self.forked_from.is_some()
                && self.fork_owner.is_none()
                && self.organization_id().is_some()
                && valid_actor(creator)
        })
    }

    fn fork_baseline_valid(&self) -> bool {
        self.fork_baseline.inherits_organization()
            || (self.organization.is_some()
                && self.application == RepositoryApplicationState::CellReady)
    }

    pub(crate) fn baseline(&self) -> RepositoryBaseline {
        match self.fork_baseline {
            RepositoryBaseline::Organization
                if self.forked_from.is_some() && !self.is_public_fork() =>
            {
                RepositoryBaseline::None
            }
            baseline => baseline,
        }
    }

    fn property_seed_valid(&self) -> bool {
        self.property_seed.is_none_or(|seed| {
            !seed.is_nil() && self.ownership_epoch != 0 && self.organization_id().is_some()
        })
    }

    fn timestamps_valid(&self) -> bool {
        self.billing_transfer.is_none_or(|transfer| {
            !transfer.event.is_nil() && transfer.epoch > 0 && transfer.epoch <= self.ownership_epoch
        }) && self.import_published_at_ms.is_none_or(|at| {
            self.application == RepositoryApplicationState::CellReady
                && at > 0
                && at <= crate::app::MAX_NUMBER
        }) && self
            .created_at_ms
            .is_none_or(|time| time <= crate::app::MAX_NUMBER)
            && self.metadata_updated_at_ms.is_none_or(|time| {
                time <= crate::app::MAX_NUMBER
                    && self.created_at_ms.is_none_or(|created| time >= created)
            })
    }

    fn record_metadata_update(&mut self, now_ms: u64) {
        let previous = self.metadata_updated_at_ms.or(self.created_at_ms);
        self.metadata_updated_at_ms = Some(now_ms.max(previous.unwrap_or_default()));
    }

    pub fn organization_id(&self) -> Option<Uuid> {
        self.organization.as_ref().map(|access| access.id)
    }

    fn is_empty_reservation(&self) -> bool {
        self.application == RepositoryApplicationState::EmptyCellPending
            && self.forked_from.is_none()
    }

    pub(crate) fn is_fresh_browser_reservation(&self) -> bool {
        self.is_empty_reservation()
            && self.ownership_epoch == 0
            && self.placement_generation == 1
            && self.prefix == browser_repository_prefix(self.id)
    }

    pub(crate) fn is_public_fork(&self) -> bool {
        self.forked_from.is_some() && self.creation_visibility.is_public()
    }

    pub(crate) fn external_fork_destination(&self, source: &Self) -> Option<Uuid> {
        self.organization_id().filter(|id| {
            self.forked_from == Some(source.id) && Some(*id) != source.organization_id()
        })
    }

    pub(crate) fn access_record<'a>(
        &'a self,
        source: Option<&'a Self>,
    ) -> Result<&'a Self, CatalogError> {
        let Some(upstream) = self.forked_from else {
            return Ok(self);
        };
        if self.is_public_fork() {
            return source
                .filter(|source| {
                    source.id == upstream
                        && source.forked_from.is_none()
                        && source.visibility.value.is_public()
                        && source.application == RepositoryApplicationState::CellReady
                })
                .map(|_| self)
                .ok_or(CatalogError::Invalid("Public fork source is unavailable"));
        }
        // The catalog binds lineage to an upstream UUID. Personal forks use
        // that organization's authority. A separate organization owns its fork.
        source
            .filter(|source| {
                source.id == upstream
                    && source.forked_from.is_none()
                    && !source.visibility.value.is_public()
                    && source.organization.is_some()
                    && self.organization_id().is_some_and(|owner| {
                        source.organization_id() == Some(owner) || self.fork_owner.is_none()
                    })
                    && source.application == RepositoryApplicationState::CellReady
            })
            .ok_or(CatalogError::Invalid(
                "fork source is unavailable in its organization",
            ))
    }

    pub(crate) fn access_snapshot(&self, revision: u64, source: &Self) -> MembershipSnapshot {
        let fork_destination = self.external_fork_destination(source);
        MembershipSnapshot {
            repository_id: self.id,
            revision,
            renamed: self.name_version() > 0,
            ownership_epoch: self.ownership_epoch,
            placement_generation: self.placement_generation,
            storage_prefix: self.prefix.clone(),
            name: self.name.clone(),
            visibility: self.visibility.value,
            forked_from: self.forked_from,
            fork_owner: self.fork_owner.clone(),
            fork_destination,
            fork_creator: self.fork_creator.clone().map(|actor| ForkCreatorAccess {
                source_baseline: source.baseline(),
                source_member: source
                    .members
                    .iter()
                    .find(|member| member.subject == actor.subject)
                    .cloned(),
                source_groups: source.groups.clone(),
                actor,
            }),
            baseline: self.baseline(),
            organization: source.organization.clone(),
            members: if fork_destination.is_some() {
                Vec::new()
            } else {
                source.members.clone()
            },
            groups: if fork_destination.is_some() {
                Vec::new()
            } else {
                source.groups.clone()
            },
        }
    }

    fn membership_digest(&self) -> Result<String, CatalogError> {
        membership_digest(&self.members, &self.groups, self.organization.as_ref())
    }

    pub(crate) fn runtime_config(
        &self,
        root: &StorageRoot,
        default_branch: &str,
    ) -> Result<RepositoryConfig, CatalogError> {
        let normalized = crab_git::url::normalize_repository_prefix(&self.prefix)
            .map_err(|_| CatalogError::Invalid("repository prefix is invalid"))?;
        if normalized != self.prefix || normalized == ".crab" || normalized.starts_with(".crab/") {
            return Err(CatalogError::Invalid(
                "repository prefix must be canonical and outside the reserved .crab namespace",
            ));
        }
        Ok(RepositoryConfig {
            owner: self.owner.clone(),
            name: self.name.clone(),
            bucket: root.bucket_label.clone(),
            prefix: root
                .repository_prefix(&normalized)
                .map_err(|_| CatalogError::Invalid("repository prefix is invalid"))?,
            default_branch: default_branch.to_owned(),
            description: self.description().description,
            members: self.members.clone(),
            groups: self.groups.clone(),
            protected_branches: self.protected_branches.clone(),
        })
    }
}

#[cfg(test)]
#[derive(Clone)]
struct CachedCatalog {
    document: Arc<CatalogDocument>,
    etag: ETag,
    size: u64,
}

#[derive(Clone)]
pub struct CatalogStore {
    root: StorageRoot,
    backend: CatalogBackend,
    cellar_latest: Arc<RwLock<Option<cellar::Loaded>>>,
    names: Arc<Mutex<cellar::Names>>,
    #[cfg(test)]
    path: object_store::path::Path,
    #[cfg(test)]
    latest: Arc<RwLock<Option<CachedCatalog>>>,
}

#[derive(Clone)]
enum CatalogBackend {
    Cellar(Arc<crate::cells::CellClient>),
    #[cfg(test)]
    Fixture,
}

enum WriteScope {
    Collection,
    Reservation,
    Repository(Uuid),
    AuditAcknowledgement,
}

enum InsertMode {
    ExistingPrefix,
    Reserved(MembershipActor),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrowserCreation {
    pub(crate) request_id: Uuid,
    pub(crate) name: String,
    pub(crate) description: String,
    #[serde(default)]
    pub(crate) visibility: visibility::Visibility,
    #[serde(default)]
    pub(crate) properties: BTreeMap<Uuid, crate::cells::organization::properties::PropertyValue>,
    #[serde(default)]
    pub(crate) add_readme: bool,
    #[serde(default)]
    pub(crate) gitignore_template: Option<String>,
    #[serde(default)]
    pub(crate) license_template: Option<String>,
}

pub(crate) fn browser_repository_id(owner: &str, request_id: Uuid) -> Uuid {
    let mut hash = blake3::Hasher::new_derive_key("crab browser repository creation v1");
    hash.update(owner.as_bytes());
    hash.update(request_id.as_bytes());
    let mut id = [0; 16];
    id.copy_from_slice(&hash.finalize().as_bytes()[..16]);
    uuid::Builder::from_custom_bytes(id).into_uuid()
}

pub(crate) struct GitImportReservation {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) visibility: visibility::Visibility,
    pub(crate) forked_from: Option<Uuid>,
    pub(crate) mirror: Option<PullMirror>,
}

impl CatalogStore {
    #[cfg(test)]
    pub(crate) fn is_fixture(&self) -> bool {
        matches!(&self.backend, CatalogBackend::Fixture)
    }

    #[cfg(test)]
    pub(crate) fn new(root: StorageRoot) -> Self {
        let path = root.path(CATALOG_FIXTURE_PATH);
        Self {
            root,
            backend: CatalogBackend::Fixture,
            cellar_latest: Default::default(),
            names: Default::default(),
            path,
            latest: Arc::new(RwLock::new(None)),
        }
    }

    pub(crate) fn with_cells(root: StorageRoot, client: Arc<crate::cells::CellClient>) -> Self {
        Self {
            #[cfg(test)]
            path: root.path(CATALOG_FIXTURE_PATH),
            #[cfg(test)]
            latest: Default::default(),
            root,
            backend: CatalogBackend::Cellar(client),
            cellar_latest: Default::default(),
            names: Default::default(),
        }
    }

    /// Connect an operator command to the deployment's native catalog.
    pub async fn with_config<T>(
        config: &crate::Config,
        operation: impl AsyncFnOnce(Self) -> crate::Result<T>,
    ) -> crate::Result<T> {
        config.validate()?;
        let root = StorageRoot::build(&config.storage)?;
        crate::cells::with_maintenance(config, async move |client| {
            operation(Self::with_cells(root, client)).await
        })
        .await
    }

    /// Initialize the collaboration Cell for a newly created repository.
    pub async fn initialize_repository(&self, repository: Uuid) -> crate::Result<()> {
        if self
            .needs_cell_initialization(repository, RepositoryApplicationState::EmptyCellPending)
            .await?
        {
            match &self.backend {
                CatalogBackend::Cellar(client) => client.initialize(repository).await?,
                #[cfg(test)]
                CatalogBackend::Fixture => return Err(crate::cells::Error::Unavailable.into()),
            }
        }
        self.mark_cell_ready(repository).await?;
        Ok(())
    }

    pub(crate) fn root(&self) -> &StorageRoot {
        &self.root
    }

    /// Upgrade one existing catalog placement while all repository writers are stopped.
    ///
    /// Preserves adopted repository identity and returns the exact committed root.
    /// Missing roots fail without initialization; pending application state is preserved.
    pub async fn upgrade_repository_format(
        &self,
        owner: &str,
        name: &str,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<crab_metadata::capsule_protocol::RootSnapshot, CatalogError> {
        if cancel.is_cancelled() {
            return Err(crab_remote::checkpoint::CheckpointError::Cancelled.into());
        }
        let (document, _) = self.load().await?;
        let record = document
            .repositories
            .iter()
            .find(|record| record.owner == owner && record.name == name)
            .ok_or(CatalogError::NotFound)?;
        let runtime = record.runtime_config(&self.root, "main")?;
        let layout = self.root.repository_layout(runtime.prefix);
        // Adoption retains its original Git identity. The catalog UUID is not
        // a substitute; select the exact placement once and preserve its root.
        let captured = match crab_metadata::capsule_protocol::load_root(&layout).await {
            Ok(root) => root,
            Err(crab_metadata::error::MetadataError::Storage {
                source: source @ StorageError::NotFound { .. },
            }) => return Err(CatalogError::UpgradeRootMissing(source)),
            Err(source) => return Err(source.into()),
        };
        // Import resume initializes with require_identity=true. Upgrading a
        // foreign root must not make that reserved destination writable.
        if record.application == RepositoryApplicationState::GitImportPending
            && captured.record().root().repository_id()
                != blake3::hash(record.id.as_bytes()).to_hex().as_str()
        {
            return Err(CatalogError::Invalid(
                "reserved Git prefix contains another repository",
            ));
        }
        let upgraded = crab_remote::checkpoint::upgrade_repository_format(
            &layout,
            2 * 1024 * 1024 * 1024,
            cancel,
        )
        .await?;
        if upgraded.record().root().repository_id() != captured.record().root().repository_id() {
            return Err(CatalogError::Invalid(
                "repository identity changed during the offline format upgrade",
            ));
        }
        Ok(upgraded)
    }

    pub async fn create_repository(
        &self,
        owner: String,
        name: String,
        prefix: String,
        default_branch: String,
        description: String,
        members: Vec<RepositoryMember>,
    ) -> Result<CatalogRecord, CatalogError> {
        if is_organization_namespace(&owner) {
            return Err(CatalogError::Invalid(
                "organization namespaces require organization authority",
            ));
        }
        let record = CatalogRecord {
            id: Uuid::now_v7(),
            owner,
            created_at_ms: None,
            metadata_updated_at_ms: None,
            import_published_at_ms: None,
            billing_transfer: None,
            organization: None,
            forked_from: None,
            fork_baseline: RepositoryBaseline::Organization,
            fork_owner: None,
            personal_owner: None,
            fork_creator: None,
            name,
            prefix,
            placement_generation: 1,
            ownership_epoch: 0,
            property_seed: None,
            application: RepositoryApplicationState::EmptyCellPending,
            hub_reservation: None,
            description,
            description_edit: None,
            topics: topics::Topics::default(),
            attributes: attributes::Attributes::default(),
            forking: forking::Forking::default(),
            creation_visibility: visibility::Visibility::Private,
            visibility: visibility::Setting::default(),
            members,
            groups: Vec::new(),
            protected_branches: Vec::new(),
            naming: None,
            transfer: None,
            mirror: None,
        };
        let runtime = record.runtime_config(&self.root, &default_branch)?;
        crate::config::validate_repository(&runtime)
            .map_err(|_| CatalogError::Invalid("repository record failed validation"))?;
        // Reserve the address and prefix before initializing Git. An operator
        // can retry a failed initializer at the same pending repository UUID.
        let record = self
            .insert_with_mode(record, InsertMode::ExistingPrefix)
            .await?;
        self.initialize_git(&record, &default_branch, false).await?;
        Ok(record)
    }

    pub(crate) async fn pending_organization_hub_creation(
        &self,
        organization: Uuid,
        owner: &str,
        input: &BrowserCreation,
        actor: &MembershipActor,
    ) -> Result<Option<Uuid>, CatalogError> {
        let (document, _) = self.load_snapshot().await?;
        Ok(document.repositories.iter().find_map(|record| {
            let pending = record.hub_reservation.as_ref()?;
            (record.organization_id() == Some(organization)
                && record.owner == owner
                && record.name == input.name
                && record.description == input.description
                && record.creation_visibility == input.visibility
                && &pending.actor == actor)
                .then_some(pending.request_id)
        }))
    }

    pub(crate) async fn reserve_browser_repository(
        &self,
        namespace: BrowserNamespace,
        input: BrowserCreation,
        actor: MembershipActor,
        members: Vec<RepositoryMember>,
        hub: bool,
    ) -> Result<CatalogRecord, CatalogError> {
        let personal_owner = namespace.personal_owner();
        let org_id_seed = match &namespace {
            BrowserNamespace::Organization { id, .. } => Some(organization_namespace(*id)),
            _ => None,
        };
        let (owner, organization) = namespace.reservation_owner(&actor, &members)?;
        let id = browser_repository_id(org_id_seed.as_deref().unwrap_or(&owner), input.request_id);
        let attributes = match input
            .license_template
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(license) => attributes::Attributes {
                homepage: String::new(),
                license: license.to_owned(),
                is_template: false,
                version: 1,
            },
            None => attributes::Attributes::default(),
        };
        let hub_reservation = hub.then(|| HubReservation {
            request_id: input.request_id,
            actor: actor.clone(),
        });
        self.insert_with_mode(
            CatalogRecord {
                id,
                owner,
                created_at_ms: None,
                metadata_updated_at_ms: None,
                import_published_at_ms: None,
                billing_transfer: None,
                organization,
                forked_from: None,
                fork_baseline: RepositoryBaseline::Organization,
                fork_owner: None,
                personal_owner,
                fork_creator: None,
                name: input.name,
                prefix: browser_repository_prefix(id),
                placement_generation: 1,
                ownership_epoch: 0,
                property_seed: None,
                application: RepositoryApplicationState::EmptyCellPending,
                hub_reservation,
                description: input.description,
                description_edit: None,
                topics: topics::Topics::default(),
                attributes,
                forking: forking::Forking::default(),
                creation_visibility: input.visibility,
                visibility: visibility::Setting::default(),
                members,
                groups: Vec::new(),
                protected_branches: Vec::new(),
                naming: None,
                transfer: None,
                mirror: None,
            },
            InsertMode::Reserved(actor),
        )
        .await
    }

    pub(crate) async fn reserve_git_import(
        &self,
        namespace: BrowserNamespace,
        input: GitImportReservation,
        actor: MembershipActor,
        members: Vec<RepositoryMember>,
    ) -> Result<CatalogRecord, CatalogError> {
        let GitImportReservation {
            id,
            name,
            description,
            visibility,
            forked_from,
            mirror,
        } = input;
        if mirror.is_some() && forked_from.is_some() {
            return Err(CatalogError::Invalid("a fork cannot be a pull mirror"));
        }
        let fork_owner = match &namespace {
            BrowserNamespace::PersonalFork { owner, .. }
                if forked_from.is_some() && owner == &actor =>
            {
                Some(owner.clone())
            }
            BrowserNamespace::PersonalFork { .. } => {
                return Err(CatalogError::Invalid("personal fork authority is invalid"));
            }
            _ => None,
        };
        let personal_owner = namespace.personal_owner();
        let (owner, organization) = namespace.reservation_owner(&actor, &members)?;
        // The creator's write grant is conditional on destination membership
        // and access to the source. Never install it as a direct Admin grant.
        let (fork_creator, members) = if forked_from.is_some()
            && !visibility.is_public()
            && organization.is_some()
            && !members.is_empty()
        {
            (Some(actor.clone()), Vec::new())
        } else {
            (None, members)
        };
        self.insert_with_mode(
            CatalogRecord {
                id,
                owner,
                created_at_ms: None,
                metadata_updated_at_ms: None,
                import_published_at_ms: None,
                billing_transfer: None,
                organization,
                forked_from,
                fork_baseline: RepositoryBaseline::Organization,
                fork_owner,
                personal_owner,
                fork_creator,
                name,
                prefix: format!("git-imports/{id}"),
                placement_generation: 1,
                ownership_epoch: 0,
                property_seed: None,
                application: RepositoryApplicationState::GitImportPending,
                hub_reservation: None,
                description,
                description_edit: None,
                topics: topics::Topics::default(),
                attributes: attributes::Attributes::default(),
                forking: forking::Forking::default(),
                creation_visibility: visibility,
                visibility: visibility::Setting::default(),
                members,
                groups: Vec::new(),
                protected_branches: Vec::new(),
                naming: None,
                transfer: None,
                mirror,
            },
            InsertMode::Reserved(actor),
        )
        .await
    }

    pub(crate) async fn cancel_git_import(
        &self,
        repository: Uuid,
    ) -> Result<Option<CatalogRecord>, CatalogError> {
        for _ in 0..MAX_CAS_ATTEMPTS {
            let (mut document, etag) = self.load_for_mutation().await?;
            if document
                .retired_imports
                .iter()
                .any(|entry| entry.repository.id == repository)
            {
                return Ok(None);
            }
            let Some(index) = document
                .repositories
                .iter()
                .position(|record| record.id == repository)
            else {
                return Ok(None);
            };
            let record = &document.repositories[index];
            if record.application != RepositoryApplicationState::GitImportPending
                || record.prefix != format!("git-imports/{repository}")
            {
                return Err(CatalogError::Conflict);
            }
            let removed = document.repositories.remove(index);
            document.version = document
                .version
                .checked_add(1)
                .ok_or(CatalogError::Invalid("catalog version overflowed"))?;
            document.validate(&self.root)?;
            if self.write_document(&document, etag).await? {
                return Ok(Some(removed));
            }
        }
        Err(CatalogError::Conflict)
    }

    pub(crate) async fn initialize_git(
        &self,
        record: &CatalogRecord,
        default_branch: &str,
        require_identity: bool,
    ) -> Result<(), CatalogError> {
        self.require_unretired(record.id, &record.prefix).await?;

        let runtime = record.runtime_config(&self.root, default_branch)?;
        crate::config::validate_repository(&runtime)
            .map_err(|_| CatalogError::Invalid("repository record failed validation"))?;
        let layout = self.root.repository_layout(runtime.prefix.clone());
        let id = blake3::hash(record.id.as_bytes()).to_hex();
        let root = crab_write::capsule_protocol::initialize(
            &layout,
            id.as_ref(),
            &format!("refs/heads/{default_branch}"),
        )
        .await?;
        if require_identity && root.record().root().repository_id() != id.as_str() {
            return Err(CatalogError::Invalid(
                "reserved Git prefix contains another repository",
            ));
        }
        Ok(())
    }

    pub async fn adopt_repository(
        &self,
        owner: String,
        name: String,
        prefix: String,
        description: String,
        members: Vec<RepositoryMember>,
    ) -> Result<CatalogRecord, CatalogError> {
        self.adopt_repository_with(
            owner,
            name,
            prefix,
            description,
            members,
            Adoption::Offline(None),
        )
        .await
    }

    /// Verify a placement and register it without changing writer authority.
    pub async fn adopt_repository_with(
        &self,
        owner: String,
        name: String,
        prefix: String,
        description: String,
        members: Vec<RepositoryMember>,
        adoption: Adoption<'_>,
    ) -> Result<CatalogRecord, CatalogError> {
        let record = CatalogRecord {
            id: Uuid::now_v7(),
            owner,
            created_at_ms: None,
            metadata_updated_at_ms: None,
            import_published_at_ms: None,
            billing_transfer: None,
            organization: None,
            forked_from: None,
            fork_baseline: RepositoryBaseline::Organization,
            fork_owner: None,
            personal_owner: None,
            fork_creator: None,
            name,
            prefix,
            placement_generation: 1,
            ownership_epoch: 0,
            property_seed: None,
            application: RepositoryApplicationState::EmptyCellPending,
            hub_reservation: None,
            description,
            description_edit: None,
            topics: topics::Topics::default(),
            attributes: attributes::Attributes::default(),
            forking: forking::Forking::default(),
            creation_visibility: visibility::Visibility::Private,
            visibility: visibility::Setting::default(),
            members,
            groups: Vec::new(),
            protected_branches: Vec::new(),
            naming: None,
            transfer: None,
            mirror: None,
        };
        self.require_unretired(record.id, &record.prefix).await?;
        let runtime = record.runtime_config(&self.root, "main")?;
        crate::config::validate_repository(&runtime)
            .map_err(|_| CatalogError::Invalid("repository record failed validation"))?;
        let layout = self.root.repository_layout(runtime.prefix);
        let cancel = tokio_util::sync::CancellationToken::new();
        match adoption {
            Adoption::Offline(expected) => {
                self.verify_adoption(record, &layout, expected, &cancel)
                    .await
            }
            Adoption::Live(generation) => {
                // The server needs access only to its own scoped content. The
                // shared repository claim prevents a cutover during validation.
                crab_coordination::retain_for_handoff(
                    layout.store().inner(),
                    &[layout.global_prefix(), layout.repo_prefix()],
                    &cancel,
                    async |scoped| {
                        let active = crab_coordination::PublicationRoot::load(
                            layout.store().inner(),
                            layout.repo_prefix(),
                        )
                        .await?;
                        if !active.is_some_and(|root| {
                            root.global() == crab_storage::GLOBAL_PREFIX
                                && root.generation() == generation
                        }) {
                            return Err(CatalogError::Invalid(
                                "standalone publication generation does not match",
                            ));
                        }
                        self.verify_adoption(record, &layout, None, &scoped).await
                    },
                )
                .await
            }
        }
    }

    async fn verify_adoption(
        &self,
        record: CatalogRecord,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
        expected_state: Option<&str>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<CatalogRecord, CatalogError> {
        let view = crab_read::capsule_protocol::open_view(
            layout,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: 2 * 1024 * 1024 * 1024,
                max_frontier_bytes: 2 * 1024 * 1024 * 1024,
            },
        )
        .await?;
        let digest = view.state_digest();
        if expected_state.is_some_and(|expected| expected != digest) {
            return Err(CatalogError::Invalid(
                "Git snapshot does not match the expected state",
            ));
        }
        crab_read::capsule_protocol::verify_reachable_dependencies(
            layout,
            &view,
            crab_read::capsule_protocol::CapsuleDependencyLimits {
                max_git_bytes: crate::integrity::MAX_DEPENDENCY_GIT_BYTES,
                pointer_scan: crab_git::walk::PointerScanLimits {
                    objects: 2_000_000,
                    lookups: 8_000_000,
                    allocation_bytes: 64 * 1024 * 1024,
                },
            },
            cancel,
        )
        .await?;
        // The deep scan can outlast a ref update. Recheck both the root and
        // visible ref transactions before registering the verified snapshot.
        let root = crab_metadata::capsule_protocol::load_root(layout).await?;
        let current = crab_read::capsule_protocol::read_activity_from_root(layout, &root).await?;
        if current.state_digest() != digest {
            return Err(CatalogError::Invalid(
                "Git snapshot changed during adoption",
            ));
        }
        if cancel.is_cancelled() {
            return Err(CatalogError::Invalid(
                "lost migration retention during adoption",
            ));
        }
        self.insert(record).await
    }

    /// Atomically replaces one repository's membership.
    ///
    /// A concurrent catalog writer causes this operation to fail instead of
    /// replaying a potentially stale administrative decision over newer state.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError::NotFound`] for an unknown repository,
    /// [`CatalogError::Conflict`] after a concurrent catalog change, or the
    /// original validation, encoding, or storage error.
    pub async fn set_members(
        &self,
        owner: &str,
        name: &str,
        members: Vec<RepositoryMember>,
        require_administrator: bool,
    ) -> Result<CatalogRecord, CatalogError> {
        let snapshot = self.membership(owner, name).await?;
        // set-members edits people only. Keep groups under the same revision
        // so this command cannot erase an independently updated SSO access list.
        let update = self.replace_access(
            owner,
            name,
            AccessUpdate {
                expected_revision: snapshot.revision,
                members,
                groups: snapshot.groups,
            },
            MembershipActor {
                issuer: "urn:crab:local".into(),
                subject: "operator".into(),
            },
            require_administrator,
        );
        let record = update.await?;
        // Running servers can still commit pushes that read the previous access.
        crate::repository::settings::Authority::settled().await;
        Ok(record)
    }

    pub async fn replace_access(
        &self,
        owner: &str,
        name: &str,
        input: AccessUpdate,
        actor: MembershipActor,
        require_administrator: bool,
    ) -> Result<CatalogRecord, CatalogError> {
        let (snapshot, _) = self.load_snapshot().await?;
        if snapshot.version != input.expected_revision {
            return Err(CatalogError::Conflict);
        }
        let organization = snapshot
            .repositories
            .iter()
            .find(|record| {
                record.owner.eq_ignore_ascii_case(owner) && record.name.eq_ignore_ascii_case(name)
            })
            .ok_or(CatalogError::NotFound)?
            .organization_id();
        let Some(organization) = organization else {
            return self
                .replace_access_under_policy(owner, name, input, actor, require_administrator)
                .await;
        };
        let layout = self.root.organization_policy_layout(organization);
        let cancel = tokio_util::sync::CancellationToken::new();
        // The operator CLI uses the same lease as browser ACL writes and guest
        // Project commands. The catalog revision also fences ownership changes.
        use crab_remote::publication::Error as LeaseError;
        match crab_remote::publication::with_internal_lease(
            layout.store(),
            &layout,
            POLICY_LEASE_RESOURCE,
            POLICY_LEASE_TTL,
            &cancel,
            |cancel| async move {
                if cancel.is_cancelled() {
                    return Ok(Err(CatalogError::Conflict));
                }
                Ok(self
                    .replace_access_under_policy(owner, name, input, actor, require_administrator)
                    .await)
            },
        )
        .await
        {
            Ok(result) => result,
            Err(LeaseError::Coordination(crab_coordination::CoordinationError::PushLockHeld {
                ..
            })) => Err(CatalogError::Conflict),
            Err(error) => Err(CatalogError::AccessLease(error)),
        }
    }

    pub(crate) async fn replace_access_under_policy(
        &self,
        owner: &str,
        name: &str,
        input: AccessUpdate,
        actor: MembershipActor,
        require_administrator: bool,
    ) -> Result<CatalogRecord, CatalogError> {
        self.edit_access(owner, name, input.expected_revision, actor, |record| {
            record.members = input.members;
            record.groups = input.groups;
            crate::config::validate_repository(&record.runtime_config(&self.root, "main")?)
                .map_err(|_| CatalogError::Invalid("repository record failed validation"))?;
            if require_administrator
                && record.organization.is_none()
                && !record
                    .members
                    .iter()
                    .any(|member| member.access == crate::RepositoryAccess::Admin)
            {
                return Err(CatalogError::Invalid(
                    "at least one administrator is required",
                ));
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn set_organization_access(
        &self,
        owner: &str,
        name: &str,
        repository: Uuid,
        expected_revision: u64,
        mut organization: OrganizationAccess,
        actor: MembershipActor,
    ) -> Result<CatalogRecord, CatalogError> {
        organization.validate()?;
        organization.teams.sort_by_key(|grant| grant.team);
        self.edit_access(owner, name, expected_revision, actor, |record| {
            if record.id != repository {
                return Err(CatalogError::Conflict);
            }
            if record
                .organization
                .as_ref()
                .is_some_and(|current| current.id != organization.id)
            {
                return Err(CatalogError::Invalid(
                    "repository already belongs to another organization",
                ));
            }
            record.organization = Some(organization);
            Ok(())
        })
        .await
    }

    async fn edit_access(
        &self,
        owner: &str,
        name: &str,
        expected_revision: u64,
        actor: MembershipActor,
        edit: impl FnOnce(&mut CatalogRecord) -> Result<(), CatalogError>,
    ) -> Result<CatalogRecord, CatalogError> {
        let (mut document, etag) = self.load_for_mutation().await?;
        if document.version != expected_revision {
            return Err(CatalogError::Conflict);
        }
        let Some(record) = document.repositories.iter_mut().find(|record| {
            record.owner.eq_ignore_ascii_case(owner) && record.name.eq_ignore_ascii_case(name)
        }) else {
            return Err(CatalogError::NotFound);
        };
        // A departing owner can still resolve as an administrator until the
        // native step commits. Block ACL edits during that journal interval.
        if record
            .organization_id()
            .is_some_and(|id| document.pending_membership_changes.contains_key(&id))
        {
            return Err(CatalogError::Conflict);
        }
        if record.forked_from.is_some() && !record.is_public_fork() {
            return Err(CatalogError::Invalid(
                "manage fork access on the source repository",
            ));
        }
        let previous = record.clone();
        edit(record)?;
        if record == &previous {
            return Ok(previous);
        }
        let previous_digest = previous.membership_digest()?;
        let new_digest = record.membership_digest()?;
        let updated = record.clone();
        document.version = document
            .version
            .checked_add(1)
            .ok_or(CatalogError::Invalid("catalog version overflowed"))?;
        document.queue_membership_audit(MembershipAuditEvent {
            id: Uuid::now_v7(),
            outside_grants: None,
            lifecycle: Vec::new(),
            repository_id: Some(updated.id),
            actor,
            previous_members_digest: previous_digest,
            new_members_digest: new_digest,
            repository_version: document.version,
            occurred_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| CatalogError::Invalid("system clock is before epoch"))?
                .as_secs(),
            previous: document.membership_audit_head.clone(),
            organizations: audit::Scope::for_record(&updated, audit::Action::AccessChanged)
                .into_iter()
                .collect(),
        });
        document.validate(&self.root)?;
        if self.write_document(&document, etag).await? {
            let _ = self.flush_membership_audit().await;
            Ok(updated)
        } else {
            Err(CatalogError::Conflict)
        }
    }

    pub async fn flush_membership_audit(&self) -> Result<(), CatalogError> {
        let (mut document, etag) = self.load().await?;
        let Some(event) = document.pending_membership_audit.clone() else {
            return Ok(());
        };
        let position = event.position();
        let relative_path = position.path();
        match &self.backend {
            CatalogBackend::Cellar(client) => cellar::store_audit(client, &event).await?,
            #[cfg(test)]
            CatalogBackend::Fixture => self.store_fixture_audit(&relative_path, &event).await?,
        }
        document.membership_audit_head = Some(relative_path);
        for (organization, _) in event.organizations() {
            document
                .organization_audit_heads
                .insert(organization, position);
        }
        document.pending_membership_audit = None;
        document.validate(&self.root)?;
        // The immutable event already committed with its grants. Clearing it
        // only advances the outbox and the affected organization audit heads.
        self.commit_document(&document, etag, WriteScope::AuditAcknowledgement)
            .await?;
        Ok(())
    }

    /// Record `fork` as a public fork of `source`. Both must have ready Cells.
    #[cfg(test)]
    pub(crate) async fn link_public_fork(&self, source: Uuid, fork: Uuid) {
        let (mut document, etag) = self.load().await.unwrap();
        for record in &mut document.repositories {
            if record.id == source || record.id == fork {
                record.creation_visibility = visibility::Visibility::Public;
                record.visibility = visibility::Setting {
                    version: 1,
                    value: visibility::Visibility::Public,
                };
            }
            if record.id == fork {
                record.forked_from = Some(source);
            }
        }
        document.version += 1;
        document.validate(&self.root).unwrap();
        assert!(self.write_document(&document, etag).await.unwrap());
    }

    #[cfg(test)]
    async fn store_fixture_audit(
        &self,
        relative_path: &str,
        event: &audit::AccessAudit,
    ) -> Result<(), CatalogError> {
        let path = self.root.path(relative_path);
        match self
            .root
            .store
            .create_strict(&path, Bytes::from(serde_json::to_vec(event)?))
            .await
        {
            Ok(()) => {}
            Err(StorageError::StateConflict { .. }) => {
                let (body, _) = self
                    .root
                    .store
                    .get_with_etag_bounded(&path, MAX_CATALOG_BYTES)
                    .await?;
                if &serde_json::from_slice::<audit::AccessAudit>(&body)? != event {
                    return Err(CatalogError::Invalid("immutable membership audit differs"));
                }
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    async fn load_for_mutation(&self) -> Result<(CatalogDocument, Option<ETag>), CatalogError> {
        for _ in 0..MAX_CAS_ATTEMPTS {
            let loaded = self.load().await?;
            if loaded.0.pending_membership_audit.is_none() {
                return Ok(loaded);
            }
            // Never overwrite the single audit outbox: its event committed with the
            // previous membership and must become the chain head before another write.
            self.flush_membership_audit().await?;
        }
        Err(CatalogError::Conflict)
    }

    pub(crate) async fn needs_cell_initialization(
        &self,
        repository: Uuid,
        pending: RepositoryApplicationState,
    ) -> Result<bool, CatalogError> {
        let (document, _) = self.load().await?;
        if document
            .retired_imports
            .iter()
            .any(|entry| entry.repository.id == repository)
        {
            return Err(CatalogError::Conflict);
        }
        let state = document
            .repositories
            .iter()
            .find(|record| record.id == repository)
            .ok_or(CatalogError::NotFound)?
            .application;
        if state == RepositoryApplicationState::CellReady {
            return Ok(false);
        }
        if state != pending {
            return Err(CatalogError::Invalid(
                "repository is reserved by another initialization workflow",
            ));
        }
        Ok(true)
    }

    pub(crate) async fn mark_cell_ready(
        &self,
        repository: Uuid,
    ) -> Result<CatalogRecord, CatalogError> {
        self.publish_cell(repository, RepositoryBaseline::Organization, false)
            .await
    }

    pub(crate) async fn publish_cell(
        &self,
        repository: Uuid,
        baseline: RepositoryBaseline,
        capture_import_cutover: bool,
    ) -> Result<CatalogRecord, CatalogError> {
        for _ in 0..MAX_CAS_ATTEMPTS {
            let (mut document, etag) = self.load_for_mutation().await?;
            if document
                .retired_imports
                .iter()
                .any(|entry| entry.repository.id == repository)
            {
                return Err(CatalogError::Conflict);
            }
            let record = document
                .repositories
                .iter_mut()
                .find(|record| record.id == repository)
                .ok_or(CatalogError::NotFound)?;
            if record.application == RepositoryApplicationState::CellReady {
                return Ok(record.clone());
            }
            let private_fork = record.forked_from.is_some() && !record.is_public_fork();
            if private_fork == baseline.inherits_organization() {
                return Err(CatalogError::Invalid(
                    "repository publication must match its fork lineage",
                ));
            }
            record.fork_baseline = baseline;
            if (record.fork_owner.is_some() || record.fork_creator.is_some())
                && record
                    .organization_id()
                    .is_some_and(|id| document.pending_membership_changes.contains_key(&id))
            {
                return Err(CatalogError::Conflict);
            }
            if capture_import_cutover {
                if record.application != RepositoryApplicationState::GitImportPending {
                    return Err(CatalogError::Conflict);
                }
                record.import_published_at_ms = Some(catalog_time_ms()?);
            }
            // Plain activation changes only the reserved record. Forks and
            // imports also depend on membership or cutover state elsewhere.
            let scope = if record.is_empty_reservation() {
                WriteScope::Repository(repository)
            } else {
                WriteScope::Collection
            };
            record.application = RepositoryApplicationState::CellReady;
            record.hub_reservation = None;
            if record.creation_visibility.is_public() {
                record.visibility = visibility::Setting {
                    version: 1,
                    value: record.creation_visibility,
                };
            }
            let updated = record.clone();
            document.version = document
                .version
                .checked_add(1)
                .ok_or(CatalogError::Invalid("catalog version overflowed"))?;
            document.validate(&self.root)?;
            if self.commit_document(&document, etag, scope).await? {
                return Ok(updated);
            }
        }
        Err(CatalogError::Conflict)
    }

    /// Clear a repository's pull-mirror upstream so its refs accept writes again.
    pub(crate) async fn stop_mirror(
        &self,
        repository: Uuid,
    ) -> Result<CatalogDocument, CatalogError> {
        for _ in 0..MAX_CAS_ATTEMPTS {
            let (mut document, etag) = self.load_for_mutation().await?;
            let record = document
                .repositories
                .iter_mut()
                .find(|record| record.id == repository)
                .ok_or(CatalogError::NotFound)?;
            if record.mirror.take().is_none() {
                return Ok(document);
            }
            record.record_metadata_update(catalog_time_ms()?);
            document.version = document
                .version
                .checked_add(1)
                .ok_or(CatalogError::Invalid("catalog version overflowed"))?;
            document.validate(&self.root)?;
            if self.write_document(&document, etag).await? {
                return Ok(document);
            }
        }
        Err(CatalogError::Conflict)
    }

    async fn insert(&self, record: CatalogRecord) -> Result<CatalogRecord, CatalogError> {
        self.insert_with_mode(record, InsertMode::ExistingPrefix)
            .await
    }

    async fn insert_with_mode(
        &self,
        mut record: CatalogRecord,
        mode: InsertMode,
    ) -> Result<CatalogRecord, CatalogError> {
        for _ in 0..MAX_CAS_ATTEMPTS {
            let (mut document, etag) = self.load_for_mutation().await?;
            if let Some(existing) = document.repositories.iter().find(|existing| {
                existing.owner.eq_ignore_ascii_case(&record.owner)
                    && existing.name.eq_ignore_ascii_case(&record.name)
            }) {
                let same = existing.organization_id() == record.organization_id()
                    && existing.forked_from == record.forked_from
                    && existing.fork_owner == record.fork_owner
                    && existing.personal_owner == record.personal_owner
                    && existing.fork_creator == record.fork_creator
                    && match &mode {
                        InsertMode::ExistingPrefix => existing.prefix == record.prefix,
                        InsertMode::Reserved(_) => {
                            // Personal Hub clients cannot supply a creation ticket on retry.
                            // The catalog CAS must choose the same pending reservation even
                            // when two fresh submissions race for that name.
                            let same_hub_creator = record.organization.is_none()
                                && existing
                                    .hub_reservation
                                    .as_ref()
                                    .zip(record.hub_reservation.as_ref())
                                    .is_some_and(|(existing, requested)| {
                                        existing.actor == requested.actor
                                    });
                            ((existing.id == record.id && existing.prefix == record.prefix)
                                || same_hub_creator)
                                && existing.owner == record.owner
                                && existing.name == record.name
                                && existing.description == record.description
                                && existing.creation_visibility == record.creation_visibility
                                && existing.attributes.license == record.attributes.license
                        }
                    };
                return if same {
                    Ok(existing.clone())
                } else {
                    Err(CatalogError::Conflict)
                };
            }
            if !document.namespace_bound_to(&record.owner, &record.namespace_owner()) {
                return Err(CatalogError::Conflict);
            }
            if is_organization_namespace(&record.owner) {
                if record.organization.is_none() {
                    return Err(CatalogError::Invalid(
                        "organization namespaces require organization authority",
                    ));
                }
                // A lookalike catalog owner from before managed accounts keeps
                // its original access. It cannot share a managed namespace.
                if document.repositories.iter().any(|existing| {
                    existing.owner.eq_ignore_ascii_case(&record.owner)
                        && existing.organization_id() != record.organization_id()
                }) {
                    return Err(CatalogError::Conflict);
                }
            }
            if document
                .repositories
                .iter()
                .any(|existing| existing.id == record.id || existing.prefix == record.prefix)
                || document.deleted_repositories.iter().any(|deleted| {
                    deleted.repository.id == record.id || deleted.repository.prefix == record.prefix
                })
                || document.retired_imports.iter().any(|retired| {
                    retired.repository.id == record.id || retired.repository.prefix == record.prefix
                })
            {
                return Err(CatalogError::Conflict);
            }
            if record.fork_creator.is_some()
                && record
                    .organization_id()
                    .is_some_and(|id| document.pending_membership_changes.contains_key(&id))
            {
                return Err(CatalogError::Conflict);
            }
            document.version = document
                .version
                .checked_add(1)
                .ok_or(CatalogError::Invalid("catalog version overflowed"))?;
            let now_ms = catalog_time_ms()?;
            record.created_at_ms = Some(now_ms);
            document.release_alias(&record.owner, &record.name);
            document.repositories.push(record.clone());
            document.normalize();
            if !record.members.is_empty() || record.organization.is_some() {
                document.queue_membership_audit(MembershipAuditEvent {
                    id: Uuid::now_v7(),
                    outside_grants: None,
                    lifecycle: Vec::new(),
                    repository_id: Some(record.id),
                    actor: match &mode {
                        InsertMode::Reserved(actor) => actor.clone(),
                        _ => MembershipActor {
                            issuer: "urn:crab:local".into(),
                            subject: "operator".into(),
                        },
                    },
                    previous_members_digest: membership_digest(&[], &[], None)?,
                    new_members_digest: record.membership_digest()?,
                    repository_version: document.version,
                    occurred_at: now_ms / 1_000,
                    previous: document.membership_audit_head.clone(),
                    organizations: audit::Scope::for_record(&record, audit::Action::Registered)
                        .into_iter()
                        .collect(),
                });
            }
            document.validate(&self.root)?;
            let scope = if record.is_empty_reservation() {
                WriteScope::Reservation
            } else {
                WriteScope::Collection
            };
            if self.commit_document(&document, etag, scope).await? {
                let _ = self.flush_membership_audit().await;
                return Ok(record);
            }
        }
        Err(CatalogError::Conflict)
    }

    async fn write_document(
        &self,
        document: &CatalogDocument,
        etag: Option<ETag>,
    ) -> Result<bool, CatalogError> {
        self.commit_document(document, etag, WriteScope::Collection)
            .await
    }

    async fn commit_document(
        &self,
        document: &CatalogDocument,
        etag: Option<ETag>,
        scope: WriteScope,
    ) -> Result<bool, CatalogError> {
        match &self.backend {
            CatalogBackend::Cellar(client) => {
                self.write_cellar(client, document, etag, scope).await
            }
            #[cfg(test)]
            CatalogBackend::Fixture => self.write_fixture(document, etag).await,
        }
    }

    #[cfg(test)]
    pub(crate) async fn write_fixture(
        &self,
        document: &CatalogDocument,
        etag: Option<ETag>,
    ) -> Result<bool, CatalogError> {
        let body = Bytes::from(serde_json::to_vec(document)?);
        if body.len() as u64 > MAX_CATALOG_BYTES {
            return Err(CatalogError::Invalid("catalog exceeds its byte limit"));
        }
        let result = match etag {
            Some(etag) => self.root.store.update(&self.path, body, etag).await,
            None => {
                self.root
                    .store
                    .create_strict_with_etag(&self.path, body)
                    .await
            }
        };
        match result {
            Ok(_) => Ok(true),
            Err(StorageError::StateConflict { .. }) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

fn browser_repository_prefix(repository: Uuid) -> String {
    format!("browser-repositories/{repository}")
}

#[cfg(test)]
mod tests;
