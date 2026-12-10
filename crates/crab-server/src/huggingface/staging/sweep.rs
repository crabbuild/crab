//! Coordinated expiry of staged Hub objects across serving replicas.

use std::{sync::Arc, time::Duration};

use axum::body::Bytes;
use crab_coordination::{
    CoordinationError, DEFAULT_PUSH_LOCK_TTL, PushLockAcquireContext, RenewingPushLock,
};
use crab_storage::StorageError;
use futures_util::StreamExt as _;
use tokio_util::sync::CancellationToken;

use super::{super::xet::now, STAGING};
use crate::{server::Server, storage_root::StorageRoot};

/// How long staged xorbs stay. `hf_xet` caches the shards it uploads for
/// three weeks and references their xorbs from later uploads without
/// sending them again.
const XORB_STAGED_SECONDS: i64 = 22 * 24 * 60 * 60;
/// How long staged shards and their file index wait for a commit.
const SHARD_STAGED_SECONDS: i64 = 24 * 60 * 60;
const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);
const SWEEP_POLL: Duration = Duration::from_secs(15 * 60);
const SWEEP_RESOURCE: &str = "hugging-face-upload-sweep";
const SWEEP_COMPLETION: &str = ".crab/http-server/v1/hugging-face-sweep";

/// Removes staged uploads once no commit or later upload can use them.
pub(crate) async fn sweep(server: Arc<Server>) -> crate::Result<()> {
    let Some(catalog) = server.catalog() else {
        return Ok(());
    };
    let root = catalog.root();
    let mut locks = PushLockAcquireContext::new(root.store.inner().clone());
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            () = tokio::time::sleep(SWEEP_POLL) => {}
        }
        if let Err(error) = sweep_once(root, &mut locks, &server.cancellation).await {
            tracing::warn!(error = %error, "Hugging Face upload sweep failed");
        }
    }
}

async fn sweep_once(
    root: &StorageRoot,
    locks: &mut PushLockAcquireContext,
    cancellation: &CancellationToken,
) -> crate::Result<()> {
    let marker = root.path(SWEEP_COMPLETION);
    let cutoff = i64::try_from(now().saturating_sub(SWEEP_INTERVAL.as_secs())).unwrap_or(i64::MAX);
    match root.store.head(&marker).await {
        Ok(last) if last.last_modified.timestamp() >= cutoff => return Ok(()),
        Ok(_) | Err(StorageError::NotFound { .. }) => {}
        Err(error) => return Err(error.into()),
    }
    let lock = match locks
        .try_acquire_internal(&root.prefix, SWEEP_RESOURCE, DEFAULT_PUSH_LOCK_TTL)
        .await
    {
        Ok(lock) => lock,
        Err(CoordinationError::PushLockHeld { .. }) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let cancellation = cancellation.child_token();
    let lease = RenewingPushLock::start(lock, &cancellation);
    let result = async {
        // A replica can complete the scan between the first check and lease acquisition.
        match root.store.head(&marker).await {
            Ok(last) if last.last_modified.timestamp() >= cutoff => return Ok(()),
            Ok(_) | Err(StorageError::NotFound { .. }) => {}
            Err(error) => return Err(error),
        };
        let now = i64::try_from(now()).unwrap_or(i64::MAX);
        if let Some((scanned, removed, removed_bytes)) = expire(root, now, &cancellation).await?
            && !cancellation.is_cancelled()
        {
            root.store.put_overwrite(&marker, Bytes::new()).await?;
            tracing::info!(
                scanned,
                removed,
                removed_bytes,
                "Hugging Face upload sweep completed"
            );
        }
        Ok(())
    }
    .await;
    lease.release().await;
    Ok(result?)
}

async fn expire(
    root: &StorageRoot,
    now: i64,
    cancel: &CancellationToken,
) -> Result<Option<(u64, u64, u64)>, StorageError> {
    let prefix = root.path(STAGING);
    let mut entries = root.store.list_stream(&prefix);
    let (mut scanned, mut removed, mut removed_bytes) = (0, 0, 0u64);
    loop {
        let object = tokio::select! {
            biased;
            () = cancel.cancelled() => return Ok(None),
            object = entries.next() => object,
        };
        let Some(object) = object else {
            return Ok(Some((scanned, removed, removed_bytes)));
        };
        let object = object?;
        scanned += 1;
        let Some(kind) = object
            .location
            .prefix_match(&prefix)
            .and_then(|mut parts| parts.nth(1))
        else {
            continue;
        };
        let kept = match kind.as_ref() {
            "xorbs" => XORB_STAGED_SECONDS,
            "shards" | "files" => SHARD_STAGED_SECONDS,
            _ => continue,
        };
        if object.last_modified.timestamp() > now - kept || cancel.is_cancelled() {
            continue;
        }
        match root.store.delete(&object.location).await {
            Ok(()) => {
                removed += 1;
                removed_bytes = removed_bytes.saturating_add(object.size);
            }
            Err(StorageError::NotFound { .. }) => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crab_storage::Store;
    use uuid::Uuid;

    #[tokio::test]
    async fn cleanup_preserves_xorbs_for_client_cache_and_ignores_unknown_kinds() {
        let root = StorageRoot::memory(
            Store::new(Arc::new(object_store::memory::InMemory::new())),
            "hub-sweep",
        );
        let repo = Uuid::now_v7();
        for relative in [
            "xorbs/data",
            "shards/recipe",
            "files/digest/recipe",
            "future/data",
        ] {
            root.store
                .put(
                    &root.path(&format!("{STAGING}/{repo}/{relative}")),
                    Bytes::from_static(b"x"),
                )
                .await
                .unwrap();
        }
        let time = i64::try_from(now()).unwrap();
        let cancel = CancellationToken::new();
        assert_eq!(
            expire(&root, time + 2 * SHARD_STAGED_SECONDS, &cancel)
                .await
                .unwrap(),
            Some((4, 2, 2))
        );
        let entries = root.store.list_prefix(&root.path(STAGING)).await.unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            expire(&root, time + XORB_STAGED_SECONDS + 10, &cancel)
                .await
                .unwrap(),
            Some((2, 1, 1))
        );
        cancel.cancel();
        assert_eq!(
            expire(&root, time + XORB_STAGED_SECONDS + 10, &cancel)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn a_completed_sweep_is_shared_across_replicas() {
        let root = StorageRoot::memory(
            Store::new(Arc::new(object_store::memory::InMemory::new())),
            "hub-sweep",
        );
        let cancel = CancellationToken::new();
        let mut first = PushLockAcquireContext::new(root.store.inner().clone());
        let mut second = PushLockAcquireContext::new(root.store.inner().clone());
        let (one, two) = tokio::join!(
            sweep_once(&root, &mut first, &cancel),
            sweep_once(&root, &mut second, &cancel)
        );
        one.unwrap();
        two.unwrap();
        let marker = root.path(SWEEP_COMPLETION);
        let receipt = root.store.head(&marker).await.unwrap().e_tag;
        assert!(receipt.is_some());
        sweep_once(&root, &mut second, &cancel).await.unwrap();
        assert_eq!(root.store.head(&marker).await.unwrap().e_tag, receipt);
    }
}
