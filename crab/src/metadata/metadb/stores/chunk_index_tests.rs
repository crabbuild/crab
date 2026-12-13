use std::sync::Arc;

use object_store::ObjectStore;
use object_store::memory::InMemory;
use object_store::path::Path as ObjectPath;
use tempfile::TempDir;

use super::*;
use crate::core::metrics::Metrics;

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

fn committed_receipt(chunk_hash: MerkleHash, xorb_ref: XorbRef) -> CommittedChunkReceipt {
    let mut receipt = CommittedChunkReceipt {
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
            1024,
            Some("etag".to_owned()),
            None,
        ),
        source_repo_prefix: "org/repo".to_owned(),
        source_shard_hash: hash_from_seed(88_001).into(),
        committed_generation: 1,
        shard_index_hash: hash_from_seed(88_002).into(),
        gc_registry_generation: 1,
    };
    // Thousands of fixture receipts must share one proof across second boundaries.
    receipt.origin.proven_at_unix_secs = 1;
    receipt
}

struct TestCtx {
    store: ChunkIndexStore,
    db: Arc<Db>,
    memory: Arc<Mutex<ChunkIndex>>,
    persistent: Arc<PersistentChunkIndex>,
    // Kept so the cache tempdir lives for the test.
    _cache_dir: TempDir,
}

async fn new_ctx() -> TestCtx {
    let cache_dir = TempDir::new().expect("tempdir");
    let cache_path = cache_dir.path().join("chunk-index.sqlite");
    let persistent =
        Arc::new(PersistentChunkIndex::open_or_create(&cache_path).expect("open sqlite"));
    let memory = Arc::new(Mutex::new(ChunkIndex::new()));
    let backing: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let db = Arc::new(
        Db::open(backing, ObjectPath::from(".crab/chunk_index_db/"), DB_LABEL)
            .await
            .expect("open chunk_index_db"),
    );
    let store = ChunkIndexStore::new(
        Arc::clone(&db),
        Arc::clone(&memory),
        Arc::clone(&persistent),
    );
    TestCtx {
        store,
        db,
        memory,
        persistent,
        _cache_dir: cache_dir,
    }
}

async fn new_ctx_without_persistent() -> TestCtx {
    let cache_dir = TempDir::new().expect("tempdir");
    let cache_path = cache_dir.path().join("unused-chunk-index.sqlite");
    let persistent =
        Arc::new(PersistentChunkIndex::open_or_create(&cache_path).expect("open sqlite"));
    let memory = Arc::new(Mutex::new(ChunkIndex::new()));
    let backing: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let db = Arc::new(
        Db::open(backing, ObjectPath::from(".crab/chunk_index_db/"), DB_LABEL)
            .await
            .expect("open chunk_index_db"),
    );
    let store =
        ChunkIndexStore::new_with_optional_persistent(Arc::clone(&db), Arc::clone(&memory), None);
    TestCtx {
        store,
        db,
        memory,
        persistent,
        _cache_dir: cache_dir,
    }
}

async fn new_ctx_with_metrics() -> (TestCtx, Arc<Metrics>) {
    let cache_dir = TempDir::new().expect("tempdir");
    let cache_path = cache_dir.path().join("chunk-index.sqlite");
    let persistent =
        Arc::new(PersistentChunkIndex::open_or_create(&cache_path).expect("open sqlite"));
    let memory = Arc::new(Mutex::new(ChunkIndex::new()));
    let backing: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let metrics = Arc::new(Metrics::new());
    let db = Arc::new(
        Db::open_with_metrics(
            backing,
            ObjectPath::from(".crab/chunk_index_db/"),
            DB_LABEL,
            Arc::clone(&metrics),
        )
        .await
        .expect("open chunk_index_db"),
    );
    let store = ChunkIndexStore::new(
        Arc::clone(&db),
        Arc::clone(&memory),
        Arc::clone(&persistent),
    )
    .with_metrics(Arc::clone(&metrics));
    (
        TestCtx {
            store,
            db,
            memory,
            persistent,
            _cache_dir: cache_dir,
        },
        metrics,
    )
}

