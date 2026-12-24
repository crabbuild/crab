use super::*;

fn range_catalog(directory: &Path) -> crate::CacheCatalog {
    crate::CacheCatalog::new(directory.parent().unwrap().to_owned(), None)
}

fn open_cache(
    directory: impl Into<PathBuf>,
    size_bytes: impl Into<Option<u64>>,
) -> Result<XetChunkCacheHandle> {
    let directory = directory.into();
    let root = directory.parent().unwrap().to_owned();
    let catalog = crate::CacheCatalog::new(root, size_bytes);
    XetChunkCacheHandle::open(directory, catalog)
}

#[cfg(unix)]
#[path = "xet_chunk_cache_maintenance_tests.rs"]
mod maintenance;

#[cfg(unix)]
#[path = "xet_chunk_cache_read_repair_tests.rs"]
mod read_repair;

#[path = "xet_chunk_cache_namespaces_tests.rs"]
mod namespaces;

#[cfg(unix)]
#[path = "xet_chunk_cache_concurrent_publication_tests.rs"]
mod concurrent_publication;

fn test_key() -> Key {
    Key {
        prefix: "repo".to_owned(),
        hash: Default::default(),
    }
}

async fn write_xet_range(cache_dir: &Path, payload: &[u8]) -> PathBuf {
    let mut body = Vec::new();
    body.extend_from_slice(&2u32.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());
    body.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    body.extend_from_slice(payload);
    let mut name = Vec::new();
    name.extend_from_slice(&0u32.to_le_bytes());
    name.extend_from_slice(&1u32.to_le_bytes());
    name.extend_from_slice(&u64::try_from(body.len()).unwrap().to_le_bytes());
    name.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
    let name = encode_range_name(&name);
    let dir = cache_dir.join("r-00").join(encode_range_name(&[0u8; 32]));
    let path = dir.join(name);
    crate::private_fs::atomic_write(cache_dir, &path, &body)
        .await
        .unwrap();
    path
}

#[tokio::test]
async fn range_hits_update_recency_but_missing_ranges_do_not() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("cache/chunks");
    let path = write_xet_range(&root, b"data").await;
    let cache = open_cache(&root, 1024 * 1024).unwrap();
    let key = Key {
        prefix: String::new(),
        hash: Default::default(),
    };
    // Windows needs write attributes to set the fixture's stale mtime.
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    let old_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(60);
    file.set_modified(old_time).unwrap();
    assert!(
        cache
            .cache
            .get(&key, &ChunkRange::new(0, 2))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(file.metadata().unwrap().modified().unwrap(), old_time);
    assert_eq!(
        cache
            .cache
            .get(&key, &ChunkRange::new(0, 1))
            .await
            .unwrap()
            .unwrap()
            .data,
        b"data"
    );
    assert!(file.metadata().unwrap().modified().unwrap() > old_time);
}

#[tokio::test]
async fn unlimited_ranges_survive_reopen_and_prune_until_a_cap_is_set() {
    let tmp = tempfile::tempdir().unwrap();
    let directory = tmp.path().join("cache/chunks");
    let handle = open_cache(&directory, None).unwrap();
    let key = Key {
        prefix: CHUNK_HASH_PREFIX.into(),
        hash: (*blake3::hash(b"data").as_bytes()).into(),
    };
    handle
        .cache
        .put(&key, &ChunkRange::new(0, 1), &[0, 4], b"data")
        .await
        .unwrap();
    assert!(matches!(
        open_cache(&directory, 1),
        Err(CacheError::BudgetConflict {
            active_bytes: None,
            requested_bytes: Some(1),
            ..
        })
    ));
    drop(handle);
    let reopened = open_cache(&directory, None).unwrap();
    for dry_run in [true, false] {
        assert_eq!(
            prune_xet_chunk_cache(&directory, &range_catalog(&directory), None, dry_run, true)
                .await
                .unwrap()
                .entries_evicted,
            0
        );
        assert_eq!(
            reopened
                .cache
                .get(&key, &ChunkRange::new(0, 1))
                .await
                .unwrap()
                .unwrap()
                .data,
            b"data"
        );
    }
    drop(reopened);
    assert_eq!(
        prune_xet_chunk_cache(&directory, &range_catalog(&directory), 0, false, true)
            .await
            .unwrap()
            .entries_evicted,
        1
    );
}

