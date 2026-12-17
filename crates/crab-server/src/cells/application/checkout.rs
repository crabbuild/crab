//! Produce a one-commit Git pack for an authorized first checkout.
use super::{Error, Result, actions::Run};
use crate::server::Server;
use base64::{Engine, engine::general_purpose::STANDARD};
use crab_remote_git::{
    DirectoryMetadata, EntryKind, GitPath, OperationContext, OperationKind, PageRequest,
    RemoteGitRepository, RepositoryOptions,
};
use gix_hash::ObjectId;
use std::collections::BTreeSet;

const PACK_LIMIT: u64 = 32 * 1024;

async fn select(
    git: &RemoteGitRepository,
    commit: ObjectId,
    operation: &OperationContext,
) -> crab_remote_git::Result<Option<Vec<ObjectId>>> {
    let snapshot = git.snapshot_retained(commit, operation).await?;
    let mut objects = BTreeSet::from([commit, snapshot.root_tree_oid()]);
    let mut directories = vec![GitPath::root()];
    let mut entries = 0;
    let mut bytes = 0_u64;
    // Reject a large tree at the first overflowing page. Never enumerate
    // history or pull in blobs from another commit for a shallow checkout.
    while let Some(path) = directories.pop() {
        let page = snapshot
            .list_directory_with_metadata(
                &path,
                &PageRequest::new(12, None)?,
                DirectoryMetadata::BlobSizes,
                operation,
            )
            .await?;
        entries += page.items.len();
        if page.next.is_some() || entries > 12 {
            return Ok(None);
        }
        for entry in page.items {
            match entry.kind {
                EntryKind::Tree => directories.push(entry.path),
                EntryKind::Blob => {
                    bytes = bytes.saturating_add(entry.size.unwrap_or(u64::MAX));
                    if bytes > PACK_LIMIT {
                        return Ok(None);
                    }
                }
                _ => return Ok(None),
            }
            objects.insert(entry.oid);
        }
    }
    Ok(Some(objects.into_iter().collect()))
}

pub(super) async fn pack(server: &Server, run: &Run) -> Result<String> {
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
        let (_view, git) = repo
            .open_capsule_repository(server, RepositoryOptions::default(), &cancel)
            .await
            .map_err(Error::sdk)?;
        let operation = git
            .operation(OperationKind::Tree, &cancel)
            .await
            .map_err(Error::sdk)?;
        let selected = select(&git, commit, &operation).await;
        let objects = operation
            .finish(selected)
            .await
            .map_err(Error::sdk)?
            .ok_or(Error::Invalid("Unsupported Actions checkout tree"))?;
        let pack = git
            .generate_pack(&objects, &cancel)
            .await
            .map_err(Error::sdk)?;
        if pack.size() > PACK_LIMIT || pack.object_count() as usize != objects.len() {
            return Err(Error::Invalid("Unsupported Actions checkout pack"));
        }
        let data = tokio::fs::read(pack.path()).await.map_err(Error::sdk)?;
        Ok(STANDARD.encode(data))
    }
    .await;
    permit.release().await;
    result
}
