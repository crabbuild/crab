//! Object writes.
//!
//! Each successful write publishes one commit through native publication, so
//! every policy that applies to a Git push applies to S3 writes too. Content
//! takes the representation [`Content::representation`] chooses, and a Git
//! LFS object is uploaded before the commit that points at it.

use std::{sync::Arc, time::Duration};

use axum::response::IntoResponse;
use base64::Engine as _;
use crab_remote::objects::{TreeEdits, object_id};
use crab_remote_git::{
    ContentClassification, EntryKind, EntryMode, Error as ReadError, GitPath, OperationContext,
    OperationKind, RemoteGitRepository, RemoteGitSnapshot, Revision,
};
use crab_s3_gateway::{
    namespace,
    protocol::{self, ConditionContext, Digests, RequestChecksums},
};
use gix_hash::ObjectId;
use gix_object::{Kind, tree};
use s3s::{
    S3Error, S3ErrorCode, S3Request, S3Response, S3Result,
    dto::{
        CopyObjectInput, CopyObjectOutput, CopyObjectResult, CopySource, DeleteObjectInput,
        DeleteObjectOutput, DeleteObjectsInput, DeleteObjectsOutput, DeletedObject, ETag,
        ETagCondition, Error as KeyError, PutObjectInput, PutObjectOutput, Timestamp,
    },
    s3_error,
};

use super::{
    Tenants, busy,
    content::{Content, Held, MAX_PUT_BYTES, Representation},
    principal, read_error, response_error, service_error, split_key,
};
use crate::{
    auth::Principal,
    git::{
        objects::commit_bytes,
        receive::{self, ReceiveError},
    },
    repository::Repository,
};

// A write rebuilds on the new head when another writer moved the branch.
const PUBLISH_ATTEMPTS: usize = 4;
const MAX_DELETE_KEYS: usize = 1000;
/// The empty blob's object ID, which a folder marker reports as its ETag.
const EMPTY_BLOB: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";

pub(super) fn read_only() -> S3Error {
    s3_error!(
        AccessDenied,
        "Tags and commits are read-only; write to a branch"
    )
}

impl Tenants {
    /// Admits a writer to one repository. A missing, unreadable, and
    /// read-only repository refuse alike, so writes reveal no repository.
    pub(super) async fn writer(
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
        if let (Some(billing), Some(organization)) =
            (&self.server.billing, repository.owning_organization())
            && let Err(error) = billing.require_writable(organization).await
        {
            return Err(
                if matches!(
                    error,
                    crate::billing::Error::ReadOnly | crate::billing::Error::ExportExpired
                ) {
                    denied()
                } else {
                    tracing::warn!(%error, "S3 billing write admission unavailable");
                    s3_error!(
                        ServiceUnavailable,
                        "Repository write admission is temporarily unavailable"
                    )
                },
            );
        }
        Ok((repository, writer))
    }

    pub(super) async fn put(
        &self,
        req: S3Request<PutObjectInput>,
    ) -> S3Result<S3Response<PutObjectOutput>> {
        protocol::reject_put_extensions(&req.input)?;
        let principal = principal(&req)?;
        let trailers = req.trailing_headers;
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
        let write = Arc::clone(&self.writes)
            .try_acquire_owned()
            .map_err(|_| busy())?;
        let mut checksums = RequestChecksums::from(&input);
        let (content, digests) = Content::receive(
            &self.server,
            &repository,
            input.body,
            input.content_length,
            MAX_PUT_BYTES,
        )
        .await?;
        checksums.merge_trailers(trailers.as_ref())?;
        verify_digests(&digests, input.content_md5.as_deref(), &checksums)?;
        let message = format!("Put {}", display(&address.path));
        let edit = Edit {
            path: address.path,
            change: Change::Put {
                content: Box::new(content),
                if_match: input.if_match,
                if_none_match: input.if_none_match,
            },
        };
        let etag = self
            .publish_upload(repository, writer, branch, edit, message, write)
            .await?;
        Ok(S3Response::new(PutObjectOutput {
            e_tag: Some(ETag::Strong(etag)),
            ..Default::default()
        }))
    }