#[tokio::test]
async fn open_reads_empty_cache_stats() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("cache").join("chunks");
    let handle = open_cache(cache_dir.clone(), 64 * 1024).expect("should open cache");

    assert_eq!(handle.directory, std::fs::canonicalize(cache_dir).unwrap());
    assert_eq!(handle.size_bytes, Some(64 * 1024));

    let stats = handle.stats().await.unwrap();
    assert_eq!(stats.entries, 0);
    assert_eq!(stats.total_bytes, 0);
}

#[tokio::test]
async fn range_publication_lease_survives_all_range_maintenance() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("cache");
    let ranges = root.join("chunks");
    let path = write_xet_range(&ranges, b"range payload").await;
    let body = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let catalog = crate::catalog::CacheCatalog::new(root.clone(), 1024 * 1024);
    let reservation = catalog
        .reserve(&path, body.len() as u64)
        .await
        .unwrap()
        .unwrap();
    let reservation = reservation.write(&body).await.unwrap();
    for dry_run in [false, true] {
        let pruned = prune_xet_chunk_cache(&ranges, &range_catalog(&ranges), 0, dry_run, true)
            .await
            .unwrap();
        assert_eq!(pruned.entries_evicted, 0);
        let clean = crate::clean_cache(&root, dry_run, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(clean.files_removed, 0);
        assert_eq!(clean.busy_entries, 1);
    }
    assert_eq!(
        verify_xet_chunk_cache(&ranges, &range_catalog(&ranges))
            .await
            .unwrap()
            .total,
        0
    );
    assert_eq!(std::fs::read(&path).unwrap(), body);
    drop(reservation);
    assert_eq!(
        verify_xet_chunk_cache(&ranges, &range_catalog(&ranges))
            .await
            .unwrap()
            .valid,
        1
    );
    assert_eq!(
        prune_xet_chunk_cache(&ranges, &range_catalog(&ranges), 0, false, false)
            .await
            .unwrap()
            .entries_evicted,
        1
    );
}

#[tokio::test]
async fn crab_range_cache_serves_exact_and_contained_ranges() {
    let tmp = tempfile::tempdir().unwrap();
    let handle = open_cache(tmp.path().join("cache").join("chunks"), 64 * 1024).unwrap();
    let key = test_key();
    let stored = ChunkRange::new(2, 5);
    handle
        .cache
        .put(&key, &stored, &[0, 3, 7, 9], b"abcdefghi")
        .await
        .unwrap();

    let exact = handle.cache.get(&key, &stored).await.unwrap().unwrap();
    assert_eq!(exact.data, b"abcdefghi");
    assert_eq!(exact.offsets, vec![0, 3, 7, 9]);

    let contained = handle
        .cache
        .get(&key, &ChunkRange::new(3, 5))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(contained.data, b"defghi");
    assert_eq!(contained.offsets, vec![0, 4, 6]);
}

#[tokio::test]
async fn cached_fragments_cover_a_larger_range_after_reopen() {
    for (start, bytes, offsets) in [
        (1, b"CdefGH".as_slice(), vec![0, 1, 4, 6]),
        (2, b"defGH".as_slice(), vec![0, 3, 5]),
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("cache/chunks");
        let handle = open_cache(&directory, 64 * 1024).unwrap();
        let key = test_key();
        handle
            .cache
            .put(&key, &ChunkRange::new(0, 2), &[0, 2, 3], b"abC")
            .await
            .unwrap();
        handle
            .cache
            .put(&key, &ChunkRange::new(start, 4), &offsets, bytes)
            .await
            .unwrap();
        drop(handle);

        let reopened = open_cache(&directory, 64 * 1024).unwrap();
        let actual = reopened
            .cache
            .get(&key, &ChunkRange::new(0, 4))
            .await
            .unwrap();
        assert_eq!(
            actual.map(|hit| (hit.data, hit.offsets)),
            Some((b"abCdefGH".to_vec(), vec![0, 2, 3, 6, 8]))
        );
    }
}

