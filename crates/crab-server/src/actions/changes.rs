//! Net leaf changes between immutable push endpoints. Never load file contents.
use crab_remote_git::{
    EntryKind, GitPath, OperationContext, RemoteGitRepository, RemoteGitSnapshot, Result,
};
use gix_hash::ObjectId;

use super::plan::MAX_CHANGED_PATHS;

pub(crate) fn limits() -> crab_remote_git::OperationLimits {
    crab_remote_git::OperationLimits {
        max_entries: 2048,
        max_storage_requests: 512,
        max_fetched_bytes: 64 * 1024 * 1024,
        max_inflated_bytes: 128 * 1024 * 1024,
        max_response_bytes: 2 * 1024 * 1024,
        ..Default::default()
    }
}

pub(crate) async fn paths(
    git: &RemoteGitRepository,
    head: &RemoteGitSnapshot,
    base: Option<ObjectId>,
    operation: &OperationContext,
) -> Result<Option<Vec<String>>> {
    let mut names = Vec::new();
    if let Some(commit) = base {
        let before = git.snapshot_retained(commit, operation).await?;
        let changes = head.compare(&before, operation).await?.changes;
        if changes.len() > MAX_CHANGED_PATHS {
            return Ok(None);
        }
        for change in changes {
            // Compare expands ordinary additions/deletions, but a file/tree
            // replacement reports only the top level. Include both sides.
            for (entry, snapshot) in [(change.old, &before), (change.new, head)] {
                if entry.is_some_and(|e| e.kind == EntryKind::Tree) {
                    leaves(snapshot, &change.path, operation, &mut names).await?;
                }
            }
            names.push(change.path);
        }
    } else {
        // Only the verified creation of an entire root history has no base.
        leaves(head, &GitPath::root(), operation, &mut names).await?;
    }
    if names.len() > MAX_CHANGED_PATHS {
        return Ok(None);
    }
    Ok(names
        .iter()
        .map(|path| std::str::from_utf8(path.as_bytes()).ok().map(str::to_owned))
        .collect())
}

async fn leaves(
    snapshot: &RemoteGitSnapshot,
    directory: &GitPath,
    operation: &OperationContext,
    names: &mut Vec<GitPath>,
) -> Result<()> {
    let entries = snapshot.list_tree_recursive(directory, operation).await?;
    names.extend(
        entries
            .into_iter()
            .filter(|entry| entry.kind != EntryKind::Tree)
            .map(|entry| entry.path),
    );
    Ok(())
}
