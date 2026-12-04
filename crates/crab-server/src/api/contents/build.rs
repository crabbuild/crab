use super::*;
use crab_remote::objects::{encode_tree, read_tree};
use gix_object::{bstr::BString, tree};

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
    path: &crab_remote_git::GitPath,
    input: &ChangeInput,
    actor: &commands::Author,
    seconds: u64,
) -> Result<BuildOutcome, BuildError> {
    let snapshot = repository
        .snapshot(&crab_remote_git::Revision::Commit(parent), operation)
        .await?;
    let existing = match snapshot.entry(path, operation).await {
        Ok(entry) => entry,
        Err(crab_remote_git::Error::PathComponentNotTree { .. }) => {
            return Ok(BuildOutcome::NotDirectory);
        }
        Err(error) => return Err(error.into()),
    };
    match (input, &existing) {
        (ChangeInput::Create(_), Some(_)) => return Ok(BuildOutcome::Exists),
        (ChangeInput::Create(_), None) => {}
        (ChangeInput::Upload(_), _) => return Ok(BuildOutcome::Unsupported),
        (ChangeInput::Update(_) | ChangeInput::Delete(_), None) => {
            return Ok(BuildOutcome::Missing);
        }
        (ChangeInput::Update(_) | ChangeInput::Delete(_), Some(entry))
            if entry.kind != crab_remote_git::EntryKind::Blob =>
        {
            return Ok(BuildOutcome::Unsupported);
        }
        (ChangeInput::Update(_) | ChangeInput::Delete(_), Some(entry)) => {
            let expected = ObjectId::from_hex(input.expected_blob().unwrap_or_default().as_bytes())
                .map_err(|_| crab_remote_git::Error::InternalInvariant {
                    invariant: "validated browser mutation had an invalid expected blob",
                })?;
            if entry.oid != expected {
                return Ok(BuildOutcome::FileChanged);
            }
        }
    }
    let mut objects = Vec::new();
    let replacement = match input.content() {
        Some(content) => {
            let bytes = content.as_bytes().to_vec();
            let oid = object_id(Kind::Blob, &bytes)?;
            if existing.as_ref().is_some_and(|entry| entry.oid == oid) {
                return Ok(BuildOutcome::Unchanged);
            }
            let mode = if existing
                .as_ref()
                .is_some_and(|entry| entry.mode == crab_remote_git::EntryMode::Executable)
            {
                tree::EntryKind::BlobExecutable
            } else {
                tree::EntryKind::Blob
            };
            objects.push((Kind::Blob, bytes));
            Some((mode.into(), oid))
        }
        None => None,
    };
    let mut edits = crab_remote::objects::TreeEdits::default();
    edits.insert(path, replacement)?;
    let tree_oid = edits
        .apply(operation, snapshot.root_tree_oid(), &mut objects)
        .await?;
    let commit = frozen_commit(tree_oid, parent, actor, input.message().trim(), seconds)?;
    let oid = object_id(Kind::Commit, &commit)?;
    objects.push((Kind::Commit, commit));
    Ok(BuildOutcome::Committed(BuiltCommit { oid, objects }))
}

pub(super) async fn build_upload_commit(
    repository: &crab_remote_git::RemoteGitRepository,
    operation: &crab_remote_git::OperationContext,
    parent: ObjectId,
    upload: &UploadTree,
    actor: &commands::Author,
    seconds: u64,
    message: &str,
) -> Result<BuildOutcome, BuildError> {
    let snapshot = repository
        .snapshot(&crab_remote_git::Revision::Commit(parent), operation)
        .await?;
    let mut objects = Vec::new();
    let root = match build_upload_tree(
        operation,
        Some(snapshot.root_tree_oid()),
        upload,
        &mut objects,
    )
    .await?
    {
        UploadTreeOutcome::Built(oid) => oid,
        UploadTreeOutcome::Exists => return Ok(BuildOutcome::Exists),
        UploadTreeOutcome::NotDirectory => return Ok(BuildOutcome::NotDirectory),
    };
    let commit = frozen_commit(root, parent, actor, message, seconds)?;
    let oid = object_id(Kind::Commit, &commit)?;
    objects.push((Kind::Commit, commit));
    Ok(BuildOutcome::Committed(BuiltCommit { oid, objects }))
}

enum UploadTreeOutcome {
    Built(ObjectId),
    Exists,
    NotDirectory,
}

fn build_upload_tree<'a>(
    operation: &'a crab_remote_git::OperationContext,
    current: Option<ObjectId>,
    upload: &'a UploadTree,
    objects: &'a mut Vec<(Kind, Vec<u8>)>,
) -> futures_util::future::BoxFuture<'a, Result<UploadTreeOutcome, BuildError>> {
    Box::pin(async move {
        let mut entries = match current {
            Some(oid) => read_tree(operation, oid).await?,
            None => Vec::new(),
        };
        for (name, child) in &upload.children {
            let position = entries
                .iter()
                .position(|entry| entry.filename.as_slice() == name);
            if let Some(content) = &child.content {
                if position.is_some() {
                    return Ok(UploadTreeOutcome::Exists);
                }
                let oid = object_id(Kind::Blob, content)?;
                objects.push((Kind::Blob, content.clone()));
                entries.push(tree::Entry {
                    mode: tree::EntryKind::Blob.into(),
                    filename: BString::from(name.clone()),
                    oid,
                });
                continue;
            }
            let existing = match position {
                Some(position) if entries[position].mode.is_tree() => Some(entries[position].oid),
                Some(_) => return Ok(UploadTreeOutcome::NotDirectory),
                None => None,
            };
            let oid = match build_upload_tree(operation, existing, child, objects).await? {
                UploadTreeOutcome::Built(oid) => oid,
                outcome => return Ok(outcome),
            };
            match position {
                Some(position) => entries[position].oid = oid,
                None => entries.push(tree::Entry {
                    mode: tree::EntryKind::Tree.into(),
                    filename: BString::from(name.clone()),
                    oid,
                }),
            }
        }
        Ok(UploadTreeOutcome::Built(encode_tree(entries, objects)?))
    })
}
