//! Hub commits.
//!
//! A commit's regular files become Git blobs. It rebuilds Xet uploads from
//! staged xorbs and checks the SHA-256 the client named. A basic LFS upload
//! references an object already checked by the native LFS store. Native
//! publication applies the same branch rules, locks, and repository policy
//! to Hub writes as to Git pushes.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use base64::Engine as _;
use crab_git::PointerKind;
use crab_remote::objects::{TreeEdits, object_id};
use crab_remote_git::{
    EntryKind, EntryMode, Error as ReadError, GitPath, OperationContext, OperationKind,
    RemoteGitRepository, RemoteGitSnapshot,
};
use crab_s3_gateway::protocol::{crab_attributes_line, lfs_attributes_line};
use gix_hash::ObjectId;
use gix_object::{Kind, tree};
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::Instrument as _;

use super::{
    Caller, Hub, HubError,
    hub::{self, Stored},
    pulls,
    staging::{Prepared, Rebuilt, Upload, Uploads},
};
use crate::{
    api::revalidation::shared_cause,
    git::{objects::commit_bytes, receive},
    repository::Repository,
};

/// The largest commit request; regular files travel inside it.
const MAX_COMMIT_BYTES: usize = 512 * 1024 * 1024;
/// A commit rebuilds on the new head when another writer moved the branch.
const PUBLISH_ATTEMPTS: usize = 4;