/// Seed a chunk-index entry directly into the remote `chunk_index_db`
/// via a raw WriteBatch. Used to simulate the "another client wrote
/// this" scenario for three-tier fall-through tests.
async fn seed_remote(db: &Db, chunk_hash: &MerkleHash, xorb_ref: &XorbRef) {
    let receipt = committed_receipt(*chunk_hash, *xorb_ref);
    let mut batch = slatedb::WriteBatch::new();
    put_receipt(&mut batch, chunk_hash, &receipt);
    db.write(batch).await.expect("seed remote");
}

fn put_receipt(
    batch: &mut slatedb::WriteBatch,
    chunk_hash: &MerkleHash,
    receipt: &CommittedChunkReceipt,
) {
    let source = receipt.source_anchor();
    let placement = receipt.compact_placement();
    batch.put(
        encode_origin_proof_key(&placement.origin_proof_id).as_slice(),
        serde_json::to_vec(&receipt.origin).expect("serialize origin proof"),
    );
    batch.put(
        encode_source_anchor_key(&placement.source_anchor_id).as_slice(),
        serde_json::to_vec(&source).expect("serialize source anchor"),
    );
    batch.put(
        encode_committed_chunk_key(chunk_hash, &placement.placement_id()).as_slice(),
        placement.encode().expect("serialize placement"),
    );
    batch.put(
        encode_committed_chunk_head_key(chunk_hash).as_slice(),
        placement.encode().expect("serialize placement head"),
    );
}

// --- three-tier get tests ---

#[tokio::test]
async fn chunk_index_get_returns_none_when_nothing_present() {
    let ctx = new_ctx().await;
    let got = ctx.store.get(&hash_from_seed(1)).await.expect("get");
    assert!(got.is_none());
    ctx.db.close().await.expect("close");
}

#[tokio::test]
async fn chunk_index_get_hits_in_memory_first_without_remote_io() {
    let ctx = new_ctx().await;
    let chunk = hash_from_seed(2);
    let value = xorb_ref_for(100, 0, 1024);

    // Seed ONLY the in-memory tier.
    {
        let mut guard = ctx.memory.lock().expect("lock");
        guard.insert(chunk, value);
    }

    let got = ctx.store.get(&chunk).await.expect("get");
    assert_eq!(got, Some(value));

    // Remote must not have been populated and must not contain
    // the entry.
    let raw = ctx.db.get(&encode_content_key(&chunk)).await.expect("raw");
    assert!(raw.is_none(), "tier-1 hit must not touch remote");

    ctx.db.close().await.expect("close");
}

#[tokio::test]
async fn chunk_index_get_falls_through_to_persistent_and_warms_memory() {
    let ctx = new_ctx().await;
    let chunk = hash_from_seed(3);
    let value = xorb_ref_for(200, 1, 4096);

    ctx.persistent
        .insert(&chunk, &value)
        .expect("persistent insert");

    let got = ctx.store.get(&chunk).await.expect("get");
    assert_eq!(got, Some(value));

    // In-memory tier is now warm.
    {
        let guard = ctx.memory.lock().expect("lock");
        assert_eq!(guard.get(&chunk).copied(), Some(value));
    }

    // Remote still empty.
    let raw = ctx.db.get(&encode_content_key(&chunk)).await.expect("raw");
    assert!(raw.is_none(), "persistent hit must not touch remote");

    ctx.db.close().await.expect("close");
}

#[tokio::test]
async fn chunk_index_get_falls_through_to_remote_and_warms_both_local_tiers() {
    let ctx = new_ctx().await;
    let chunk = hash_from_seed(4);
    let value = xorb_ref_for(300, 7, 16_384);

    seed_remote(&ctx.db, &chunk, &value).await;

    let got = ctx.store.get(&chunk).await.expect("get");
    assert_eq!(got, Some(value));

    // Both local tiers must now be warm.
    assert_eq!(
        ctx.persistent.get(&chunk).expect("persistent get"),
        Some(value),
        "persistent tier must be warmed by remote hit"
    );
    {
        let guard = ctx.memory.lock().expect("lock");
        assert_eq!(
            guard.get(&chunk).copied(),
            Some(value),
            "in-memory tier must be warmed by remote hit"
        );
    }

    ctx.db.close().await.expect("close");
}

