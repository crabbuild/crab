use std::collections::BTreeMap;

use super::*;
use bytes::Bytes;
use object_store::memory::InMemory;

pub(super) fn lookup_limits() -> FileIndexLookupLimits {
    FileIndexLookupLimits {
        max_files: 16,
        max_shard_visits: 16,
        max_shard_bytes: 1 << 20,
        max_recipe_entries: 16,
    }
}

pub(super) fn hash_from_seed(seed: u64) -> MerkleHash {
    MerkleHash::from([seed, seed.wrapping_mul(31), seed.wrapping_mul(97), seed])
}

pub(super) fn shard_with_file(file_hash: MerkleHash) -> (Vec<u8>, MerkleHash) {
    shard_with_xorb(file_hash, hash_from_seed(44))
}

pub(super) fn shard_with_xorb(
    file_hash: MerkleHash,
    xorb_hash: MerkleHash,
) -> (Vec<u8>, MerkleHash) {
    use crab_xet::shard::{
        FileDataSequenceEntry, FileDataSequenceHeader, MDBFileInfo, MDBXorbInfo, ShardWriter,
        XorbChunkSequenceEntry, XorbChunkSequenceHeader,
    };

    let chunk_hash = hash_from_seed(43);
    let xorb = Arc::new(MDBXorbInfo {
        metadata: XorbChunkSequenceHeader::new(xorb_hash, 1, 16),
        chunks: vec![XorbChunkSequenceEntry::new(chunk_hash, 16, 0)],
    });
    let file = MDBFileInfo {
        metadata: FileDataSequenceHeader::new(file_hash, 1, false, false),
        segments: vec![FileDataSequenceEntry::new(xorb_hash, 16, 0, 1)],
        verification: Vec::new(),
        metadata_ext: None,
    };
    let mut writer = ShardWriter::new();
    writer.add_xorb(xorb).unwrap();
    writer.add_file(file).unwrap();
    writer.finalize().unwrap()
}

pub(super) async fn seed_file_index(
    store: Arc<dyn ObjectStore>,
    repo_prefix: &str,
    entries: &[(MerkleHash, MerkleHash)],
) {
    let storage = crab_storage::Store::new(Arc::clone(&store));
    let router = crab_storage::StoreLayout::new(storage.clone(), repo_prefix.to_owned());
    crate::layout_descriptor::ensure_canonical_layout(&storage, &router)
        .await
        .unwrap();
    let shard_hashes: Vec<String> = entries
        .iter()
        .map(|(_, shard_hash)| shard_hash.hex())
        .collect();
    let (shard_index_hash, _, shard_write) = crate::manifests::append_shard_index(
        crate::segmented::SegmentIndex::default(),
        1,
        &shard_hashes,
    )
    .expect("build shard index");
    crate::manifest_store::upload_segmented_bulk(
        &storage,
        &router,
        &crate::manifests::BulkData {
            shard_index: shard_write,
            pack_index: crate::segmented::SegmentWrite::default(),
        },
    )
    .await
    .expect("upload shard index");
    let mut manifest = crate::manifests::Manifest::default_for_repo("refs/heads/main");
    manifest.generation = 1;
    manifest.seal_git_validation();
    manifest.shard_index_hash = shard_index_hash.clone();
    manifest.seal_git_validation();
    crate::manifest_store::create_manifest(&storage, &router, &manifest)
        .await
        .expect("create manifest");
    let shard_index_hash = MerkleHash::from_hex(&shard_index_hash).expect("index hash");
    let db = slatedb::Db::open(
        ObjectPath::from(file_index_path(repo_prefix).as_str()),
        store,
    )
    .await
    .expect("open writer");
    for (file_hash, shard_hash) in entries {
        db.put(
            crate::key_codec::encode_committed_file_key(file_hash, 1),
            crate::value_codec::encode_committed_file_record(
                &crate::value_codec::CommittedFileRecord {
                    recipe_hash: [7; 32],
                    shard_hash: *shard_hash,
                    committed_generation: 1,
                    shard_index_hash,
                },
            ),
        )
        .await
        .expect("put entry");
    }
    db.flush().await.expect("flush");
    db.close().await.expect("close writer");
}

#[tokio::test]
async fn resolve_returns_none_on_fresh_store() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let got = resolve_file_hash_to_shard(store, "org/test-repo", &hash_from_seed(1))
        .await
        .expect("lookup succeeds on empty store");
    assert!(got.is_none());
}

