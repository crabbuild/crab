use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use bytes::Bytes;
use gix_pack::data::entry::Header;

use super::*;

#[test]
fn runtime_rejects_zero_admission_and_zero_enabled_negative_ttl() {
    for options in [
        RuntimeOptions {
            max_origin_concurrency: 0,
            ..RuntimeOptions::default()
        },
        RuntimeOptions {
            max_decode_concurrency: 0,
            ..RuntimeOptions::default()
        },
        RuntimeOptions {
            negative_cache_ttl: Duration::ZERO,
            ..RuntimeOptions::default()
        },
    ] {
        assert!(RemoteGitRuntime::new(options, Arc::new(NoopMetrics)).is_err());
    }
}

#[test]
fn zero_cache_bounds_are_a_supported_disabled_mode() {
    let options = RuntimeOptions {
        max_object_cache_entries: 0,
        max_object_cache_bytes: 0,
        max_negative_cache_entries: 0,
        max_negative_cache_bytes: 0,
        negative_cache_ttl: Duration::ZERO,
        ..RuntimeOptions::default()
    };
    assert!(RemoteGitRuntime::new(options, Arc::new(NoopMetrics)).is_ok());
}

#[tokio::test]
async fn blame_comparisons_preserve_direction_and_repository_scope() {
    let runtime = RemoteGitRuntime::default();
    let identity = RepositoryIdentity::new("memory", "repo", 1).unwrap();
    let other = RepositoryIdentity::new("memory", "other", 1).unwrap();
    let parent = ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let current = ObjectId::empty_tree(gix_hash::Kind::Sha1);
    let matches = Arc::new(crate::resident::Retained::new(
        vec![(0, 1)],
        runtime.resident.reserve(128).unwrap(),
    ));
    runtime
        .insert_blame_comparison(identity.clone(), parent, current, matches.clone())
        .await;
    let cached = runtime
        .cached_blame_comparison(&identity, parent, current)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&matches, &cached));
    assert!(
        runtime
            .cached_blame_comparison(&identity, current, parent)
            .await
            .is_none()
    );
    assert!(
        runtime
            .cached_blame_comparison(&other, parent, current)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn evicted_results_remain_charged_until_their_last_owner_exits() {
    let runtime = RemoteGitRuntime::with_memory(4096);
    let identity = RepositoryIdentity::new("memory", "repo", 1).unwrap();
    let parent = ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let current = ObjectId::empty_tree(gix_hash::Kind::Sha1);
    let retained = Arc::new(crate::resident::Retained::new(
        vec![(0, 0)],
        runtime.resident.reserve(1024).unwrap(),
    ));
    runtime
        .insert_blame_comparison(identity.clone(), parent, current, retained.clone())
        .await;
    assert!(matches!(
        runtime.reserve_bytes(3000).await,
        Err(Error::LimitExceeded {
            limit: "resident read bytes",
            ..
        })
    ));
    assert!(
        runtime
            .cached_blame_comparison(&identity, parent, current)
            .await
            .is_none()
    );
    assert_eq!(runtime.resident.used(), 1152);
    drop(retained);
    let bytes = runtime
        .reserve_bytes(3000)
        .await
        .unwrap()
        .bind(Bytes::from(vec![0; 3000]))
        .unwrap();
    let clone = bytes.clone();
    drop(bytes);
    assert_eq!(runtime.resident.used(), 3128);
    drop(clone);
    assert_eq!(runtime.resident.used(), 0);
}

#[tokio::test]
async fn worker_admission_evicts_cached_objects_under_pressure() {
    let runtime = RemoteGitRuntime::default();
    let identity = RepositoryIdentity::new("memory", "repo", 1).unwrap();
    let oid = ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let key = ObjectCacheKey::new(&identity, 1, oid);
    let data = runtime
        .resident
        .reserve(1024)
        .unwrap()
        .bind(Bytes::from(vec![0; 1024]))
        .unwrap();
    runtime
        .insert_object(
            key.clone(),
            Arc::new(GitObject {
                oid,
                kind: gix_object::Kind::Blob,
                data,
                chain: None,
            }),
        )
        .await;
    // Delta resolution admits its results on blocking CPU workers.
    let resident = runtime.resident.clone();
    let admitted = tokio::task::spawn_blocking(move || {
        resident
            .reserve(resident.maximum() - crate::resident::OWNER_BYTES)
            .is_ok()
    })
    .await
    .unwrap();
    assert_eq!(
        (admitted, runtime.cached_object(&key).await.is_none()),
        (true, true)
    );
}

#[tokio::test]
async fn blame_results_and_comparisons_share_one_capacity() {
    let runtime = Arc::new(
        RemoteGitRuntime::new(
            RuntimeOptions {
                max_blame_cache_entries: 1,
                ..RuntimeOptions::default()
            },
            Arc::new(NoopMetrics),
        )
        .unwrap(),
    );
    let identity = RepositoryIdentity::new("memory", "repo", 1).unwrap();
    let parent = ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let current = ObjectId::empty_tree(gix_hash::Kind::Sha1);
    let path = GitPath::new(Bytes::from_static(b"file")).unwrap();
    runtime
        .insert_blame_comparison(
            identity.clone(),
            parent,
            current,
            Arc::new(crate::resident::Retained::new(
                vec![(0, 0)],
                runtime.resident.reserve(128).unwrap(),
            )),
        )
        .await;
    let key = BlameCacheKey::Attribution {
        identity: identity.clone(),
        generation: 1,
        commit: current,
        path: path.clone(),
        semantics: BLAME_SEMANTICS,
        object_limits: crate::ObjectLimits::default(),
    };
    let usage =
        crate::budget::OperationBudget::new(crate::OperationLimits::default(), runtime.clone())
            .usage()
            .await;
    runtime
        .insert_blame(
            key.clone(),
            SharedBlame::new(
                Blame {
                    commit: current,
                    path: path.clone(),
                    ranges: Vec::new(),
                },
                runtime.resident.reserve(1024).unwrap(),
            ),
            usage,
        )
        .await;
    assert!(
        runtime
            .cached_blame_comparison(&identity, parent, current)
            .await
            .is_none()
    );
    assert_eq!(runtime.snapshot().await.blame_entries, 1);
    runtime
        .insert_blame_comparison(
            identity.clone(),
            parent,
            current,
            Arc::new(crate::resident::Retained::new(
                vec![(0, 0)],
                runtime.resident.reserve(128).unwrap(),
            )),
        )
        .await;
    assert!(runtime.cached_blame(&key).await.is_none());
    assert_eq!(runtime.snapshot().await.blame_entries, 1);
}

#[tokio::test]
async fn object_cache_isolates_provider_repository_and_placement_generation() {
    let runtime = RemoteGitRuntime::default();
    let oid = ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let object = Arc::new(GitObject {
        oid,
        kind: gix_object::Kind::Blob,
        data: Bytes::new(),
        chain: None,
    });
    let source = RepositoryIdentity::new("provider-a", "repository-a", 1).expect("source identity");
    let other_provider =
        RepositoryIdentity::new("provider-b", "repository-a", 1).expect("provider identity");
    let other_repository =
        RepositoryIdentity::new("provider-a", "repository-b", 1).expect("repository identity");
    let other_placement =
        RepositoryIdentity::new("provider-a", "repository-a", 2).expect("placement identity");
    runtime
        .insert_object(ObjectCacheKey::new(&source, 7, oid), object)
        .await;
    assert!(
        runtime
            .cached_object(&ObjectCacheKey::new(&source, 7, oid))
            .await
            .is_some()
    );
    for identity in [other_provider, other_repository, other_placement] {
        assert!(
            runtime
                .cached_object(&ObjectCacheKey::new(&identity, 7, oid))
                .await
                .is_none()
        );
    }
    assert!(
        runtime
            .cached_object(&ObjectCacheKey::new(&source, 8, oid))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn views_of_one_placement_share_pack_indexes_but_not_objects() {
    let runtime = RemoteGitRuntime::default();
    let repository = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
    let first = repository.clone().captured("first");
    let second = repository.captured("second");
    let pack_id = crab_xet::hash::compute_data_hash(b"pack");
    let oid = ObjectId::empty_blob(gix_hash::Kind::Sha1);
    runtime
        .insert_pack_index(
            PackIndexCacheKey::new(&first, pack_id),
            Arc::new(PackIndex {
                _reservation: None,
                object_ids: Vec::new(),
                pack_offsets: Vec::new(),
                crc32: Vec::new(),
                offset_order: Vec::new(),
                pack_data_end: 0,
                pack_checksum: [0; 20],
                external_delta_bases: Vec::new(),
                kinds: Default::default(),
                source_bytes: 32,
            }),
        )
        .await;
    runtime
        .insert_object(
            ObjectCacheKey::new(&first, 1, oid),
            Arc::new(GitObject {
                oid,
                kind: gix_object::Kind::Blob,
                data: Bytes::new(),
                chain: None,
            }),
        )
        .await;

    let index = PackIndexCacheKey::new(&second, pack_id);
    assert!(runtime.cached_pack_index(&index, 32).await.is_some());
    let object = ObjectCacheKey::new(&second, 1, oid);
    assert!(runtime.cached_object(&object).await.is_none());
}

#[tokio::test]
async fn disabled_object_cache_never_retains_verified_bytes() {
    let options = RuntimeOptions {
        max_object_cache_entries: 0,
        max_object_cache_bytes: 0,
        ..RuntimeOptions::default()
    };
    let runtime = RemoteGitRuntime::new(options, Arc::new(NoopMetrics)).expect("runtime");
    let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
    let oid = ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let key = ObjectCacheKey::new(&identity, 1, oid);
    runtime
        .insert_object(
            key.clone(),
            Arc::new(GitObject {
                oid,
                kind: gix_object::Kind::Blob,
                data: Bytes::new(),
                chain: None,
            }),
        )
        .await;
    assert!(runtime.cached_object(&key).await.is_none());
}

#[tokio::test]
async fn parsed_cache_does_not_bypass_a_stricter_object_limit() {
    let runtime = RemoteGitRuntime::default();
    let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
    let oid = ObjectId::empty_tree(gix_hash::Kind::Sha1);
    let key = ObjectCacheKey::new(&identity, 1, oid);
    runtime
        .insert_tree(
            key.clone(),
            Arc::new(crate::resident::Retained::new(
                Vec::new(),
                runtime.resident.reserve(128).unwrap(),
            )),
            10,
        )
        .await;

    assert!(runtime.cached_tree(&key, 9).await.is_none());
    assert!(runtime.cached_tree(&key, 10).await.is_some());
}

#[tokio::test]
async fn pack_index_cache_retains_multiple_packs_and_evicts_by_lru_order() {
    let options = RuntimeOptions {
        max_pack_index_cache_entries: 2,
        max_pack_index_cache_bytes: 4_096,
        ..RuntimeOptions::default()
    };
    let runtime = RemoteGitRuntime::new(options, Arc::new(NoopMetrics)).expect("runtime");
    let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
    let pack_ids = [
        crab_xet::hash::compute_data_hash(b"pack-one"),
        crab_xet::hash::compute_data_hash(b"pack-two"),
        crab_xet::hash::compute_data_hash(b"pack-three"),
    ];
    let keys = pack_ids.map(|pack_id| PackIndexCacheKey::new(&identity, pack_id));
    for key in keys.iter().take(2) {
        runtime
            .insert_pack_index(
                key.clone(),
                Arc::new(PackIndex {
                    _reservation: None,
                    object_ids: Vec::new(),
                    pack_offsets: Vec::new(),
                    crc32: Vec::new(),
                    offset_order: Vec::new(),
                    pack_data_end: 0,
                    pack_checksum: [0; 20],
                    external_delta_bases: Vec::new(),
                    kinds: Default::default(),
                    source_bytes: 32,
                }),
            )
            .await;
    }
    assert!(runtime.cached_pack_index(&keys[0], 32).await.is_some());
    assert!(runtime.cached_pack_index(&keys[1], 32).await.is_some());
    runtime
        .insert_pack_index(
            keys[2].clone(),
            Arc::new(PackIndex {
                _reservation: None,
                object_ids: Vec::new(),
                pack_offsets: Vec::new(),
                crc32: Vec::new(),
                offset_order: Vec::new(),
                pack_data_end: 0,
                pack_checksum: [0; 20],
                external_delta_bases: Vec::new(),
                kinds: Default::default(),
                source_bytes: 32,
            }),
        )
        .await;

    assert!(runtime.cached_pack_index(&keys[0], 32).await.is_none());
    assert!(runtime.cached_pack_index(&keys[1], 32).await.is_some());
    assert!(runtime.cached_pack_index(&keys[2], 32).await.is_some());
}

#[tokio::test]
async fn pack_index_size_singleflight_coalesces_concurrent_heads() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
    let key = PackIndexCacheKey::new(
        &identity,
        crab_xet::hash::compute_data_hash(b"pack-index-size"),
    );
    let starts = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Semaphore::new(0));
    let first_runtime = Arc::clone(&runtime);
    let first_starts = Arc::clone(&starts);
    let first_gate = Arc::clone(&gate);
    let first_key = key.clone();
    let first = tokio::spawn(async move {
        first_runtime
            .load_pack_index_size_singleflight(
                first_key,
                &CancellationToken::new(),
                &crate::budget::OperationBudget::new(
                    crate::OperationLimits::default(),
                    first_runtime.clone(),
                ),
                move |_, _| async move {
                    first_starts.fetch_add(1, Ordering::SeqCst);
                    let permit = first_gate.acquire().await.expect("size gate open");
                    permit.forget();
                    Ok(128)
                },
            )
            .await
    });
    while starts.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }

    let second_runtime = Arc::clone(&runtime);
    let second = tokio::spawn(async move {
        second_runtime
            .load_pack_index_size_singleflight(
                key,
                &CancellationToken::new(),
                &crate::budget::OperationBudget::new(
                    crate::OperationLimits::default(),
                    second_runtime.clone(),
                ),
                |_, _| async { Ok(256) },
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    gate.add_permits(1);
    assert_eq!(first.await.expect("first joins").expect("first size"), 128);
    assert_eq!(
        second.await.expect("second joins").expect("second size"),
        128
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn completed_size_flight_publishes_cache_before_retirement() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
    let key = PackIndexCacheKey::new(&identity, crab_xet::hash::compute_data_hash(b"index"));
    let cancel = CancellationToken::new();
    let first = runtime
        .load_pack_index_size_singleflight(
            key.clone(),
            &cancel,
            &crate::budget::OperationBudget::new(
                crate::OperationLimits::default(),
                runtime.clone(),
            ),
            |_, _| async { Ok(128) },
        )
        .await
        .unwrap();
    let second = runtime
        .load_pack_index_size_singleflight(
            key,
            &cancel,
            &crate::budget::OperationBudget::new(
                crate::OperationLimits::default(),
                runtime.clone(),
            ),
            |_, _| async { Ok(256) },
        )
        .await
        .unwrap();
    assert_eq!((first, second), (128, 128));
    runtime.shutdown().await;
}

#[tokio::test]
async fn retired_index_flight_reuses_only_cache_within_the_source_limit() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
    let key = PackIndexCacheKey::new(&identity, crab_xet::hash::compute_data_hash(b"index"));
    let index = Arc::new(PackIndex {
        _reservation: None,
        object_ids: Vec::new(),
        pack_offsets: Vec::new(),
        crc32: Vec::new(),
        offset_order: Vec::new(),
        pack_data_end: 0,
        pack_checksum: [0; 20],
        external_delta_bases: Vec::new(),
        kinds: Default::default(),
        source_bytes: 128,
    });
    runtime
        .insert_pack_index(key.clone(), Arc::clone(&index))
        .await;
    let cancel = CancellationToken::new();
    let reused = runtime
        .load_pack_index_singleflight(
            key.clone(),
            128,
            false,
            &cancel,
            &crate::budget::OperationBudget::new(
                crate::OperationLimits::default(),
                runtime.clone(),
            ),
            |_, _| async {
                Err(Error::InternalInvariant {
                    invariant: "cached index must not be fetched twice",
                })
            },
        )
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&index, &reused));
    let strict = runtime
        .load_pack_index_singleflight(
            key,
            64,
            false,
            &cancel,
            &crate::budget::OperationBudget::new(
                crate::OperationLimits::default(),
                runtime.clone(),
            ),
            |_, _| async {
                Err(Error::LimitExceeded {
                    limit: "pack index bytes",
                    actual: 128,
                    maximum: 64,
                })
            },
        )
        .await
        .err()
        .unwrap();
    let error = match &strict {
        Error::SharedRead { source } => source.as_ref(),
        error => error,
    };
    assert!(matches!(
        error,
        Error::LimitExceeded {
            limit: "pack index bytes",
            ..
        }
    ));
    runtime.shutdown().await;
}

#[tokio::test]
async fn negative_cache_is_generation_scoped_and_expires() {
    let options = RuntimeOptions {
        negative_cache_ttl: Duration::from_millis(1),
        ..RuntimeOptions::default()
    };
    let runtime = RemoteGitRuntime::new(options, Arc::new(NoopMetrics)).expect("runtime");
    let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
    let oid = ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let first = ObjectCacheKey::new(&identity, 1, oid);
    let next = ObjectCacheKey::new(&identity, 2, oid);
    runtime.insert_exact_miss(first.clone()).await;

    assert!(runtime.exact_miss_is_cached(&first).await);
    assert!(!runtime.exact_miss_is_cached(&next).await);
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert!(!runtime.exact_miss_is_cached(&first).await);
}

#[tokio::test]
async fn packed_singleflight_separates_incompatible_decode_limits() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
    let key = ObjectCacheKey::new(&identity, 1, ObjectId::empty_blob(gix_hash::Kind::Sha1));
    let starts = Arc::new(AtomicUsize::new(0));
    let first_starts = Arc::clone(&starts);
    let first_cancellation = CancellationToken::new();
    let first_budget =
        crate::budget::OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let first = runtime.read_packed_singleflight(
        key.clone(),
        1,
        1,
        &first_cancellation,
        &first_budget,
        move |_, _| async move {
            first_starts.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            Ok(PackedEntry {
                header: Header::Blob,
                inflated: Bytes::new(),
                chain: None,
            })
        },
    );
    let second_starts = Arc::clone(&starts);
    let second_cancellation = CancellationToken::new();
    let second_budget =
        crate::budget::OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let second = runtime.read_packed_singleflight(
        key,
        2,
        2,
        &second_cancellation,
        &second_budget,
        move |_, _| async move {
            second_starts.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            Ok(PackedEntry {
                header: Header::Blob,
                inflated: Bytes::new(),
                chain: None,
            })
        },
    );

    let (first, second) = tokio::join!(first, second);
    assert!(first.is_ok());
    assert!(second.is_ok());
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    runtime.shutdown().await;
}

