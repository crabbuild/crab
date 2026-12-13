use super::*;
use crab_cache::CacheKey;
use crab_storage::Store;
use crab_xet::xorb::builder::{RunId, XorbBuilder};
use crab_xet::xorb::format::Chunk;
use object_store::memory::InMemory;

#[tokio::test(flavor = "multi_thread")]
async fn lfs_windows_cannot_authorize_a_crab_pointer_with_the_same_hash_bytes() {
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let stored = crate::test_support::StoredPointer::new(
        &root.path().join("shared"),
        Bytes::from_static(b"Crab catalog seed"),
    )
    .await;
    let content = Bytes::from_static(b"verified LFS bytes");
    let lfs = crab_git::LfsPointer {
        oid: Sha256::digest(&content).into(),
        size: content.len() as u64,
        extensions: Vec::new(),
    };
    let layout = &stored.context.store_layout;
    crab_lfs::LfsObjectStore::new(layout.store().clone(), layout.repo_prefix())
        .put(&lfs.oid, content.clone())
        .await
        .unwrap();
    let service = window_service(root.path(), &stored, CancellationToken::new());
    let actual = service
        .read_range(&FilePointer::Lfs(lfs.clone()), 0, 1024)
        .await
        .unwrap();
    assert_eq!(actual, content);
    let crab = Pointer {
        file_hash: lfs.oid,
        size: lfs.size,
        shard_hint: None,
    };
    let crossed = service.read_range(&FilePointer::Crab(crab), 0, 1024).await;
    service.shutdown().await;
    assert!(crossed.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn local_lfs_corruption_is_not_hidden_by_a_valid_remote() {
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let stored = crate::test_support::StoredPointer::new(
        &root.path().join("shared"),
        Bytes::from_static(b"Crab catalog seed"),
    )
    .await;
    let content = Bytes::from_static(b"verified LFS bytes");
    let pointer = crab_git::LfsPointer {
        oid: Sha256::digest(&content).into(),
        size: content.len() as u64,
        extensions: Vec::new(),
    };
    let layout = &stored.context.store_layout;
    crab_lfs::LfsObjectStore::new(layout.store().clone(), layout.repo_prefix())
        .put(&pointer.oid, content.clone())
        .await
        .unwrap();
    let storage = root.path().join("local-lfs");
    let path = crab_lfs::local::object_path(&storage, &pointer.oid);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, vec![b'X'; content.len()]).unwrap();
    let service = window_service(root.path(), &stored, CancellationToken::new()).for_reader(
        Arc::new(crab_read::PointerReader::new(
            Some(stored.context.hydrator.clone()),
            None,
            Some(storage),
        )),
    );
    let selected = FilePointer::Lfs(pointer);
    let corrupt = service.read_range(&selected, 0, 1024).await;
    assert!(corrupt.is_err());
    std::fs::remove_file(path).unwrap();
    let remote = service.read_range(&selected, 0, 1024).await;
    service.shutdown().await;
    assert_eq!(remote.unwrap(), content);
}

#[tokio::test(flavor = "multi_thread")]
async fn verified_local_lfs_blocks_reject_later_corruption_before_remote_selection() {
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let stored = crate::test_support::StoredPointer::new(
        &root.path().join("shared"),
        Bytes::from_static(b"Crab seed"),
    )
    .await;
    let content = vec![b'q'; READ_THROUGH_WINDOW_SIZE as usize + 128];
    let pointer = crab_git::LfsPointer {
        oid: Sha256::digest(&content).into(),
        size: content.len() as u64,
        extensions: Vec::new(),
    };
    let layout = &stored.context.store_layout;
    crab_lfs::LfsObjectStore::new(layout.store().clone(), layout.repo_prefix())
        .put(&pointer.oid, Bytes::copy_from_slice(&content))
        .await
        .unwrap();
    let storage = root.path().join("local-lfs");
    let path = crab_lfs::local::object_path(&storage, &pointer.oid);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &content).unwrap();
    let service = window_service(root.path(), &stored, CancellationToken::new()).for_reader(
        Arc::new(crab_read::PointerReader::new(
            Some(stored.context.hydrator.clone()),
            None,
            Some(storage),
        )),
    );
    let selected = FilePointer::Lfs(pointer);
    service.read_range(&selected, 0, 32).await.unwrap();
    let mut changed = content.clone();
    changed[READ_THROUGH_WINDOW_SIZE as usize + 64] = b'X';
    std::fs::write(&path, changed).unwrap();
    let corrupt = service
        .read_range(&selected, READ_THROUGH_WINDOW_SIZE, 32)
        .await;
    std::fs::write(path, &content).unwrap();
    let repaired = service
        .read_range(&selected, READ_THROUGH_WINDOW_SIZE, 32)
        .await
        .unwrap();
    service.shutdown().await;
    assert!(corrupt.is_err() && repaired == Bytes::from_static(&[b'q'; 32]));
}

