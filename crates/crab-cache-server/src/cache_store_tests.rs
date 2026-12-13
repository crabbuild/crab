use super::*;

#[test]
fn multibyte_hashes_are_rejected_without_panicking() {
    let hash = format!("€{}", "0".repeat(61));
    assert!(parse_hash_hex(&hash).is_none());
}

fn test_store() -> CacheStore {
    test_store_with_budget(1_073_741_824)
}

fn test_store_with_budget(max_bytes: u64) -> CacheStore {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let db = CacheDb::open_or_create(&root.join(CACHE_DB_FILE)).unwrap();
    let conn = db.connect().unwrap();
    std::mem::forget(dir);
    CacheStore::open(root, max_bytes, conn).unwrap()
}

fn test_key(hash: &str) -> ServerObjectKey {
    ServerObjectKey {
        bucket: "test-bucket".to_string(),
        repo_path: "org/repo".to_string(),
        object_type: ObjectType::Xorb,
        hash: hash.to_string(),
    }
}

fn pack_key(name: &str) -> ServerObjectKey {
    ServerObjectKey {
        bucket: String::new(),
        repo_path: "org/repo".to_string(),
        object_type: ObjectType::Pack,
        hash: name.to_string(),
    }
}

fn assert_clean_startup_integrity(stats: &CacheStats) {
    assert_eq!(stats.startup_integrity, CacheIntegrityStats::default());
}

fn assert_clean_runtime_integrity(stats: &CacheStats) {
    assert_eq!(
        stats.runtime_integrity,
        CacheRuntimeIntegrityStats::default()
    );
}

#[test]
fn object_type_round_trip() {
    for ot in [
        ObjectType::Xorb,
        ObjectType::Shard,
        ObjectType::Pack,
        ObjectType::PackIndex,
        ObjectType::Metadata,
        ObjectType::RefTransaction,
    ] {
        assert_eq!(ObjectType::from_u8(ot.as_u8()), Some(ot));
    }
    assert_eq!(ObjectType::from_u8(255), None);
}

#[test]
fn object_type_dir_names() {
    assert_eq!(ObjectType::Xorb.dir_name(), "xorbs");
    assert_eq!(ObjectType::Shard.dir_name(), "shards");
    assert_eq!(ObjectType::Pack.dir_name(), "packs");
    assert_eq!(ObjectType::PackIndex.dir_name(), "packs");
    assert_eq!(ObjectType::Metadata.dir_name(), "metadata");
    assert_eq!(ObjectType::RefTransaction.dir_name(), "ref-transactions");
}

#[test]
fn object_path_uses_sharding_layout() {
    let store = test_store();
    let key = test_key("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789");
    let path = store.object_path(&key);
    let path_str = path.to_string_lossy();
    assert!(
        path_str
            .contains("xorbs/ab/abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789")
    );
}

#[test]
fn ref_transaction_object_path_uses_content_identity() {
    let store = test_store();
    let hash = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
    let key = ServerObjectKey {
        bucket: "test-bucket".to_owned(),
        repo_path: "org/repo".to_owned(),
        object_type: ObjectType::RefTransaction,
        hash: hash.to_owned(),
    };

    let path = store.object_path(&key);

    assert!(path.ends_with(Path::new("ref-transactions").join("ab").join(hash)));
}

#[test]
fn put_and_get_round_trip() {
    let store = test_store();
    let data = Bytes::from_static(b"hello world");
    let hash = blake3::hash(&data);
    let hash_hex = hash.to_hex().to_string();
    let key = test_key(&hash_hex);

    store.put(&key, data.clone(), hash.as_bytes()).unwrap();
    assert_eq!(store.current_bytes(), data.len() as u64);

    let got = store.get(&key).unwrap().expect("should be a hit");
    assert_eq!(got, data);
}

#[test]
fn put_unverified_temp_path_commits_file_and_metadata() {
    let store = test_store();
    let key = pack_key("pack-streamed");
    let body = b"streamed pack bytes";
    let temp_path = store.create_temp_object_path(&key).unwrap();
    let temp_file_path = temp_path.to_path_buf();
    std::fs::write(&temp_file_path, body).unwrap();

    store
        .put_unverified_temp_path(&key, temp_path, body.len() as u64)
        .unwrap();

    assert!(!temp_file_path.exists());
    assert_eq!(store.current_bytes(), body.len() as u64);
    let got = store.get(&key).unwrap().expect("should be a hit");
    assert_eq!(got.as_ref(), body);
}

#[test]
fn get_file_opens_cached_pack_without_reading_body() {
    use std::io::Read;

    let store = test_store();
    let key = pack_key("pack-file");
    let body = Bytes::from_static(b"file-backed pack bytes");
    store.put_unverified(&key, body.clone()).unwrap();

    let cached = store.get_file(&key).unwrap().expect("should be a hit");
    assert_eq!(cached.size, body.len() as u64);
    let mut file_body = Vec::new();
    let mut file = cached.file;
    file.read_to_end(&mut file_body).unwrap();
    assert_eq!(file_body, body);
}

#[test]
fn oversized_temp_path_commit_keeps_existing_object() {
    let store = test_store_with_budget(10);
    let key = pack_key("pack-streamed");
    store
        .put_unverified(&key, Bytes::from_static(b"old"))
        .unwrap();

    let temp_path = store.create_temp_object_path(&key).unwrap();
    let temp_file_path = temp_path.to_path_buf();
    std::fs::write(&temp_file_path, b"this payload is too large").unwrap();

    let err = store
        .put_unverified_temp_path(&key, temp_path, 25)
        .unwrap_err();

    assert!(matches!(err, CacheServiceError::DiskFull { .. }));
    assert!(!temp_file_path.exists());
    assert_eq!(store.current_bytes(), 3);
    let got = store.get(&key).unwrap().expect("existing object remains");
    assert_eq!(got.as_ref(), b"old");
}