#[derive(Deserialize)]
#[serde(tag = "key", content = "value", rename_all = "camelCase")]
enum Line {
    Header(Header),
    File {
        path: String,
        content: String,
        encoding: Option<String>,
    },
    LfsFile {
        path: String,
        algo: String,
        oid: String,
        size: Option<u64>,
    },
    DeletedFile {
        path: String,
    },
    DeletedFolder {
        path: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    summary: String,
    #[serde(default)]
    description: String,
    parent_commit: Option<String>,
}

/// One commit operation; later operations on a path win.
enum Operation {
    /// A regular file, stored as a Git blob.
    Put {
        path: GitPath,
        bytes: Vec<u8>,
    },
    /// A file uploaded over Xet, named by its SHA-256.
    Upload {
        path: GitPath,
        sha256: [u8; 32],
    },
    Delete {
        path: GitPath,
        folder: bool,
    },
}

fn git_path(path: &str) -> Result<GitPath, HubError> {
    GitPath::new(path.trim_end_matches('/').as_bytes().to_vec())
        .map_err(|_| HubError::bad_request(format!("The path {path:?} is invalid")))
}

/// A commit request's header and operations.
struct Parsed {
    header: Header,
    operations: Vec<Operation>,
    /// The Xet uploads the operations add, by SHA-256, with any size the
    /// request states.
    uploads: BTreeMap<[u8; 32], Option<u64>>,
}

/// Parses an NDJSON commit: a header line, then one line per operation.
fn parse(body: &[u8]) -> Result<Parsed, HubError> {
    let mut header = None;
    let mut operations = Vec::new();
    let mut uploads = BTreeMap::new();
    for line in body.split(|byte| *byte == b'\n') {
        let line = line.trim_ascii();
        if line.is_empty() {
            continue;
        }
        let line: Line = serde_json::from_slice(line)
            .map_err(|error| HubError::bad_request(format!("A commit line is invalid: {error}")))?;
        operations.push(match line {
            Line::Header(value) => {
                header = Some(value);
                continue;
            }
            Line::File {
                path,
                content,
                encoding,
            } => Operation::Put {
                path: git_path(&path)?,
                bytes: match encoding.as_deref() {
                    None | Some("base64") => base64::engine::general_purpose::STANDARD
                        .decode(content)
                        .map_err(|_| HubError::bad_request("A file's base64 content is invalid"))?,
                    Some(_) => content.into_bytes(),
                },
            },
            Line::LfsFile {
                path,
                algo,
                oid,
                size,
            } => {
                let hash = sha256(&oid).filter(|_| algo == "sha256");
                let Some(sha256) = hash else {
                    return Err(HubError::bad_request("Large files are named by SHA-256"));
                };
                let declared = uploads.entry(sha256).or_insert(size);
                if let Some(size) = size {
                    if declared.is_some_and(|previous| previous != size) {
                        return Err(HubError::bad_request(
                            "Conflicting sizes for the same upload",
                        ));
                    }
                    *declared = Some(size);
                }
                Operation::Upload {
                    path: git_path(&path)?,
                    sha256,
                }
            }
            Line::DeletedFile { path } => Operation::Delete {
                path: git_path(&path)?,
                folder: false,
            },
            Line::DeletedFolder { path } => Operation::Delete {
                path: git_path(&path)?,
                folder: true,
            },
        });
    }
    let header = header.ok_or_else(|| HubError::bad_request("The commit has no header"))?;
    Ok(Parsed {
        header,
        operations,
        uploads,
    })
}

pub(super) fn sha256(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64 {
        return None;
    }
    let mut result = [0; 32];
    for (index, byte) in result.iter_mut().enumerate() {
        *byte = u8::from_str_radix(value.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(result)
}

#[derive(Deserialize)]
pub(super) struct CommitQuery {
    create_pr: Option<String>,
}

/// Publishes an NDJSON commit to a branch.
pub(super) async fn commit(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, revision)): Path<(String, String, String, String)>,
    Query(query): Query<CommitQuery>,
    headers: HeaderMap,
    request: Request,
) -> Result<Json<Value>, HubError> {
    let create_pr = hub::flag(query.create_pr.as_deref());
    if create_pr && revision.starts_with("refs/pr/") {
        return Err(HubError::bad_request(
            "A new pull request must target a branch",
        ));
    }
    let (repository, writer) = hub.writer(&principal, &kind, &owner, &name).await?;
    let revision = pulls::branch(&hub, &repository, &revision).await?;
    crate::api::branch_ref(&revision).map_err(|_| HubError::revision_not_found())?;
    let (permit, body) = hub
        .server
        .hub_writes
        .read(&hub.server, "commit", request, MAX_COMMIT_BYTES)
        .await?;
    // Native publication drains after disconnect. Keep the staging directory
    // and its capacity reservation alive until that publication finishes.
    let base = hub.base(&headers);
    let server = Arc::clone(&hub.server);
    let (commit, pull) = server
        .receives
        .spawn(
            async move {
                let _permit = permit;
                let Parsed {
                    header,
                    operations,
                    uploads,
                } = tokio::task::spawn_blocking(move || parse(&body))
                    .await
                    .map_err(|_| HubError::internal("Reading the Hub commit failed"))??;
                let started = Instant::now();
                let uploads = Uploads::rebuild(&hub, &principal, &repository, uploads).await?;
                tracing::debug!(
                    elapsed_ms = started.elapsed().as_millis(),
                    phase = "rebuild",
                    "Hugging Face commit phase completed"
                );
                let auth = hub.server.auth.as_ref().ok_or_else(HubError::unavailable)?;
                let (id, _) = writer
                    .personal_token()
                    .ok_or_else(HubError::repository_not_found)?
                    .grant_identity();
                if auth
                    .personal_token_grant(id)
                    .await
                    .map_err(|error| HubError::from_response(&error.into_response()))?
                    .is_none()
                {
                    return Err(HubError::new(
                        StatusCode::UNAUTHORIZED,
                        "The publishing credential is no longer active",
                    ));
                }
                let proposal = create_pr.then(pulls::Proposal::new);
                let (commit, base) = publish(
                    &hub,
                    &repository,
                    writer.clone(),
                    PublishTarget {
                        revision: &revision,
                        proposal: proposal.as_ref(),
                    },
                    &header,
                    &operations,
                    &uploads,
                )
                .await?;
                if uploads.has_native_content() {
                    hub.dedup.refresh(&hub.server, Arc::clone(&repository));
                } else {
                    hub.dedup.invalidate(&repository);
                }
                let pull = match (proposal, base) {
                    (Some(proposal), Some((name, tip))) => Some(
                        proposal
                            .open(
                                &hub,
                                &repository,
                                writer,
                                (&name, tip),
                                commit,
                                (&header.summary, &header.description),
                            )
                            .await?,
                    ),
                    _ => None,
                };
                Ok::<_, HubError>((commit, pull))
            }
            .in_current_span(),
        )
        .await
        .map_err(|_| HubError::internal("The Hub commit worker stopped"))??;
    let prefix = match kind.as_str() {
        "datasets" => "datasets/",
        "spaces" => "spaces/",
        _ => "",
    };
    Ok(Json(json!({
        "commitUrl": format!("{base}/{prefix}{owner}/{name}/commit/{commit}"),
        "commitOid": commit.to_string(),
        "pullRequestUrl": pull.map(|number| format!("{base}/{prefix}{owner}/{name}/discussions/{number}")),
    })))
}

struct PublishTarget<'a> {
    revision: &'a str,
    proposal: Option<&'a pulls::Proposal>,
}

