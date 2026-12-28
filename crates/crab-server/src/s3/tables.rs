//! Table storage: the bucket `<repository id>--tables` that holds a
//! repository's Iceberg data and metadata files.
//!
//! Table files live outside Git, below `tables/` in the repository's
//! storage, and catalog commits point at them (`src/iceberg/`). Requests are
//! admitted as catalog requests are. A key is written once, by one request
//! or one multipart upload, and never replaced or deleted here, so no ref's
//! history loses a file it names. Canonical Crab GC owns orphan removal.
//! Larger files flow through bounded multipart staging before conditional promotion.

use std::{sync::Arc, time::Duration};

use axum::body::Body;
use crab_coordination::{GcFenceHeartbeat, GcFenceLease};
use crab_s3_gateway::protocol::{self, ConditionContext, RequestChecksums};
use crab_storage::StorageError;
use futures_util::StreamExt;
use object_store::{ObjectMeta, path::Path as ObjectPath};
use s3s::{
    S3Error, S3ErrorCode, S3Request, S3Response, S3Result,
    dto::{
        ETag, GetObjectInput, GetObjectOutput, HeadObjectInput, HeadObjectOutput,
        ListObjectsV2Input, PutObjectInput, PutObjectOutput, StreamingBlob, Timestamp,
    },
    s3_error,
};
use uuid::Uuid;

use super::{
    Tenants, busy,
    content::Content,
    listing::Page,
    objects::{content_range, selection},
    principal,
    writes::verify_digests,
};
use crate::{
    auth::Principal,
    iceberg::{self, CatalogError},
    repository::Repository,
};

/// A conditional S3 copy uses one UploadPartCopy, which is limited to 5 GiB.
pub(super) const MAX_FILE_BYTES: u64 = super::content::MAX_PUT_BYTES;
pub(super) const MAX_KEY_BYTES: usize = 1024;

/// The repository `bucket` stores tables for, when it is a table bucket.
pub(super) fn repository(bucket: &str) -> Option<Uuid> {
    iceberg::tree::bucket_repository(bucket)
}

/// Whether `key` names a file below a table, `<table uuid>/<path>`, as the
/// catalog's table locations do. Empty and dot segments are refused because
/// object storage would fold them into another key.
pub(super) fn table_file(key: &str) -> bool {
    let Some((table, path)) = key.split_once('/') else {
        return false;
    };
    key.len() <= MAX_KEY_BYTES
        && Uuid::try_parse(table).is_ok_and(|id| id.hyphenated().to_string() == table)
        && !key.chars().any(char::is_control)
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
}

/// A stored file's ETag and modification time, as S3 reports them.
pub(super) fn attributes(meta: &ObjectMeta) -> S3Result<(String, Timestamp)> {
    let etag = match &meta.e_tag {
        Some(etag) => etag.trim_matches('"').to_owned(),
        None => format!(
            "{:x}-{:x}",
            meta.last_modified.timestamp_micros(),
            meta.size
        ),
    };
    Ok((etag, protocol::timestamp(meta.last_modified.timestamp())?))
}

fn table_error(error: CatalogError) -> S3Error {
    let code = match &error {
        CatalogError::NotFound(_) => S3ErrorCode::NoSuchBucket,
        CatalogError::Forbidden(_) | CatalogError::NotAuthorized(_) => S3ErrorCode::AccessDenied,
        CatalogError::Unavailable(_) => S3ErrorCode::SlowDown,
        _ => S3ErrorCode::InternalError,
    };
    S3Error::with_message(code, error.to_string())
}

pub(super) fn storage_error(error: StorageError) -> S3Error {
    match error {
        StorageError::NotFound { .. } => s3_error!(NoSuchKey),
        StorageError::StateConflict { .. } => S3Error::with_message(
            S3ErrorCode::PreconditionFailed,
            "Table files are immutable, and this key already holds other content",
        ),
        StorageError::Throttled { .. } | StorageError::NetworkTransient { .. } => busy(),
        error => {
            tracing::error!(error = ?error, "Table storage failed");
            s3_error!(InternalError, "Table storage failed")
        }
    }
}

