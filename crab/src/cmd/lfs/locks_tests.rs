use super::*;
use object_store::memory::InMemory;
use std::sync::Arc;

fn memory_lock_manager() -> LockManager {
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = crate::storage::Store::new(inner);
    LockManager::lfs(store, "repo")
}

fn lock_record(path: &str, id: &str) -> LockRecord {
    lock_record_owned(path, id, "user@example.invalid")
}

fn lock_record_owned(path: &str, id: &str, owner: &str) -> LockRecord {
    LockRecord {
        path: path.to_owned(),
        owner: owner.to_owned(),
        locked_at: 1,
        id: id.to_owned(),
        expires_at: None,
        released_at: None,
    }
}

fn list_options() -> LfsLocksOptions {
    LfsLocksOptions {
        remote: None,
        id: None,
        path: None,
        local: false,
        cached: false,
        mode: OutputMode::Text,
        verify: false,
        limit: None,
    }
}

#[test]
fn filter_locks_filters_by_id() {
    let mut options = list_options();
    options.id = Some("b".to_owned());
    let locks = vec![lock_record("a.bin", "a"), lock_record("b.bin", "b")];

    let filtered = filter_locks(locks, &options);
    assert_eq!(filtered, vec![lock_record("b.bin", "b")]);
}

#[test]
fn filter_locks_filters_by_path_and_limit() {
    let mut options = list_options();
    options.path = Some("a.bin".to_owned());
    options.limit = Some(1);
    let locks = vec![
        lock_record("a.bin", "a"),
        lock_record("a.bin", "b"),
        lock_record("b.bin", "c"),
    ];

    let filtered = filter_locks(locks, &options);
    assert_eq!(filtered, vec![lock_record("a.bin", "a")]);
}

#[test]
fn locks_options_reject_invalid_cache_mode_combinations() {
    let mut options = list_options();
    options.cached = true;
    options.limit = Some(1);
    assert!(validate_locks_options(&options).is_err());

    let mut options = list_options();
    options.cached = true;
    options.id = Some("abc".to_owned());
    assert!(validate_locks_options(&options).is_err());

    let mut options = list_options();
    options.cached = true;
    options.local = true;
    assert!(validate_locks_options(&options).is_err());

    let mut options = list_options();
    options.verify = true;
    options.local = true;
    assert!(validate_locks_options(&options).is_err());
}

#[test]
fn locks_options_accept_verify_with_filters_and_limit() {
    let mut options = list_options();
    options.verify = true;
    options.id = Some("abc".to_owned());
    assert!(validate_locks_options(&options).is_ok());

    let mut options = list_options();
    options.verify = true;
    options.path = Some("a.bin".to_owned());
    options.limit = Some(1);
    assert!(validate_locks_options(&options).is_ok());
}

#[test]
fn locks_options_accept_local_and_cached_modes() {
    let mut options = list_options();
    options.local = true;
    assert!(validate_locks_options(&options).is_ok());

    let mut options = list_options();
    options.cached = true;
    assert!(validate_locks_options(&options).is_ok());
}

#[test]
fn lock_cache_adds_filters_and_removes_local_records() {
    let dir = tempfile::tempdir().unwrap();
    let cache = LockCache::open(dir.path(), Some("origin")).unwrap();

    cache.add_local(&lock_record("a.bin", "a")).unwrap();
    cache.add_local(&lock_record("b.bin", "b")).unwrap();
    cache.add_local(&lock_record("a.bin", "a2")).unwrap();

    let locks = cache.read_local().unwrap();
    assert_eq!(
        locks,
        vec![lock_record("b.bin", "b"), lock_record("a.bin", "a2")]
    );

    cache.remove_local_by_id("b").unwrap();
    assert_eq!(
        cache.read_local().unwrap(),
        vec![lock_record("a.bin", "a2")]
    );

    cache.remove_local_by_path("a.bin").unwrap();
    assert!(cache.read_local().unwrap().is_empty());
}

#[test]
fn lock_cache_remote_cache_errors_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let cache = LockCache::open(dir.path(), None).unwrap();

    let err = cache.read_remote().unwrap_err();

    assert!(matches!(err, CrabError::NotFound { .. }));
}

#[test]
fn lock_cache_round_trips_remote_records_by_scope() {
    let dir = tempfile::tempdir().unwrap();
    let origin = LockCache::open(dir.path(), Some("origin")).unwrap();
    let upstream = LockCache::open(dir.path(), Some("upstream")).unwrap();

    origin
        .write_remote(&[lock_record("a.bin", "a"), lock_record("b.bin", "b")])
        .unwrap();

    assert_eq!(
        origin.read_remote().unwrap(),
        vec![lock_record("a.bin", "a"), lock_record("b.bin", "b")]
    );
    assert!(matches!(
        upstream.read_remote().unwrap_err(),
        CrabError::NotFound { .. }
    ));
}

