use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    CLASS, RESTORE_WINDOW_MS, advance,
    blobs::{BlobRecord, BlobStorageKind, load_blob, upsert_registry_blob},
    now_u64, opt_text, opt_u64, record_event, req_text, req_u64, req_uuid, require_active_metadata,
};
use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, SqlValue, Transaction},
};

pub(super) const UPGRADE_PKG_TABLES_SQL: &str = "
CREATE TABLE IF NOT EXISTS pkg_versions (
    package TEXT NOT NULL,
    version TEXT NOT NULL,
    display_name TEXT NOT NULL,
    publication_id BLOB NOT NULL CHECK (length(publication_id) = 16),
    summary TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    license TEXT NULL,
    author TEXT NULL,
    homepage TEXT NULL,
    metadata_json TEXT NULL,
    yanked INTEGER NOT NULL DEFAULT 0 CHECK (yanked IN (0, 1)),
    yank_reason TEXT NULL,
    deleted_at_ms INTEGER NULL,
    published_by TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    PRIMARY KEY (package, version)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS pkg_assets (
    package TEXT NOT NULL,
    version TEXT NOT NULL,
    filename TEXT NOT NULL,
    digest TEXT NOT NULL REFERENCES registry_blobs(digest),
    sha1 TEXT NULL,
    sha512_sri TEXT NULL,
    md5 TEXT NULL,
    media_type TEXT NOT NULL,
    size INTEGER NOT NULL CHECK (size >= 0),
    asset_metadata_json TEXT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    PRIMARY KEY (package, version, filename)
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS pkg_assets_by_digest
ON pkg_assets(digest);

CREATE TABLE IF NOT EXISTS pkg_tags (
    package TEXT NOT NULL,
    tag TEXT NOT NULL,
    version TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    updated_by TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    PRIMARY KEY (package, tag)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS pkg_tag_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    package TEXT NOT NULL,
    tag TEXT NOT NULL,
    previous_version TEXT NULL,
    new_version TEXT NULL,
    actor TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0)
) STRICT;
";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageVersionRecord {
    pub package: String,
    pub version: String,
    pub display_name: String,
    pub publication_id: Uuid,
    pub summary: String,
    pub description: String,
    pub license: Option<String>,
    pub author: Option<String>,
    pub homepage: Option<String>,
    pub metadata_json: Option<String>,
    pub yanked: bool,
    pub yank_reason: Option<String>,
    pub deleted_at_ms: Option<u64>,
    pub published_by: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageAssetRecord {
    pub package: String,
    pub version: String,
    pub filename: String,
    pub digest: String,
    pub sha1: Option<String>,
    pub sha512_sri: Option<String>,
    pub md5: Option<String>,
    pub media_type: String,
    pub size: u64,
    pub asset_metadata_json: Option<String>,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageTagView {
    pub tag: String,
    pub version: String,
    pub revision: u64,
    pub updated_by: String,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageTagHistoryEntry {
    pub id: u64,
    pub tag: String,
    pub previous_version: Option<String>,
    pub new_version: Option<String>,
    pub actor: String,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageSummary {
    pub package: String,
    pub display_name: String,
    pub latest_version: Option<String>,
    pub version_count: u64,
    pub asset_count: u64,
    pub total_size_bytes: u64,
    pub summary: String,
    pub license: Option<String>,
    pub tags: Vec<PackageTagView>,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageVersionDetail {
    pub record: PackageVersionRecord,
    pub assets: Vec<PackageAssetRecord>,
    pub tags: Vec<PackageTagView>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageDetail {
    pub package: String,
    pub display_name: String,
    pub versions: Vec<PackageVersionDetail>,
    pub tags: Vec<PackageTagView>,
    pub tag_history: Vec<PackageTagHistoryEntry>,
    pub blobs: Vec<BlobRecord>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishPackageAssetInput {
    pub package: String,
    pub display_name: String,
    pub version: String,
    pub summary: String,
    pub description: String,
    pub license: Option<String>,
    pub author: Option<String>,
    pub homepage: Option<String>,
    pub metadata_json: Option<String>,
    pub filename: String,
    pub digest: String,
    pub sha1: Option<String>,
    pub sha512_sri: Option<String>,
    pub md5: Option<String>,
    pub media_type: String,
    pub size: u64,
    pub locator_id: Uuid,
    pub storage_generation: u64,
    pub storage_kind: BlobStorageKind,
    pub asset_metadata_json: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub allow_multi_asset: bool,
    pub actor: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum PublishPackageOutcome {
    Published {
        publication_id: Uuid,
        created_version: bool,
        created_asset: bool,
        /// The digest was already stored under another locator, so nothing
        /// references the caller's staged object and it must be deleted.
        discard_staged_blob: bool,
    },
    VersionExists,
    AssetConflict,
    VersionDeleted,
}

pub(crate) struct PublishPackageAsset;

impl Mutation for PublishPackageAsset {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 41;
    type Input = PublishPackageAssetInput;
    type Output = PublishPackageOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let meta = require_active_metadata(context)?;
        if input.package.is_empty()
            || input.version.is_empty()
            || input.filename.is_empty()
            || input.locator_id.is_nil()
            || input.storage_generation != meta.storage_generation
        {
            return Err(Error::Invalid("package publication input is invalid"));
        }

        let now = now_u64(context.now_ms())?;
        let existing_version = load_version(context, &input.package, &input.version)?;
        let (publication_id, created_version) = match existing_version {
            Some(ver) => {
                if ver.deleted_at_ms.is_some() {
                    return Ok(MutationResult::Rejected(
                        PublishPackageOutcome::VersionDeleted,
                    ));
                }
                if !input.allow_multi_asset {
                    return Ok(MutationResult::Rejected(
                        PublishPackageOutcome::VersionExists,
                    ));
                }
                // Merge newly supplied metadata if the existing multi-asset version had empty fields.
                let merged_summary = if ver.summary.is_empty() {
                    input.summary.clone()
                } else {
                    ver.summary
                };
                let merged_desc = if ver.description.is_empty() {
                    input.description.clone()
                } else {
                    ver.description
                };
                let merged_license = ver.license.or_else(|| input.license.clone());
                let merged_author = ver.author.or_else(|| input.author.clone());
                let merged_homepage = ver.homepage.or_else(|| input.homepage.clone());
                let merged_meta = match (&ver.metadata_json, &input.metadata_json) {
                    (Some(_), _) => ver.metadata_json,
                    (None, Some(_)) => input.metadata_json.clone(),
                    (None, None) => None,
                };
                context.query(
                    "UPDATE pkg_versions
                     SET summary = ?, description = ?, license = ?, author = ?, homepage = ?,
                         metadata_json = ?, updated_at_ms = ?
                     WHERE package = ? AND version = ?",
                    &[
                        SqlValue::Text(merged_summary),
                        SqlValue::Text(merged_desc),
                        opt_sql_text(merged_license),
                        opt_sql_text(merged_author),
                        opt_sql_text(merged_homepage),
                        opt_sql_text(merged_meta),
                        SqlValue::Integer(now as i64),
                        SqlValue::Text(input.package.clone()),
                        SqlValue::Text(input.version.clone()),
                    ],
                )?;
                (ver.publication_id, false)
            }
            None => {
                let publication_id = Uuid::now_v7();
                context.query(
                    "INSERT INTO pkg_versions(
                        package, version, display_name, publication_id, summary, description,
                        license, author, homepage, metadata_json, yanked, yank_reason,
                        deleted_at_ms, published_by, created_at_ms, updated_at_ms
                     ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, NULL, NULL, ?, ?, ?)",
                    &[
                        SqlValue::Text(input.package.clone()),
                        SqlValue::Text(input.version.clone()),
                        SqlValue::Text(input.display_name.clone()),
                        SqlValue::Blob(publication_id.as_bytes().to_vec()),
                        SqlValue::Text(input.summary.clone()),
                        SqlValue::Text(input.description.clone()),
                        opt_sql_text(input.license.clone()),
                        opt_sql_text(input.author.clone()),
                        opt_sql_text(input.homepage.clone()),
                        opt_sql_text(input.metadata_json.clone()),
                        SqlValue::Text(input.actor.clone()),
                        SqlValue::Integer(now as i64),
                        SqlValue::Integer(now as i64),
                    ],
                )?;
                (publication_id, true)
            }
        };

        let (blob, _) = upsert_registry_blob(
            context,
            &input.digest,
            input.size,
            input.locator_id,
            input.storage_generation,
            input.storage_kind,
            now,
        )?;

        let existing_asset = context.query(
            "SELECT digest, size FROM pkg_assets WHERE package = ? AND version = ? AND filename = ?",
            &[
                SqlValue::Text(input.package.clone()),
                SqlValue::Text(input.version.clone()),
                SqlValue::Text(input.filename.clone()),
            ],
        )?;
        let created_asset = if let Some(row) = existing_asset.rows.first() {
            let prev_digest = req_text(&row[0])?;
            let prev_size = req_u64(&row[1])?;
            if prev_digest != input.digest || prev_size != input.size {
                return Ok(MutationResult::Rejected(
                    PublishPackageOutcome::AssetConflict,
                ));
            }
            false
        } else {
            context.query(
                "INSERT INTO pkg_assets(
                    package, version, filename, digest, sha1, sha512_sri, md5,
                    media_type, size, asset_metadata_json, created_at_ms
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                &[
                    SqlValue::Text(input.package.clone()),
                    SqlValue::Text(input.version.clone()),
                    SqlValue::Text(input.filename.clone()),
                    SqlValue::Text(input.digest.clone()),
                    opt_sql_text(input.sha1),
                    opt_sql_text(input.sha512_sri),
                    opt_sql_text(input.md5),
                    SqlValue::Text(input.media_type),
                    SqlValue::Integer(input.size as i64),
                    opt_sql_text(input.asset_metadata_json),
                    SqlValue::Integer(now as i64),
                ],
            )?;
            true
        };

        for tag in input.tags {
            if !tag.is_empty() {
                upsert_pkg_tag(
                    context,
                    &input.package,
                    &tag,
                    &input.version,
                    &input.actor,
                    now,
                )?;
            }
        }

        record_event(
            context,
            "package.published",
            &input.actor,
            serde_json::json!({
                "package": input.package,
                "version": input.version,
                "filename": input.filename,
                "digest": input.digest,
                "size": input.size,
                "publication_id": publication_id,
            }),
        )?;
        advance(context)?;
        Ok(MutationResult::Success(PublishPackageOutcome::Published {
            publication_id,
            created_version,
            created_asset,
            discard_staged_blob: blob.locator_id != input.locator_id,
        }))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetPackageTagInput {
    pub package: String,
    pub tag: String,
    pub target_version: String,
    pub expected_revision: Option<u64>,
    pub actor: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum SetPackageTagOutcome {
    Updated {
        tag: String,
        version: String,
        revision: u64,
        previous_version: Option<String>,
    },
    TargetNotFound,
    Conflict {
        current_revision: u64,
        current_version: Option<String>,
    },
}

pub(crate) struct SetPackageTag;

impl Mutation for SetPackageTag {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 42;
    type Input = SetPackageTagInput;
    type Output = SetPackageTagOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let _ = require_active_metadata(context)?;
        let Some(ver) = load_version(context, &input.package, &input.target_version)? else {
            return Ok(MutationResult::Rejected(
                SetPackageTagOutcome::TargetNotFound,
            ));
        };
        if ver.deleted_at_ms.is_some() {
            return Ok(MutationResult::Rejected(
                SetPackageTagOutcome::TargetNotFound,
            ));
        }
        let rows = context.query(
            "SELECT version, revision FROM pkg_tags WHERE package = ? AND tag = ?",
            &[
                SqlValue::Text(input.package.clone()),
                SqlValue::Text(input.tag.clone()),
            ],
        )?;
        let (current_rev, current_version) = match rows.rows.first() {
            Some(row) => (req_u64(&row[1])?, Some(req_text(&row[0])?)),
            None => (0, None),
        };
        if let Some(expected) = input.expected_revision
            && current_rev != expected
        {
            return Ok(MutationResult::Rejected(SetPackageTagOutcome::Conflict {
                current_revision: current_rev,
                current_version,
            }));
        }
        let now = now_u64(context.now_ms())?;
        let new_rev = upsert_pkg_tag(
            context,
            &input.package,
            &input.tag,
            &input.target_version,
            &input.actor,
            now,
        )?;
        record_event(
            context,
            "package.tag_updated",
            &input.actor,
            serde_json::json!({
                "package": input.package,
                "tag": input.tag,
                "previous_version": current_version,
                "version": input.target_version,
                "revision": new_rev,
            }),
        )?;
        advance(context)?;
        Ok(MutationResult::Success(SetPackageTagOutcome::Updated {
            tag: input.tag,
            version: input.target_version,
            revision: new_rev,
            previous_version: current_version,
        }))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeletePackageTagInput {
    pub package: String,
    pub tag: String,
    pub actor: String,
}

pub(crate) struct DeletePackageTag;

impl Mutation for DeletePackageTag {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 43;
    type Input = DeletePackageTagInput;
    type Output = bool;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let _ = require_active_metadata(context)?;
        let rows = context.query(
            "SELECT version FROM pkg_tags WHERE package = ? AND tag = ?",
            &[
                SqlValue::Text(input.package.clone()),
                SqlValue::Text(input.tag.clone()),
            ],
        )?;
        let Some(row) = rows.rows.first() else {
            return Ok(MutationResult::Success(false));
        };
        let prev = req_text(&row[0])?;
        let now = now_u64(context.now_ms())?;
        context.query(
            "DELETE FROM pkg_tags WHERE package = ? AND tag = ?",
            &[
                SqlValue::Text(input.package.clone()),
                SqlValue::Text(input.tag.clone()),
            ],
        )?;
        context.query(
            "INSERT INTO pkg_tag_history(package, tag, previous_version, new_version, actor, created_at_ms)
             VALUES (?, ?, ?, NULL, ?, ?)",
            &[
                SqlValue::Text(input.package.clone()),
                SqlValue::Text(input.tag.clone()),
                SqlValue::Text(prev.clone()),
                SqlValue::Text(input.actor.clone()),
                SqlValue::Integer(now as i64),
            ],
        )?;
        record_event(
            context,
            "package.tag_deleted",
            &input.actor,
            serde_json::json!({
                "package": input.package,
                "tag": input.tag,
                "previous_version": prev,
            }),
        )?;
        advance(context)?;
        Ok(MutationResult::Success(true))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetPackageYankInput {
    pub package: String,
    pub version: String,
    pub yanked: bool,
    pub reason: Option<String>,
    pub actor: String,
}

pub(crate) struct SetPackageYank;

impl Mutation for SetPackageYank {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 44;
    type Input = SetPackageYankInput;
    type Output = Option<PackageVersionRecord>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let _ = require_active_metadata(context)?;
        let Some(existing) = load_version(context, &input.package, &input.version)? else {
            return Ok(MutationResult::Success(None));
        };
        if existing.deleted_at_ms.is_some() {
            return Ok(MutationResult::Success(None));
        }
        let now = now_u64(context.now_ms())?;
        let reason = if input.yanked {
            input.reason.filter(|r| !r.trim().is_empty())
        } else {
            None
        };
        context.query(
            "UPDATE pkg_versions
             SET yanked = ?, yank_reason = ?, updated_at_ms = ?
             WHERE package = ? AND version = ?",
            &[
                SqlValue::Integer(if input.yanked { 1 } else { 0 }),
                opt_sql_text(reason.clone()),
                SqlValue::Integer(now as i64),
                SqlValue::Text(input.package.clone()),
                SqlValue::Text(input.version.clone()),
            ],
        )?;
        record_event(
            context,
            if input.yanked {
                "package.yanked"
            } else {
                "package.unyanked"
            },
            &input.actor,
            serde_json::json!({
                "package": input.package,
                "version": input.version,
                "reason": reason,
            }),
        )?;
        advance(context)?;
        let updated = load_version(context, &input.package, &input.version)?;
        Ok(MutationResult::Success(updated))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageVersionActionInput {
    pub package: String,
    pub version: String,
    pub actor: String,
}

pub(crate) struct SoftDeletePackageVersion;

impl Mutation for SoftDeletePackageVersion {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 45;
    type Input = PackageVersionActionInput;
    type Output = bool;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let _ = require_active_metadata(context)?;
        let Some(existing) = load_version(context, &input.package, &input.version)? else {
            return Ok(MutationResult::Success(false));
        };
        if existing.deleted_at_ms.is_some() {
            return Ok(MutationResult::Success(false));
        }
        let now = now_u64(context.now_ms())?;
        tombstone_version(context, &input.package, &input.version, &input.actor, now)?;
        advance(context)?;
        Ok(MutationResult::Success(true))
    }
}

/// Hides a live version and releases its tags, recording both, so it stays
/// restorable for the restore window. Callers advance the revision.
pub(super) fn tombstone_version(
    context: &Transaction<'_>,
    package: &str,
    version: &str,
    actor: &str,
    now: u64,
) -> Result<()> {
    let coordinate = [
        SqlValue::Text(package.to_owned()),
        SqlValue::Text(version.to_owned()),
    ];
    let tag_rows = context.query(
        "SELECT tag FROM pkg_tags WHERE package = ? AND version = ?",
        &coordinate,
    )?;
    for row in tag_rows.rows {
        let tag = req_text(&row[0])?;
        context.query(
            "INSERT INTO pkg_tag_history(package, tag, previous_version, new_version, actor, created_at_ms)
             VALUES (?, ?, ?, NULL, ?, ?)",
            &[
                SqlValue::Text(package.to_owned()),
                SqlValue::Text(tag),
                SqlValue::Text(version.to_owned()),
                SqlValue::Text(actor.to_owned()),
                SqlValue::Integer(now as i64),
            ],
        )?;
    }
    context.query(
        "DELETE FROM pkg_tags WHERE package = ? AND version = ?",
        &coordinate,
    )?;
    context.query(
        "UPDATE pkg_versions SET deleted_at_ms = ?, updated_at_ms = ? WHERE package = ? AND version = ?",
        &[
            SqlValue::Integer(now as i64),
            SqlValue::Integer(now as i64),
            SqlValue::Text(package.to_owned()),
            SqlValue::Text(version.to_owned()),
        ],
    )?;
    record_event(
        context,
        "package.version_deleted",
        actor,
        serde_json::json!({
            "package": package,
            "version": version,
        }),
    )
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum RestorePackageVersionOutcome {
    Restored(PackageVersionRecord),
    AlreadyActive(PackageVersionRecord),
    NotFound,
    WindowExpired,
    IncompleteAssets,
}

pub(crate) struct RestorePackageVersion;

impl Mutation for RestorePackageVersion {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 46;
    type Input = PackageVersionActionInput;
    type Output = RestorePackageVersionOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let _ = require_active_metadata(context)?;
        let Some(existing) = load_version(context, &input.package, &input.version)? else {
            return Ok(MutationResult::Rejected(
                RestorePackageVersionOutcome::NotFound,
            ));
        };
        let Some(deleted_at) = existing.deleted_at_ms else {
            return Ok(MutationResult::Success(
                RestorePackageVersionOutcome::AlreadyActive(existing),
            ));
        };
        let now = now_u64(context.now_ms())?;
        if now.saturating_sub(deleted_at) > RESTORE_WINDOW_MS {
            return Ok(MutationResult::Rejected(
                RestorePackageVersionOutcome::WindowExpired,
            ));
        }
        let assets = load_version_assets(context, &input.package, &input.version)?;
        for asset in assets {
            if load_blob(context, &asset.digest)?.is_none() {
                return Ok(MutationResult::Rejected(
                    RestorePackageVersionOutcome::IncompleteAssets,
                ));
            }
        }
        context.query(
            "UPDATE pkg_versions SET deleted_at_ms = NULL, updated_at_ms = ? WHERE package = ? AND version = ?",
            &[
                SqlValue::Integer(now as i64),
                SqlValue::Text(input.package.clone()),
                SqlValue::Text(input.version.clone()),
            ],
        )?;
        record_event(
            context,
            "package.version_restored",
            &input.actor,
            serde_json::json!({
                "package": input.package,
                "version": input.version,
            }),
        )?;
        advance(context)?;
        let restored = load_version(context, &input.package, &input.version)?
            .ok_or(Error::Invalid("restored package version missing"))?;
        Ok(MutationResult::Success(
            RestorePackageVersionOutcome::Restored(restored),
        ))
    }
}

/// Lists packages whose name contains the input text; empty text lists all.
pub(crate) struct ListPackageSummaries;

impl Read for ListPackageSummaries {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 47;
    type Input = String;
    type Output = Vec<PackageSummary>;

    fn execute(context: &mut Transaction<'_>, name_contains: String) -> Result<Self::Output> {
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(Vec::new());
        };
        if metadata.retired {
            return Ok(Vec::new());
        }
        let pkg_rows = context.query(
            "SELECT DISTINCT package
             FROM pkg_versions
             WHERE deleted_at_ms IS NULL AND instr(package, ?) > 0
             ORDER BY package ASC
             LIMIT 500",
            &[SqlValue::Text(name_contains)],
        )?;
        let mut summaries = Vec::with_capacity(pkg_rows.rows.len());
        for row in pkg_rows.rows {
            let package = req_text(&row[0])?;
            let count_rows = context.query(
                "SELECT COUNT(*), COALESCE(MAX(updated_at_ms), 0)
                 FROM pkg_versions
                 WHERE package = ? AND deleted_at_ms IS NULL",
                &[SqlValue::Text(package.clone())],
            )?;
            let (version_count, max_ver_ms) = match count_rows.rows.first() {
                Some(r) => (req_u64(&r[0])?, req_u64(&r[1])?),
                None => (0, 0),
            };
            let latest_rows = context.query(
                "SELECT package, version, display_name, publication_id, summary, description,
                        license, author, homepage, metadata_json, yanked, yank_reason,
                        deleted_at_ms, published_by, created_at_ms, updated_at_ms
                 FROM pkg_versions
                 WHERE package = ? AND deleted_at_ms IS NULL
                 ORDER BY
                   EXISTS (
                     SELECT 1 FROM pkg_tags t
                     WHERE t.package = pkg_versions.package
                       AND t.version = pkg_versions.version
                       AND t.tag = 'latest'
                   ) DESC,
                   yanked ASC,
                   created_at_ms DESC,
                   version DESC
                 LIMIT 1",
                &[SqlValue::Text(package.clone())],
            )?;
            let latest = latest_rows
                .rows
                .first()
                .map(|r| decode_version(r))
                .transpose()?;
            let asset_rows = context.query(
                "SELECT COUNT(*), COALESCE(SUM(a.size), 0)
                 FROM pkg_assets a
                 JOIN pkg_versions v ON v.package = a.package AND v.version = a.version
                 WHERE a.package = ? AND v.deleted_at_ms IS NULL",
                &[SqlValue::Text(package.clone())],
            )?;
            let (asset_count, total_size_bytes) = match asset_rows.rows.first() {
                Some(r) => (req_u64(&r[0])?, req_u64(&r[1])?),
                None => (0, 0),
            };
            let tags = load_pkg_tags(context, &package)?;
            let updated_at_ms = tags
                .iter()
                .map(|t| t.updated_at_ms)
                .max()
                .unwrap_or(0)
                .max(max_ver_ms);
            summaries.push(PackageSummary {
                display_name: latest
                    .as_ref()
                    .map_or_else(|| package.clone(), |v| v.display_name.clone()),
                latest_version: latest.as_ref().map(|v| v.version.clone()),
                summary: latest
                    .as_ref()
                    .map_or_else(String::new, |v| v.summary.clone()),
                license: latest.and_then(|v| v.license),
                package,
                version_count,
                asset_count,
                total_size_bytes,
                tags,
                updated_at_ms,
            });
        }
        Ok(summaries)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetPackageDetailInput {
    pub package: String,
    #[serde(default)]
    pub include_deleted: bool,
}

pub(crate) struct GetPackageDetail;

impl Read for GetPackageDetail {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 48;
    type Input = GetPackageDetailInput;
    type Output = Option<PackageDetail>;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(None);
        };
        if metadata.retired {
            return Ok(None);
        }
        let ver_rows = if input.include_deleted {
            context.query(
                "SELECT package, version, display_name, publication_id, summary, description,
                        license, author, homepage, metadata_json, yanked, yank_reason,
                        deleted_at_ms, published_by, created_at_ms, updated_at_ms
                 FROM pkg_versions
                 WHERE package = ?
                 ORDER BY created_at_ms DESC, version DESC
                 LIMIT 500",
                &[SqlValue::Text(input.package.clone())],
            )?
        } else {
            context.query(
                "SELECT package, version, display_name, publication_id, summary, description,
                        license, author, homepage, metadata_json, yanked, yank_reason,
                        deleted_at_ms, published_by, created_at_ms, updated_at_ms
                 FROM pkg_versions
                 WHERE package = ? AND deleted_at_ms IS NULL
                 ORDER BY created_at_ms DESC, version DESC
                 LIMIT 500",
                &[SqlValue::Text(input.package.clone())],
            )?
        };
        if ver_rows.rows.is_empty() {
            return Ok(None);
        }
        let tags = load_pkg_tags(context, &input.package)?;
        let mut tags_by_ver: HashMap<String, Vec<PackageTagView>> = HashMap::new();
        for tag in &tags {
            tags_by_ver
                .entry(tag.version.clone())
                .or_default()
                .push(tag.clone());
        }

        let mut versions = Vec::with_capacity(ver_rows.rows.len());
        let mut blob_digests = HashSet::new();
        let mut display_name = input.package.clone();
        for (idx, row) in ver_rows.rows.iter().enumerate() {
            let record = decode_version(row)?;
            if idx == 0 {
                display_name = record.display_name.clone();
            }
            let assets = load_version_assets(context, &input.package, &record.version)?;
            for asset in &assets {
                blob_digests.insert(asset.digest.clone());
            }
            let ver_tags = tags_by_ver.remove(&record.version).unwrap_or_default();
            versions.push(PackageVersionDetail {
                record,
                assets,
                tags: ver_tags,
            });
        }

        let history_rows = context.query(
            "SELECT id, tag, previous_version, new_version, actor, created_at_ms
             FROM pkg_tag_history
             WHERE package = ?
             ORDER BY id DESC
             LIMIT 50",
            &[SqlValue::Text(input.package.clone())],
        )?;
        let tag_history: Vec<PackageTagHistoryEntry> = history_rows
            .rows
            .iter()
            .map(|r| {
                Ok(PackageTagHistoryEntry {
                    id: req_u64(&r[0])?,
                    tag: req_text(&r[1])?,
                    previous_version: opt_text(&r[2])?,
                    new_version: opt_text(&r[3])?,
                    actor: req_text(&r[4])?,
                    created_at_ms: req_u64(&r[5])?,
                })
            })
            .collect::<Result<_>>()?;

        let mut sorted_digests: Vec<String> = blob_digests.into_iter().collect();
        sorted_digests.sort();
        let mut blobs = Vec::with_capacity(sorted_digests.len());
        for digest in sorted_digests {
            if let Some(blob) = load_blob(context, &digest)? {
                blobs.push(blob);
            }
        }

        Ok(Some(PackageDetail {
            package: input.package,
            display_name,
            versions,
            tags,
            tag_history,
            blobs,
        }))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResolvePackageAssetInput {
    pub package: String,
    pub version: Option<String>,
    pub filename: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResolvedPackageAsset {
    pub version: PackageVersionRecord,
    pub asset: PackageAssetRecord,
    pub blob: BlobRecord,
}

pub(crate) struct ResolvePackageAsset;

impl Read for ResolvePackageAsset {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 49;
    type Input = ResolvePackageAssetInput;
    type Output = Option<ResolvedPackageAsset>;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(None);
        };
        if metadata.retired {
            return Ok(None);
        }
        let asset_rows = match &input.version {
            Some(version) => context.query(
                "SELECT a.package, a.version, a.filename, a.digest, a.sha1, a.sha512_sri, a.md5,
                        a.media_type, a.size, a.asset_metadata_json, a.created_at_ms
                 FROM pkg_assets a
                 JOIN pkg_versions v ON v.package = a.package AND v.version = a.version
                 WHERE a.package = ? AND a.version = ? AND a.filename = ? AND v.deleted_at_ms IS NULL
                 LIMIT 1",
                &[
                    SqlValue::Text(input.package.clone()),
                    SqlValue::Text(version.clone()),
                    SqlValue::Text(input.filename.clone()),
                ],
            )?,
            None => context.query(
                "SELECT a.package, a.version, a.filename, a.digest, a.sha1, a.sha512_sri, a.md5,
                        a.media_type, a.size, a.asset_metadata_json, a.created_at_ms
                 FROM pkg_assets a
                 JOIN pkg_versions v ON v.package = a.package AND v.version = a.version
                 WHERE a.package = ? AND a.filename = ? AND v.deleted_at_ms IS NULL
                 ORDER BY v.created_at_ms DESC
                 LIMIT 1",
                &[
                    SqlValue::Text(input.package.clone()),
                    SqlValue::Text(input.filename.clone()),
                ],
            )?,
        };
        let Some(row) = asset_rows.rows.first() else {
            return Ok(None);
        };
        let asset = decode_asset(row)?;
        let Some(version) = load_version(context, &asset.package, &asset.version)? else {
            return Ok(None);
        };
        let Some(blob) = load_blob(context, &asset.digest)? else {
            return Ok(None);
        };
        Ok(Some(ResolvedPackageAsset {
            version,
            asset,
            blob,
        }))
    }
}

/// A page of a package's versions stops once its rows encode to this many
/// bytes, so a page fits a Cell reply whatever its metadata holds.
const VERSION_PAGE_BYTES: usize = 1024 * 1024;
/// Every row counts at least this much toward a page, which bounds the rows
/// one page reads.
const VERSION_ROW_BYTES: usize = 1024;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListPackageVersionsInput {
    pub package: String,
    /// The last version of the previous page.
    pub after: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageVersionPage {
    pub versions: Vec<PackageVersionRecord>,
    pub more: bool,
}

/// Pages through every non-deleted version of one package in version-key
/// order, for protocols whose indexes name all of a package's versions.
pub(crate) struct ListPackageVersions;

impl Read for ListPackageVersions {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 55;
    type Input = ListPackageVersionsInput;
    type Output = PackageVersionPage;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let mut page = PackageVersionPage::default();
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(page);
        };
        if metadata.retired {
            return Ok(page);
        }
        // The running total keeps the SQL result within its limit; the
        // encoded size below decides the page, since escaping can grow a row.
        let rows = context.query(
            "SELECT package, version, display_name, publication_id, summary, description,
                    license, author, homepage, metadata_json, yanked, yank_reason,
                    deleted_at_ms, published_by, created_at_ms, updated_at_ms
             FROM (
                 SELECT *,
                        SUM(LENGTH(CAST(display_name || summary || description
                                        || COALESCE(license, '') || COALESCE(author, '')
                                        || COALESCE(homepage, '')
                                        || COALESCE(metadata_json, '')
                                        || COALESCE(yank_reason, '') || published_by
                                        AS BLOB)) + ?)
                            OVER (ORDER BY version) AS running,
                        ROW_NUMBER() OVER (ORDER BY version) AS position
                 FROM (
                     SELECT * FROM pkg_versions
                     WHERE package = ? AND deleted_at_ms IS NULL AND version > ?
                     ORDER BY version
                     LIMIT ?
                 )
             )
             WHERE position = 1 OR running <= ?
             ORDER BY version",
            &[
                SqlValue::Integer(VERSION_ROW_BYTES as i64),
                SqlValue::Text(input.package.clone()),
                SqlValue::Text(input.after.unwrap_or_default()),
                SqlValue::Integer((VERSION_PAGE_BYTES / VERSION_ROW_BYTES + 1) as i64),
                SqlValue::Integer(VERSION_PAGE_BYTES as i64),
            ],
        )?;
        let mut bytes = 0usize;
        for row in &rows.rows {
            let record = decode_version(row)?;
            bytes = bytes.saturating_add(serde_json::to_vec(&record)?.len());
            if bytes > VERSION_PAGE_BYTES && !page.versions.is_empty() {
                break;
            }
            page.versions.push(record);
        }
        let Some(last) = page.versions.last() else {
            return Ok(page);
        };
        page.more = !context
            .query(
                "SELECT 1 FROM pkg_versions
                 WHERE package = ? AND deleted_at_ms IS NULL AND version > ?
                 LIMIT 1",
                &[
                    SqlValue::Text(input.package),
                    SqlValue::Text(last.version.clone()),
                ],
            )?
            .rows
            .is_empty();
        Ok(page)
    }
}

pub(crate) struct ListActivePackageVersions;

impl Read for ListActivePackageVersions {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 50;
    type Input = String;
    type Output = Option<PackageDetail>;

    fn execute(context: &mut Transaction<'_>, package: String) -> Result<Self::Output> {
        GetPackageDetail::execute(
            context,
            GetPackageDetailInput {
                package,
                include_deleted: false,
            },
        )
    }
}

/// The most versions one index lists. Past it an index refuses rather than
/// omit versions, which also bounds the pages one request reads.
pub(crate) const MAX_INDEXED_VERSIONS: usize = 20_000;

/// One non-deleted version in an index, with its first asset's digest.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct IndexedVersion {
    pub package: String,
    pub version: String,
    pub yanked: bool,
    pub metadata_json: Option<String>,
    pub digest: Option<String>,
}

/// The last version of a page, where the next page starts. The default
/// precedes every version.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct IndexedPosition {
    pub package: String,
    pub created_at_ms: u64,
    pub version: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListRegistryVersionsInput {
    /// One package's versions, or every package's.
    pub package: Option<String>,
    pub after: Option<IndexedPosition>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct IndexedVersionPage {
    pub versions: Vec<IndexedVersion>,
    /// Set while versions remain.
    pub next: Option<IndexedPosition>,
}

/// Pages through non-deleted versions, each package's in publication order,
/// for protocols whose indexes name every version of one package or of the
/// whole registry. Both scopes page the same rows the same way, so an index
/// built from one matches the other. Pages keep [`ListPackageVersions`]'s
/// byte budget.
pub(crate) struct ListRegistryVersions;

impl Read for ListRegistryVersions {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 51;
    type Input = ListRegistryVersionsInput;
    type Output = IndexedVersionPage;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let mut page = IndexedVersionPage::default();
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(page);
        };
        if metadata.retired {
            return Ok(page);
        }
        let scope = match input.package {
            Some(_) => "AND v.package = ?",
            None => "",
        };
        let after = |position: &IndexedPosition| {
            let mut parameters = vec![
                SqlValue::Text(position.package.clone()),
                SqlValue::Integer(position.created_at_ms as i64),
                SqlValue::Text(position.version.clone()),
            ];
            parameters.extend(input.package.clone().map(SqlValue::Text));
            parameters
        };
        let start = input.after.unwrap_or_default();
        let mut parameters = vec![SqlValue::Integer(VERSION_ROW_BYTES as i64)];
        parameters.extend(after(&start));
        parameters.extend([
            SqlValue::Integer((VERSION_PAGE_BYTES / VERSION_ROW_BYTES + 1) as i64),
            SqlValue::Integer(VERSION_PAGE_BYTES as i64),
        ]);
        // As in ListPackageVersions, the running total keeps the SQL result
        // within its limit and the encoded size below decides the page.
        let rows = context.query(
            &format!(
                "SELECT package, version, yanked, metadata_json, digest, created_at_ms
                 FROM (
                     SELECT *,
                            SUM(LENGTH(CAST(package || version || COALESCE(metadata_json, '')
                                            || COALESCE(digest, '') AS BLOB)) + ?)
                                OVER (ORDER BY package, created_at_ms, version) AS running,
                            ROW_NUMBER() OVER (ORDER BY package, created_at_ms, version)
                                AS position
                     FROM (
                         SELECT v.package, v.version, v.yanked, v.metadata_json,
                                v.created_at_ms,
                                (SELECT a.digest FROM pkg_assets a
                                 WHERE a.package = v.package AND a.version = v.version
                                 ORDER BY a.filename ASC
                                 LIMIT 1) AS digest
                         FROM pkg_versions v
                         WHERE v.deleted_at_ms IS NULL
                           AND (v.package, v.created_at_ms, v.version) > (?, ?, ?) {scope}
                         ORDER BY v.package, v.created_at_ms, v.version
                         LIMIT ?
                     )
                 )
                 WHERE position = 1 OR running <= ?
                 ORDER BY package, created_at_ms, version"
            ),
            &parameters,
        )?;
        let mut bytes = 0usize;
        let mut last = None;
        for row in &rows.rows {
            let version = IndexedVersion {
                package: req_text(&row[0])?,
                version: req_text(&row[1])?,
                yanked: req_u64(&row[2])? != 0,
                metadata_json: opt_text(&row[3])?,
                digest: opt_text(&row[4])?,
            };
            bytes = bytes.saturating_add(serde_json::to_vec(&version)?.len());
            if bytes > VERSION_PAGE_BYTES && !page.versions.is_empty() {
                break;
            }
            last = Some(IndexedPosition {
                package: version.package.clone(),
                created_at_ms: req_u64(&row[5])?,
                version: version.version.clone(),
            });
            page.versions.push(version);
        }
        let Some(last) = last else {
            return Ok(page);
        };
        let remaining = context.query(
            &format!(
                "SELECT 1 FROM pkg_versions v
                 WHERE v.deleted_at_ms IS NULL
                   AND (v.package, v.created_at_ms, v.version) > (?, ?, ?) {scope}
                 LIMIT 1"
            ),
            &after(&last),
        )?;
        page.next = (!remaining.rows.is_empty()).then_some(last);
        Ok(page)
    }
}

fn upsert_pkg_tag(
    context: &Transaction<'_>,
    package: &str,
    tag: &str,
    version: &str,
    actor: &str,
    now_ms: u64,
) -> Result<u64> {
    let existing = context.query(
        "SELECT version, revision FROM pkg_tags WHERE package = ? AND tag = ?",
        &[
            SqlValue::Text(package.to_owned()),
            SqlValue::Text(tag.to_owned()),
        ],
    )?;
    let (prev_version, new_rev) = match existing.rows.first() {
        Some(row) => (Some(req_text(&row[0])?), req_u64(&row[1])? + 1),
        None => (None, 1),
    };
    context.query(
        "INSERT INTO pkg_tags(package, tag, version, revision, updated_by, updated_at_ms)
         VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT(package, tag) DO UPDATE SET
             version = excluded.version,
             revision = excluded.revision,
             updated_by = excluded.updated_by,
             updated_at_ms = excluded.updated_at_ms",
        &[
            SqlValue::Text(package.to_owned()),
            SqlValue::Text(tag.to_owned()),
            SqlValue::Text(version.to_owned()),
            SqlValue::Integer(new_rev as i64),
            SqlValue::Text(actor.to_owned()),
            SqlValue::Integer(now_ms as i64),
        ],
    )?;
    context.query(
        "INSERT INTO pkg_tag_history(package, tag, previous_version, new_version, actor, created_at_ms)
         VALUES (?, ?, ?, ?, ?, ?)",
        &[
            SqlValue::Text(package.to_owned()),
            SqlValue::Text(tag.to_owned()),
            opt_sql_text(prev_version),
            SqlValue::Text(version.to_owned()),
            SqlValue::Text(actor.to_owned()),
            SqlValue::Integer(now_ms as i64),
        ],
    )?;
    Ok(new_rev)
}

fn load_version(
    context: &Transaction<'_>,
    package: &str,
    version: &str,
) -> Result<Option<PackageVersionRecord>> {
    let rows = context.query(
        "SELECT package, version, display_name, publication_id, summary, description,
                license, author, homepage, metadata_json, yanked, yank_reason,
                deleted_at_ms, published_by, created_at_ms, updated_at_ms
         FROM pkg_versions
         WHERE package = ? AND version = ?",
        &[
            SqlValue::Text(package.to_owned()),
            SqlValue::Text(version.to_owned()),
        ],
    )?;
    rows.rows.first().map(|r| decode_version(r)).transpose()
}

fn load_version_assets(
    context: &Transaction<'_>,
    package: &str,
    version: &str,
) -> Result<Vec<PackageAssetRecord>> {
    let rows = context.query(
        "SELECT package, version, filename, digest, sha1, sha512_sri, md5,
                media_type, size, asset_metadata_json, created_at_ms
         FROM pkg_assets
         WHERE package = ? AND version = ?
         ORDER BY filename ASC",
        &[
            SqlValue::Text(package.to_owned()),
            SqlValue::Text(version.to_owned()),
        ],
    )?;
    rows.rows.iter().map(|r| decode_asset(r)).collect()
}

fn load_pkg_tags(context: &Transaction<'_>, package: &str) -> Result<Vec<PackageTagView>> {
    let rows = context.query(
        "SELECT t.tag, t.version, t.revision, t.updated_by, t.updated_at_ms
         FROM pkg_tags t
         JOIN pkg_versions v ON v.package = t.package AND v.version = t.version
         WHERE t.package = ? AND v.deleted_at_ms IS NULL
         ORDER BY t.tag ASC",
        &[SqlValue::Text(package.to_owned())],
    )?;
    rows.rows
        .iter()
        .map(|r| {
            Ok(PackageTagView {
                tag: req_text(&r[0])?,
                version: req_text(&r[1])?,
                revision: req_u64(&r[2])?,
                updated_by: req_text(&r[3])?,
                updated_at_ms: req_u64(&r[4])?,
            })
        })
        .collect()
}

fn decode_version(row: &[SqlValue]) -> Result<PackageVersionRecord> {
    let [
        package,
        version,
        display_name,
        publication_id,
        summary,
        description,
        license,
        author,
        homepage,
        metadata_json,
        yanked,
        yank_reason,
        deleted_at_ms,
        published_by,
        created_at_ms,
        updated_at_ms,
    ] = row
    else {
        return Err(Error::Invalid("package version row is invalid"));
    };
    Ok(PackageVersionRecord {
        package: req_text(package)?,
        version: req_text(version)?,
        display_name: req_text(display_name)?,
        publication_id: req_uuid(publication_id)?,
        summary: req_text(summary)?,
        description: req_text(description)?,
        license: opt_text(license)?,
        author: opt_text(author)?,
        homepage: opt_text(homepage)?,
        metadata_json: opt_text(metadata_json)?,
        yanked: req_u64(yanked)? != 0,
        yank_reason: opt_text(yank_reason)?,
        deleted_at_ms: opt_u64(deleted_at_ms)?,
        published_by: req_text(published_by)?,
        created_at_ms: req_u64(created_at_ms)?,
        updated_at_ms: req_u64(updated_at_ms)?,
    })
}

fn decode_asset(row: &[SqlValue]) -> Result<PackageAssetRecord> {
    let [
        package,
        version,
        filename,
        digest,
        sha1,
        sha512_sri,
        md5,
        media_type,
        size,
        asset_metadata_json,
        created_at_ms,
    ] = row
    else {
        return Err(Error::Invalid("package asset row is invalid"));
    };
    Ok(PackageAssetRecord {
        package: req_text(package)?,
        version: req_text(version)?,
        filename: req_text(filename)?,
        digest: req_text(digest)?,
        sha1: opt_text(sha1)?,
        sha512_sri: opt_text(sha512_sri)?,
        md5: opt_text(md5)?,
        media_type: req_text(media_type)?,
        size: req_u64(size)?,
        asset_metadata_json: opt_text(asset_metadata_json)?,
        created_at_ms: req_u64(created_at_ms)?,
    })
}

fn opt_sql_text(value: Option<String>) -> SqlValue {
    match value {
        Some(value) => SqlValue::Text(value),
        None => SqlValue::Null,
    }
}