/// Publishes the commit, rebuilding it on the new head when another writer
/// moves the branch first. A commit that changes nothing returns the head.
async fn publish(
    hub: &Hub,
    repository: &Repository,
    writer: crate::auth::Principal,
    target: PublishTarget<'_>,
    header: &Header,
    operations: &[Operation],
    uploads: &Uploads,
) -> Result<(ObjectId, Option<(String, ObjectId)>), HubError> {
    let revision = target.revision;
    let actor = crate::app::actor(&writer)
        .map_err(|error| HubError::from_response(&error.into_response()))?;
    let key = (
        repository.config.owner.clone(),
        repository.config.name.clone(),
    );
    let message = if header.description.is_empty() {
        header.summary.clone()
    } else {
        format!("{}\n\n{}", header.summary, header.description)
    };
    let reference = crate::api::branch_ref(revision).map_err(|_| HubError::revision_not_found())?;
    let mut prepared: Option<Prepared> = None;
    let mut stored_lfs = BTreeSet::new();
    for attempt in 1..=PUBLISH_ATTEMPTS {
        let cancellation = hub.server.cancellation.child_token();
        let _cancel_on_drop = cancellation.clone().drop_guard();
        let git = repository
            .open_current(&hub.server, hub.server.options, &cancellation)
            .await
            .map_err(HubError::service)?;
        let alias = hub::default_branch_alias(repository, &git, revision);
        let branch = alias.as_deref().unwrap_or(&reference);
        let head = git.refs().find(branch).map(|reference| reference.target);
        let pull_base = if target.proposal.is_some() {
            Some((
                branch.to_owned(),
                head.ok_or_else(HubError::revision_not_found)?,
            ))
        } else {
            None
        };
        // Only an empty repository gains a branch by committing to it.
        if head.is_none()
            && (!git.refs().entries.is_empty()
                || branch != format!("refs/heads/{}", repository.config.default_branch))
        {
            return Err(HubError::revision_not_found());
        }
        if let Some(parent) = &header.parent_commit
            && head.is_none_or(|head| head.to_string() != *parent)
        {
            return Err(HubError::new(
                StatusCode::PRECONDITION_FAILED,
                "The branch moved past the parent commit",
            ));
        }
        let seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| HubError::internal("The clock is before 1970"))?
            .as_secs();
        let commit = Commit {
            git: &git,
            cancellation: &cancellation,
            head,
            operations,
            uploads,
            actor: &actor,
            seconds,
            message: &message,
        };
        let mut built = commit.build(prepared.as_ref()).await?;
        // Crab pointers come from one preparation of exactly the files the
        // commit stores as Crab files; publication uploads its artifacts.
        if !built.crab.is_empty()
            && prepared
                .as_ref()
                .is_none_or(|prepared| prepared.files != built.crab)
        {
            let started = Instant::now();
            prepared = Some(uploads.prepare(&hub.server, &built.crab).await?);
            tracing::debug!(
                elapsed_ms = started.elapsed().as_millis(),
                phase = "prepare",
                "Hugging Face commit phase completed"
            );
            built = commit.build(prepared.as_ref()).await?;
        }
        let Some((commit, objects)) = built.commit else {
            return head
                .filter(|_| pull_base.is_none())
                .map(|head| (head, None))
                .ok_or_else(|| HubError::bad_request("The commit changes nothing"));
        };
        // LFS bytes exist before the pointer that names them publishes.
        for sha256 in &built.lfs {
            if stored_lfs.insert(*sha256)
                && let Upload::Xet(file) = uploads.file(sha256)?
            {
                store_lfs(repository, sha256, file).await?;
            }
        }
        let update = crab_git::receive_plan::RefUpdate {
            name: target
                .proposal
                .map_or(branch, |proposal| &proposal.reference)
                .to_owned(),
            old: if pull_base.is_some() { None } else { head },
            new: Some(commit),
        };
        let content = prepared
            .as_ref()
            .filter(|_| !built.crab.is_empty())
            .map(|prepared| prepared.content.clone());
        let content = if uploads.copies.shared.is_empty() {
            content
        } else {
            Some(
                crab_remote::prepare::PreparedContent::with_shared_files(
                    content,
                    uploads.copies.shared.clone(),
                )
                .map_err(|error| {
                    tracing::warn!(%error, "Hugging Face shared file attachment failed");
                    HubError::internal("The shared files could not be prepared")
                })?,
            )
        };
        match receive::publish_objects(
            Arc::clone(&hub.server),
            writer.clone(),
            key.clone(),
            update,
            objects,
            None,
            content,
        )
        .await
        {
            Ok(()) => {
                let mut pointers: BTreeMap<_, _> = uploads
                    .copies
                    .pointers
                    .iter()
                    .map(|(hash, pointer)| (*hash, pointer.serialize()))
                    .collect();
                if let Some(prepared) = prepared.as_ref().filter(|_| !built.crab.is_empty()) {
                    // Rebuild checked the payload SHA-256. Native preparation
                    // derived the pointer from those same locally held bytes.
                    pointers.extend(
                        prepared
                            .pointers
                            .iter()
                            .map(|(hash, pointer)| (*hash, pointer.clone())),
                    );
                }
                super::dedup::remember_files(&hub.server, repository.id, &pointers).await;
                return Ok((commit, pull_base));
            }
            // Native publication rejects a held ref lease before checking its
            // predecessor. Retry against the current tip once the holder can
            // publish, so an explicit parent receives a proven 412.
            Err(receive::ReceiveError::Coordination(
                crab_coordination::CoordinationError::PushLockHeld { .. },
            )) if attempt < PUBLISH_ATTEMPTS => {
                tokio::select! {
                    () = cancellation.cancelled() => return Err(HubError::unavailable()),
                    () = tokio::time::sleep(Duration::from_secs(1 << (attempt - 1))) => {}
                }
            }
            Err(error)
                if error.branch_moved()
                    && attempt < PUBLISH_ATTEMPTS
                    && header.parent_commit.is_none() => {}
            Err(error) if error.branch_moved() && header.parent_commit.is_some() => {
                return Err(HubError::new(
                    StatusCode::PRECONDITION_FAILED,
                    "The branch moved past the parent commit",
                ));
            }
            Err(error) => return Err(HubError::publication(error)),
        }
    }
    Err(HubError::new(
        StatusCode::CONFLICT,
        "Concurrent commits kept moving the branch; retry",
    ))
}

