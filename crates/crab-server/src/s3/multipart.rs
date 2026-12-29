//! Multipart uploads.
//!
//! Parts live in the server's object storage, so any replica accepts a part
//! or completes the upload. Completion hashes the parts in order and writes
//! them as one object through the single-PUT path, so the result is a Git
//! LFS object unless it fits a Git blob. An upload into table storage
//! completes as a table file instead (`tables.rs`). Completion is
//! idempotent: a client retrying after a timeout gets the published ETag.
//! Upload records live under their bucket, so listing one tenant's uploads
//! reads only that tenant's records. A sweep removes every upload a week
//! after it starts.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use bytes::Bytes;
use crab_s3_gateway::{namespace, protocol};
use futures_util::StreamExt;
use object_store::path::Path as ObjectPath;
use s3s::{
    S3Error, S3Request, S3Response, S3Result,
    dto::{
        AbortMultipartUploadInput, AbortMultipartUploadOutput, CompleteMultipartUploadInput,
        CompleteMultipartUploadOutput, CopyPartResult, CopySource, CreateMultipartUploadInput,
        CreateMultipartUploadOutput, ETag, ListMultipartUploadsInput, ListMultipartUploadsOutput,
        ListPartsInput, ListPartsOutput, MultipartUpload, Part as PartOutput, Range,
        UploadPartCopyInput, UploadPartCopyOutput, UploadPartInput, UploadPartOutput,
    },
    s3_error,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    Tenants,
    content::Content,
    principal, split_key,
    writes::{Change, Edit, display, read_only, verify_digests},
};
use crate::{auth::Principal, repository::Repository, server::Server};

const FORMAT: u8 = 1;
const MAX_PARTS: i32 = 10_000;
const MIN_PART_BYTES: u64 = 5 * 1024 * 1024;
const MAX_PART_BYTES: u64 = 5 * 1024 * 1024 * 1024;
const MAX_OBJECT_BYTES: u64 = 5 * 1024 * 1024 * 1024 * 1024;
const LIFETIME_SECONDS: u64 = 7 * 24 * 60 * 60;
const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);
const MAX_LISTED: usize = 1000;
const PART_UPLOAD_BYTES: usize = 8 * 1024 * 1024;
const MAX_RECORD_BYTES: u64 = 16 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Upload {
    format: u8,
    id: Uuid,
    repository: Uuid,
    bucket: String,
    key: String,
    issuer: String,
    subject: String,
    initiated: u64,
    /// The published ETag, kept so a retried completion gets the same answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completed: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Part {
    number: i32,
    etag: String,
    size: u64,
    modified: u64,
}

/// Multipart state in the server's storage root.
struct Uploads {
    billing: Option<Arc<crate::billing::Billing>>,
    store: crab_storage::Store,
    prefix: String,
}

fn now() -> S3Result<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|_| s3_error!(InternalError))
}

fn admission_error(error: crate::billing::Error) -> S3Error {
    tracing::warn!(%error, "S3 multipart staging unavailable");
    super::busy()
}

fn storage_error(error: crab_storage::StorageError) -> S3Error {
    tracing::error!(error = ?error, "S3 multipart storage failed");
    s3_error!(
        ServiceUnavailable,
        "Multipart upload storage is unavailable"
    )
}

fn upload_id(value: &str) -> S3Result<Uuid> {
    Uuid::try_parse(value)
        .ok()
        .filter(|id| !id.is_nil() && value.len() == 32)
        .ok_or_else(|| s3_error!(NoSuchUpload))
}

impl Uploads {
    fn open(server: &Server) -> S3Result<Self> {
        let root = server
            .catalog()
            .ok_or_else(|| s3_error!(ServiceUnavailable))?
            .root()
            .clone();
        Ok(Self {
            billing: server.billing.clone(),
            prefix: root.path(".crab/http-server/v1/s3-uploads").to_string(),
            store: root.store,
        })
    }