/// The answer to a delete in table storage.
pub(super) fn immutable() -> S3Error {
    S3Error::with_message(
        S3ErrorCode::AccessDenied,
        "Table files are immutable and cannot be deleted",
    )
}

/// The answer to a copy into table storage.
pub(super) fn no_copies() -> S3Error {
    S3Error::with_message(
        S3ErrorCode::NotImplemented,
        "Table storage does not copy objects; upload each file",
    )
}

/// Protect ongoing multipart writes, including the interval between requests.
pub(super) async fn refresh_table_write(repository: &Repository, key: &str) -> S3Result<()> {
    let lease = table_write_admission(repository).await?;
    let result = mark_table_write(repository, key).await;
    let release = lease.release().await.map_err(table_fence_error);
    result.and(release)
}

/// Reject a stale completion receipt if canonical GC collected its orphan.
pub(super) async fn verify_completed_table(
    repository: &Repository,
    key: &str,
    etag: &str,
) -> S3Result<()> {
    let meta = match repository
        .store
        .head(&repository.layout.table_path(key))
        .await
    {
        Ok(meta) => meta,
        Err(StorageError::NotFound { .. }) => return Err(s3_error!(NoSuchUpload)),
        Err(error) => return Err(storage_error(error)),
    };
    if attributes(&meta)?.0 != etag {
        return Err(s3_error!(NoSuchUpload));
    }
    Ok(())
}

async fn table_write_admission(repository: &Repository) -> S3Result<GcFenceLease> {
    GcFenceLease::acquire_writer(
        repository.store.inner(),
        repository.layout.repo_prefix(),
        Duration::from_secs(90),
    )
    .await
    .map_err(table_fence_error)
}

fn table_fence_error(error: crab_coordination::CoordinationError) -> S3Error {
    tracing::debug!(%error, "Table write admission deferred");
    busy()
}

async fn mark_table_write(repository: &Repository, key: &str) -> S3Result<()> {
    let (table, _) = key
        .split_once('/')
        .ok_or_else(|| s3_error!(InvalidArgument))?;
    repository
        .mark_iceberg_write(table)
        .await
        .map_err(storage_error)
}

/// Writes `content` as table file `key` unless the key holds other content,
/// and returns the stored file's ETag, which reads report too.
async fn store_once(
    server: &crate::server::Server,
    repository: &Repository,
    key: &str,
    content: Content,
    hash: [u8; 32],
) -> S3Result<String> {
    let lease = table_write_admission(repository).await?;
    let cancelled = tokio_util::sync::CancellationToken::new();
    let heartbeat = GcFenceHeartbeat::spawn(&lease, cancelled.clone(), Duration::from_secs(30));
    let result = tokio::select! {
        biased;
        () = cancelled.cancelled() => Err(busy()),
        result = async {
            mark_table_write(repository, key).await?;
            let path = repository.layout.table_path(key);
            content.store_table(server, repository, &path, hash).await?;
            let meta = repository.store.head(&path).await.map_err(storage_error)?;
            mark_table_write(repository, key).await?;
            Ok(attributes(&meta)?.0)
        } => result,
    };
    heartbeat.stop().await;
    let release = lease.release().await.map_err(table_fence_error);
    let etag = result?;
    release?;
    Ok(etag)
}

async fn locate(
    store: &crab_storage::Store,
    path: &ObjectPath,
    conditions: [Option<&s3s::dto::ETagCondition>; 2],
    dates: [Option<&Timestamp>; 2],
) -> S3Result<(ObjectMeta, String, Timestamp)> {
    let meta = store.head(path).await.map_err(storage_error)?;
    let (etag, modified) = attributes(&meta)?;
    let [if_match, if_none_match] = conditions;
    let [if_modified_since, if_unmodified_since] = dates;
    protocol::evaluate_conditions(
        if_match,
        if_none_match,
        if_modified_since,
        if_unmodified_since,
        &etag,
        &modified,
        ConditionContext::Read,
    )?;
    Ok((meta, etag, modified))
}

