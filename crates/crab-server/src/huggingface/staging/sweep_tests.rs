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
