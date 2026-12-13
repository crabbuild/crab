use std::sync::Arc;

use object_store::ObjectStore;
use object_store::memory::InMemory;
use tempfile::TempDir;

use super::*;
use crab_metadata::key_codec;
use crab_xet::hash::MerkleHash;
use crab_xet::xorb::format::XorbRef;

fn stub_store() -> Arc<dyn ObjectStore> {
    Arc::new(InMemory::new())
}

fn test_metadb(store: Arc<dyn ObjectStore>) -> (MetaDb, TempDir) {
    let cache_dir = TempDir::new().expect("tempdir");
    let cache_path = cache_dir.path().join("chunk-index.sqlite");
    let cfg = MetaDbConfig {
        local_chunk_index_path: cache_path,
        ..MetaDbConfig::for_repo("org/test-repo")
    };
    let metadb = MetaDb::new(store, String::from("org/test-repo"), cfg);
    (metadb, cache_dir)
}

fn hash_from_seed(seed: u64) -> MerkleHash {
    MerkleHash::from([seed, seed.wrapping_mul(31), seed.wrapping_mul(97), seed])
}

fn xorb_ref_for(xorb_seed: u64, chunk_index: u32, size: u32) -> XorbRef {
    XorbRef {
        xorb_hash: hash_from_seed(xorb_seed),
        chunk_index,
        uncompressed_size: size,
    }
}

fn committed_receipt(
    chunk_hash: MerkleHash,
    xorb_ref: XorbRef,
) -> crab_metadata::receipts::CommittedChunkReceipt {
    crab_metadata::receipts::CommittedChunkReceipt {
        schema_version: crab_metadata::receipts::RECEIPT_SCHEMA_VERSION,
        chunk_hash: chunk_hash.into(),
        xorb_hash: xorb_ref.xorb_hash.into(),
        chunk_index: xorb_ref.chunk_index,
        uncompressed_size: xorb_ref.uncompressed_size,
        origin: crab_metadata::receipts::OriginReceipt::new(
            "canonical-origin".to_owned(),
            crab_storage::canonical_global_content_path("xorbs", &xorb_ref.xorb_hash.hex())
                .to_string(),
            xorb_ref.xorb_hash.into(),
            [9; 32],
            1,
            Some("test-etag".to_owned()),
            None,
        ),
        source_repo_prefix: "org/source-repo".to_owned(),
        source_shard_hash: hash_from_seed(80_001).into(),
        committed_generation: 1,
        shard_index_hash: hash_from_seed(80_002).into(),
        gc_registry_generation: 1,
    }
}

fn committed_transaction_cost(
    entries: &[(MerkleHash, crab_metadata::receipts::CommittedChunkReceipt)],
) -> (u64, u64) {
    let mut operations = 0u64;
    let mut bytes = 0usize;
    let mut proofs = std::collections::HashSet::new();
    let mut anchors = std::collections::HashSet::new();
    for (chunk_hash, receipt) in entries {
        let source = receipt.source_anchor();
        let placement = receipt.compact_placement();
        let placement_value = placement.encode().expect("encode placement");
        operations += 2;
        bytes += key_codec::encode_committed_chunk_key(chunk_hash, &placement.placement_id()).len()
            + placement_value.len()
            + key_codec::encode_committed_chunk_head_key(chunk_hash).len()
            + placement_value.len();
        if proofs.insert(placement.origin_proof_id) {
            operations += 1;
            bytes += key_codec::encode_origin_proof_key(&placement.origin_proof_id).len()
                + serde_json::to_vec(&receipt.origin)
                    .expect("serialize origin proof")
                    .len();
        }
        if anchors.insert(placement.source_anchor_id) {
            operations += 1;
            bytes += key_codec::encode_source_anchor_key(&placement.source_anchor_id).len()
                + serde_json::to_vec(&source)
                    .expect("serialize source anchor")
                    .len();
        }
    }
    (operations, bytes as u64)
}

// --- config ---