#[tokio::test]
async fn chunk_index_get_uses_remote_when_persistent_tier_is_unavailable() {
    let ctx = new_ctx_without_persistent().await;
    let chunk = hash_from_seed(40);
    let value = xorb_ref_for(304, 11, 8192);

    seed_remote(&ctx.db, &chunk, &value).await;

    let got = ctx.store.get(&chunk).await.expect("get");
    assert_eq!(got, Some(value));

    {
        let guard = ctx.memory.lock().expect("lock");
        assert_eq!(
            guard.get(&chunk).copied(),
            Some(value),
            "remote hit must still warm memory without persistent tier"
        );
    }
    assert_eq!(
        ctx.persistent.get(&chunk).expect("persistent get"),
        None,
        "unattached persistent tier must not be mutated"
    );

    ctx.db.close().await.expect("close");
}

#[tokio::test]
async fn exact_committed_candidate_survives_head_replacement() {
    let ctx = new_ctx().await;
    let chunk = hash_from_seed(41);
    let xorb_ref = xorb_ref_for(305, 12, 8192);
    let first = committed_receipt(chunk, xorb_ref);
    let mut second = committed_receipt(chunk, xorb_ref);
    second.origin.etag = Some("newer-etag".to_owned());
    second.source_repo_prefix = "org/newer-repo".to_owned();
    second.committed_generation = 2;

    let mut batch = slatedb::WriteBatch::new();
    put_receipt(&mut batch, &chunk, &first);
    ctx.db.write(batch).await.expect("seed first receipt");
    let mut batch = slatedb::WriteBatch::new();
    put_receipt(&mut batch, &chunk, &second);
    ctx.db.write(batch).await.expect("replace receipt head");

    let first_placement = first.compact_placement();
    let exact = ctx
        .store
        .get_committed_candidates_by_id_batch(&[(chunk, first_placement.placement_id())])
        .await
        .expect("load exact receipt");
    assert_eq!(exact.placements.get(&chunk), Some(&first_placement));
    assert!(
        exact
            .origin_proofs
            .contains_key(&first_placement.origin_proof_id)
    );
    assert!(
        exact
            .source_anchors
            .contains_key(&first_placement.source_anchor_id)
    );

    ctx.db.close().await.expect("close");
}

// --- get_batch ---

#[tokio::test]
async fn chunk_index_get_batch_preserves_order_across_tiers() {
    let ctx = new_ctx().await;

    // Six slots:
    //   idx 0: miss everywhere
    //   idx 1: in-memory hit
    //   idx 2: persistent hit
    //   idx 3: remote hit
    //   idx 4: miss everywhere
    //   idx 5: remote hit
    let miss_a = hash_from_seed(10);
    let mem_hit = hash_from_seed(11);
    let persist_hit = hash_from_seed(12);
    let remote_hit_a = hash_from_seed(13);
    let miss_b = hash_from_seed(14);
    let remote_hit_b = hash_from_seed(15);

    let v_mem = xorb_ref_for(10, 0, 1);
    let v_persist = xorb_ref_for(20, 1, 2);
    let v_remote_a = xorb_ref_for(30, 2, 3);
    let v_remote_b = xorb_ref_for(40, 3, 4);

    {
        let mut guard = ctx.memory.lock().expect("lock");
        guard.insert(mem_hit, v_mem);
    }
    ctx.persistent
        .insert(&persist_hit, &v_persist)
        .expect("persistent insert");
    seed_remote(&ctx.db, &remote_hit_a, &v_remote_a).await;
    seed_remote(&ctx.db, &remote_hit_b, &v_remote_b).await;

    let query = vec![
        miss_a,
        mem_hit,
        persist_hit,
        remote_hit_a,
        miss_b,
        remote_hit_b,
    ];
    let got = ctx.store.get_batch(&query).await.expect("batch");

    assert_eq!(got.len(), query.len());
    assert_eq!(got[0], None, "miss");
    assert_eq!(got[1], Some(v_mem), "in-memory hit");
    assert_eq!(got[2], Some(v_persist), "persistent hit");
    assert_eq!(got[3], Some(v_remote_a), "remote hit");
    assert_eq!(got[4], None, "miss");
    assert_eq!(got[5], Some(v_remote_b), "remote hit");
    assert_eq!(
        ctx.persistent
            .get(&remote_hit_a)
            .expect("persistent remote hit a"),
        Some(v_remote_a)
    );
    assert_eq!(
        ctx.persistent
            .get(&remote_hit_b)
            .expect("persistent remote hit b"),
        Some(v_remote_b)
    );

    ctx.db.close().await.expect("close");
}