async fn store_lfs(
    repository: &Repository,
    sha256: &[u8; 32],
    file: &Rebuilt,
) -> Result<(), HubError> {
    crate::git::lfs::validate_size(file.size, &repository.store).map_err(|_| {
        HubError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The file exceeds this server's LFS limit",
        )
    })?;
    crab_lfs::LfsObjectStore::new(repository.store.clone(), &repository.config.prefix)
        .put_stream_with_size(sha256, Some(file.size), &file.path)
        .await
        .map_err(|error| {
            tracing::error!(error = ?error, "Hugging Face LFS object upload failed");
            HubError::internal("The file could not be stored")
        })
}

/// New Git objects, as publication takes them.
type Objects = Vec<(Kind, Vec<u8>)>;

/// A commit built from the operations.
struct Built {
    /// The commit and its new objects, or `None` when nothing changes or a
    /// Crab file still needs preparing.
    commit: Option<(ObjectId, Objects)>,
    /// Uploads the commit stores as Crab files.
    crab: BTreeSet<[u8; 32]>,
    /// Uploads the commit stores as Git LFS objects.
    lfs: BTreeSet<[u8; 32]>,
}

/// One attempt's commit inputs, built on the branch head it read.
struct Commit<'a> {
    git: &'a RemoteGitRepository,
    cancellation: &'a tokio_util::sync::CancellationToken,
    head: Option<ObjectId>,
    operations: &'a [Operation],
    uploads: &'a Uploads,
    actor: &'a crate::auth::Identity,
    seconds: u64,
    message: &'a str,
}

