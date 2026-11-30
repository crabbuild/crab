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
        ETag, GetObjectInput, GetObjectOutput, GetObjectTaggingInput, GetObjectTaggingOutput,
        HeadObjectInput, HeadObjectOutput, StreamingBlob, Timestamp,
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
pub(super) struct Located {
    pub(super) repository: Arc<Repository>,
    pub(super) principal: Principal,
    pub(super) commit: ObjectId,
    pub(super) modified: Timestamp,
    pub(super) metadata: BlobMetadata,
    pub(super) path: GitPath,
    /// Ordinary Git content, when the read asked for it.
    content: Option<bytes::Bytes>,
}

impl Located {
    pub(super) fn size(&self) -> u64 {
        self.metadata.logical_size.unwrap_or(self.metadata.git_size)
    }

    pub(super) fn etag(&self) -> String {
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
    pub(super) async fn recheck_source(
        &self,
        principal: &Principal,
        original: &Repository,
    ) -> S3Result<()> {
        let Some((current, reader)) = self
            .admit(principal, &original.config.owner, &original.config.name)
            .await?
        else {
            return Err(s3_error!(NoSuchKey));
        };
        if current.id != original.id
            || current.ownership_epoch != original.ownership_epoch
            || !reader.can_read(original.id)
        {
            return Err(s3_error!(NoSuchKey));
        }
        Ok(())
    }

    /// Objects carry no tags, so a readable object reports an empty tag set.
    /// SDK copies read the source's tags before copying them.
    pub(super) async fn tagging(
        &self,
        req: S3Request<GetObjectTaggingInput>,
    ) -> S3Result<S3Response<GetObjectTaggingOutput>> {
        let input = &req.input;
        if input.expected_bucket_owner.is_some()
            || input.request_payer.is_some()
            || input.version_id.is_some()
        {
            return Err(s3_error!(NotImplemented));
        }
        let principal = principal(&req)?;
        self.locate(&principal, &input.bucket, &input.key, false)
            .await?;
        Ok(S3Response::new(GetObjectTaggingOutput {
            tag_set: Vec::new(),
            version_id: None,
        }))
    }

    pub(super) async fn locate(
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
        self.recheck_source(&principal, &repository).await?;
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
        let body = self
            .content_body(&located, range.as_ref(), Some(admission))
            .await?;
        self.recheck_source(&located.principal, &located.repository)
            .await?;
        let length = range.as_ref().map_or(size, |range| range.end - range.start);
        let input = req.input;
        Ok(S3Response::new(GetObjectOutput {
            body: Some(body),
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

    /// A located object's content, or one range of it. An admission bounds
    /// ordinary payloads through their last byte; stored-content transfers
    /// hold their own transfer capacity.
    pub(super) async fn content_body(
        &self,
        located: &Located,
        range: Option<&std::ops::Range<u64>>,
        admission: Option<read_admission::Admission>,
    ) -> S3Result<StreamingBlob> {
        let body = match &located.content {
            Some(bytes) => {
                let bytes = match range {
                    Some(range) => bytes.slice(
                        usize::try_from(range.start).map_err(|_| s3_error!(InternalError))?
                            ..usize::try_from(range.end).map_err(|_| s3_error!(InternalError))?,
                    ),
                    None => bytes.clone(),
                };
                let response = Body::from(bytes).into_response();
                match admission {
                    Some(admission) => read_admission::retain(response, admission),
                    None => response,
                }
                .into_body()
            }
            None => {
                drop(admission);
                let kind = match located.metadata.classification {
                    ContentClassification::LfsPointer => StoredKind::Lfs,
                    ContentClassification::CrabPointer => StoredKind::Crab,
                    _ => return Err(s3_error!(InternalError)),
                };
                let mut headers = HeaderMap::new();
                if let Some(range) = range {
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
                if !matches!(
                    response.status(),
                    StatusCode::OK | StatusCode::PARTIAL_CONTENT
                ) {
                    return Err(response_error(response));
                }
                response.into_body()
            }
        };
        Ok(StreamingBlob::from(s3s::Body::http_body_unsync(body)))
    }
}
