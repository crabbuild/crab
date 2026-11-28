//! Object reads.
//!
//! A read pins one commit of the requested ref, which supplies the content,
//! size, ETag (the blob's object ID), and `Last-Modified` (the commit time).

use std::sync::Arc;

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::IntoResponse,
};
use crab_remote_git::{
    BlobMetadata, ContentClassification, EntryKind, Error as ReadError, GitPath, OperationKind,
    Revision,
};
use crab_s3_gateway::{
    namespace,
    protocol::{self, ConditionContext},
};
use gix_hash::ObjectId;
use s3s::{
    S3Error, S3Request, S3Response, S3Result,
    dto::{
        ETag, GetObjectInput, GetObjectOutput, HeadObjectInput, HeadObjectOutput, StreamingBlob,
        Timestamp,
    },
    s3_error,
};

use super::{Tenants, busy, principal, read_error, response_error, service_error, split_key};
use crate::{
    api::{
        artifact_content::{self, Kind as StoredKind},
        read_admission,
    },
    auth::Principal,
    repository::Repository,
};

/// One object as the commit a read pinned holds it.
struct Located {
    repository: Arc<Repository>,
    principal: Principal,
    commit: ObjectId,
    modified: Timestamp,
    metadata: BlobMetadata,
    path: GitPath,
    /// Ordinary Git content, when the read asked for it.
    content: Option<bytes::Bytes>,
}

impl Located {
    fn size(&self) -> u64 {
        self.metadata.logical_size.unwrap_or(self.metadata.git_size)
    }

    fn etag(&self) -> String {
        self.metadata.oid.to_string()
    }
}

/// A requested byte range resolved against an object's size.
fn selection(
    range: Option<&s3s::dto::Range>,
    part_number: Option<i32>,
    size: u64,
) -> S3Result<Option<std::ops::Range<u64>>> {
    // A single-part object is its own first and only part.
    match part_number {
        None | Some(1) => {}
        Some(_) => return Err(s3_error!(InvalidRange, "A single-part object has one part")),
    }
    range
        .map(|range| range.check(size))
        .transpose()
        .map_err(|_| s3_error!(InvalidRange))
}

fn content_range(range: &std::ops::Range<u64>, size: u64) -> String {
    format!("bytes {}-{}/{size}", range.start, range.end - 1)
}

/// Read failures that mean the key names no object.
fn missing_or(error: ReadError) -> S3Error {
    match crate::api::revalidation::shared_cause(&error) {
        ReadError::PathNotFound
        | ReadError::EntryNotBlob { .. }
        | ReadError::PathComponentNotTree { .. }
        | ReadError::EmptyRepository
        | ReadError::InvalidPath { .. }
        | ReadError::Revision { .. } => s3_error!(NoSuchKey),
        _ => read_error(error),
    }
}

impl Tenants {
    async fn locate(
        &self,
        principal: &Principal,
        bucket: &str,
        key: &str,
        read_content: bool,
    ) -> S3Result<Located> {
        let (name, rest) = split_key(key).ok_or_else(|| s3_error!(NoSuchKey))?;
        let address = namespace::object_address(rest).map_err(protocol::namespace_error)?;
        let (repository, principal) = self
            .admit(principal, bucket, name)
            .await?
            .ok_or_else(|| s3_error!(NoSuchKey))?;
        let revision = Revision::parse(&address.reference).map_err(missing_or)?;
        let cancellation = self.server.cancellation.child_token();
        let _cancel_on_drop = cancellation.clone().drop_guard();
        // Revalidation observes the latest publication, so a read follows
        // every write that completed before it.
        let git = repository
            .revalidate(&self.server, &cancellation)
            .await
            .map_err(service_error)?
            .git;
        let operation = git
            .operation(OperationKind::Content, &cancellation)
            .await
            .map_err(read_error)?;
        let located = async {
            let snapshot = git.snapshot(&revision, &operation).await?;
            let metadata = snapshot.blob_metadata(&address.path, &operation).await?;
            let commit = snapshot.commit(&operation).await?;
            let content = if read_content
                && metadata.kind == EntryKind::Blob
                && metadata.classification == ContentClassification::OrdinaryGit
            {
                Some(snapshot.read_blob(&address.path, &operation).await?.bytes)
            } else {
                None
            };
            Ok((
                snapshot.commit_oid(),
                commit.committer.seconds,
                metadata,
                content,
            ))
        }
        .await;
        let (commit, seconds, metadata, content) =
            operation.finish(located).await.map_err(missing_or)?;
        // Symbolic links are tree entries, not objects.
        if metadata.kind != EntryKind::Blob {
            return Err(s3_error!(NoSuchKey));
        }
        Ok(Located {
            repository,
            principal,
            commit,
            modified: protocol::timestamp(seconds)?,
            metadata,
            path: address.path,
            content,
        })
    }

