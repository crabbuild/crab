//! Object writes.
//!
//! Each successful write publishes one commit through native publication, so
//! every policy that applies to a Git push applies to S3 writes too.

use std::{sync::Arc, time::Duration};

use axum::response::IntoResponse;
use base64::Engine as _;
use crab_remote::objects::{TreeEdits, object_id};
use crab_remote_git::{
    ContentClassification, EntryKind, EntryMode, Error as ReadError, GitPath, OperationContext,
    OperationKind, RemoteGitRepository, Revision,
};
use crab_s3_gateway::{namespace, protocol};
use futures_util::StreamExt;
use gix_hash::ObjectId;
use gix_object::{Kind, tree};
use md5::{Digest, Md5};
use s3s::{
    S3Error, S3ErrorCode, S3Request, S3Response, S3Result,
    dto::{
        DeleteObjectInput, DeleteObjectOutput, DeleteObjectsInput, DeleteObjectsOutput,
        DeletedObject, ETag, ETagCondition, Error as KeyError, PutObjectInput, PutObjectOutput,
        StreamingBlob,
    },
    s3_error,
};

use super::{Tenants, busy, principal, read_error, response_error, service_error, split_key};
use crate::{
    auth::Principal,
    git::{
        objects::commit_bytes,
        receive::{self, ReceiveError},
    },
    repository::Repository,
};

/// Single-part writes up to this size store a Git blob. Larger content needs
/// Git LFS, which S3 writes do not produce yet.
const MAX_INLINE_OBJECT_BYTES: usize = 32 * 1024 * 1024;
const BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
// A write rebuilds on the new head when another writer moved the branch.
const PUBLISH_ATTEMPTS: usize = 4;
const MAX_DELETE_KEYS: usize = 1000;
/// The empty blob's object ID, which a folder marker reports as its ETag.
const EMPTY_BLOB: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";

fn read_only() -> S3Error {
    s3_error!(
        AccessDenied,
        "Tags and commits are read-only; write to a branch"
    )
}

impl Tenants {
    /// Admits a writer to one repository. A missing, unreadable, and
    /// read-only repository refuse alike, so writes reveal no repository.
    async fn writer(
        &self,
        principal: &Principal,
        bucket: &str,
        name: &str,
    ) -> S3Result<(Arc<Repository>, Principal)> {
        let denied = || {
            s3_error!(
                AccessDenied,
                "This key or account cannot write to this repository"
            )
        };
        let (repository, writer) = self
            .admit(principal, bucket, name)
            .await?
            .ok_or_else(denied)?;
        if !writer.can_write(repository.id) {
            return Err(denied());
        }
        Ok((repository, writer))
    }

    pub(super) async fn put(
        &self,
        req: S3Request<PutObjectInput>,
    ) -> S3Result<S3Response<PutObjectOutput>> {
        protocol::reject_put_extensions(&req.input)?;
        let principal = principal(&req)?;
        let input = req.input;
        let (name, rest) = split_key(&input.key).ok_or_else(|| s3_error!(InvalidArgument))?;
        let marker =
            namespace::directory_marker_address(rest).map_err(protocol::namespace_error)?;
        let address = match &marker {
            Some(address) => address.clone(),
            None => namespace::object_address(rest).map_err(protocol::namespace_error)?,
        };
        let branch = address.branch.ok_or_else(read_only)?;
        let (repository, writer) = self.writer(&principal, &input.bucket, name).await?;
        if marker.is_some() {
            // Git stores no empty folders; a marker succeeds without a commit.
            if input.content_length.is_some_and(|length| length > 0) {
                return Err(s3_error!(
                    InvalidRequest,
                    "A key ending in / is a folder and cannot hold content"
                ));
            }
            if input.if_match.is_some() {
                return Err(s3_error!(PreconditionFailed));
            }
            return Ok(S3Response::new(PutObjectOutput {
                e_tag: Some(ETag::Strong(EMPTY_BLOB.to_owned())),
                ..Default::default()
            }));
        }
        let _write = Arc::clone(&self.writes)
            .try_acquire_owned()
            .map_err(|_| busy())?;
        let content = read_body(input.body, input.content_length).await?;
        verify_md5(&content, input.content_md5.as_deref())?;
        let oid = object_id(Kind::Blob, &content).map_err(|_| s3_error!(InternalError))?;
        let message = format!("Put {}", display(&address.path));
        let edit = Edit {
            path: address.path,
            change: Change::Put {
                content,
                if_match: input.if_match,
                if_none_match: input.if_none_match,
            },
        };
        self.publish(&repository, writer, &branch, vec![edit], &message)
            .await?;
        Ok(S3Response::new(PutObjectOutput {
            e_tag: Some(ETag::Strong(oid.to_string())),
            ..Default::default()
        }))
    }