#[test]
fn config_default_fills_in_sane_tunables() {
    let cfg = MetaDbConfig::default();
    assert_eq!(cfg.in_memory_ceiling_bytes, 1024 * 1024 * 1024);
    assert_eq!(cfg.cache_gc_grace, 3);
    assert_eq!(cfg.file_index.compaction_threshold, 4);
    assert_eq!(cfg.file_index.wal_flush_size, 4 * 1024 * 1024);
    assert_eq!(cfg.file_index.bloom_bits_per_key, 10);
    assert_eq!(
        cfg.chunk_index.wal_flush_size,
        crab_metadata::remote_index::DEFAULT_CHUNK_INDEX_L0_SST_SIZE_BYTES
    );
    assert_eq!(
        cfg.chunk_index.compaction_threshold,
        cfg.file_index.compaction_threshold
    );
    assert_eq!(
        cfg.chunk_index.bloom_bits_per_key,
        cfg.file_index.bloom_bits_per_key
    );
    assert_eq!(cfg.chunk_index_path, ".crab/chunk_index_db/");
}

#[test]
fn config_for_repo_anchors_file_index_path() {
    let cfg = MetaDbConfig::for_repo("org/my-repo");
    assert_eq!(cfg.file_index_path, "org/my-repo/file_index_db/");
    assert_eq!(cfg.chunk_index_path, ".crab/chunk_index_db/");
}

#[test]
fn config_for_repo_trims_trailing_slash() {
    let cfg = MetaDbConfig::for_repo("org/my-repo/");
    assert_eq!(cfg.file_index_path, "org/my-repo/file_index_db/");
}

// --- construct / close ---

#[tokio::test]
async fn metadb_construct_does_not_open_anything() {
    let (metadb, _cache_dir) = test_metadb(stub_store());
    assert!(metadb.file_index_db.get().is_none());
    assert!(metadb.chunk_index_db.get().is_none());
    assert!(metadb.in_memory_chunk_index.get().is_none());
    assert!(metadb.persistent_chunk_index.get().is_none());
}

#[tokio::test]
async fn metadb_close_all_is_noop_when_nothing_opened() {
    let (metadb, _cache_dir) = test_metadb(stub_store());
    metadb
        .close_all()
        .await
        .expect("close_all on fresh session");
}

#[tokio::test]
async fn metadb_file_index_lazy_opens_and_closes_cleanly() {
    let (metadb, _cache_dir) = test_metadb(stub_store());
    {
        let store = metadb.file_index().await.expect("file_index accessor");
        let missing = hash_from_seed(1);
        assert!(store.get_legacy(&missing).await.expect("get").is_none());
    }
    assert!(metadb.file_index_db.get().is_some());
    metadb.close_all().await.expect("close_all");
}

#[tokio::test]
async fn metadb_file_and_chunk_databases_share_one_bounded_cache() {
    let (metadb, _cache_dir) = test_metadb(stub_store());
    metadb.file_index().await.expect("file index");
    metadb.chunk_index().await.expect("chunk index");

    let file_db = metadb.file_index_db.get().expect("file db opened");
    let chunk_db = metadb.chunk_index_db.get().expect("chunk db opened");
    assert!(file_db.shares_cache_with(chunk_db));
    assert_eq!(metadb.db_cache_capacity_bytes(), 256 * 1024 * 1024);

    metadb.close_all().await.expect("close_all");
}

// --- commit ---

#[tokio::test]
async fn commit_empty_transaction_opens_nothing_and_returns_zero() {
    let (metadb, _cache_dir) = test_metadb(stub_store());
    let txn = metadb.new_transaction();
    let receipt = metadb.commit(txn).await.expect("empty commit");
    assert_eq!(receipt.file_ops_written, 0);
    assert_eq!(receipt.chunk_ops_written, 0);
    assert_eq!(receipt.bytes_written, 0);
    assert!(metadb.file_index_db.get().is_none());
    assert!(metadb.chunk_index_db.get().is_none());
    metadb.close_all().await.expect("close_all");
}

