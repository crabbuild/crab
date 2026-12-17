use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    CLASS, RESTORE_WINDOW_MS, advance,
    blobs::{BlobRecord, BlobStorageKind, load_blob, upsert_registry_blob},
    now_u64, opt_text, opt_u64, record_event, req_text, req_u64, req_uuid, require_active_metadata,
};
use crate::{
    cells::{
        Error, Result,
        application::{Mutation, MutationResult, Read, SqlValue, Transaction},
    },
    packages::ECOSYSTEM_RUBYGEMS,
};

/// Registries created before indexes paged through versions in publication
/// order, downloads looked files up by name alone, and joins read a version's
/// state without its row, lack these indexes. Each key comparison in WITHOUT
/// ROWID `pkg_versions` reads a row that spills past its page in full.
pub(super) const INDEXES_SQL: &str = "
CREATE INDEX IF NOT EXISTS pkg_assets_by_filename
ON pkg_assets(filename);

CREATE INDEX IF NOT EXISTS pkg_versions_by_publication
ON pkg_versions(package, created_at_ms, version);

CREATE INDEX IF NOT EXISTS pkg_versions_state
ON pkg_versions(package, version, deleted_at_ms, updated_at_ms);
";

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

/// One package as lists show it: its newest version, preferring the one
/// tagged `latest`, with totals over its live versions.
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
    /// The package's first tags by name; the package page lists them all.
    pub tags: Vec<PackageTagView>,
    pub updated_at_ms: u64,
}

/// One version of a package, with counts over every version, deleted ones
/// included. Files and the version list page separately, so the reply holds
/// one version's record whatever the package's size.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageDetail {
    pub version: PackageVersionRecord,
    pub asset_count: u64,
    pub total_size_bytes: u64,
    pub version_count: u64,
    pub yanked_count: u64,
    pub deleted_count: u64,
    pub tag_history: Vec<PackageTagHistoryEntry>,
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
    /// RubyGems clients download `gems/{name}-{version}.gem`, which names a
    /// gem only while no other gem publishes that file name.
    FilenameTaken {
        package: String,
    },
    /// The version's record would encode past [`MAX_VERSION_BYTES`], or the
    /// file's past [`MAX_FILE_BYTES`].
    TooLarge,
}

/// The most a version's record encodes to, so any one version fits an index
/// page, and a download's reply alongside one of its files.
pub(crate) const MAX_VERSION_BYTES: usize = VERSION_PAGE_BYTES;
/// The most one file's record encodes to.
pub(crate) const MAX_FILE_BYTES: usize = 256 * 1024;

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
        if meta.ecosystem == ECOSYSTEM_RUBYGEMS {
            // Deleted versions keep their file names, so a restore cannot
            // collide either.
            let owner = context.query(
                "SELECT package FROM pkg_assets WHERE filename = ? AND package <> ? LIMIT 1",
                &[
                    SqlValue::Text(input.filename.clone()),
                    SqlValue::Text(input.package.clone()),
                ],
            )?;
            if let Some(row) = owner.rows.first() {
                return Ok(MutationResult::Rejected(
                    PublishPackageOutcome::FilenameTaken {
                        package: req_text(&row[0])?,
                    },
                ));
            }
        }

        let now = now_u64(context.now_ms())?;
        let asset = PackageAssetRecord {
            package: input.package.clone(),
            version: input.version.clone(),
            filename: input.filename.clone(),
            digest: input.digest.clone(),
            sha1: input.sha1,
            sha512_sri: input.sha512_sri,
            md5: input.md5,
            media_type: input.media_type,
            size: input.size,
            asset_metadata_json: input.asset_metadata_json,
            created_at_ms: now,
        };
        if serde_json::to_vec(&asset)?.len() > MAX_FILE_BYTES {
            return Ok(MutationResult::Rejected(PublishPackageOutcome::TooLarge));
        }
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
        // Rejection rolls the version's insert or merge back.
        let stored = load_version(context, &input.package, &input.version)?
            .ok_or(Error::Invalid("published package version is missing"))?;
        if serde_json::to_vec(&stored)?.len() > MAX_VERSION_BYTES {
            return Ok(MutationResult::Rejected(PublishPackageOutcome::TooLarge));
        }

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
                    SqlValue::Text(asset.package),
                    SqlValue::Text(asset.version),
                    SqlValue::Text(asset.filename),
                    SqlValue::Text(asset.digest),
                    opt_sql_text(asset.sha1),
                    opt_sql_text(asset.sha512_sri),
                    opt_sql_text(asset.md5),
                    SqlValue::Text(asset.media_type),
                    SqlValue::Integer(asset.size as i64),
                    opt_sql_text(asset.asset_metadata_json),
                    SqlValue::Integer(asset.created_at_ms as i64),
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

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum SetPackageYankOutcome {
    Updated(Box<PackageVersionRecord>),
    NotFound,
    /// The reason would grow the version past what one index page holds.
    TooLarge,
}