#[tokio::test]
async fn distinct_object_flights_wait_at_the_configured_admission_bound() {
    let options = RuntimeOptions {
        max_object_flights: 1,
        ..RuntimeOptions::default()
    };
    let runtime =
        Arc::new(RemoteGitRuntime::new(options, Arc::new(NoopMetrics)).expect("bounded runtime"));
    let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
    let first_key = ObjectCacheKey::new(&identity, 1, ObjectId::empty_blob(gix_hash::Kind::Sha1));
    let second_key = ObjectCacheKey::new(&identity, 1, ObjectId::empty_tree(gix_hash::Kind::Sha1));
    let started = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Semaphore::new(0));
    let first_runtime = Arc::clone(&runtime);
    let first_started = Arc::clone(&started);
    let first_gate = Arc::clone(&gate);
    let first = tokio::spawn(async move {
        first_runtime
            .read_packed_singleflight(
                first_key,
                1,
                1,
                &CancellationToken::new(),
                &crate::budget::OperationBudget::new(
                    crate::OperationLimits::default(),
                    first_runtime.clone(),
                ),
                move |_, _| async move {
                    first_started.fetch_add(1, Ordering::SeqCst);
                    let permit = first_gate.acquire().await.expect("gate open");
                    permit.forget();
                    Ok(PackedEntry {
                        header: Header::Blob,
                        inflated: Bytes::new(),
                        chain: None,
                    })
                },
            )
            .await
    });
    while started.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    let second_runtime = Arc::clone(&runtime);
    let second_started = Arc::clone(&started);
    let second = tokio::spawn(async move {
        second_runtime
            .read_packed_singleflight(
                second_key,
                1,
                1,
                &CancellationToken::new(),
                &crate::budget::OperationBudget::new(
                    crate::OperationLimits::default(),
                    second_runtime.clone(),
                ),
                move |_, _| async move {
                    second_started.fetch_add(1, Ordering::SeqCst);
                    Ok(PackedEntry {
                        header: Header::Tree,
                        inflated: Bytes::new(),
                        chain: None,
                    })
                },
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(started.load(Ordering::SeqCst), 1);
    gate.add_permits(1);
    assert!(first.await.expect("first joins").is_ok());
    assert!(second.await.expect("second joins").is_ok());
    assert_eq!(started.load(Ordering::SeqCst), 2);
    runtime.shutdown().await;
}

#[tokio::test]
async fn shutdown_cancels_and_joins_tracked_blocking_work() {
    let runtime = RemoteGitRuntime::default();
    let cancellation = runtime.background_cancellation();
    let finished = Arc::new(AtomicBool::new(false));
    let worker_finished = Arc::clone(&finished);
    let (entered_sender, entered_receiver) = tokio::sync::oneshot::channel();
    let worker = runtime.spawn_blocking(move || {
        let _ = entered_sender.send(());
        while !cancellation.is_cancelled() {
            std::thread::yield_now();
        }
        worker_finished.store(true, Ordering::SeqCst);
    });
    entered_receiver.await.expect("worker starts");

    tokio::time::timeout(Duration::from_secs(1), runtime.shutdown())
        .await
        .expect("shutdown joins blocking work");
    assert!(finished.load(Ordering::SeqCst));
    worker.await.expect("blocking worker joins without panic");
}

#[tokio::test]
async fn only_large_work_moves_to_another_thread() {
    let runtime = RemoteGitRuntime::default();
    let cancel = CancellationToken::new();
    let caller = std::thread::current().id();
    for (bytes, stays) in [(INLINE_BYTES - 1, true), (INLINE_BYTES, false)] {
        let worker = runtime
            .run_sized(bytes, &cancel, || Ok(std::thread::current().id()))
            .await
            .unwrap();
        assert_eq!(worker == caller, stays, "{bytes} bytes");
    }
}