#[tokio::test]
async fn chunk_index_get_batch_uses_remote_when_persistent_tier_is_unavailable() {
    let ctx = new_ctx_without_persistent().await;
    let miss = hash_from_seed(50);
    let remote = hash_from_seed(51);
    let value = xorb_ref_for(351, 3, 4096);
    seed_remote(&ctx.db, &remote, &value).await;

    let got = ctx
        .store
        .get_batch(&[miss, remote])
        .await
        .expect("get_batch");

    assert_eq!(got, vec![None, Some(value)]);
    {
        let guard = ctx.memory.lock().expect("lock");
        assert_eq!(guard.get(&remote).copied(), Some(value));
    }
    assert_eq!(ctx.persistent.get(&remote).expect("persistent get"), None);

    ctx.db.close().await.expect("close");
}

#[tokio::test]
async fn expired_lookup_preserves_persistent_hits() {
    let ctx = new_ctx().await;
    let local_hash = hash_from_seed(70_000);
    let local_ref = xorb_ref_for(80_000, 7, 8192);
    ctx.persistent
        .insert(&local_hash, &local_ref)
        .expect("persistent insert");
    let mut query = (0..257u64)
        .map(|index| hash_from_seed(90_000 + index))
        .collect::<Vec<_>>();
    query.push(local_hash);

    let (placements, candidates, skipped_remote) = ctx
        .store
        .get_batch_with_candidates_until(&query, tokio::time::Instant::now())
        .await
        .expect("bounded lookup");

    assert_eq!(placements.last(), Some(&Some(local_ref)));
    assert!(candidates.placements.is_empty());
    assert_eq!(skipped_remote, 257);
    ctx.db.close().await.expect("close");
}

#[tokio::test]
async fn remote_page_failure_preserves_completed_proofs_and_local_hits() {
    let ctx = new_ctx().await;
    let mut query = (0..=GET_BATCH_TIER_CHUNK_LIMIT as u64)
        .map(|index| hash_from_seed(200_000 + index))
        .collect::<Vec<_>>();
    let remote_ref = xorb_ref_for(210_000, 0, 4096);
    seed_remote(&ctx.db, &query[0], &remote_ref).await;
    let mut corrupt = slatedb::WriteBatch::new();
    corrupt.put(
        encode_committed_chunk_head_key(query.last().unwrap()).as_slice(),
        b"invalid".as_slice(),
    );
    ctx.db
        .write(corrupt)
        .await
        .expect("seed corrupt second page");
    let local_hash = hash_from_seed(220_000);
    let local_ref = xorb_ref_for(230_000, 0, 4096);
    ctx.persistent
        .insert(&local_hash, &local_ref)
        .expect("local hit");
    query.push(local_hash);
    let (placements, candidates, skipped) = ctx
        .store
        .get_batch_with_candidates_until(
            &query,
            tokio::time::Instant::now() + std::time::Duration::from_secs(60),
        )
        .await
        .expect("partial lookup");
    assert_eq!(placements[0], Some(remote_ref));
    assert_eq!(placements.last(), Some(&Some(local_ref)));
    assert_eq!(candidates.placements.len(), 1);
    assert_eq!(skipped, 1);
    ctx.db.close().await.expect("close");
}