pub(crate) struct SetPackageYank;

impl Mutation for SetPackageYank {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 44;
    type Input = SetPackageYankInput;
    type Output = SetPackageYankOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let _ = require_active_metadata(context)?;
        let Some(existing) = load_version(context, &input.package, &input.version)? else {
            return Ok(MutationResult::Success(SetPackageYankOutcome::NotFound));
        };
        if existing.deleted_at_ms.is_some() {
            return Ok(MutationResult::Success(SetPackageYankOutcome::NotFound));
        }
        let now = now_u64(context.now_ms())?;
        let reason = if input.yanked {
            input.reason.filter(|r| !r.trim().is_empty())
        } else {
            None
        };
        let updated = PackageVersionRecord {
            yanked: input.yanked,
            yank_reason: reason.clone(),
            updated_at_ms: now,
            ..existing
        };
        if serde_json::to_vec(&updated)?.len() > MAX_VERSION_BYTES {
            return Ok(MutationResult::Rejected(SetPackageYankOutcome::TooLarge));
        }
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
        Ok(MutationResult::Success(SetPackageYankOutcome::Updated(
            Box::new(updated),
        )))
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

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListPackageSummariesInput {
    /// Only packages whose name or display name contains this text, ignoring
    /// ASCII case.
    pub name_contains: String,
    /// How many matching packages, in name order, come before the page.
    pub skip: u64,
    /// The most packages the page lists, at most [`PAGE_ROWS`].
    pub limit: usize,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageSummaryPage {
    pub packages: Vec<PackageSummary>,
    /// Every matching package, on this page or not.
    pub total: u64,
    /// Whether matches follow this page.
    pub more: bool,
}

/// Lists a page of packages with a live version, in name order. Search
/// protocols page by offset, so the page starts after `skip` matches.
pub(crate) struct ListPackageSummaries;

impl Read for ListPackageSummaries {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 47;
    type Input = ListPackageSummariesInput;
    type Output = PackageSummaryPage;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let mut page = PackageSummaryPage::default();
        match super::load_metadata(context)? {
            Some(metadata) if !metadata.retired => {}
            _ => return Ok(page),
        }
        let needle = SqlValue::Text(input.name_contains.to_ascii_lowercase());
        let matching = "FROM pkg_versions
                        WHERE deleted_at_ms IS NULL
                          AND (instr(lower(package), ?) > 0 OR instr(lower(display_name), ?) > 0)";
        let total = context.query(
            &format!("SELECT COUNT(DISTINCT package) {matching}"),
            &[needle.clone(), needle.clone()],
        )?;
        page.total = match total.rows.first() {
            Some(row) => req_u64(&row[0])?,
            None => 0,
        };
        let names = context.query(
            &format!("SELECT DISTINCT package {matching} ORDER BY package LIMIT ? OFFSET ?"),
            &[
                needle.clone(),
                needle,
                SqlValue::Integer(input.limit.clamp(1, PAGE_ROWS) as i64),
                SqlValue::Integer(i64::try_from(input.skip).unwrap_or(i64::MAX)),
            ],
        )?;
        let context: &Transaction<'_> = context;
        page.packages = fill_page(
            names
                .rows
                .iter()
                .map(|row| package_summary(context, &req_text(&row[0])?)),
        )?;
        page.more = input.skip.saturating_add(page.packages.len() as u64) < page.total;
        Ok(page)
    }
}

/// Totals over a registry's live packages, and the packages updated last.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageUsage {
    pub package_count: u64,
    pub version_count: u64,
    pub asset_count: u64,
    pub total_size_bytes: u64,
    /// Up to four packages, most recently updated first.
    pub recent: Vec<PackageSummary>,
}

/// Counts a registry's live packages in SQL, so its totals cover every
/// package for one bounded reply.
pub(crate) struct GetPackageUsage;