#[test]
fn recoverable_temp_path_commit_returns_temp_path_when_over_budget() {
    let store = test_store_with_budget(10);
    let key = pack_key("pack-streamed");
    store
        .put_unverified(&key, Bytes::from_static(b"old"))
        .unwrap();

    let temp_path = store.create_temp_object_path(&key).unwrap();
    let temp_file_path = temp_path.to_path_buf();
    std::fs::write(&temp_file_path, b"this payload is too large").unwrap();

    let err = store
        .put_unverified_temp_path_recoverable(&key, temp_path, 25)
        .unwrap_err();
    let (error, recovery) = err.into_parts();
    let TempPathCommitRecovery::TempPath(returned_temp_path) = recovery else {
        panic!("temp path should be recoverable");
    };

    assert!(matches!(error, CacheServiceError::DiskFull { .. }));
    assert_eq!(
        std::fs::read(returned_temp_path.as_ref() as &Path).unwrap(),
        b"this payload is too large"
    );
    drop(returned_temp_path);
    assert!(!temp_file_path.exists());
    assert_eq!(store.current_bytes(), 3);
    let got = store.get(&key).unwrap().expect("existing object remains");
    assert_eq!(got.as_ref(), b"old");
}

#[test]
fn budget_prediction_uses_net_growth_for_existing_key() {
    let store = test_store_with_budget(10);
    let key = pack_key("pack-streamed");
    store
        .put_unverified(&key, Bytes::from_static(b"12345678"))
        .unwrap();

    assert!(
        !store.would_exceed_budget_after_put(&key, 8).unwrap(),
        "same-size replacement should not force eviction"
    );
    assert!(
        store.would_exceed_budget_after_put(&key, 11).unwrap(),
        "replacement growth still counts against budget"
    );

    let other_key = pack_key("pack-other");
    assert!(
        store.would_exceed_budget_after_put(&other_key, 3).unwrap(),
        "new object growth must still be budgeted"
    );
}

#[test]
fn get_miss_returns_none() {
    let store = test_store();
    let key = test_key("0000000000000000000000000000000000000000000000000000000000000000");
    assert!(store.get(&key).unwrap().is_none());
}

#[test]
fn put_rejects_hash_mismatch() {
    let store = test_store();
    let data = Bytes::from_static(b"hello");
    let wrong_hash = [0u8; 32];
    let key = test_key("0000000000000000000000000000000000000000000000000000000000000000");

    let err = store.put(&key, data, &wrong_hash).unwrap_err();
    assert!(matches!(err, CacheServiceError::HashMismatch { .. }));
}

#[test]
fn verify_cached_object_identity_evicts_corrupt_shard() {
    let store = test_store();
    let data = Bytes::from_static(b"valid shard bytes");
    let hash = compute_data_hash(&data);
    let key = ServerObjectKey {
        bucket: "b".into(),
        repo_path: "r".into(),
        object_type: ObjectType::Shard,
        hash: hash.hex(),
    };

    store.put_unverified(&key, data).unwrap();
    assert!(store.verify_cached_object_identity(&key).unwrap());

    std::fs::write(store.object_path(&key), b"corrupt shard bytes").unwrap();

    assert!(!store.verify_cached_object_identity(&key).unwrap());
    assert!(!store.object_path(&key).exists());
    assert_eq!(store.current_bytes(), 0);
    let stats = store.stats().unwrap();
    assert_eq!(stats.shard_count, 0);
    assert_eq!(stats.runtime_integrity.missing_files_repaired, 0);
    assert_eq!(stats.runtime_integrity.invalid_objects_evicted, 1);
    assert_eq!(stats.runtime_integrity.metadata_entries_recreated, 0);
}

