use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{
    Error, Result,
    application::{
        Mutation, MutationResult, Read, SqlValue, Transaction, invoke_mutation, invoke_read,
    },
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

pub(in crate::cells) const CLASS: &str = "PackageRegistry";
pub(in crate::cells) const NAMESPACE: &str = "PACKAGE_REGISTRIES";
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
    const ID: u32 = 1;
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
    const ID: u32 = 2;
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
    const ID: u32 = 65;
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
    const ID: u32 = 3;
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
    const ID: u32 = 4;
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

pub(in crate::cells) fn dispatch_read(
    context: &mut Transaction<'_>,
    operation: u32,
    input: Value,
) -> Result<Value> {
    match operation {
        deleted::ListDeleted::ID => invoke_read::<deleted::ListDeleted>(context, input),
        PublisherTeams::ID => invoke_read::<PublisherTeams>(context, input),
        GetRegistry::ID => invoke_read::<GetRegistry>(context, input),
        tokens::ListTokensV1::ID => invoke_read::<tokens::ListTokensV1>(context, input),
        tokens::ListTokens::ID => invoke_read::<tokens::ListTokens>(context, input),
        tokens::VerifyToken::ID => invoke_read::<tokens::VerifyToken>(context, input),
        uploads::GetUpload::ID => invoke_read::<uploads::GetUpload>(context, input),
        blobs::GetRepoBlob::ID => invoke_read::<blobs::GetRepoBlob>(context, input),
        manifests::ResolveManifest::ID => invoke_read::<manifests::ResolveManifest>(context, input),
        manifests::ListTags::ID => invoke_read::<manifests::ListTags>(context, input),
        manifests::ListReferrers::ID => invoke_read::<manifests::ListReferrers>(context, input),
        manifests::ListImages::ID => invoke_read::<manifests::ListImages>(context, input),
        manifests::ListVersions::ID => invoke_read::<manifests::ListVersions>(context, input),
        manifests::ListImageSummaries::ID => {
            invoke_read::<manifests::ListImageSummaries>(context, input)
        }
        manifests::GetImageUsage::ID => invoke_read::<manifests::GetImageUsage>(context, input),
        manifests::GetManifestInspectionMeta::ID => {
            invoke_read::<manifests::GetManifestInspectionMeta>(context, input)
        }
        artifacts::ListPackageSummaries::ID => {
            invoke_read::<artifacts::ListPackageSummaries>(context, input)
        }
        artifacts::GetPackageUsage::ID => invoke_read::<artifacts::GetPackageUsage>(context, input),
        artifacts::ListPackageNames::ID => {
            invoke_read::<artifacts::ListPackageNames>(context, input)
        }
        artifacts::GetPackageDetail::ID => {
            invoke_read::<artifacts::GetPackageDetail>(context, input)
        }
        artifacts::ResolvePackageAsset::ID => {
            invoke_read::<artifacts::ResolvePackageAsset>(context, input)
        }
        artifacts::ListPackageVersions::ID => {
            invoke_read::<artifacts::ListPackageVersions>(context, input)
        }
        artifacts::ListPackageFiles::ID => {
            invoke_read::<artifacts::ListPackageFiles>(context, input)
        }
        artifacts::ListPackageTags::ID => invoke_read::<artifacts::ListPackageTags>(context, input),
        artifacts::ListVersionSummaries::ID => {
            invoke_read::<artifacts::ListVersionSummaries>(context, input)
        }
        artifacts::ListVersionFiles::ID => {
            invoke_read::<artifacts::ListVersionFiles>(context, input)
        }
        retention::RetentionDue::ID => invoke_read::<retention::RetentionDue>(context, input),
        retention::PreviewRetention::ID => {
            invoke_read::<retention::PreviewRetention>(context, input)
        }
        artifacts::ListRegistryVersions::ID => {
            invoke_read::<artifacts::ListRegistryVersions>(context, input)
        }
        _ => Err(Error::Invalid("unknown package registry query")),
    }
}

pub(in crate::cells) fn dispatch_mutation(
    context: &mut Transaction<'_>,
    operation: u32,
    input: Value,
) -> Result<MutationResult<Value>> {
    match operation {
        ConfigureRegistry::ID => invoke_mutation::<ConfigureRegistry>(context, input),
        UpdateRegistryPolicy::ID => invoke_mutation::<UpdateRegistryPolicy>(context, input),
        RetireRegistry::ID => invoke_mutation::<RetireRegistry>(context, input),
        tokens::CreateToken::ID => invoke_mutation::<tokens::CreateToken>(context, input),
        tokens::RevokeToken::ID => invoke_mutation::<tokens::RevokeToken>(context, input),
        uploads::ReapUploads::ID => invoke_mutation::<uploads::ReapUploads>(context, input),
        uploads::AckPartDeletes::ID => invoke_mutation::<uploads::AckPartDeletes>(context, input),
        uploads::StartUpload::ID => invoke_mutation::<uploads::StartUpload>(context, input),
        #[cfg(test)]
        tests::ExpireUpload::ID => invoke_mutation::<tests::ExpireUpload>(context, input),
        #[cfg(test)]
        tests::InspectStateIndex::ID => invoke_mutation::<tests::InspectStateIndex>(context, input),
        #[cfg(test)]
        retention::tests::BackdateVersion::ID => {
            invoke_mutation::<retention::tests::BackdateVersion>(context, input)
        }
        uploads::AppendUploadPart::ID => {
            invoke_mutation::<uploads::AppendUploadPart>(context, input)
        }
        uploads::CompleteUpload::ID => invoke_mutation::<uploads::CompleteUpload>(context, input),
        uploads::CancelUpload::ID => invoke_mutation::<uploads::CancelUpload>(context, input),
        blobs::CommitDirectBlob::ID => invoke_mutation::<blobs::CommitDirectBlob>(context, input),
        blobs::MountBlob::ID => invoke_mutation::<blobs::MountBlob>(context, input),
        manifests::PutManifest::ID => invoke_mutation::<manifests::PutManifest>(context, input),
        manifests::DeleteManifestOrTag::ID => {
            invoke_mutation::<manifests::DeleteManifestOrTag>(context, input)
        }
        manifests::RestoreManifest::ID => {
            invoke_mutation::<manifests::RestoreManifest>(context, input)
        }
        manifests::SetTagAlias::ID => invoke_mutation::<manifests::SetTagAlias>(context, input),
        artifacts::PublishPackageAsset::ID => {
            invoke_mutation::<artifacts::PublishPackageAsset>(context, input)
        }
        artifacts::SetPackageTag::ID => invoke_mutation::<artifacts::SetPackageTag>(context, input),
        artifacts::DeletePackageTag::ID => {
            invoke_mutation::<artifacts::DeletePackageTag>(context, input)
        }
        artifacts::SetPackageYank::ID => {
            invoke_mutation::<artifacts::SetPackageYank>(context, input)
        }
        artifacts::SoftDeletePackageVersion::ID => {
            invoke_mutation::<artifacts::SoftDeletePackageVersion>(context, input)
        }
        artifacts::RestorePackageVersion::ID => {
            invoke_mutation::<artifacts::RestorePackageVersion>(context, input)
        }
        retention::SetRetentionPolicy::ID => {
            invoke_mutation::<retention::SetRetentionPolicy>(context, input)
        }
        retention::ApplyRetention::ID => {
            invoke_mutation::<retention::ApplyRetention>(context, input)
        }
        _ => Err(Error::Invalid("unknown package registry command")),
    }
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
