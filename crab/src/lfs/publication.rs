//! LFS dependency publication shared by every Git push entry point.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use crate::core::error::{CrabError, Result, check_cancelled};
use crate::lfs::config::LfsConfig;
use crate::lfs::coordinator::{
    TransferCoordinator, TransferDirection, TransferOutcome, TransferRequest,
};
use crab_git::lfs_pointer::{LfsPointer, hex_encode};
use crab_lfs::{LfsError, LfsLockManager, LfsObjectStore};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

/// Publishes and verifies each LFS dependency introduced after `remote_tips`.
///
/// This gate runs inside the common push pipeline before refs can become
/// visible, so native and remote-helper pushes share one durability boundary.
/// Dependencies reachable from `remote_tips` have already passed the gate.
pub(crate) async fn publish_reachable(
    store: crab_storage::Store,
    prefix: String,
    git_dir: PathBuf,
    tips: Vec<String>,
    remote_tips: Vec<String>,
    cancel: &CancellationToken,
) -> Result<()> {
    publish_reachable_objects(store, prefix, git_dir, tips, remote_tips, cancel)
        .await
        .map(|_| ())
}

/// Publish reachable LFS objects and return their canonical object-store keys.
pub(crate) async fn publish_reachable_objects(
    store: crab_storage::Store,
    prefix: String,
    git_dir: PathBuf,
    tips: Vec<String>,
    remote_tips: Vec<String>,
    cancel: &CancellationToken,
) -> Result<Vec<String>> {
    check_cancelled(cancel)?;
    if tips.is_empty() {
        return Ok(Vec::new());
    }

    let scan_dir = git_dir.clone();
    let scan_cancel = cancel.clone();
    let entries = tokio::task::spawn_blocking(move || {
        crate::lfs::discovery::collect_pointers_from_range_in(
            &scan_dir,
            &tips,
            &remote_tips,
            &scan_cancel,
        )
    })
    .await
    .map_err(|error| CrabError::Io(std::io::Error::other(error)))??;
    check_cancelled(cancel)?;
    if entries.is_empty() {
        return Ok(Vec::new());
    }

    check_locks(&store, &prefix, &entries).await?;

    let mut pointers = HashMap::<[u8; 32], LfsPointer>::new();
    for (_path, pointer) in entries {
        check_cancelled(cancel)?;
        match pointers.get(&pointer.oid) {
            Some(existing) if existing.size != pointer.size => {
                return Err(CrabError::LfsObjectCorrupt {
                    oid: hex_encode(&pointer.oid),
                });
            }
            Some(_) => {}
            None => {
                pointers.insert(pointer.oid, pointer);
            }
        }
    }

    let config = LfsConfig::resolve(&lfs_config_root(&git_dir))?;
    let remote = Arc::new(LfsObjectStore::new(store, &prefix));
    let local_lfs_dir = config.storage_dir(&git_dir);
    let object_keys = pointers
        .keys()
        .map(|oid| LfsObjectStore::object_path_for_prefix(&prefix, oid).to_string())
        .collect::<Vec<_>>();
    let pointers = Arc::new(pointers);
    let requests = pointers.values().map(transfer_request).collect::<Vec<_>>();

    // Presence checks are bounded too. This prevents a large push from
    // creating an unbounded set of HEAD/body-verification futures before the
    // upload phase starts, while still refusing to trust a corrupt object.
    let missing = Arc::new(Mutex::new(Vec::<TransferRequest>::new()));
    let missing_for_operation = Arc::clone(&missing);
    let remote_for_operation = Arc::clone(&remote);
    TransferCoordinator::new((&config).into(), cancel)
        .execute(
            TransferDirection::Upload,
            requests,
            move |request, cancel| {
                let missing = Arc::clone(&missing_for_operation);
                let remote = Arc::clone(&remote_for_operation);
                async move {
                    if cancel.is_cancelled() {
                        return Err(CrabError::Cancelled);
                    }
                    match remote.verify_size(&request.oid, request.size).await {
                        Ok(()) => Ok(TransferOutcome::AlreadyValid),
                        Err(LfsError::ObjectMissing { .. } | LfsError::ObjectCorrupt { .. }) => {
                            missing.lock().await.push(request);
                            Ok(TransferOutcome::Skipped)
                        }
                        Err(error) => Err(CrabError::from(error)),
                    }
                }
            },
        )
        .await?;

    let missing = std::mem::take(&mut *missing.lock().await);
    if missing.is_empty() {
        return Ok(object_keys);
    }

    // The upload operation validates the local cache bytes, streams them to
    // the remote, and performs a final remote verification before publication
    // can continue. A single coordinator owns retries and cancellation for
    // this phase, matching porcelain and custom-agent transfers.
    let remote_for_operation = Arc::clone(&remote);
    let pointers_for_operation = Arc::clone(&pointers);
    TransferCoordinator::new((&config).into(), cancel)
        .execute(
            TransferDirection::Upload,
            missing,
            move |request, cancel| {
                let remote = Arc::clone(&remote_for_operation);
                let pointers = Arc::clone(&pointers_for_operation);
                let local_path = crate::lfs::cache::object_path(&local_lfs_dir, &request.oid);
                async move {
                    if cancel.is_cancelled() {
                        return Err(CrabError::Cancelled);
                    }
                    let metadata = tokio::fs::metadata(&local_path).await.map_err(|error| {
                        if error.kind() == std::io::ErrorKind::NotFound {
                            CrabError::LfsObjectMissing {
                                oid: hex_encode(&request.oid),
                            }
                        } else {
                            CrabError::Io(error)
                        }
                    })?;
                    check_cancelled(&cancel)?;
                    if metadata.len() != request.size {
                        return Err(CrabError::LfsObjectCorrupt {
                            oid: hex_encode(&request.oid),
                        });
                    }
                    let pointer = pointers.get(&request.oid).ok_or_else(|| {
                        CrabError::Internal("LFS publication request lost its pointer".to_owned())
                    })?;
                    if pointer.size != request.size {
                        return Err(CrabError::LfsObjectCorrupt {
                            oid: hex_encode(&request.oid),
                        });
                    }
                    remote
                        .put_stream_with_size(&request.oid, Some(request.size), &local_path)
                        .await
                        .map_err(CrabError::from)?;
                    check_cancelled(&cancel)?;
                    remote
                        .verify_size(&request.oid, request.size)
                        .await
                        .map_err(CrabError::from)?;
                    Ok(TransferOutcome::Transferred)
                }
            },
        )
        .await?;

    Ok(object_keys)
}

