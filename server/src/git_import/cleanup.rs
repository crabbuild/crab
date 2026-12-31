//! Bounded cleanup and background garbage collection for cancelled or abandoned Git imports.

use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, SystemTime},
};

use bytes::Bytes;
use crab_coordination::{GcFenceLease, gc_fence::DEFAULT_GC_FENCE_TTL};
use crab_storage::StorageError;
use futures_util::StreamExt;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ImportError, jobs, mirror};
use crate::{
    catalog::{CatalogError, CatalogStore, RepositoryApplicationState},
    server::Server,
    storage_root::StorageRoot,
};

const STAGING_PREFIX: &str = ".crab/http-server/v1/git-imports/staging";
const CLEANUP_MARKER_PREFIX: &str = ".crab/http-server/v1/git-imports/cleanup";
const MAX_CLEANUP_OBJECTS: usize = 10_000;
const MAX_COORDINATION_OBJECTS: usize = 256;
const MAX_SNAPSHOT_OBJECTS: usize = 64;
const MAX_STALE_STAGING_BATCH: usize = 256;
const MAX_MARKER_BATCH: usize = 64;
const MAX_MARKER_BYTES: u64 = 64 * 1024;
const STALE_STAGING_GRACE: Duration = Duration::from_secs(24 * 60 * 60);
const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PendingCleanup {
    repository_id: Uuid,
    mirror: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshots_prefix: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SweepStats {
    pub(super) markers_processed: usize,
    pub(super) markers_completed: usize,
    pub(super) staging_deleted: usize,
}

fn staging_pack_path(root: &StorageRoot, repository_id: Uuid) -> Path {
    root.path(&format!("{STAGING_PREFIX}/{repository_id}.pack"))
}

fn marker_path(root: &StorageRoot, repository_id: Uuid) -> Path {
    root.path(&format!("{CLEANUP_MARKER_PREFIX}/{repository_id}.json"))
}

async fn delete_ignoring_not_found(
    store: &crab_storage::Store,
    path: &Path,
) -> Result<(), ImportError> {
    match store.delete(path).await {
        Ok(()) | Err(StorageError::NotFound { .. }) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Remove the catalog reservation (if any) and clean up all job/staging/unpublished repo artifacts.
pub(super) async fn cleanup_cancelled(
    catalog: &CatalogStore,
    target: &jobs::CleanupTarget,
) -> Result<(), ImportError> {
    match catalog.cancel_git_import(target.repository_id).await {
        Ok(_) => {}
        Err(CatalogError::Conflict) => {
            let (document, _) = catalog.load().await.map_err(ImportError::Catalog)?;
            if document.repositories.iter().any(|record| {
                record.id == target.repository_id
                    && record.application == RepositoryApplicationState::CellReady
            }) {
                return Err(ImportError::AlreadySucceeded);
            }
            return Err(ImportError::Catalog(CatalogError::Conflict));
        }
        Err(error) => return Err(ImportError::Catalog(error)),
    }

    let root = catalog.root();
    let snapshots_prefix = jobs::snapshots_prefix(root, &target.key);
    let marker = marker_path(root, target.repository_id);
    match cleanup_storage(
        catalog,
        target.repository_id,
        target.mirror,
        target.snapshot_path.as_ref(),
        Some(&snapshots_prefix),
    )
    .await
    {
        Ok(true) => {
            if let Err(error) = delete_ignoring_not_found(&root.store, &marker).await {
                tracing::warn!(
                    repository = %target.repository_id,
                    error = ?error,
                    "failed to delete Git import cleanup marker after completion"
                );
            }
        }
        Ok(false) => {
            record_pending_cleanup(
                root,
                &PendingCleanup {
                    repository_id: target.repository_id,
                    mirror: target.mirror,
                    snapshots_prefix: Some(snapshots_prefix.as_ref().to_owned()),
                },
            )
            .await;
        }
        Err(error) => {
            tracing::warn!(
                repository = %target.repository_id,
                error = ?error,
                "Git import artifact cleanup deferred to background GC"
            );
            record_pending_cleanup(
                root,
                &PendingCleanup {
                    repository_id: target.repository_id,
                    mirror: target.mirror,
                    snapshots_prefix: Some(snapshots_prefix.as_ref().to_owned()),
                },
            )
            .await;
        }
    }
    Ok(())
}

async fn record_pending_cleanup(root: &StorageRoot, pending: &PendingCleanup) {
    let Ok(body) = serde_json::to_vec(pending) else {
        return;
    };
    if let Err(error) = root
        .store
        .put_overwrite(&marker_path(root, pending.repository_id), Bytes::from(body))
        .await
    {
        tracing::warn!(
            repository = %pending.repository_id,
            error = ?error,
            "failed to write deferred Git import cleanup marker"
        );
    }
}

/// Returns `Ok(true)` when all targeted artifacts have been deleted cleanly.
async fn cleanup_storage(
    catalog: &CatalogStore,
    repository_id: Uuid,
    is_mirror: bool,
    snapshot_path: Option<&Path>,
    snapshots_prefix: Option<&Path>,
) -> Result<bool, ImportError> {
    let root = catalog.root();
    let store = &root.store;

    delete_ignoring_not_found(store, &staging_pack_path(root, repository_id)).await?;

    if let Some(path) = snapshot_path {
        delete_ignoring_not_found(store, path).await?;
    }

    let mut complete = true;
    if let Some(prefix) = snapshots_prefix {
        let mut count = 0usize;
        let mut stream = store.list_stream(prefix);
        while let Some(item) = stream.next().await {
            let meta = item?;
            if count >= MAX_SNAPSHOT_OBJECTS {
                complete = false;
                break;
            }
            delete_ignoring_not_found(store, &meta.location).await?;
            count += 1;
        }
    }

    if is_mirror {
        mirror::remove_artifacts(root, repository_id).await?;
    }

    let repo_prefix = root
        .repository_prefix(&format!("git-imports/{repository_id}"))
        .map_err(ImportError::Setup)?;
    let repo_prefix_path = Path::from(format!("{repo_prefix}/"));
    let has_repo_objects = !matches!(
        store.list_prefix_bounded(&repo_prefix_path, 1).await?,
        Some(ref objects) if objects.is_empty()
    );
    if !has_repo_objects {
        return Ok(complete);
    }

    let (document, _) = catalog.load().await.map_err(ImportError::Catalog)?;
    if document
        .repositories
        .iter()
        .any(|record| record.id == repository_id)
        || document
            .retired_imports
            .iter()
            .any(|retired| retired.repository.id == repository_id)
        || document
            .deleted_repositories
            .iter()
            .any(|deleted| deleted.repository.id == repository_id)
    {
        return Ok(complete);
    }

    let lease = match GcFenceLease::acquire_sweep(store.inner(), &repo_prefix, DEFAULT_GC_FENCE_TTL)
        .await
    {
        Ok(lease) => lease,
        Err(error) => {
            tracing::warn!(
                repository = %repository_id,
                error = %error,
                "deferring unpublished Git import prefix cleanup while GC fence is held"
            );
            return Ok(false);
        }
    };

    let coordination_prefix = format!("{repo_prefix}/locks/");
    let mut deleted = 0usize;
    let mut capped = false;
    let delete_result: Result<(), ImportError> = async {
        let mut stream = store.list_stream(&repo_prefix_path);
        while let Some(item) = stream.next().await {
            let meta = item?;
            if meta.location.as_ref().starts_with(&coordination_prefix) {
                continue;
            }
            if deleted >= MAX_CLEANUP_OBJECTS {
                capped = true;
                break;
            }
            delete_ignoring_not_found(store, &meta.location).await?;
            deleted += 1;
        }
        Ok(())
    }
    .await;

    if let Err(error) = lease.release().await {
        tracing::warn!(
            repository = %repository_id,
            error = %error,
            "Git import cleanup GC fence release failed"
        );
    }
    delete_result?;

    if capped {
        return Ok(false);
    }

    let mut coord_count = 0usize;
    let mut coord_stream = store.list_stream(&Path::from(format!("{repo_prefix}/locks")));
    while let Some(item) = coord_stream.next().await {
        let meta = item?;
        if coord_count >= MAX_COORDINATION_OBJECTS {
            return Ok(false);
        }
        delete_ignoring_not_found(store, &meta.location).await?;
        coord_count += 1;
    }

    Ok(complete)
}

/// Sweep deferred cleanup markers and orphaned staging packs older than `staging_grace`.
pub(super) async fn sweep_stale_once(
    catalog: &CatalogStore,
    staging_grace: Duration,
    now: SystemTime,
) -> Result<SweepStats, ImportError> {
    let root = catalog.root();
    let store = &root.store;
    let mut stats = SweepStats::default();

    let (document, _) = catalog.load().await.map_err(ImportError::Catalog)?;
    let protected: HashSet<Uuid> = document
        .repositories
        .iter()
        .map(|record| record.id)
        .chain(
            document
                .retired_imports
                .iter()
                .map(|retired| retired.repository.id),
        )
        .chain(
            document
                .deleted_repositories
                .iter()
                .map(|deleted| deleted.repository.id),
        )
        .collect();

    let markers_prefix = root.path(CLEANUP_MARKER_PREFIX);
    let mut marker_metas = Vec::new();
    let mut marker_stream = store.list_stream(&markers_prefix);
    while let Some(item) = marker_stream.next().await {
        marker_metas.push(item?);
        if marker_metas.len() >= MAX_MARKER_BATCH {
            break;
        }
    }
    for meta in marker_metas {
        stats.markers_processed += 1;
        let bytes = match store
            .get_with_etag_bounded(&meta.location, MAX_MARKER_BYTES)
            .await
        {
            Ok((bytes, _)) => bytes,
            Err(StorageError::NotFound { .. }) => continue,
            Err(error) => {
                tracing::warn!(path = %meta.location, error = ?error, "failed reading Git import cleanup marker");
                continue;
            }
        };
        let Ok(pending) = serde_json::from_slice::<PendingCleanup>(&bytes) else {
            let _ = delete_ignoring_not_found(store, &meta.location).await;
            continue;
        };
        if protected.contains(&pending.repository_id) {
            if delete_ignoring_not_found(store, &meta.location)
                .await
                .is_ok()
            {
                stats.markers_completed += 1;
            }
            continue;
        }
        let snapshots_prefix = pending.snapshots_prefix.as_deref().map(Path::from);
        match cleanup_storage(
            catalog,
            pending.repository_id,
            pending.mirror,
            None,
            snapshots_prefix.as_ref(),
        )
        .await
        {
            Ok(true) => {
                if delete_ignoring_not_found(store, &meta.location)
                    .await
                    .is_ok()
                {
                    stats.markers_completed += 1;
                }
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(
                    repository = %pending.repository_id,
                    error = ?error,
                    "deferred Git import cleanup attempt failed"
                );
            }
        }
    }

    let cutoff = now
        .checked_sub(staging_grace)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let staging_prefix = root.path(STAGING_PREFIX);
    let mut staging_metas = Vec::new();
    let mut staging_stream = store.list_stream(&staging_prefix);
    while let Some(item) = staging_stream.next().await {
        staging_metas.push(item?);
        if staging_metas.len() >= MAX_STALE_STAGING_BATCH {
            break;
        }
    }
    for meta in staging_metas {
        let Some(filename) = meta.location.filename() else {
            continue;
        };
        let Some(stem) = filename.strip_suffix(".pack") else {
            continue;
        };
        let Ok(repository_id) = Uuid::parse_str(stem) else {
            continue;
        };
        if SystemTime::from(meta.last_modified) > cutoff || protected.contains(&repository_id) {
            continue;
        }
        if delete_ignoring_not_found(store, &meta.location)
            .await
            .is_ok()
        {
            stats.staging_deleted += 1;
        }
    }

    Ok(stats)
}

/// Periodically sweep stale Git import staging objects and deferred cleanup markers.
pub(crate) async fn run(server: Arc<Server>) -> crate::Result<()> {
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            () = tokio::time::sleep(SWEEP_INTERVAL) => {}
        }
        if let Some(catalog) = server.catalog()
            && let Err(error) =
                sweep_stale_once(&catalog, STALE_STAGING_GRACE, SystemTime::now()).await
        {
            tracing::warn!(error = ?error, "Git import stale cleanup sweep failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{
        BrowserNamespace, GitImportReservation, MembershipActor, visibility::Visibility,
    };
    use object_store::memory::InMemory;

    #[tokio::test]
    async fn sweep_stale_reaps_orphaned_staging_packs_after_grace_and_preserves_active_and_retired()
    {
        let root = StorageRoot::memory(
            crab_storage::Store::new(Arc::new(InMemory::new())),
            "git-import-cleanup",
        );
        let catalog = CatalogStore::new(root.clone());

        let orphan_id = Uuid::now_v7();
        let fresh_id = Uuid::now_v7();
        let active_id = Uuid::now_v7();

        catalog
            .reserve_git_import(
                BrowserNamespace::Personal("alice".into()),
                GitImportReservation {
                    id: active_id,
                    name: "active-repo".into(),
                    description: String::new(),
                    visibility: Visibility::Private,
                    forked_from: None,
                    mirror: None,
                },
                MembershipActor {
                    issuer: "https://issuer".into(),
                    subject: "alice".into(),
                },
                vec![],
            )
            .await
            .unwrap();

        for id in [orphan_id, fresh_id, active_id] {
            root.store
                .put_overwrite(&staging_pack_path(&root, id), Bytes::from_static(b"PACK"))
                .await
                .unwrap();
        }

        let stats = sweep_stale_once(&catalog, STALE_STAGING_GRACE, SystemTime::now())
            .await
            .unwrap();
        assert_eq!(stats.staging_deleted, 0);

        let future = SystemTime::now() + Duration::from_secs(25 * 3600);
        let stats = sweep_stale_once(&catalog, STALE_STAGING_GRACE, future)
            .await
            .unwrap();
        assert_eq!(stats.staging_deleted, 2);
        assert!(matches!(
            root.store.head(&staging_pack_path(&root, orphan_id)).await,
            Err(StorageError::NotFound { .. })
        ));
        assert!(
            root.store
                .head(&staging_pack_path(&root, active_id))
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn sweep_stale_drains_deferred_cleanup_markers_and_skips_ready_or_retired() {
        let root = StorageRoot::memory(
            crab_storage::Store::new(Arc::new(InMemory::new())),
            "git-import-cleanup-markers",
        );
        let catalog = CatalogStore::new(root.clone());

        let pending_id = Uuid::now_v7();
        let ready_id = Uuid::now_v7();

        catalog
            .reserve_git_import(
                BrowserNamespace::Personal("alice".into()),
                GitImportReservation {
                    id: ready_id,
                    name: "ready-repo".into(),
                    description: String::new(),
                    visibility: Visibility::Private,
                    forked_from: None,
                    mirror: None,
                },
                MembershipActor {
                    issuer: "https://issuer".into(),
                    subject: "alice".into(),
                },
                vec![],
            )
            .await
            .unwrap();
        catalog.mark_cell_ready(ready_id).await.unwrap();

        let orphan_prefix = root
            .repository_prefix(&format!("git-imports/{pending_id}"))
            .unwrap();
        let orphan_obj = Path::from(format!("{orphan_prefix}/layout"));
        root.store
            .put_overwrite(&orphan_obj, Bytes::from_static(b"leftover"))
            .await
            .unwrap();
        root.store
            .put_overwrite(
                &staging_pack_path(&root, pending_id),
                Bytes::from_static(b"PACK"),
            )
            .await
            .unwrap();
        record_pending_cleanup(
            &root,
            &PendingCleanup {
                repository_id: pending_id,
                mirror: false,
                snapshots_prefix: None,
            },
        )
        .await;

        let ready_prefix = root
            .repository_prefix(&format!("git-imports/{ready_id}"))
            .unwrap();
        let ready_obj = Path::from(format!("{ready_prefix}/layout"));
        root.store
            .put_overwrite(&ready_obj, Bytes::from_static(b"live"))
            .await
            .unwrap();
        record_pending_cleanup(
            &root,
            &PendingCleanup {
                repository_id: ready_id,
                mirror: false,
                snapshots_prefix: None,
            },
        )
        .await;

        let stats = sweep_stale_once(&catalog, STALE_STAGING_GRACE, SystemTime::now())
            .await
            .unwrap();
        assert_eq!(stats.markers_processed, 2);
        assert_eq!(stats.markers_completed, 2);
        assert!(matches!(
            root.store.head(&orphan_obj).await,
            Err(StorageError::NotFound { .. })
        ));
        assert!(matches!(
            root.store.head(&staging_pack_path(&root, pending_id)).await,
            Err(StorageError::NotFound { .. })
        ));
        assert!(matches!(
            root.store.head(&marker_path(&root, pending_id)).await,
            Err(StorageError::NotFound { .. })
        ));
        assert!(root.store.head(&ready_obj).await.is_ok());
        assert!(matches!(
            root.store.head(&marker_path(&root, ready_id)).await,
            Err(StorageError::NotFound { .. })
        ));
    }
}