    pub(super) async fn delete(
        &self,
        req: S3Request<DeleteObjectInput>,
    ) -> S3Result<S3Response<DeleteObjectOutput>> {
        protocol::reject_delete_extensions(&req.input)?;
        let principal = principal(&req)?;
        let input = req.input;
        let (name, rest) = split_key(&input.key).ok_or_else(|| s3_error!(InvalidArgument))?;
        let marker =
            namespace::directory_marker_address(rest).map_err(protocol::namespace_error)?;
        let address = match &marker {
            Some(address) => address.clone(),
            None => namespace::object_address(rest).map_err(protocol::namespace_error)?,
        };
        let branch = address.branch.ok_or_else(read_only)?;
        let (repository, writer) = self.writer(&principal, &input.bucket, name).await?;
        if marker.is_some() {
            return Ok(S3Response::new(DeleteObjectOutput::default()));
        }
        let message = format!("Delete {}", display(&address.path));
        let edit = Edit {
            path: address.path,
            change: Change::Delete {
                if_match: input.if_match,
            },
        };
        self.publish(&repository, writer, &branch, vec![edit], &message)
            .await?;
        Ok(S3Response::new(DeleteObjectOutput::default()))
    }

    /// Deletes up to 1000 keys, publishing one commit per repository branch.
    pub(super) async fn delete_many(
        &self,
        req: S3Request<DeleteObjectsInput>,
    ) -> S3Result<S3Response<DeleteObjectsOutput>> {
        if req.input.bypass_governance_retention.is_some()
            || req.input.expected_bucket_owner.is_some()
            || req.input.mfa.is_some()
            || req.input.request_payer.is_some()
        {
            return Err(s3_error!(NotImplemented));
        }
        let principal = principal(&req)?;
        let input = req.input;
        if input.delete.objects.len() > MAX_DELETE_KEYS {
            return Err(s3_error!(
                MalformedXML,
                "Delete at most 1000 keys per request"
            ));
        }
        let quiet = input.delete.quiet.unwrap_or(false);
        let mut deleted = Vec::new();
        let mut errors = Vec::new();
        let mut groups = std::collections::BTreeMap::<(String, String), Vec<(String, Edit)>>::new();
        for object in input.delete.objects {
            let key = object.key;
            let edit = (|| {
                if object.version_id.is_some() {
                    return Err(s3_error!(NotImplemented));
                }
                let (name, rest) = split_key(&key).ok_or_else(|| s3_error!(InvalidArgument))?;
                let marker =
                    namespace::directory_marker_address(rest).map_err(protocol::namespace_error)?;
                let address = match &marker {
                    Some(address) => address.clone(),
                    None => namespace::object_address(rest).map_err(protocol::namespace_error)?,
                };
                let branch = address.branch.ok_or_else(read_only)?;
                Ok((name.to_owned(), branch, marker.is_some(), address.path))
            })();
            match edit {
                Ok((_, _, true, _)) => deleted.push(key),
                Ok((name, branch, false, path)) => {
                    let edit = Edit {
                        path,
                        change: Change::Delete {
                            if_match: protocol::multi_delete_condition(object.e_tag),
                        },
                    };
                    groups.entry((name, branch)).or_default().push((key, edit));
                }
                Err(error) => errors.push(key_error(key, &error)),
            }
        }
        for ((name, branch), entries) in groups {
            let (keys, edits): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
            let result = async {
                let (repository, writer) = self.writer(&principal, &input.bucket, &name).await?;
                let message = match edits.as_slice() {
                    [edit] => format!("Delete {}", display(&edit.path)),
                    edits => format!("Delete {} objects", edits.len()),
                };
                self.publish(&repository, writer, &branch, edits, &message)
                    .await
            }
            .await;
            match result {
                Ok(()) => deleted.extend(keys),
                Err(error) => errors.extend(keys.into_iter().map(|key| key_error(key, &error))),
            }
        }
        Ok(S3Response::new(DeleteObjectsOutput {
            deleted: (!quiet).then(|| {
                deleted
                    .into_iter()
                    .map(|key| DeletedObject {
                        key: Some(key),
                        ..Default::default()
                    })
                    .collect()
            }),
            errors: (!errors.is_empty()).then_some(errors),
            ..Default::default()
        }))
    }