#[tokio::test(flavor = "multi_thread")]
async fn chunk_completion_releases_all_registered_readers() {
    use std::future::Future;
    use std::task::Poll;

    for succeeded in [true, false] {
        let entry = InflightEntry::new();
        let first = entry.wait();
        let second = entry.wait();
        tokio::pin!(first, second);
        std::future::poll_fn(|context| {
            assert!(first.as_mut().poll(context).is_pending());
            assert!(second.as_mut().poll(context).is_pending());
            Poll::Ready(())
        })
        .await;

        entry.complete(succeeded);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), async {
                tokio::join!(first, second);
            })
            .await
            .is_ok(),
            "completion must release every registered reader"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn completed_chunk_fetch_does_not_wait_for_another_notification() {
    for succeeded in [true, false] {
        let entry = InflightEntry::new();
        entry.complete(succeeded);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), entry.wait())
                .await
                .is_ok(),
            "a completed fetch must release readers arriving after notification"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_waits_for_admitted_prefetch_and_preserves_foreground_reads() {
    use std::future::Future;
    use std::task::Poll;

    let tmp = tempfile::tempdir().unwrap();
    let payload = Bytes::from_static(b"prefetch must finish caching verified bytes");
    let stored =
        crate::test_support::StoredPointer::new(&tmp.path().join("shared"), payload.clone()).await;
    let service = window_service(tmp.path(), &stored, CancellationToken::new());
    let key = ReadWindowKey {
        authority: None,
        file_hash: crate::blob::PointerIdentity::Crab(stored.pointer.file_hash),
        start: 0,
        end: stored.pointer.size,
    };
    let (claim, _) = ReadWindowClaim::new(&service.state.read_range_inflight, key);
    let held = claim.lock.lock().await;
    assert!(service.prefetch_read_window(
        crate::blob::FilePointer::Crab(stored.pointer.clone()),
        0,
        4
    ));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(10), service.shutdown())
            .await
            .is_err()
    );

    let first = service.shutdown();
    let second = service.shutdown();
    tokio::pin!(first, second);
    std::future::poll_fn(|context| {
        assert!(first.as_mut().poll(context).is_pending());
        assert!(second.as_mut().poll(context).is_pending());
        Poll::Ready(())
    })
    .await;
    drop(held);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(first, second);
    })
    .await
    .unwrap();

    // A completed shutdown includes the prefetch's immutable verified bytes;
    // stopping background work must not cancel a remaining foreground read.
    stored.origin.block_body_reads_for(&stored.xorb_path);
    assert_eq!(
        service
            .read_range(
                &crate::blob::FilePointer::Crab(stored.pointer.clone()),
                0,
                1024
            )
            .await
            .unwrap(),
        payload
    );
    assert!(service.state.background_tasks.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn worker_pool_starts_once_and_shutdown_releases_service_ownership() {
    let (_tmp, service) = test_service_without_pointer_reader();
    let observer = Arc::downgrade(&service);
    service.spawn_workers();
    service.spawn_workers();
    assert_eq!(
        service.state.background_tasks.len(),
        service.state.concurrency
    );
    service.shutdown().await;
    drop(service);
    assert!(observer.upgrade().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_serializes_with_worker_startup_and_rejects_late_queue_work() {
    let (_tmp, service) = test_service_without_pointer_reader();
    let barrier = Arc::new(tokio::sync::Barrier::new(9));
    let mut attempts = Vec::new();
    for _ in 0..8 {
        let service = Arc::clone(&service);
        let barrier = Arc::clone(&barrier);
        attempts.push(tokio::spawn(async move {
            barrier.wait().await;
            service.spawn_workers();
            service.spawn_workers();
        }));
    }
    barrier.wait().await;
    service.shutdown().await;
    for attempt in attempts {
        attempt.await.unwrap();
    }
    service.spawn_workers();
    service.enqueue(HydrationTask {
        path: "late".into(),
        pointer: test_pointer(),
        priority: PRIORITY_CODE,
        seq: 1,
    });
    assert_eq!(
        (service.state.background_tasks.len(), service.queue_depth()),
        (0, 0)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_rejects_unseen_prefetch_without_cancelling_foreground() {
    let tmp = tempfile::tempdir().unwrap();
    let stored = crate::test_support::StoredPointer::new(
        &tmp.path().join("shared"),
        Bytes::from_static(b"foreground remains available"),
    )
    .await;
    let cancel = CancellationToken::new();
    let service = window_service(tmp.path(), &stored, cancel.clone());
    service.shutdown().await;
    assert!(!service.prefetch_read_window(
        crate::blob::FilePointer::Crab(stored.pointer.clone()),
        0,
        4
    ));
    assert!(!cancel.is_cancelled());
    assert_eq!(
        service
            .read_range(
                &crate::blob::FilePointer::Crab(stored.pointer.clone()),
                0,
                10
            )
            .await
            .unwrap(),
        Bytes::from_static(b"foreground")
    );
}

fn window_service(
    root: &Path,
    stored: &crate::test_support::StoredPointer,
    cancel: CancellationToken,
) -> Arc<HydrationService> {
    crate::pipeline::create_hydration(
        Arc::new(ChunkCache::open(root.join("chunks"), Some(1024)).unwrap()),
        Arc::new(VerifiedSet::new(16)),
        cancel,
        Some(stored.context.store_layout.clone()),
        Some(stored.context.hydrator.clone()),
        None,
        None,
    )
    .unwrap()
}

struct WindowGrant(std::sync::atomic::AtomicBool);

#[async_trait::async_trait]
impl crab_storage::ReadAuthorization for WindowGrant {
    async fn check(&self) -> crab_storage::Result<()> {
        if self.0.load(AtomicOrdering::Relaxed) {
            return Ok(());
        }
        Err(crab_storage::StorageError::Forbidden {
            path: "mount fixture".into(),
        })
    }
}

fn window_reader(store: Store, root: &Path, prefix: &str) -> crab_read::ShardHydrator {
    let layout = StoreLayout::new(store.clone(), prefix.to_owned());
    let cache = crab_cache_store::CachingStore::new_with_local_cache(
        store,
        crab_cache_store::CacheConfig::default(),
        Arc::new(LocalCache::new(root.to_owned())),
    )
    .unwrap();
    crab_read::ReadRuntimeBuilder::new(cache, layout, 2)
        .build()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_xet_and_lfs_windows_reject_lost_authority() {
    use sha2::{Digest, Sha256};

    let root = tempfile::tempdir().unwrap();
    let payload = Bytes::from_static(b"protected mount contents");
    let stored =
        crate::test_support::StoredPointer::new(&root.path().join("native"), payload.clone()).await;
    let layout = &stored.context.store_layout;
    let lfs = crab_git::LfsPointer {
        oid: Sha256::digest(&payload).into(),
        size: payload.len() as u64,
        extensions: Vec::new(),
    };
    crab_lfs::LfsObjectStore::new(layout.store().clone(), layout.repo_prefix())
        .put(&lfs.oid, payload.clone())
        .await
        .unwrap();
    let grant = Arc::new(WindowGrant(true.into()));
    let store = layout
        .store()
        .clone()
        .with_target_identity([1; 32])
        .with_read_authorization(grant.clone(), layout.repo_prefix())
        .unwrap();
    let remote = window_reader(store, &root.path().join("authorized"), layout.repo_prefix());
    let reader = Arc::new(crab_read::PointerReader::new(
        Some(Arc::new(remote)),
        None,
        None,
    ));
    let service = window_service(root.path(), &stored, CancellationToken::new()).for_reader(reader);
    let pointers = [
        FilePointer::Crab(stored.pointer.clone()),
        FilePointer::Lfs(lfs),
    ];
    for pointer in &pointers {
        assert_eq!(service.read_range(pointer, 0, 1024).await.unwrap(), payload);
    }
    let count = stored.origin.requests().len();
    grant.0.store(false, AtomicOrdering::Relaxed);
    for pointer in &pointers {
        assert!(matches!(
            service.read_range(pointer, 0, 1024).await,
            Err(CrabError::Read(crab_read::ReadError::Storage(
                crab_storage::StorageError::ReadRejected { .. },
            )))
        ));
    }
    assert_eq!(stored.origin.requests().len(), count);
    service.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_window_rejects_a_closed_captured_view() {
    use crab_coordination::{
        read_retention::{ReadRetentionLease, RetainedReadRoot},
        read_retention_runtime::ReadRetentionSession,
    };

    let root = tempfile::tempdir().unwrap();
    let payload = Bytes::from_static(b"retained mount contents");
    let stored =
        crate::test_support::StoredPointer::new(&root.path().join("native"), payload.clone()).await;
    let layout = &stored.context.store_layout;
    let claim = ReadRetentionLease::create(
        layout.store().inner().clone(),
        layout.read_retention_claim_path("fixture"),
        RetainedReadRoot::new("a".repeat(64), 1).unwrap(),
    )
    .await
    .unwrap();
    let retention = ReadRetentionSession::default();
    let remote = stored
        .context
        .hydrator
        .as_ref()
        .clone()
        .with_read_retention(retention.capture().unwrap().retain(claim).unwrap());
    let reader = Arc::new(crab_read::PointerReader::new(
        Some(Arc::new(remote)),
        None,
        None,
    ));
    let service = window_service(root.path(), &stored, CancellationToken::new()).for_reader(reader);
    let pointer = FilePointer::Crab(stored.pointer.clone());
    assert_eq!(
        service.read_range(&pointer, 0, 1024).await.unwrap(),
        payload
    );

    retention.shutdown().await.unwrap();
    assert!(matches!(
        service.read_range(&pointer, 0, 1024).await,
        Err(CrabError::Read(crab_read::ReadError::Retention(_)))
    ));
    service.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_window_cannot_supply_a_different_captured_target() {
    let root = tempfile::tempdir().unwrap();
    let payload = Bytes::from_static(b"present only at the first target");
    let stored =
        crate::test_support::StoredPointer::new(&root.path().join("native"), payload.clone()).await;
    let layout = &stored.context.store_layout;
    let grant = Arc::new(WindowGrant(true.into()));
    let reader = |store: Store, identity, cache| {
        let store = store
            .with_target_identity([identity; 32])
            .with_read_authorization(grant.clone(), layout.repo_prefix())
            .unwrap();
        let remote = window_reader(store, &root.path().join(cache), layout.repo_prefix());
        Arc::new(crab_read::PointerReader::new(
            Some(Arc::new(remote)),
            None,
            None,
        ))
    };
    let shared = window_service(root.path(), &stored, CancellationToken::new());
    let first = shared.for_reader(reader(layout.store().clone(), 1, "first"));
    let other = shared.for_reader(reader(Store::new(Arc::new(InMemory::new())), 2, "other"));
    let pointer = FilePointer::Crab(stored.pointer.clone());
    assert_eq!(first.read_range(&pointer, 0, 1024).await.unwrap(), payload);

    assert!(other.read_range(&pointer, 0, 1024).await.is_err());
    shared.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_pointer_reads_ignore_disposable_window_files() {
    let tmp = tempfile::tempdir().unwrap();
    let payload = Bytes::from_static(b"verified pointer content");
    let stored =
        crate::test_support::StoredPointer::new(&tmp.path().join("shared"), payload.clone()).await;
    let service = window_service(tmp.path(), &stored, CancellationToken::new());
    assert_eq!(
        service
            .read_range(
                &crate::blob::FilePointer::Crab(stored.pointer.clone()),
                0,
                1024
            )
            .await
            .unwrap(),
        payload
    );
    let hash = hex_encode(&stored.pointer.file_hash);
    let stale = tmp
        .path()
        .join("windows")
        .join(&hash[..2])
        .join(hash)
        .join(format!("0-{}.bin", payload.len()));
    std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
    // Previous mounts can leave mutable window files behind. Their names
    // and lengths cannot authorize bytes for a content-addressed pointer.
    std::fs::write(&stale, vec![b'x'; payload.len()]).unwrap();
    let actual = service
        .read_range(
            &crate::blob::FilePointer::Crab(stored.pointer.clone()),
            0,
            1024,
        )
        .await;
    service.shutdown().await;
    assert_eq!(actual.unwrap(), payload);
}

#[tokio::test(flavor = "multi_thread")]
async fn disposable_window_directory_cannot_break_origin_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let payload = Bytes::from_static(b"healthy origin content");
    let stored =
        crate::test_support::StoredPointer::new(&tmp.path().join("shared"), payload.clone()).await;
    std::fs::write(tmp.path().join("windows"), b"preserve this file").unwrap();
    let service = window_service(tmp.path(), &stored, CancellationToken::new());
    let actual = service
        .read_range(
            &crate::blob::FilePointer::Crab(stored.pointer.clone()),
            0,
            1024,
        )
        .await;
    service.shutdown().await;
    assert_eq!(actual.unwrap(), payload);
    assert_eq!(
        std::fs::read(tmp.path().join("windows")).unwrap(),
        b"preserve this file"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_service_rejects_read_window_prefetch() {
    let tmp = tempfile::tempdir().unwrap();
    let stored = crate::test_support::StoredPointer::new(
        &tmp.path().join("shared"),
        Bytes::from_static(b"prefetch payload"),
    )
    .await;
    let cancel = CancellationToken::new();
    let service = window_service(tmp.path(), &stored, cancel.clone());
    cancel.cancel();
    assert!(!service.prefetch_read_window(
        crate::blob::FilePointer::Crab(stored.pointer.clone()),
        0,
        4
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn canonical_ranges_survive_unavailable_chunk_storage_and_reuse_warm_bytes() {
    use crate::test_support::StoredPointer;

    let content = Bytes::from(
        (0..READ_THROUGH_WINDOW_SIZE as usize + 17)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>(),
    );
    for evict_windows in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let stored = StoredPointer::new(&tmp.path().join("shared-cache"), content.clone()).await;
        let unavailable = tmp.path().join("unavailable");
        std::fs::write(&unavailable, b"preserve me").unwrap();
        let chunks = Arc::new(ChunkCache::open(unavailable.join("chunks"), Some(1024)).unwrap());
        let service = crate::pipeline::create_hydration(
            chunks,
            Arc::new(VerifiedSet::new(16)),
            CancellationToken::new(),
            Some(stored.context.store_layout.clone()),
            Some(stored.context.hydrator.clone()),
            None,
            None,
        )
        .unwrap();

        // Prime every chunk before disabling origin. A new window may
        // include cold chunks even when its xorb was previously fetched.
        assert_eq!(
            service
                .read_range(
                    &crate::blob::FilePointer::Crab(stored.pointer.clone()),
                    0,
                    content.len() as u32
                )
                .await
                .unwrap(),
            content
        );
        assert_eq!(stored.xorb_body_requests(), 1);
        stored.origin.block_body_reads_for(&stored.xorb_path);
        if evict_windows {
            *service.state.read_windows.lock().unwrap() =
                MemoryCache::new(MAX_READ_WINDOW_BYTES, MAX_READ_WINDOW_ENTRIES);
        }

        for (offset, size) in [
            (7, 17),
            (READ_THROUGH_WINDOW_SIZE - 4, 32),
            (0, content.len() as u32 + 7),
            (stored.pointer.size, 20),
        ] {
            let end = (offset + u64::from(size)).min(stored.pointer.size);
            let bytes = service
                .read_range(
                    &crate::blob::FilePointer::Crab(stored.pointer.clone()),
                    offset,
                    size,
                )
                .await
                .unwrap();
            assert_eq!(bytes, content.slice(offset as usize..end as usize));
        }
        assert_eq!(stored.xorb_body_requests(), 1);
        assert_eq!(std::fs::read(&unavailable).unwrap(), b"preserve me");
    }
}

#[test]
fn verified_windows_evict_least_recently_used_bytes_within_budget() {
    let key = |index| ReadWindowKey {
        authority: None,
        file_hash: crate::blob::PointerIdentity::Crab([index; 32]),
        start: 0,
        end: READ_THROUGH_WINDOW_SIZE,
    };
    let mut cache = MemoryCache::new(MAX_READ_WINDOW_BYTES, MAX_READ_WINDOW_ENTRIES);
    let payload = Bytes::from(vec![b'a'; READ_THROUGH_WINDOW_SIZE as usize]);
    for index in 0..8 {
        cache.insert(key(index), &payload);
    }
    let retained_reader = cache.get(&key(0)).unwrap();
    cache.insert(key(8), &payload);
    assert!(
        cache.retained_bytes() <= MAX_READ_WINDOW_BYTES
            && cache.get(&key(0)).is_some()
            && cache.get(&key(1)).is_none()
            && cache.get(&key(8)).is_some()
            && retained_reader == payload,
        "eviction must preserve recent windows and already admitted readers"
    );
}

#[test]
fn tiny_verified_windows_cannot_grow_entry_metadata_without_bound() {
    let mut cache = MemoryCache::new(MAX_READ_WINDOW_BYTES, MAX_READ_WINDOW_ENTRIES);
    for start in 0..MAX_READ_WINDOW_ENTRIES as u64 + 17 {
        cache.insert(
            ReadWindowKey {
                authority: None,
                file_hash: crate::blob::PointerIdentity::Crab([0; 32]),
                start,
                end: start + 1,
            },
            &Bytes::from_static(b"a"),
        );
    }
    assert!(cache.len() <= MAX_READ_WINDOW_ENTRIES);
}

#[tokio::test(flavor = "multi_thread")]
async fn store_backed_xorb_fetcher_reads_warmed_local_xorb_range() {
    let cache_dir = tempfile::tempdir().unwrap();
    let cache = Arc::new(LocalCache::new(cache_dir.path().join("cache")));
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repo".to_owned());

    let mut builder = XorbBuilder::new();
    builder
        .push(
            &Chunk::new(Bytes::from_static(b"cached range payload")),
            RunId(0),
        )
        .unwrap();
    let xorb = builder.finalize().unwrap().pop().unwrap();
    let hash = xorb.hash;
    let hash_bytes: [u8; 32] = hash.into();
    cache
        .put(&CacheKey::Xorb(hash), xorb.bytes.as_ref())
        .await
        .unwrap();

    let fetcher =
        StoreBackedXorbFetcher::with_cache(router, tokio::runtime::Handle::current(), cache);
    let data = fetcher.fetch_range(&hash_bytes, 2..7).unwrap();
    assert_eq!(data, xorb.bytes.slice(2..7).to_vec());
}

// --- classify_priority tests ---

#[test]
fn priority_explicit_read_is_zero() {
    assert_eq!(PRIORITY_EXPLICIT_READ, 0);
}

#[test]
fn priority_bootstrap_manifests() {
    assert_eq!(classify_priority("Cargo.toml"), PRIORITY_BOOTSTRAP);
    assert_eq!(classify_priority("package.json"), PRIORITY_BOOTSTRAP);
    assert_eq!(classify_priority("go.mod"), PRIORITY_BOOTSTRAP);
    assert_eq!(classify_priority("pyproject.toml"), PRIORITY_BOOTSTRAP);
    assert_eq!(classify_priority("README.md"), PRIORITY_BOOTSTRAP);
    assert_eq!(classify_priority("Makefile"), PRIORITY_BOOTSTRAP);
    assert_eq!(classify_priority(".gitignore"), PRIORITY_BOOTSTRAP);
    assert_eq!(classify_priority("LICENSE"), PRIORITY_BOOTSTRAP);
}

#[test]
fn priority_code_files() {
    assert_eq!(classify_priority("src/main.rs"), PRIORITY_CODE);
    assert_eq!(classify_priority("lib/utils.go"), PRIORITY_CODE);
    assert_eq!(classify_priority("app.py"), PRIORITY_CODE);
    assert_eq!(classify_priority("index.ts"), PRIORITY_CODE);
    assert_eq!(classify_priority("app.js"), PRIORITY_CODE);
}

#[test]
fn priority_binary_ml_files() {
    assert_eq!(classify_priority("model.safetensors"), PRIORITY_BINARY);
    assert_eq!(classify_priority("weights.gguf"), PRIORITY_BINARY);
    assert_eq!(classify_priority("data.bin"), PRIORITY_BINARY);
    assert_eq!(classify_priority("checkpoint.ckpt"), PRIORITY_BINARY);
    assert_eq!(classify_priority("model.pt"), PRIORITY_BINARY);
    assert_eq!(classify_priority("data.parquet"), PRIORITY_BINARY);
}

#[test]
fn priority_nearby_text_default() {
    assert_eq!(classify_priority("notes.txt"), PRIORITY_NEARBY);
    assert_eq!(classify_priority("data.csv"), PRIORITY_NEARBY);
    assert_eq!(classify_priority("unknown_file"), PRIORITY_NEARBY);
}

#[test]
fn priority_nested_paths() {
    assert_eq!(
        classify_priority("deep/nested/Cargo.toml"),
        PRIORITY_BOOTSTRAP
    );
    assert_eq!(classify_priority("src/lib/mod.rs"), PRIORITY_CODE);
    assert_eq!(classify_priority("models/big.safetensors"), PRIORITY_BINARY);
}

// --- HydrationTask ordering tests ---

#[test]
fn task_ordering_lower_priority_number_first() {
    let mut heap = BinaryHeap::new();

    heap.push(HydrationTask {
        path: "binary.bin".into(),
        pointer: test_pointer(),
        priority: PRIORITY_BINARY,
        seq: 1,
    });
    heap.push(HydrationTask {
        path: "main.rs".into(),
        pointer: test_pointer(),
        priority: PRIORITY_CODE,
        seq: 2,
    });
    heap.push(HydrationTask {
        path: "read.rs".into(),
        pointer: test_pointer(),
        priority: PRIORITY_EXPLICIT_READ,
        seq: 3,
    });
    heap.push(HydrationTask {
        path: "Cargo.toml".into(),
        pointer: test_pointer(),
        priority: PRIORITY_BOOTSTRAP,
        seq: 4,
    });

    let first = heap.pop().unwrap();
    assert_eq!(first.priority, PRIORITY_EXPLICIT_READ);

    let second = heap.pop().unwrap();
    assert_eq!(second.priority, PRIORITY_BOOTSTRAP);

    let third = heap.pop().unwrap();
    assert_eq!(third.priority, PRIORITY_CODE);

    let fourth = heap.pop().unwrap();
    assert_eq!(fourth.priority, PRIORITY_BINARY);
}

#[test]
fn task_ordering_fifo_within_same_priority() {
    let mut heap = BinaryHeap::new();

    heap.push(HydrationTask {
        path: "a.rs".into(),
        pointer: test_pointer(),
        priority: PRIORITY_CODE,
        seq: 1,
    });
    heap.push(HydrationTask {
        path: "b.rs".into(),
        pointer: test_pointer(),
        priority: PRIORITY_CODE,
        seq: 2,
    });
    heap.push(HydrationTask {
        path: "c.rs".into(),
        pointer: test_pointer(),
        priority: PRIORITY_CODE,
        seq: 3,
    });

    assert_eq!(heap.pop().unwrap().path, "a.rs");
    assert_eq!(heap.pop().unwrap().path, "b.rs");
    assert_eq!(heap.pop().unwrap().path, "c.rs");
}

// --- select_chunks_for_range tests ---

#[test]
fn select_chunks_single_chunk_covers_range() {
    let terms = vec![make_term(0, 1000, [0x01; 32])];
    let selected = select_chunks_for_range(&terms, 100, 500);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].0, 0); // chunk starts at file offset 0
}

#[test]
fn select_chunks_spans_multiple() {
    let terms = vec![
        make_term(0, 1000, [0x01; 32]),
        make_term(0, 1000, [0x02; 32]),
        make_term(0, 1000, [0x03; 32]),
    ];
    // Range 500..2500 spans all three chunks.
    let selected = select_chunks_for_range(&terms, 500, 2500);
    assert_eq!(selected.len(), 3);
}

#[test]
fn select_chunks_skips_non_overlapping() {
    let terms = vec![
        make_term(0, 1000, [0x01; 32]),
        make_term(0, 1000, [0x02; 32]),
        make_term(0, 1000, [0x03; 32]),
    ];
    // Range 1000..2000 only needs the second chunk.
    let selected = select_chunks_for_range(&terms, 1000, 2000);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].0, 1000);
}

#[test]
fn select_chunks_empty_range() {
    let terms = vec![make_term(0, 1000, [0x01; 32])];
    let selected = select_chunks_for_range(&terms, 500, 500);
    assert!(selected.is_empty());
}

// --- assemble_range tests ---

#[test]
fn assemble_single_chunk_partial() {
    let data = Bytes::from(vec![0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    let chunks = vec![(0u64, data)];
    let result = assemble_range(&chunks, 3, 7);
    assert_eq!(&result[..], &[3, 4, 5, 6]);
}

#[test]
fn assemble_multi_chunk() {
    let c1 = Bytes::from(vec![0u8, 1, 2, 3, 4]);
    let c2 = Bytes::from(vec![5u8, 6, 7, 8, 9]);
    let chunks = vec![(0u64, c1), (5u64, c2)];
    let result = assemble_range(&chunks, 2, 8);
    assert_eq!(&result[..], &[2, 3, 4, 5, 6, 7]);
}

#[test]
fn assemble_exact_chunk_boundaries() {
    let c1 = Bytes::from(vec![10u8, 20, 30]);
    let c2 = Bytes::from(vec![40u8, 50, 60]);
    let chunks = vec![(0u64, c1), (3u64, c2)];
    let result = assemble_range(&chunks, 0, 6);
    assert_eq!(&result[..], &[10, 20, 30, 40, 50, 60]);
}

#[test]
fn read_window_empty_for_zero_size_or_eof() {
    assert_eq!(read_window_for_range(1024, 0, 0), None);
    assert_eq!(read_window_for_range(1024, 1024, 1), None);
}

#[test]
fn read_window_aligns_to_cache_window() {
    let window = read_window_for_range(
        READ_THROUGH_WINDOW_SIZE * 3,
        READ_THROUGH_WINDOW_SIZE + 128,
        4096,
    )
    .unwrap();

    assert_eq!(window.request_start, READ_THROUGH_WINDOW_SIZE + 128);
    assert_eq!(window.request_end, READ_THROUGH_WINDOW_SIZE + 4224);
    assert_eq!(window.window_start, READ_THROUGH_WINDOW_SIZE);
    assert_eq!(window.window_end, READ_THROUGH_WINDOW_SIZE * 2);
}

#[test]
fn read_window_truncates_last_window_at_file_size() {
    let file_size = READ_THROUGH_WINDOW_SIZE + 512;
    let window = read_window_for_range(file_size, READ_THROUGH_WINDOW_SIZE + 128, 4096).unwrap();

    assert_eq!(window.request_start, READ_THROUGH_WINDOW_SIZE + 128);
    assert_eq!(window.request_end, file_size);
    assert_eq!(window.window_start, READ_THROUGH_WINDOW_SIZE);
    assert_eq!(window.window_end, file_size);
}

#[test]
fn read_window_expands_when_request_exceeds_default_window() {
    let request_size = u32::try_from(READ_THROUGH_WINDOW_SIZE + 4096).unwrap();
    let window = read_window_for_range(READ_THROUGH_WINDOW_SIZE * 3, 0, request_size).unwrap();

    assert_eq!(window.request_start, 0);
    assert_eq!(window.request_end, READ_THROUGH_WINDOW_SIZE + 4096);
    assert_eq!(window.window_start, 0);
    assert_eq!(window.window_end, READ_THROUGH_WINDOW_SIZE + 4096);
}

#[test]
fn next_read_window_advances_after_current_cache_window() {
    let window = next_read_window_for_range(READ_THROUGH_WINDOW_SIZE * 3, 128, 4096).unwrap();

    assert_eq!(window.request_start, READ_THROUGH_WINDOW_SIZE);
    assert_eq!(window.request_end, READ_THROUGH_WINDOW_SIZE + 4096);
    assert_eq!(window.window_start, READ_THROUGH_WINDOW_SIZE);
    assert_eq!(window.window_end, READ_THROUGH_WINDOW_SIZE * 2);
}

#[test]
fn next_read_window_stops_at_eof() {
    assert_eq!(
        next_read_window_for_range(
            READ_THROUGH_WINDOW_SIZE * 2,
            READ_THROUGH_WINDOW_SIZE + 128,
            4096
        ),
        None
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_window_read_releases_inflight_entry() {
    struct Gate(tokio::sync::Notify);
    #[async_trait::async_trait]
    impl crab_read::XorbAvailability for Gate {
        async fn ensure_available(
            &self,
            _path: &object_store::path::Path,
        ) -> crab_read::Result<()> {
            self.0.notify_one();
            std::future::pending().await
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut stored = crate::test_support::StoredPointer::new(
        &dir.path().join("shared"),
        Bytes::from_static(b"original"),
    )
    .await;
    let gate = Arc::new(Gate(tokio::sync::Notify::new()));
    let hydrator = stored
        .context
        .hydrator
        .as_ref()
        .clone()
        .with_availability(gate.clone());
    stored.context.hydrator = Arc::new(hydrator);
    let service = window_service(dir.path(), &stored, CancellationToken::new());
    let read_service = service.clone();
    let task = tokio::spawn(async move {
        read_service
            .read_range(
                &crate::blob::FilePointer::Crab(stored.pointer.clone()),
                0,
                8,
            )
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.0.notified())
        .await
        .unwrap();
    task.abort();
    let _ = task.await;
    service.shutdown().await;
    assert!(
        service.state.read_range_inflight.is_empty(),
        "cancelled read retained its window entry after shutdown"
    );
}

#[test]
fn hydration_read_stats_snapshot_counts_cache_and_remote_pressure() {
    let stats = HydrationReadStats::default();

    stats.record_read_range_request(4096);
    stats.record_read_range_response(1024);
    stats.record_read_window_cache_hit();
    stats.record_read_window_cache_miss();
    stats.record_read_window_inflight_wait();
    stats.record_read_window_remote_fetch(8 * 1024 * 1024);
    stats.record_read_window_prefetch_request();
    stats.record_read_window_prefetch_scheduled();
    stats.record_read_window_prefetch_skipped();
    stats.record_read_window_prefetch_error();
    stats.record_chunk_cache_hit();
    stats.record_chunk_cache_miss();
    stats.record_chunk_inflight_wait();
    stats.record_chunk_remote_fetch(65_536);

    let snapshot = stats.snapshot();
    assert_eq!(snapshot.read_range_requests, 1);
    assert_eq!(snapshot.read_range_requested_bytes, 4096);
    assert_eq!(snapshot.read_range_returned_bytes, 1024);
    assert_eq!(snapshot.read_window_cache_hits, 1);
    assert_eq!(snapshot.read_window_cache_misses, 1);
    assert_eq!(snapshot.read_window_inflight_waits, 1);
    assert_eq!(snapshot.read_window_remote_bytes, 8 * 1024 * 1024);
    assert_eq!(snapshot.read_window_prefetch_requests, 1);
    assert_eq!(snapshot.read_window_prefetch_scheduled, 1);
    assert_eq!(snapshot.read_window_prefetch_skipped, 1);
    assert_eq!(snapshot.read_window_prefetch_errors, 1);
    assert_eq!(snapshot.chunk_cache_hits, 1);
    assert_eq!(snapshot.chunk_cache_misses, 1);
    assert_eq!(snapshot.chunk_inflight_waits, 1);
    assert_eq!(snapshot.chunk_remote_bytes, 65_536);
}

#[tokio::test(flavor = "multi_thread")]
async fn prefetch_next_read_window_skips_without_pointer_reader() {
    let (_cache_dir, service) = test_service_without_pointer_reader();
    let mut pointer = test_pointer();
    pointer.size = READ_THROUGH_WINDOW_SIZE * 2;

    assert!(!service.prefetch_next_read_window(crate::blob::FilePointer::Crab(pointer), 0, 4096));

    let snapshot = service.read_stats_snapshot();
    assert_eq!(snapshot.read_window_prefetch_requests, 1);
    assert_eq!(snapshot.read_window_prefetch_scheduled, 0);
    assert_eq!(snapshot.read_window_prefetch_skipped, 1);
}

#[test]
fn read_window_prefetch_claims_each_window_once_until_failure() {
    let (_cache_dir, service) = test_service_without_pointer_reader();
    let key = ReadWindowKey {
        authority: None,
        file_hash: crate::blob::PointerIdentity::Crab([0xAB; 32]),
        start: READ_THROUGH_WINDOW_SIZE,
        end: READ_THROUGH_WINDOW_SIZE * 2,
    };

    assert!(service.claim_read_window_prefetch(key));
    assert!(!service.claim_read_window_prefetch(key));

    service.release_failed_read_window_prefetch(key);

    assert!(service.claim_read_window_prefetch(key));
}

#[test]
fn read_window_prefetch_claims_compact_when_key_set_fills() {
    let (_cache_dir, service) = test_service_without_pointer_reader();

    for i in 0..=MAX_READ_WINDOW_PREFETCH_KEYS {
        let key = ReadWindowKey {
            authority: None,
            file_hash: crate::blob::PointerIdentity::Crab([0xCD; 32]),
            start: i as u64 * READ_THROUGH_WINDOW_SIZE,
            end: (i as u64 + 1) * READ_THROUGH_WINDOW_SIZE,
        };
        assert!(service.claim_read_window_prefetch(key));
    }

    assert_eq!(service.state.read_window_prefetch_seen.len(), 1);
}

// --- helpers ---

fn test_pointer() -> Pointer {
    Pointer {
        file_hash: [0xAA; 32],
        size: 4096,
        shard_hint: None,
    }
}

fn test_service_without_pointer_reader() -> (tempfile::TempDir, Arc<HydrationService>) {
    let cache_dir = tempfile::tempdir().unwrap();
    let service = HydrationService::new(
        Arc::new(
            ChunkCache::open(cache_dir.path().join("cache/chunks"), Some(1024 * 1024)).unwrap(),
        ),
        Arc::new(VerifiedSet::new(16)),
        Arc::new(NoopFileIndexResolver),
        Arc::new(NoopShardLoader),
        Arc::new(NoopXorbFetcher),
        None,
        Some(1),
        CancellationToken::new(),
    );
    (cache_dir, service)
}

struct NoopFileIndexResolver;

impl FileIndexResolver for NoopFileIndexResolver {
    fn resolve_file_index(
        &self,
        _file_hash: &[u8; 32],
        _shard_hint: Option<&[u8; 32]>,
    ) -> Result<Option<[u8; 32]>> {
        Ok(None)
    }

    fn scan_shard_list_for_file(&self, _file_hash: &[u8; 32]) -> Result<Option<[u8; 32]>> {
        Ok(None)
    }
}

struct NoopShardLoader;

impl ShardLoader for NoopShardLoader {
    fn load_reconstruction_terms(
        &self,
        _shard_hash: &[u8; 32],
        _file_hash: &[u8; 32],
    ) -> Result<Vec<ReconstructionTerm>> {
        Ok(Vec::new())
    }
}

struct NoopXorbFetcher;

impl XorbFetcher for NoopXorbFetcher {
    fn fetch_range(&self, _xorb_hash: &[u8; 32], _range: std::ops::Range<u64>) -> Result<Vec<u8>> {
        Err(CrabError::NotFound {
            path: "noop xorb fetcher".into(),
        })
    }
}

fn make_term(xorb_offset: u64, length: u64, chunk_hash: [u8; 32]) -> ReconstructionTerm {
    ReconstructionTerm {
        xorb_hash: [0xBB; 32],
        offset: xorb_offset,
        length,
        chunk_hash,
    }
}