#[tokio::test]
async fn captured_snapshot_does_not_follow_later_manifests_or_index_rows() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let storage = crab_storage::Store::new(Arc::clone(&store));
    let router = crab_storage::StoreLayout::new(storage.clone(), "pinned/repo".to_owned());
    let old_file = hash_from_seed(1);
    let new_file = hash_from_seed(2);
    let (old_body, old_shard) = shard_with_file(old_file);
    let (new_body, new_shard) = shard_with_file(new_file);
    seed_file_index(Arc::clone(&store), "pinned/repo", &[(old_file, old_shard)]).await;
    for (hash, body) in [(old_shard, old_body), (new_shard, new_body)] {
        storage
            .put(&router.shard_path(&hash), Bytes::from(body))
            .await
            .unwrap();
    }
    let captured = crate::manifest_store::read_repository_snapshot(&storage, &router)
        .await
        .unwrap();
    let (index_hash, _, index) =
        crate::manifests::compact_shard_index(2, &[new_shard.hex()]).unwrap();
    crate::manifest_store::upload_segmented_bulk(
        &storage,
        &router,
        &crate::manifests::BulkData {
            shard_index: index,
            pack_index: Default::default(),
        },
    )
    .await
    .unwrap();
    let mut current = captured.manifest.clone();
    current.generation = 2;
    current.shard_index_hash = index_hash;
    current.seal_git_validation();
    crate::manifest_store::write_manifest_cas(&storage, &router, &current, &captured.manifest_etag)
        .await
        .unwrap();
    let db = slatedb::Db::open(
        ObjectPath::from(file_index_path("pinned/repo")),
        Arc::clone(&store),
    )
    .await
    .unwrap();
    db.put(
        crate::key_codec::encode_committed_file_key(&new_file, 2),
        crate::value_codec::encode_committed_file_record(&CommittedFileRecord {
            recipe_hash: [7; 32],
            shard_hash: new_shard,
            committed_generation: 2,
            shard_index_hash: MerkleHash::from_hex(&current.shard_index_hash).unwrap(),
        }),
    )
    .await
    .unwrap();
    db.close().await.unwrap();

    // Open after the later state is durable: only the supplied snapshot is authority.
    let pinned = FileIndexLookupSession::for_snapshot(&router, &captured, lookup_limits()).unwrap();
    let pinned_result = pinned.lookup_batch(&[old_file, new_file]).await;
    pinned.close().await.unwrap();
    let current_snapshot = crate::manifest_store::read_repository_snapshot(&storage, &router)
        .await
        .unwrap();
    let latest =
        FileIndexLookupSession::for_snapshot(&router, &current_snapshot, lookup_limits()).unwrap();
    let latest_result = latest.lookup_batch(&[old_file, new_file]).await;
    latest.close().await.unwrap();
    assert_eq!(
        (pinned_result.unwrap(), latest_result.unwrap()),
        (vec![Some(old_shard), None], vec![None, Some(new_shard)])
    );
}

#[tokio::test]
async fn snapshot_lookup_does_not_write_reader_checkpoints() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let storage = crab_storage::Store::new(Arc::clone(&store));
    let router = crab_storage::StoreLayout::new(storage.clone(), "pinned/read-only".to_owned());
    let file = hash_from_seed(1);
    let (body, shard) = shard_with_file(file);
    seed_file_index(Arc::clone(&store), "pinned/read-only", &[(file, shard)]).await;
    storage
        .put(&router.shard_path(&shard), Bytes::from(body))
        .await
        .unwrap();
    let snapshot = crate::manifest_store::read_repository_snapshot(&storage, &router)
        .await
        .unwrap();
    let before = store
        .list(None)
        .map_ok(|meta| (meta.location, (meta.e_tag, meta.size)))
        .try_collect::<BTreeMap<_, _>>()
        .await
        .unwrap();
    let session =
        FileIndexLookupSession::for_snapshot(&router, &snapshot, lookup_limits()).unwrap();
    let result = session.lookup(&file).await;
    session.close().await.unwrap();
    result.unwrap();
    let after = store
        .list(None)
        .map_ok(|meta| (meta.location, (meta.e_tag, meta.size)))
        .try_collect::<BTreeMap<_, _>>()
        .await
        .unwrap();
    assert_eq!(after, before);
}

async fn bounded_lookup_fixture() -> (
    crab_storage::StoreLayout<crab_storage::Store>,
    crate::manifest_store::RepositorySnapshot,
    MerkleHash,
    MerkleHash,
) {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let storage = crab_storage::Store::new(Arc::clone(&store));
    let router = crab_storage::StoreLayout::new(storage.clone(), "bounded/repo".to_owned());
    let file = hash_from_seed(1);
    let (body, shard) = shard_with_file(file);
    seed_file_index(store, "bounded/repo", &[(file, shard)]).await;
    storage
        .put(&router.shard_path(&shard), Bytes::from(body))
        .await
        .unwrap();
    let snapshot = crate::manifest_store::read_repository_snapshot(&storage, &router)
        .await
        .unwrap();
    (router, snapshot, file, shard)
}