    /// Copies an object. Within one repository the copy reuses the stored
    /// object, LFS and Crab content included; across repositories it
    /// carries the content and takes the destination's representation.
    pub(super) async fn copy(
        &self,
        req: S3Request<CopyObjectInput>,
    ) -> S3Result<S3Response<CopyObjectOutput>> {
        let input = &req.input;
        protocol::reject_copy_extensions(input)?;
        // Objects carry no tags here, so a copy cannot set them.
        if input.tagging.is_some() {
            return Err(s3_error!(NotImplemented));
        }
        let (if_match, if_none_match) = protocol::copy_destination_conditions(&req.headers)?;
        let CopySource::Bucket {
            bucket: source_bucket,
            key: source_key,
            version_id,
        } = &input.copy_source
        else {
            return Err(s3_error!(NotImplemented));
        };
        if version_id.is_some() {
            return Err(s3_error!(NotImplemented));
        }
        let principal = principal(&req)?;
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
            ConditionContext::CopySource,
        )?;
        let (name, rest) = split_key(&input.key).ok_or_else(|| s3_error!(InvalidArgument))?;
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
        let branch = address.branch.ok_or_else(read_only)?;
        let (repository, writer) = self.writer(&principal, &input.bucket, name).await?;
        let write = Arc::clone(&self.writes)
            .try_acquire_owned()
            .map_err(|_| busy())?;
        let change = if repository.id == located.repository.id {
            Change::Link {
                oid: located.metadata.oid,
                mode: located.metadata.mode,
                classification: located.metadata.classification,
                if_match,
                if_none_match,
            }
        } else {
            let size = located.size();
            let body = self.content_body(&located, None, None).await?;
            let (content, _) = Content::receive(
                &self.server,
                &repository,
                Some(body),
                i64::try_from(size).ok(),
                MAX_PUT_BYTES,
            )
            .await?;
            Change::Put {
                content: Box::new(content),
                if_match,
                if_none_match,
            }
        };
        let message = format!("Copy {source_key} to {}", display(&address.path));
        let edit = Edit {
            path: address.path,
            change,
        };
        let etag = self
            .publish_upload(repository, writer, branch, edit, message, write)
            .await?;
        Ok(S3Response::new(CopyObjectOutput {
            copy_object_result: Some(CopyObjectResult {
                e_tag: Some(ETag::Strong(etag)),
                last_modified: Some(Timestamp::from(std::time::SystemTime::now())),
                ..Default::default()
            }),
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
                Ok(_) => deleted.extend(keys),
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

    // Once publication starts the Git worker can outlive the HTTP future.
    // Keep the content, prepared Xet files and both permits alive with it.
    pub(super) async fn publish_upload(
        &self,
        repository: Arc<Repository>,
        writer: Principal,
        branch: String,
        edit: Edit,
        message: String,
        write: tokio::sync::OwnedSemaphorePermit,
    ) -> S3Result<String> {
        let tenants = self.clone();
        self.server
            .receives
            .spawn(async move {
                let _write = write;
                tenants
                    .publish(&repository, writer, &branch, vec![edit], &message)
                    .await?
                    .ok_or_else(|| s3_error!(InternalError))
            })
            .await
            .map_err(|_| s3_error!(InternalError))?
    }

    /// Publishes one commit applying `edits` to `branch`, rebuilt on the new
    /// head when another writer moves the branch first, and returns the ETag
    /// of the object a put or copy left. Edits that change nothing publish
    /// nothing.
    pub(super) async fn publish(
        &self,
        repository: &Repository,
        writer: Principal,
        branch: &str,
        mut edits: Vec<Edit>,
        message: &str,
    ) -> S3Result<Option<String>> {
        let actor =
            crate::app::actor(&writer).map_err(|error| response_error(error.into_response()))?;
        let key = (
            repository.config.owner.clone(),
            repository.config.name.clone(),
        );
        let mut uploaded = false;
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
            let mut built =
                build_at(&git, head, &edits, &actor, seconds, message, &cancellation).await?;
            // A key that holds a Crab file stays one: chunk the content once,
            // then build again with its pointer.
            if !built.needs_xet.is_empty() {
                for &index in &built.needs_xet {
                    if let Change::Put { content, .. } = &mut edits[index].change {
                        content.prepare_xet(&self.server).await?;
                    }
                }
                built =
                    build_at(&git, head, &edits, &actor, seconds, message, &cancellation).await?;
            }
            let etag = built.etag.map(|oid| oid.to_string());
            // LFS bytes must exist before the pointer that names them
            // publishes; small content becomes LFS only when it replaces LFS.
            if built.lfs && !uploaded {
                for edit in &edits {
                    if let Change::Put { content, .. } = &edit.change {
                        content
                            .upload_lfs(&self.server, repository, &cancellation)
                            .await?;
                    }
                }
                uploaded = true;
            }
            let Some(commit) = built.commit else {
                return Ok(etag);
            };
            let update = crab_git::receive_plan::RefUpdate {
                name: branch.to_owned(),
                old: head,
                new: Some(commit),
            };
            let content = built.xet.and_then(|index| match &edits[index].change {
                Change::Put { content, .. } => content.xet_content(),
                _ => None,
            });
            match receive::publish_objects(
                Arc::clone(&self.server),
                writer.clone(),
                key.clone(),
                update,
                built.objects,
                None,
                content,
            )
            .await
            {
                Ok(()) => return Ok(etag),
                // A competing ref lease refuses admission before publication.
                // Rebuild on the next tip so conditional writes are checked again.
                Err(ReceiveError::Coordination(
                    crab_coordination::CoordinationError::PushLockHeld { ref_name, .. },
                )) if ref_name == branch => {
                    if attempt == PUBLISH_ATTEMPTS {
                        return Err(busy());
                    }
                    tokio::select! {
                        () = cancellation.cancelled() => return Err(busy()),
                        () = tokio::time::sleep(Duration::from_secs(1 << (attempt - 1))) => {}
                    }
                }
                Err(error) if error.branch_moved() && attempt < PUBLISH_ATTEMPTS => continue,
                Err(error) => return Err(publication_error(&error)),
            }
        }
    }
}

pub(super) enum Change {
    Put {
        content: Box<Content>,
        if_match: Option<ETagCondition>,
        if_none_match: Option<ETagCondition>,
    },
    /// An object this repository already stores, as a same-repository copy.
    Link {
        oid: ObjectId,
        mode: EntryMode,
        classification: ContentClassification,
        if_match: Option<ETagCondition>,
        if_none_match: Option<ETagCondition>,
    },
    Delete {
        if_match: Option<ETagCondition>,
    },
}

pub(super) struct Edit {
    pub(super) path: GitPath,
    pub(super) change: Change,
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

/// A commit built from a set of edits.
struct Built {
    /// The commit, or `None` when the tree is unchanged.
    commit: Option<ObjectId>,
    /// The commit's new objects; empty without a commit.
    objects: Vec<(Kind, Vec<u8>)>,
    /// The object a put or copy leaves at its key.
    etag: Option<ObjectId>,
    /// Whether a put stores its content as a Git LFS object.
    lfs: bool,
    /// The edit whose prepared Xet artifacts the commit's Crab pointer needs.
    xet: Option<usize>,
    /// Edits replacing a Crab file whose content still needs chunking; the
    /// commit is not built until they are prepared.
    needs_xet: Vec<usize>,
}

/// Builds `edits` on `head` within one read operation.
async fn build_at(
    git: &RemoteGitRepository,
    head: Option<ObjectId>,
    edits: &[Edit],
    actor: &crate::auth::Identity,
    seconds: u64,
    message: &str,
    cancellation: &tokio_util::sync::CancellationToken,
) -> S3Result<Built> {
    let operation = git
        .operation(OperationKind::Repository, cancellation)
        .await
        .map_err(read_error)?;
    let built = build(git, &operation, head, edits, actor, seconds, message).await;
    finish(operation, built).await
}

/// Builds the commit applying `edits` to `head`. Conditions evaluate against
/// `head`.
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
    let mut etag = None;
    let mut lfs = false;
    let mut xet = None;
    let mut needs_xet = Vec::new();
    let mut changed = std::collections::BTreeSet::new();
    for (index, edit) in edits.iter().enumerate() {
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
        let (oid, mode, track) = match &edit.change {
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
                continue;
            }
            Change::Put {
                content,
                if_match,
                if_none_match,
            } => {
                let current = replaced(&existing)?;
                write_conditions(
                    current.map(|(oid, _, _)| oid),
                    if_match.as_ref(),
                    if_none_match.as_ref(),
                )?;
                let held = match current {
                    Some((_, _, ContentClassification::LfsPointer)) => Held::Lfs,
                    Some((_, _, ContentClassification::CrabPointer)) => Held::Crab,
                    _ => Held::Other,
                };
                let Some(representation) = content.representation(held) else {
                    needs_xet.push(index);
                    continue;
                };
                let (bytes, track, native) = match representation {
                    Representation::Blob(bytes) => (bytes.to_vec(), None, false),
                    Representation::Lfs { track } => {
                        lfs = true;
                        (
                            content.lfs_pointer(),
                            track.then_some(protocol::lfs_attributes_line as fn(&[u8]) -> String),
                            false,
                        )
                    }
                    // The key's existing rules already filter it with Crab.
                    Representation::Crab(pointer) => (pointer, None, true),
                };
                let oid =
                    object_id(Kind::Blob, &bytes).map_err(crab_remote::objects::Error::from)?;
                etag = Some(oid);
                if current.is_some_and(|(current, _, _)| current == oid) {
                    continue;
                }
                // Only a pointer the commit changes may carry its artifacts.
                if native {
                    xet = Some(index);
                }
                objects.push((Kind::Blob, bytes));
                let executable = current.is_some_and(|(_, mode, _)| mode == EntryMode::Executable);
                (oid, executable, track)
            }
            Change::Link {
                oid,
                mode,
                classification,
                if_match,
                if_none_match,
            } => {
                let current = replaced(&existing)?;
                write_conditions(
                    current.map(|(oid, _, _)| oid),
                    if_match.as_ref(),
                    if_none_match.as_ref(),
                )?;
                etag = Some(*oid);
                if current.is_some_and(|(current, _, _)| current == *oid) {
                    continue;
                }
                // A stored file stays stored at its new key only if Git
                // clients filter that key too.
                let track = match classification {
                    ContentClassification::LfsPointer => {
                        Some(protocol::lfs_attributes_line as fn(&[u8]) -> String)
                    }
                    ContentClassification::CrabPointer => {
                        Some(protocol::crab_attributes_line as fn(&[u8]) -> String)
                    }
                    _ => None,
                };
                (*oid, *mode == EntryMode::Executable, track)
            }
        };
        let kind = if mode {
            tree::EntryKind::BlobExecutable
        } else {
            tree::EntryKind::Blob
        };
        tree_edits.insert(&edit.path, Some((kind.into(), oid)))?;
        if let Some(line) = track {
            track_path(
                snapshot.as_ref(),
                operation,
                &edit.path,
                line,
                &mut tree_edits,
                &mut objects,
            )
            .await?;
        }
        edited = true;
    }
    if !edited || !needs_xet.is_empty() {
        return Ok(Built {
            commit: None,
            objects: Vec::new(),
            etag,
            lfs,
            xet: None,
            needs_xet,
        });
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
    Ok(Built {
        commit: Some(oid),
        objects,
        etag,
        lfs,
        xet,
        needs_xet,
    })
}

/// The blob a put or copy replaces, refusing keys Git cannot hold as files.
fn replaced(
    existing: &Existing,
) -> Result<Option<(ObjectId, EntryMode, ContentClassification)>, Refusal> {
    match existing {
        Existing::Blob(oid, mode, classification) => Ok(Some((*oid, *mode, *classification))),
        Existing::Absent => Ok(None),
        Existing::Other(EntryKind::Tree) => Err(s3_error!(
            InvalidRequest,
            "A folder already uses this key; Git cannot store both"
        )
        .into()),
        Existing::Other(_) => {
            Err(s3_error!(InvalidRequest, "A link or submodule already uses this key").into())
        }
        Existing::UnderFile => Err(s3_error!(
            InvalidRequest,
            "A file already uses a folder in this key; Git cannot store both"
        )
        .into()),
    }
}

/// Adds the literal `.gitattributes` rule that filters `path` to the file in
/// its folder, unless that file has it already.
async fn track_path(
    snapshot: Option<&RemoteGitSnapshot>,
    operation: &OperationContext,
    path: &GitPath,
    line: fn(&[u8]) -> String,
    tree_edits: &mut TreeEdits,
    objects: &mut Vec<(Kind, Vec<u8>)>,
) -> Result<(), Refusal> {
    let bytes = path.as_bytes();
    let (attributes, filename) = match bytes.iter().rposition(|byte| *byte == b'/') {
        Some(slash) => (
            [&bytes[..=slash], b".gitattributes".as_slice()].concat(),
            &bytes[slash + 1..],
        ),
        None => (b".gitattributes".to_vec(), bytes),
    };
    let attributes = GitPath::new(attributes)?;
    let (mut current, kind) = match snapshot {
        None => (Vec::new(), tree::EntryKind::Blob),
        Some(snapshot) => match snapshot.entry(&attributes, operation).await? {
            None => (Vec::new(), tree::EntryKind::Blob),
            Some(entry) if entry.kind == EntryKind::Blob => {
                let blob = snapshot.read_blob(&attributes, operation).await?;
                if blob.metadata.classification != ContentClassification::OrdinaryGit {
                    return Err(s3_error!(
                        InvalidRequest,
                        "This folder's .gitattributes is a stored file and cannot track the key"
                    )
                    .into());
                }
                let kind = if entry.mode == EntryMode::Executable {
                    tree::EntryKind::BlobExecutable
                } else {
                    tree::EntryKind::Blob
                };
                (blob.bytes.to_vec(), kind)
            }
            Some(_) => {
                return Err(s3_error!(
                    InvalidRequest,
                    "This folder's .gitattributes is not a file and cannot track the key"
                )
                .into());
            }
        },
    };
    let line = line(filename);
    if current
        .split(|byte| *byte == b'\n')
        .any(|existing| existing.strip_suffix(b"\r").unwrap_or(existing) == line.as_bytes())
    {
        return Ok(());
    }
    if !current.is_empty() && !current.ends_with(b"\n") {
        current.push(b'\n');
    }
    current.extend_from_slice(line.as_bytes());
    current.push(b'\n');
    let oid = object_id(Kind::Blob, &current).map_err(crab_remote::objects::Error::from)?;
    objects.push((Kind::Blob, current));
    tree_edits.insert(&attributes, Some((kind.into(), oid)))?;
    Ok(())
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

/// The S3 answer to a refused or failed publication, naming the policy.
fn publication_error(error: &ReceiveError) -> S3Error {
    use crab_git::receive_plan::ReceivePlanError;
    if let ReceiveError::Graph(ReceivePlanError::Subtree { source }) = error {
        return S3Error::with_message(S3ErrorCode::InvalidRequest, source.to_string());
    }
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
        ReceiveError::Busy | ReceiveError::Staging(crate::local_disk::Error::Busy(_)) => {
            (S3ErrorCode::SlowDown, "Git writes are busy; retry shortly")
        }
        ReceiveError::ActionsQueueFull => (S3ErrorCode::SlowDown, receive::ACTIONS_QUEUE_FULL),
        ReceiveError::TooLarge => (S3ErrorCode::EntityTooLarge, "The commit is too large"),
        error if error.branch_moved() => (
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
pub(super) fn display(path: &GitPath) -> String {
    String::from_utf8_lossy(path.as_bytes()).into_owned()
}

/// Verifies `Content-MD5` and the `x-amz-checksum-*` values a write supplied.
pub(super) fn verify_digests(
    digests: &Digests,
    content_md5: Option<&str>,
    checksums: &RequestChecksums,
) -> S3Result<()> {
    if let Some(expected) = content_md5 {
        let expected = base64::engine::general_purpose::STANDARD
            .decode(expected)
            .map_err(|_| s3_error!(InvalidDigest))?;
        if expected.as_slice() != digests.md5 {
            return Err(s3_error!(BadDigest));
        }
    }
    checksums.verify(digests)
}