#[tokio::test]
async fn commit_file_only_opens_only_file_index_db() {
    let (metadb, _cache_dir) = test_metadb(stub_store());
    let file_store = metadb.file_index().await.expect("file_index");

    let mut txn = metadb.new_transaction();
    file_store.save_legacy(&mut txn, &hash_from_seed(1), &hash_from_seed(2));
    file_store.save_legacy(&mut txn, &hash_from_seed(3), &hash_from_seed(4));

    let receipt = metadb.commit(txn).await.expect("commit");
    assert_eq!(receipt.file_ops_written, 2);
    assert_eq!(receipt.chunk_ops_written, 0);
    // 2 entries × (33 + 32) bytes = 130 bytes.
    assert_eq!(receipt.bytes_written, 2 * (33 + 32));

    assert!(metadb.file_index_db.get().is_some());
    assert!(
        metadb.chunk_index_db.get().is_none(),
        "file-only commit must not open chunk_index_db"
    );

    // Round-trip.
    assert_eq!(
        file_store
            .get_legacy(&hash_from_seed(1))
            .await
            .expect("get")
            .expect("present"),
        hash_from_seed(2)
    );

    metadb.close_all().await.expect("close_all");
}

#[tokio::test]
async fn commit_chunk_only_opens_only_chunk_index_db() {
    let (metadb, _cache_dir) = test_metadb(stub_store());
    let chunk_store = metadb.chunk_index().await.expect("chunk_index");

    let entries = vec![
        (hash_from_seed(100), xorb_ref_for(1, 0, 10)),
        (hash_from_seed(101), xorb_ref_for(1, 1, 11)),
    ];
    let committed = entries
        .iter()
        .map(|(chunk_hash, xorb_ref)| (*chunk_hash, committed_receipt(*chunk_hash, *xorb_ref)))
        .collect::<Vec<_>>();
    let mut txn = metadb.new_transaction();
    chunk_store
        .save_committed_receipts(&mut txn, &committed)
        .expect("save committed receipts");

    let receipt = metadb.commit(txn).await.expect("commit");
    let (expected_ops, expected_bytes) = committed_transaction_cost(&committed);
    assert_eq!(receipt.chunk_ops_written, expected_ops);
    assert_eq!(receipt.file_ops_written, 0);
    assert_eq!(receipt.bytes_written, expected_bytes);

    assert!(metadb.chunk_index_db.get().is_some());
    assert!(
        metadb.file_index_db.get().is_none(),
        "chunk-only commit must not open file_index_db"
    );

    // Round-trip via the store's own three-tier path.
    for (hash, expected) in &entries {
        assert_eq!(chunk_store.get(hash).await.expect("get"), Some(*expected));
    }

    metadb.close_all().await.expect("close_all");
}

#[tokio::test]
async fn commit_mixed_opens_both_dbs_and_sums_bytes() {
    let (metadb, _cache_dir) = test_metadb(stub_store());
    let file_store = metadb.file_index().await.expect("file_index");
    let chunk_store = metadb.chunk_index().await.expect("chunk_index");

    let chunk_hash = hash_from_seed(10);
    let committed = committed_receipt(chunk_hash, xorb_ref_for(1, 0, 100));
    let mut txn = metadb.new_transaction();
    file_store.save_legacy(&mut txn, &hash_from_seed(1), &hash_from_seed(2));
    chunk_store
        .save_committed_receipts(&mut txn, &[(chunk_hash, committed.clone())])
        .expect("save committed chunk receipt");

    let receipt = metadb.commit(txn).await.expect("mixed commit");
    assert_eq!(receipt.file_ops_written, 1);
    let (committed_ops, committed_bytes) = committed_transaction_cost(&[(chunk_hash, committed)]);
    assert_eq!(receipt.chunk_ops_written, committed_ops);
    assert_eq!(receipt.bytes_written, (33 + 32) + committed_bytes);

    assert!(metadb.file_index_db.get().is_some());
    assert!(metadb.chunk_index_db.get().is_some());

    metadb.close_all().await.expect("close_all");
}

// --- check_cache_gc_drift ---

/// Write a raw `sys:gc_generation` value into chunk_index_db
/// bypassing the MetaDb's owned handle so the tier-drift test
/// simulates a "GC ran elsewhere" scenario cleanly.
async fn seed_remote_gc_generation(
    store: Arc<dyn ObjectStore>,
    chunk_index_path: &str,
    generation: u64,
) {
    let db = Db::open(
        store,
        ObjectPath::from(chunk_index_path),
        stores::chunk_index::DB_LABEL,
    )
    .await
    .expect("open seed");
    let mut batch = slatedb::WriteBatch::new();
    batch.put(
        key_codec::encode_system_key(key_codec::SYS_FORMAT_VERSION).as_slice(),
        METADB_FORMAT_VERSION.to_le_bytes(),
    );
    batch.put(
        key_codec::encode_system_key(key_codec::SYS_GC_GENERATION).as_slice(),
        value_codec::encode_gc_generation_value(generation).as_slice(),
    );
    db.write(batch).await.expect("seed sys:gc_generation");
    db.close().await.expect("close seed");
}

