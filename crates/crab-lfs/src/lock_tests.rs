use super::*;
use object_store::memory::InMemory;
use std::sync::Arc;

fn manager() -> LfsLockManager {
    LfsLockManager::lfs(Store::new(Arc::new(InMemory::new())), "repo")
}

#[tokio::test]
async fn malformed_lock_retains_json_source_for_point_and_page_reads() {
    use std::error::Error;

    let manager = manager();
    let path = Path::from(manager.lock_path("model.bin"));
    manager
        .store
        .put(&path, Bytes::from_static(b"{\n"))
        .await
        .unwrap();
    for result in [
        manager
            .find_by_path("model.bin")
            .await
            .map(|record| vec![record]),
        manager.list_page(None, None, None, 10).await,
        manager
            .check_conflicts(&["model.bin".into()], "alice")
            .await,
    ] {
        let error = result.unwrap_err();
        assert!(
            matches!(&error, LfsLockError::Corrupt { path: stored, .. } if stored == path.as_ref())
        );
        let source = error
            .source()
            .and_then(|source| source.downcast_ref::<serde_json::Error>())
            .unwrap();
        assert_eq!(source.classify(), serde_json::error::Category::Eof);
        assert_eq!(source.line(), 2);
    }
}

#[tokio::test]
async fn lock_cycle_and_conflict_are_cas_backed() {
    let manager = manager();
    let first = manager.lock("model.bin", "alice").await.unwrap();
    assert_eq!(manager.lock("model.bin", "alice").await.unwrap(), first);
    assert!(matches!(
        manager.lock("model.bin", "bob").await,
        Err(LfsLockError::Conflict { owner, .. }) if owner == "alice"
    ));
    manager
        .unlock_with_id("model.bin", "alice", Some(&first.id))
        .await
        .unwrap();
    assert!(manager.lock("model.bin", "bob").await.is_ok());
}

#[tokio::test]
async fn force_unlock_id_mismatch_preserves_replacement_lock() {
    let manager = manager();
    let first = manager.lock("model.bin", "alice").await.unwrap();
    manager
        .unlock_with_id("model.bin", "alice", Some(&first.id))
        .await
        .unwrap();
    let replacement = manager.lock("model.bin", "bob").await.unwrap();

    assert!(matches!(
        manager.force_unlock_with_id("model.bin", &first.id).await,
        Err(LfsLockError::IdMismatch { .. })
    ));
    assert_eq!(
        manager.find_by_path("model.bin").await.unwrap(),
        replacement
    );
}

#[tokio::test]
async fn list_filters_released_records() {
    let manager = manager();
    let record = manager.lock("model.bin", "alice").await.unwrap();
    manager
        .unlock_with_id("model.bin", "alice", Some(&record.id))
        .await
        .unwrap();
    assert!(manager.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn lost_lease_prevents_new_locks_and_release_of_existing_locks() {
    let records = manager();
    let lease = CancellationToken::new();
    let writer = records.under_lease(lease.clone());
    let current = writer.lock("model.bin", "alice").await.unwrap();
    lease.cancel();
    for result in [
        writer.lock("new.bin", "alice").await,
        writer
            .unlock_with_id("model.bin", "alice", Some(&current.id))
            .await,
        writer.force_unlock("model.bin").await,
    ] {
        assert!(matches!(
            result,
            Err(LfsLockError::Storage(StorageError::Cancelled))
        ));
    }
    assert_eq!(records.list().await.unwrap(), vec![current]);
}

#[tokio::test]
async fn native_and_lfs_locks_are_independent() {
    let store = Store::new(Arc::new(InMemory::new()));
    let native = LfsLockManager::native(store.clone(), "repo");
    let lfs = LfsLockManager::lfs(store, "repo");
    let digest = blake3::hash(b"model.bin").to_hex();
    assert_eq!(
        native.lock_path("model.bin"),
        format!("repo/locks/files/{digest}")
    );
    assert_eq!(
        lfs.lock_path("model.bin"),
        format!("repo/lfs/locks/{digest}")
    );
    native.lock("model.bin", "alice").await.unwrap();
    lfs.lock("model.bin", "bob").await.unwrap();
}

#[tokio::test]
async fn expired_locks_can_be_replaced_and_do_not_block_pushes() {
    let manager = manager();
    let paths = ["model.bin".to_owned()];
    let expired = manager
        .lock_with_expiry("model.bin", "alice", Some(Duration::ZERO))
        .await
        .unwrap();
    assert!(
        manager
            .check_conflicts(&paths, "")
            .await
            .unwrap()
            .is_empty()
    );
    let current = manager.lock("model.bin", "bob").await.unwrap();
    assert_ne!(current.id, expired.id);
    assert!(
        manager
            .check_conflicts(&paths, "bob")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        manager.check_conflicts(&paths, "").await.unwrap(),
        vec![current]
    );
}

#[tokio::test]
async fn path_only_unlock_rejects_wrong_owner_and_released_locks() {
    let manager = manager();
    manager.lock("model.bin", "alice").await.unwrap();
    assert!(matches!(
        manager.unlock_with_id("model.bin", "bob", None).await,
        Err(LfsLockError::Conflict { .. })
    ));
    manager
        .unlock_with_id("model.bin", "alice", None)
        .await
        .unwrap();
    assert!(matches!(
        manager.unlock_with_id("model.bin", "alice", None).await,
        Err(LfsLockError::NotFound { .. })
    ));
}

#[tokio::test]
async fn matching_unlock_retry_returns_the_existing_tombstone() {
    let manager = manager();
    let record = manager.lock("model.bin", "alice").await.unwrap();
    let first = manager
        .unlock_with_id("model.bin", "alice", Some(&record.id))
        .await
        .unwrap();
    let retried = manager
        .unlock_with_id("model.bin", "alice", Some(&record.id))
        .await
        .unwrap();

    assert_eq!(retried, first);
    assert!(retried.released_at.is_some());
    assert_eq!(
        manager
            .find_by_id_including_released(&record.id)
            .await
            .unwrap(),
        retried
    );
}