#[tokio::test]
async fn fragment_gaps_return_no_partial_data_or_recency_updates() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("cache/chunks");
    let handle = open_cache(&directory, 64 * 1024).unwrap();
    let key = test_key();
    for start in [0, 2] {
        handle
            .cache
            .put(&key, &ChunkRange::new(start, start + 1), &[0, 1], b"x")
            .await
            .unwrap();
    }
    let root = PinnedRoot::open(&directory).unwrap();
    let files = collect_xet_chunk_cache_entries(&root, &CancellationToken::new()).unwrap();
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(60);
    for file in &files {
        fs::File::options()
            .read(true)
            .write(true)
            .open(directory.join(&file.path))
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    assert!(
        handle
            .cache
            .get(&key, &ChunkRange::new(0, 3))
            .await
            .unwrap()
            .is_none()
    );
    assert!(files.iter().all(|file| {
        fs::metadata(directory.join(&file.path))
            .unwrap()
            .modified()
            .unwrap()
            == old
    }));
}

#[tokio::test]
async fn corrupt_fragment_does_not_hide_other_complete_coverage() {
    let temporary = tempfile::tempdir().unwrap();
    let cache = CrabRangeCache {
        root: temporary.path().join("cache/chunks"),
        capacity: Some(64 * 1024),
        catalog: crate::CacheCatalog::new(temporary.path().join("cache"), None),
    };
    let key = test_key();
    for (end, bytes, offsets) in [
        (2, b"abC".as_slice(), vec![0, 2, 3]),
        (3, b"abCdef".as_slice(), vec![0, 2, 3, 6]),
    ] {
        cache
            .put(&key, &ChunkRange::new(0, end), &offsets, bytes)
            .await
            .unwrap();
    }
    cache
        .put(&key, &ChunkRange::new(2, 4), &[0, 3, 5], b"defGH")
        .await
        .unwrap();
    let corrupt = fs::read_dir(cache.key_directory(&key))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| decode_range_item_name(path.file_name().unwrap()).unwrap().1 == 3)
        .unwrap();
    fs::write(&corrupt, b"corrupt").unwrap();
    let hit = cache
        .get(&key, &ChunkRange::new(0, 4))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (hit.data, hit.offsets, corrupt.exists()),
        (b"abCdefGH".to_vec(), vec![0, 2, 3, 6, 8], false)
    );
}