impl Read for GetPackageUsage {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 60;
    type Input = ();
    type Output = PackageUsage;

    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<Self::Output> {
        let mut usage = PackageUsage::default();
        match super::load_metadata(context)? {
            Some(metadata) if !metadata.retired => {}
            _ => return Ok(usage),
        }
        let versions = context.query(
            "SELECT COUNT(DISTINCT package), COUNT(*) FROM pkg_versions
             WHERE deleted_at_ms IS NULL",
            &[],
        )?;
        let assets = context.query(
            "SELECT COUNT(*), COALESCE(SUM(a.size), 0)
             FROM pkg_assets a
             JOIN pkg_versions v ON v.package = a.package AND v.version = a.version
             WHERE v.deleted_at_ms IS NULL",
            &[],
        )?;
        let (Some(versions), Some(assets)) = (versions.rows.first(), assets.rows.first()) else {
            return Err(Error::Invalid("package usage counts are missing"));
        };
        usage.package_count = req_u64(&versions[0])?;
        usage.version_count = req_u64(&versions[1])?;
        usage.asset_count = req_u64(&assets[0])?;
        usage.total_size_bytes = req_u64(&assets[1])?;
        // A package's update time counts its tag moves, as its summary does.
        let recent = context.query(
            "SELECT package FROM (
                 SELECT package, updated_at_ms FROM pkg_versions
                 WHERE deleted_at_ms IS NULL
                 UNION ALL
                 SELECT t.package, t.updated_at_ms
                 FROM pkg_tags t
                 JOIN pkg_versions v ON v.package = t.package AND v.version = t.version
                 WHERE v.deleted_at_ms IS NULL
             )
             GROUP BY package
             ORDER BY MAX(updated_at_ms) DESC, package
             LIMIT 4",
            &[],
        )?;
        let context: &Transaction<'_> = context;
        usage.recent = fill_page(
            recent
                .rows
                .iter()
                .map(|row| package_summary(context, &req_text(&row[0])?)),
        )?;
        Ok(usage)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageNamePage {
    pub names: Vec<String>,
    pub more: bool,
}

/// Pages through the names of packages with a live version, in name order,
/// for indexes that list every package.
pub(crate) struct ListPackageNames;

impl Read for ListPackageNames {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 61;
    /// The last name of the previous page.
    type Input = Option<String>;
    type Output = PackageNamePage;