    fn record(&self, bucket: &str, id: Uuid) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/uploads/{bucket}/{}.json",
            self.prefix,
            id.simple()
        ))
    }

    fn parts_prefix(&self, id: Uuid) -> ObjectPath {
        ObjectPath::from(format!("{}/parts/{}/", self.prefix, id.simple()))
    }

    /// A part's bytes, addressed by its MD5 so a retried or replaced part
    /// never conflicts with bytes a record already names.
    fn part(&self, id: Uuid, number: i32, etag: &str) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/parts/{}/{number:05}.{etag}",
            self.prefix,
            id.simple()
        ))
    }

    fn part_record(&self, id: Uuid, number: i32) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/parts/{}/{number:05}.json",
            self.prefix,
            id.simple()
        ))
    }

    async fn read(&self, bucket: &str, id: Uuid) -> S3Result<Upload> {
        let upload = self
            .load(&self.record(bucket, id))
            .await?
            .ok_or_else(|| s3_error!(NoSuchUpload))?;
        if upload.id != id || upload.bucket != bucket {
            return Err(s3_error!(NoSuchUpload));
        }
        Ok(upload)
    }

    /// The upload record at `path`, or `None` once it is gone.
    async fn load(&self, path: &ObjectPath) -> S3Result<Option<Upload>> {
        match self
            .store
            .get_with_etag_bounded(path, MAX_RECORD_BYTES)
            .await
        {
            Ok((body, _)) => {
                let upload: Upload = serde_json::from_slice(&body)
                    .map_err(|_| s3_error!(InternalError, "The upload record is corrupt"))?;
                Ok((upload.format == FORMAT).then_some(upload))
            }
            Err(crab_storage::StorageError::NotFound { .. }) => Ok(None),
            Err(error) => Err(storage_error(error)),
        }
    }

    /// Writes an upload's record; completion replaces it.
    async fn write(&self, upload: &Upload) -> S3Result<()> {
        let body = Bytes::from(serde_json::to_vec(upload).map_err(|_| s3_error!(InternalError))?);
        self.store
            .put_overwrite(&self.record(&upload.bucket, upload.id), body)
            .await
            .map_err(storage_error)
    }

    async fn parts(&self, id: Uuid) -> S3Result<BTreeMap<i32, Part>> {
        let mut entries = self.store.list_stream(&self.parts_prefix(id));
        let mut parts = BTreeMap::new();
        while let Some(entry) = entries.next().await {
            let entry = entry.map_err(storage_error)?;
            if !entry.location.as_ref().ends_with(".json") {
                continue;
            }
            let (body, _) = self
                .store
                .get_with_etag_bounded(&entry.location, MAX_RECORD_BYTES)
                .await
                .map_err(storage_error)?;
            let part: Part = serde_json::from_slice(&body)
                .map_err(|_| s3_error!(InternalError, "A part record is corrupt"))?;
            parts.insert(part.number, part);
        }
        Ok(parts)
    }

    async fn delete(&self, upload: &Upload) -> S3Result<()> {
        self.delete_parts(upload.id).await?;
        remove(&self.store, &self.record(&upload.bucket, upload.id)).await
    }

    async fn publish_part(
        self,
        server: &Server,
        id: Uuid,
        number: i32,
        mut content: Content,
        digests: protocol::Digests,
    ) -> S3Result<String> {
        server
            .receives
            .spawn(async move {
                let upload = content.upload.take();
                let size = content.size;
                if let Some(ticket) = &upload {
                    let key = format!("{number}.{}.{}", hex(&digests.md5), size);
                    ticket.bind_part(id, &key).await.map_err(admission_error)?;
                }
                let result = self.put_part(id, number, &content, &digests).await;
                // Even a lost reply can leave bytes in the bucket. Hold their
                // reservation until the session's cleanup has removed all keys.
                drop(content);
                if let Some(ticket) = upload {
                    ticket
                        .retain_part(id, size)
                        .await
                        .map_err(admission_error)?;
                }
                result
            })
            .await
            .map_err(|_| s3_error!(InternalError))?
    }

    /// Stores one part and its record, returning the part's ETag. A later
    /// upload of the same part number replaces the record, as on S3.
    async fn put_part(
        &self,
        id: Uuid,
        number: i32,
        content: &Content,
        digests: &protocol::Digests,
    ) -> S3Result<String> {
        let etag = hex(&digests.md5);
        content
            .store(
                &self.store,
                &self.part(id, number, &etag),
                digests,
                PART_UPLOAD_BYTES,
            )
            .await?;
        let record = Part {
            number,
            etag: etag.clone(),
            size: content.size,
            modified: now()?,
        };
        let body = Bytes::from(serde_json::to_vec(&record).map_err(|_| s3_error!(InternalError))?);
        self.store
            .put_overwrite(&self.part_record(id, number), body)
            .await
            .map_err(storage_error)?;
        Ok(etag)
    }

    async fn delete_parts(&self, id: Uuid) -> S3Result<()> {
        if let Some(billing) = &self.billing {
            billing.close_multipart(id).await.map_err(admission_error)?;
        }
        let mut entries = self.store.list_stream(&self.parts_prefix(id));
        while let Some(entry) = entries.next().await {
            let entry = entry.map_err(storage_error)?;
            remove(&self.store, &entry.location).await?;
        }
        if let Some(billing) = &self.billing {
            billing
                .release_multipart(id)
                .await
                .map_err(admission_error)?;
        }
        Ok(())
    }

    async fn sweep_records(&self, server: &Server, cutoff: u64) -> S3Result<()> {
        let prefix = ObjectPath::from(format!("{}/uploads", self.prefix));
        let mut pages = self.store.list_stream(&prefix).chunks(64);
        while let Some(page) = pages.next().await {
            let mut records = Vec::new();
            for entry in page {
                let path = entry.map_err(storage_error)?.location;
                if let Some(id) = path
                    .filename()
                    .and_then(|name| name.strip_suffix(".json"))
                    .and_then(|id| Uuid::try_parse(id).ok())
                {
                    records.push((id, path));
                }
            }
            // Read the fence before loading the record. A completion publishes
            // its ETag before closing, so it must never look like an abort.
            let sessions = if let Some(billing) = &self.billing {
                let ids = records.iter().map(|(id, _)| *id).collect::<Vec<_>>();
                billing
                    .multipart_sessions(&ids)
                    .await
                    .map_err(admission_error)?
            } else {
                Default::default()
            };
            for (id, path) in records {
                if server.cancellation.is_cancelled() {
                    return Ok(());
                }
                let closing = sessions.get(&id).copied();
                // A busy writer or damaged record must not starve later tenants.
                if let Err(error) = self.sweep_record(&path, closing, cutoff).await {
                    tracing::warn!(upload = %id, %error, "S3 multipart cleanup deferred");
                }
            }
        }
        Ok(())
    }

    async fn sweep_record(
        &self,
        path: &ObjectPath,
        closing: Option<bool>,
        cutoff: u64,
    ) -> S3Result<()> {
        let Some(upload) = self.load(path).await? else {
            return Ok(());
        };
        if self.record(&upload.bucket, upload.id) != *path {
            return Err(s3_error!(
                InternalError,
                "The upload record does not match its location"
            ));
        }
        if upload.initiated < cutoff || (closing == Some(true) && upload.completed.is_none()) {
            self.delete(&upload).await?;
        } else if closing.is_some() && upload.completed.is_some() {
            // Keep the ETag for retries even if we stopped before close_multipart.
            self.delete_parts(upload.id).await?;
        }
        Ok(())
    }

    async fn list(&self, bucket: &str) -> S3Result<Vec<Upload>> {
        let prefix = format!("{}/uploads/{bucket}", self.prefix);
        let mut entries = self.store.list_stream(&ObjectPath::from(prefix));
        let mut uploads = Vec::new();
        while let Some(entry) = entries.next().await {
            let entry = entry.map_err(storage_error)?;
            // A record completed or aborted during the listing is skipped.
            if let Some(upload) = self.load(&entry.location).await? {
                uploads.push(upload);
            }
        }
        Ok(uploads)
    }
}

