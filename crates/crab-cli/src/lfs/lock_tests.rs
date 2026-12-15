use super::*;
use object_store::memory::InMemory;
use std::sync::Arc;

fn memory_store() -> Store {
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    Store::new(inner)
}

fn lock_manager(store: &Store) -> LockManager {
    LockManager::native(store.clone(), "repo")
}

#[tokio::test]
async fn lock_different_owner_conflicts() {
    let store = memory_store();
    let mgr = lock_manager(&store);

    mgr.lock("models/large.bin", "alice").await.unwrap();
    let err = mgr
        .lock("models/large.bin", "bob")
        .await
        .expect_err("should conflict");
    assert!(
        matches!(err, CrabError::LfsLockConflict { ref owner, .. } if owner == "alice"),
        "expected LfsLockConflict from alice, got {err:?}"
    );
}

#[tokio::test]
async fn force_unlock_nonexistent_is_ok() {
    let store = memory_store();
    let mgr = lock_manager(&store);

    mgr.force_unlock("no/such/file").await.unwrap();
}

#[tokio::test]
async fn stale_unlock_id_cannot_release_replacement_lock() {
    let store = memory_store();
    let mgr = lock_manager(&store);

    let first = mgr.lock("file.bin", "alice").await.unwrap();
    mgr.unlock_with_id("file.bin", "alice", Some(&first.id))
        .await
        .unwrap();
    let replacement = mgr.lock("file.bin", "bob").await.unwrap();

    let error = mgr
        .unlock_with_id("file.bin", "alice", Some(&first.id))
        .await
        .expect_err("stale owner and ID must not release replacement");
    assert!(matches!(error, CrabError::LfsLockConflict { .. }));
    assert_eq!(mgr.list().await.unwrap(), vec![replacement]);
}

#[tokio::test]
async fn direct_storage_mutations_respect_hosted_publication() {
    let store = memory_store();
    let manager = LockManager::lfs(store.clone(), "repo");
    let shared = LfsLockManager::lfs(store.clone().into_storage(), "repo");
    let saved = manager.lock("asset.bin", "alice").await.unwrap();
    let lease = crab_coordination::PushLock::acquire_internal(
        store.into_storage().inner(),
        "repo",
        crab_coordination::LFS_LOCKS_RESOURCE,
        Duration::from_secs(30),
    )
    .await
    .unwrap();
    assert!(manager.lock("other.bin", "bob").await.is_err());
    assert!(manager.unlock("asset.bin", "alice").await.is_err());
    assert!(manager.force_unlock("asset.bin").await.is_err());
    assert!(
        manager
            .force_unlock_with_id("asset.bin", &saved.id)
            .await
            .is_err()
    );
    assert_eq!(shared.list().await.unwrap(), vec![saved]);
    lease.release().await.unwrap();
    manager.unlock("asset.bin", "alice").await.unwrap();
    assert!(shared.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn force_by_id_cannot_release_a_replacement() {
    let manager = LockManager::lfs(memory_store(), "repo");
    let first = manager.lock("asset.bin", "alice").await.unwrap();
    manager.force_unlock("asset.bin").await.unwrap();
    let current = manager.lock("asset.bin", "bob").await.unwrap();
    assert!(matches!(
        manager.force_unlock_with_id("asset.bin", &first.id).await,
        Err(CrabError::Configuration { .. })
    ));
    assert_eq!(manager.list().await.unwrap(), vec![current]);
}