impl Commit<'_> {
    /// Builds the commit within one read operation.
    async fn build(&self, prepared: Option<&Prepared>) -> Result<Built, HubError> {
        let operation = self
            .git
            .operation(OperationKind::Repository, self.cancellation)
            .await
            .map_err(HubError::read)?;
        let snapshot = match self.head {
            Some(head) => self
                .git
                .snapshot(&crab_remote_git::Revision::Commit(head), &operation)
                .await
                .map(Some),
            None => Ok(None),
        };
        let built = match snapshot {
            Ok(snapshot) => {
                let build = Build {
                    snapshot: snapshot.as_ref(),
                    operation: &operation,
                    uploads: self.uploads,
                    prepared,
                };
                build.commit(self).await
            }
            Err(error) => Err(Refusal::Read(error)),
        };
        match built {
            Ok(built) => {
                operation.finish(Ok(())).await.map_err(HubError::read)?;
                Ok(built)
            }
            Err(Refusal::Read(error)) => match operation.finish::<()>(Err(error)).await {
                Err(error) => Err(HubError::read(error)),
                Ok(()) => Err(HubError::internal("A repository read failed")),
            },
            Err(Refusal::Hub(error)) => {
                operation.finish(Ok(())).await.map_err(HubError::read)?;
                Err(error)
            }
        }
    }
}

/// Why operations cannot apply to the head they build on.
enum Refusal {
    Hub(HubError),
    Read(ReadError),
}

impl From<HubError> for Refusal {
    fn from(error: HubError) -> Self {
        Self::Hub(error)
    }
}

impl From<ReadError> for Refusal {
    fn from(error: ReadError) -> Self {
        Self::Read(error)
    }
}

impl From<crab_remote::objects::Error> for Refusal {
    fn from(error: crab_remote::objects::Error) -> Self {
        match error {
            crab_remote::objects::Error::Remote(error) => Self::Read(error),
            crab_remote::objects::Error::Edit(reason) => Self::Hub(HubError::bad_request(format!(
                "The operations conflict: {reason}"
            ))),
            error => {
                tracing::error!(error = ?error, "building a Hugging Face commit failed");
                Self::Hub(HubError::internal("The commit could not be built"))
            }
        }
    }
}

/// What a path holds after the operations.
enum Change {
    Write { bytes: Vec<u8>, executable: bool },
    Delete,
}

struct Build<'a> {
    snapshot: Option<&'a RemoteGitSnapshot>,
    operation: &'a OperationContext,
    uploads: &'a Uploads,
    prepared: Option<&'a Prepared>,
}