async fn remove(store: &crab_storage::Store, path: &ObjectPath) -> S3Result<()> {
    match store.delete(path).await {
        Ok(()) | Err(crab_storage::StorageError::NotFound { .. }) => Ok(()),
        Err(error) => Err(storage_error(error)),
    }
}

impl Upload {
    /// Whether this request may use the upload: the same key, by the account
    /// that started it.
    fn matches(&self, principal: &Principal, bucket: &str, key: &str) -> bool {
        principal.identity().is_some_and(|identity| {
            identity.issuer == self.issuer && identity.subject == self.subject
        }) && self.bucket == bucket
            && self.key == key
    }
}

impl Tenants {
    pub(super) async fn create_multipart(
        &self,
        req: S3Request<CreateMultipartUploadInput>,
    ) -> S3Result<S3Response<CreateMultipartUploadOutput>> {
        let input = &req.input;
        protocol::reject_create_multipart_extensions(input)?;
        // Objects carry no tags here.
        if input.tagging.is_some() {
            return Err(s3_error!(NotImplemented));
        }
        let principal = principal(&req)?;
        if super::tables::repository(&input.bucket).is_none() {
            let (_, rest) = split_key(&input.key).ok_or_else(|| s3_error!(InvalidArgument))?;
            if namespace::directory_marker_address(rest)
                .map_err(protocol::namespace_error)?
                .is_some()
            {
                return Err(s3_error!(
                    InvalidRequest,
                    "A key ending in / is a folder and cannot hold content"
                ));
            }
            let address = namespace::object_address(rest).map_err(protocol::namespace_error)?;
            address.branch.ok_or_else(read_only)?;
        }
        let (repository, writer) = self
            .upload_writer(&principal, &input.bucket, &input.key)
            .await?;
        if super::tables::repository(&input.bucket).is_some() {
            super::tables::refresh_table_write(&repository, &input.key).await?;
        }
        let identity = writer.identity().ok_or_else(|| s3_error!(AccessDenied))?;
        let upload = Upload {
            format: FORMAT,
            id: Uuid::now_v7(),
            repository: repository.id,
            bucket: input.bucket.clone(),
            key: input.key.clone(),
            issuer: identity.issuer,
            subject: identity.subject,
            initiated: now()?,
            completed: None,
        };
        let uploads = Uploads::open(&self.server)?;
        if let (Some(billing), Some(payer)) = (&uploads.billing, repository.owning_organization()) {
            billing
                .open_multipart(payer, repository.id, upload.id, upload.initiated)
                .await
                .map_err(admission_error)?;
        }
        uploads.write(&upload).await?;
        Ok(S3Response::new(CreateMultipartUploadOutput {
            bucket: Some(upload.bucket),
            key: Some(upload.key),
            upload_id: Some(upload.id.simple().to_string()),
            ..Default::default()
        }))
    }

