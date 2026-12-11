use super::*;
use crab_remote::objects::TreeEdits;
use gix_object::tree;

pub(super) struct BuiltCommit {
    pub(super) oid: ObjectId,
    pub(super) objects: Vec<(Kind, Vec<u8>)>,
}

pub(super) enum BuildOutcome {
    Committed(BuiltCommit),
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
    parent: ObjectId,
    actor: &commands::Author,
    message: &str,
    seconds: u64,
) -> Result<Vec<u8>, BuildError> {
    let seconds = i64::try_from(seconds)
        .map_err(|_| BuildError::Identity("timestamp exceeds signed Git seconds"))?;
    commit_bytes_from_signature(
        tree,
        &[parent],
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
    parent: ObjectId,
    files: &[FileEdit],
    actor: &commands::Author,
    seconds: u64,
    message: &str,
) -> Result<BuildOutcome, BuildError> {
    use crab_remote_git::{EntryKind, EntryMode};

    let snapshot = repository
        .snapshot(&crab_remote_git::Revision::Commit(parent), operation)
        .await?;
    let mut objects = Vec::new();
    let mut edits = TreeEdits::default();
    for file in files {
        let existing = match snapshot.entry(&file.path, operation).await {
            Ok(entry) => entry,
            Err(crab_remote_git::Error::PathComponentNotTree { .. }) => {
                return Ok(BuildOutcome::NotDirectory);
            }
            Err(error) => return Err(error.into()),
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
        let replacement = if let Some(content) = &file.content {
            let oid = object_id(Kind::Blob, content)?;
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
            objects.push((Kind::Blob, content.clone()));
            Some((mode.into(), oid))
        } else {
            None
        };
        edits.insert(&file.path, replacement)?;
    }
    // Every precondition is checked against the same parent before publishing.
    let tree_oid = edits
        .apply(operation, snapshot.root_tree_oid(), &mut objects)
        .await?;
    let commit = frozen_commit(tree_oid, parent, actor, message, seconds)?;
    let oid = object_id(Kind::Commit, &commit)?;
    objects.push((Kind::Commit, commit));
    Ok(BuildOutcome::Committed(BuiltCommit { oid, objects }))
}