impl Build<'_> {
    async fn commit(&self, inputs: &Commit<'_>) -> Result<Built, Refusal> {
        let mut changes: BTreeMap<Vec<u8>, Change> = BTreeMap::new();
        let mut tracked: BTreeMap<Vec<u8>, Vec<String>> = BTreeMap::new();
        let mut crab = BTreeSet::new();
        let mut lfs = BTreeSet::new();
        let mut waiting = false;
        for operation in inputs.operations {
            match operation {
                Operation::Delete { path, folder } => {
                    for path in self.deleted(path, *folder).await? {
                        changes.insert(path, Change::Delete);
                    }
                }
                Operation::Put { path, bytes } => {
                    if !matches!(crab_git::classify(bytes), PointerKind::NotAPointer) {
                        return Err(HubError::bad_request(
                            "A file shaped like a Git LFS or Crab pointer must upload as a large file",
                        )
                        .into());
                    }
                    let executable = self.replaced(path).await?.is_some_and(|held| held.1);
                    changes.insert(
                        path.as_bytes().to_vec(),
                        Change::Write {
                            bytes: bytes.clone(),
                            executable,
                        },
                    );
                }
                Operation::Upload { path, sha256 } => {
                    let file = self.uploads.file(sha256)?;
                    let held = self.replaced(path).await?;
                    let executable = held.as_ref().is_some_and(|held| held.1);
                    let stored = held.as_ref().map(|held| &held.0.stored);
                    if let Upload::Published(pointer) = file {
                        if !matches!(stored, Some(Stored::Crab { .. })) {
                            track(&mut tracked, path, crab_attributes_line);
                        }
                        changes.insert(
                            path.as_bytes().to_vec(),
                            Change::Write {
                                bytes: pointer.serialize(),
                                executable,
                            },
                        );
                        continue;
                    }
                    let lfs_size = match file {
                        Upload::Lfs(size) => Some(*size),
                        // Preserve Git LFS at paths which already use it.
                        Upload::Xet(file) if matches!(stored, Some(Stored::Lfs { .. })) => {
                            Some(file.size)
                        }
                        Upload::Xet(_) | Upload::Published(_) => None,
                    };
                    let pointer = if let Some(size) = lfs_size {
                        if !matches!(stored, Some(Stored::Lfs { .. })) {
                            track(&mut tracked, path, lfs_attributes_line);
                        }
                        lfs.insert(*sha256);
                        crab_git::LfsPointer {
                            oid: *sha256,
                            size,
                            extensions: Vec::new(),
                        }
                        .serialize()
                    } else {
                        if !matches!(stored, Some(Stored::Crab { .. })) {
                            track(&mut tracked, path, crab_attributes_line);
                        }
                        crab.insert(*sha256);
                        // Compare the resulting Git tree after native preparation.
                        // A client shard's file hash cannot establish a no-op.
                        match self
                            .prepared
                            .and_then(|prepared| prepared.pointers.get(sha256))
                        {
                            Some(pointer) => pointer.clone(),
                            None => {
                                waiting = true;
                                continue;
                            }
                        }
                    };
                    changes.insert(
                        path.as_bytes().to_vec(),
                        Change::Write {
                            bytes: pointer,
                            executable,
                        },
                    );
                }
            }
        }
        if waiting {
            return Ok(Built {
                commit: None,
                crab,
                lfs,
            });
        }
        for (attributes, lines) in tracked {
            let bytes = self.attributes(&attributes, &changes, &lines).await?;
            changes.insert(
                attributes,
                Change::Write {
                    bytes,
                    executable: false,
                },
            );
        }
        let mut edits = TreeEdits::default();
        let mut objects = Vec::new();
        for (path, change) in changes {
            let path = GitPath::new(path)?;
            match change {
                Change::Delete => edits.insert(&path, None)?,
                Change::Write { bytes, executable } => {
                    let oid =
                        object_id(Kind::Blob, &bytes).map_err(crab_remote::objects::Error::from)?;
                    let kind = if executable {
                        tree::EntryKind::BlobExecutable
                    } else {
                        tree::EntryKind::Blob
                    };
                    objects.push((Kind::Blob, bytes));
                    edits.insert(&path, Some((kind.into(), oid)))?;
                }
            }
        }
        let root = match self.snapshot {
            Some(snapshot) => {
                edits
                    .apply(self.operation, snapshot.root_tree_oid(), &mut objects)
                    .await?
            }
            None => edits.apply_to_empty(&mut objects).await?,
        };
        if self
            .snapshot
            .is_some_and(|snapshot| snapshot.root_tree_oid() == root)
        {
            return Ok(Built {
                commit: None,
                crab,
                lfs,
            });
        }
        let parents: Vec<_> = inputs.head.into_iter().collect();
        let commit = commit_bytes(root, &parents, inputs.actor, inputs.message, inputs.seconds)?;
        let oid = object_id(Kind::Commit, &commit).map_err(crab_remote::objects::Error::from)?;
        objects.push((Kind::Commit, commit));
        Ok(Built {
            commit: Some((oid, objects)),
            crab,
            lfs,
        })
    }

    /// The file a write replaces and whether it is executable, refusing
    /// paths Git cannot hold as files.
    async fn replaced(&self, path: &GitPath) -> Result<Option<(hub::File, bool)>, Refusal> {
        let Some(snapshot) = self.snapshot else {
            return Ok(None);
        };
        match snapshot.entry(path, self.operation).await {
            Ok(None) => Ok(None),
            Ok(Some(entry)) if entry.kind == EntryKind::Blob => {
                let held = hub::describe(snapshot, path, self.operation).await?;
                Ok(held.map(|held| (held, entry.mode == EntryMode::Executable)))
            }
            Ok(Some(entry)) if entry.kind == EntryKind::Tree => Err(HubError::bad_request(
                "A folder already uses this path; Git cannot store both",
            )
            .into()),
            Ok(Some(_)) => {
                Err(HubError::bad_request("A link or submodule already uses this path").into())
            }
            Err(error)
                if matches!(shared_cause(&error), ReadError::PathComponentNotTree { .. }) =>
            {
                Err(HubError::bad_request(
                    "A file already uses a folder in this path; Git cannot store both",
                )
                .into())
            }
            Err(error) => Err(error.into()),
        }
    }

    /// The paths a deletion removes: a file, or every entry in a folder, so
    /// later operations can write inside a deleted folder.
    async fn deleted(&self, path: &GitPath, folder: bool) -> Result<Vec<Vec<u8>>, Refusal> {
        let missing = || Refusal::Hub(HubError::entry_not_found());
        let snapshot = self.snapshot.ok_or_else(missing)?;
        let entry = match snapshot.entry(path, self.operation).await {
            Ok(Some(entry)) => entry,
            Ok(None) => return Err(missing()),
            Err(error)
                if matches!(shared_cause(&error), ReadError::PathComponentNotTree { .. }) =>
            {
                return Err(missing());
            }
            Err(error) => return Err(error.into()),
        };
        if entry.kind != EntryKind::Tree {
            return Ok(vec![path.as_bytes().to_vec()]);
        }
        if !folder {
            return Err(HubError::bad_request("This path is a folder; delete it as one").into());
        }
        Ok(snapshot
            .list_tree_recursive(path, self.operation)
            .await?
            .into_iter()
            .filter(|entry| entry.kind != EntryKind::Tree)
            .map(|entry| entry.path.as_bytes().to_vec())
            .collect())
    }

    /// A folder's `.gitattributes` with literal Crab rules for `lines`,
    /// starting from what this commit writes there, else what the head holds.
    async fn attributes(
        &self,
        attributes: &[u8],
        changes: &BTreeMap<Vec<u8>, Change>,
        lines: &[String],
    ) -> Result<Vec<u8>, Refusal> {
        let mut current = match changes.get(attributes) {
            Some(Change::Write { bytes, .. }) => bytes.clone(),
            Some(Change::Delete) => Vec::new(),
            None => {
                let path = GitPath::new(attributes.to_vec())?;
                match self.replaced(&path).await? {
                    None => Vec::new(),
                    Some((held, _)) if matches!(held.stored, Stored::Git) => {
                        let snapshot =
                            self.snapshot.ok_or_else(|| HubError::internal("No head"))?;
                        snapshot
                            .read_blob(&path, self.operation)
                            .await?
                            .bytes
                            .to_vec()
                    }
                    Some(_) => {
                        return Err(HubError::bad_request(
                            "This folder's .gitattributes is a stored file and cannot track the upload",
                        )
                        .into());
                    }
                }
            }
        };
        for line in lines {
            // Move a repeated literal rule to the end so a later wildcard
            // cannot select a different filter for the new pointer.
            current = current
                .split_inclusive(|byte| *byte == b'\n')
                .filter(|existing| {
                    let existing = existing.strip_suffix(b"\n").unwrap_or(existing);
                    existing.strip_suffix(b"\r").unwrap_or(existing) != line.as_bytes()
                })
                .flatten()
                .copied()
                .collect();
            if !current.is_empty() && !current.ends_with(b"\n") {
                current.push(b'\n');
            }
            current.extend_from_slice(line.as_bytes());
            current.push(b'\n');
        }
        Ok(current)
    }
}