#[tokio::test]
async fn remote_candidate_batch_deduplicates_shared_proof_records() {
    let ctx = new_ctx_without_persistent().await;
    let xorb_hash = hash_from_seed(120_000);
    let entries = (0..128_u64)
        .map(|index| {
            let chunk_hash = hash_from_seed(121_000 + index);
            let xorb_ref = XorbRef {
                xorb_hash,
                chunk_index: index as u32,
                uncompressed_size: 4096,
            };
            (chunk_hash, committed_receipt(chunk_hash, xorb_ref))
        })
        .collect::<Vec<_>>();
    let query = entries
        .iter()
        .map(|(chunk_hash, _)| *chunk_hash)
        .collect::<Vec<_>>();
    let mut txn = Transaction::new();
    ctx.store
        .save_committed_receipts(&mut txn, &entries)
        .expect("save receipts");
    let (_, batch) = crate::metadata::metadb::transaction::into_per_db_batches(txn);
    ctx.db.write(batch).await.expect("write receipts");

    let (_, candidates, skipped) = ctx
        .store
        .get_batch_with_candidates_until(
            &query,
            tokio::time::Instant::now() + std::time::Duration::from_secs(60),
        )
        .await
        .expect("candidate batch");

    assert_eq!(skipped, 0);
    assert_eq!(candidates.placements.len(), query.len());
    assert_eq!(candidates.origin_proofs.len(), 1);
    assert_eq!(candidates.source_anchors.len(), 1);
    ctx.db.close().await.expect("close");
}

#[tokio::test]
async fn committed_candidate_batches_page_large_queries() {
    let ctx = new_ctx_without_persistent().await;
    let xorb_hash = hash_from_seed(130_000);
    let entries = (0..=GET_BATCH_TIER_CHUNK_LIMIT as u64)
        .map(|index| {
            let chunk_hash = hash_from_seed(131_000 + index);
            let xorb_ref = XorbRef {
                xorb_hash,
                chunk_index: index as u32,
                uncompressed_size: 4096,
            };
            (chunk_hash, committed_receipt(chunk_hash, xorb_ref))
        })
        .collect::<Vec<_>>();
    let mut txn = Transaction::new();
    ctx.store
        .save_committed_receipts(&mut txn, &entries)
        .expect("save receipts");
    let (_, batch) = crate::metadata::metadb::transaction::into_per_db_batches(txn);
    ctx.db.write(batch).await.expect("write receipts");

    let query = entries
        .iter()
        .map(|(chunk_hash, _)| *chunk_hash)
        .collect::<Vec<_>>();
    let got = ctx
        .store
        .get_committed_candidates_batch(&query)
        .await
        .expect("candidate batch");
    assert_eq!(got.placements.len(), query.len());
    assert_eq!(got.origin_proofs.len(), 1);
    assert_eq!(got.source_anchors.len(), 1);

    let exact = entries
        .iter()
        .map(|(chunk_hash, receipt)| (*chunk_hash, receipt.compact_placement().placement_id()))
        .collect::<Vec<_>>();
    let got_exact = ctx
        .store
        .get_committed_candidates_by_id_batch(&exact)
        .await
        .expect("exact candidate batch");
    assert_eq!(got_exact.placements.len(), query.len());
    assert_eq!(got_exact.origin_proofs.len(), 1);
    assert_eq!(got_exact.source_anchors.len(), 1);

    ctx.db.close().await.expect("close");
}

