use super::*;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tempfile::TempDir;

fn make_hash(seed: u64) -> MerkleHash {
    MerkleHash::from([
        seed,
        seed.wrapping_add(1),
        seed.wrapping_add(2),
        seed.wrapping_add(3),
    ])
}

fn scope(bucket: &str, global_prefix: &str) -> ShardHintScope {
    ShardHintScope::new(
        &BucketIdentity::new(StorageProviderKind::S3, bucket, bucket),
        global_prefix,
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cache_root(dir: &TempDir) -> PathBuf {
    dir.path().join("private-cache")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn load_missing_root_returns_empty_without_creating_it() {
    let dir = TempDir::new().unwrap();
    let root = cache_root(&dir);

    let cache = ShardHintCache::load_sync(&root, &scope("bucket", ".crab")).unwrap();

    assert!(cache.is_empty());
    assert!(!root.exists());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn update_then_load_roundtrips_entries() {
    let dir = TempDir::new().unwrap();
    let root = cache_root(&dir);
    let scope = scope("bucket", ".crab");
    let file_hash = make_hash(1);
    let shard_hash = make_hash(42);

    ShardHintCache::update(&root, &scope, vec![(file_hash, shard_hash)])
        .await
        .unwrap();

    let loaded = ShardHintCache::load_sync(&root, &scope).unwrap();
    assert_eq!(loaded.get(&file_hash), Some(shard_hash));
    assert_eq!(loaded.len(), 1);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn inspection_deadline_interrupts_sqlite_work() {
    let dir = TempDir::new().unwrap();
    let root_path = cache_root(&dir);
    ShardHintCache::update(
        &root_path,
        &scope("bucket", ".crab"),
        (0..2_048)
            .map(|seed| (make_hash(seed), make_hash(42)))
            .collect(),
    )
    .await
    .unwrap();
    let root = PinnedRoot::open(&root_path).unwrap();

    let error = inspect_database_at_with_limits(
        &root,
        &root_path,
        &tokio_util::sync::CancellationToken::new(),
        Duration::ZERO,
        DATABASE_INSPECTION_PROGRESS_OPS,
    )
    .unwrap_err();

    assert!(matches!(
        error,
        CacheError::InspectionTimeout { timeout_ms: 0, source, .. }
            if source.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted)
    ));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn inspection_interrupt_preserves_cancellation_attribution() {
    let dir = TempDir::new().unwrap();
    let root_path = cache_root(&dir);
    ShardHintCache::update(
        &root_path,
        &scope("bucket", ".crab"),
        (0..2_048)
            .map(|seed| (make_hash(seed), make_hash(42)))
            .collect(),
    )
    .await
    .unwrap();
    let root = PinnedRoot::open(&root_path).unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();

    let error = inspect_database_at_with_limits(
        &root,
        &root_path,
        &cancel,
        DATABASE_INSPECTION_TIMEOUT,
        DATABASE_INSPECTION_PROGRESS_OPS,
    )
    .unwrap_err();

    assert!(matches!(error, CacheError::Cancelled));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn interrupted_inspection_preserves_files_and_releases_reader_locks() {
    let dir = TempDir::new().unwrap();
    let root_path = cache_root(&dir);
    ShardHintCache::update(
        &root_path,
        &scope("bucket", ".crab"),
        (0..2_048)
            .map(|seed| (make_hash(seed), make_hash(42)))
            .collect(),
    )
    .await
    .unwrap();
    let root = PinnedRoot::open(&root_path).unwrap();
    let database = root
        .open_database(
            Path::new(SHARD_HINTS_DATABASE),
            DatabaseMode::Create,
            DATABASE_BUSY_TIMEOUT,
        )
        .unwrap();
    // In rollback mode a leaked read transaction prevents a native exclusive
    // writer. WAL writers alone would not prove that the reader was released.
    database
        .execute_batch("PRAGMA journal_mode = DELETE;")
        .unwrap();
    drop(database);
    let snapshot = || {
        std::fs::read_dir(root_path.join("hints"))
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name(), std::fs::read(entry.path()).unwrap())
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = snapshot();

    for cancelled in [false, true] {
        let cancel = tokio_util::sync::CancellationToken::new();
        if cancelled {
            cancel.cancel();
        }
        let error = inspect_database_at_with_limits(
            &root,
            &root_path,
            &cancel,
            Duration::ZERO,
            DATABASE_INSPECTION_PROGRESS_OPS,
        )
        .unwrap_err();
        assert!(matches!(error, CacheError::Cancelled) == cancelled);
        assert_eq!(snapshot(), before, "cancelled={cancelled}");

        let native = rusqlite::Connection::open_with_flags(
            database_path(&root_path),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .unwrap();
        native.busy_timeout(Duration::ZERO).unwrap();
        native.execute_batch("BEGIN EXCLUSIVE; ROLLBACK;").unwrap();
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_writers_retain_unrelated_updates() {
    let dir = TempDir::new().unwrap();
    let root = cache_root(&dir);
    let scope = scope("bucket", ".crab");
    let first = tokio::spawn({
        let root = root.clone();
        async move { ShardHintCache::update(&root, &scope, vec![(make_hash(1), make_hash(11))]).await }
    });
    let second = tokio::spawn({
        let root = root.clone();
        async move { ShardHintCache::update(&root, &scope, vec![(make_hash(2), make_hash(22))]).await }
    });

    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();

    let loaded = ShardHintCache::load_sync(&root, &scope).unwrap();
    assert_eq!(loaded.get(&make_hash(1)), Some(make_hash(11)));
    assert_eq!(loaded.get(&make_hash(2)), Some(make_hash(22)));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn writer_schema_inspection_waits_for_the_other_writer() {
    let dir = TempDir::new().unwrap();
    let root_path = cache_root(&dir);
    let root = PinnedRoot::create(&root_path).unwrap();
    let path = database_path(&root_path);
    let open = || {
        root.open_database(
            Path::new(SHARD_HINTS_DATABASE),
            DatabaseMode::Create,
            Duration::ZERO,
        )
        .unwrap()
    };
    let mut first = open();
    configure_writer(&mut first, &path).unwrap();
    let mut second = open();
    let transaction = first
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    transaction
        .execute_batch("PRAGMA user_version = 2;")
        .unwrap();

    // A read outside the writer transaction sees the previously committed
    // schema and incorrectly accepts it while initialization is in flight.
    let error = configure_writer(&mut second, &path).unwrap_err();
    assert!(retryable_index_error(&error), "{error}");

    transaction.rollback().unwrap();
    configure_writer(&mut second, &path).unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn writer_rejects_unknown_schemas_without_reconfiguring_them() {
    for sql in [
        "PRAGMA user_version = 2;",
        "CREATE TABLE shard_hints(value TEXT);",
    ] {
        let dir = TempDir::new().unwrap();
        let root_path = cache_root(&dir);
        let root = PinnedRoot::create(&root_path).unwrap();
        let path = database_path(&root_path);
        let mut database = root
            .open_database(
                Path::new(SHARD_HINTS_DATABASE),
                DatabaseMode::Create,
                Duration::ZERO,
            )
            .unwrap();
        database.execute_batch(sql).unwrap();
        let snapshot = |database: &Database| {
            (
                schema_version(database, &path).unwrap(),
                table_sql(database, &path).unwrap(),
                database
                    .pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0))
                    .unwrap(),
            )
        };
        let before = snapshot(&database);

        assert!(matches!(
            configure_writer(&mut database, &path),
            Err(CacheError::CorruptObject { .. })
        ));
        assert_eq!(snapshot(&database), before);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn concurrent_process_writers_retain_unrelated_updates() {
    const ROOT_ENV: &str = "CRAB_TEST_SHARD_HINT_ROOT";
    const SEED_ENV: &str = "CRAB_TEST_SHARD_HINT_SEED";
    if let (Some(root), Some(seed)) = (std::env::var_os(ROOT_ENV), std::env::var_os(SEED_ENV)) {
        let seed = seed.to_string_lossy().parse::<u64>().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime
            .block_on(ShardHintCache::update(
                Path::new(&root),
                &scope("bucket", ".crab"),
                vec![(make_hash(seed), make_hash(seed + 10))],
            ))
            .unwrap();
        return;
    }

    let dir = TempDir::new().unwrap();
    let root = cache_root(&dir);
    let executable = std::env::current_exe().unwrap();
    let test_name = "shard_hints::tests::concurrent_process_writers_retain_unrelated_updates";
    let mut first = std::process::Command::new(&executable)
        .args(["--exact", test_name])
        .env(ROOT_ENV, &root)
        .env(SEED_ENV, "1")
        .spawn()
        .unwrap();
    let mut second = std::process::Command::new(executable)
        .args(["--exact", test_name])
        .env(ROOT_ENV, &root)
        .env(SEED_ENV, "2")
        .spawn()
        .unwrap();

    assert!(first.wait().unwrap().success());
    assert!(second.wait().unwrap().success());

    let loaded = ShardHintCache::load_sync(&root, &scope("bucket", ".crab")).unwrap();
    assert_eq!(loaded.get(&make_hash(1)), Some(make_hash(11)));
    assert_eq!(loaded.get(&make_hash(2)), Some(make_hash(12)));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn scopes_never_return_each_others_hints() {
    let dir = TempDir::new().unwrap();
    let root = cache_root(&dir);
    let bucket_a = scope("bucket-a", ".crab");
    let bucket_b = scope("bucket-b", ".crab");
    let managed_view = scope("bucket-a", "views/team-b/.crab");
    let file_hash = make_hash(1);

    ShardHintCache::update(&root, &bucket_a, vec![(file_hash, make_hash(11))])
        .await
        .unwrap();
    ShardHintCache::update(&root, &bucket_b, vec![(file_hash, make_hash(22))])
        .await
        .unwrap();
    ShardHintCache::update(&root, &managed_view, vec![(file_hash, make_hash(33))])
        .await
        .unwrap();

    assert_eq!(
        ShardHintCache::load_sync(&root, &bucket_a)
            .unwrap()
            .get(&file_hash),
        Some(make_hash(11))
    );
    assert_eq!(
        ShardHintCache::load_sync(&root, &bucket_b)
            .unwrap()
            .get(&file_hash),
        Some(make_hash(22))
    );
    assert_eq!(
        ShardHintCache::load_sync(&root, &managed_view)
            .unwrap()
            .get(&file_hash),
        Some(make_hash(33))
    );
}

#[test]
fn scope_normalizes_bucket_identity_and_isolates_global_prefixes() {
    let canonical = scope("bucket-a", ".crab");
    let normalized = ShardHintScope::new(
        &BucketIdentity::new(StorageProviderKind::S3, "BUCKET-A/", "bucket-a/"),
        ".crab",
    );
    let managed = scope("bucket-a", "views/team-b/.crab");

    assert_eq!(canonical, normalized);
    assert_ne!(canonical, managed);
}

#[test]
fn pointer_for_attaches_loaded_hint() {
    let file_hash = make_hash(1);
    let shard_hash = make_hash(2);
    let cache = ShardHintCache {
        hints: HashMap::from([(file_hash, shard_hash)]),
    };

    let pointer = cache.pointer_for(file_hash.into(), 123);

    assert_eq!(pointer.file_hash, <[u8; 32]>::from(file_hash));
    assert_eq!(pointer.size, 123);
    assert_eq!(pointer.shard_hint, Some(shard_hash.into()));
}