    /// Publishes one commit applying `edits` to `branch`, rebuilt on the new
    /// head when another writer moves the branch first. Edits that change
    /// nothing publish nothing.
    async fn publish(
        &self,
        repository: &Repository,
        writer: Principal,
        branch: &str,
        edits: Vec<Edit>,
        message: &str,
    ) -> S3Result<()> {
        let actor =
            crate::app::actor(&writer).map_err(|error| response_error(error.into_response()))?;
        let key = (
            repository.config.owner.clone(),
            repository.config.name.clone(),
        );
        let mut attempt = 0;
        loop {
            attempt += 1;
            let cancellation = self.server.cancellation.child_token();
            let _cancel_on_drop = cancellation.clone().drop_guard();
            let git = repository
                .open_current(&self.server, self.server.options, &cancellation)
                .await
                .map_err(service_error)?;
            let head = git
                .refs()
                .entries
                .iter()
                .find(|reference| reference.name == branch)
                .map(|reference| reference.target);
            let seconds = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| s3_error!(InternalError))?
                .as_secs();
            let operation = git
                .operation(OperationKind::Repository, &cancellation)
                .await
                .map_err(read_error)?;
            let built = build(&git, &operation, head, &edits, &actor, seconds, message).await;
            let Some((commit, objects)) = finish(operation, built).await? else {
                return Ok(());
            };
            let update = crab_git::receive_plan::RefUpdate {
                name: branch.to_owned(),
                old: head,
                new: Some(commit),
            };
            match receive::publish_objects(
                Arc::clone(&self.server),
                writer.clone(),
                key.clone(),
                update,
                objects,
                None,
            )
            .await
            {
                Ok(()) => return Ok(()),
                Err(error) if branch_moved(&error) && attempt < PUBLISH_ATTEMPTS => continue,
                Err(error) => return Err(publication_error(&error)),
            }
        }
    }
}

enum Change {
    Put {
        content: Vec<u8>,
        if_match: Option<ETagCondition>,
        if_none_match: Option<ETagCondition>,
    },
    Delete {
        if_match: Option<ETagCondition>,
    },
}

struct Edit {
    path: GitPath,
    change: Change,
}

/// Why a write cannot apply to the head it builds on.
enum Refusal {
    S3(S3Error),
    Read(ReadError),
    Build(crab_remote::objects::Error),
}

impl From<ReadError> for Refusal {
    fn from(error: ReadError) -> Self {
        Self::Read(error)
    }
}

impl From<crab_remote::objects::Error> for Refusal {
    fn from(error: crab_remote::objects::Error) -> Self {
        Self::Build(error)
    }
}

impl From<S3Error> for Refusal {
    fn from(error: S3Error) -> Self {
        Self::S3(error)
    }
}

type Built = Option<(ObjectId, Vec<(Kind, Vec<u8>)>)>;