fn transfer_request(pointer: &LfsPointer) -> TransferRequest {
    TransferRequest {
        oid: pointer.oid,
        size: pointer.size,
    }
}

fn lfs_config_root(git_dir: &std::path::Path) -> PathBuf {
    let common_dir = crate::git::discover::resolve_common_dir(git_dir);
    if let Some(current_root) = crab_git::discover::current_worktree_root() {
        let discovered_common =
            crab_git::discover::resolve_common_dir(&crab_git::discover::discover_git_dir());
        if same_path(&common_dir, &discovered_common) {
            return current_root;
        }
    }
    git_dir
        .parent()
        .map_or_else(|| git_dir.to_path_buf(), PathBuf::from)
}

fn same_path(left: &std::path::Path, right: &std::path::Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

async fn check_locks(
    store: &crab_storage::Store,
    prefix: &str,
    entries: &[(String, LfsPointer)],
) -> Result<()> {
    let owner = crate::cmd::lfs::store_setup::git_user_identity().unwrap_or_default();
    let paths: Vec<String> = entries
        .iter()
        .map(|(path, _)| path)
        .filter(|path| !path.is_empty())
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let manager = LfsLockManager::lfs(store.clone(), prefix);
    let conflicts = manager.check_conflicts(&paths, &owner).await?;
    let Some(conflict) = conflicts.first() else {
        return Ok(());
    };
    Err(CrabError::LfsLockConflict {
        path: conflict.path.clone(),
        owner: conflict.owner.clone(),
    })
}

#[cfg(test)]
#[path = "publication_tests.rs"]
mod tests;