    fn execute(context: &mut Transaction<'_>, after: Self::Input) -> Result<Self::Output> {
        let mut page = PackageNamePage::default();
        match super::load_metadata(context)? {
            Some(metadata) if !metadata.retired => {}
            _ => return Ok(page),
        }
        let names = "FROM pkg_versions WHERE deleted_at_ms IS NULL AND package > ?";
        let rows = context.query(
            &budgeted(
                "package",
                &format!("SELECT DISTINCT package {names} ORDER BY package LIMIT ?"),
                "package",
                "package",
            ),
            &[
                SqlValue::Integer(NAME_ROW_BYTES as i64),
                SqlValue::Text(after.unwrap_or_default()),
                SqlValue::Integer((VERSION_PAGE_BYTES / NAME_ROW_BYTES + 1) as i64),
                SqlValue::Integer(VERSION_PAGE_BYTES as i64),
            ],
        )?;
        page.names = fill_page(rows.rows.iter().map(|row| req_text(&row[0])))?;
        let Some(last) = page.names.last() else {
            return Ok(page);
        };
        page.more = !context
            .query(
                &format!("SELECT 1 {names} LIMIT 1"),
                &[SqlValue::Text(last.clone())],
            )?
            .rows
            .is_empty();
        Ok(page)
    }
}

/// Summarizes one package with a live version.
fn package_summary(context: &Transaction<'_>, package: &str) -> Result<PackageSummary> {
    let name = SqlValue::Text(package.to_owned());
    let counts = context.query(
        "SELECT COUNT(*), COALESCE(MAX(updated_at_ms), 0)
         FROM pkg_versions
         WHERE package = ? AND deleted_at_ms IS NULL",
        std::slice::from_ref(&name),
    )?;
    let assets = context.query(
        "SELECT COUNT(*), COALESCE(SUM(a.size), 0)
         FROM pkg_assets a
         JOIN pkg_versions v ON v.package = a.package AND v.version = a.version
         WHERE a.package = ? AND v.deleted_at_ms IS NULL",
        std::slice::from_ref(&name),
    )?;
    let tag_updates = context.query(
        "SELECT COALESCE(MAX(t.updated_at_ms), 0)
         FROM pkg_tags t
         JOIN pkg_versions v ON v.package = t.package AND v.version = t.version
         WHERE t.package = ? AND v.deleted_at_ms IS NULL",
        std::slice::from_ref(&name),
    )?;
    let (Some(counts), Some(assets), Some(tag_updates)) = (
        counts.rows.first(),
        assets.rows.first(),
        tag_updates.rows.first(),
    ) else {
        return Err(Error::Invalid("package summary counts are missing"));
    };
    let latest = context.query(
        "SELECT version, display_name, summary, license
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
        std::slice::from_ref(&name),
    )?;
    let tags = context.query(
        "SELECT t.tag, t.version, t.revision, t.updated_by, t.updated_at_ms
         FROM pkg_tags t
         JOIN pkg_versions v ON v.package = t.package AND v.version = t.version
         WHERE t.package = ? AND v.deleted_at_ms IS NULL
         ORDER BY t.tag
         LIMIT 3",
        &[name],
    )?;
    let latest = latest.rows.first();
    Ok(PackageSummary {
        package: package.to_owned(),
        display_name: match latest {
            Some(row) => req_text(&row[1])?,
            None => package.to_owned(),
        },
        latest_version: latest.map(|row| req_text(&row[0])).transpose()?,
        version_count: req_u64(&counts[0])?,
        asset_count: req_u64(&assets[0])?,
        total_size_bytes: req_u64(&assets[1])?,
        summary: latest
            .map(|row| req_text(&row[2]))
            .transpose()?
            .unwrap_or_default(),
        license: latest.map(|row| opt_text(&row[3])).transpose()?.flatten(),
        tags: tags
            .rows
            .iter()
            .map(|row| decode_tag(row))
            .collect::<Result<_>>()?,
        updated_at_ms: req_u64(&counts[1])?.max(req_u64(&tag_updates[0])?),
    })
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetPackageDetailInput {
    pub package: String,
    /// The version to describe, deleted or not. When unset or missing, the
    /// newest version, preferring one that is not deleted.
    pub version: Option<String>,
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
        let package = SqlValue::Text(input.package.clone());
        let requested = match &input.version {
            Some(version) => load_version(context, &input.package, version)?,
            None => None,
        };
        let version = match requested {
            Some(version) => version,
            None => {
                let newest = context.query(
                    "SELECT version FROM pkg_versions
                     WHERE package = ?
                     ORDER BY deleted_at_ms IS NOT NULL, created_at_ms DESC, version DESC
                     LIMIT 1",
                    std::slice::from_ref(&package),
                )?;
                let Some(row) = newest.rows.first() else {
                    return Ok(None);
                };
                load_version(context, &input.package, &req_text(&row[0])?)?
                    .ok_or(Error::Invalid("package version missing"))?
            }
        };
        let files = context.query(
            "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM pkg_assets
             WHERE package = ? AND version = ?",
            &[package.clone(), SqlValue::Text(version.version.clone())],
        )?;
        let counts = context.query(
            "SELECT COUNT(*), COALESCE(SUM(yanked), 0), COUNT(deleted_at_ms) FROM pkg_versions
             WHERE package = ?",
            std::slice::from_ref(&package),
        )?;
        let (Some(files), Some(counts)) = (files.rows.first(), counts.rows.first()) else {
            return Err(Error::Invalid("package counts are missing"));
        };
        let history_rows = context.query(
            "SELECT id, tag, previous_version, new_version, actor, created_at_ms
             FROM pkg_tag_history
             WHERE package = ?
             ORDER BY id DESC
             LIMIT 50",
            &[package],
        )?;
        let tag_history = history_rows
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
        Ok(Some(PackageDetail {
            version,
            asset_count: req_u64(&files[0])?,
            total_size_bytes: req_u64(&files[1])?,
            version_count: req_u64(&counts[0])?,
            yanked_count: req_u64(&counts[1])?,
            deleted_count: req_u64(&counts[2])?,
            tag_history,
        }))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResolvePackageAssetInput {
    /// Any package's file when unset, for RubyGems, whose file names name
    /// one gem each.
    pub package: Option<String>,
    /// The newest version with a matching file when unset.
    pub version: Option<String>,
    /// The version's first file by name when unset.
    pub filename: Option<String>,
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
        let keys = [
            ("a.package", input.package),
            ("a.version", input.version),
            ("a.filename", input.filename),
        ];
        let (columns, parameters): (Vec<_>, Vec<_>) = keys
            .into_iter()
            .filter_map(|(column, key)| Some((format!("{column} = ?"), SqlValue::Text(key?))))
            .unzip();
        if columns.is_empty() {
            return Err(Error::Invalid("package asset lookup names no key"));
        }
        let asset_rows = context.query(
            &format!(
                "SELECT a.package, a.version, a.filename, a.digest, a.sha1, a.sha512_sri, a.md5,
                        a.media_type, a.size, a.asset_metadata_json, a.created_at_ms
                 FROM pkg_assets a
                 JOIN pkg_versions v ON v.package = a.package AND v.version = a.version
                 WHERE {} AND v.deleted_at_ms IS NULL
                 ORDER BY v.created_at_ms DESC, a.filename ASC
                 LIMIT 1",
                columns.join(" AND ")
            ),
            &parameters,
        )?;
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

/// A page of versions or files stops once its rows encode to this many
/// bytes, so a page fits a Cell reply whatever its metadata holds.
const VERSION_PAGE_BYTES: usize = 1024 * 1024;
/// Every version row counts at least this much toward a page, which bounds
/// the rows one page reads.
const VERSION_ROW_BYTES: usize = 1024;
/// File rows are smaller, so a page reads more of them.
const FILE_ROW_BYTES: usize = 256;
/// Tag rows are smaller still.
const TAG_ROW_BYTES: usize = 128;
/// A page of package names counts each at least this much.
const NAME_ROW_BYTES: usize = 64;

/// Selects `columns` from `rows`, a query ordered by `order` that reads at
/// most one page of rows, keeping the SQL result within its limit: rows stop
/// once their `text`, counted as at least the row minimum each, passes the
/// page budget, though the first row always stays. Bind the row minimum
/// before `rows`' own parameters and the budget after them.
fn budgeted(columns: &str, rows: &str, text: &str, order: &str) -> String {
    format!(
        "SELECT {columns}
         FROM (
             SELECT *,
                    SUM(LENGTH(CAST({text} AS BLOB)) + ?) OVER (ORDER BY {order}) AS running,
                    ROW_NUMBER() OVER (ORDER BY {order}) AS position
             FROM ({rows})
         )
         WHERE position = 1 OR running <= ?
         ORDER BY {order}"
    )
}

/// Keeps rows in order until their encoded size passes the page budget. The
/// encoded size decides the page, since escaping can grow a row past its SQL
/// text, and the first row always stays, so a page is never empty while rows
/// remain.
pub(super) fn fill_page<T: Serialize>(rows: impl IntoIterator<Item = Result<T>>) -> Result<Vec<T>> {
    let mut page = Vec::new();
    let mut bytes = 0usize;
    for row in rows {
        let row = row?;
        bytes = bytes.saturating_add(serde_json::to_vec(&row)?.len());
        if bytes > VERSION_PAGE_BYTES && !page.is_empty() {
            break;
        }
        page.push(row);
    }
    Ok(page)
}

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
/// order, for protocols whose indexes carry each version's whole record.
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
        let rows = context.query(
            &budgeted(
                "package, version, display_name, publication_id, summary, description,
                 license, author, homepage, metadata_json, yanked, yank_reason,
                 deleted_at_ms, published_by, created_at_ms, updated_at_ms",
                "SELECT * FROM pkg_versions
                 WHERE package = ? AND deleted_at_ms IS NULL AND version > ?
                 ORDER BY version
                 LIMIT ?",
                "display_name || summary || description || COALESCE(license, '')
                 || COALESCE(author, '') || COALESCE(homepage, '')
                 || COALESCE(metadata_json, '') || COALESCE(yank_reason, '') || published_by",
                "version",
            ),
            &[
                SqlValue::Integer(VERSION_ROW_BYTES as i64),
                SqlValue::Text(input.package.clone()),
                SqlValue::Text(input.after.unwrap_or_default()),
                SqlValue::Integer((VERSION_PAGE_BYTES / VERSION_ROW_BYTES + 1) as i64),
                SqlValue::Integer(VERSION_PAGE_BYTES as i64),
            ],
        )?;
        page.versions = fill_page(rows.rows.iter().map(|row| decode_version(row)))?;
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

/// One non-deleted version in an index.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct IndexedVersion {
    pub package: String,
    pub version: String,
    pub display_name: String,
    pub yanked: bool,
    pub yank_reason: Option<String>,
    pub metadata_json: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    /// The version's first file by name: its only one in formats that
    /// publish one file per version.
    pub file: Option<IndexedFile>,
}

/// One file as an index lists it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct IndexedFile {
    pub version: String,
    pub filename: String,
    pub digest: String,
    pub sha1: Option<String>,
    pub sha512_sri: Option<String>,
    pub md5: Option<String>,
    pub size: u64,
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
/// whole registry. Both scopes list a package's versions alike, so an index
/// built from one matches the other.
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
        // Both predicates seek `pkg_versions_by_publication` to the page.
        let predicate = match input.package {
            Some(_) => "v.package = ? AND (v.created_at_ms, v.version) > (?, ?)",
            None => "(v.package, v.created_at_ms, v.version) > (?, ?, ?)",
        };
        let after = |position: &IndexedPosition| {
            let package = input.package.as_ref().unwrap_or(&position.package);
            vec![
                SqlValue::Text(package.clone()),
                SqlValue::Integer(position.created_at_ms as i64),
                SqlValue::Text(position.version.clone()),
            ]
        };
        let start = input.after.clone().unwrap_or_default();
        let mut parameters = vec![SqlValue::Integer(VERSION_ROW_BYTES as i64)];
        parameters.extend(after(&start));
        parameters.extend([
            SqlValue::Integer((VERSION_PAGE_BYTES / VERSION_ROW_BYTES + 1) as i64),
            SqlValue::Integer(VERSION_PAGE_BYTES as i64),
        ]);
        let rows = context.query(
            &budgeted(
                "package, version, display_name, yanked, yank_reason, metadata_json,
                 created_at_ms, updated_at_ms, filename, digest, sha1, sha512_sri, md5, size",
                &format!(
                    "SELECT v.package, v.version, v.display_name, v.yanked, v.yank_reason,
                            v.metadata_json, v.created_at_ms, v.updated_at_ms, a.filename,
                            a.digest, a.sha1, a.sha512_sri, a.md5, a.size
                     FROM pkg_versions v
                     LEFT JOIN pkg_assets a
                       ON a.package = v.package AND a.version = v.version
                      AND a.filename = (SELECT MIN(f.filename) FROM pkg_assets f
                                        WHERE f.package = v.package AND f.version = v.version)
                     WHERE {predicate} AND v.deleted_at_ms IS NULL
                     ORDER BY v.package, v.created_at_ms, v.version
                     LIMIT ?"
                ),
                "package || version || display_name || COALESCE(yank_reason, '')
                 || COALESCE(metadata_json, '') || COALESCE(filename, '')
                 || COALESCE(digest, '') || COALESCE(sha1, '') || COALESCE(sha512_sri, '')
                 || COALESCE(md5, '')",
                "package, created_at_ms, version",
            ),
            &parameters,
        )?;
        page.versions = fill_page(rows.rows.iter().map(|row| decode_indexed(row)))?;
        let Some(last) = page.versions.last() else {
            return Ok(page);
        };
        let last = IndexedPosition {
            package: last.package.clone(),
            created_at_ms: last.created_at_ms,
            version: last.version.clone(),
        };
        let remaining = context.query(
            &format!(
                "SELECT 1 FROM pkg_versions v
                 WHERE {predicate} AND v.deleted_at_ms IS NULL
                 LIMIT 1"
            ),
            &after(&last),
        )?;
        page.next = (!remaining.rows.is_empty()).then_some(last);
        Ok(page)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListPackageFilesInput {
    pub package: String,
    /// One version's files, or every version's.
    pub version: Option<String>,
    /// The version and file name of the previous page's last file.
    pub after: Option<(String, String)>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct IndexedFilePage {
    pub files: Vec<IndexedFile>,
    pub more: bool,
}

/// Pages through the files of one package's non-deleted versions, or of one
/// version, in version-key and file-name order, for indexes that list every
/// file rather than each version's first.
pub(crate) struct ListPackageFiles;

impl Read for ListPackageFiles {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 56;
    type Input = ListPackageFilesInput;
    type Output = IndexedFilePage;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let mut page = IndexedFilePage::default();
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(page);
        };
        if metadata.retired {
            return Ok(page);
        }
        // Both predicates seek the primary key to the page.
        let predicate = match input.version {
            Some(_) => "a.package = ? AND a.version = ? AND a.filename > ?",
            None => "a.package = ? AND (a.version, a.filename) > (?, ?)",
        };
        let after = |(version, filename): (String, String)| {
            vec![
                SqlValue::Text(input.package.clone()),
                SqlValue::Text(input.version.clone().unwrap_or(version)),
                SqlValue::Text(filename),
            ]
        };
        let mut parameters = vec![SqlValue::Integer(FILE_ROW_BYTES as i64)];
        parameters.extend(after(input.after.clone().unwrap_or_default()));
        parameters.extend([
            SqlValue::Integer((VERSION_PAGE_BYTES / FILE_ROW_BYTES + 1) as i64),
            SqlValue::Integer(VERSION_PAGE_BYTES as i64),
        ]);
        let rows = context.query(
            &budgeted(
                "version, filename, digest, sha1, sha512_sri, md5, size",
                &format!(
                    "SELECT a.version, a.filename, a.digest, a.sha1, a.sha512_sri, a.md5, a.size
                     FROM pkg_assets a
                     JOIN pkg_versions v ON v.package = a.package AND v.version = a.version
                     WHERE {predicate} AND v.deleted_at_ms IS NULL
                     ORDER BY a.version, a.filename
                     LIMIT ?"
                ),
                "version || filename || digest || COALESCE(sha1, '') || COALESCE(sha512_sri, '')
                 || COALESCE(md5, '')",
                "version, filename",
            ),
            &parameters,
        )?;
        page.files = fill_page(rows.rows.iter().map(|row| {
            let [version, file @ ..] = row.as_slice() else {
                return Err(Error::Invalid("package file row is invalid"));
            };
            decode_file(&req_text(version)?, file)
        }))?;
        let Some(last) = page.files.last() else {
            return Ok(page);
        };
        page.more = !context
            .query(
                &format!(
                    "SELECT 1 FROM pkg_assets a
                     JOIN pkg_versions v ON v.package = a.package AND v.version = a.version
                     WHERE {predicate} AND v.deleted_at_ms IS NULL
                     LIMIT 1"
                ),
                &after((last.version.clone(), last.filename.clone())),
            )?
            .rows
            .is_empty();
        Ok(page)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListPackageTagsInput {
    pub package: String,
    /// The last tag of the previous page.
    pub after: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageTagPage {
    pub tags: Vec<PackageTagView>,
    pub more: bool,
}

/// Pages through the tags on one package's non-deleted versions in name
/// order.
pub(crate) struct ListPackageTags;

impl Read for ListPackageTags {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 57;
    type Input = ListPackageTagsInput;
    type Output = PackageTagPage;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let mut page = PackageTagPage::default();
        match super::load_metadata(context)? {
            Some(metadata) if !metadata.retired => {}
            _ => return Ok(page),
        }
        let tags = "FROM pkg_tags t
                    JOIN pkg_versions v ON v.package = t.package AND v.version = t.version
                    WHERE t.package = ? AND v.deleted_at_ms IS NULL AND t.tag > ?";
        let rows = context.query(
            &budgeted(
                "tag, version, revision, updated_by, updated_at_ms",
                &format!(
                    "SELECT t.tag, t.version, t.revision, t.updated_by, t.updated_at_ms
                     {tags}
                     ORDER BY t.tag
                     LIMIT ?"
                ),
                "tag || version || updated_by",
                "tag",
            ),
            &[
                SqlValue::Integer(TAG_ROW_BYTES as i64),
                SqlValue::Text(input.package.clone()),
                SqlValue::Text(input.after.unwrap_or_default()),
                SqlValue::Integer((VERSION_PAGE_BYTES / TAG_ROW_BYTES + 1) as i64),
                SqlValue::Integer(VERSION_PAGE_BYTES as i64),
            ],
        )?;
        page.tags = fill_page(rows.rows.iter().map(|row| decode_tag(row)))?;
        let Some(last) = page.tags.last() else {
            return Ok(page);
        };
        page.more = !context
            .query(
                &format!("SELECT 1 {tags} LIMIT 1"),
                &[
                    SqlValue::Text(input.package),
                    SqlValue::Text(last.tag.clone()),
                ],
            )?
            .rows
            .is_empty();
        Ok(page)
    }
}

/// The most rows one page of the package page lists. Each file listed can
/// cost a storage read for its Xet recipe, so pages stay short.
pub(super) const PAGE_ROWS: usize = 100;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListVersionSummariesInput {
    pub package: String,
    /// The publication time and version of the previous page's last version.
    pub before: Option<(u64, String)>,
}

/// One version as the package page lists it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageVersionSummary {
    pub version: String,
    pub yanked: bool,
    pub deleted_at_ms: Option<u64>,
    pub created_at_ms: u64,
    pub asset_count: u64,
    /// The digest of the version's first file by name.
    pub digest: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct VersionSummaryPage {
    pub versions: Vec<PackageVersionSummary>,
    pub more: bool,
}

/// Pages through every version of one package, deleted ones included, newest
/// first, for the package page.
pub(crate) struct ListVersionSummaries;

impl Read for ListVersionSummaries {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 58;
    type Input = ListVersionSummariesInput;
    type Output = VersionSummaryPage;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let mut page = VersionSummaryPage::default();
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(page);
        };
        if metadata.retired {
            return Ok(page);
        }
        // Both predicates seek `pkg_versions_by_publication` to the page.
        const BEFORE: &str = "v.package = ? AND (v.created_at_ms, v.version) < (?, ?)";
        let predicate = match input.before {
            Some(_) => BEFORE,
            None => "v.package = ?",
        };
        let bind = |before: Option<(u64, String)>| {
            let mut parameters = vec![SqlValue::Text(input.package.clone())];
            if let Some((created_at_ms, version)) = before {
                parameters.push(SqlValue::Integer(created_at_ms as i64));
                parameters.push(SqlValue::Text(version));
            }
            parameters
        };
        let mut parameters = vec![SqlValue::Integer(FILE_ROW_BYTES as i64)];
        parameters.extend(bind(input.before.clone()));
        parameters.extend([
            SqlValue::Integer(PAGE_ROWS as i64),
            SqlValue::Integer(VERSION_PAGE_BYTES as i64),
        ]);
        let rows = context.query(
            &budgeted(
                "version, yanked, deleted_at_ms, created_at_ms, asset_count, digest",
                &format!(
                    "SELECT v.version, v.yanked, v.deleted_at_ms, v.created_at_ms,
                            (SELECT COUNT(*) FROM pkg_assets a
                             WHERE a.package = v.package AND a.version = v.version)
                              AS asset_count,
                            (SELECT a.digest FROM pkg_assets a
                             WHERE a.package = v.package AND a.version = v.version
                             ORDER BY a.filename LIMIT 1) AS digest
                     FROM pkg_versions v
                     WHERE {predicate}
                     ORDER BY v.created_at_ms DESC, v.version DESC
                     LIMIT ?"
                ),
                "version || COALESCE(digest, '')",
                "created_at_ms DESC, version DESC",
            ),
            &parameters,
        )?;
        page.versions = fill_page(rows.rows.iter().map(|row| {
            let [
                version,
                yanked,
                deleted_at_ms,
                created_at_ms,
                asset_count,
                digest,
            ] = row.as_slice()
            else {
                return Err(Error::Invalid("package version summary row is invalid"));
            };
            Ok(PackageVersionSummary {
                version: req_text(version)?,
                yanked: req_u64(yanked)? != 0,
                deleted_at_ms: opt_u64(deleted_at_ms)?,
                created_at_ms: req_u64(created_at_ms)?,
                asset_count: req_u64(asset_count)?,
                digest: opt_text(digest)?,
            })
        }))?;
        let Some(last) = page.versions.last() else {
            return Ok(page);
        };
        page.more = !context
            .query(
                &format!("SELECT 1 FROM pkg_versions v WHERE {BEFORE} LIMIT 1"),
                &bind(Some((last.created_at_ms, last.version.clone()))),
            )?
            .rows
            .is_empty();
        Ok(page)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListVersionFilesInput {
    pub package: String,
    pub version: String,
    /// The previous page's last file name.
    pub after: Option<String>,
}

/// One file as the package page shows it, with the blob that stores it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageFileDetail {
    pub record: PackageAssetRecord,
    pub blob: Option<BlobRecord>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageFilePage {
    pub files: Vec<PackageFileDetail>,
    pub more: bool,
}

/// Pages through one version's files by name, whether or not the version is
/// deleted, for the package page.
pub(crate) struct ListVersionFiles;

impl Read for ListVersionFiles {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 59;
    type Input = ListVersionFilesInput;
    type Output = PackageFilePage;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let mut page = PackageFilePage::default();
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(page);
        };
        if metadata.retired {
            return Ok(page);
        }
        let after = |filename: String| {
            vec![
                SqlValue::Text(input.package.clone()),
                SqlValue::Text(input.version.clone()),
                SqlValue::Text(filename),
            ]
        };
        let mut parameters = vec![SqlValue::Integer(FILE_ROW_BYTES as i64)];
        parameters.extend(after(input.after.clone().unwrap_or_default()));
        parameters.extend([
            SqlValue::Integer(PAGE_ROWS as i64),
            SqlValue::Integer(VERSION_PAGE_BYTES as i64),
        ]);
        let rows = context.query(
            &budgeted(
                "package, version, filename, digest, sha1, sha512_sri, md5, media_type, size,
                 asset_metadata_json, created_at_ms",
                "SELECT * FROM pkg_assets
                 WHERE package = ? AND version = ? AND filename > ?
                 ORDER BY filename
                 LIMIT ?",
                "filename || digest || COALESCE(sha1, '') || COALESCE(sha512_sri, '')
                 || COALESCE(md5, '') || media_type || COALESCE(asset_metadata_json, '')",
                "filename",
            ),
            &parameters,
        )?;
        page.files = fill_page(rows.rows.iter().map(|row| {
            let record = decode_asset(row)?;
            let blob = load_blob(context, &record.digest)?;
            Ok(PackageFileDetail { record, blob })
        }))?;
        let Some(last) = page.files.last() else {
            return Ok(page);
        };
        page.more = !context
            .query(
                "SELECT 1 FROM pkg_assets
                 WHERE package = ? AND version = ? AND filename > ?
                 LIMIT 1",
                &after(last.record.filename.clone()),
            )?
            .rows
            .is_empty();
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

fn decode_tag(row: &[SqlValue]) -> Result<PackageTagView> {
    let [tag, version, revision, updated_by, updated_at_ms] = row else {
        return Err(Error::Invalid("package tag row is invalid"));
    };
    Ok(PackageTagView {
        tag: req_text(tag)?,
        version: req_text(version)?,
        revision: req_u64(revision)?,
        updated_by: req_text(updated_by)?,
        updated_at_ms: req_u64(updated_at_ms)?,
    })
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

fn decode_indexed(row: &[SqlValue]) -> Result<IndexedVersion> {
    let [
        package,
        version,
        display_name,
        yanked,
        yank_reason,
        metadata_json,
        created_at_ms,
        updated_at_ms,
        file @ ..,
    ] = row
    else {
        return Err(Error::Invalid("indexed package version row is invalid"));
    };
    let version = req_text(version)?;
    // The file's columns are NULL for a version without files.
    let file = match file.first() {
        Some(SqlValue::Null) => None,
        _ => Some(decode_file(&version, file)?),
    };
    Ok(IndexedVersion {
        package: req_text(package)?,
        version,
        display_name: req_text(display_name)?,
        yanked: req_u64(yanked)? != 0,
        yank_reason: opt_text(yank_reason)?,
        metadata_json: opt_text(metadata_json)?,
        created_at_ms: req_u64(created_at_ms)?,
        updated_at_ms: req_u64(updated_at_ms)?,
        file,
    })
}

fn decode_file(version: &str, row: &[SqlValue]) -> Result<IndexedFile> {
    let [filename, digest, sha1, sha512_sri, md5, size] = row else {
        return Err(Error::Invalid("indexed package file row is invalid"));
    };
    Ok(IndexedFile {
        version: version.to_owned(),
        filename: req_text(filename)?,
        digest: req_text(digest)?,
        sha1: opt_text(sha1)?,
        sha512_sri: opt_text(sha512_sri)?,
        md5: opt_text(md5)?,
        size: req_u64(size)?,
    })
}

fn opt_sql_text(value: Option<String>) -> SqlValue {
    match value {
        Some(value) => SqlValue::Text(value),
        None => SqlValue::Null,
    }
}