    pub(super) async fn head(
        &self,
        req: S3Request<HeadObjectInput>,
    ) -> S3Result<S3Response<HeadObjectOutput>> {
        protocol::reject_head_extensions(&req.input)?;
        let principal = principal(&req)?;
        let _admission = read_admission::acquire_metadata(&self.server).map_err(|_| busy())?;
        let located = self
            .locate(&principal, &req.input.bucket, &req.input.key, false)
            .await?;
        let etag = located.etag();
        protocol::evaluate_conditions(
            req.input.if_match.as_ref(),
            req.input.if_none_match.as_ref(),
            req.input.if_modified_since.as_ref(),
            req.input.if_unmodified_since.as_ref(),
            &etag,
            &located.modified,
            ConditionContext::Read,
        )?;
        let size = located.size();
        let range = selection(req.input.range.as_ref(), req.input.part_number, size)?;
        let length = range.as_ref().map_or(size, |range| range.end - range.start);
        let input = req.input;
        Ok(S3Response::new(HeadObjectOutput {
            accept_ranges: Some("bytes".to_owned()),
            content_length: Some(i64::try_from(length).map_err(|_| s3_error!(InternalError))?),
            content_range: range.as_ref().map(|range| content_range(range, size)),
            content_type: input
                .response_content_type
                .or_else(|| Some("application/octet-stream".to_owned())),
            cache_control: input.response_cache_control,
            content_disposition: input.response_content_disposition,
            content_encoding: input.response_content_encoding,
            content_language: input.response_content_language,
            expires: input.response_expires,
            e_tag: Some(ETag::Strong(etag)),
            last_modified: Some(located.modified),
            ..Default::default()
        }))
    }

    pub(super) async fn get(
        &self,
        req: S3Request<GetObjectInput>,
    ) -> S3Result<S3Response<GetObjectOutput>> {
        protocol::reject_get_extensions(&req.input)?;
        let principal = principal(&req)?;
        let admission = read_admission::acquire_bulk(&self.server).map_err(|_| busy())?;
        let located = self
            .locate(&principal, &req.input.bucket, &req.input.key, true)
            .await?;
        let etag = located.etag();
        protocol::evaluate_conditions(
            req.input.if_match.as_ref(),
            req.input.if_none_match.as_ref(),
            req.input.if_modified_since.as_ref(),
            req.input.if_unmodified_since.as_ref(),
            &etag,
            &located.modified,
            ConditionContext::Read,
        )?;
        let size = located.size();
        let range = selection(req.input.range.as_ref(), req.input.part_number, size)?;
        let body = match &located.content {
            Some(bytes) => {
                let bytes = match &range {
                    Some(range) => bytes.slice(
                        usize::try_from(range.start).map_err(|_| s3_error!(InternalError))?
                            ..usize::try_from(range.end).map_err(|_| s3_error!(InternalError))?,
                    ),
                    None => bytes.clone(),
                };
                // The admission bounds concurrent payloads through the last byte.
                read_admission::retain(Body::from(bytes).into_response(), admission).into_body()
            }
            None => {
                let kind = match located.metadata.classification {
                    ContentClassification::LfsPointer => StoredKind::Lfs,
                    ContentClassification::CrabPointer => StoredKind::Crab,
                    _ => return Err(s3_error!(InternalError)),
                };
                let mut headers = HeaderMap::new();
                if let Some(range) = &range {
                    let value = format!("bytes={}-{}", range.start, range.end - 1);
                    headers.insert(
                        header::RANGE,
                        HeaderValue::from_str(&value).map_err(|_| s3_error!(InternalError))?,
                    );
                }
                let response = artifact_content::stored_content(
                    &self.server,
                    &located.principal,
                    &located.repository,
                    kind,
                    &Revision::Commit(located.commit),
                    &located.path,
                    Method::GET,
                    &headers,
                )
                .await
                .map_err(|error| response_error(error.into_response()))?;
                // Stored-content transfers hold their own transfer capacity.
                drop(admission);
                if !matches!(
                    response.status(),
                    StatusCode::OK | StatusCode::PARTIAL_CONTENT
                ) {
                    return Err(response_error(response));
                }
                response.into_body()
            }
        };
        let length = range.as_ref().map_or(size, |range| range.end - range.start);
        let input = req.input;
        Ok(S3Response::new(GetObjectOutput {
            body: Some(StreamingBlob::from(s3s::Body::http_body_unsync(body))),
            accept_ranges: Some("bytes".to_owned()),
            content_length: Some(i64::try_from(length).map_err(|_| s3_error!(InternalError))?),
            content_range: range.as_ref().map(|range| content_range(range, size)),
            content_type: input
                .response_content_type
                .or_else(|| Some("application/octet-stream".to_owned())),
            cache_control: input.response_cache_control,
            content_disposition: input.response_content_disposition,
            content_encoding: input.response_content_encoding,
            content_language: input.response_content_language,
            expires: input.response_expires,
            e_tag: Some(ETag::Strong(etag)),
            last_modified: Some(located.modified),
            ..Default::default()
        }))
    }
}
