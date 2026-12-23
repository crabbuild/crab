//! Produce a one-commit Git pack for an authorized first checkout.
use super::{Error, Result, actions::Run};
use crate::server::Server;
use crab_remote_git::{
    DirectoryMetadata, EntryKind, GeneratedPack, GitPath, OperationContext, OperationKind,
    PageRequest, RemoteGitRepository, RepositoryOptions,
};
use gix_hash::ObjectId;
use std::collections::BTreeSet;

// Reserve room on the 128 MiB overlay for block rounding, the Git index
// and step outputs. The guest releases each staged chunk as it is copied.
const ENTRY_LIMIT: usize = 8192;
const DIRECTORY_LIMIT: usize = 1024;
const BLOB_LIMIT: u64 = 48 * 1024 * 1024;
const PACK_LIMIT: u64 = 24 * 1024 * 1024;
const TOO_LARGE: Error = Error::Invalid(
    "This commit is too large for a job. The limits are 8,192 files, 1,024 folders in 16 levels, 48 MiB of files and 24 MiB compressed.",
);

async fn select(
    git: &RemoteGitRepository,
    commit: ObjectId,
    operation: &OperationContext,
) -> crab_remote_git::Result<Option<Vec<ObjectId>>> {
    let snapshot = git.snapshot_retained(commit, operation).await?;
    let mut objects = BTreeSet::from([commit, snapshot.root_tree_oid()]);
    let mut directories = vec![GitPath::root()];
    let mut entries = 0;
    let mut trees = 0;
    let mut bytes = 0_u64;
    // Reject a large tree at the first overflowing page. Never enumerate
    // history or pull in blobs from another commit for a shallow checkout.
    while let Some(path) = directories.pop() {
        let mut after = None;
        loop {
            // BlobSizes reads the bodies in a batch. Bound each batch even
            // when a single directory fills the entire checkout allowance.
            let page = snapshot
                .list_directory_with_metadata(
                    &path,
                    &PageRequest::new(128, after)?,
                    DirectoryMetadata::BlobSizes,
                    operation,
                )
                .await?;
            entries += page.items.len();
            if entries > ENTRY_LIMIT || (entries == ENTRY_LIMIT && page.next.is_some()) {
                return Ok(None);
            }
            for entry in page.items {
                match entry.kind {
                    EntryKind::Tree => {
                        trees += 1;
                        if trees > DIRECTORY_LIMIT || entry.path.components().count() > 16 {
                            return Ok(None);
                        }
                        directories.push(entry.path);
                    }
                    // Git leaves an empty folder. The commit belongs to
                    // another repository, so no pack here can contain it.
                    EntryKind::Submodule => continue,
                    EntryKind::Blob | EntryKind::Symlink => {
                        // Repeated blobs occupy space at every checked-out path.
                        bytes = bytes.saturating_add(entry.size.unwrap_or(u64::MAX));
                        if bytes > BLOB_LIMIT {
                            return Ok(None);
                        }
                    }
                }
                objects.insert(entry.oid);
            }
            after = page.next;
            if after.is_none() {
                break;
            }
        }
    }
    Ok(Some(objects.into_iter().collect()))
}

pub(super) async fn pack(server: &Server, run: &Run) -> Result<GeneratedPack> {
    let repo = server
        .repositories
        .by_id(run.key.repository)
        .filter(|r| r.ownership_epoch == run.owner_epoch)
        .ok_or(Error::AccessDenied)?;
    let commit = ObjectId::from_hex(run.commit.as_bytes()).map_err(Error::sdk)?;
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let permit = server.acquire_transfer(&cancel).await.map_err(Error::sdk)?;
    let result = async {
        let options = RepositoryOptions::new(
            Default::default(),
            crab_remote_git::OperationLimits {
                max_logical_objects: 32_768,
                max_storage_requests: 512,
                max_fetched_bytes: 64 * 1024 * 1024,
                max_inflated_bytes: 128 * 1024 * 1024,
                ..Default::default()
            },
        )
        .map_err(Error::sdk)?;
        let (_view, git) = repo
            .open_capsule_repository(server, options, &cancel)
            .await
            .map_err(Error::sdk)?;
        let operation = git
            .operation(OperationKind::Tree, &cancel)
            .await
            .map_err(Error::sdk)?;
        // A larger tree also exceeds the read limits above. Both are final.
        let refused = |error| match error {
            crab_remote_git::Error::LimitExceeded { .. } => TOO_LARGE,
            error => Error::sdk(error),
        };
        let selected = select(&git, commit, &operation).await;
        let objects = operation
            .finish(selected)
            .await
            .map_err(refused)?
            .ok_or(TOO_LARGE)?;
        let pack = git
            .generate_pack(&objects, &cancel)
            .await
            .map_err(refused)?;
        if pack.size() > PACK_LIMIT {
            return Err(TOO_LARGE);
        }
        if pack.object_count() as usize != objects.len() {
            return Err(Error::sdk(std::io::Error::other(
                "Incomplete Actions checkout pack",
            )));
        }
        Ok(pack)
    }
    .await;
    permit.release().await;
    result
}