    /// The upload this request names, with its writer re-admitted to the
    /// repository the upload started in, so revoked access or an
    /// organization's S3 switch also stops uploads already under way.
    async fn open_upload(
        &self,
        principal: &Principal,
        bucket: &str,
        key: &str,
        upload_id: &str,
    ) -> S3Result<(Uploads, Upload, Arc<Repository>, Principal)> {
        let uploads = Uploads::open(&self.server)?;
        let upload = uploads.read(bucket, self::upload_id(upload_id)?).await?;
        if !upload.matches(principal, bucket, key) {
            return Err(s3_error!(NoSuchUpload));
        }
        let (repository, writer) = self.upload_writer(principal, bucket, key).await?;
        if repository.id != upload.repository {
            return Err(s3_error!(NoSuchUpload));
        }
        Ok((uploads, upload, repository, writer))
    }

    /// The repository an upload to `key` writes, with the writer admitted
    /// there: a branch path, or a table storage file.
    async fn upload_writer(
        &self,
        principal: &Principal,
        bucket: &str,
        key: &str,
    ) -> S3Result<(Arc<Repository>, Principal)> {
        if let Some(id) = super::tables::repository(bucket) {
            return self.table_writer(principal, id, key).await;
        }
        let (name, _) = split_key(key).ok_or_else(|| s3_error!(InvalidArgument))?;
        self.writer(principal, bucket, name).await
    }

    pub(super) async fn upload_part(
        &self,
        req: S3Request<UploadPartInput>,
    ) -> S3Result<S3Response<UploadPartOutput>> {
        let principal = principal(&req)?;
        let input = req.input;
        protocol::reject_upload_part_extensions(&input)?;
        let (uploads, upload, repository) = self
            .part_target(
                &principal,
                &input.bucket,
                &input.key,
                &input.upload_id,
                input.part_number,
            )
            .await?;
        let mut checksums = protocol::RequestChecksums::from_upload_part(&input);
        let (content, digests) = Content::receive(
            &self.server,
            &repository,
            input.body,
            input.content_length,
            MAX_PART_BYTES,
        )
        .await?;
        checksums.merge_trailers(req.trailing_headers.as_ref())?;
        verify_digests(&digests, input.content_md5.as_deref(), &checksums)?;
        let etag = uploads
            .publish_part(&self.server, upload.id, input.part_number, content, digests)
            .await?;
        Ok(S3Response::new(UploadPartOutput {
            e_tag: Some(ETag::Strong(etag)),
            ..Default::default()
        }))
    }