#[tokio::test]
async fn cache_gc_drift_no_drift_keeps_cache() {
    let store = stub_store();
    let (metadb, _cache_dir) = test_metadb(Arc::clone(&store));

    // Seed the remote BEFORE MetaDb opens chunk_index_db.
    // SlateDB fences the older handle on a second open at the
    // same path, so establishing the remote state up front keeps
    // the MetaDb-owned handle authoritative for the drift check
    // itself. Production callers see the same ordering: rebuild
    // or an external GC writes generations before the next
    // session opens.
    seed_remote_gc_generation(Arc::clone(&store), &metadb.config.chunk_index_path, 5).await;

    // Initialise local tiers by routing through the chunk_index
    // accessor. This also opens the remote chunk_index_db; the
    // drift check then reuses both handles via `OnceAsync`.
    let _chunk_store = metadb.chunk_index().await.expect("chunk_index");

    // Seed a canary into both local tiers so we can assert it
    // survives the drift check when no drift is observed.
    let canary = hash_from_seed(42);
    let canary_value = xorb_ref_for(100, 0, 512);
    let persistent = metadb
        .persistent_chunk_index
        .get()
        .expect("persistent slot");
    persistent
        .insert(&canary, &canary_value)
        .expect("persistent insert");
    persistent.set_cache_gc_generation(5).expect("set local");

    let outcome = metadb
        .check_cache_gc_drift()
        .await
        .expect("drift check succeeds");
    assert_eq!(
        outcome,
        CacheDriftOutcome::NoDrift {
            local_generation: 5,
            remote_generation: 5,
        }
    );

    // Cache intact.
    assert_eq!(
        persistent.get(&canary).expect("persistent get"),
        Some(canary_value)
    );
    assert_eq!(
        persistent.cache_gc_generation().expect("local generation"),
        5
    );

    metadb.close_all().await.expect("close_all");
}

#[tokio::test]
async fn cache_gc_drift_within_grace_keeps_cache() {
    // local=5, remote=7, grace=3 → 7 > 5+3 is false, no wipe.
    let store = stub_store();
    let (metadb, _cache_dir) = test_metadb(Arc::clone(&store));

    seed_remote_gc_generation(Arc::clone(&store), &metadb.config.chunk_index_path, 7).await;

    let _ = metadb.chunk_index().await.expect("chunk_index");

    let canary = hash_from_seed(7);
    let canary_value = xorb_ref_for(200, 1, 256);
    let persistent = metadb
        .persistent_chunk_index
        .get()
        .expect("persistent slot");
    persistent
        .insert(&canary, &canary_value)
        .expect("persistent insert");
    persistent.set_cache_gc_generation(5).expect("set local");

    let outcome = metadb.check_cache_gc_drift().await.expect("drift check");
    assert_eq!(
        outcome,
        CacheDriftOutcome::NoDrift {
            local_generation: 5,
            remote_generation: 7,
        }
    );
    assert_eq!(
        persistent.get(&canary).expect("persistent get"),
        Some(canary_value)
    );
    assert_eq!(
        persistent.cache_gc_generation().expect("local"),
        5,
        "local generation must not advance inside grace"
    );

    metadb.close_all().await.expect("close_all");
}