async fn open_get(
    store: &crab_storage::Store,
    path: &ObjectPath,
    input: GetObjectInput,
    read: tokio::sync::OwnedSemaphorePermit,
) -> S3Result<S3Response<GetObjectOutput>> {
    let (meta, etag, modified, range, stream) = if input.range.is_none()
        && input.part_number.is_none()
        && input.if_match.is_none()
        && input.if_none_match.is_none()
        && input.if_modified_since.is_none()
        && input.if_unmodified_since.is_none()
    {
        // An unconditional full read can use the GET response directly,
        // saving a provider HEAD and binding attributes to the same body.
        let (meta, _, stream) = store.get_stream(path, None).await.map_err(storage_error)?;
        let (etag, modified) = attributes(&meta)?;
        (meta, etag, modified, None, stream)
    } else {
        let (meta, etag, modified) = locate(
            store,
            path,
            [input.if_match.as_ref(), input.if_none_match.as_ref()],
            [
                input.if_modified_since.as_ref(),
                input.if_unmodified_since.as_ref(),
            ],
        )
        .await?;
        let range = selection(input.range.as_ref(), input.part_number, meta.size)?;
        let (actual, _, stream) = store
            .get_stream(path, range.clone())
            .await
            .map_err(storage_error)?;
        // Conditions and suffix ranges were resolved against HEAD. A
        // collected and recreated key cannot supply that response's body.
        if actual != meta {
            return Err(s3_error!(
                PreconditionFailed,
                "Table object changed during read"
            ));
        }
        (meta, etag, modified, range, stream)
    };
    // The transfer holds its read capacity until the body is sent.
    let body = Body::from_stream(stream.map(move |chunk| {
        let _read = &read;
        chunk
    }));
    let length = range
        .as_ref()
        .map_or(meta.size, |range| range.end - range.start);
    Ok(S3Response::new(GetObjectOutput {
        body: Some(StreamingBlob::from(s3s::Body::http_body_unsync(body))),
        accept_ranges: Some("bytes".to_owned()),
        content_length: Some(i64::try_from(length).map_err(|_| s3_error!(InternalError))?),
        content_range: range.as_ref().map(|range| content_range(range, meta.size)),
        content_type: input
            .response_content_type
            .or_else(|| Some("application/octet-stream".to_owned())),
        e_tag: Some(ETag::Strong(etag)),
        last_modified: Some(modified),
        ..Default::default()
    }))
}

impl Tenants {
    /// Admits a table storage request with the principal's current grant. A
    /// repository it cannot read is a missing bucket.
    async fn table_repository(
        &self,
        principal: &Principal,
        id: Uuid,
    ) -> S3Result<(Arc<Repository>, Principal)> {
        let repository = self
            .server
            .repositories
            .by_id(id)
            .ok_or_else(|| s3_error!(NoSuchBucket))?;
        let principal = iceberg::admit(&self.server, principal, &repository)
            .await
            .map_err(table_error)?;
        Ok((repository, principal))
    }

    fn table_read(&self) -> S3Result<tokio::sync::OwnedSemaphorePermit> {
        Arc::clone(&self.server.iceberg.table_reads)
            .try_acquire_owned()
            .map_err(|_| busy())
    }

    /// A table bucket exists for every repository the principal can read.
    pub(super) async fn table_bucket<T>(&self, req: &S3Request<T>, id: Uuid) -> S3Result<()> {
        self.table_repository(&principal(req)?, id).await?;
        Ok(())
    }

    pub(super) async fn table_head(
        &self,
        req: S3Request<HeadObjectInput>,
        id: Uuid,
    ) -> S3Result<S3Response<HeadObjectOutput>> {
        protocol::reject_head_extensions(&req.input)?;
        let (repository, _) = self.table_repository(&principal(&req)?, id).await?;
        let _read = self.table_read()?;
        let input = req.input;
        if !table_file(&input.key) {
            return Err(s3_error!(NoSuchKey));
        }
        let (meta, etag, modified) = locate(
            &repository.store,
            &repository.layout.table_path(&input.key),
            [input.if_match.as_ref(), input.if_none_match.as_ref()],
            [
                input.if_modified_since.as_ref(),
                input.if_unmodified_since.as_ref(),
            ],
        )
        .await?;
        let range = selection(input.range.as_ref(), input.part_number, meta.size)?;
        let length = range
            .as_ref()
            .map_or(meta.size, |range| range.end - range.start);
        Ok(S3Response::new(HeadObjectOutput {
            accept_ranges: Some("bytes".to_owned()),
            content_length: Some(i64::try_from(length).map_err(|_| s3_error!(InternalError))?),
            content_range: range.as_ref().map(|range| content_range(range, meta.size)),
            content_type: input
                .response_content_type
                .or_else(|| Some("application/octet-stream".to_owned())),
            e_tag: Some(ETag::Strong(etag)),
            last_modified: Some(modified),
            ..Default::default()
        }))
    }