    /// Copies a range of any object the account can read into a part, as
    /// SDKs do for copies above their multipart threshold.
    pub(super) async fn upload_part_copy(
        &self,
        req: S3Request<UploadPartCopyInput>,
    ) -> S3Result<S3Response<UploadPartCopyOutput>> {
        let principal = principal(&req)?;
        let input = req.input;
        if super::tables::repository(&input.bucket).is_some() {
            return Err(super::tables::no_copies());
        }
        if input.copy_source_sse_customer_algorithm.is_some()
            || input.copy_source_sse_customer_key.is_some()
            || input.copy_source_sse_customer_key_md5.is_some()
            || input.expected_bucket_owner.is_some()
            || input.expected_source_bucket_owner.is_some()
            || input.request_payer.is_some()
            || input.sse_customer_algorithm.is_some()
            || input.sse_customer_key.is_some()
            || input.sse_customer_key_md5.is_some()
        {
            return Err(s3_error!(NotImplemented));
        }
        let CopySource::Bucket {
            bucket: source_bucket,
            key: source_key,
            version_id: None,
        } = &input.copy_source
        else {
            return Err(s3_error!(NotImplemented));
        };
        let (uploads, upload, repository) = self
            .part_target(
                &principal,
                &input.bucket,
                &input.key,
                &input.upload_id,
                input.part_number,
            )
            .await?;
        let located = self
            .locate(&principal, source_bucket, source_key, true)
            .await?;
        protocol::evaluate_conditions(
            input.copy_source_if_match.as_ref(),
            input.copy_source_if_none_match.as_ref(),
            input.copy_source_if_modified_since.as_ref(),
            input.copy_source_if_unmodified_since.as_ref(),
            &located.etag(),
            &located.modified,
            protocol::ConditionContext::CopySource,
        )?;
        let size = located.size();
        let range = input
            .copy_source_range
            .as_deref()
            .map(|value| {
                let range = Range::parse(value).map_err(|_| s3_error!(InvalidArgument))?;
                Ok::<_, S3Error>(range.check(size)?)
            })
            .transpose()?;
        let length = range.as_ref().map_or(size, |range| range.end - range.start);
        if length > MAX_PART_BYTES {
            return Err(super::content::too_large(MAX_PART_BYTES));
        }
        let body = self.content_body(&located, range.as_ref(), None).await?;
        let (content, digests) = Content::receive(
            &self.server,
            &repository,
            Some(body),
            i64::try_from(length).ok(),
            MAX_PART_BYTES,
        )
        .await?;
        let etag = uploads
            .publish_part(&self.server, upload.id, input.part_number, content, digests)
            .await?;
        Ok(S3Response::new(UploadPartCopyOutput {
            copy_part_result: Some(CopyPartResult {
                e_tag: Some(ETag::Strong(etag)),
                last_modified: Some(protocol::timestamp(
                    i64::try_from(now()?).map_err(|_| s3_error!(InternalError))?,
                )?),
                ..Default::default()
            }),
            ..Default::default()
        }))
    }

    /// The open upload a part names, after re-admitting its writer.
    async fn part_target(
        &self,
        principal: &Principal,
        bucket: &str,
        key: &str,
        upload_id: &str,
        number: i32,
    ) -> S3Result<(Uploads, Upload, Arc<Repository>)> {
        if !(1..=MAX_PARTS).contains(&number) {
            return Err(s3_error!(InvalidArgument, "Part numbers are 1 to 10,000"));
        }
        let (uploads, upload, repository, _) =
            self.open_upload(principal, bucket, key, upload_id).await?;
        if upload.completed.is_some() {
            return Err(s3_error!(NoSuchUpload));
        }
        if super::tables::repository(bucket).is_some() {
            super::tables::refresh_table_write(&repository, key).await?;
        }
        Ok((uploads, upload, repository))
    }