/// Records the literal rule that filters an uploaded file in its folder.
fn track(
    tracked: &mut BTreeMap<Vec<u8>, Vec<String>>,
    path: &GitPath,
    attributes_line: fn(&[u8]) -> String,
) {
    let bytes = path.as_bytes();
    let (attributes, filename) = match bytes.iter().rposition(|byte| *byte == b'/') {
        Some(slash) => (
            [&bytes[..=slash], b".gitattributes".as_slice()].concat(),
            &bytes[slash + 1..],
        ),
        None => (b".gitattributes".to_vec(), bytes),
    };
    tracked
        .entry(attributes)
        .or_default()
        .push(attributes_line(filename));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_names_its_header_and_operations() {
        let body = concat!(
            r#"{"key":"header","value":{"summary":"Add","description":""}}"#,
            "\n",
            r#"{"key":"file","value":{"path":"a.txt","content":"aGk=","encoding":"base64"}}"#,
            "\n",
            r#"{"key":"lfsFile","value":{"path":"m.bin","algo":"sha256","oid":""#,
            "0000000000000000000000000000000000000000000000000000000000000001",
            r#"","size":3}}"#,
            "\n",
            r#"{"key":"deletedFolder","value":{"path":"old/"}}"#,
            "\n",
        );
        let Parsed {
            header,
            operations,
            uploads,
        } = parse(body.as_bytes()).unwrap();
        assert_eq!(header.summary, "Add");
        assert!(matches!(
            operations.as_slice(),
            [
                Operation::Put { bytes, .. },
                Operation::Upload { .. },
                Operation::Delete { folder: true, path },
            ] if bytes == b"hi" && path.as_bytes() == b"old"
        ));
        assert_eq!(uploads.values().copied().collect::<Vec<_>>(), [Some(3)]);
    }
}