#[tokio::test]
async fn excessive_inventory_and_batch_are_rejected_before_storage_reads() {
    let (router, snapshot, file, _) = bounded_lookup_fixture().await;
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = Arc::clone(&reads);
    let storage = router
        .store()
        .clone()
        .with_read_request_observer(Arc::new(move |_| {
            observed.fetch_add(1, Ordering::Relaxed);
        }));
    let router = crab_storage::StoreLayout::new(storage, router.repo_prefix().to_owned());
    let inventory_rejected = matches!(
        FileIndexLookupSession::for_snapshot(
            &router,
            &snapshot,
            FileIndexLookupLimits {
                max_shard_visits: 0,
                ..lookup_limits()
            }
        ),
        Err(MetadataError::FileLookupLimit {
            resource: "shard visits",
            ..
        })
    );
    let session = FileIndexLookupSession::for_snapshot(
        &router,
        &snapshot,
        FileIndexLookupLimits {
            max_files: 1,
            ..lookup_limits()
        },
    )
    .unwrap();
    let batch_rejected = matches!(
        session.lookup_batch(&[file, file]).await,
        Err(MetadataError::FileLookupLimit {
            resource: "file queries",
            ..
        })
    );
    assert_eq!(
        (
            inventory_rejected,
            batch_rejected,
            reads.load(Ordering::Relaxed)
        ),
        (true, true, 0)
    );
}

#[tokio::test]
async fn failed_scan_keeps_its_reservation_without_caching_absence() {
    let (router, snapshot, file, shard) = bounded_lookup_fixture().await;
    router
        .store()
        .delete(&router.shard_path(&shard))
        .await
        .unwrap();
    let session = FileIndexLookupSession::for_snapshot(
        &router,
        &snapshot,
        FileIndexLookupLimits {
            max_shard_visits: 1,
            ..lookup_limits()
        },
    )
    .unwrap();
    let first_failed = matches!(
        session.lookup(&file).await,
        Err(MetadataError::Storage {
            source: crab_storage::StorageError::NotFound { .. }
        })
    );
    let (body, _) = shard_with_file(file);
    router
        .store()
        .put(&router.shard_path(&shard), Bytes::from(body))
        .await
        .unwrap();
    let retry_rejected = matches!(
        session.lookup(&file).await,
        Err(MetadataError::FileLookupLimit {
            resource: "remaining shard visits",
            maximum: 0
        })
    );
    assert_eq!((first_failed, retry_rejected), (true, true));
}

#[tokio::test]
async fn cached_queries_reuse_results_after_visit_budget_is_spent() {
    let (router, snapshot, file, shard) = bounded_lookup_fixture().await;
    let session = FileIndexLookupSession::for_snapshot(
        &router,
        &snapshot,
        FileIndexLookupLimits {
            max_shard_visits: 1,
            ..lookup_limits()
        },
    )
    .unwrap();
    session.lookup(&file).await.unwrap();
    let cached = session.lookup(&file).await.unwrap();
    let fresh_rejected = matches!(
        session.lookup(&hash_from_seed(99)).await,
        Err(MetadataError::FileLookupLimit {
            resource: "remaining shard visits",
            ..
        })
    );
    assert_eq!((cached, fresh_rejected), (Some(shard), true));
}

#[tokio::test]
async fn cache_admission_bounds_distinct_files_across_batches() {
    let (router, snapshot, file, _) = bounded_lookup_fixture().await;
    let session = FileIndexLookupSession::for_snapshot(
        &router,
        &snapshot,
        FileIndexLookupLimits {
            max_files: 1,
            ..lookup_limits()
        },
    )
    .unwrap();
    session.lookup(&file).await.unwrap();
    assert!(matches!(
        session.lookup(&hash_from_seed(99)).await,
        Err(MetadataError::FileLookupLimit {
            resource: "uncached file queries",
            maximum: 0
        })
    ));
}

#[tokio::test]
async fn shard_body_and_recipe_limits_fail_closed() {
    let (router, snapshot, file, _) = bounded_lookup_fixture().await;
    let bytes = FileIndexLookupSession::for_snapshot(
        &router,
        &snapshot,
        FileIndexLookupLimits {
            max_shard_bytes: 1,
            ..lookup_limits()
        },
    )
    .unwrap();
    let recipe = FileIndexLookupSession::for_snapshot(
        &router,
        &snapshot,
        FileIndexLookupLimits {
            max_recipe_entries: 0,
            ..lookup_limits()
        },
    )
    .unwrap();
    assert!(matches!(
        bytes.lookup(&file).await,
        Err(MetadataError::Storage {
            source: crab_storage::StorageError::CorruptObject { .. }
        })
    ));
    assert!(matches!(
        recipe.lookup(&file).await,
        Err(MetadataError::Xet { .. })
    ));
}