    pub(super) async fn complete_multipart(
        &self,
        req: S3Request<CompleteMultipartUploadInput>,
    ) -> S3Result<S3Response<CompleteMultipartUploadOutput>> {
        let principal = principal(&req)?;
        let input = req.input;
        protocol::reject_complete_multipart_extensions(&input)?;
        // A full-object checksum verifies against the assembled content. A
        // composite one would need part checksums, which parts do not keep.
        let checksums = protocol::RequestChecksums::from_complete(&input);
        let (uploads, mut upload, repository, writer) = self
            .open_upload(&principal, &input.bucket, &input.key, &input.upload_id)
            .await?;
        let output = |etag: String| {
            S3Response::new(CompleteMultipartUploadOutput {
                bucket: Some(input.bucket.clone()),
                key: Some(input.key.clone()),
                e_tag: Some(ETag::Strong(etag)),
                ..Default::default()
            })
        };
        let table = super::tables::repository(&input.bucket).is_some();
        if table {
            super::tables::refresh_table_write(&repository, &input.key).await?;
        }
        if let Some(etag) = &upload.completed {
            if table {
                super::tables::verify_completed_table(&repository, &input.key, etag).await?;
            }
            return Ok(output(etag.clone()));
        }
        let requested = input
            .multipart_upload
            .and_then(|upload| upload.parts)
            .filter(|parts| !parts.is_empty())
            .ok_or_else(|| s3_error!(InvalidPart))?;
        let stored = uploads.parts(upload.id).await?;
        let max = if table {
            super::tables::MAX_FILE_BYTES
        } else {
            MAX_OBJECT_BYTES
        };
        let mut previous = 0;
        let mut size = 0u64;
        let mut paths = Vec::with_capacity(requested.len());
        for (index, part) in requested.iter().enumerate() {
            let number = part.part_number.ok_or_else(|| s3_error!(InvalidPart))?;
            if number <= previous {
                return Err(s3_error!(InvalidPartOrder));
            }
            previous = number;
            let stored = stored.get(&number).ok_or_else(|| s3_error!(InvalidPart))?;
            let matches = match &part.e_tag {
                Some(ETag::Strong(etag)) => etag.trim_matches('"') == stored.etag,
                _ => false,
            };
            if !matches {
                return Err(s3_error!(InvalidPart));
            }
            if index + 1 < requested.len() && stored.size < MIN_PART_BYTES {
                return Err(s3_error!(EntityTooSmall));
            }
            size = size
                .checked_add(stored.size)
                .filter(|size| *size <= max)
                .ok_or_else(|| super::content::too_large(max))?;
            paths.push(uploads.part(upload.id, number, &stored.etag));
        }
        if input
            .mpu_object_size
            .is_some_and(|expected| u64::try_from(expected).ok() != Some(size))
        {
            return Err(s3_error!(InvalidRequest, "Multipart object size mismatch"));
        }
        let etag = if table {
            if input.if_match.is_some() {
                return Err(s3_error!(NotImplemented, "Table files cannot be replaced"));
            }
            let store = uploads.store.clone();
            self.table_complete(&repository, &input.key, store, paths, size, &checksums)
                .await?
        } else {
            let (_, rest) = split_key(&input.key).ok_or_else(|| s3_error!(InvalidArgument))?;
            let address = namespace::object_address(rest).map_err(protocol::namespace_error)?;
            let branch = address.branch.ok_or_else(read_only)?;
            let write = Arc::clone(&self.writes)
                .try_acquire_owned()
                .map_err(|_| super::busy())?;
            let (content, digests) = Content::parts(
                &self.server,
                &repository,
                uploads.store.clone(),
                paths,
                size,
            )
            .await?;
            checksums.verify(&digests)?;
            let message = format!("Put {}", display(&address.path));
            let edit = Edit {
                path: address.path,
                change: Change::Put {
                    content: Box::new(content),
                    if_match: input.if_match,
                    if_none_match: input.if_none_match,
                },
            };
            self.publish_upload(repository, writer, branch, edit, message, write)
                .await?
        };
        upload.completed = Some(etag.clone());
        uploads.write(&upload).await?;
        // The published object no longer needs its parts. A failed cleanup
        // leaves them for the sweep, which deletes the whole upload later.
        if let Err(error) = uploads.delete_parts(upload.id).await {
            tracing::warn!(error = ?error, "completed multipart parts were not deleted");
        }
        Ok(output(etag))
    }

    pub(super) async fn abort_multipart(
        &self,
        req: S3Request<AbortMultipartUploadInput>,
    ) -> S3Result<S3Response<AbortMultipartUploadOutput>> {
        if req.input.expected_bucket_owner.is_some() || req.input.request_payer.is_some() {
            return Err(s3_error!(NotImplemented));
        }
        let principal = principal(&req)?;
        let (uploads, upload, _, _) = self
            .open_upload(
                &principal,
                &req.input.bucket,
                &req.input.key,
                &req.input.upload_id,
            )
            .await?;
        if upload.completed.is_some() {
            return Err(s3_error!(NoSuchUpload));
        }
        uploads.delete(&upload).await?;
        Ok(S3Response::new(AbortMultipartUploadOutput::default()))
    }