#[tokio::test]
async fn fragment_assembly_respects_the_callers_allocation_ceiling() {
    let temporary = tempfile::tempdir().unwrap();
    let cache = CrabRangeCache {
        root: temporary.path().join("cache/chunks"),
        capacity: Some(25),
        catalog: crate::CacheCatalog::new(temporary.path().join("cache"), None),
    };
    let key = test_key();
    for start in [0, 2] {
        cache
            .put(
                &key,
                &ChunkRange::new(start, start + 2),
                &[0, 3, 6],
                b"abcdef",
            )
            .await
            .unwrap();
    }
    assert!(
        cache
            .get(&key, &ChunkRange::new(0, 4))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn chunk_identity_checks_do_not_change_xorb_ranges_or_evict_on_bad_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let handle = open_cache(tmp.path().join("cache/chunks"), 64 * 1024).unwrap();
    let content = b"chunk bytes";
    let chunk = Key {
        prefix: CHUNK_HASH_PREFIX.into(),
        hash: (*blake3::hash(content).as_bytes()).into(),
    };
    let whole = ChunkRange::new(0, 1);
    handle
        .cache
        .put(&chunk, &whole, &[0, 11], content)
        .await
        .unwrap();

    assert!(matches!(
        handle.cache.get(&chunk, &ChunkRange::new(0, 2)).await,
        Err(ChunkCacheError::InvalidArguments)
    ));
    assert_eq!(
        handle
            .cache
            .get(&chunk, &whole)
            .await
            .unwrap()
            .unwrap()
            .data,
        content
    );

    // An xorb key is not the hash of its decoded bytes. The same bytes
    // under another namespace retain the normal partial-range contract.
    let xorb = test_key();
    handle
        .cache
        .put(&xorb, &whole, &[0, 11], content)
        .await
        .unwrap();
    assert_eq!(
        handle.cache.get(&xorb, &whole).await.unwrap().unwrap().data,
        content
    );
}

#[cfg(unix)]
#[tokio::test]
async fn range_cache_rechecks_product_root_privacy_on_read() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let handle = open_cache(root.join("chunks"), 64 * 1024).unwrap();
    let range = ChunkRange::new(0, 1);
    handle
        .cache
        .put(&test_key(), &range, &[0, 7], b"payload")
        .await
        .unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        handle
            .cache
            .get(&test_key(), &range)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn range_filename_cannot_authorize_an_unbounded_allocation() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    crate::root::ensure_private_cache_directory(&root).unwrap();
    let range_root = root.join("chunks");
    crate::root::ensure_private_cache_directory(&range_root).unwrap();
    let cache = CrabRangeCache {
        root: range_root,
        capacity: Some(64 * 1024),
        catalog: crate::catalog::CacheCatalog::new(root.clone(), 64 * 1024),
    };
    let range = ChunkRange::new(0, u32::MAX);
    let path = cache
        .key_directory(&test_key())
        .join(encode_range_item_name(&range, u64::MAX, 0));
    crate::private_fs::atomic_write(&root, &path, b"invalid")
        .await
        .unwrap();
    assert!(
        cache
            .get(&test_key(), &ChunkRange::new(0, 1))
            .await
            .unwrap()
            .is_none()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn range_cache_creates_private_roots_and_files() {
    use std::os::unix::fs::MetadataExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("cache").join("chunks");
    let handle = open_cache(&cache_dir, 64 * 1024).unwrap();
    handle
        .cache
        .put(&test_key(), &ChunkRange::new(0, 1), &[0, 7], b"payload")
        .await
        .unwrap();

    assert_eq!(
        std::fs::symlink_metadata(&cache_dir).unwrap().mode() & 0o777,
        0o700
    );
    let mut prefix_dirs = std::fs::read_dir(&cache_dir).unwrap();
    let prefix = prefix_dirs.next().unwrap().unwrap().path();
    let key_dir = std::fs::read_dir(prefix)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let entry = std::fs::read_dir(key_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        std::fs::symlink_metadata(entry).unwrap().mode() & 0o777,
        0o600
    );
}

#[cfg(unix)]
#[test]
fn range_cache_rejects_unsafe_root() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("cache").join("chunks");
    crate::root::ensure_private_cache_directory(cache_dir.parent().unwrap()).unwrap();
    std::fs::create_dir(&cache_dir).unwrap();
    std::fs::set_permissions(&cache_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert!(matches!(
        open_cache(cache_dir, 64 * 1024),
        Err(CacheError::UnsafeRoot { .. })
    ));
}

#[tokio::test]
async fn open_creates_missing_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("nested").join("chunks");
    assert!(!cache_dir.exists());

    let _handle = open_cache(cache_dir.clone(), 64 * 1024).expect("should create cache directory");

    assert!(cache_dir.is_dir());
}

#[tokio::test]
async fn cache_manager_returns_singleton_arc() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("cache").join("chunks");

    let first = open_cache(cache_dir.clone(), 64 * 1024).unwrap();
    let second = open_cache(cache_dir, 64 * 1024).unwrap();

    assert!(Arc::ptr_eq(&first.cache, &second.cache));
}

#[tokio::test]
async fn live_same_root_handles_reject_conflicting_budgets() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("cache").join("chunks");
    let first = open_cache(cache_dir.clone(), 64 * 1024).unwrap();

    let error = open_cache(cache_dir.clone(), 32 * 1024).unwrap_err();

    assert!(matches!(
        error,
        CacheError::BudgetConflict {
            path,
            active_bytes: Some(65_536),
            requested_bytes: Some(32_768),
        } if path == cache_dir.canonicalize().unwrap().display().to_string()
    ));
    drop(first);
}

#[tokio::test]
async fn root_accepts_a_new_budget_after_last_handle_closes() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("cache").join("chunks");
    let first = open_cache(cache_dir.clone(), 64 * 1024).unwrap();
    drop(first);

    let reopened = open_cache(cache_dir, 32 * 1024).unwrap();

    assert_eq!(reopened.size_bytes, Some(32 * 1024));
}

#[tokio::test]
async fn stats_is_read_only_and_counts_range_files() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("chunks");
    let path = write_xet_range(&cache_dir, b"12345").await;
    tokio::fs::write(cache_dir.join("unknown"), b"ignored")
        .await
        .unwrap();

    let stats = xet_chunk_cache_stats(&cache_dir).await.unwrap();

    assert_eq!(stats.entries, 1);
    assert_eq!(stats.total_bytes, 17);
    assert_eq!(std::fs::metadata(path).unwrap().len(), 17);
    assert!(cache_dir.join("unknown").exists());
}

