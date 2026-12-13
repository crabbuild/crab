use super::*;
use crab_xet::xorb::builder::{RunId, XorbBuilder};
use crab_xet::xorb::format::Chunk;

fn indexed_tasks(
    handles: Vec<tokio::task::JoinHandle<Result<()>>>,
) -> FuturesUnordered<impl Future<Output = (usize, ResolutionTaskResult)>> {
    handles
        .into_iter()
        .enumerate()
        .map(|(index, handle)| async move { (index, handle.await) })
        .collect()
}

#[tokio::test]
async fn cancellation_drains_workers_before_returning_shared_state() {
    for strict in [false, true] {
        let shared = Arc::new(());
        let worker_shared = Arc::clone(&shared);
        let (finish, waiting) = tokio::sync::oneshot::channel();
        let (observed, cancellation) = tokio::sync::oneshot::channel();
        let cancelled = tokio::spawn(async {
            observed.send(()).unwrap();
            Err(ReadError::Cancelled)
        });
        cancellation.await.unwrap();
        let pending = tokio::spawn(async move {
            waiting.await.unwrap();
            drop(worker_shared);
            Ok(())
        });
        let drain = drain_resolution_tasks(
            indexed_tasks(vec![cancelled, pending]),
            ResolutionOutcome {
                strict,
                first_error: None,
            },
        );
        tokio::pin!(drain);
        assert!(
            futures_util::poll!(&mut drain).is_pending(),
            "cancellation must wait for the worker that still owns shared state"
        );
        finish.send(()).unwrap();
        assert!(matches!(drain.await, Err(ReadError::Cancelled)));
        assert!(
            Arc::try_unwrap(shared).is_ok(),
            "all workers released ownership"
        );
    }
}

#[tokio::test]
async fn completion_order_preserves_strict_error_precedence() {
    for later_cancelled in [false, true] {
        let (release, released) = tokio::sync::oneshot::channel();
        let first = tokio::spawn(async move {
            released.await.unwrap();
            Err(ReadError::NotFound {
                path: "first input".into(),
            })
        });
        let later = tokio::spawn(async move {
            if later_cancelled {
                Err(ReadError::Cancelled)
            } else {
                Err(ReadError::NotFound {
                    path: "later input".into(),
                })
            }
        });
        let mut handles = indexed_tasks(vec![first, later]);
        let mut outcome = ResolutionOutcome {
            strict: true,
            first_error: None,
        };
        let (index, result) = handles.next().await.unwrap();
        assert_eq!(index, 1, "the later worker must finish first");
        outcome.record(index, result);
        release.send(()).unwrap();
        let error = drain_resolution_tasks(handles, outcome).await.unwrap_err();
        if later_cancelled {
            assert!(matches!(error, ReadError::Cancelled));
        } else {
            assert!(matches!(error, ReadError::NotFound { path } if path == "first input"));
        }
    }
}

#[tokio::test]
async fn strict_resolution_preserves_worker_panic_source() {
    use std::error::Error;

    let worker: tokio::task::JoinHandle<Result<()>> = tokio::spawn(async {
        panic!("resolution worker fixture");
    });
    let error = drain_resolution_tasks(
        indexed_tasks(vec![worker]),
        ResolutionOutcome {
            strict: true,
            first_error: None,
        },
    )
    .await
    .unwrap_err();
    let source = error
        .source()
        .and_then(|source| source.downcast_ref::<tokio::task::JoinError>());
    assert!(
        source.is_some_and(tokio::task::JoinError::is_panic),
        "worker panic lost its typed source"
    );
}

