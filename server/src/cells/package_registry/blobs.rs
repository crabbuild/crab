use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    CLASS, advance, now_u64, record_event, req_text, req_u64, req_uuid, require_writable_metadata,
};
use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, SqlValue, Transaction},
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BlobStorageKind {
    #[default]
    Whole,
    Xet,
}

impl BlobStorageKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Whole => "whole",
            Self::Xet => "xet",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self> {
        match value {
            "whole" => Ok(Self::Whole),
            "xet" => Ok(Self::Xet),
            _ => Err(Error::Invalid("unknown blob storage_kind")),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct BlobRecord {
    pub digest: String,
    pub size: u64,
    pub locator_id: Uuid,
    pub storage_generation: u64,
    pub storage_kind: BlobStorageKind,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommitDirectBlobInput {
    pub image: String,
    pub digest: String,
    pub size: u64,
    pub locator_id: Uuid,
    #[serde(default)]
    pub storage_kind: BlobStorageKind,
    pub actor: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommitDirectBlobOutput {
    pub blob: BlobRecord,
    pub reused_existing_blob: bool,
}

pub(crate) struct CommitDirectBlob;

impl Mutation for CommitDirectBlob {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 25;
    type Input = CommitDirectBlobInput;
    type Output = CommitDirectBlobOutput;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let metadata = require_writable_metadata(context)?;
        super::tokens::require_writer(context, metadata.short_lived_writers, &input.actor)?;
        if input.image.is_empty() || input.digest.is_empty() || input.locator_id.is_nil() {
            return Err(Error::Invalid("invalid direct blob commit input"));
        }
        let now = now_u64(context.now_ms())?;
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
        Ok(MutationResult::Success(CommitDirectBlobOutput {
            blob,
            reused_existing_blob: reused,
        }))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MountBlobInput {
    pub source_image: String,
    pub target_image: String,
    pub digest: String,
    pub actor: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum MountBlobOutcome {
    Mounted(BlobRecord),
    NotFound,
}

pub(crate) struct MountBlob;

impl Mutation for MountBlob {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 26;
    type Input = MountBlobInput;
    type Output = MountBlobOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let metadata = require_writable_metadata(context)?;
        super::tokens::require_writer(context, metadata.short_lived_writers, &input.actor)?;
        let Some(blob) = load_repo_blob(context, &input.source_image, &input.digest)? else {
            return Ok(MutationResult::Rejected(MountBlobOutcome::NotFound));
        };
        let now = now_u64(context.now_ms())?;
        context.query(
            "INSERT INTO oci_repo_blobs(image, digest, mounted_from, created_at_ms)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(image, digest) DO NOTHING",
            &[
                SqlValue::Text(input.target_image.clone()),
                SqlValue::Text(input.digest.clone()),
                SqlValue::Text(input.source_image.clone()),
                SqlValue::Integer(now as i64),
            ],
        )?;
        record_event(
            context,
            "blob.mounted",
            &input.actor,
            serde_json::json!({
                "source_image": input.source_image,
                "target_image": input.target_image,
                "digest": input.digest,
            }),
        )?;
        advance(context)?;
        Ok(MutationResult::Success(MountBlobOutcome::Mounted(blob)))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetRepoBlobInput {
    pub image: String,
    pub digest: String,
}

pub(crate) struct GetRepoBlob;

impl Read for GetRepoBlob {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 27;
    type Input = GetRepoBlobInput;
    type Output = Option<BlobRecord>;

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        let Some(metadata) = super::load_metadata(context)? else {
            return Ok(None);
        };
        if metadata.retired {
            return Ok(None);
        }
        load_repo_blob(context, &input.image, &input.digest)
    }
}

pub(super) fn upsert_registry_blob(
    context: &Transaction<'_>,
    digest: &str,
    size: u64,
    locator_id: Uuid,
    metadata: &super::RegistryRecord,
    storage_kind: BlobStorageKind,
    now_ms: u64,
) -> Result<(BlobRecord, bool)> {
    if let Some(existing) = load_blob(context, digest)? {
        if existing.size != size {
            return Err(Error::Invalid(
                "blob digest already exists with a different size",
            ));
        }
        return Ok((existing, true));
    }
    metadata.check_capacity(size)?;
    context.query(
        "INSERT INTO registry_blobs(digest, size, locator_id, storage_generation, storage_kind, created_at_ms)
         VALUES (?, ?, ?, ?, ?, ?)",
        &[
            SqlValue::Text(digest.to_owned()),
            SqlValue::Integer(size as i64),
            SqlValue::Blob(locator_id.as_bytes().to_vec()),
            SqlValue::Integer(metadata.storage_generation as i64),
            SqlValue::Text(storage_kind.as_str().to_owned()),
            SqlValue::Integer(now_ms as i64),
        ],
    )?;
    let record = load_blob(context, digest)?.ok_or(Error::Invalid("inserted blob missing"))?;
    Ok((record, false))
}

pub(super) fn load_blob(context: &Transaction<'_>, digest: &str) -> Result<Option<BlobRecord>> {
    let rows = context.query(
        "SELECT digest, size, locator_id, storage_generation, storage_kind, created_at_ms
         FROM registry_blobs
         WHERE digest = ?",
        &[SqlValue::Text(digest.to_owned())],
    )?;
    rows.rows.first().map(|row| decode_blob(row)).transpose()
}

pub(super) fn load_repo_blob(
    context: &Transaction<'_>,
    image: &str,
    digest: &str,
) -> Result<Option<BlobRecord>> {
    let rows = context.query(
        "SELECT b.digest, b.size, b.locator_id, b.storage_generation, b.storage_kind, b.created_at_ms
         FROM oci_repo_blobs r
         JOIN registry_blobs b ON b.digest = r.digest
         WHERE r.image = ? AND r.digest = ?",
        &[
            SqlValue::Text(image.to_owned()),
            SqlValue::Text(digest.to_owned()),
        ],
    )?;
    rows.rows.first().map(|row| decode_blob(row)).transpose()
}

fn decode_blob(row: &[SqlValue]) -> Result<BlobRecord> {
    let [
        digest,
        size,
        locator_id,
        storage_generation,
        storage_kind,
        created_at_ms,
    ] = row
    else {
        return Err(Error::Invalid("blob row is invalid"));
    };
    Ok(BlobRecord {
        digest: req_text(digest)?,
        size: req_u64(size)?,
        locator_id: req_uuid(locator_id)?,
        storage_generation: req_u64(storage_generation)?,
        storage_kind: BlobStorageKind::parse(&req_text(storage_kind)?)?,
        created_at_ms: req_u64(created_at_ms)?,
    })
}