#[test]
fn verify_cached_object_identity_evicts_corrupt_ref_transaction() {
    let store = test_store();
    let data = Bytes::from_static(br#"{"version":1,"edits":[]}"#);
    let hash = blake3::hash(&data);
    let key = ServerObjectKey {
        bucket: "b".into(),
        repo_path: "r".into(),
        object_type: ObjectType::RefTransaction,
        hash: hash.to_hex().to_string(),
    };

    store.put_unverified(&key, data).unwrap();
    assert!(store.verify_cached_object_identity(&key).unwrap());

    std::fs::write(store.object_path(&key), b"corrupt transaction").unwrap();

    assert!(!store.verify_cached_object_identity(&key).unwrap());
    assert!(!store.object_path(&key).exists());
    assert_eq!(store.current_bytes(), 0);
    let stats = store.stats().unwrap();
    assert_eq!(stats.metadata_count, 0);
    assert_eq!(stats.runtime_integrity.invalid_objects_evicted, 1);
}

#[test]
fn get_range_returns_correct_slice() {
    let store = test_store();
    let data = Bytes::from_static(b"0123456789abcdef");
    let hash = blake3::hash(&data);
    let hash_hex = hash.to_hex().to_string();
    let key = test_key(&hash_hex);

    store.put(&key, data.clone(), hash.as_bytes()).unwrap();

    let slice = store.get_range(&key, 4..10).unwrap().expect("should hit");
    let CacheRangeRead::Hit(slice) = slice else {
        panic!("range should be satisfiable");
    };
    assert_eq!(slice.data.as_ref(), b"456789");
    assert_eq!(slice.range, 4..10);
    assert_eq!(slice.total_size, data.len() as u64);
}

#[test]
fn get_range_miss_returns_none() {
    let store = test_store();
    let key = test_key("0000000000000000000000000000000000000000000000000000000000000000");
    assert!(store.get_range(&key, 0..10).unwrap().is_none());
}

#[test]
fn get_range_clips_end_past_object_size() {
    let store = test_store();
    let data = Bytes::from_static(b"0123456789abcdef");
    let hash = blake3::hash(&data);
    let key = test_key(hash.to_hex().as_ref());

    store.put(&key, data.clone(), hash.as_bytes()).unwrap();

    let range = store
        .get_range(&key, 10..20)
        .unwrap()
        .expect("object should be cached");
    let CacheRangeRead::Hit(slice) = range else {
        panic!("range should be satisfiable");
    };
    assert_eq!(slice.data.as_ref(), b"abcdef");
    assert_eq!(slice.range, 10..data.len() as u64);
    assert_eq!(slice.total_size, data.len() as u64);
}

#[test]
fn get_range_reports_unsatisfiable_when_start_is_past_object_size() {
    let store = test_store();
    let data = Bytes::from_static(b"0123456789abcdef");
    let hash = blake3::hash(&data);
    let key = test_key(hash.to_hex().as_ref());

    store.put(&key, data.clone(), hash.as_bytes()).unwrap();

    let range = store
        .get_range(&key, data.len() as u64..data.len() as u64 + 4)
        .unwrap()
        .expect("object should be cached");
    assert!(matches!(
        range,
        CacheRangeRead::Unsatisfiable { total_size } if total_size == data.len() as u64
    ));
}

#[test]
fn current_bytes_tracks_puts() {
    let store = test_store();
    assert_eq!(store.current_bytes(), 0);

    let data1 = Bytes::from_static(b"aaaa");
    let hash1 = blake3::hash(&data1);
    let key1 = test_key(hash1.to_hex().as_ref());
    store.put(&key1, data1.clone(), hash1.as_bytes()).unwrap();
    assert_eq!(store.current_bytes(), 4);

    let data2 = Bytes::from_static(b"bbbbbb");
    let hash2 = blake3::hash(&data2);
    let key2 = ServerObjectKey {
        bucket: "b".to_string(),
        repo_path: "r".to_string(),
        object_type: ObjectType::Shard,
        hash: hash2.to_hex().to_string(),
    };
    store.put(&key2, data2.clone(), hash2.as_bytes()).unwrap();
    assert_eq!(store.current_bytes(), 10);
}

#[test]
fn duplicate_put_does_not_double_count_bytes() {
    let store = test_store();
    let data = Bytes::from_static(b"same object twice");
    let hash = blake3::hash(&data);
    let key = test_key(hash.to_hex().as_ref());

    store.put(&key, data.clone(), hash.as_bytes()).unwrap();
    store.put(&key, data.clone(), hash.as_bytes()).unwrap();

    assert_eq!(store.current_bytes(), data.len() as u64);
    assert_eq!(store.stats().unwrap().total_bytes, data.len() as u64);
}

#[test]
fn stable_key_replacements_apply_byte_deltas() {
    let store = test_store_with_budget(20);
    let key = pack_key("pack-abc");

    let small = Bytes::from_static(b"small");
    let small_hash = blake3::hash(&small);
    store
        .put(&key, small.clone(), small_hash.as_bytes())
        .unwrap();
    assert_eq!(store.current_bytes(), small.len() as u64);

    let larger = Bytes::from_static(b"larger pack");
    let larger_hash = blake3::hash(&larger);
    store
        .put(&key, larger.clone(), larger_hash.as_bytes())
        .unwrap();
    assert_eq!(store.current_bytes(), larger.len() as u64);

    let huge = Bytes::from(vec![0u8; 30]);
    let huge_hash = blake3::hash(&huge);
    let err = store.put(&key, huge, huge_hash.as_bytes()).unwrap_err();
    assert!(matches!(err, CacheServiceError::DiskFull { .. }));
    assert_eq!(store.current_bytes(), larger.len() as u64);

    store
        .put(&key, small.clone(), small_hash.as_bytes())
        .unwrap();
    assert_eq!(store.current_bytes(), small.len() as u64);
}

#[test]
fn concurrent_puts_respect_budget() {
    let store = std::sync::Arc::new(test_store_with_budget(100));
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));

    let handles = [0xA0, 0xB0].map(|byte| {
        let store = std::sync::Arc::clone(&store);
        let barrier = std::sync::Arc::clone(&barrier);
        std::thread::spawn(move || {
            let data = Bytes::from(vec![byte; 60]);
            let hash = blake3::hash(&data);
            let key = test_key(hash.to_hex().as_ref());
            barrier.wait();
            store.put(&key, data, hash.as_bytes())
        })
    });

    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    let successes = results.iter().filter(|result| result.is_ok()).count();
    let disk_full = results
        .iter()
        .filter(|result| matches!(result, Err(CacheServiceError::DiskFull { .. })))
        .count();

    assert_eq!(successes, 1);
    assert_eq!(disk_full, 1);
    assert!(store.current_bytes() <= store.max_bytes());
}

#[test]
fn pack_put_get_remove_uses_canonical_storage_id() {
    let store = test_store();
    let key = pack_key("pack-abc");
    let data = Bytes::from_static(b"pack bytes");
    let hash = blake3::hash(&data);
    let storage_id = storage_id_bytes(&key).unwrap();
    let storage_hex = hex::encode(&storage_id);

    store.put(&key, data.clone(), hash.as_bytes()).unwrap();

    let path = store.object_path(&key);
    assert!(path.ends_with(&storage_hex));
    assert!(!path.to_string_lossy().contains("pack-abc"));
    assert!(path.exists());
    assert_eq!(store.get(&key).unwrap().unwrap(), data);

    let meta_key = make_meta_key(ObjectType::Pack, &storage_id);
    let removed = store.remove_object(&meta_key).unwrap();
    assert_eq!(removed.evicted_count, 1);
    assert_eq!(removed.evicted_bytes, data.len() as u64);
    assert!(!path.exists());
    assert!(store.get(&key).unwrap().is_none());
    assert_eq!(store.current_bytes(), 0);
}