#[tokio::test]
async fn cache_gc_drift_beyond_grace_wipes_cache() {
    // local=5, remote=20, grace=3 → wipe.
    let store = stub_store();
    let (metadb, _cache_dir) = test_metadb(Arc::clone(&store));

    seed_remote_gc_generation(Arc::clone(&store), &metadb.config.chunk_index_path, 20).await;

    let _ = metadb.chunk_index().await.expect("chunk_index");

    let canary = hash_from_seed(13);
    let canary_value = xorb_ref_for(300, 0, 1024);
    let persistent = metadb
        .persistent_chunk_index
        .get()
        .expect("persistent slot");
    persistent
        .insert(&canary, &canary_value)
        .expect("persistent insert");
    persistent.set_cache_gc_generation(5).expect("set local");

    // Also seed the in-memory tier so we can assert it gets wiped too.
    {
        let memory = metadb
            .in_memory_chunk_index
            .get()
            .expect("memory slot populated");
        let mut guard = memory.lock().expect("lock");
        guard.insert(canary, canary_value);
    }

    let outcome = metadb.check_cache_gc_drift().await.expect("drift check");
    assert_eq!(
        outcome,
        CacheDriftOutcome::WipedCache {
            old_generation: 5,
            new_generation: 20,
        }
    );

    assert!(
        persistent.get(&canary).expect("persistent get").is_none(),
        "persistent tier must be wiped beyond grace"
    );
    assert_eq!(
        persistent.cache_gc_generation().expect("local generation"),
        20,
        "local generation must advance to remote"
    );
    let memory = metadb.in_memory_chunk_index.get().expect("memory slot");
    {
        let guard = memory.lock().expect("lock");
        assert!(
            guard.get(&canary).is_none(),
            "in-memory tier must be wiped beyond grace"
        );
        assert!(guard.is_empty(), "in-memory tier must be fully empty");
    }

    metadb.close_all().await.expect("close_all");
}

// --- bump_gc_generation ---

#[tokio::test]
async fn bump_gc_generation_starts_at_one_from_fresh_db() {
    let (metadb, _cache_dir) = test_metadb(stub_store());
    let first = metadb
        .bump_gc_generation()
        .await
        .expect("bump_gc_generation");
    assert_eq!(first, 1, "fresh database → first bump yields generation 1");
    metadb.close_all().await.expect("close_all");
}

#[tokio::test]
async fn bump_gc_generation_monotonic_across_calls() {
    let (metadb, _cache_dir) = test_metadb(stub_store());
    let a = metadb.bump_gc_generation().await.expect("bump 1");
    let b = metadb.bump_gc_generation().await.expect("bump 2");
    let c = metadb.bump_gc_generation().await.expect("bump 3");
    assert_eq!((a, b, c), (1, 2, 3));
    metadb.close_all().await.expect("close_all");
}

#[tokio::test]
async fn bump_gc_generation_persists_across_handle_reopen() {
    // Bumping through one MetaDb session, then observing the
    // bumped value via `check_cache_gc_drift` on a second session
    // proves the write landed durably in chunk_index_db.
    let store = stub_store();
    {
        let (metadb, _cache_dir) = test_metadb(Arc::clone(&store));
        for _ in 0..5 {
            metadb.bump_gc_generation().await.expect("bump");
        }
        metadb.close_all().await.expect("close_all");
    }

    let (metadb, _cache_dir) = test_metadb(Arc::clone(&store));
    // Seed the persistent tier with a low cursor so the drift
    // check observes the remote's higher value.
    let persistent = metadb
        .open_persistent_tier()
        .await
        .expect("persistent tier");
    persistent
        .set_cache_gc_generation(0)
        .expect("set local generation");

    let outcome = metadb.check_cache_gc_drift().await.expect("drift check");
    match outcome {
        CacheDriftOutcome::WipedCache { new_generation, .. } => {
            assert_eq!(new_generation, 5, "expected 5 persisted bumps");
        }
        CacheDriftOutcome::NoDrift {
            remote_generation, ..
        } => {
            panic!(
                "expected wipe after 5 bumps beyond grace, observed NoDrift with remote={remote_generation}"
            );
        }
    }

    metadb.close_all().await.expect("close_all");
}

// --- system_keys accessors ---

/// Write raw `sys:*` values into one of the two databases by
/// bypassing `MetaDb` entirely. Mirrors
/// [`seed_remote_gc_generation`]: callers establish the remote
/// state BEFORE the session under test lazy-opens the same path,
/// so the `MetaDb` handle stays authoritative for the reads.
async fn seed_raw_sys_values(
    store: Arc<dyn ObjectStore>,
    db_path: &str,
    db_label: &'static str,
    entries: &[(&str, Vec<u8>)],
) {
    let db = Db::open(store, ObjectPath::from(db_path), db_label)
        .await
        .expect("open seed");
    let mut batch = slatedb::WriteBatch::new();
    for (name, value) in entries {
        batch.put(
            key_codec::encode_system_key(name).as_slice(),
            value.as_slice(),
        );
    }
    db.write(batch).await.expect("seed sys:* batch");
    db.close().await.expect("close seed");
}

