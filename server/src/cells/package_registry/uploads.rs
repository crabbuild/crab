use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    CLASS, advance,
    blobs::{BlobRecord, BlobStorageKind, upsert_registry_blob},
    now_u64, opt_text, record_event, req_text, req_u64, req_uuid, require_writable_metadata,
};
use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, SqlValue, Transaction},
};

const UPLOAD_TTL_MS: u64 = 24 * 60 * 60 * 1000;
const EXPIRY_BATCH: i64 = 4;
pub(crate) const DELETE_BATCH: usize = 64;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UploadState {
    Active,
    Completed,
    Cancelled,
}

impl UploadState {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "active" => Ok(Self::Active),
            "completed" => Ok(Self::Completed),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(Error::Invalid("upload state is invalid")),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct UploadPartRecord {
    pub part_seq: u64,
    pub start_offset: u64,
    pub length: u64,
    pub object_key: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct UploadRecord {
    pub upload_id: Uuid,
    pub image: String,
    pub storage_generation: u64,
    pub committed_offset: u64,
    pub part_count: u64,
    pub revision: u64,
    pub actor: String,
    pub policy_revision: u64,
    pub state: UploadState,
    pub final_digest: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub expires_at_ms: u64,
    pub parts: Vec<UploadPartRecord>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StartUploadInput {
    pub upload_id: Uuid,
    pub image: String,
    pub actor: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct StartedUpload {
    pub upload: UploadRecord,
    /// Parts of expired sessions this start closed, for the caller to delete.
    pub expired_part_keys: Vec<String>,
}

pub(crate) struct StartUpload;

impl Mutation for StartUpload {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 20;
    type Input = StartUploadInput;
    type Output = StartedUpload;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let metadata = require_writable_metadata(context)?;
        super::tokens::require_writer(context, metadata.short_lived_writers, &input.actor)?;
        if input.upload_id.is_nil() || input.image.is_empty() {
            return Err(Error::Invalid("invalid upload initiation input"));
        }
        if let Some(existing) = load_upload(context, input.upload_id)? {
            if existing.image == input.image && existing.actor == input.actor {
                return Ok(MutationResult::Success(StartedUpload {
                    upload: existing,
                    expired_part_keys: Vec::new(),
                }));
            }
            return Err(Error::RequestConflict);
        }
        let now = now_u64(context.now_ms())?;
        let expired_part_keys = close_expired_uploads(context, now)?;
        let expires_at_ms = now.saturating_add(UPLOAD_TTL_MS);
        context.query(
            "INSERT INTO oci_uploads
             (upload_id, image, storage_generation, committed_offset, part_count, revision,
              actor, policy_revision, state, final_digest, created_at_ms, updated_at_ms, expires_at_ms)
             VALUES (?, ?, ?, 0, 0, 1, ?, ?, 'active', NULL, ?, ?, ?)",
            &[
                SqlValue::Blob(input.upload_id.as_bytes().to_vec()),
                SqlValue::Text(input.image),
                SqlValue::Integer(metadata.storage_generation as i64),
                SqlValue::Text(input.actor),
                SqlValue::Integer(metadata.policy_revision as i64),
                SqlValue::Integer(now as i64),
                SqlValue::Integer(now as i64),
                SqlValue::Integer(expires_at_ms as i64),
            ],
        )?;
        advance(context)?;
        let upload =
            load_upload(context, input.upload_id)?.ok_or(Error::Invalid("upload missing"))?;
        Ok(MutationResult::Success(StartedUpload {
            upload,
            expired_part_keys,
        }))
    }
}

/// Cancels a bounded batch of expired sessions and returns their part keys.
/// Append and complete already refuse expired sessions, so this only gives
/// back the storage that abandoned pushes left behind.
fn close_expired_uploads(context: &Transaction<'_>, now: u64) -> Result<Vec<String>> {
    let expired = context.query(
        "SELECT upload_id FROM oci_uploads
         WHERE state = 'active' AND expires_at_ms <= ?
         ORDER BY expires_at_ms
         LIMIT ?",
        &[
            SqlValue::Integer(now as i64),
            SqlValue::Integer(EXPIRY_BATCH),
        ],
    )?;
    let mut keys = Vec::new();
    for row in expired.rows {
        let upload_id = SqlValue::Blob(req_uuid(&row[0])?.as_bytes().to_vec());
        // Cap the metadata transaction as well as provider deletes. An
        // expired session cannot accept writes while its remaining parts
        // wait for a later pass.
        let parts = context.query(
            "DELETE FROM oci_upload_parts WHERE upload_id = ?1 AND part_seq IN (
                 SELECT part_seq FROM oci_upload_parts WHERE upload_id = ?1 ORDER BY part_seq LIMIT ?2
             ) RETURNING object_key",
            &[upload_id.clone(), SqlValue::Integer((DELETE_BATCH - keys.len()) as i64)],
        )?;
        for part in parts.rows {
            keys.push(req_text(&part[0])?);
        }
        if keys.len() == DELETE_BATCH
            && !context
                .query(
                    "SELECT 1 FROM oci_upload_parts WHERE upload_id = ? LIMIT 1",
                    std::slice::from_ref(&upload_id),
                )?
                .rows
                .is_empty()
        {
            break;
        }
        context.query(
            "UPDATE oci_uploads
             SET state = 'cancelled', revision = revision + 1, updated_at_ms = ?
             WHERE upload_id = ?",
            &[SqlValue::Integer(now as i64), upload_id],
        )?;
    }
    Ok(keys)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetUploadInput {
    pub upload_id: Uuid,
    pub image: String,
}

pub(crate) struct GetUpload;

impl Read for GetUpload {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 21;
    type Input = GetUploadInput;
    type Output = Option<UploadRecord>;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let _ = super::require_active_metadata(context)?;
        let Some(upload) = load_upload(context, input.upload_id)? else {
            return Ok(None);
        };
        if upload.image != input.image
            || (upload.state == UploadState::Active
                && now_u64(context.now_ms())? >= upload.expires_at_ms)
        {
            return Ok(None);
        }
        Ok(Some(upload))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AppendUploadPartInput {
    pub upload_id: Uuid,
    pub image: String,
    pub expected_offset: u64,
    pub length: u64,
    pub object_key: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum AppendPartOutcome {
    Appended(UploadRecord),
    NotFound,
    Closed,
    OffsetMismatch { committed_offset: u64 },
}

pub(crate) struct AppendUploadPart;

impl Mutation for AppendUploadPart {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 22;
    type Input = AppendUploadPartInput;
    type Output = AppendPartOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let metadata = require_writable_metadata(context)?;
        let Some(upload) = load_upload(context, input.upload_id)? else {
            return Ok(MutationResult::Rejected(AppendPartOutcome::NotFound));
        };
        if upload.image != input.image {
            return Ok(MutationResult::Rejected(AppendPartOutcome::NotFound));
        }
        super::tokens::require_writer(context, metadata.short_lived_writers, &upload.actor)?;
        let now = now_u64(context.now_ms())?;
        if upload.state != UploadState::Active || now >= upload.expires_at_ms {
            return Ok(MutationResult::Rejected(AppendPartOutcome::Closed));
        }
        if upload.committed_offset != input.expected_offset {
            return Ok(MutationResult::Rejected(
                AppendPartOutcome::OffsetMismatch {
                    committed_offset: upload.committed_offset,
                },
            ));
        }
        let next_offset = upload
            .committed_offset
            .checked_add(input.length)
            .ok_or(Error::Invalid("upload offset overflowed"))?;
        let next_parts = upload
            .part_count
            .checked_add(1)
            .ok_or(Error::Invalid("upload part count overflowed"))?;
        let next_rev = upload
            .revision
            .checked_add(1)
            .ok_or(Error::Invalid("upload revision overflowed"))?;
        context.query(
            "INSERT INTO oci_upload_parts
             (upload_id, part_seq, start_offset, length, object_key, sha256)
             VALUES (?, ?, ?, ?, ?, ?)",
            &[
                SqlValue::Blob(input.upload_id.as_bytes().to_vec()),
                SqlValue::Integer(upload.part_count as i64),
                SqlValue::Integer(input.expected_offset as i64),
                SqlValue::Integer(input.length as i64),
                SqlValue::Text(input.object_key),
                SqlValue::Text(input.sha256),
            ],
        )?;
        context.query(
            "UPDATE oci_uploads
             SET committed_offset = ?, part_count = ?, revision = ?, updated_at_ms = ?
             WHERE upload_id = ? AND revision = ?",
            &[
                SqlValue::Integer(next_offset as i64),
                SqlValue::Integer(next_parts as i64),
                SqlValue::Integer(next_rev as i64),
                SqlValue::Integer(now as i64),
                SqlValue::Blob(input.upload_id.as_bytes().to_vec()),
                SqlValue::Integer(upload.revision as i64),
            ],
        )?;
        advance(context)?;
        let updated =
            load_upload(context, input.upload_id)?.ok_or(Error::Invalid("upload missing"))?;
        Ok(MutationResult::Success(AppendPartOutcome::Appended(
            updated,
        )))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CompleteUploadInput {
    pub expected_revision: u64,
    pub upload_id: Uuid,
    pub image: String,
    pub digest: String,
    pub size: u64,
    pub locator_id: Uuid,
    #[serde(default)]
    pub storage_kind: BlobStorageKind,
    pub actor: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum CompleteUploadOutcome {
    Completed {
        blob: BlobRecord,
        part_object_keys: Vec<String>,
        reused_existing_blob: bool,
    },
    NotFound,
    Closed,
    Changed {
        committed_offset: u64,
    },
}

pub(crate) struct CompleteUpload;

impl Mutation for CompleteUpload {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 23;
    type Input = CompleteUploadInput;
    type Output = CompleteUploadOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let metadata = require_writable_metadata(context)?;
        super::tokens::require_writer(context, metadata.short_lived_writers, &input.actor)?;
        let Some(upload) = load_upload(context, input.upload_id)? else {
            return Ok(MutationResult::Rejected(CompleteUploadOutcome::NotFound));
        };
        if upload.image != input.image || upload.actor != input.actor {
            return Ok(MutationResult::Rejected(CompleteUploadOutcome::NotFound));
        }
        if upload.state == UploadState::Completed
            && upload.final_digest.as_deref() == Some(input.digest.as_str())
        {
            let existing = super::blobs::load_repo_blob(context, &input.image, &input.digest)?
                .ok_or(Error::Invalid("completed upload blob missing"))?;
            return Ok(MutationResult::Success(CompleteUploadOutcome::Completed {
                blob: existing,
                part_object_keys: Vec::new(),
                reused_existing_blob: true,
            }));
        }
        let now = now_u64(context.now_ms())?;
        if upload.state != UploadState::Active || now >= upload.expires_at_ms {
            return Ok(MutationResult::Rejected(CompleteUploadOutcome::Closed));
        }
        // A PATCH can land while the final PUT is assembling its snapshot.
        // Never consume a part that was absent from the verified stream.
        if input.expected_revision != upload.revision {
            return Ok(MutationResult::Rejected(CompleteUploadOutcome::Changed {
                committed_offset: upload.committed_offset,
            }));
        }
        let (blob, reused) = upsert_registry_blob(
            context,
            &input.digest,
            input.size,
            input.locator_id,
            &metadata,
            input.storage_kind,
            now,
        )?;
        context.query(
            "INSERT INTO oci_repo_blobs(image, digest, mounted_from, created_at_ms)
             VALUES (?, ?, NULL, ?)
             ON CONFLICT(image, digest) DO NOTHING",
            &[
                SqlValue::Text(input.image.clone()),
                SqlValue::Text(input.digest.clone()),
                SqlValue::Integer(now as i64),
            ],
        )?;
        let part_object_keys = upload
            .parts
            .into_iter()
            .map(|part| part.object_key)
            .collect();
        context.query(
            "DELETE FROM oci_upload_parts WHERE upload_id = ?",
            &[SqlValue::Blob(input.upload_id.as_bytes().to_vec())],
        )?;
        context.query(
            "UPDATE oci_uploads
             SET state = 'completed', final_digest = ?, committed_offset = ?,
                 revision = revision + 1, updated_at_ms = ?
             WHERE upload_id = ?",
            &[
                SqlValue::Text(input.digest.clone()),
                SqlValue::Integer(input.size as i64),
                SqlValue::Integer(now as i64),
                SqlValue::Blob(input.upload_id.as_bytes().to_vec()),
            ],
        )?;
        record_event(
            context,
            "blob.committed",
            &input.actor,
            serde_json::json!({
                "image": input.image,
                "digest": input.digest,
                "size": input.size,
            }),
        )?;
        advance(context)?;
        Ok(MutationResult::Success(CompleteUploadOutcome::Completed {
            blob,
            part_object_keys,
            reused_existing_blob: reused,
        }))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CancelUploadInput {
    pub actor: String,
    pub upload_id: Uuid,
    pub image: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum CancelUploadOutcome {
    Cancelled { part_object_keys: Vec<String> },
    NotFound,
}

pub(crate) struct CancelUpload;

impl Mutation for CancelUpload {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 24;
    type Input = CancelUploadInput;
    type Output = CancelUploadOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let metadata = require_writable_metadata(context)?;
        let Some(upload) = load_upload(context, input.upload_id)? else {
            return Ok(MutationResult::Rejected(CancelUploadOutcome::NotFound));
        };
        if upload.image != input.image
            || upload.actor != input.actor
            || upload.state != UploadState::Active
        {
            return Ok(MutationResult::Rejected(CancelUploadOutcome::NotFound));
        }
        super::tokens::require_writer(context, metadata.short_lived_writers, &input.actor)?;
        let now = now_u64(context.now_ms())?;
        let part_object_keys = upload
            .parts
            .into_iter()
            .map(|part| part.object_key)
            .collect();
        context.query(
            "DELETE FROM oci_upload_parts WHERE upload_id = ?",
            &[SqlValue::Blob(input.upload_id.as_bytes().to_vec())],
        )?;
        context.query(
            "UPDATE oci_uploads
             SET state = 'cancelled', revision = revision + 1, updated_at_ms = ?
             WHERE upload_id = ?",
            &[
                SqlValue::Integer(now as i64),
                SqlValue::Blob(input.upload_id.as_bytes().to_vec()),
            ],
        )?;
        advance(context)?;
        Ok(MutationResult::Success(CancelUploadOutcome::Cancelled {
            part_object_keys,
        }))
    }
}

pub(super) fn load_upload(
    context: &Transaction<'_>,
    upload_id: Uuid,
) -> Result<Option<UploadRecord>> {
    let rows = context.query(
        "SELECT upload_id, image, storage_generation, committed_offset, part_count, revision,
                actor, policy_revision, state, final_digest, created_at_ms, updated_at_ms, expires_at_ms
         FROM oci_uploads
         WHERE upload_id = ?",
        &[SqlValue::Blob(upload_id.as_bytes().to_vec())],
    )?;
    let Some(row) = rows.rows.first() else {
        return Ok(None);
    };
    let [
        upload_id_val,
        image,
        storage_generation,
        committed_offset,
        part_count,
        revision,
        actor,
        policy_revision,
        state,
        final_digest,
        created_at_ms,
        updated_at_ms,
        expires_at_ms,
    ] = row.as_slice()
    else {
        return Err(Error::Invalid("upload row is invalid"));
    };
    let part_rows = context.query(
        "SELECT part_seq, start_offset, length, object_key, sha256
         FROM oci_upload_parts
         WHERE upload_id = ?
         ORDER BY part_seq ASC",
        &[SqlValue::Blob(upload_id.as_bytes().to_vec())],
    )?;
    let mut parts = Vec::with_capacity(part_rows.rows.len());
    for part in part_rows.rows {
        let [part_seq, start_offset, length, object_key, sha256] = part.as_slice() else {
            return Err(Error::Invalid("upload part row is invalid"));
        };
        parts.push(UploadPartRecord {
            part_seq: req_u64(part_seq)?,
            start_offset: req_u64(start_offset)?,
            length: req_u64(length)?,
            object_key: req_text(object_key)?,
            sha256: req_text(sha256)?,
        });
    }
    Ok(Some(UploadRecord {
        upload_id: req_uuid(upload_id_val)?,
        image: req_text(image)?,
        storage_generation: req_u64(storage_generation)?,
        committed_offset: req_u64(committed_offset)?,
        part_count: req_u64(part_count)?,
        revision: req_u64(revision)?,
        actor: req_text(actor)?,
        policy_revision: req_u64(policy_revision)?,
        state: UploadState::parse(&req_text(state)?)?,
        final_digest: opt_text(final_digest)?,
        created_at_ms: req_u64(created_at_ms)?,
        updated_at_ms: req_u64(updated_at_ms)?,
        expires_at_ms: req_u64(expires_at_ms)?,
        parts,
    }))
}

pub(super) fn cleanup_due(context: &Transaction<'_>) -> Result<bool> {
    let rows = context.query(
        "SELECT 1 FROM oci_pending_deletes UNION ALL
         SELECT 1 FROM oci_uploads WHERE state = 'active' AND expires_at_ms <= ? LIMIT 1",
        &[SqlValue::Integer(context.now_ms())],
    )?;
    Ok(!rows.rows.is_empty())
}

pub(crate) struct ReapUploads;

impl Mutation for ReapUploads {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 28;
    type Input = ();
    type Output = Vec<String>;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<MutationResult<Self::Output>> {
        require_writable_metadata(context)?;
        close_expired_uploads(context, now_u64(context.now_ms())?)?;
        let rows = context.query(
            "SELECT object_key FROM oci_pending_deletes ORDER BY object_key LIMIT ?",
            &[SqlValue::Integer(DELETE_BATCH as i64)],
        )?;
        let keys = rows
            .rows
            .iter()
            .map(|row| req_text(&row[0]))
            .collect::<Result<_>>()?;
        advance(context)?;
        Ok(MutationResult::Success(keys))
    }
}

pub(crate) struct AckPartDeletes;

impl Mutation for AckPartDeletes {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 29;
    type Input = Vec<String>;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, keys: Self::Input) -> Result<MutationResult<()>> {
        if keys.len() > DELETE_BATCH {
            return Err(Error::Invalid("too many upload cleanup acknowledgments"));
        }
        for key in keys {
            context.query(
                "DELETE FROM oci_pending_deletes WHERE object_key = ?",
                &[SqlValue::Text(key)],
            )?;
        }
        advance(context)?;
        Ok(MutationResult::Success(()))
    }
}