#[test]
fn eviction_preserves_accounting_when_file_removal_fails() {
    let evictions: [fn(&CacheStore, &ServerObjectKey) -> Result<EvictStats>; 4] = [
        CacheStore::evict_key,
        |store, _| store.evict_to_budget(0.4, 0.2),
        |store, _| store.emergency_evict(),
        |store, _| store.evict_by_filter(&EvictFilter { object_type: None }),
    ];
    for evict in evictions {
        let directory = tempfile::tempdir().unwrap();
        let db = CacheDb::open_or_create(&directory.path().join(CACHE_DB_FILE)).unwrap();
        let store =
            CacheStore::open(directory.path().to_path_buf(), 32, db.connect().unwrap()).unwrap();
        let data = Bytes::from_static(b"stored cache bytes");
        let hash = blake3::hash(&data);
        let key = test_key(hash.to_hex().as_ref());
        store.put(&key, data.clone(), hash.as_bytes()).unwrap();
        let path = store.object_path(&key);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let marker = path.join("retained");
        std::fs::write(&marker, "do not delete").unwrap();

        let error = evict(&store, &key).unwrap_err();
        assert_eq!(store.current_bytes(), data.len() as u64);
        let meta_key = make_meta_key(key.object_type, hash.as_bytes());
        assert!(store.read_meta(&meta_key).unwrap().is_some());
        assert_eq!(store.eviction_stats().total, 0);
        assert!(marker.exists());
        let mut cause: &(dyn std::error::Error + 'static) = &error;
        while let Some(source) = cause.source() {
            cause = source;
        }
        assert!(cause.downcast_ref::<std::io::Error>().is_some());
    }
}

#[test]
fn exact_eviction_counts_empty_objects_once() {
    let directory = tempfile::tempdir().unwrap();
    let db = CacheDb::open_or_create(&directory.path().join(CACHE_DB_FILE)).unwrap();
    let store =
        CacheStore::open(directory.path().to_path_buf(), 32, db.connect().unwrap()).unwrap();
    let key = pack_key("empty");
    let data = Bytes::new();
    store
        .put(&key, data.clone(), blake3::hash(&data).as_bytes())
        .unwrap();

    let first = store.evict_key(&key).unwrap();
    assert_eq!(first.evicted_count, 1);
    assert_eq!(first.evicted_bytes, 0);
    assert_eq!(store.eviction_stats().total, 1);
    let repeated = store.evict_key(&key).unwrap();
    assert_eq!(repeated.evicted_count, 0);
    assert_eq!(repeated.evicted_bytes, 0);
    assert_eq!(store.eviction_stats().total, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn background_eviction_yields_and_shutdown_drains_it() {
    use std::sync::Arc;
    use std::time::Duration;

    let directory = tempfile::tempdir().unwrap();
    let db = CacheDb::open_or_create(&directory.path().join(CACHE_DB_FILE)).unwrap();
    let store = Arc::new(
        CacheStore::open(directory.path().to_path_buf(), 32, db.connect().unwrap()).unwrap(),
    );
    let data = Bytes::from_static(b"stored cache bytes");
    let hash = blake3::hash(&data);
    store
        .put(&test_key(hash.to_hex().as_ref()), data, hash.as_bytes())
        .unwrap();

    let (locked, ready) = tokio::sync::oneshot::channel();
    let (heartbeat, heartbeat_rx) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let locked_store = Arc::clone(&store);
    let blocker = std::thread::spawn(move || {
        let _guard = locked_store.mutation_guard().unwrap();
        locked.send(()).unwrap();
        // Bound failures even if eviction blocks the only async worker.
        let responsive = heartbeat_rx.recv_timeout(Duration::from_secs(3)).is_ok();
        if responsive {
            let _ = release_rx.recv_timeout(Duration::from_secs(3));
        }
        responsive
    });
    ready.await.unwrap();

    let evictor =
        crate::evictor::start_evictor_task(Arc::clone(&store), 0.4, 0.2, Duration::from_secs(60));
    evictor.nudge();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = heartbeat.send(());

    let mut shutdown = Box::pin(evictor.shutdown());
    let waited = tokio::time::timeout(Duration::from_millis(50), &mut shutdown)
        .await
        .is_err();
    let _ = release.send(());
    let responsive = blocker.join().unwrap();
    if waited {
        shutdown.await;
    }
    assert!(
        responsive,
        "cache lock contention blocked the async executor"
    );
    assert!(waited, "shutdown detached the admitted eviction");
    assert_eq!(store.current_bytes(), 0);
}

#[tokio::test]
async fn shutdown_waits_for_unclaimed_result_cleanup() {
    struct Cleanup {
        entered: Option<tokio::sync::oneshot::Sender<()>>,
        release: std::sync::mpsc::Receiver<()>,
        _file: TempPath,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = self.entered.take().unwrap().send(());
            let _ = self.release.recv_timeout(std::time::Duration::from_secs(3));
        }
    }
    let store = Arc::new(test_store());
    let temp_path = store
        .create_temp_object_path(&pack_key("unclaimed"))
        .unwrap();
    let path = temp_path.to_path_buf();
    let (cleanup_entered, cleanup_started) = tokio::sync::oneshot::channel();
    let (release_cleanup, cleanup_release) = std::sync::mpsc::channel();
    let cleanup = Cleanup {
        entered: Some(cleanup_entered),
        release: cleanup_release,
        _file: temp_path,
    };
    let (entered, started) = tokio::sync::oneshot::channel();
    let (finish, finishing) = std::sync::mpsc::channel();
    let request_store = Arc::clone(&store);
    let request = tokio::spawn(async move {
        request_store
            .run_mutation(move |_| {
                entered.send(()).unwrap();
                finishing
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .unwrap();
                Ok(cleanup)
            })
            .await
    });
    started.await.unwrap();
    request.abort();
    let _ = request.await;
    finish.send(()).unwrap();
    cleanup_started.await.unwrap();
    let mut shutdown = Box::pin(store.shutdown_mutations());
    let waited = tokio::time::timeout(std::time::Duration::from_millis(50), &mut shutdown)
        .await
        .is_err();
    release_cleanup.send(()).unwrap();
    if waited {
        shutdown.await;
    }
    assert!(waited, "shutdown returned before unclaimed result cleanup");
    assert!(
        !path.exists(),
        "unclaimed result retained its temporary file"
    );
}

#[tokio::test]
async fn cancelled_waiter_does_not_admit_a_mutation() {
    let store = Arc::new(test_store());
    let running_store = Arc::clone(&store);
    let (entered, entering) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    let running = tokio::spawn(async move {
        running_store
            .run_mutation(move |_| {
                entered.send(()).unwrap();
                released
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .unwrap();
                Ok(())
            })
            .await
    });
    entering.await.unwrap();
    let (executed, execution) = tokio::sync::oneshot::channel();
    let mut queued = Box::pin(store.run_mutation(move |_| {
        let _ = executed.send(());
        Ok(())
    }));
    assert!(futures_util::poll!(&mut queued).is_pending());
    drop(queued);
    release.send(()).unwrap();
    running.await.unwrap().unwrap();
    store.shutdown_mutations().await;
    assert!(
        execution.await.is_err(),
        "cancelled waiter executed a mutation"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn cancelled_mutation_is_drained_before_shutdown() {
    use std::sync::Arc;
    use std::time::Duration;

    for publish in [false, true] {
        let store = Arc::new(test_store());
        let key = pack_key("cancelled-mutation");
        let staged = if publish {
            let path = store.create_temp_object_path(&key).unwrap();
            std::fs::write(&path, b"payload").unwrap();
            Some(path)
        } else {
            store
                .put_unverified(&key, Bytes::from_static(b"payload"))
                .unwrap();
            None
        };
        let staged_path = staged.as_ref().map(|path| path.to_path_buf());
        let (locked, ready) = tokio::sync::oneshot::channel();
        let (heartbeat, heartbeat_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let locked_store = Arc::clone(&store);
        let blocker = std::thread::spawn(move || {
            let _guard = locked_store.mutation_guard().unwrap();
            locked.send(()).unwrap();
            let responsive = heartbeat_rx.recv_timeout(Duration::from_secs(3)).is_ok();
            if responsive {
                let _ = release_rx.recv_timeout(Duration::from_secs(3));
            }
            responsive
        });
        ready.await.unwrap();
        let request_store = Arc::clone(&store);
        let (entered, entering) = tokio::sync::oneshot::channel();
        let request = tokio::spawn(async move {
            request_store
                .run_mutation(move |store| {
                    let _ = entered.send(());
                    if let Some(path) = staged {
                        store.put_unverified_temp_path(&key, path, 7)
                    } else {
                        store.evict_key(&key).map(|_| ())
                    }
                })
                .await
        });
        entering.await.unwrap();
        let _ = heartbeat.send(());
        request.abort();
        let _ = request.await;
        let mut shutdown = Box::pin(store.shutdown_mutations());
        let waited = tokio::time::timeout(Duration::from_millis(50), &mut shutdown)
            .await
            .is_err();
        let _ = release.send(());
        let responsive = blocker.join().unwrap();
        if waited {
            shutdown.await;
        }
        assert!(responsive, "mutation blocked the async executor");
        assert!(waited, "shutdown detached a cancelled request's mutation");
        assert_eq!(store.current_bytes(), if publish { 7 } else { 0 });
        if let Some(path) = staged_path {
            assert!(
                !path.exists(),
                "admitted publication retained its temporary path"
            );
            assert_eq!(
                store
                    .get(&pack_key("cancelled-mutation"))
                    .unwrap()
                    .unwrap()
                    .as_ref(),
                b"payload"
            );
        }
        assert!(
            store.run_mutation(|_| Ok(())).await.is_err(),
            "shutdown must close admission"
        );
    }
}

#[test]
fn open_computes_initial_bytes_from_db() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let db_path = root.join(CACHE_DB_FILE);

    // First open: put some data.
    {
        let db = CacheDb::open_or_create(&db_path).unwrap();
        let store = CacheStore::open(root.clone(), 1_000_000, db.connect().unwrap()).unwrap();
        let data = Bytes::from(vec![0u8; 100]);
        let hash = blake3::hash(&data);
        let key = test_key(hash.to_hex().as_ref());
        store.put(&key, data, hash.as_bytes()).unwrap();
        assert_eq!(store.current_bytes(), 100);
    }

    // Second open: should recover current_bytes from metadata scan.
    {
        let db = CacheDb::open_or_create(&db_path).unwrap();
        let store = CacheStore::open(root, 1_000_000, db.connect().unwrap()).unwrap();
        assert_eq!(store.current_bytes(), 100);
        assert_clean_startup_integrity(&store.stats().unwrap());
    }
}

#[test]
fn open_removes_stale_metadata_for_missing_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let db_path = root.join(CACHE_DB_FILE);
    let data = Bytes::from(vec![0xAB; 40]);
    let hash = blake3::hash(&data);
    let key = test_key(hash.to_hex().as_ref());

    {
        let db = CacheDb::open_or_create(&db_path).unwrap();
        let store = CacheStore::open(root.clone(), 1_000_000, db.connect().unwrap()).unwrap();
        store.put(&key, data, hash.as_bytes()).unwrap();
        std::fs::remove_file(store.object_path(&key)).unwrap();
        assert_eq!(store.current_bytes(), 40);
    }

    let db = CacheDb::open_or_create(&db_path).unwrap();
    let store = CacheStore::open(root, 1_000_000, db.connect().unwrap()).unwrap();
    assert_eq!(store.current_bytes(), 0);
    let stats = store.stats().unwrap();
    assert_eq!(stats.xorb_count, 0);
    assert_eq!(stats.startup_integrity.metadata_entries_removed, 1);
    assert_eq!(stats.startup_integrity.metadata_size_corrections, 0);
    assert_eq!(stats.startup_integrity.unindexed_objects_indexed, 0);
    assert_eq!(stats.startup_integrity.unindexed_paths_removed, 0);
}

#[test]
fn open_indexes_unindexed_content_addressed_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let db_path = root.join(CACHE_DB_FILE);
    let hash_hex = format!("ab{}", "0".repeat(62));
    let orphan = root.join("xorbs").join("ab").join(&hash_hex);
    let data = [0xAB; 24];

    std::fs::create_dir_all(orphan.parent().unwrap()).unwrap();
    std::fs::write(&orphan, data).unwrap();

    let db = CacheDb::open_or_create(&db_path).unwrap();
    let store = CacheStore::open(root, 1_000_000, db.connect().unwrap()).unwrap();

    assert_eq!(store.current_bytes(), data.len() as u64);
    assert!(orphan.exists());
    let stats = store.stats().unwrap();
    assert_eq!(stats.xorb_count, 1);
    assert_eq!(stats.startup_integrity.metadata_entries_removed, 0);
    assert_eq!(stats.startup_integrity.metadata_size_corrections, 0);
    assert_eq!(stats.startup_integrity.unindexed_objects_indexed, 1);
    assert_eq!(stats.startup_integrity.unindexed_paths_removed, 0);
    assert_eq!(
        store.get(&test_key(&hash_hex)).unwrap().unwrap().as_ref(),
        data
    );
}

#[test]
fn open_removes_unrecoverable_unindexed_cache_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let db_path = root.join(CACHE_DB_FILE);
    let orphan = root.join("xorbs").join("ab").join("partial-write.tmp");

    std::fs::create_dir_all(orphan.parent().unwrap()).unwrap();
    std::fs::write(&orphan, [0xAB; 24]).unwrap();

    let db = CacheDb::open_or_create(&db_path).unwrap();
    let store = CacheStore::open(root, 1_000_000, db.connect().unwrap()).unwrap();

    assert_eq!(store.current_bytes(), 0);
    assert!(!orphan.exists());
    let stats = store.stats().unwrap();
    assert_eq!(stats.startup_integrity.metadata_entries_removed, 0);
    assert_eq!(stats.startup_integrity.metadata_size_corrections, 0);
    assert_eq!(stats.startup_integrity.unindexed_objects_indexed, 0);
    assert_eq!(stats.startup_integrity.unindexed_paths_removed, 1);
}

#[test]
fn open_corrects_metadata_size_drift_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let db_path = root.join(CACHE_DB_FILE);
    let data = Bytes::from(vec![0xCD; 64]);
    let hash = blake3::hash(&data);
    let key = test_key(hash.to_hex().as_ref());

    {
        let db = CacheDb::open_or_create(&db_path).unwrap();
        let store = CacheStore::open(root.clone(), 1_000_000, db.connect().unwrap()).unwrap();
        store.put(&key, data, hash.as_bytes()).unwrap();
        std::fs::write(store.object_path(&key), [0xEE; 12]).unwrap();
        assert_eq!(store.current_bytes(), 64);
    }

    let db = CacheDb::open_or_create(&db_path).unwrap();
    let store = CacheStore::open(root, 1_000_000, db.connect().unwrap()).unwrap();
    assert_eq!(store.current_bytes(), 12);
    let stats = store.stats().unwrap();
    assert_eq!(stats.startup_integrity.metadata_entries_removed, 0);
    assert_eq!(stats.startup_integrity.metadata_size_corrections, 1);
    assert_eq!(stats.startup_integrity.unindexed_objects_indexed, 0);
    assert_eq!(stats.startup_integrity.unindexed_paths_removed, 0);

    let meta_key = make_meta_key(ObjectType::Xorb, hash.as_bytes());
    let conn = store.connection().unwrap();
    let val: Vec<u8> = conn
        .query_row(
            "SELECT meta_value FROM object_meta WHERE meta_key = ?1",
            params![meta_key.as_slice()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(read_u64_field(&val, 0..8), Some(12));
}

#[test]
fn stub_works() {
    let store = CacheStore::stub();
    assert_eq!(store.current_bytes(), 0);
    let stats = store.stats().unwrap();
    assert_clean_startup_integrity(&stats);
    assert_clean_runtime_integrity(&stats);
    let key = test_key("0000000000000000000000000000000000000000000000000000000000000000");
    assert!(store.get(&key).unwrap().is_none());
}

#[test]
fn stats_counts_objects_by_type() {
    let store = test_store();

    // Empty store.
    let s = store.stats().unwrap();
    assert_eq!(s.total_bytes, 0);
    assert_eq!(s.xorb_count, 0);
    assert_eq!(s.shard_count, 0);
    assert_eq!(s.pack_count, 0);
    assert_eq!(s.max_bytes, 1_073_741_824);
    assert_clean_startup_integrity(&s);
    assert_clean_runtime_integrity(&s);

    // Insert one xorb and one shard.
    let d1 = Bytes::from_static(b"xorb-data");
    let h1 = blake3::hash(&d1);
    let k1 = test_key(h1.to_hex().as_ref());
    store.put(&k1, d1.clone(), h1.as_bytes()).unwrap();

    let d2 = Bytes::from_static(b"shard-data!!");
    let h2 = blake3::hash(&d2);
    let k2 = ServerObjectKey {
        bucket: "b".into(),
        repo_path: "r".into(),
        object_type: ObjectType::Shard,
        hash: h2.to_hex().to_string(),
    };
    store.put(&k2, d2.clone(), h2.as_bytes()).unwrap();

    let s = store.stats().unwrap();
    assert_eq!(s.xorb_count, 1);
    assert_eq!(s.shard_count, 1);
    assert_eq!(s.pack_count, 0);
    assert_eq!(s.total_bytes, d1.len() as u64 + d2.len() as u64);
    assert_clean_runtime_integrity(&s);
}

#[test]
fn touch_metadata_increments_access_count() {
    let store = test_store();
    let data = Bytes::from_static(b"test data");
    let hash = blake3::hash(&data);
    let hash_hex = hash.to_hex().to_string();
    let key = test_key(&hash_hex);

    store.put(&key, data.clone(), hash.as_bytes()).unwrap();

    // First get bumps access_count from 0 to 1.
    let _ = store.get(&key).unwrap();
    // Second get bumps to 2.
    let _ = store.get(&key).unwrap();

    // Read the raw metadata to verify.
    let meta_key = make_meta_key(ObjectType::Xorb, hash.as_bytes());
    let conn = store.connection().unwrap();
    let val: Vec<u8> = conn
        .query_row(
            "SELECT meta_value FROM object_meta WHERE meta_key = ?1",
            params![meta_key.as_slice()],
            |row| row.get(0),
        )
        .unwrap();
    let access_count = u64::from_le_bytes(val[16..24].try_into().unwrap());
    assert_eq!(access_count, 2);
}

#[test]
fn runtime_get_recreates_missing_metadata_without_double_counting_bytes() {
    let store = test_store();
    let data = Bytes::from_static(b"cached while sqlite row vanishes");
    let hash = blake3::hash(&data);
    let key = test_key(hash.to_hex().as_ref());

    store.put(&key, data.clone(), hash.as_bytes()).unwrap();
    let meta_key = make_meta_key(ObjectType::Xorb, hash.as_bytes());
    {
        let conn = store.connection().unwrap();
        conn.execute(
            "DELETE FROM object_meta WHERE meta_key = ?1",
            params![meta_key.as_slice()],
        )
        .unwrap();
    }

    assert_eq!(store.get(&key).unwrap().unwrap(), data);
    let stats = store.stats().unwrap();
    assert_eq!(stats.xorb_count, 1);
    assert_eq!(stats.total_bytes, data.len() as u64);
    assert_eq!(store.current_bytes(), data.len() as u64);
    assert_eq!(stats.runtime_integrity.missing_files_repaired, 0);
    assert_eq!(stats.runtime_integrity.invalid_objects_evicted, 0);
    assert_eq!(stats.runtime_integrity.metadata_entries_recreated, 1);
}

#[test]
fn open_recreates_missing_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let db_path = root.join(CACHE_DB_FILE);
    let db = CacheDb::open_or_create(&db_path).unwrap();

    let data = Bytes::from_static(b"cached before metadata reset");
    let hash = blake3::hash(&data);
    let key = test_key(hash.to_hex().as_ref());
    {
        let store = CacheStore::open(root.clone(), 1_000_000, db.connect().unwrap()).unwrap();
        store.put(&key, data.clone(), hash.as_bytes()).unwrap();
        let meta_key = make_meta_key(ObjectType::Xorb, hash.as_bytes());
        let conn = store.connection().unwrap();
        conn.execute(
            "DELETE FROM object_meta WHERE meta_key = ?1",
            params![meta_key.as_slice()],
        )
        .unwrap();
    }

    let db = CacheDb::open_or_create(&db_path).unwrap();
    let store = CacheStore::open(root, 1_000_000, db.connect().unwrap()).unwrap();
    assert_eq!(store.current_bytes(), data.len() as u64);
    let stats = store.stats().unwrap();
    assert_eq!(stats.xorb_count, 1);
    assert_eq!(stats.startup_integrity.metadata_entries_removed, 0);
    assert_eq!(stats.startup_integrity.metadata_size_corrections, 0);
    assert_eq!(stats.startup_integrity.unindexed_objects_indexed, 1);
    assert_eq!(stats.startup_integrity.unindexed_paths_removed, 0);

    let got = store.get(&key).unwrap().unwrap();
    assert_eq!(got, data);
    assert_eq!(store.current_bytes(), data.len() as u64);
}

#[test]
fn cache_miss_removes_stale_metadata_for_missing_file() {
    let store = test_store_with_budget(32);
    let data = Bytes::from_static(b"cached object that vanished");
    let hash = blake3::hash(&data);
    let key = test_key(hash.to_hex().as_ref());

    store.put(&key, data.clone(), hash.as_bytes()).unwrap();
    std::fs::remove_file(store.object_path(&key)).unwrap();

    assert!(store.get(&key).unwrap().is_none());
    assert_eq!(store.current_bytes(), 0);
    let stats = store.stats().unwrap();
    assert_eq!(stats.xorb_count, 0);
    assert_eq!(stats.runtime_integrity.missing_files_repaired, 1);
    assert_eq!(stats.runtime_integrity.invalid_objects_evicted, 0);
    assert_eq!(stats.runtime_integrity.metadata_entries_recreated, 0);

    let replacement = Bytes::from_static(b"replacement bytes fit");
    let replacement_hash = blake3::hash(&replacement);
    let replacement_key = test_key(replacement_hash.to_hex().as_ref());
    store
        .put(
            &replacement_key,
            replacement.clone(),
            replacement_hash.as_bytes(),
        )
        .unwrap();
    assert_eq!(store.current_bytes(), replacement.len() as u64);
}

#[test]
fn cache_range_miss_removes_stale_metadata_for_missing_file() {
    let store = test_store();
    let data = Bytes::from_static(b"range object that vanished");
    let hash = blake3::hash(&data);
    let key = test_key(hash.to_hex().as_ref());

    store.put(&key, data.clone(), hash.as_bytes()).unwrap();
    std::fs::remove_file(store.object_path(&key)).unwrap();

    assert!(store.get_range(&key, 0..4).unwrap().is_none());
    assert_eq!(store.current_bytes(), 0);
    let stats = store.stats().unwrap();
    assert_eq!(stats.xorb_count, 0);
    assert_eq!(stats.runtime_integrity.missing_files_repaired, 1);
    assert_eq!(stats.runtime_integrity.invalid_objects_evicted, 0);
    assert_eq!(stats.runtime_integrity.metadata_entries_recreated, 0);
}

#[test]
fn put_returns_disk_full_when_over_budget() {
    // max_bytes = 50, so a 51-byte write should fail.
    let store = test_store_with_budget(50);

    let data = Bytes::from(vec![0xAA; 51]);
    let hash = blake3::hash(&data);
    let key = test_key(hash.to_hex().as_ref());

    let err = store.put(&key, data, hash.as_bytes()).unwrap_err();
    assert!(matches!(err, CacheServiceError::DiskFull { .. }));
}

#[test]
fn emergency_evict_removes_oldest_ten_percent() {
    // max_bytes large enough to hold all objects.
    let store = test_store_with_budget(10_000);

    // Insert 20 objects of 10 bytes each = 200 bytes.
    for i in 0u8..20 {
        let data = Bytes::from(vec![i; 10]);
        let hash = blake3::hash(&data);
        let key = test_key(hash.to_hex().as_ref());
        store.put(&key, data, hash.as_bytes()).unwrap();
    }
    assert_eq!(store.current_bytes(), 200);

    let stats = store.emergency_evict().unwrap();
    // 10% of 20 = 2 objects evicted.
    assert_eq!(stats.evicted_count, 2);
    assert_eq!(stats.evicted_bytes, 20);
    assert_eq!(store.current_bytes(), 180);
    let eviction = store.eviction_stats();
    assert_eq!(eviction.total, 2);
    assert_eq!(eviction.xorb, 2);
}

#[test]
fn emergency_evict_at_least_one_object() {
    let store = test_store_with_budget(10_000);

    // Insert 5 objects — 10% of 5 = 0, but we clamp to at least 1.
    for i in 0u8..5 {
        let data = Bytes::from(vec![i; 10]);
        let hash = blake3::hash(&data);
        let key = test_key(hash.to_hex().as_ref());
        store.put(&key, data, hash.as_bytes()).unwrap();
    }

    let stats = store.emergency_evict().unwrap();
    assert_eq!(stats.evicted_count, 1);
    assert_eq!(store.current_bytes(), 40);
}

#[test]
fn emergency_evict_empty_cache_is_noop() {
    let store = test_store();
    let stats = store.emergency_evict().unwrap();
    assert_eq!(stats.evicted_count, 0);
    assert_eq!(stats.evicted_bytes, 0);
}

#[test]
fn from_name_parses_known_types() {
    assert_eq!(ObjectType::from_name("xorb"), Some(ObjectType::Xorb));
    assert_eq!(ObjectType::from_name("Shard"), Some(ObjectType::Shard));
    assert_eq!(ObjectType::from_name("PACK"), Some(ObjectType::Pack));
    assert_eq!(
        ObjectType::from_name("pack-index"),
        Some(ObjectType::PackIndex)
    );
    assert_eq!(
        ObjectType::from_name("metadata"),
        Some(ObjectType::Metadata)
    );
    assert_eq!(
        ObjectType::from_name("ref-transaction"),
        Some(ObjectType::RefTransaction)
    );
    assert_eq!(ObjectType::from_name("unknown"), None);
}

#[test]
fn evict_by_filter_removes_matching_type() {
    let store = test_store();

    // Insert 2 xorbs and 2 shards.
    let d1 = Bytes::from_static(b"xorb-one");
    let h1 = blake3::hash(&d1);
    let k1 = test_key(h1.to_hex().as_ref());
    store.put(&k1, d1.clone(), h1.as_bytes()).unwrap();

    let d2 = Bytes::from_static(b"xorb-two");
    let h2 = blake3::hash(&d2);
    let k2 = test_key(h2.to_hex().as_ref());
    store.put(&k2, d2.clone(), h2.as_bytes()).unwrap();

    let d3 = Bytes::from_static(b"shard-one");
    let h3 = blake3::hash(&d3);
    let k3 = ServerObjectKey {
        bucket: "b".into(),
        repo_path: "r".into(),
        object_type: ObjectType::Shard,
        hash: h3.to_hex().to_string(),
    };
    store.put(&k3, d3.clone(), h3.as_bytes()).unwrap();

    let d4 = Bytes::from_static(b"shard-two");
    let h4 = blake3::hash(&d4);
    let k4 = ServerObjectKey {
        bucket: "b".into(),
        repo_path: "r".into(),
        object_type: ObjectType::Shard,
        hash: h4.to_hex().to_string(),
    };
    store.put(&k4, d4.clone(), h4.as_bytes()).unwrap();

    let total = d1.len() + d2.len() + d3.len() + d4.len();
    assert_eq!(store.current_bytes(), total as u64);

    // Evict only xorbs.
    let filter = EvictFilter {
        object_type: Some(ObjectType::Xorb),
    };
    let stats = store.evict_by_filter(&filter).unwrap();
    assert_eq!(stats.evicted_count, 2);
    assert_eq!(stats.evicted_bytes, (d1.len() + d2.len()) as u64);
    let eviction = store.eviction_stats();
    assert_eq!(eviction.total, 2);
    assert_eq!(eviction.xorb, 2);
    assert_eq!(eviction.shard, 0);

    // Shards remain.
    assert_eq!(store.current_bytes(), (d3.len() + d4.len()) as u64);
    assert!(store.get(&k3).unwrap().is_some());
    assert!(store.get(&k4).unwrap().is_some());
    // Xorbs gone.
    assert!(store.get(&k1).unwrap().is_none());
    assert!(store.get(&k2).unwrap().is_none());
}

#[test]
fn evict_by_filter_no_filter_evicts_all() {
    let store = test_store();

    let d1 = Bytes::from_static(b"data-a");
    let h1 = blake3::hash(&d1);
    let k1 = test_key(h1.to_hex().as_ref());
    store.put(&k1, d1, h1.as_bytes()).unwrap();

    let filter = EvictFilter { object_type: None };
    let stats = store.evict_by_filter(&filter).unwrap();
    assert_eq!(stats.evicted_count, 1);
    assert_eq!(store.current_bytes(), 0);
}