/// Builds the commit applying `edits` to `head`, or `None` when the tree
/// would not change. Conditions evaluate against `head`.
async fn build(
    git: &RemoteGitRepository,
    operation: &OperationContext,
    head: Option<ObjectId>,
    edits: &[Edit],
    actor: &crate::auth::Identity,
    seconds: u64,
    message: &str,
) -> Result<Built, Refusal> {
    let snapshot = match head {
        Some(head) => Some(git.snapshot(&Revision::Commit(head), operation).await?),
        None => None,
    };
    let mut tree_edits = TreeEdits::default();
    let mut objects = Vec::new();
    let mut edited = false;
    let mut changed = std::collections::BTreeSet::new();
    for edit in edits {
        let existing = match &snapshot {
            None => Existing::Absent,
            Some(snapshot) => match snapshot.entry(&edit.path, operation).await {
                Ok(None) => Existing::Absent,
                Ok(Some(entry)) if entry.kind == EntryKind::Blob => {
                    let metadata = snapshot.blob_metadata(&edit.path, operation).await?;
                    Existing::Blob(entry.oid, entry.mode, metadata.classification)
                }
                Ok(Some(entry)) => Existing::Other(entry.kind),
                Err(ReadError::PathComponentNotTree { .. }) => Existing::UnderFile,
                Err(error) => return Err(error.into()),
            },
        };
        // DeleteObjects may name one key twice; S3 deletes it once.
        if !changed.insert(edit.path.as_bytes().to_vec()) {
            continue;
        }
        match &edit.change {
            Change::Put {
                content,
                if_match,
                if_none_match,
            } => {
                let current = match existing {
                    Existing::Blob(oid, mode, classification) => {
                        if classification != ContentClassification::OrdinaryGit {
                            return Err(s3_error!(
                                NotImplemented,
                                "S3 cannot replace a Git LFS or Crab stored file yet"
                            )
                            .into());
                        }
                        Some((oid, mode))
                    }
                    Existing::Absent => None,
                    Existing::Other(EntryKind::Tree) => {
                        return Err(s3_error!(
                            InvalidRequest,
                            "A folder already uses this key; Git cannot store both"
                        )
                        .into());
                    }
                    Existing::Other(_) => {
                        return Err(s3_error!(
                            InvalidRequest,
                            "A link or submodule already uses this key"
                        )
                        .into());
                    }
                    Existing::UnderFile => {
                        return Err(s3_error!(
                            InvalidRequest,
                            "A file already uses a folder in this key; Git cannot store both"
                        )
                        .into());
                    }
                };
                write_conditions(
                    current.map(|(oid, _)| oid),
                    if_match.as_ref(),
                    if_none_match.as_ref(),
                )?;
                let oid =
                    object_id(Kind::Blob, content).map_err(crab_remote::objects::Error::from)?;
                if current.is_some_and(|(current, _)| current == oid) {
                    continue;
                }
                let mode = match current {
                    Some((_, EntryMode::Executable)) => tree::EntryKind::BlobExecutable,
                    _ => tree::EntryKind::Blob,
                };
                objects.push((Kind::Blob, content.clone()));
                tree_edits.insert(&edit.path, Some((mode.into(), oid)))?;
                edited = true;
            }
            Change::Delete { if_match } => {
                let Existing::Blob(oid, _, _) = existing else {
                    // Deleting an absent key succeeds, as on S3.
                    if if_match.is_some() {
                        return Err(s3_error!(NoSuchKey).into());
                    }
                    continue;
                };
                write_conditions(Some(oid), if_match.as_ref(), None)?;
                tree_edits.insert(&edit.path, None)?;
                edited = true;
            }
        }
    }
    if !edited {
        return Ok(None);
    }
    let root = match &snapshot {
        Some(snapshot) => {
            tree_edits
                .apply(operation, snapshot.root_tree_oid(), &mut objects)
                .await?
        }
        // An absent branch starts as a root commit, as on the S3 gateway.
        None => tree_edits.apply_to_empty(&mut objects).await?,
    };
    let parents: Vec<_> = head.into_iter().collect();
    let commit = commit_bytes(root, &parents, actor, message, seconds)?;
    let oid = object_id(Kind::Commit, &commit).map_err(crab_remote::objects::Error::from)?;
    objects.push((Kind::Commit, commit));
    Ok(Some((oid, objects)))
}

/// What the head holds at an edited key.
enum Existing {
    Absent,
    Blob(ObjectId, EntryMode, ContentClassification),
    Other(EntryKind),
    /// A parent folder of the key is a file.
    UnderFile,
}

/// Evaluates `If-Match` and `If-None-Match` against the object a write
/// replaces, as S3 conditional writes do.
fn write_conditions(
    current: Option<ObjectId>,
    if_match: Option<&ETagCondition>,
    if_none_match: Option<&ETagCondition>,
) -> S3Result<()> {
    if let Some(condition) = if_match {
        let Some(current) = current else {
            return Err(s3_error!(NoSuchKey));
        };
        if let ETagCondition::ETag(expected) = condition
            && !ETag::Strong(current.to_string()).strong_cmp(expected)
        {
            return Err(s3_error!(PreconditionFailed));
        }
    }
    match if_none_match {
        None => Ok(()),
        Some(ETagCondition::Any) if current.is_some() => Err(s3_error!(PreconditionFailed)),
        Some(ETagCondition::Any) => Ok(()),
        // S3 writes accept only `If-None-Match: *`.
        Some(ETagCondition::ETag(_)) => Err(s3_error!(NotImplemented)),
    }
}

async fn finish(operation: OperationContext, built: Result<Built, Refusal>) -> S3Result<Built> {
    match built {
        Ok(built) => {
            operation.finish(Ok(())).await.map_err(read_error)?;
            Ok(built)
        }
        Err(Refusal::Read(error)) => match operation.finish::<()>(Err(error)).await {
            Err(error) => Err(read_error(error)),
            Ok(()) => Err(s3_error!(InternalError)),
        },
        Err(refusal) => {
            operation.finish(Ok(())).await.map_err(read_error)?;
            Err(match refusal {
                Refusal::S3(error) => error,
                Refusal::Build(crab_remote::objects::Error::Remote(error)) => read_error(error),
                Refusal::Build(_) | Refusal::Read(_) => s3_error!(InternalError),
            })
        }
    }
}

