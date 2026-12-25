use super::*;
use crate::git::objects::{track, tracked_attributes};
use crab_remote::objects::TreeEdits;
use crab_remote_git::{ContentClassification, EntryKind, EntryMode, GitPath};
use gix_object::tree;

pub(super) struct BuiltCommit {
    pub(super) oid: ObjectId,
    pub(super) objects: Vec<(Kind, Vec<u8>)>,
}

pub(super) enum BuildOutcome {
    Committed(BuiltCommit),
    Attributes,
    Exists,
    Missing,
    FileChanged,
    Unsupported,
    Unchanged,
    NotDirectory,
}

pub(super) type BuildError = crab_remote::objects::Error;

pub(super) async fn finish_build(
    operation: crab_remote_git::OperationContext,
    built: Result<BuildOutcome, BuildError>,
) -> Result<BuildOutcome, Error> {
    match built {
        Ok(built) => {
            operation.finish(Ok(())).await?;
            Ok(built)
        }
        Err(BuildError::Remote(error)) => match operation.finish::<()>(Err(error)).await {
            Err(error) => Err(Error::Remote(error)),
            Ok(()) => Err(Error::Remote(crab_remote_git::Error::InternalInvariant {
                invariant: "failed repository edit unexpectedly succeeded",
            })),
        },
        Err(error) => {
            operation.finish(Ok(())).await?;
            Err(Error::Build(Box::new(error)))
        }
    }
}

fn frozen_commit(
    tree: ObjectId,
    parent: Option<ObjectId>,
    actor: &commands::Author,
    message: &str,
    seconds: u64,
) -> Result<Vec<u8>, BuildError> {
    let seconds = i64::try_from(seconds)
        .map_err(|_| BuildError::Identity("timestamp exceeds signed Git seconds"))?;
    commit_bytes_from_signature(
        tree,
        parent.as_slice(),
        crab_remote::objects::Signature {
            name: &actor.name,
            email: &actor.email,
            seconds,
            offset_minutes: 0,
        },
        message,
    )
}

pub(super) async fn build_commit(
    repository: &crab_remote_git::RemoteGitRepository,
    operation: &crab_remote_git::OperationContext,
    parent: Option<ObjectId>,
    files: &[FileEdit],
    actor: &commands::Author,
    seconds: u64,
    message: &str,
) -> Result<BuildOutcome, BuildError> {
    let snapshot = match parent {
        Some(oid) => Some(
            repository
                .snapshot(&crab_remote_git::Revision::Commit(oid), operation)
                .await?,
        ),
        None => None,
    };
    let mut tracking = BTreeMap::new();
    for file in files.iter().filter(|file| file.track_lfs) {
        track(
            &mut tracking,
            &file.path,
            crab_s3_gateway::protocol::lfs_attributes_line,
        );
    }
    let mut objects = Vec::new();
    let mut edits = TreeEdits::default();
    for file in files {
        let existing = match &snapshot {
            None => None,
            Some(snapshot) => match snapshot.entry(&file.path, operation).await {
                Ok(entry) => entry,
                Err(crab_remote_git::Error::PathComponentNotTree { .. }) => {
                    return Ok(BuildOutcome::NotDirectory);
                }
                Err(error) => return Err(error.into()),
            },
        };
        match (file.expected, &existing) {
            (None, Some(_)) => return Ok(BuildOutcome::Exists),
            (Some(_), None) => return Ok(BuildOutcome::Missing),
            (Some(_), Some(entry)) if entry.kind != EntryKind::Blob => {
                return Ok(BuildOutcome::Unsupported);
            }
            (Some(expected), Some(entry)) if entry.oid != expected => {
                return Ok(BuildOutcome::FileChanged);
            }
            _ => {}
        }
        // A folder upload can supply its own rules. Check the same path and
        // expected blob as an ordinary edit before appending literal LFS rules.
        let lines = tracking.remove(file.path.as_bytes());
        let replacement = if let Some(content) = &file.content {
            let content = if let Some(lines) = lines {
                if !matches!(
                    crab_git::classify(content),
                    crab_git::PointerKind::NotAPointer
                ) {
                    return Ok(BuildOutcome::Attributes);
                }
                tracked_attributes(content.clone(), &lines)
            } else {
                content.clone()
            };
            let oid = object_id(Kind::Blob, &content)?;
            if existing.as_ref().is_some_and(|entry| entry.oid == oid) {
                return Ok(BuildOutcome::Unchanged);
            }
            let mode = if existing
                .as_ref()
                .is_some_and(|entry| entry.mode == EntryMode::Executable)
            {
                tree::EntryKind::BlobExecutable
            } else {
                tree::EntryKind::Blob
            };
            objects.push((Kind::Blob, content));
            Some((mode.into(), oid))
        } else if lines.is_some() {
            return Ok(BuildOutcome::Attributes);
        } else {
            None
        };
        edits.insert(&file.path, replacement)?;
    }
    // Read only the affected directories, once each, at the pinned parent.
    let mut remaining = MAX_UPLOAD_BYTES;
    for (path, lines) in tracking {
        let path = GitPath::new(path)?;
        let (current, mode) = if let Some(snapshot) = &snapshot
            && let Some(entry) = snapshot.entry(&path, operation).await?
        {
            if entry.kind != EntryKind::Blob {
                return Ok(BuildOutcome::Attributes);
            }
            let metadata = snapshot.blob_metadata(&path, operation).await?;
            if metadata.classification != ContentClassification::OrdinaryGit
                || metadata.git_size > remaining.min(MAX_CONTENT_BYTES) as u64
            {
                return Ok(BuildOutcome::Attributes);
            }
            let current = snapshot.read_blob(&path, operation).await?.bytes;
            remaining -= current.len();
            let mode = if entry.mode == EntryMode::Executable {
                tree::EntryKind::BlobExecutable
            } else {
                tree::EntryKind::Blob
            };
            (current.to_vec(), mode)
        } else {
            (Vec::new(), tree::EntryKind::Blob)
        };
        let content = tracked_attributes(current, &lines);
        let oid = object_id(Kind::Blob, &content)?;
        objects.push((Kind::Blob, content));
        edits.insert(&path, Some((mode.into(), oid)))?;
    }
    // Every precondition is checked against the same parent before publishing.
    let tree_oid = match snapshot {
        Some(snapshot) => {
            edits
                .apply(operation, snapshot.root_tree_oid(), &mut objects)
                .await?
        }
        None => edits.apply_to_empty(&mut objects).await?,
    };
    let commit = frozen_commit(tree_oid, parent, actor, message, seconds)?;
    let oid = object_id(Kind::Commit, &commit)?;
    objects.push((Kind::Commit, commit));
    Ok(BuildOutcome::Committed(BuiltCommit { oid, objects }))
}