#[tokio::test]
async fn stats_does_not_create_a_missing_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("missing");

    let stats = xet_chunk_cache_stats(&cache_dir).await.unwrap();

    assert_eq!(stats.entries, 0);
    assert_eq!(stats.total_bytes, 0);
    assert!(!cache_dir.exists());
}

#[tokio::test]
async fn scans_honor_cancellation_before_worker_start() {
    let tmp = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();

    let error = xet_chunk_cache_stats_with_cancel(&tmp.path().join("missing"), &cancel)
        .await
        .unwrap_err();
    assert!(matches!(error, CacheError::Cancelled));
}

#[tokio::test]
async fn prune_dry_run_and_apply_cover_xet_range_files() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("chunks");
    let old = write_xet_range(&cache_dir, &[1u8; 8]).await;
    write_xet_range(&cache_dir, &[2u8; 8]).await;
    fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();

    let plan = prune_xet_chunk_cache(&cache_dir, &range_catalog(&cache_dir), 20, true, true)
        .await
        .unwrap();
    assert_eq!(plan.entries_evicted, 1);
    assert_eq!(plan.entries, [(old, 20)]);
    assert_eq!(plan.bytes_freed, 20);
    assert_eq!(xet_chunk_cache_stats(&cache_dir).await.unwrap().entries, 2);

    let applied = prune_xet_chunk_cache(&cache_dir, &range_catalog(&cache_dir), 20, false, true)
        .await
        .unwrap();
    assert_eq!(applied.entries, plan.entries);
    assert_eq!(xet_chunk_cache_stats(&cache_dir).await.unwrap().entries, 1);
}

#[tokio::test]
async fn verify_accepts_valid_ranges_and_evicts_crc_mismatches() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("chunks");
    let valid = write_xet_range(&cache_dir, b"valid").await;

    let report = verify_xet_chunk_cache(&cache_dir, &range_catalog(&cache_dir))
        .await
        .unwrap();
    assert_eq!(report.total, 1);
    assert_eq!(report.valid, 1);

    let mut corrupt = tokio::fs::read(&valid).await.unwrap();
    *corrupt.last_mut().unwrap() ^= 0xff;
    tokio::fs::write(&valid, corrupt).await.unwrap();
    let report = verify_xet_chunk_cache(&cache_dir, &range_catalog(&cache_dir))
        .await
        .unwrap();

    assert_eq!(report.corrupt, 1);
    assert!(!valid.exists());
}

#[tokio::test]
async fn stats_and_verify_stream_large_range_file_inventories() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("chunks");
    for index in 0..1_001u32 {
        write_xet_range(&cache_dir, &index.to_le_bytes()).await;
    }

    let stats = xet_chunk_cache_stats(&cache_dir).await.unwrap();
    let report = verify_xet_chunk_cache(&cache_dir, &range_catalog(&cache_dir))
        .await
        .unwrap();

    assert_eq!(stats.entries, 1_001);
    assert_eq!(report.total, 1_001);
    assert_eq!(report.valid, 1_001);
}

#[tokio::test]
async fn verify_accepts_single_chunk_ranges_and_evicts_truncation() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("chunks");
    let mut body = Vec::new();
    body.extend_from_slice(&2u32.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());
    body.extend_from_slice(&7u32.to_le_bytes());
    body.extend_from_slice(b"payload");
    let mut name = Vec::new();
    name.extend_from_slice(&7u32.to_le_bytes());
    name.extend_from_slice(&8u32.to_le_bytes());
    name.extend_from_slice(&u64::try_from(body.len()).unwrap().to_le_bytes());
    name.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
    let name = encode_range_name(&name);
    let dir = cache_dir.join("r-00").join(encode_range_name(&[0u8; 32]));
    let path = dir.join(name);
    crate::private_fs::atomic_write(&cache_dir, &path, &body)
        .await
        .unwrap();

    let report = verify_xet_chunk_cache(&cache_dir, &range_catalog(&cache_dir))
        .await
        .unwrap();
    assert_eq!(report.valid, 1);

    tokio::fs::write(&path, &body[..3]).await.unwrap();
    let report = verify_xet_chunk_cache(&cache_dir, &range_catalog(&cache_dir))
        .await
        .unwrap();
    assert_eq!(report.corrupt, 1);
    assert!(!path.exists());
}