#[tokio::test]
async fn fresh_metadb_publishes_canonical_v1_descriptor() {
    let (metadb, _cache_dir) = test_metadb(stub_store());

    let snapshot = metadb
        .chunk_index_system_keys()
        .await
        .expect("snapshot on fresh db");

    assert_eq!(snapshot.format_version, Some(METADB_FORMAT_VERSION));
    assert_eq!(snapshot.epoch, None);
    assert_eq!(snapshot.created_at_unix_ms, None);
    assert_eq!(snapshot.gc_generation, None);

    metadb.close_all().await.expect("close_all");
}

#[tokio::test]
async fn initialized_metadb_without_v1_descriptor_fails_closed() {
    let store = stub_store();
    let (metadb, _cache_dir) = test_metadb(Arc::clone(&store));
    seed_raw_sys_values(
        Arc::clone(&store),
        &metadb.config.file_index_path,
        stores::file_index::DB_LABEL,
        &[(key_codec::SYS_EPOCH, 1u64.to_le_bytes().to_vec())],
    )
    .await;

    let error = match metadb.file_index().await {
        Ok(_) => panic!("retired descriptor-less database must fail"),
        Err(error) => error,
    };

    assert!(matches!(
        error,
        CrabError::MetaDb(MetaDbError::UnsupportedFormat { found: None, .. })
    ));
}

#[tokio::test]
async fn system_keys_roundtrip() {
    // Seed all four sys:* values, then verify the accessor
    // decodes them correctly. Run against chunk_index_db so the
    // gc_generation field is also exercised.
    let store = stub_store();
    let (metadb, _cache_dir) = test_metadb(Arc::clone(&store));

    seed_raw_sys_values(
        Arc::clone(&store),
        &metadb.config.chunk_index_path,
        stores::chunk_index::DB_LABEL,
        &[
            (key_codec::SYS_FORMAT_VERSION, 1u32.to_le_bytes().to_vec()),
            (key_codec::SYS_EPOCH, 42u64.to_le_bytes().to_vec()),
            (
                key_codec::SYS_CREATED_AT,
                123_456_789u64.to_le_bytes().to_vec(),
            ),
            (key_codec::SYS_GC_GENERATION, 7u64.to_le_bytes().to_vec()),
        ],
    )
    .await;

    let snapshot = metadb.chunk_index_system_keys().await.expect("snapshot");

    assert_eq!(snapshot.format_version, Some(1));
    assert_eq!(snapshot.epoch, Some(42));
    assert_eq!(snapshot.created_at_unix_ms, Some(123_456_789));
    assert_eq!(snapshot.gc_generation, Some(7));

    metadb.close_all().await.expect("close_all");
}