#[tokio::test]
async fn cancelled_scan_keeps_its_reservation() {
    use object_store::throttle::{ThrottleConfig, ThrottledStore};
    use std::time::Duration;
    let (router, snapshot, file, _) = bounded_lookup_fixture().await;
    let store = ThrottledStore::new(
        Arc::clone(router.store().inner()),
        ThrottleConfig {
            wait_get_per_call: Duration::from_secs(60),
            ..Default::default()
        },
    );
    let router = crab_storage::StoreLayout::new(
        crab_storage::Store::new(Arc::new(store)),
        router.repo_prefix().to_owned(),
    );
    let session = FileIndexLookupSession::for_snapshot(
        &router,
        &snapshot,
        FileIndexLookupLimits {
            max_shard_visits: 1,
            ..lookup_limits()
        },
    )
    .unwrap();
    let timed_out = tokio::time::timeout(Duration::from_millis(10), session.lookup(&file))
        .await
        .is_err();
    let retry_rejected = matches!(
        session.lookup(&file).await,
        Err(MetadataError::FileLookupLimit {
            resource: "remaining shard visits",
            maximum: 0
        })
    );
    assert_eq!((timed_out, retry_rejected), (true, true));
}

#[test]
fn parser_timeout_keeps_admission_until_blocking_job_exits() {
    use std::{sync::mpsc, time::Duration};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (router, snapshot, _, _) = runtime.block_on(bounded_lookup_fixture());
    let session = FileIndexLookupSession::from_snapshot(router, &snapshot).unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let blocker = runtime.spawn_blocking(move || {
        started_tx.send(()).unwrap();
        let _ = release_rx.recv();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    runtime.block_on(async {
        let gate = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = Arc::clone(&gate).acquire_owned().await.unwrap();
        let file = hash_from_seed(1);
        let (body, hash) = shard_with_file(file);
        let job = spawn_shard_parse(
            &session.parsers,
            Bytes::from(body),
            ObjectPath::from("shard"),
            hash,
            HashSet::from([file]),
            16,
            permit,
        );
        let timed_out = tokio::time::timeout(Duration::from_millis(10), job)
            .await
            .is_err();
        let retained = gate.available_permits() == 0;
        let mut close = Box::pin(session.close());
        let close_waited = tokio::time::timeout(Duration::from_millis(10), &mut close)
            .await
            .is_err();
        release_tx.send(()).unwrap();
        let released = tokio::time::timeout(Duration::from_secs(5), gate.acquire_owned())
            .await
            .is_ok();
        tokio::time::timeout(Duration::from_secs(5), close)
            .await
            .unwrap()
            .unwrap();
        blocker.await.unwrap();
        assert_eq!(
            (timed_out, retained, close_waited, released),
            (true, true, true, true)
        );
    });
}

#[tokio::test]
async fn scan_admission_waits_before_any_origin_read() {
    use std::time::Duration;
    let (router, snapshot, file, _) = bounded_lookup_fixture().await;
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = Arc::clone(&reads);
    let store = router
        .store()
        .clone()
        .with_read_request_observer(Arc::new(move |_| {
            observed.fetch_add(1, Ordering::Relaxed);
        }));
    let router = crab_storage::StoreLayout::new(store, router.repo_prefix().to_owned());
    let session =
        FileIndexLookupSession::for_snapshot(&router, &snapshot, lookup_limits()).unwrap();
    let all = Arc::clone(&SHARD_SCANS)
        .acquire_many_owned(4)
        .await
        .unwrap();
    let timed_out = tokio::time::timeout(Duration::from_millis(10), session.lookup(&file))
        .await
        .is_err();
    drop(all);
    assert_eq!((timed_out, reads.load(Ordering::Relaxed)), (true, 0));
}

#[tokio::test]
async fn shared_lookup_close_disables_clones() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let lookup = SharedFileIndexLookup::new(store, "org/test-repo");
    let clone = lookup.clone();

    let got = lookup
        .lookup(&hash_from_seed(1))
        .await
        .expect("lookup opens session");
    assert!(got.is_none());

    lookup.close().await.expect("close");
    let err = clone
        .lookup(&hash_from_seed(2))
        .await
        .expect_err("closed clone must reject future lookups");
    assert!(matches!(err, MetadataError::Internal(_)));
}