    pub(super) async fn table_get(
        &self,
        req: S3Request<GetObjectInput>,
        id: Uuid,
    ) -> S3Result<S3Response<GetObjectOutput>> {
        protocol::reject_get_extensions(&req.input)?;
        let (repository, _) = self.table_repository(&principal(&req)?, id).await?;
        let read = self.table_read()?;
        if !table_file(&req.input.key) {
            return Err(s3_error!(NoSuchKey));
        }
        let path = repository.layout.table_path(&req.input.key);
        open_get(&repository.store, &path, req.input, read).await
    }

    /// Admits a write of table file `key`, by a single request or a
    /// multipart upload.
    pub(super) async fn table_writer(
        &self,
        principal: &Principal,
        id: Uuid,
        key: &str,
    ) -> S3Result<(Arc<Repository>, Principal)> {
        let (repository, writer) = self.table_repository(principal, id).await?;
        iceberg::writable(&self.server, &writer, &repository)
            .await
            .map_err(table_error)?;
        if !table_file(key) {
            return Err(s3_error!(
                InvalidArgument,
                "Table storage keys are <table uuid>/<path>"
            ));
        }
        Ok((repository, writer))
    }

    /// Writes a file once. Retrying the same bytes succeeds; other bytes at
    /// a written key fail.
    pub(super) async fn table_put(
        &self,
        req: S3Request<PutObjectInput>,
        id: Uuid,
    ) -> S3Result<S3Response<PutObjectOutput>> {
        protocol::reject_put_extensions(&req.input)?;
        let (repository, _) = self
            .table_writer(&principal(&req)?, id, &req.input.key)
            .await?;
        let trailers = req.trailing_headers;
        let input = req.input;
        if input.if_match.is_some() {
            return Err(s3_error!(NotImplemented, "Table files cannot be replaced"));
        }
        let _write = Arc::clone(&self.server.iceberg.table_writes)
            .try_acquire_owned()
            .map_err(|_| busy())?;
        refresh_table_write(&repository, &input.key).await?;
        let mut checksums = RequestChecksums::from(&input);
        let (content, digests) = Content::receive(
            &self.server,
            &repository,
            input.body,
            input.content_length,
            MAX_FILE_BYTES,
        )
        .await?;
        checksums.merge_trailers(trailers.as_ref())?;
        verify_digests(&digests, input.content_md5.as_deref(), &checksums)?;
        let etag = store_once(
            &self.server,
            &repository,
            &input.key,
            content,
            digests.blake3,
        )
        .await?;
        Ok(S3Response::new(PutObjectOutput {
            e_tag: Some(ETag::Strong(etag)),
            ..Default::default()
        }))
    }

    /// Writes a completed multipart upload as table file `key`. The caller
    /// has checked the parts against the upload and bounded their size.
    pub(super) async fn table_complete(
        &self,
        repository: &Repository,
        key: &str,
        store: crab_storage::Store,
        parts: Vec<ObjectPath>,
        size: u64,
        checksums: &RequestChecksums,
    ) -> S3Result<String> {
        let _write = Arc::clone(&self.server.iceberg.table_writes)
            .try_acquire_owned()
            .map_err(|_| busy())?;
        let (content, digests) =
            Content::parts(&self.server, repository, store, parts, size).await?;
        checksums.verify(&digests)?;
        store_once(&self.server, repository, key, content, digests.blake3).await
    }