    pub(super) async fn list_parts(
        &self,
        req: S3Request<ListPartsInput>,
    ) -> S3Result<S3Response<ListPartsOutput>> {
        let principal = principal(&req)?;
        let input = req.input;
        let (uploads, upload, _, _) = self
            .open_upload(&principal, &input.bucket, &input.key, &input.upload_id)
            .await?;
        if upload.completed.is_some() {
            return Err(s3_error!(NoSuchUpload));
        }
        let marker = input.part_number_marker.unwrap_or(0);
        let limit = usize::try_from(input.max_parts.unwrap_or(1000).clamp(0, 1000))
            .map_err(|_| s3_error!(InvalidArgument))?;
        let mut parts: Vec<_> = uploads
            .parts(upload.id)
            .await?
            .into_values()
            .filter(|part| part.number > marker)
            .collect();
        let truncated = parts.len() > limit;
        parts.truncate(limit);
        let next = parts.last().map(|part| part.number);
        Ok(S3Response::new(ListPartsOutput {
            bucket: Some(input.bucket),
            key: Some(input.key),
            upload_id: Some(input.upload_id),
            is_truncated: Some(truncated),
            next_part_number_marker: truncated.then_some(next).flatten(),
            part_number_marker: input.part_number_marker,
            max_parts: i32::try_from(limit).ok(),
            parts: Some(
                parts
                    .into_iter()
                    .map(|part| {
                        Ok(PartOutput {
                            part_number: Some(part.number),
                            e_tag: Some(ETag::Strong(part.etag)),
                            size: i64::try_from(part.size).ok(),
                            last_modified: Some(protocol::timestamp(
                                i64::try_from(part.modified)
                                    .map_err(|_| s3_error!(InternalError))?,
                            )?),
                            ..Default::default()
                        })
                    })
                    .collect::<S3Result<_>>()?,
            ),
            ..Default::default()
        }))
    }

    /// Lists this account's open uploads in a bucket, in key order.
    pub(super) async fn list_uploads(
        &self,
        req: S3Request<ListMultipartUploadsInput>,
    ) -> S3Result<S3Response<ListMultipartUploadsOutput>> {
        let principal = principal(&req)?;
        let input = req.input;
        if input
            .delimiter
            .as_deref()
            .is_some_and(|value| !value.is_empty())
            || input.expected_bucket_owner.is_some()
            || input.request_payer.is_some()
        {
            return Err(s3_error!(NotImplemented));
        }
        let url_encode = protocol::list_url_encoding(input.encoding_type.as_ref())?;
        let limit = usize::try_from(input.max_uploads.unwrap_or(1000).clamp(0, 1000))
            .map_err(|_| s3_error!(InvalidArgument))?
            .min(MAX_LISTED);
        let after = (
            input.key_marker.clone().unwrap_or_default(),
            input.upload_id_marker.clone().unwrap_or_default(),
        );
        let mut open: Vec<_> = Uploads::open(&self.server)?
            .list(&input.bucket)
            .await?
            .into_iter()
            .filter(|upload| {
                upload.completed.is_none()
                    && upload.matches(&principal, &input.bucket, &upload.key)
                    && input
                        .prefix
                        .as_deref()
                        .is_none_or(|prefix| upload.key.starts_with(prefix))
                    && (upload.key.clone(), upload.id.simple().to_string()) > after
            })
            .collect();
        open.sort_by(|left, right| (&left.key, left.id).cmp(&(&right.key, right.id)));
        let truncated = open.len() > limit;
        open.truncate(limit);
        let next = open
            .last()
            .map(|upload| (upload.key.clone(), upload.id.simple().to_string()));
        Ok(S3Response::new(ListMultipartUploadsOutput {
            bucket: Some(input.bucket),
            is_truncated: Some(truncated),
            key_marker: input.key_marker,
            upload_id_marker: input.upload_id_marker,
            next_key_marker: truncated
                .then(|| {
                    next.as_ref()
                        .map(|(key, _)| protocol::encode_list_value(key, url_encode))
                })
                .flatten(),
            next_upload_id_marker: truncated.then(|| next.map(|(_, id)| id)).flatten(),
            max_uploads: i32::try_from(limit).ok(),
            prefix: protocol::encode_list_option(input.prefix, url_encode),
            encoding_type: input.encoding_type,
            uploads: Some(
                open.into_iter()
                    .map(|upload| {
                        Ok(MultipartUpload {
                            key: Some(protocol::encode_list_value(&upload.key, url_encode)),
                            upload_id: Some(upload.id.simple().to_string()),
                            initiated: Some(protocol::timestamp(
                                i64::try_from(upload.initiated)
                                    .map_err(|_| s3_error!(InternalError))?,
                            )?),
                            ..Default::default()
                        })
                    })
                    .collect::<S3Result<_>>()?,
            ),
            ..Default::default()
        }))
    }
}