#[test]
fn filter_locks_ignores_zero_limit() {
    let mut options = list_options();
    options.limit = Some(0);
    let locks = vec![lock_record("a.bin", "a"), lock_record("b.bin", "b")];

    let filtered = filter_locks(locks.clone(), &options);

    assert_eq!(filtered, locks);
}

#[test]
fn verified_lock_records_mark_owned_and_broken_locks() {
    let remote = vec![
        lock_record_owned("owned.bin", "owned", "user@example.invalid"),
        lock_record_owned("other.bin", "other", "other@example.invalid"),
    ];
    let local = vec![
        lock_record_owned("owned.bin", "owned", "user@example.invalid"),
        lock_record_owned("gone.bin", "gone", "user@example.invalid"),
    ];

    let records = verified_lock_records(&remote, &local, "user@example.invalid");

    assert_eq!(records.len(), 3);
    assert!(records.iter().any(|record| {
        record.path == "owned.bin" && record.ours && record.local && !record.broken
    }));
    assert!(records.iter().any(|record| {
        record.path == "other.bin" && !record.ours && !record.local && !record.broken
    }));
    assert!(records.iter().any(|record| {
        record.path == "gone.bin" && record.ours && record.local && record.broken
    }));
}

#[test]
fn filter_verified_locks_applies_id_path_and_limit() {
    let remote = vec![
        lock_record_owned("a.bin", "a1", "user@example.invalid"),
        lock_record_owned("a.bin", "a2", "other@example.invalid"),
        lock_record_owned("b.bin", "b1", "other@example.invalid"),
    ];
    let records = verified_lock_records(&remote, &[], "user@example.invalid");

    let mut by_id = list_options();
    by_id.id = Some("a2".to_owned());
    assert_eq!(filter_verified_locks(records.clone(), &by_id).len(), 1);
    assert_eq!(filter_verified_locks(records.clone(), &by_id)[0].id, "a2");

    let mut by_path = list_options();
    by_path.path = Some("a.bin".to_owned());
    by_path.limit = Some(1);
    let filtered = filter_verified_locks(records, &by_path);

    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].path, "a.bin");
}

#[test]
fn lock_cache_replace_local_owned_drops_stale_and_other_owner_locks() {
    let dir = tempfile::tempdir().unwrap();
    let cache = LockCache::open(dir.path(), Some("origin")).unwrap();
    cache
        .add_local(&lock_record_owned(
            "stale.bin",
            "stale",
            "user@example.invalid",
        ))
        .unwrap();

    let remote = vec![
        lock_record_owned("owned.bin", "owned", "user@example.invalid"),
        lock_record_owned("other.bin", "other", "other@example.invalid"),
    ];
    cache
        .replace_local_owned(&remote, "user@example.invalid")
        .unwrap();

    assert_eq!(
        cache.read_local().unwrap(),
        vec![lock_record_owned(
            "owned.bin",
            "owned",
            "user@example.invalid"
        )]
    );
}

#[test]
fn unlock_options_accept_id_without_path() {
    let options = LfsUnlockOptions {
        id: Some("abc".to_owned()),
        ..LfsUnlockOptions::default()
    };

    assert!(validate_unlock_options(&options).is_ok());
}

#[test]
fn unlock_options_reject_missing_or_ambiguous_target() {
    assert!(validate_unlock_options(&LfsUnlockOptions::default()).is_err());

    let options = LfsUnlockOptions {
        path: Some("a.bin".to_owned()),
        id: Some("abc".to_owned()),
        ..LfsUnlockOptions::default()
    };
    assert!(validate_unlock_options(&options).is_err());
}

#[test]
fn validate_worktree_file_accepts_regular_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("asset.bin");
    std::fs::write(&path, b"content").unwrap();

    assert!(validate_worktree_file(path.to_str().unwrap(), "lfs lock").is_ok());
}

#[test]
fn validate_worktree_file_rejects_missing_or_directory_path() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.bin");
    assert!(validate_worktree_file(missing.to_str().unwrap(), "lfs lock").is_err());

    assert!(validate_worktree_file(dir.path().to_str().unwrap(), "lfs lock").is_err());
}

#[tokio::test]
async fn unlock_target_resolves_id_to_path() {
    let mgr = memory_lock_manager();
    let record = mgr.lock("a.bin", "user@example.invalid").await.unwrap();
    let options = LfsUnlockOptions {
        id: Some(record.id.clone()),
        ..LfsUnlockOptions::default()
    };

    let target = unlock_target(&mgr, &options).await.unwrap();

    assert_eq!(target, ("a.bin".to_owned(), Some(record.id)));
}

#[tokio::test]
async fn lock_by_id_rejects_missing_id() {
    let mgr = memory_lock_manager();

    let err = lock_by_id(&mgr, "missing").await.unwrap_err();

    assert!(matches!(err, CrabError::NotFound { .. }));
}