/// Whether publication lost a race to another writer of the branch.
fn branch_moved(error: &ReceiveError) -> bool {
    use crab_git::receive_plan::ReceivePlanError;
    matches!(
        error,
        ReceiveError::BranchChanged
            | ReceiveError::Graph(
                ReceivePlanError::Stale { .. } | ReceivePlanError::NonFastForward { .. }
            )
            | ReceiveError::Write(crab_write::WriteError::RefChanged { .. })
    )
}

/// The S3 answer to a refused or failed publication, naming the policy.
fn publication_error(error: &ReceiveError) -> S3Error {
    use crab_git::receive_plan::ReceivePlanError;
    let (code, message): (S3ErrorCode, &str) = match error {
        ReceiveError::Forbidden | ReceiveError::NotFound => {
            (S3ErrorCode::AccessDenied, "Write access is required")
        }
        ReceiveError::Protected => (
            S3ErrorCode::AccessDenied,
            "This branch is protected; change it through a pull request",
        ),
        ReceiveError::Archived => (
            S3ErrorCode::AccessDenied,
            "This repository is archived and read-only",
        ),
        ReceiveError::Locked => (
            S3ErrorCode::AccessDenied,
            "This path is locked by another user",
        ),
        ReceiveError::RefRule(message) => (S3ErrorCode::AccessDenied, message),
        ReceiveError::Graph(ReceivePlanError::Namespace(_))
        | ReceiveError::Write(crab_write::WriteError::Namespace(_)) => (
            S3ErrorCode::InvalidRequest,
            "The branch name conflicts with another branch",
        ),
        ReceiveError::Busy => (S3ErrorCode::SlowDown, "Git writes are busy; retry shortly"),
        ReceiveError::TooLarge => (S3ErrorCode::EntityTooLarge, "The commit is too large"),
        error if branch_moved(error) => (
            S3ErrorCode::OperationAborted,
            "Concurrent writes kept moving the branch; retry",
        ),
        _ => {
            tracing::error!(error = ?error, "S3 publication failed");
            (
                S3ErrorCode::InternalError,
                "The write could not be published",
            )
        }
    };
    S3Error::with_message(code, message.to_owned())
}

fn key_error(key: String, error: &S3Error) -> KeyError {
    KeyError {
        code: Some(error.code().as_str().to_owned()),
        message: error.message().map(str::to_owned),
        key: Some(key),
        ..Default::default()
    }
}

/// A path for a commit message; non-UTF-8 bytes cannot reach S3 keys.
fn display(path: &GitPath) -> String {
    String::from_utf8_lossy(path.as_bytes()).into_owned()
}

/// Reads a write's content, bounded by the inline limit and an idle timeout.
async fn read_body(body: Option<StreamingBlob>, declared: Option<i64>) -> S3Result<Vec<u8>> {
    if declared.is_some_and(|length| length > MAX_INLINE_OBJECT_BYTES as i64) {
        return Err(too_large());
    }
    let Some(mut body) = body else {
        return Ok(Vec::new());
    };
    let mut content = Vec::new();
    loop {
        let chunk = tokio::time::timeout(BODY_IDLE_TIMEOUT, body.next())
            .await
            .map_err(|_| s3_error!(RequestTimeout))?;
        let Some(chunk) = chunk else {
            return Ok(content);
        };
        // s3s reports payload signature and hash failures as S3 errors.
        let chunk = chunk.map_err(|error| match error.downcast::<S3Error>() {
            Ok(error) => *error,
            Err(_) => s3_error!(IncompleteBody),
        })?;
        if content.len() + chunk.len() > MAX_INLINE_OBJECT_BYTES {
            return Err(too_large());
        }
        content.extend_from_slice(&chunk);
    }
}

fn too_large() -> S3Error {
    s3_error!(
        EntityTooLarge,
        "S3 writes store Git blobs up to 32 MiB; push larger files with Git LFS"
    )
}

fn verify_md5(content: &[u8], expected: Option<&str>) -> S3Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let expected = base64::engine::general_purpose::STANDARD
        .decode(expected)
        .map_err(|_| s3_error!(InvalidDigest))?;
    if expected.as_slice() != Md5::digest(content).as_slice() {
        return Err(s3_error!(BadDigest));
    }
    Ok(())
}
