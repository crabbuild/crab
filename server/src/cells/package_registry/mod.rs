use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{
    Error, Result,
    application::{Mutation, MutationResult, Read, SqlValue, Transaction},
};

pub(crate) mod artifacts;
pub(crate) mod blobs;
pub(crate) mod deleted;
pub(crate) mod manifests;
pub(crate) mod retention;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::ExpireUpload;
pub(crate) mod tokens;
pub(crate) mod uploads;

pub(super) use crab_server_cell_protocol::bindings::{
    PACKAGE_REGISTRY_CLASS as CLASS, PACKAGE_REGISTRY_NAMESPACE as NAMESPACE,
};
const SCHEMA_FORMAT: i64 = 1;
const MAX_VERSION: u64 = 9_007_199_254_740_991;
pub(crate) const RESTORE_WINDOW_MS: u64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RegistryVisibility {
    Private,
    Internal,
    Public,
}

impl RegistryVisibility {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Internal => "internal",
            Self::Public => "public",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self> {
        match value {
            "private" => Ok(Self::Private),
            "internal" => Ok(Self::Internal),
            "public" => Ok(Self::Public),
            _ => Err(Error::Invalid("registry visibility is invalid")),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegistryRecord {
    pub id: Uuid,
    pub owner: String,
    pub slug: String,
    pub ecosystem: String,
    pub display_name: String,
    pub description: String,
    pub visibility: RegistryVisibility,
    pub storage_generation: u64,
    pub policy_revision: u64,
    #[serde(default)]
    pub writes_paused: bool,
    #[serde(default)]
    pub short_lived_writers: bool,
    #[serde(default)]
    pub quota_bytes: u64,
    #[serde(default)]
    pub stored_bytes: u64,
    pub retired: bool,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default)]
    pub retention: Option<retention::RetentionPolicy>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConfigureRegistryInput {
    pub id: Uuid,
    pub owner: String,
    pub slug: String,
    pub ecosystem: String,
    pub display_name: String,
    pub description: String,
    pub visibility: RegistryVisibility,
    pub actor: String,
}

pub(crate) struct ConfigureRegistry;

impl Mutation for ConfigureRegistry {
    const CLASS: &'static str = CLASS;
    type Input = ConfigureRegistryInput;
    type Output = RegistryRecord;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        if input.id.is_nil()
            || input.owner.is_empty()
            || input.slug.is_empty()
            || input.ecosystem.is_empty()
        {
            return Err(Error::Invalid("invalid package registry configuration"));
        }
        let identity = identity_id(context)?;
        if identity != input.id {
            return Err(Error::Invalid("package registry ID disagrees with Cell"));
        }
        if let Some(existing) = load_metadata(context)? {
            if existing.owner == input.owner
                && existing.slug == input.slug
                && existing.ecosystem == input.ecosystem
            {
                return Ok(MutationResult::Success(existing));
            }
            return Err(Error::RequestConflict);
        }
        let now = now_u64(context.now_ms())?;
        let display_name = if input.display_name.trim().is_empty() {
            input.slug.clone()
        } else {
            input.display_name
        };
        context.query(
            "INSERT INTO registry_metadata
             (singleton, owner, slug, ecosystem, display_name, description, visibility,
              storage_generation, policy_revision, retired, created_at_ms, updated_at_ms)
             VALUES (1, ?, ?, ?, ?, ?, ?, 1, 1, 0, ?, ?)",
            &[
                SqlValue::Text(input.owner),
                SqlValue::Text(input.slug),
                SqlValue::Text(input.ecosystem),
                SqlValue::Text(display_name),
                SqlValue::Text(input.description),
                SqlValue::Text(input.visibility.as_str().to_owned()),
                SqlValue::Integer(now as i64),
                SqlValue::Integer(now as i64),
            ],
        )?;
        record_event(
            context,
            "registry.created",
            &input.actor,
            serde_json::json!({ "visibility": input.visibility }),
        )?;
        advance(context)?;
        let record = load_metadata(context)?.ok_or(Error::Invalid("missing registry metadata"))?;
        Ok(MutationResult::Success(record))
    }
}

pub(crate) struct GetRegistry;

impl Read for GetRegistry {
    const CLASS: &'static str = CLASS;
    type Input = ();
    type Output = Option<RegistryRecord>;

    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<Self::Output> {
        load_metadata(context)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateRegistryPolicyInput {
    pub expected_policy_revision: u64,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub visibility: Option<RegistryVisibility>,
    pub writes_paused: Option<bool>,
    pub short_lived_writers: Option<bool>,
    pub quota_bytes: Option<u64>,
    pub publisher_teams: Option<Vec<Uuid>>,
    pub actor: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum PolicyUpdateOutcome {
    Updated(RegistryRecord),
    Conflict { current_revision: u64 },
    Retired,
}

// Team IDs may refer to secret teams. Keep them off the member-visible
// registry record and resolve them only for owners and authorization.
pub(crate) struct PublisherTeams;

impl Read for PublisherTeams {
    const CLASS: &'static str = CLASS;
    type Input = ();
    type Output = Vec<Uuid>;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        require_active_metadata(context)?;
        let rows = context.query(
            "SELECT team FROM registry_publisher_teams ORDER BY team",
            &[],
        )?;
        rows.rows.iter().map(|row| req_uuid(&row[0])).collect()
    }
}

pub(crate) struct UpdateRegistryPolicy;

impl Mutation for UpdateRegistryPolicy {
    const CLASS: &'static str = CLASS;
    type Input = UpdateRegistryPolicyInput;
    type Output = PolicyUpdateOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let current = load_metadata(context)?.ok_or(Error::NotInitialized)?;
        if current.retired {
            return Ok(MutationResult::Rejected(PolicyUpdateOutcome::Retired));
        }
        if current.policy_revision != input.expected_policy_revision {
            return Ok(MutationResult::Rejected(PolicyUpdateOutcome::Conflict {
                current_revision: current.policy_revision,
            }));
        }
        if let Some(teams) = &input.publisher_teams {
            if teams.len() > crate::catalog::MAX_TEAM_GRANTS || teams.iter().any(Uuid::is_nil) {
                return Err(Error::Invalid("invalid registry publisher teams"));
            }
            context.query("DELETE FROM registry_publisher_teams", &[])?;
            for team in teams {
                context.query(
                    "INSERT INTO registry_publisher_teams(team) VALUES (?)",
                    &[SqlValue::Blob(team.as_bytes().to_vec())],
                )?;
            }
        }
        let next_policy = next_policy_revision(&current)?;
        let now = now_u64(context.now_ms())?;
        let display_name = input.display_name.unwrap_or(current.display_name);
        let description = input.description.unwrap_or(current.description);
        let visibility = input.visibility.unwrap_or(current.visibility);
        let writes_paused = input.writes_paused.unwrap_or(current.writes_paused);
        let short_lived_writers = input
            .short_lived_writers
            .unwrap_or(current.short_lived_writers);
        let quota_bytes = input.quota_bytes.unwrap_or(current.quota_bytes);
        if quota_bytes > MAX_VERSION {
            return Err(Error::Invalid(
                "registry quota exceeds the supported byte range",
            ));
        }
        context.query(
            "UPDATE registry_usage SET short_lived_writers = ?, quota_bytes = ? WHERE singleton = 1",
            &[SqlValue::Integer(i64::from(short_lived_writers)), SqlValue::Integer(quota_bytes as i64)],
        )?;
        context.query(
            "UPDATE registry_metadata
             SET display_name = ?, description = ?, visibility = ?, writes_paused = ?,
                 policy_revision = ?, updated_at_ms = ?
             WHERE singleton = 1",
            &[
                SqlValue::Text(display_name),
                SqlValue::Text(description),
                SqlValue::Text(visibility.as_str().to_owned()),
                SqlValue::Integer(i64::from(writes_paused)),
                SqlValue::Integer(next_policy as i64),
                SqlValue::Integer(now as i64),
            ],
        )?;
        record_event(
            context,
            "registry.policy_updated",
            &input.actor,
            serde_json::json!({
                "policy_revision": next_policy,
                "visibility": visibility,
                "writes_paused": writes_paused,
                "short_lived_writers": short_lived_writers,
                "quota_bytes": quota_bytes,
                "publisher_teams": input.publisher_teams,
            }),
        )?;
        advance(context)?;
        let updated = load_metadata(context)?.ok_or(Error::Invalid("missing registry metadata"))?;
        Ok(MutationResult::Success(PolicyUpdateOutcome::Updated(
            updated,
        )))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetireRegistryInput {
    pub actor: String,
}

pub(crate) struct RetireRegistry;

impl Mutation for RetireRegistry {
    const CLASS: &'static str = CLASS;
    type Input = RetireRegistryInput;
    type Output = RegistryRecord;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let current = load_metadata(context)?.ok_or(Error::NotInitialized)?;
        if current.retired {
            return Ok(MutationResult::Success(current));
        }
        let next_policy = current
            .policy_revision
            .checked_add(1)
            .filter(|v| *v <= MAX_VERSION)
            .ok_or(Error::Invalid("policy revision exhausted"))?;
        let now = now_u64(context.now_ms())?;
        context.query(
            "UPDATE registry_metadata
             SET retired = 1, policy_revision = ?, updated_at_ms = ?
             WHERE singleton = 1",
            &[
                SqlValue::Integer(next_policy as i64),
                SqlValue::Integer(now as i64),
            ],
        )?;
        record_event(
            context,
            "registry.retired",
            &input.actor,
            serde_json::json!({}),
        )?;
        advance(context)?;
        let updated = load_metadata(context)?.ok_or(Error::Invalid("missing registry metadata"))?;
        Ok(MutationResult::Success(updated))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListSummariesInput {
    pub name_contains: String,
    pub skip: u64,
    pub limit: usize,
    /// Browser pages start after this name, empty on the first page.
    /// Offset-based clients omit it and need the exact match count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

enum Catalog {
    Images,
    Packages,
}

struct SummaryNames {
    names: Vec<String>,
    total: Option<u64>,
}

// Keep lookahead in the name query. A summary can load many versions, tags
// and files, so the extra name must never trigger a summary read.
fn summary_names(
    context: &Transaction<'_>,
    input: &ListSummariesInput,
    catalog: Catalog,
) -> Result<SummaryNames> {
    let (source, key, search) = match catalog {
        Catalog::Images => ("FROM oci_usage WHERE 1", "image", "instr(image, ?) > 0"),
        Catalog::Packages if input.name_contains.is_empty() => {
            ("FROM pkg_usage WHERE 1", "package", "")
        }
        Catalog::Packages => (
            "FROM pkg_versions WHERE deleted_at_ms IS NULL",
            "package",
            "(instr(lower(package), ?) > 0 OR instr(lower(display_name), ?) > 0)",
        ),
    };
    let mut matching = source.to_owned();
    let mut params = Vec::new();
    if !input.name_contains.is_empty() {
        matching.push_str(" AND ");
        matching.push_str(search);
        let needle = SqlValue::Text(input.name_contains.to_ascii_lowercase());
        if matches!(catalog, Catalog::Packages) {
            params.push(needle.clone());
        }
        params.push(needle);
    }
    let total = if let Some(after) = &input.after {
        matching.push_str(&format!(" AND {key} > ?"));
        params.push(SqlValue::Text(after.clone()));
        None
    } else {
        let counts = context.query(&format!("SELECT COUNT(DISTINCT {key}) {matching}"), &params)?;
        let row = counts
            .rows
            .first()
            .ok_or(Error::Invalid("missing registry count"))?;
        Some(req_u64(&row[0])?)
    };
    let limit = input.limit.clamp(1, artifacts::PAGE_ROWS);
    params.push(SqlValue::Integer((limit + 1) as i64));
    params.push(SqlValue::Integer(
        i64::try_from(input.skip).unwrap_or(i64::MAX),
    ));
    let rows = context.query(
        &format!("SELECT DISTINCT {key} {matching} ORDER BY {key} LIMIT ? OFFSET ?"),
        &params,
    )?;
    let names = rows
        .rows
        .iter()
        .map(|row| req_text(&row[0]))
        .collect::<Result<_>>()?;
    Ok(SummaryNames { names, total })
}

/// Registries created before indexes paged through versions in publication
/// order, downloads looked files up by name alone, and joins read a version's
/// state without its row, lack these indexes. Each key comparison in WITHOUT
/// ROWID `pkg_versions` reads a row that spills past its page in full.
const INDEXES_SQL: &str = "
CREATE INDEX IF NOT EXISTS pkg_assets_by_filename
ON pkg_assets(filename);

CREATE INDEX IF NOT EXISTS pkg_versions_by_publication
ON pkg_versions(package, created_at_ms, version);

CREATE INDEX IF NOT EXISTS pkg_versions_state
ON pkg_versions(package, version, deleted_at_ms, updated_at_ms);

CREATE INDEX IF NOT EXISTS registry_tokens_by_creation
ON registry_tokens(created_at_ms, token_id);

CREATE INDEX IF NOT EXISTS pkg_versions_deleted
ON pkg_versions(deleted_at_ms, package, version) WHERE deleted_at_ms IS NOT NULL;

CREATE INDEX IF NOT EXISTS oci_manifests_deleted
ON oci_manifests(deleted_at_ms, image, digest) WHERE deleted_at_ms IS NOT NULL;
";

pub(in crate::cells) fn initialize(
    context: &Transaction<'_>,
    id: Uuid,
    create: bool,
) -> Result<()> {
    if id.is_nil() {
        return Err(Error::Invalid("package registry ID is invalid"));
    }
    let tables = context.query(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'registry_identity'",
        &[],
    )?;
    if tables.rows.is_empty() {
        if !create {
            return Err(Error::NotInitialized);
        }
        context.install_schema(include_str!("schema.sql"))?;
        context.install_schema(include_str!("usage.sql"))?;
        context.query(
            "INSERT INTO registry_identity(singleton, id, format, app_revision) VALUES (1, ?, ?, 0)",
            &[
                SqlValue::Blob(id.as_bytes().to_vec()),
                SqlValue::Integer(SCHEMA_FORMAT),
            ],
        )?;
        return Ok(());
    }
    let stored = identity_id(context)?;
    if stored != id {
        return Err(Error::Invalid(
            "package registry Cell identity disagrees with its address",
        ));
    }
    if context
        .query(
            "SELECT 1 FROM pragma_table_info('registry_metadata') WHERE name = 'writes_paused'",
            &[],
        )?
        .rows
        .is_empty()
    {
        context.install_schema("ALTER TABLE registry_metadata ADD COLUMN writes_paused INTEGER NOT NULL DEFAULT 0 CHECK (writes_paused IN (0, 1));")?;
    }
    let pkg_tables = context.query(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'pkg_versions'",
        &[],
    )?;
    if pkg_tables.rows.is_empty() {
        context.install_schema(artifacts::UPGRADE_PKG_TABLES_SQL)?;
    }
    if context
        .query(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'registry_usage'",
            &[],
        )?
        .rows
        .is_empty()
    {
        context.install_schema(include_str!("usage.sql"))?;
    }
    let indexes = context.query(
        "SELECT 1 FROM sqlite_master WHERE type = 'index'
         AND name IN (
             'pkg_assets_by_filename', 'pkg_versions_by_publication', 'pkg_versions_state',
             'registry_tokens_by_creation', 'pkg_versions_deleted', 'oci_manifests_deleted'
         )",
        &[],
    )?;
    if indexes.rows.len() < 6 {
        context.install_schema(INDEXES_SQL)?;
    }
    let retention_table = context.query(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name IN ('registry_retention','pkg_restores')",
        &[],
    )?;
    if retention_table.rows.len() != 2 {
        context.install_schema(retention::TABLE_SQL)?;
    }
    Ok(())
}

crate::cells::operation::dispatch! {
    Read dispatch_read, "unknown package registry query";
    deleted::ListDeleted => "package_registry.deleted.list_deleted",
    PublisherTeams => "package_registry.publisher_teams",
    GetRegistry => "package_registry.get_registry",
    tokens::ListTokensV1 => "package_registry.tokens.list_tokens_v1",
    tokens::ListTokens => "package_registry.tokens.list_tokens",
    tokens::VerifyToken => "package_registry.tokens.verify_token",
    uploads::GetUpload => "package_registry.uploads.get_upload",
    blobs::GetRepoBlob => "package_registry.blobs.get_repo_blob",
    manifests::ResolveManifest => "package_registry.manifests.resolve_manifest",
    manifests::ListTags => "package_registry.manifests.list_tags",
    manifests::ListReferrers => "package_registry.manifests.list_referrers",
    manifests::ListImages => "package_registry.manifests.list_images",
    manifests::ListVersions => "package_registry.manifests.list_versions",
    manifests::ListImageSummaries => "package_registry.manifests.list_image_summaries",
    manifests::GetImageUsage => "package_registry.manifests.get_image_usage",
    manifests::GetManifestInspectionMeta => "package_registry.manifests.get_manifest_inspection_meta",
    artifacts::ListPackageSummaries => "package_registry.artifacts.list_package_summaries",
    artifacts::GetPackageUsage => "package_registry.artifacts.get_package_usage",
    artifacts::ListPackageNames => "package_registry.artifacts.list_package_names",
    artifacts::GetPackageDetail => "package_registry.artifacts.get_package_detail",
    artifacts::ResolvePackageAsset => "package_registry.artifacts.resolve_package_asset",
    artifacts::ListPackageVersions => "package_registry.artifacts.list_package_versions",
    artifacts::ListPackageFiles => "package_registry.artifacts.list_package_files",
    artifacts::ListPackageTags => "package_registry.artifacts.list_package_tags",
    artifacts::ListVersionSummaries => "package_registry.artifacts.list_version_summaries",
    artifacts::ListVersionFiles => "package_registry.artifacts.list_version_files",
    retention::RetentionDue => "package_registry.retention.retention_due",
    retention::PreviewRetention => "package_registry.retention.preview_retention",
    artifacts::ListRegistryVersions => "package_registry.artifacts.list_registry_versions",
}

crate::cells::operation::dispatch! {
    Mutation dispatch_mutation, "unknown package registry command";
    ConfigureRegistry => "package_registry.configure_registry",
    UpdateRegistryPolicy => "package_registry.update_registry_policy",
    RetireRegistry => "package_registry.retire_registry",
    tokens::CreateToken => "package_registry.tokens.create_token",
    tokens::RevokeToken => "package_registry.tokens.revoke_token",
    uploads::ReapUploads => "package_registry.uploads.reap_uploads",
    uploads::AckPartDeletes => "package_registry.uploads.ack_part_deletes",
    uploads::StartUpload => "package_registry.uploads.start_upload",
    #[cfg(test)]
    tests::ExpireUpload => "package_registry.tests.expire_upload",
    #[cfg(test)]
    tests::InspectStateIndex => "package_registry.tests.inspect_state_index",
    #[cfg(test)]
    retention::tests::BackdateVersion => "package_registry.retention.tests.backdate_version",
    uploads::AppendUploadPart => "package_registry.uploads.append_upload_part",
    uploads::CompleteUpload => "package_registry.uploads.complete_upload",
    uploads::CancelUpload => "package_registry.uploads.cancel_upload",
    blobs::CommitDirectBlob => "package_registry.blobs.commit_direct_blob",
    blobs::MountBlob => "package_registry.blobs.mount_blob",
    manifests::PutManifest => "package_registry.manifests.put_manifest",
    manifests::DeleteManifestOrTag => "package_registry.manifests.delete_manifest_or_tag",
    manifests::RestoreManifest => "package_registry.manifests.restore_manifest",
    manifests::SetTagAlias => "package_registry.manifests.set_tag_alias",
    artifacts::PublishPackageAsset => "package_registry.artifacts.publish_package_asset",
    artifacts::SetPackageTag => "package_registry.artifacts.set_package_tag",
    artifacts::DeletePackageTag => "package_registry.artifacts.delete_package_tag",
    artifacts::SetPackageYank => "package_registry.artifacts.set_package_yank",
    artifacts::SoftDeletePackageVersion => "package_registry.artifacts.soft_delete_package_version",
    artifacts::RestorePackageVersion => "package_registry.artifacts.restore_package_version",
    retention::SetRetentionPolicy => "package_registry.retention.set_retention_policy",
    retention::ApplyRetention => "package_registry.retention.apply_retention",
}

pub(super) fn identity_id(context: &Transaction<'_>) -> Result<Uuid> {
    let rows = context.query(
        "SELECT id, format FROM registry_identity WHERE singleton = 1",
        &[],
    )?;
    let Some([SqlValue::Blob(id), SqlValue::Integer(format)]) =
        rows.rows.first().map(Vec::as_slice)
    else {
        return Err(Error::Invalid("package registry identity missing"));
    };
    if *format != SCHEMA_FORMAT {
        return Err(Error::Invalid("package registry schema format mismatch"));
    }
    Uuid::from_slice(id).map_err(Error::sdk)
}

pub(super) fn load_metadata(context: &Transaction<'_>) -> Result<Option<RegistryRecord>> {
    let id = identity_id(context)?;
    let rows = context.query(
        "SELECT owner, slug, ecosystem, display_name, description, visibility,
                storage_generation, policy_revision, writes_paused, retired, created_at_ms, updated_at_ms,
                short_lived_writers, quota_bytes, stored_bytes
         FROM registry_metadata JOIN registry_usage USING(singleton) WHERE singleton = 1",
        &[],
    )?;
    let Some(row) = rows.rows.first() else {
        return Ok(None);
    };
    let [
        SqlValue::Text(owner),
        SqlValue::Text(slug),
        SqlValue::Text(ecosystem),
        SqlValue::Text(display_name),
        SqlValue::Text(description),
        SqlValue::Text(visibility),
        SqlValue::Integer(storage_generation),
        SqlValue::Integer(policy_revision),
        SqlValue::Integer(writes_paused),
        SqlValue::Integer(retired),
        SqlValue::Integer(created_at_ms),
        SqlValue::Integer(updated_at_ms),
        SqlValue::Integer(short_lived_writers),
        SqlValue::Integer(quota_bytes),
        SqlValue::Integer(stored_bytes),
    ] = row.as_slice()
    else {
        return Err(Error::Invalid("package registry metadata row is invalid"));
    };
    Ok(Some(RegistryRecord {
        id,
        owner: owner.clone(),
        slug: slug.clone(),
        ecosystem: ecosystem.clone(),
        display_name: display_name.clone(),
        description: description.clone(),
        visibility: RegistryVisibility::parse(visibility)?,
        storage_generation: to_u64(*storage_generation)?,
        policy_revision: to_u64(*policy_revision)?,
        writes_paused: *writes_paused != 0,
        short_lived_writers: *short_lived_writers != 0,
        quota_bytes: to_u64(*quota_bytes)?,
        stored_bytes: to_u64(*stored_bytes)?,
        retired: *retired != 0,
        created_at_ms: to_u64(*created_at_ms)?,
        updated_at_ms: to_u64(*updated_at_ms)?,
        retention: retention::load_policy(context)?,
    }))
}

impl RegistryRecord {
    // Only new locators consume quota. Replays, mounts and restores must
    // remain possible even when an owner lowers the limit below current use.
    fn check_capacity(&self, size: u64) -> Result<()> {
        if self.quota_bytes != 0 && size > self.quota_bytes.saturating_sub(self.stored_bytes) {
            return Err(Error::AccessDenied);
        }
        Ok(())
    }
}

fn next_policy_revision(current: &RegistryRecord) -> Result<u64> {
    current
        .policy_revision
        .checked_add(1)
        .filter(|v| *v <= MAX_VERSION)
        .ok_or(Error::Invalid("policy revision exhausted"))
}

pub(super) fn require_active_metadata(context: &Transaction<'_>) -> Result<RegistryRecord> {
    let record = load_metadata(context)?.ok_or(Error::NotInitialized)?;
    if record.retired {
        return Err(Error::NotInitialized);
    }
    Ok(record)
}

// A pause can commit on a peer while an upload is staging. Check inside
// the content transaction so a refusal also permits staged object cleanup.
// Policy and credential management stay available during maintenance.
fn require_writable_metadata(context: &Transaction<'_>) -> Result<RegistryRecord> {
    let record = require_active_metadata(context)?;
    if record.writes_paused {
        return Err(Error::AccessDenied);
    }
    Ok(record)
}

pub(super) fn advance(context: &Transaction<'_>) -> Result<()> {
    let rows = context.query(
        "SELECT app_revision FROM registry_identity WHERE singleton = 1",
        &[],
    )?;
    let Some([SqlValue::Integer(current)]) = rows.rows.first().map(Vec::as_slice) else {
        return Err(Error::Invalid("package registry revision missing"));
    };
    let next = u64::try_from(*current)
        .ok()
        .and_then(|v| v.checked_add(1))
        .filter(|v| *v <= MAX_VERSION)
        .ok_or(Error::Invalid("package registry revision exhausted"))?;
    context.query(
        "UPDATE registry_identity SET app_revision = ? WHERE singleton = 1",
        &[SqlValue::Integer(next as i64)],
    )?;
    Ok(())
}

pub(super) fn record_event(
    context: &Transaction<'_>,
    kind: &str,
    actor: &str,
    payload: Value,
) -> Result<()> {
    let event_id = Uuid::now_v7();
    let now = now_u64(context.now_ms())?;
    let payload_json = serde_json::to_string(&payload)?;
    context.query(
        "INSERT INTO registry_events(event_id, kind, actor, payload_json, created_at_ms)
         VALUES (?, ?, ?, ?, ?)",
        &[
            SqlValue::Blob(event_id.as_bytes().to_vec()),
            SqlValue::Text(kind.to_owned()),
            SqlValue::Text(actor.to_owned()),
            SqlValue::Text(payload_json),
            SqlValue::Integer(now as i64),
        ],
    )?;
    Ok(())
}

pub(super) fn now_u64(now_ms: i64) -> Result<u64> {
    to_u64(now_ms)
}

pub(super) fn to_u64(value: i64) -> Result<u64> {
    u64::try_from(value).map_err(|_| Error::Invalid("package registry integer is negative"))
}

pub(super) fn opt_text(value: &SqlValue) -> Result<Option<String>> {
    match value {
        SqlValue::Null => Ok(None),
        SqlValue::Text(value) => Ok(Some(value.clone())),
        _ => Err(Error::Invalid("expected text or null")),
    }
}

pub(super) fn opt_u64(value: &SqlValue) -> Result<Option<u64>> {
    match value {
        SqlValue::Null => Ok(None),
        SqlValue::Integer(value) => Ok(Some(to_u64(*value)?)),
        _ => Err(Error::Invalid("expected integer or null")),
    }
}

pub(super) fn req_text(value: &SqlValue) -> Result<String> {
    match value {
        SqlValue::Text(value) => Ok(value.clone()),
        _ => Err(Error::Invalid("expected text")),
    }
}

pub(super) fn req_u64(value: &SqlValue) -> Result<u64> {
    match value {
        SqlValue::Integer(value) => to_u64(*value),
        _ => Err(Error::Invalid("expected integer")),
    }
}

pub(super) fn req_uuid(value: &SqlValue) -> Result<Uuid> {
    match value {
        SqlValue::Blob(bytes) => Uuid::from_slice(bytes).map_err(Error::sdk),
        _ => Err(Error::Invalid("expected uuid blob")),
    }
}