    /// V1 exposes raw markers. V2 authenticates the last emitted key or
    /// common prefix under this repository placement and listing scope.
    pub(super) async fn table_keys(
        &self,
        principal: &Principal,
        id: Uuid,
        input: &ListObjectsV2Input,
        v2: bool,
        limit: usize,
    ) -> S3Result<Page> {
        let (repository, _) = self.table_repository(principal, id).await?;
        let prefix = input.prefix.as_deref().unwrap_or("");
        let delimiter = input.delimiter.as_deref() == Some("/");
        let scope = format!(
            "table-list-v2/{id}/{}/{}/{delimiter}/{prefix}",
            repository.ownership_epoch,
            repository.identity.placement_generation()
        );
        let key = blake3::keyed_hash(&self.server.cursor_key, scope.as_bytes());
        let _read = self.table_read()?;
        // Cold listings can walk a whole folder. Reserve capacity for
        // point reads even when many clients enumerate a large table.
        let _scan = self.table_scans.try_acquire().map_err(|_| busy())?;
        let page = self
            .table_listings
            .page(&repository.layout, input, v2, limit, key);
        tokio::time::timeout(Duration::from_secs(120), page)
            .await
            .map_err(|_| busy())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn table_reads_skip_head_only_for_unconditional_full_gets() {
        use crab_storage::StorageReadKind::{Head, Stream};
        use std::sync::Mutex;

        let requests = Arc::new(Mutex::new(Vec::new()));
        let observed = requests.clone();
        let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
            .with_read_request_observer(Arc::new(move |kind| observed.lock().unwrap().push(kind)));
        let path = ObjectPath::from("tables/example");
        store
            .put(&path, bytes::Bytes::from_static(b"abcdef"))
            .await
            .unwrap();
        let permits = Arc::new(tokio::sync::Semaphore::new(1));
        let request = || {
            GetObjectInput::builder()
                .bucket("test".into())
                .key("example".into())
                .build()
                .unwrap()
        };
        for (range, expected, reads) in [
            (None, &b"abcdef"[..], vec![Stream]),
            (
                Some(s3s::dto::Range::Suffix { length: 2 }),
                &b"ef"[..],
                vec![Head, Stream],
            ),
        ] {
            let mut input = request();
            input.range = range;
            let permit = permits.clone().try_acquire_owned().unwrap();
            let response = open_get(&store, &path, input, permit).await.unwrap();
            assert_eq!(permits.available_permits(), 0);
            let mut body = response.output.body.unwrap();
            let mut actual = Vec::new();
            while let Some(chunk) = body.next().await {
                actual.extend_from_slice(&chunk.unwrap());
            }
            assert_eq!(actual, expected);
            assert_eq!(std::mem::take(&mut *requests.lock().unwrap()), reads);
        }
        let mut stale = request();
        stale.if_match = Some(s3s::dto::ETagCondition::ETag(ETag::Strong("stale".into())));
        let permit = permits.clone().try_acquire_owned().unwrap();
        assert!(matches!(open_get(&store, &path, stale, permit).await,
            Err(error) if error.code() == &S3ErrorCode::PreconditionFailed));
        assert_eq!(*requests.lock().unwrap(), [Head]);
        assert_eq!(permits.available_permits(), 1);
    }

    #[test]
    fn keys_sit_below_a_table() {
        let table = "0190f3c1-a2b3-7000-8000-00000000001a";
        for key in [
            format!("{table}/metadata/00000-x.metadata.json"),
            format!("{table}/data/day=2026-12-06/00000-0-x.parquet"),
            format!("{table}/data/name=a%2Fb/file.parquet"),
        ] {
            assert!(table_file(&key), "{key}");
        }
        for key in [
            table.to_owned(),
            format!("{table}/"),
            format!("{table}/data//file"),
            format!("{table}/data/../file"),
            format!("{table}/./file"),
            format!("{}/file", table.to_ascii_uppercase()),
            "0190f3c1a2b37000800000000000001a/file".to_owned(),
            format!("{table}/a\nb"),
            format!("{table}/{}", "a".repeat(MAX_KEY_BYTES)),
        ] {
            assert!(!table_file(&key), "{key}");
        }
    }
}
