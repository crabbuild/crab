//! Coordinated expiry of staged Hub objects across serving replicas.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use axum::body::Bytes;
use crab_coordination::{
    CoordinationError, DEFAULT_PUSH_LOCK_TTL, PushLockAcquireContext, RenewingPushLock,
};
use crab_storage::StorageError;
use futures_util::TryStreamExt as _;
use object_store::path::Path;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    STAGING, Staging, now,
    quota::{self, QUOTA_OBJECT, Usage},
};
use crate::{server::Server, storage_root::StorageRoot};

/// How long staged xorbs stay. `hf_xet` caches the shards it uploads for
/// three weeks and references their xorbs from later uploads without
/// sending them again.
const XORB_STAGED_SECONDS: i64 = crate::cells::xet_index::XORB_REUSE_SECONDS;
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
            Err(error) => return Err(error.into()),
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
    result
}

pub(super) fn retention(kind: &str) -> Option<i64> {
    match kind {
        "xorbs" => Some(XORB_STAGED_SECONDS),
        "shards" | "files" => Some(SHARD_STAGED_SECONDS),
        _ => None,
    }
}

async fn expire(
    root: &StorageRoot,
    now: i64,
    cancel: &CancellationToken,
) -> crate::Result<Option<(u64, u64, u64)>> {
    let prefix = root.path(STAGING);
    let mut entries = root.store.list_stream(&prefix);
    let mut repositories = BTreeMap::new();
    let (mut scanned, mut removed, mut removed_bytes) = (0, 0, 0u64);
    loop {
        let object = tokio::select! {
            biased;
            () = cancel.cancelled() => return Ok(None),
            object = entries.try_next() => object?,
        };
        let Some(object) = object else { break };
        scanned += 1;
        let Some(mut parts) = object.location.prefix_match(&prefix) else {
            continue;
        };
        let Some(repository) = parts
            .next()
            .and_then(|part| Uuid::parse_str(part.as_ref()).ok())
        else {
            continue;
        };
        let Some(kind) = parts.next() else { continue };
        if kind.as_ref() == QUOTA_OBJECT {
            repositories.entry(repository).or_insert(false);
        } else if retention(kind.as_ref())
            .is_some_and(|age| object.last_modified.timestamp() <= now - age)
        {
            repositories.insert(repository, true);
        }
    }

    for (repository, expired) in repositories {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let staging = Staging::for_repository(root, repository);
        let result = expire_repository(&staging, now, expired, cancel)
            .await
            .map_err(|error| crate::Error::Maintenance(Box::new(error)))?;
        removed += result.0;
        removed_bytes = removed_bytes.saturating_add(result.1);
    }
    Ok(Some((scanned, removed, removed_bytes)))
}

async fn expire_repository(
    staging: &Staging,
    now: i64,
    expired: bool,
    cancel: &CancellationToken,
) -> Result<(u64, u64), quota::Error> {
    let timestamp = u64::try_from(now).unwrap_or_default();
    if !expired
        && !staging.usage().await?.is_some_and(|(usage, _)| {
            usage
                .reconcile_after
                .is_some_and(|after| after <= timestamp)
        })
    {
        return Ok((0, 0));
    }

    let cancel = cancel.child_token();
    let Some(lease) = staging.housekeeping_lease(&cancel).await? else {
        // Active writes keep their own lease; a later sweep can reclaim these objects.
        return Ok((0, 0));
    };
    let result = async {
        let mut previous = staging.usage().await?;
        if previous
            .as_ref()
            .is_some_and(|(usage, _)| usage.reconcile_after.is_some_and(|after| after > timestamp))
        {
            return Ok((0, 0));
        }
        if let Some((usage, tag)) = previous.as_mut()
            && usage.reconcile_after.is_none()
        {
            // A process can die after deleting its last expired object. Keep
            // that repository eligible for reconciliation on the next sweep.
            usage.reconcile_after = Some(timestamp);
            *tag = staging.save_usage(*usage, Some(tag.clone())).await?;
        }
        let mut entries = staging
            .store
            .list_stream(&Path::from(staging.prefix.as_str()));
        let mut usage = Usage::default();
        let (mut removed, mut removed_bytes) = (0, 0u64);
        loop {
            let object = tokio::select! {
                biased;
                () = cancel.cancelled() => return Ok((removed, removed_bytes)),
                object = entries.try_next() => object?,
            };
            let Some(object) = object else { break };
            let Some(age) = staging.retention(&object.location) else {
                continue;
            };
            if object.last_modified.timestamp() > now - age {
                usage.record(object.size);
                continue;
            }
            match staging.store.delete(&object.location).await {
                Ok(()) => {
                    removed += 1;
                    removed_bytes = removed_bytes.saturating_add(object.size);
                }
                Err(StorageError::NotFound { .. }) => {}
                Err(error) => return Err(error.into()),
            }
        }
        if !cancel.is_cancelled() {
            // A partial or cancelled sweep leaves the previous upper bound.
            staging
                .save_usage(usage, previous.map(|(_, tag)| tag))
                .await?;
        }
        Ok((removed, removed_bytes))
    }
    .await;
    lease.release().await;
    result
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
        let staging = Staging::for_repository(&root, repo);
        let paths: Vec<_> = entries.iter().map(|entry| &entry.location).collect();
        assert_eq!(paths.len(), 3);
        assert!(paths.contains(&&staging.path("xorbs", "data")));
        assert!(paths.contains(&&staging.path("future", "data")));
        assert_eq!(
            expire(&root, time + XORB_STAGED_SECONDS + 10, &cancel)
                .await
                .unwrap(),
            Some((3, 1, 1))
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
    async fn expiry_preserves_uncertain_charges_until_reconciliation_is_safe() {
        let root = StorageRoot::memory(
            Store::new(Arc::new(object_store::memory::InMemory::new())),
            "hub-sweep",
        );
        let staging = Staging::for_repository(&root, Uuid::now_v7());
        let path = staging.path("shards", "one");
        staging
            .store
            .put(&path, Bytes::from_static(b"x"))
            .await
            .unwrap();
        let cutoff = now() + 2 * SHARD_STAGED_SECONDS as u64;
        let mut usage = Usage::default();
        usage.record(1);
        // An unacknowledged reservation holds another byte through the grace period.
        usage.record(1);
        usage.reconcile_after = Some(cutoff + 10);
        staging.save_usage(usage, None).await.unwrap();

        let cancel = CancellationToken::new();
        expire(&root, cutoff.try_into().unwrap(), &cancel)
            .await
            .unwrap();
        assert_eq!(staging.usage().await.unwrap().unwrap().0, usage);
        assert!(root.store.head(&path).await.is_ok());

        expire(&root, (cutoff + 10).try_into().unwrap(), &cancel)
            .await
            .unwrap();
        assert_eq!(staging.usage().await.unwrap().unwrap().0, Usage::default());
        assert!(matches!(
            root.store.head(&path).await,
            Err(StorageError::NotFound { .. })
        ));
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
