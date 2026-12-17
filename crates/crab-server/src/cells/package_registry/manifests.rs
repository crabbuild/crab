use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    CLASS, RESTORE_WINDOW_MS, advance,
    artifacts::{PAGE_ROWS, fill_page},
    blobs::{BlobRecord, load_repo_blob},
    now_u64, opt_text, opt_u64, record_event, req_text, req_u64, req_uuid, require_active_metadata,
};
use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, SqlValue, Transaction},
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ChildKind {
    Config,
    Layer,
    Manifest,
}

impl ChildKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Layer => "layer",
            Self::Manifest => "manifest",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self> {
        match value {
            "config" => Ok(Self::Config),
            "layer" => Ok(Self::Layer),
            "manifest" => Ok(Self::Manifest),
            _ => Err(Error::Invalid("manifest edge kind is invalid")),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManifestEdgeInput {
    pub child_kind: ChildKind,
    pub child_digest: String,
    pub media_type: String,
    pub size: u64,
    pub platform_json: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManifestRecord {
    pub image: String,
    pub digest: String,
    pub publication_id: Uuid,
    pub media_type: String,
    pub artifact_type: Option<String>,
    pub subject_digest: Option<String>,
    pub size: u64,
    pub locator_id: Uuid,
    pub storage_generation: u64,
    pub config_digest: Option<String>,
    pub annotations_json: Option<String>,
    pub deleted_at_ms: Option<u64>,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PutManifestInput {
    pub image: String,
    pub digest: String,
    pub tag: Option<String>,
    pub publication_id: Uuid,
    pub media_type: String,
    pub artifact_type: Option<String>,
    pub subject_digest: Option<String>,
    pub size: u64,
    pub locator_id: Uuid,
    pub config_digest: Option<String>,
    pub annotations_json: Option<String>,
    pub edges: Vec<ManifestEdgeInput>,
    pub actor: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum PutManifestOutcome {
    Committed {
        manifest: Box<ManifestRecord>,
        reused_existing_manifest: bool,
    },
    MissingDependency {
        child_kind: ChildKind,
        child_digest: String,
    },
}

pub(crate) struct PutManifest;

impl Mutation for PutManifest {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 30;
    type Input = PutManifestInput;
    type Output = PutManifestOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let metadata = require_active_metadata(context)?;
        if input.image.is_empty()
            || input.digest.is_empty()
            || input.publication_id.is_nil()
            || input.locator_id.is_nil()
        {
            return Err(Error::Invalid("invalid manifest commit input"));
        }
        for edge in &input.edges {
            let exists = match edge.child_kind {
                ChildKind::Config | ChildKind::Layer => {
                    load_repo_blob(context, &input.image, &edge.child_digest)?.is_some()
                }
                ChildKind::Manifest => {
                    load_manifest_by_digest(context, &input.image, &edge.child_digest, false)?
                        .is_some()
                }
            };
            if !exists {
                return Ok(MutationResult::Rejected(
                    PutManifestOutcome::MissingDependency {
                        child_kind: edge.child_kind,
                        child_digest: edge.child_digest.clone(),
                    },
                ));
            }
        }
        let now = now_u64(context.now_ms())?;
        let (manifest, reused) = if let Some(existing) =
            load_manifest_by_digest(context, &input.image, &input.digest, true)?
        {
            if existing.deleted_at_ms.is_some() {
                context.query(
                    "UPDATE oci_manifests SET deleted_at_ms = NULL WHERE image = ? AND digest = ?",
                    &[
                        SqlValue::Text(input.image.clone()),
                        SqlValue::Text(input.digest.clone()),
                    ],
                )?;
            }
            let updated = load_manifest_by_digest(context, &input.image, &input.digest, false)?
                .ok_or(Error::Invalid("manifest missing after restore"))?;
            (updated, true)
        } else {
            context.query(
                "INSERT INTO oci_manifests
                     (image, digest, publication_id, media_type, artifact_type, subject_digest,
                      size, locator_id, storage_generation, config_digest, annotations_json,
                      deleted_at_ms, created_at_ms)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?)",
                &[
                    SqlValue::Text(input.image.clone()),
                    SqlValue::Text(input.digest.clone()),
                    SqlValue::Blob(input.publication_id.as_bytes().to_vec()),
                    SqlValue::Text(input.media_type),
                    opt_sql_text(input.artifact_type),
                    opt_sql_text(input.subject_digest),
                    SqlValue::Integer(input.size as i64),
                    SqlValue::Blob(input.locator_id.as_bytes().to_vec()),
                    SqlValue::Integer(metadata.storage_generation as i64),
                    opt_sql_text(input.config_digest),
                    opt_sql_text(input.annotations_json),
                    SqlValue::Integer(now as i64),
                ],
            )?;
            for edge in &input.edges {
                context.query(
                        "INSERT INTO oci_manifest_edges
                         (image, parent_digest, child_kind, child_digest, media_type, size, platform_json)
                         VALUES (?, ?, ?, ?, ?, ?, ?)
                         ON CONFLICT(image, parent_digest, child_kind, child_digest) DO NOTHING",
                        &[
                            SqlValue::Text(input.image.clone()),
                            SqlValue::Text(input.digest.clone()),
                            SqlValue::Text(edge.child_kind.as_str().to_owned()),
                            SqlValue::Text(edge.child_digest.clone()),
                            SqlValue::Text(edge.media_type.clone()),
                            SqlValue::Integer(edge.size as i64),
                            opt_sql_text(edge.platform_json.clone()),
                        ],
                    )?;
            }
            let created = load_manifest_by_digest(context, &input.image, &input.digest, false)?
                .ok_or(Error::Invalid("inserted manifest missing"))?;
            (created, false)
        };

        if let Some(tag) = &input.tag {
            upsert_tag(context, &input.image, tag, &input.digest, &input.actor, now)?;
        }
        record_event(
            context,
            "package.published",
            &input.actor,
            serde_json::json!({
                "image": input.image,
                "digest": input.digest,
                "tag": input.tag,
                "publication_id": manifest.publication_id,
            }),
        )?;
        advance(context)?;
        Ok(MutationResult::Success(PutManifestOutcome::Committed {
            manifest: Box::new(manifest),
            reused_existing_manifest: reused,
        }))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResolveManifestInput {
    pub image: String,
    pub reference: String,
}

pub(crate) struct ResolveManifest;

impl Read for ResolveManifest {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 31;
    type Input = ResolveManifestInput;
    type Output = Option<ManifestRecord>;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(None);
        };
        if metadata.retired {
            return Ok(None);
        }
        if input.reference.starts_with("sha256:") {
            return load_manifest_by_digest(context, &input.image, &input.reference, false);
        }
        let rows = context.query(
            "SELECT digest FROM oci_tags WHERE image = ? AND tag = ?",
            &[
                SqlValue::Text(input.image.clone()),
                SqlValue::Text(input.reference),
            ],
        )?;
        let Some(row) = rows.rows.first() else {
            return Ok(None);
        };
        let digest = req_text(&row[0])?;
        load_manifest_by_digest(context, &input.image, &digest, false)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteManifestOrTagInput {
    pub image: String,
    pub reference: String,
    pub actor: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum DeleteOutcome {
    Deleted,
    NotFound,
}

pub(crate) struct DeleteManifestOrTag;

impl Mutation for DeleteManifestOrTag {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 32;
    type Input = DeleteManifestOrTagInput;
    type Output = DeleteOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let _ = require_active_metadata(context)?;
        let now = now_u64(context.now_ms())?;
        if input.reference.starts_with("sha256:") {
            let Some(existing) =
                load_manifest_by_digest(context, &input.image, &input.reference, false)?
            else {
                return Ok(MutationResult::Rejected(DeleteOutcome::NotFound));
            };
            let tag_rows = context.query(
                "SELECT tag FROM oci_tags WHERE image = ? AND digest = ?",
                &[
                    SqlValue::Text(input.image.clone()),
                    SqlValue::Text(existing.digest.clone()),
                ],
            )?;
            for row in tag_rows.rows {
                let tag = req_text(&row[0])?;
                context.query(
                    "INSERT INTO oci_tag_history(image, tag, previous_digest, new_digest, actor, created_at_ms)
                     VALUES (?, ?, ?, NULL, ?, ?)",
                    &[
                        SqlValue::Text(input.image.clone()),
                        SqlValue::Text(tag),
                        SqlValue::Text(existing.digest.clone()),
                        SqlValue::Text(input.actor.clone()),
                        SqlValue::Integer(now as i64),
                    ],
                )?;
            }
            context.query(
                "DELETE FROM oci_tags WHERE image = ? AND digest = ?",
                &[
                    SqlValue::Text(input.image.clone()),
                    SqlValue::Text(existing.digest.clone()),
                ],
            )?;
            context.query(
                "UPDATE oci_manifests SET deleted_at_ms = ? WHERE image = ? AND digest = ?",
                &[
                    SqlValue::Integer(now as i64),
                    SqlValue::Text(input.image.clone()),
                    SqlValue::Text(existing.digest.clone()),
                ],
            )?;
            record_event(
                context,
                "version.deleted",
                &input.actor,
                serde_json::json!({
                    "image": input.image,
                    "digest": existing.digest,
                }),
            )?;
            advance(context)?;
            return Ok(MutationResult::Success(DeleteOutcome::Deleted));
        }

        let tag_rows = context.query(
            "SELECT digest FROM oci_tags WHERE image = ? AND tag = ?",
            &[
                SqlValue::Text(input.image.clone()),
                SqlValue::Text(input.reference.clone()),
            ],
        )?;
        let Some(row) = tag_rows.rows.first() else {
            return Ok(MutationResult::Rejected(DeleteOutcome::NotFound));
        };
        let prev_digest = req_text(&row[0])?;
        context.query(
            "DELETE FROM oci_tags WHERE image = ? AND tag = ?",
            &[
                SqlValue::Text(input.image.clone()),
                SqlValue::Text(input.reference.clone()),
            ],
        )?;
        context.query(
            "INSERT INTO oci_tag_history(image, tag, previous_digest, new_digest, actor, created_at_ms)
             VALUES (?, ?, ?, NULL, ?, ?)",
            &[
                SqlValue::Text(input.image.clone()),
                SqlValue::Text(input.reference.clone()),
                SqlValue::Text(prev_digest.clone()),
                SqlValue::Text(input.actor.clone()),
                SqlValue::Integer(now as i64),
            ],
        )?;
        record_event(
            context,
            "alias.deleted",
            &input.actor,
            serde_json::json!({
                "image": input.image,
                "tag": input.reference,
                "previous_digest": prev_digest,
            }),
        )?;
        advance(context)?;
        Ok(MutationResult::Success(DeleteOutcome::Deleted))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RestoreManifestInput {
    pub image: String,
    pub digest: String,
    pub actor: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum RestoreOutcome {
    Restored(ManifestRecord),
    NotFound,
    AlreadyActive(ManifestRecord),
    WindowExpired,
    IncompleteGraph,
}

pub(crate) struct RestoreManifest;

impl Mutation for RestoreManifest {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 33;
    type Input = RestoreManifestInput;
    type Output = RestoreOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let _ = require_active_metadata(context)?;
        let Some(existing) = load_manifest_by_digest(context, &input.image, &input.digest, true)?
        else {
            return Ok(MutationResult::Rejected(RestoreOutcome::NotFound));
        };
        let Some(deleted_at) = existing.deleted_at_ms else {
            return Ok(MutationResult::Success(RestoreOutcome::AlreadyActive(
                existing,
            )));
        };
        let now = now_u64(context.now_ms())?;
        if now.saturating_sub(deleted_at) > RESTORE_WINDOW_MS {
            return Ok(MutationResult::Rejected(RestoreOutcome::WindowExpired));
        }
        let edges = load_edges(context, &input.image, &input.digest)?;
        for edge in edges {
            let ok = match edge.child_kind {
                ChildKind::Config | ChildKind::Layer => {
                    load_repo_blob(context, &input.image, &edge.child_digest)?.is_some()
                }
                ChildKind::Manifest => {
                    load_manifest_by_digest(context, &input.image, &edge.child_digest, false)?
                        .is_some()
                }
            };
            if !ok {
                return Ok(MutationResult::Rejected(RestoreOutcome::IncompleteGraph));
            }
        }
        context.query(
            "UPDATE oci_manifests SET deleted_at_ms = NULL WHERE image = ? AND digest = ?",
            &[
                SqlValue::Text(input.image.clone()),
                SqlValue::Text(input.digest.clone()),
            ],
        )?;
        record_event(
            context,
            "version.restored",
            &input.actor,
            serde_json::json!({
                "image": input.image,
                "digest": input.digest,
            }),
        )?;
        advance(context)?;
        let restored = load_manifest_by_digest(context, &input.image, &input.digest, false)?
            .ok_or(Error::Invalid("restored manifest missing"))?;
        Ok(MutationResult::Success(RestoreOutcome::Restored(restored)))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetTagAliasInput {
    pub image: String,
    pub tag: String,
    pub target_digest: String,
    pub expected_revision: u64,
    pub actor: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum SetAliasOutcome {
    Updated {
        tag: String,
        digest: String,
        revision: u64,
        previous_digest: Option<String>,
    },
    TargetNotFound,
    Conflict {
        current_revision: u64,
        current_digest: Option<String>,
    },
}

pub(crate) struct SetTagAlias;

impl Mutation for SetTagAlias {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 34;
    type Input = SetTagAliasInput;
    type Output = SetAliasOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let _ = require_active_metadata(context)?;
        if load_manifest_by_digest(context, &input.image, &input.target_digest, false)?.is_none() {
            return Ok(MutationResult::Rejected(SetAliasOutcome::TargetNotFound));
        }
        let rows = context.query(
            "SELECT digest, revision FROM oci_tags WHERE image = ? AND tag = ?",
            &[
                SqlValue::Text(input.image.clone()),
                SqlValue::Text(input.tag.clone()),
            ],
        )?;
        let (current_rev, current_digest) = match rows.rows.first() {
            Some(row) => (req_u64(&row[1])?, Some(req_text(&row[0])?)),
            None => (0, None),
        };
        if current_rev != input.expected_revision {
            return Ok(MutationResult::Rejected(SetAliasOutcome::Conflict {
                current_revision: current_rev,
                current_digest,
            }));
        }
        let now = now_u64(context.now_ms())?;
        let new_rev = upsert_tag(
            context,
            &input.image,
            &input.tag,
            &input.target_digest,
            &input.actor,
            now,
        )?;
        record_event(
            context,
            "alias.updated",
            &input.actor,
            serde_json::json!({
                "image": input.image,
                "tag": input.tag,
                "previous_digest": current_digest,
                "digest": input.target_digest,
                "revision": new_rev,
            }),
        )?;
        advance(context)?;
        Ok(MutationResult::Success(SetAliasOutcome::Updated {
            tag: input.tag,
            digest: input.target_digest,
            revision: new_rev,
            previous_digest: current_digest,
        }))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListTagsInput {
    pub image: String,
    pub last: Option<String>,
    pub limit: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListTagsOutput {
    pub tags: Vec<String>,
    pub has_more: bool,
}

pub(crate) struct ListTags;

impl Read for ListTags {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 35;
    type Input = ListTagsInput;
    type Output = ListTagsOutput;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(ListTagsOutput {
                tags: Vec::new(),
                has_more: false,
            });
        };
        if metadata.retired {
            return Ok(ListTagsOutput {
                tags: Vec::new(),
                has_more: false,
            });
        }
        let limit = input.limit.clamp(1, 1000);
        let fetch = limit + 1;
        let rows = match &input.last {
            Some(last) => context.query(
                "SELECT t.tag
                 FROM oci_tags t
                 JOIN oci_manifests m ON m.image = t.image AND m.digest = t.digest
                 WHERE t.image = ? AND m.deleted_at_ms IS NULL AND t.tag > ?
                 ORDER BY t.tag ASC
                 LIMIT ?",
                &[
                    SqlValue::Text(input.image),
                    SqlValue::Text(last.clone()),
                    SqlValue::Integer(fetch as i64),
                ],
            )?,
            None => context.query(
                "SELECT t.tag
                 FROM oci_tags t
                 JOIN oci_manifests m ON m.image = t.image AND m.digest = t.digest
                 WHERE t.image = ? AND m.deleted_at_ms IS NULL
                 ORDER BY t.tag ASC
                 LIMIT ?",
                &[SqlValue::Text(input.image), SqlValue::Integer(fetch as i64)],
            )?,
        };
        let mut tags = Vec::with_capacity(rows.rows.len().min(limit));
        let mut has_more = false;
        for (idx, row) in rows.rows.into_iter().enumerate() {
            if idx == limit {
                has_more = true;
                break;
            }
            tags.push(req_text(&row[0])?);
        }
        Ok(ListTagsOutput { tags, has_more })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListReferrersInput {
    pub image: String,
    pub subject_digest: String,
    pub artifact_type: Option<String>,
}

pub(crate) struct ListReferrers;

impl Read for ListReferrers {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 36;
    type Input = ListReferrersInput;
    type Output = Vec<ManifestRecord>;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(Vec::new());
        };
        if metadata.retired {
            return Ok(Vec::new());
        }
        let rows = match &input.artifact_type {
            Some(artifact_type) => context.query(
                "SELECT image, digest, publication_id, media_type, artifact_type, subject_digest,
                        size, locator_id, storage_generation, config_digest, annotations_json,
                        deleted_at_ms, created_at_ms
                 FROM oci_manifests
                 WHERE image = ? AND subject_digest = ? AND artifact_type = ? AND deleted_at_ms IS NULL
                 ORDER BY digest ASC
                 LIMIT 200",
                &[
                    SqlValue::Text(input.image),
                    SqlValue::Text(input.subject_digest),
                    SqlValue::Text(artifact_type.clone()),
                ],
            )?,
            None => context.query(
                "SELECT image, digest, publication_id, media_type, artifact_type, subject_digest,
                        size, locator_id, storage_generation, config_digest, annotations_json,
                        deleted_at_ms, created_at_ms
                 FROM oci_manifests
                 WHERE image = ? AND subject_digest = ? AND deleted_at_ms IS NULL
                 ORDER BY digest ASC
                 LIMIT 200",
                &[
                    SqlValue::Text(input.image),
                    SqlValue::Text(input.subject_digest),
                ],
            )?,
        };
        rows.rows.iter().map(|row| decode_manifest(row)).collect()
    }
}

pub(crate) struct ListImages;

impl Read for ListImages {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 37;
    type Input = ();
    type Output = Vec<String>;

    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<Self::Output> {
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(Vec::new());
        };
        if metadata.retired {
            return Ok(Vec::new());
        }
        let rows = context.query(
            "SELECT DISTINCT image FROM oci_manifests WHERE deleted_at_ms IS NULL ORDER BY image ASC LIMIT 500",
            &[],
        )?;
        rows.rows.iter().map(|row| req_text(&row[0])).collect()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListVersionsInput {
    pub image: String,
    pub after_digest: Option<String>,
    pub limit: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TagAliasView {
    pub tag: String,
    pub revision: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct VersionSummary {
    pub manifest: ManifestRecord,
    pub tags: Vec<TagAliasView>,
    pub edges: Vec<ManifestEdgeInput>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListVersionsOutput {
    pub items: Vec<VersionSummary>,
    pub next_digest: Option<String>,
}

pub(crate) struct ListVersions;

impl Read for ListVersions {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 38;
    type Input = ListVersionsInput;
    type Output = ListVersionsOutput;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(ListVersionsOutput {
                items: Vec::new(),
                next_digest: None,
            });
        };
        if metadata.retired {
            return Ok(ListVersionsOutput {
                items: Vec::new(),
                next_digest: None,
            });
        }
        let limit = input.limit.clamp(1, 50);
        let fetch = limit + 1;
        let rows = match &input.after_digest {
            Some(after) => context.query(
                "SELECT image, digest, publication_id, media_type, artifact_type, subject_digest,
                        size, locator_id, storage_generation, config_digest, annotations_json,
                        deleted_at_ms, created_at_ms
                 FROM oci_manifests
                 WHERE image = ? AND digest > ?
                 ORDER BY digest ASC
                 LIMIT ?",
                &[
                    SqlValue::Text(input.image.clone()),
                    SqlValue::Text(after.clone()),
                    SqlValue::Integer(fetch as i64),
                ],
            )?,
            None => context.query(
                "SELECT image, digest, publication_id, media_type, artifact_type, subject_digest,
                        size, locator_id, storage_generation, config_digest, annotations_json,
                        deleted_at_ms, created_at_ms
                 FROM oci_manifests
                 WHERE image = ?
                 ORDER BY digest ASC
                 LIMIT ?",
                &[
                    SqlValue::Text(input.image.clone()),
                    SqlValue::Integer(fetch as i64),
                ],
            )?,
        };
        let mut items = Vec::with_capacity(rows.rows.len().min(limit));
        let mut has_more = false;
        for (idx, row) in rows.rows.into_iter().enumerate() {
            if idx == limit {
                has_more = true;
                break;
            }
            let manifest = decode_manifest(&row)?;
            let tag_rows = context.query(
                "SELECT tag, revision, updated_at_ms
                 FROM oci_tags
                 WHERE image = ? AND digest = ?
                 ORDER BY tag ASC",
                &[
                    SqlValue::Text(input.image.clone()),
                    SqlValue::Text(manifest.digest.clone()),
                ],
            )?;
            let mut tags = Vec::with_capacity(tag_rows.rows.len());
            for tag_row in tag_rows.rows {
                tags.push(TagAliasView {
                    tag: req_text(&tag_row[0])?,
                    revision: req_u64(&tag_row[1])?,
                    updated_at_ms: req_u64(&tag_row[2])?,
                });
            }
            let edges = load_edges(context, &input.image, &manifest.digest)?;
            items.push(VersionSummary {
                manifest,
                tags,
                edges,
            });
        }
        let next_digest = if has_more {
            items.last().map(|item| item.manifest.digest.clone())
        } else {
            None
        };
        Ok(ListVersionsOutput { items, next_digest })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageSummary {
    pub image: String,
    pub manifest_count: u64,
    pub tag_count: u64,
    pub tags: Vec<TagAliasView>,
    pub latest_manifest: Option<ManifestRecord>,
    pub total_size_bytes: u64,
    pub platforms: Vec<String>,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListImageSummariesInput {
    /// Only images whose name contains this text. Image names are lowercase,
    /// so the text matches lowercased.
    pub name_contains: String,
    /// How many matching images, in name order, come before the page.
    pub skip: u64,
    /// The most images the page lists, at most [`PAGE_ROWS`].
    pub limit: usize,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageSummaryPage {
    pub summaries: Vec<ImageSummary>,
    /// Every matching image, on this page or not.
    pub total: u64,
    /// Whether matches follow this page.
    pub more: bool,
}

/// Lists a page of images with a live manifest, in name order.
pub(crate) struct ListImageSummaries;

impl Read for ListImageSummaries {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 39;
    type Input = ListImageSummariesInput;
    type Output = ImageSummaryPage;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let mut page = ImageSummaryPage::default();
        match super::load_metadata(context)? {
            Some(metadata) if !metadata.retired => {}
            _ => return Ok(page),
        }
        let needle = SqlValue::Text(input.name_contains.to_ascii_lowercase());
        let matching = "FROM oci_manifests WHERE deleted_at_ms IS NULL AND instr(image, ?) > 0";
        let total = context.query(
            &format!("SELECT COUNT(DISTINCT image) {matching}"),
            std::slice::from_ref(&needle),
        )?;
        page.total = match total.rows.first() {
            Some(row) => req_u64(&row[0])?,
            None => 0,
        };
        let names = context.query(
            &format!("SELECT DISTINCT image {matching} ORDER BY image LIMIT ? OFFSET ?"),
            &[
                needle,
                SqlValue::Integer(input.limit.clamp(1, PAGE_ROWS) as i64),
                SqlValue::Integer(i64::try_from(input.skip).unwrap_or(i64::MAX)),
            ],
        )?;
        let context: &Transaction<'_> = context;
        page.summaries = fill_page(
            names
                .rows
                .iter()
                .map(|row| image_summary(context, req_text(&row[0])?)),
        )?;
        page.more = input.skip.saturating_add(page.summaries.len() as u64) < page.total;
        Ok(page)
    }
}

/// Totals over a registry's live images, and the images updated last.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageUsage {
    pub image_count: u64,
    pub manifest_count: u64,
    pub tag_count: u64,
    /// Each image's distinct config and layer bytes, summed over images, as
    /// their summaries count them.
    pub total_size_bytes: u64,
    /// Up to four images, most recently updated first.
    pub recent: Vec<ImageSummary>,
}

/// Counts a registry's live images in SQL, so its totals cover every image
/// for one bounded reply.
pub(crate) struct GetImageUsage;

impl Read for GetImageUsage {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 62;
    type Input = ();
    type Output = ImageUsage;

    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<Self::Output> {
        let mut usage = ImageUsage::default();
        match super::load_metadata(context)? {
            Some(metadata) if !metadata.retired => {}
            _ => return Ok(usage),
        }
        let counts = context.query(
            "SELECT
                 (SELECT COUNT(DISTINCT image) FROM oci_manifests WHERE deleted_at_ms IS NULL),
                 (SELECT COUNT(*) FROM oci_manifests WHERE deleted_at_ms IS NULL),
                 (SELECT COUNT(*)
                  FROM oci_tags t
                  JOIN oci_manifests m ON m.image = t.image AND m.digest = t.digest
                  WHERE m.deleted_at_ms IS NULL),
                 (SELECT COALESCE(SUM(size), 0)
                  FROM (
                      SELECT DISTINCT e.image, e.child_digest, e.size
                      FROM oci_manifest_edges e
                      JOIN oci_manifests m ON m.image = e.image AND m.digest = e.parent_digest
                      WHERE m.deleted_at_ms IS NULL AND e.child_kind IN ('config', 'layer')
                  ))",
            &[],
        )?;
        let Some(counts) = counts.rows.first() else {
            return Err(Error::Invalid("image usage counts are missing"));
        };
        usage.image_count = req_u64(&counts[0])?;
        usage.manifest_count = req_u64(&counts[1])?;
        usage.tag_count = req_u64(&counts[2])?;
        usage.total_size_bytes = req_u64(&counts[3])?;
        // An image's update time counts its tag moves, as its summary does.
        let recent = context.query(
            "SELECT image FROM (
                 SELECT image, created_at_ms AS at_ms FROM oci_manifests
                 WHERE deleted_at_ms IS NULL
                 UNION ALL
                 SELECT t.image, t.updated_at_ms
                 FROM oci_tags t
                 JOIN oci_manifests m ON m.image = t.image AND m.digest = t.digest
                 WHERE m.deleted_at_ms IS NULL
             )
             GROUP BY image
             ORDER BY MAX(at_ms) DESC, image
             LIMIT 4",
            &[],
        )?;
        let context: &Transaction<'_> = context;
        usage.recent = fill_page(
            recent
                .rows
                .iter()
                .map(|row| image_summary(context, req_text(&row[0])?)),
        )?;
        Ok(usage)
    }
}

fn image_summary(context: &Transaction<'_>, image: String) -> Result<ImageSummary> {
    let count_rows = context.query(
        "SELECT COUNT(*), COALESCE(MAX(created_at_ms), 0)
         FROM oci_manifests
         WHERE image = ? AND deleted_at_ms IS NULL",
        &[SqlValue::Text(image.clone())],
    )?;
    let (manifest_count, max_manifest_ms) = match count_rows.rows.first() {
        Some(r) => (req_u64(&r[0])?, req_u64(&r[1])?),
        None => (0, 0),
    };
    let latest_rows = context.query(
        "SELECT m.image, m.digest, m.publication_id, m.media_type, m.artifact_type, m.subject_digest,
                m.size, m.locator_id, m.storage_generation, m.config_digest, m.annotations_json,
                m.deleted_at_ms, m.created_at_ms
         FROM oci_manifests m
         WHERE m.image = ? AND m.deleted_at_ms IS NULL
         ORDER BY
           (m.subject_digest IS NULL) DESC,
           EXISTS (SELECT 1 FROM oci_tags t WHERE t.image = m.image AND t.digest = m.digest) DESC,
           m.created_at_ms DESC,
           m.digest ASC
         LIMIT 1",
        &[SqlValue::Text(image.clone())],
    )?;
    let latest_manifest = latest_rows
        .rows
        .first()
        .map(|r| decode_manifest(r))
        .transpose()?;
    let tag_count_rows = context.query(
        "SELECT COUNT(*)
         FROM oci_tags t
         JOIN oci_manifests m ON m.image = t.image AND m.digest = t.digest
         WHERE t.image = ? AND m.deleted_at_ms IS NULL",
        &[SqlValue::Text(image.clone())],
    )?;
    let tag_count = tag_count_rows
        .rows
        .first()
        .map(|r| req_u64(&r[0]))
        .transpose()?
        .unwrap_or(0);
    let tag_rows = context.query(
        "SELECT t.tag, t.revision, t.updated_at_ms
         FROM oci_tags t
         JOIN oci_manifests m ON m.image = t.image AND m.digest = t.digest
         WHERE t.image = ? AND m.deleted_at_ms IS NULL
         ORDER BY t.updated_at_ms DESC, t.tag ASC
         LIMIT 24",
        &[SqlValue::Text(image.clone())],
    )?;
    let tags: Vec<TagAliasView> = tag_rows
        .rows
        .iter()
        .map(|r| {
            Ok(TagAliasView {
                tag: req_text(&r[0])?,
                revision: req_u64(&r[1])?,
                updated_at_ms: req_u64(&r[2])?,
            })
        })
        .collect::<Result<_>>()?;
    let size_rows = context.query(
        "SELECT COALESCE(SUM(size), 0)
         FROM (
             SELECT DISTINCT e.child_digest, e.size
             FROM oci_manifest_edges e
             JOIN oci_manifests m ON m.image = e.image AND m.digest = e.parent_digest
             WHERE e.image = ?
               AND m.deleted_at_ms IS NULL
               AND e.child_kind IN ('config', 'layer')
         )",
        &[SqlValue::Text(image.clone())],
    )?;
    let total_size_bytes = size_rows
        .rows
        .first()
        .map(|r| req_u64(&r[0]))
        .transpose()?
        .unwrap_or(0);
    let mut platforms = Vec::new();
    let mut seen_platforms = HashSet::new();
    if let Some(latest) = &latest_manifest {
        for edge in load_edges(context, &image, &latest.digest)? {
            if edge.child_kind == ChildKind::Manifest
                && let Some(raw_platform) = edge.platform_json.as_deref()
                && let Some(label) = format_platform_label(raw_platform)
                && seen_platforms.insert(label.clone())
            {
                platforms.push(label);
            }
        }
    }
    platforms.sort();
    let updated_at_ms = tags
        .iter()
        .map(|tag| tag.updated_at_ms)
        .max()
        .unwrap_or(0)
        .max(max_manifest_ms);
    Ok(ImageSummary {
        image,
        manifest_count,
        tag_count,
        tags,
        latest_manifest,
        total_size_bytes,
        platforms,
        updated_at_ms,
    })
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetManifestInspectionMetaInput {
    pub image: String,
    pub reference: String,
    #[serde(default)]
    pub include_deleted: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChildManifestMeta {
    pub digest: String,
    pub media_type: String,
    pub size: u64,
    pub platform_json: Option<String>,
    pub manifest: Option<ManifestRecord>,
    pub edges: Vec<ManifestEdgeInput>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TagHistoryEntry {
    pub id: u64,
    pub tag: String,
    pub previous_digest: Option<String>,
    pub new_digest: Option<String>,
    pub actor: String,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManifestInspectionMeta {
    pub manifest: ManifestRecord,
    pub resolved_tag: Option<String>,
    pub tags: Vec<TagAliasView>,
    pub edges: Vec<ManifestEdgeInput>,
    pub child_manifests: Vec<ChildManifestMeta>,
    pub referrers: Vec<ManifestRecord>,
    pub tag_history: Vec<TagHistoryEntry>,
    pub blobs: Vec<BlobRecord>,
}

pub(crate) struct GetManifestInspectionMeta;

impl Read for GetManifestInspectionMeta {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 40;
    type Input = GetManifestInspectionMetaInput;
    type Output = Option<ManifestInspectionMeta>;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(None);
        };
        if metadata.retired {
            return Ok(None);
        }
        let (manifest, resolved_tag) = if input.reference.starts_with("sha256:") {
            let Some(record) = load_manifest_by_digest(
                context,
                &input.image,
                &input.reference,
                input.include_deleted,
            )?
            else {
                return Ok(None);
            };
            (record, None)
        } else {
            let rows = context.query(
                "SELECT digest FROM oci_tags WHERE image = ? AND tag = ?",
                &[
                    SqlValue::Text(input.image.clone()),
                    SqlValue::Text(input.reference.clone()),
                ],
            )?;
            let Some(row) = rows.rows.first() else {
                return Ok(None);
            };
            let digest = req_text(&row[0])?;
            let Some(record) =
                load_manifest_by_digest(context, &input.image, &digest, input.include_deleted)?
            else {
                return Ok(None);
            };
            (record, Some(input.reference))
        };

        let tag_rows = context.query(
            "SELECT tag, revision, updated_at_ms
             FROM oci_tags
             WHERE image = ? AND digest = ?
             ORDER BY tag ASC",
            &[
                SqlValue::Text(input.image.clone()),
                SqlValue::Text(manifest.digest.clone()),
            ],
        )?;
        let tags: Vec<TagAliasView> = tag_rows
            .rows
            .iter()
            .map(|row| {
                Ok(TagAliasView {
                    tag: req_text(&row[0])?,
                    revision: req_u64(&row[1])?,
                    updated_at_ms: req_u64(&row[2])?,
                })
            })
            .collect::<Result<_>>()?;

        let edges = load_edges(context, &input.image, &manifest.digest)?;
        let mut child_manifests = Vec::new();
        let mut blob_digests = HashSet::new();
        for edge in &edges {
            match edge.child_kind {
                ChildKind::Config | ChildKind::Layer => {
                    blob_digests.insert(edge.child_digest.clone());
                }
                ChildKind::Manifest => {
                    let child_record = load_manifest_by_digest(
                        context,
                        &input.image,
                        &edge.child_digest,
                        input.include_deleted,
                    )?;
                    let child_edges = if child_record.is_some() {
                        load_edges(context, &input.image, &edge.child_digest)?
                    } else {
                        Vec::new()
                    };
                    for child_edge in &child_edges {
                        if matches!(child_edge.child_kind, ChildKind::Config | ChildKind::Layer) {
                            blob_digests.insert(child_edge.child_digest.clone());
                        }
                    }
                    child_manifests.push(ChildManifestMeta {
                        digest: edge.child_digest.clone(),
                        media_type: edge.media_type.clone(),
                        size: edge.size,
                        platform_json: edge.platform_json.clone(),
                        manifest: child_record,
                        edges: child_edges,
                    });
                }
            }
        }

        let referrer_rows = context.query(
            "SELECT image, digest, publication_id, media_type, artifact_type, subject_digest,
                    size, locator_id, storage_generation, config_digest, annotations_json,
                    deleted_at_ms, created_at_ms
             FROM oci_manifests
             WHERE image = ? AND subject_digest = ? AND deleted_at_ms IS NULL
             ORDER BY digest ASC
             LIMIT 200",
            &[
                SqlValue::Text(input.image.clone()),
                SqlValue::Text(manifest.digest.clone()),
            ],
        )?;
        let referrers: Vec<ManifestRecord> = referrer_rows
            .rows
            .iter()
            .map(|row| decode_manifest(row))
            .collect::<Result<_>>()?;

        let history_rows = context.query(
            "SELECT id, tag, previous_digest, new_digest, actor, created_at_ms
             FROM oci_tag_history
             WHERE image = ?
             ORDER BY id DESC
             LIMIT 40",
            &[SqlValue::Text(input.image.clone())],
        )?;
        let tag_history: Vec<TagHistoryEntry> = history_rows
            .rows
            .iter()
            .map(|row| {
                Ok(TagHistoryEntry {
                    id: req_u64(&row[0])?,
                    tag: req_text(&row[1])?,
                    previous_digest: opt_text(&row[2])?,
                    new_digest: opt_text(&row[3])?,
                    actor: req_text(&row[4])?,
                    created_at_ms: req_u64(&row[5])?,
                })
            })
            .collect::<Result<_>>()?;

        let mut blobs = Vec::with_capacity(blob_digests.len());
        let mut sorted_digests: Vec<String> = blob_digests.into_iter().collect();
        sorted_digests.sort();
        for digest in sorted_digests {
            if let Some(blob) = load_repo_blob(context, &input.image, &digest)? {
                blobs.push(blob);
            }
        }

        Ok(Some(ManifestInspectionMeta {
            manifest,
            resolved_tag,
            tags,
            edges,
            child_manifests,
            referrers,
            tag_history,
            blobs,
        }))
    }
}

fn format_platform_label(platform_json: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(platform_json).ok()?;
    let os = parsed
        .get("os")
        .and_then(|value| value.as_str())
        .unwrap_or("unknown");
    let arch = parsed
        .get("architecture")
        .and_then(|value| value.as_str())
        .unwrap_or("unknown");
    if os == "unknown" && arch == "unknown" {
        return None;
    }
    let variant = parsed.get("variant").and_then(|value| value.as_str());
    Some(match variant {
        Some(v) if !v.is_empty() => format!("{os}/{arch}/{v}"),
        _ => format!("{os}/{arch}"),
    })
}

fn upsert_tag(
    context: &Transaction<'_>,
    image: &str,
    tag: &str,
    digest: &str,
    actor: &str,
    now_ms: u64,
) -> Result<u64> {
    let existing = context.query(
        "SELECT digest, revision FROM oci_tags WHERE image = ? AND tag = ?",
        &[
            SqlValue::Text(image.to_owned()),
            SqlValue::Text(tag.to_owned()),
        ],
    )?;
    let (prev_digest, new_rev) = match existing.rows.first() {
        Some(row) => (Some(req_text(&row[0])?), req_u64(&row[1])? + 1),
        None => (None, 1),
    };
    context.query(
        "INSERT INTO oci_tags(image, tag, digest, revision, updated_by, updated_at_ms)
         VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT(image, tag) DO UPDATE SET
             digest = excluded.digest,
             revision = excluded.revision,
             updated_by = excluded.updated_by,
             updated_at_ms = excluded.updated_at_ms",
        &[
            SqlValue::Text(image.to_owned()),
            SqlValue::Text(tag.to_owned()),
            SqlValue::Text(digest.to_owned()),
            SqlValue::Integer(new_rev as i64),
            SqlValue::Text(actor.to_owned()),
            SqlValue::Integer(now_ms as i64),
        ],
    )?;
    context.query(
        "INSERT INTO oci_tag_history(image, tag, previous_digest, new_digest, actor, created_at_ms)
         VALUES (?, ?, ?, ?, ?, ?)",
        &[
            SqlValue::Text(image.to_owned()),
            SqlValue::Text(tag.to_owned()),
            opt_sql_text(prev_digest),
            SqlValue::Text(digest.to_owned()),
            SqlValue::Text(actor.to_owned()),
            SqlValue::Integer(now_ms as i64),
        ],
    )?;
    Ok(new_rev)
}

fn load_manifest_by_digest(
    context: &Transaction<'_>,
    image: &str,
    digest: &str,
    include_deleted: bool,
) -> Result<Option<ManifestRecord>> {
    let sql = if include_deleted {
        "SELECT image, digest, publication_id, media_type, artifact_type, subject_digest,
                size, locator_id, storage_generation, config_digest, annotations_json,
                deleted_at_ms, created_at_ms
         FROM oci_manifests WHERE image = ? AND digest = ?"
    } else {
        "SELECT image, digest, publication_id, media_type, artifact_type, subject_digest,
                size, locator_id, storage_generation, config_digest, annotations_json,
                deleted_at_ms, created_at_ms
         FROM oci_manifests WHERE image = ? AND digest = ? AND deleted_at_ms IS NULL"
    };
    let rows = context.query(
        sql,
        &[
            SqlValue::Text(image.to_owned()),
            SqlValue::Text(digest.to_owned()),
        ],
    )?;
    rows.rows
        .first()
        .map(|row| decode_manifest(row))
        .transpose()
}

fn load_edges(
    context: &Transaction<'_>,
    image: &str,
    parent_digest: &str,
) -> Result<Vec<ManifestEdgeInput>> {
    let rows = context.query(
        "SELECT child_kind, child_digest, media_type, size, platform_json
         FROM oci_manifest_edges
         WHERE image = ? AND parent_digest = ?
         ORDER BY child_kind ASC, child_digest ASC",
        &[
            SqlValue::Text(image.to_owned()),
            SqlValue::Text(parent_digest.to_owned()),
        ],
    )?;
    rows.rows
        .iter()
        .map(|row| {
            let [kind, digest, media_type, size, platform_json] = row.as_slice() else {
                return Err(Error::Invalid("manifest edge row is invalid"));
            };
            Ok(ManifestEdgeInput {
                child_kind: ChildKind::parse(&req_text(kind)?)?,
                child_digest: req_text(digest)?,
                media_type: req_text(media_type)?,
                size: req_u64(size)?,
                platform_json: opt_text(platform_json)?,
            })
        })
        .collect()
}

fn decode_manifest(row: &[SqlValue]) -> Result<ManifestRecord> {
    let [
        image,
        digest,
        publication_id,
        media_type,
        artifact_type,
        subject_digest,
        size,
        locator_id,
        storage_generation,
        config_digest,
        annotations_json,
        deleted_at_ms,
        created_at_ms,
    ] = row
    else {
        return Err(Error::Invalid("manifest row is invalid"));
    };
    Ok(ManifestRecord {
        image: req_text(image)?,
        digest: req_text(digest)?,
        publication_id: req_uuid(publication_id)?,
        media_type: req_text(media_type)?,
        artifact_type: opt_text(artifact_type)?,
        subject_digest: opt_text(subject_digest)?,
        size: req_u64(size)?,
        locator_id: req_uuid(locator_id)?,
        storage_generation: req_u64(storage_generation)?,
        config_digest: opt_text(config_digest)?,
        annotations_json: opt_text(annotations_json)?,
        deleted_at_ms: opt_u64(deleted_at_ms)?,
        created_at_ms: req_u64(created_at_ms)?,
    })
}

fn opt_sql_text(value: Option<String>) -> SqlValue {
    match value {
        Some(value) => SqlValue::Text(value),
        None => SqlValue::Null,
    }
}