#[tokio::test]
async fn system_keys_corrupt_value_reports_corrupt_value_error() {
    // A 3-byte sys:epoch is unambiguously wrong. The accessor
    // must refuse it with MetaDbError::CorruptValue carrying the
    // database label and key name so operators can locate the
    // damage without parsing the source chain.
    let store = stub_store();
    let (metadb, _cache_dir) = test_metadb(Arc::clone(&store));

    seed_raw_sys_values(
        Arc::clone(&store),
        &metadb.config.chunk_index_path,
        stores::chunk_index::DB_LABEL,
        &[
            (
                key_codec::SYS_FORMAT_VERSION,
                METADB_FORMAT_VERSION.to_le_bytes().to_vec(),
            ),
            (key_codec::SYS_EPOCH, vec![0xAAu8, 0xBB, 0xCC]),
        ],
    )
    .await;

    let err = metadb
        .chunk_index_system_keys()
        .await
        .expect_err("3-byte epoch must fail");

    match err {
        crate::core::error::CrabError::MetaDb(crate::core::error::MetaDbError::CorruptValue {
            db,
            key,
            reason,
        }) => {
            assert_eq!(db, "chunk_index_db");
            assert!(key.contains("sys:epoch"), "key: {key}");
            assert!(
                reason.contains("got 3"),
                "reason should name the bad length: {reason}"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }

    metadb.close_all().await.expect("close_all");
}

// --- read-only mode ---

#[tokio::test]
async fn read_only_session_rejects_commit_without_opening_databases() {
    // Seed the store via a writer so the read-only reader can
    // open. Then verify that committing a populated transaction
    // against a read-only session fails fast with
    // `MetaDbError::ReadOnly` — the reader itself would not
    // accept a write either, but the MetaDb layer must surface
    // the condition with its own error rather than letting it
    // leak through from SlateDB.
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let cache_dir = TempDir::new().expect("tempdir");

    // Seed: one tiny write through a fresh writer session.
    {
        let cfg = MetaDbConfig {
            local_chunk_index_path: cache_dir.path().join("chunk-index.sqlite"),
            ..MetaDbConfig::for_repo("org/test-repo")
        };
        let seed = MetaDb::new(Arc::clone(&store), String::from("org/test-repo"), cfg);
        let file_store = seed.file_index().await.expect("seed file_index");
        let mut txn = seed.new_transaction();
        file_store.save_legacy(&mut txn, &hash_from_seed(1), &hash_from_seed(2));
        seed.commit(txn).await.expect("seed commit");
        seed.close_all().await.expect("seed close");
    }

    // Now open read-only and attempt a commit.
    let cfg = MetaDbConfig {
        local_chunk_index_path: cache_dir.path().join("chunk-index.sqlite"),
        read_only: true,
        ..MetaDbConfig::for_repo("org/test-repo")
    };
    let metadb = MetaDb::new(Arc::clone(&store), String::from("org/test-repo"), cfg);
    let file_store = metadb.file_index().await.expect("ro file_index");
    let mut txn = metadb.new_transaction();
    file_store.save_legacy(&mut txn, &hash_from_seed(7), &hash_from_seed(8));
    assert!(!txn.is_empty());

    let err = metadb.commit(txn).await.expect_err("commit must reject");
    match err {
        crate::core::error::CrabError::MetaDb(crate::core::error::MetaDbError::ReadOnly {
            op,
            ..
        }) => {
            assert_eq!(op, "commit");
        }
        other => panic!("expected MetaDbError::ReadOnly, got {other:?}"),
    }

    metadb.close_all().await.expect("close_all");
}

#[tokio::test]
async fn chunk_index_store_works_with_live_local_sqlite_handle() {
    let cache_dir = TempDir::new().expect("tempdir");
    let cache_path = cache_dir.path().join("chunk-index.sqlite");
    let _held =
        crab_metadata::persistent_chunk_index::PersistentChunkIndex::open_or_create(&cache_path)
            .expect("open sqlite");

    let cfg = MetaDbConfig {
        local_chunk_index_path: cache_path,
        ..MetaDbConfig::for_repo("org/test-repo")
    };
    let metadb = MetaDb::new(stub_store(), String::from("org/test-repo"), cfg);
    let chunk_store = metadb.chunk_index().await.expect("chunk_index");
    let chunk = hash_from_seed(21);
    let xorb_ref = xorb_ref_for(22, 3, 4096);
    let committed = committed_receipt(chunk, xorb_ref);

    let mut txn = metadb.new_transaction();
    chunk_store
        .save_committed_receipts(&mut txn, &[(chunk, committed)])
        .expect("save committed receipt");
    metadb.commit(txn).await.expect("commit chunk index");

    let got = chunk_store.get(&chunk).await.expect("get");
    assert_eq!(got, Some(xorb_ref));

    metadb.close_all().await.expect("close_all");
}

#[tokio::test]
async fn read_only_session_rejects_bump_gc_generation() {
    let store = stub_store();
    let cache_dir = TempDir::new().expect("tempdir");
    let cfg = MetaDbConfig {
        local_chunk_index_path: cache_dir.path().join("chunk-index.sqlite"),
        read_only: true,
        ..MetaDbConfig::for_repo("org/test-repo")
    };
    let metadb = MetaDb::new(store, String::from("org/test-repo"), cfg);

    let err = metadb
        .bump_gc_generation()
        .await
        .expect_err("bump_gc_generation must reject");
    match err {
        crate::core::error::CrabError::MetaDb(crate::core::error::MetaDbError::ReadOnly {
            op,
            ..
        }) => {
            assert_eq!(op, "bump_gc_generation");
        }
        other => panic!("expected MetaDbError::ReadOnly, got {other:?}"),
    }

    metadb.close_all().await.expect("close_all");
}

#[tokio::test]
async fn read_only_session_reads_entries_seeded_by_writer() {
    // Seed a file_index entry via a writer session, then open a
    // read-only session against the same store and verify the
    // entry round-trips through `FileIndexStore::get`.
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let cache_dir = TempDir::new().expect("tempdir");
    let file_hash = hash_from_seed(101);
    let shard_hash = hash_from_seed(202);

    {
        let cfg = MetaDbConfig {
            local_chunk_index_path: cache_dir.path().join("chunk-index.sqlite"),
            ..MetaDbConfig::for_repo("org/test-repo")
        };
        let metadb = MetaDb::new(Arc::clone(&store), String::from("org/test-repo"), cfg);
        let file_store = metadb.file_index().await.expect("file_index");
        let mut txn = metadb.new_transaction();
        file_store.save_legacy(&mut txn, &file_hash, &shard_hash);
        metadb.commit(txn).await.expect("commit");
        metadb.close_all().await.expect("close_all");
    }

    let cfg = MetaDbConfig {
        local_chunk_index_path: cache_dir.path().join("chunk-index.sqlite"),
        read_only: true,
        ..MetaDbConfig::for_repo("org/test-repo")
    };
    let metadb = MetaDb::new(Arc::clone(&store), String::from("org/test-repo"), cfg);
    assert!(metadb.is_read_only());
    let file_store = metadb.file_index().await.expect("file_index");
    let got = file_store.get_legacy(&file_hash).await.expect("get");
    assert_eq!(got, Some(shard_hash));

    metadb.close_all().await.expect("close_all");
}

/// Regression: the push pipeline must be able to share its
/// `PersistentChunkIndex` handle with the MetaDb session so
/// step 9b's `warm_local_shard` reuses the handle opened by
/// step 3's shard-sync instead of calling `open_or_create` a
/// second time on the same warm-tier path.
#[tokio::test]
async fn install_persistent_tier_shares_single_handle() {
    use crab_metadata::persistent_chunk_index::PersistentChunkIndex;

    let cache_dir = TempDir::new().expect("tempdir");
    let cache_path = cache_dir.path().join("chunk-index.sqlite");

    // Caller opens the handle once (mirroring push step 3).
    let shared = Arc::new(PersistentChunkIndex::open_or_create(&cache_path).expect("open first"));

    let cfg = MetaDbConfig {
        local_chunk_index_path: cache_path.clone(),
        ..MetaDbConfig::for_repo("org/test-repo")
    };
    let metadb = MetaDb::new_with_persistent_tier(
        stub_store(),
        String::from("org/test-repo"),
        cfg,
        Arc::clone(&shared),
    );

    // Asking the session for the persistent tier returns the
    // exact same Arc — no new `open_or_create` call fired.
    let got = metadb
        .open_persistent_tier()
        .await
        .expect("persistent tier");
    assert!(
        Arc::ptr_eq(&got, &shared),
        "persistent tier slot must reuse the pre-installed handle"
    );
}

/// `install_persistent_tier` on a guard that has not yet lazily
/// opened its own handle accepts the value and returns `true`.
/// A second install call returns `false` because the slot is
/// already populated (and the passed `Arc` is dropped).
#[tokio::test]
async fn install_persistent_tier_is_idempotent() {
    use crab_metadata::persistent_chunk_index::PersistentChunkIndex;

    let cache_dir = TempDir::new().expect("tempdir");
    let cache_path = cache_dir.path().join("chunk-index.sqlite");
    let shared = Arc::new(PersistentChunkIndex::open_or_create(&cache_path).expect("open"));

    let cfg = MetaDbConfig {
        local_chunk_index_path: cache_path,
        ..MetaDbConfig::for_repo("org/test-repo")
    };
    let metadb = MetaDb::new(stub_store(), String::from("org/test-repo"), cfg);

    assert!(
        metadb.install_persistent_tier(Arc::clone(&shared)),
        "first install must succeed"
    );
    assert!(
        !metadb.install_persistent_tier(Arc::clone(&shared)),
        "second install must be a no-op"
    );
}