#[test]
fn resolver_rejects_invalid_capacity() {
    let temp = tempfile::tempdir().unwrap();
    let cache = Arc::new(LocalCache::new(temp.path().join("cache")));
    let origin = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let router = StoreLayout::new(origin.clone(), "org/repo".into());
    let store = CachingStore::new_with_local_cache(
        origin,
        crab_cache_store::CacheConfig::default(),
        Arc::clone(&cache),
    )
    .unwrap();
    for invalid in [0, Semaphore::MAX_PERMITS + 1] {
        assert!(matches!(
            TermResolver::new(store.clone(), router.clone(), Arc::clone(&cache), invalid),
            Err(ReadError::Configuration { .. })
        ));
    }
}

#[tokio::test]
async fn cancelled_batches_release_workers_waiting_for_admission() {
    let temp = tempfile::tempdir().unwrap();
    let cache = Arc::new(LocalCache::new(temp.path().join("cache")));
    let origin = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let router = StoreLayout::new(origin.clone(), "org/repo".into());
    let store = CachingStore::new_with_local_cache(
        origin,
        crab_cache_store::CacheConfig::default(),
        Arc::clone(&cache),
    )
    .unwrap();
    let resolver = TermResolver::new(store, router, cache, 1).unwrap();
    // Occupy the resolver's shared capacity without issuing metadata I/O.
    let _occupied = resolver.semaphore.acquire().await.unwrap();
    for mode in ["terms", "sequences", "strict"] {
        let cancel = CancellationToken::new();
        let owner_count = Arc::strong_count(&resolver.cache);
        let batch = async {
            let hash = MerkleHash::default();
            let files = vec![(hash, None, 0); 1_000];
            let terms = vec![(hash, None); 1_000];
            let source = ChunkSequenceSourceKind::Committed;
            match mode {
                "terms" => resolver.resolve_batch(&terms, &cancel).await.map(|_| ()),
                "sequences" => resolver
                    .resolve_sequences_batch(&files, source, &cancel)
                    .await
                    .map(|_| ()),
                _ => resolver
                    .resolve_sequences_batch_strict(&files, source, &cancel)
                    .await
                    .map(|_| ()),
            }
        };
        tokio::pin!(batch);
        assert!(futures_util::poll!(&mut batch).is_pending());
        // Each worker owns the explicit cache handle and its CachingStore clone.
        let retained = Arc::strong_count(&resolver.cache) - owner_count;
        cancel.cancel();
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), batch)
            .await
            .expect("cancelled admission must not strand batch workers");
        assert!(matches!(result, Err(ReadError::Cancelled)), "{mode}");
        assert!(
            retained <= 2,
            "{mode} retained {retained} worker owners for one permit"
        );
    }
}