#[tokio::test]
async fn chunk_index_get_batch_uses_one_adaptive_remote_lookup_and_preserves_order() {
    let (ctx, metrics) = new_ctx_with_metrics().await;
    let total = GET_BATCH_TIER_CHUNK_LIMIT + 3;
    let entries: Vec<(MerkleHash, XorbRef)> = (0..total)
        .map(|idx| {
            let seed = 1_000 + idx as u64;
            (
                hash_from_seed(seed),
                xorb_ref_for(seed + 10_000, idx as u32, 4096),
            )
        })
        .collect();
    let mut batch = slatedb::WriteBatch::new();
    for (chunk_hash, xorb_ref) in &entries {
        let receipt = committed_receipt(*chunk_hash, *xorb_ref);
        put_receipt(&mut batch, chunk_hash, &receipt);
    }
    ctx.db.write(batch).await.expect("seed remote");

    let query: Vec<MerkleHash> = entries
        .iter()
        .rev()
        .map(|(chunk_hash, _)| *chunk_hash)
        .collect();
    let got = ctx.store.get_batch(&query).await.expect("batch");

    assert_eq!(got.len(), query.len());
    for ((_, expected), actual) in entries.iter().rev().zip(got.iter()) {
        assert_eq!(*actual, Some(*expected));
    }
    assert_eq!(
        metrics.snapshot().metadb_batch_get_count,
        4,
        "two pages require one head lookup and one proof-record lookup each"
    );

    ctx.db.close().await.expect("close");
}

#[tokio::test]
async fn committed_chunk_receipts_round_trip_as_remote_candidates() {
    let ctx = new_ctx().await;

    let entries: Vec<(MerkleHash, XorbRef)> = (0u64..6)
        .map(|i| {
            (
                hash_from_seed(100 + i),
                xorb_ref_for(500 + i, i as u32, 100),
            )
        })
        .collect();

    let mut txn = Transaction::new();
    let receipts = entries
        .iter()
        .map(|(chunk_hash, xorb_ref)| (*chunk_hash, committed_receipt(*chunk_hash, *xorb_ref)))
        .collect::<Vec<_>>();
    ctx.store
        .save_committed_receipts(&mut txn, &receipts)
        .expect("save receipts");
    let (_fi_batch, ci_batch) = crate::metadata::metadb::transaction::into_per_db_batches(txn);
    ctx.db.write(ci_batch).await.expect("write");

    for (chunk, expected) in &entries {
        assert_eq!(
            ctx.store.get(chunk).await.expect("candidate"),
            Some(*expected)
        );
        assert!(
            ctx.db
                .get(&encode_content_key(chunk))
                .await
                .expect("legacy key")
                .is_none(),
            "new writers must not recreate the unversioned namespace"
        );
        assert!(
            ctx.db
                .get(&encode_committed_chunk_head_key(chunk))
                .await
                .expect("committed head")
                .is_some(),
            "new writers must maintain the point-readable committed head"
        );
    }

    ctx.db.close().await.expect("close");
}

#[tokio::test]
async fn warm_local_shard_without_persistent_tier_updates_memory() {
    let ctx = new_ctx_without_persistent().await;
    let shard = hash_from_seed(60);
    let chunk = hash_from_seed(61);
    let value = xorb_ref_for(361, 4, 2048);

    ctx.store
        .warm_local_shard(shard, &[(chunk, value)])
        .await
        .expect("warm");

    {
        let guard = ctx.memory.lock().expect("lock");
        assert_eq!(guard.get(&chunk).copied(), Some(value));
        assert!(guard.has_shard(&shard));
    }
    assert!(
        !ctx.persistent.has_shard(&shard).expect("persistent shard"),
        "unattached persistent tier must not be warmed"
    );

    ctx.db.close().await.expect("close");
}

#[tokio::test]
async fn chunk_index_delete_removes_entry_via_transaction() {
    let ctx = new_ctx().await;
    let chunk = hash_from_seed(200);
    let value = xorb_ref_for(200, 0, 100);

    // Seed remote + local.
    seed_remote(&ctx.db, &chunk, &value).await;
    ctx.persistent.insert(&chunk, &value).expect("persistent");

    // Issue delete through the transaction surface.
    let mut txn = Transaction::new();
    ctx.store.delete_legacy(&mut txn, &chunk);
    let (_fi_batch, ci_batch) = crate::metadata::metadb::transaction::into_per_db_batches(txn);
    ctx.db.write(ci_batch).await.expect("write delete");

    // Remote must now miss.
    let raw = ctx.db.get(&encode_content_key(&chunk)).await.expect("get");
    assert!(raw.is_none(), "delete must remove the remote entry");

    ctx.db.close().await.expect("close");
}