/// Removes uploads a week after they started, completed or not, until the
/// server stops.
pub(crate) async fn sweep(server: Arc<Server>) -> crate::Result<()> {
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            () = tokio::time::sleep(SWEEP_INTERVAL) => {}
        }
        if let Err(error) = sweep_once(&server).await {
            tracing::warn!(error = %error, "S3 multipart sweep failed");
        }
    }
}

pub(crate) async fn sweep_once(server: &Server) -> S3Result<()> {
    let uploads = Uploads::open(server)?;
    let cutoff = now()?.saturating_sub(LIFETIME_SECONDS);
    uploads.sweep_records(server, cutoff).await?;
    if let Some(billing) = &server.billing {
        return billing
            .prune_empty_multipart(cutoff)
            .await
            .map_err(admission_error);
    }
    let mut failure = None;
    for repository in server.repositories.values() {
        let prefix = repository.layout.table_upload_prefix();
        tokio::select! {
            biased;
            () = server.cancellation.cancelled() => break,
            result = sweep_staging(&repository.store, &prefix, cutoff) => {
                if let Err(error) = result {
                    failure.get_or_insert(error);
                }
            }
        }
    }
    failure.map_or(Ok(()), Err)
}

async fn sweep_staging(
    store: &crab_storage::Store,
    prefix: &ObjectPath,
    cutoff: u64,
) -> S3Result<()> {
    // Uploads and shuffle attempts use unique staging keys. LIST timestamps
    // suffice without a HEAD per key, even when other replicas also sweep.
    let mut pending = store
        .list_stream(prefix)
        .map(|entry| async move {
            let object = entry.map_err(storage_error)?;
            if object.last_modified.timestamp() < cutoff as i64 {
                remove(store, &object.location).await?;
            }
            Ok(())
        })
        .buffer_unordered(8);
    let mut failure = None;
    while let Some(result) = pending.next().await {
        if let Err(error) = result {
            failure.get_or_insert(error);
        }
    }
    failure.map_or(Ok(()), Err)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crab_storage::{Store, test_support::CountingObjectStore};

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires an isolated RustFS bucket"]
    async fn rustfs_staging_sweep_deletes_across_provider_pages() {
        let store = crate::tests::http::rustfs_store("iceberg-sweep");
        let prefix = ObjectPath::from("repo/table-uploads");
        futures_util::stream::iter(0..1001)
            .for_each_concurrent(8, |i| {
                let key = prefix.clone().join(i.to_string());
                let store = &store;
                async move {
                    store
                        .put(&key, Bytes::from_static(b"staged"))
                        .await
                        .unwrap()
                }
            })
            .await;
        assert_eq!(store.list_prefix(&prefix).await.unwrap().len(), 1001);
        sweep_staging(&store, &prefix, now().unwrap() + LIFETIME_SECONDS)
            .await
            .unwrap();
        assert!(store.list_prefix(&prefix).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn staging_sweep_streams_large_prefixes_and_respects_grace_and_scope() {
        let counter = Arc::new(CountingObjectStore::new(Arc::new(
            object_store::memory::InMemory::new(),
        )));
        let store = Store::new(counter.clone());
        let prefix = ObjectPath::from("repo/table-uploads");
        let neighbor = ObjectPath::from("repo/table-uploads-other/live");
        store.put(&neighbor, Bytes::new()).await.unwrap();
        let cutoff = now().unwrap();
        for i in 0..10_001 {
            store
                .put(
                    &prefix.clone().join("shuffle-v1").join(i.to_string()),
                    Bytes::new(),
                )
                .await
                .unwrap();
        }
        counter.reset();
        sweep_staging(&store, &prefix, cutoff).await.unwrap();
        assert_eq!(counter.request_count(), 1);

        counter.reset();
        sweep_staging(&store, &prefix, now().unwrap() + 1)
            .await
            .unwrap();
        assert_eq!(counter.request_count(), 1 + 10_001);
        assert!(counter.requests().is_empty());
        let left = store.list_prefix(&ObjectPath::from("repo")).await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].location, neighbor);
    }
}