#[tokio::test]
async fn dropped_batches_release_admission_waiters_without_cancelling_parent() {
    let temp = tempfile::tempdir().unwrap();
    let cache = Arc::new(LocalCache::new(temp.path().join("cache")));
    let origin = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let router = StoreLayout::new(origin.clone(), "org/repo".into());
    let store = CachingStore::new_with_local_cache(
        origin,
        crab_cache_store::CacheConfig::default(),
        Arc::clone(&cache),
    )
    .unwrap();
    let resolver = TermResolver::new(store, router, cache, 1).unwrap();
    let _occupied = resolver.semaphore.acquire().await.unwrap();
    for mode in ["terms", "sequences", "strict"] {
        let cancel = CancellationToken::new();
        let owner_count = Arc::strong_count(&resolver.cache);
        let mut batch = Box::pin(async {
            let hash = MerkleHash::default();
            let files = [(hash, None, 0)];
            let terms = [(hash, None)];
            let source = ChunkSequenceSourceKind::Committed;
            match mode {
                "terms" => resolver.resolve_batch(&terms, &cancel).await.map(|_| ()),
                "sequences" => resolver
                    .resolve_sequences_batch(&files, source, &cancel)
                    .await
                    .map(|_| ()),
                _ => resolver
                    .resolve_sequences_batch_strict(&files, source, &cancel)
                    .await
                    .map(|_| ()),
            }
        });
        assert!(futures_util::poll!(&mut batch).is_pending());
        tokio::task::yield_now().await;
        drop(batch);

        let released = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while Arc::strong_count(&resolver.cache) > owner_count {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let parent_untouched = !cancel.is_cancelled();
        // Cancel any remaining waiter before an assertion can end the test.
        cancel.cancel();
        tokio::task::yield_now().await;
        assert!(
            released.is_ok(),
            "{mode} retained an abandoned admission waiter"
        );
        assert!(parent_untouched, "{mode} cancelled the caller's token");
    }
}

fn chunk(seed: u8, size: usize) -> Chunk {
    Chunk::new(bytes::Bytes::from(vec![seed; size]))
}

#[tokio::test]
async fn downloaded_shard_survives_unavailable_disk_cache_and_remains_reusable() {
    let temp = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalCache::new(temp.path().join("cache")));
    let origin = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let router = crab_storage::StoreLayout::new(origin.clone(), "org/repo".into());
    let store = CachingStore::new_with_local_cache(
        origin.clone(),
        crab_cache_store::CacheConfig::default(),
        local.clone(),
    )
    .unwrap();
    // Replace the root only after normal composition. The verified origin
    // response must survive a failed cache publication, not just startup.
    std::fs::write(local.root(), b"retain this file").unwrap();
    let (bytes, hash) = crab_xet::shard::ShardWriter::new().finalize().unwrap();
    origin
        .put(&router.shard_path(&hash), bytes.clone().into())
        .await
        .unwrap();
    let readers = Mutex::new(HashMap::new());
    let location = ShardLocation {
        hash,
        encoded_size: None,
    };
    let first = get_or_download_shard(&local, &store, &router, &readers, location)
        .await
        .unwrap();
    assert_eq!(first.data().as_ref(), bytes);
    first.shard_info_public().unwrap();
    origin.delete(&router.shard_path(&hash)).await.unwrap();
    let second = get_or_download_shard(&local, &store, &router, &readers, location)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(std::fs::read(local.root()).unwrap(), b"retain this file");
}

#[tokio::test]
async fn fetch_xorb_chunks_repairs_corrupt_cached_range_from_origin() {
    use std::sync::Arc;

    use object_store::memory::InMemory;

    use crab_cache_store::CacheConfig;
    use crab_storage::{Store, StoreLayout};

    let cache_root = tempfile::tempdir().expect("cache root");

    let mut builder = XorbBuilder::new();
    let first = chunk(1, 1024);
    let second = chunk(2, 2048);
    builder.push(&first, RunId(0)).unwrap();
    builder.push(&second, RunId(0)).unwrap();
    let xorb = builder.finalize().unwrap().remove(0);

    let origin = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(origin.clone(), "org/repo".to_owned());
    let local = Arc::new(crab_cache::LocalCache::new(cache_root.path().join("cache")));
    let store = CachingStore::new_with_local_cache(origin, CacheConfig::default(), local).unwrap();
    let path = router.xorb_path(&xorb.hash);
    store.origin().put(&path, xorb.bytes.clone()).await.unwrap();

    let mut corrupt = xorb.bytes.to_vec();
    let last = corrupt.len() - 1;
    corrupt[last] ^= 0xFF;
    let key = crab_cache::CacheKey::Xorb(xorb.hash);
    store
        .local_cache()
        .put_unchecked_for_test(&key, &corrupt)
        .await
        .unwrap();

    let entries = fetch_xorb_chunks_from_object(&store, &router, &xorb.hash)
        .await
        .expect("corrupt cached xorb range should retry origin");

    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].chunk_hash, first.hash);
    assert_eq!(entries[0].unpacked_segment_bytes, 1024);
    assert_eq!(entries[1].chunk_hash, second.hash);
    assert_eq!(entries[1].unpacked_segment_bytes, 2048);
    assert!(
        !store.local_cache().contains(&key).await,
        "corrupt local xorb should be evicted after origin repair"
    );
}
