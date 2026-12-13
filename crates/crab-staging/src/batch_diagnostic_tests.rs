use super::tests::{make_chunk_pub, stage_chunks_as_synthetic_file};
use super::*;

#[tokio::test]
async fn diag_single_stage_and_ro_get() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (hash, data) = make_chunk_pub(42, 1024);
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open rw");
        stage_chunks_as_synthetic_file(&staging, &[(hash, data.clone())]).await;
        // Check RW get_chunk sees it.
        let rw = staging.get_chunk(&hash).await.expect("rw get");
        println!("rw get: {:?}", rw.is_some());
        staging.flush_pending().await.expect("flush");
        let rw2 = staging.get_chunk(&hash).await.expect("rw get 2");
        println!("rw get after flush: {:?}", rw2.is_some());
        staging.close().await.expect("close");
    }
    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open ro");
    let got = ro.get_chunk(&hash).await.expect("ro get");
    println!("ro get: {:?}", got.is_some());
    assert!(got.is_some(), "ro get_chunk returned None");
}

#[tokio::test]
async fn diag_batch_single_hash() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (hash, data) = make_chunk_pub(42, 1024);
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open rw");
        stage_chunks_as_synthetic_file(&staging, &[(hash, data)]).await;
        staging.flush_pending().await.expect("flush");
        staging.close().await.expect("close");
    }
    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open ro");

    // Call both single and batch paths.
    let single = ro.get_chunk(&hash).await.expect("single get");
    println!("single: {:?}", single.is_some());

    let batch_result = ro.get_chunks_batch(&[hash]).await;
    println!("batch result: {:?}", batch_result.is_ok());
    if let Err(ref e) = batch_result {
        println!("batch err: {e:?}");
    }

    assert!(batch_result.is_ok(), "batch should succeed");
}

#[tokio::test]
async fn diag_batch_five_hashes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks: Vec<_> = (0..5u32).map(|i| make_chunk_pub(i, 1024)).collect();
    // Print hashes.
    for (i, (h, _)) in chunks.iter().enumerate() {
        println!("chunk[{i}] hash = {}", h.hex());
    }
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open rw");
        stage_chunks_as_synthetic_file(&staging, &chunks).await;
        staging.flush_pending().await.expect("flush");
        staging.close().await.expect("close");
    }
    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open ro");

    // Single per chunk.
    for (i, (h, _)) in chunks.iter().enumerate() {
        let g = ro.get_chunk(h).await.expect("get");
        println!("single[{i}]: {:?}", g.is_some());
    }

    // Batch with all 5.
    let hashes: Vec<MerkleHash> = chunks.iter().map(|(h, _)| *h).collect();
    let batch_result = ro.get_chunks_batch(&hashes).await;
    println!("batch result ok: {:?}", batch_result.is_ok());
    if let Err(ref e) = batch_result {
        println!("batch err: {e}");
    }
}

/// Stage chunks for two files, retire file A via the read-only
/// handle, verify only file A's rows are gone and the shared chunk
/// is still reachable via file B.
#[tokio::test]
async fn retire_file_removes_only_target_file_rows_leaving_shared_chunks_reachable() {
    let tmp = tempfile::tempdir().expect("tempdir");

    // Three distinct chunks. File A references [c0, c1]; file B
    // references [c1, c2]. The shared chunk c1 exercises the
    // "dedup-matched chunk stays because another file references
    // it" invariant — `chunks` is keyed by
    // `(chunk_hash, file_hash, chunk_index)`, so deleting by
    // `file_hash = A` leaves B's row for c1 intact.
    let c0 = make_chunk_pub(0, 4096);
    let c1 = make_chunk_pub(1, 4096);
    let c2 = make_chunk_pub(2, 4096);

    let file_a = compute_data_hash(b"file-a-seed");
    let file_b = compute_data_hash(b"file-b-seed");
    let a_chunks = [&c0, &c1];
    let b_chunks = [&c1, &c2];

    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open rw");

        let a_total: u64 = a_chunks.iter().map(|(_, d)| d.len() as u64).sum();
        let b_total: u64 = b_chunks.iter().map(|(_, d)| d.len() as u64).sum();
        staging
            .pre_register_file(&file_a, a_total)
            .expect("pre-register A");
        staging
            .pre_register_file(&file_b, b_total)
            .expect("pre-register B");

        let a_refs: Vec<(&MerkleHash, &[u8])> =
            a_chunks.iter().map(|(h, d)| (h, d.as_slice())).collect();
        let b_refs: Vec<(&MerkleHash, &[u8])> =
            b_chunks.iter().map(|(h, d)| (h, d.as_slice())).collect();
        staging
            .stage_chunks_batch(&a_refs, &file_a, 0)
            .await
            .expect("stage A");
        staging
            .stage_chunks_batch(&b_refs, &file_b, 0)
            .await
            .expect("stage B");
        staging.flush_pending().await.expect("flush");

        // Promote `pending_chunks` rows into `chunks` via the same
        // `register_file` call the clean filter makes once the file
        // hash is known. Without this, `retire_file` would see zero
        // rows because the DELETE targets only the committed `chunks`
        // table.
        let a_pairs: Vec<(MerkleHash, u64)> =
            a_chunks.iter().map(|(h, d)| (*h, d.len() as u64)).collect();
        let b_pairs: Vec<(MerkleHash, u64)> =
            b_chunks.iter().map(|(h, d)| (*h, d.len() as u64)).collect();
        staging
            .register_file(&file_a, a_total, &a_pairs)
            .expect("register A");
        staging
            .register_file(&file_b, b_total, &b_pairs)
            .expect("register B");

        staging.close().await.expect("close");
    }

    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open ro");

    let stats = ro.retire_file(&file_a).await.expect("retire A");
    assert_eq!(stats.rows_deleted, 2, "retire A removes both A rows");
    assert!(
        !stats.segments_touched.is_empty(),
        "at least one segment was touched by the delete"
    );

    // Retiring file A a second time is a no-op — committed rows
    // for file A are gone, so no further deletes occur.
    let stats2 = ro.retire_file(&file_a).await.expect("retire A again");
    assert_eq!(stats2.rows_deleted, 0);
    assert!(stats2.segments_touched.is_empty());

    // Retiring file B drops exactly its two rows, including the
    // shared chunk c1 — the `chunks` row key is
    // `(file_hash, chunk_index)`, so A's delete never touched B's
    // row for the same chunk hash.
    let stats_b = ro.retire_file(&file_b).await.expect("retire B");
    assert_eq!(stats_b.rows_deleted, 2, "retire B removes both B rows");
}

/// `sweep_orphans` on a read-only handle unlinks sealed segment
/// files whose `live_chunk_count` dropped to zero and removes their
/// index rows. Mirrors the post-push cleanup contract: after
/// `retire_file` zeroes a sealed segment's live count, a RO sweep
/// must reclaim the disk.
#[tokio::test(flavor = "multi_thread")]
async fn sweep_orphans_from_readonly_unlinks_empty_segments() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let segments_dir = root.join("segments");

    // Prime the staging layout: open the RW handle so the lockfile,
    // segments dir, and SQLite schema all exist, then close. We
    // then craft a sealed zero-live segment at the Index level
    // below — faster than writing hundreds of MiB to trigger a natural seal.
    {
        let rw = StagingArea::open(root.clone()).await.expect("open rw");
        rw.close().await.expect("close rw");
    }

    // Build a sealed, zero-live segment directly:
    //   1. allocate a segment id in the index
    //   2. write a fake `.seg` file on disk at its id-named path
    //   3. mark it sealed with a non-zero size
    // This reproduces the end-state `retire_file` leaves when it
    // zeroes the last chunk in a sealed segment.
    let seg_id = {
        let db_path = root.join("index.db");
        let idx = index::Index::open(&db_path).expect("open index");
        let seg_id = idx.allocate_segment_id().expect("alloc");

        // Write a non-empty file so the unlink+reclaim stats are
        // observable. Contents don't matter — no chunks point here.
        let seg_path = segments_dir.join(format!("{seg_id:016x}.seg"));
        std::fs::write(&seg_path, vec![0u8; 4096]).expect("write seg");

        idx.seal_segment(seg_id, 4096).expect("seal");
        seg_id
    };

    let seg_path = segments_dir.join(format!("{seg_id:016x}.seg"));
    assert!(
        seg_path.exists(),
        "sealed segment file must exist pre-sweep"
    );

    let ro = StagingAreaReadOnly::open(root.clone())
        .await
        .expect("open ro");

    let (segments_removed, bytes_reclaimed, chunks_reclaimed) = ro.sweep_orphans().expect("sweep");

    assert_eq!(segments_removed, 1, "exactly one segment should sweep");
    assert_eq!(bytes_reclaimed, 4096, "bytes match segment size");
    assert_eq!(chunks_reclaimed, 0, "no chunks were attached");

    assert!(!seg_path.exists(), "segment file must be unlinked by sweep");

    // Second sweep is a no-op.
    let (second_removed, _, _) = ro.sweep_orphans().expect("second sweep");
    assert_eq!(second_removed, 0);
}

/// Small-file adds normally leave durable rows in `pending_chunks`
/// and bytes in the unsealed `current.seg`. After a successful push
/// retires those rows, read-only sweep must reclaim that file too;
/// otherwise the common below-soft-cap path strands staging bytes.
#[tokio::test(flavor = "multi_thread")]
async fn sweep_orphans_from_readonly_reclaims_retired_current_segment() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let segments_dir = root.join("segments");
    let current_path = segments_dir.join("current.seg");

    let file_hash = compute_data_hash(b"retired-current-file");
    let chunks = [make_chunk_pub(80, 4096), make_chunk_pub(81, 4096)];
    let expected_bytes: u64 = chunks.iter().map(|(_, data)| data.len() as u64 + 8).sum();

    {
        let staging = StagingArea::open(root.clone()).await.expect("open rw");
        let total_bytes: u64 = chunks.iter().map(|(_, data)| data.len() as u64).sum();
        staging
            .pre_register_file(&file_hash, total_bytes)
            .expect("pre-register");
        let refs: Vec<(&MerkleHash, &[u8])> = chunks
            .iter()
            .map(|(hash, data)| (hash, data.as_slice()))
            .collect();
        staging
            .stage_chunks_batch(&refs, &file_hash, 0)
            .await
            .expect("stage");
        staging.flush_pending().await.expect("flush");
        staging.close().await.expect("close");
    }

    assert_eq!(
        std::fs::metadata(&current_path)
            .expect("current segment")
            .len(),
        expected_bytes,
        "test setup should leave a non-empty unsealed current segment"
    );

    let ro = StagingAreaReadOnly::open(root.clone())
        .await
        .expect("open ro");
    let retired = ro.retire_file(&file_hash).await.expect("retire");
    assert_eq!(retired.rows_deleted, chunks.len() as u64);

    let (segments_removed, bytes_reclaimed, chunks_reclaimed) = ro.sweep_orphans().expect("sweep");
    assert_eq!(segments_removed, 1, "retired current segment reclaims");
    assert_eq!(
        bytes_reclaimed, expected_bytes,
        "reclaimed bytes match flushed current size"
    );
    assert_eq!(
        chunks_reclaimed, 0,
        "pending-only staged rows never increment chunk_count"
    );
    assert!(
        !current_path.exists(),
        "current.seg must be unlinked after retirement"
    );

    let (second_removed, _, _) = ro.sweep_orphans().expect("second sweep");
    assert_eq!(second_removed, 0);
    drop(ro);

    let staging = StagingArea::open(root.clone()).await.expect("reopen rw");
    let next_file_hash = compute_data_hash(b"new-current-file");
    let (next_hash, next_data) = make_chunk_pub(82, 2048);
    staging
        .pre_register_file(&next_file_hash, next_data.len() as u64)
        .expect("pre-register new");
    staging
        .stage_chunks_batch(&[(&next_hash, next_data.as_slice())], &next_file_hash, 0)
        .await
        .expect("stage new");
    staging.flush_pending().await.expect("flush new");
    let restored = staging
        .get_chunk(&next_hash)
        .await
        .expect("read new")
        .expect("new chunk exists");
    assert_eq!(restored.as_ref(), next_data.as_slice());
    staging.close().await.expect("close reopened");
}

/// `clean_abandoned` reclaims non-current segments that have zero
/// committed or pending chunk rows, the classic stranded state
/// where a rollover wrote bytes but never registered locators.
/// The writer's active current segment is preserved.
#[tokio::test(flavor = "multi_thread")]
async fn clean_abandoned_reclaims_unsealed_stranded_segments() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let segments_dir = root.join("segments");

    // Open RW once to establish layout + allocate the current
    // segment id. Don't close — we'll seed abandoned segments
    // under the same handle to avoid recovery picking one as
    // the new current on reopen.
    let staging = StagingArea::open(root.clone()).await.expect("open rw");

    // Seed two abandoned segments directly in the index:
    //   - Write .seg files on disk
    //   - Mark them sealed in the index (imitates the post-fix
    //     steady state where every rolled segment has `sealed_at`)
    //   - No chunk locator row is ever inserted, so they qualify
    //     as abandoned.
    let abandoned_ids = {
        let idx = lock_index(&staging.index).expect("lock idx");
        let a = idx.allocate_segment_id().expect("alloc a");
        let b = idx.allocate_segment_id().expect("alloc b");

        std::fs::write(segments_dir.join(format!("{a:016x}.seg")), vec![0u8; 2048])
            .expect("write a");
        std::fs::write(segments_dir.join(format!("{b:016x}.seg")), vec![0u8; 4096])
            .expect("write b");

        idx.seal_segment(a, 2048).expect("seal a");
        idx.seal_segment(b, 4096).expect("seal b");

        vec![a, b]
    };

    let (removed, bytes, pending) = staging
        .clean_abandoned(false)
        .await
        .expect("clean_abandoned");

    // The two seeded abandoned segments reclaim. The writer's
    // pristine current segment (no chunks, no pending, size=0)
    // is preserved.
    assert_eq!(removed, 2, "both seeded abandoned segments reclaim");
    assert_eq!(
        bytes,
        2048 + 4096,
        "size counters sum to seeded sealed sizes"
    );
    assert_eq!(pending, 0, "no pending rows existed for abandoned");

    for id in &abandoned_ids {
        assert!(
            !segments_dir.join(format!("{id:016x}.seg")).exists(),
            "abandoned segment {id:016x} should be unlinked"
        );
    }

    // The current segment is preserved (pristine, nothing to reset).
    assert!(
        !abandoned_ids.contains(&staging.writer.lock().await.segment_id()),
        "current segment id must not be a reclaimed one"
    );

    // Re-running is a no-op now that the abandoned segments are
    // gone and the current segment is still pristine.
    let (again, _, _) = staging
        .clean_abandoned(false)
        .await
        .expect("clean_abandoned again");
    assert_eq!(again, 0, "second call reclaims nothing");

    staging.close().await.expect("close");
}

#[tokio::test(flavor = "multi_thread")]
async fn clean_abandoned_preserves_current_pending_rows() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open rw");

    let file_hash = compute_data_hash(b"pending-current-file");
    let chunks = [make_chunk_pub(70, 4096), make_chunk_pub(71, 4096)];
    let total_bytes: u64 = chunks.iter().map(|(_, data)| data.len() as u64).sum();
    staging
        .pre_register_file(&file_hash, total_bytes)
        .expect("pre-register");
    let refs: Vec<(&MerkleHash, &[u8])> = chunks
        .iter()
        .map(|(hash, data)| (hash, data.as_slice()))
        .collect();
    staging
        .stage_chunks_batch(&refs, &file_hash, 0)
        .await
        .expect("stage");
    staging.flush_pending().await.expect("flush");

    let before = staging.chunks_for_file(&file_hash).expect("before");
    assert_eq!(before.len(), chunks.len());

    let (removed, _, pending_removed) = staging
        .clean_abandoned(true)
        .await
        .expect("clean abandoned");
    assert_eq!(removed, 0, "pending current segment must not reset");
    assert_eq!(pending_removed, 0, "pending rows must be preserved");

    let after = staging.chunks_for_file(&file_hash).expect("after");
    assert_eq!(after, before);

    staging.close().await.expect("close");
}

/// Regression: `stage_chunks_batch` must preserve ALL positions
/// (chunk indices) for a file, even when chunk hashes repeat across
/// batches.
///
/// The clean filter emits chunks in fixed-size batches. If a chunk
/// hash appears in batch N and again in batch N+1 within the same
/// file, the second occurrence must land at its own `chunk_index`
/// position even when `batch_dedup_check` reports the hash as
/// already mapped.
///
/// Dropping the second occurrence leaves a gap in `chunk_index` and
/// makes `chunks_for_file` return fewer chunks than the file
/// actually has, which the push pipeline turns into a short shard
/// that hydrate cannot reconstruct byte-identically.
///
/// Invariant 7 (see `crab.md`): staging `chunks_for_file(file_hash)`
/// must return all chunks for that file version, including chunks
/// deduplicated against other file versions.
#[tokio::test(flavor = "multi_thread")]
async fn stage_chunks_batch_preserves_all_positions_on_repeat_hash_across_batches() {
    use tests::make_chunk_pub as make_chunk;

    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open");

    // Build a file with two distinct chunks A, B. The file layout is
    //   [A, B, A]  — 3 positions, 2 unique hashes.
    let (a_hash, a_data) = make_chunk(1, 4096);
    let (b_hash, b_data) = make_chunk(2, 4096);
    let file_hash = compute_data_hash(b"repeat-across-batches");
    let total_bytes = (a_data.len() * 2 + b_data.len()) as u64;
    staging
        .pre_register_file(&file_hash, total_bytes)
        .expect("pre-register");

    // Batch 1: positions 0..2 = [A, B]
    let batch1: Vec<(&MerkleHash, &[u8])> =
        vec![(&a_hash, a_data.as_slice()), (&b_hash, b_data.as_slice())];
    staging
        .stage_chunks_batch(&batch1, &file_hash, 0)
        .await
        .expect("batch 1");

    // Batch 2: position 2 = [A]  — A is a repeat, but must still land
    // at chunk_index == 2.
    let batch2: Vec<(&MerkleHash, &[u8])> = vec![(&a_hash, a_data.as_slice())];
    staging
        .stage_chunks_batch(&batch2, &file_hash, 2)
        .await
        .expect("batch 2");

    staging.flush_pending().await.expect("flush");

    // Expected: 3 rows at chunk_index 0, 1, 2.
    let chunks = staging.chunks_for_file(&file_hash).expect("chunks");
    assert_eq!(
        chunks.len(),
        3,
        "expected 3 chunks (positions 0, 1, 2) but got {} — the repeat at position 2 was dropped",
        chunks.len()
    );
    assert_eq!(chunks[0], a_hash, "position 0 should be A");
    assert_eq!(chunks[1], b_hash, "position 1 should be B");
    assert_eq!(chunks[2], a_hash, "position 2 should be A");

    staging.close().await.expect("close");
}

/// Intra-batch duplicate: when a chunk hash repeats within the same
/// batch AND the chunk already exists on disk (e.g. from an earlier
/// file that shares chunks), both positions must be inserted.
#[tokio::test(flavor = "multi_thread")]
async fn stage_chunks_batch_preserves_positions_on_repeat_hash_within_single_batch() {
    use tests::make_chunk_pub as make_chunk;

    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open");

    let (a_hash, a_data) = make_chunk(1, 4096);
    let (b_hash, b_data) = make_chunk(2, 4096);

    // Stage chunk A under an unrelated first file so A lands in
    // `pending_chunks` before the real file is staged.
    let other_file = compute_data_hash(b"other-file");
    staging
        .pre_register_file(&other_file, a_data.len() as u64)
        .expect("pre-register other");
    let first_batch: Vec<(&MerkleHash, &[u8])> = vec![(&a_hash, a_data.as_slice())];
    staging
        .stage_chunks_batch(&first_batch, &other_file, 0)
        .await
        .expect("stage other");

    // Cross-file payload reuse must still record both occurrences of A.
    let real_file = compute_data_hash(b"real-file");
    let total_bytes = (a_data.len() * 2 + b_data.len()) as u64;
    staging
        .pre_register_file(&real_file, total_bytes)
        .expect("pre-register real");

    let batch: Vec<(&MerkleHash, &[u8])> = vec![
        (&a_hash, a_data.as_slice()),
        (&b_hash, b_data.as_slice()),
        (&a_hash, a_data.as_slice()),
    ];
    staging
        .stage_chunks_batch(&batch, &real_file, 0)
        .await
        .expect("stage real");

    staging.flush_pending().await.expect("flush");

    let chunks = staging.chunks_for_file(&real_file).expect("chunks");
    assert_eq!(chunks.len(), 3, "all three positions must be preserved");
    assert_eq!(chunks[0], a_hash);
    assert_eq!(chunks[1], b_hash);
    assert_eq!(chunks[2], a_hash);

    staging.close().await.expect("close");
}

#[tokio::test(flavor = "multi_thread")]
async fn stage_chunks_batch_writes_new_intra_batch_duplicate_once() {
    use tests::make_chunk_pub as make_chunk;

    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open");

    let (a_hash, a_data) = make_chunk(11, 4096);
    let file_hash = compute_data_hash(b"same-new-chunk-three-times");
    staging
        .pre_register_file(&file_hash, (a_data.len() * 3) as u64)
        .expect("pre-register");

    let batch: Vec<(&MerkleHash, &[u8])> = vec![
        (&a_hash, a_data.as_slice()),
        (&a_hash, a_data.as_slice()),
        (&a_hash, a_data.as_slice()),
    ];
    staging
        .stage_chunks_batch(&batch, &file_hash, 0)
        .await
        .expect("stage repeated new chunk");

    let chunks = staging.chunks_for_file(&file_hash).expect("chunks");
    assert_eq!(chunks, vec![a_hash, a_hash, a_hash]);

    let segment_len = std::fs::metadata(tmp.path().join("segments/current.seg"))
        .expect("current segment")
        .len();
    assert_eq!(
        segment_len,
        a_data.len() as u64 + 8,
        "duplicate new hashes should share one physical staged record"
    );

    staging.close().await.expect("close");
}

#[tokio::test(flavor = "multi_thread")]
async fn stage_chunks_batch_rejects_unencodable_chunk_index_before_append() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open");

    let (a_hash, a_data) = make_chunk_pub(31, 4096);
    let (b_hash, b_data) = make_chunk_pub(32, 4096);
    let file_hash = compute_data_hash(b"too-many-chunks");
    staging
        .pre_register_file(&file_hash, (a_data.len() + b_data.len()) as u64)
        .expect("pre-register");

    let batch: Vec<(&MerkleHash, &[u8])> =
        vec![(&a_hash, a_data.as_slice()), (&b_hash, b_data.as_slice())];
    let err = staging
        .stage_chunks_batch(&batch, &file_hash, u64::from(u32::MAX))
        .await
        .expect_err("batch must fail before chunk_index wraps shard format");

    assert!(
        matches!(err, StagingError::StagingCorrupt(ref msg) if msg.contains("exceeds shard format limit")),
        "unexpected error: {err:?}"
    );
    assert!(
        staging
            .chunks_for_file(&file_hash)
            .expect("chunks")
            .is_empty(),
        "failed batch must not create chunk rows"
    );
    let current_len = std::fs::metadata(tmp.path().join("segments/current.seg"))
        .expect("current segment")
        .len();
    assert_eq!(current_len, 0, "failed batch must not append bytes");

    staging.close().await.expect("close");
}

#[tokio::test(flavor = "multi_thread")]
async fn stage_chunks_batch_rejects_stale_pending_position_before_append() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open");

    let file_hash = compute_data_hash(b"stale-pending-position");
    let first = [make_chunk_pub(41, 4096), make_chunk_pub(42, 4096)];
    let second = [make_chunk_pub(51, 4096), make_chunk_pub(52, 4096)];

    let first_total: u64 = first.iter().map(|(_, data)| data.len() as u64).sum();
    staging
        .pre_register_file(&file_hash, first_total)
        .expect("pre-register first");
    let first_refs: Vec<(&MerkleHash, &[u8])> = first
        .iter()
        .map(|(hash, data)| (hash, data.as_slice()))
        .collect();
    staging
        .stage_chunks_batch(&first_refs, &file_hash, 0)
        .await
        .expect("stage first");
    staging.flush_pending().await.expect("flush first");
    let before_len = std::fs::metadata(tmp.path().join("segments/current.seg"))
        .expect("current segment")
        .len();

    let second_refs: Vec<(&MerkleHash, &[u8])> = second
        .iter()
        .map(|(hash, data)| (hash, data.as_slice()))
        .collect();
    let err = staging
        .stage_chunks_batch(&second_refs, &file_hash, 0)
        .await
        .expect_err("stale pending positions must fail before append");

    assert!(
        matches!(err, StagingError::StagingCorrupt(ref msg) if msg.contains("pending chunk collision")),
        "unexpected error: {err:?}"
    );
    let after_len = std::fs::metadata(tmp.path().join("segments/current.seg"))
        .expect("current segment after")
        .len();
    assert_eq!(after_len, before_len);
    assert_eq!(
        staging.chunks_for_file(&file_hash).expect("chunks"),
        first.iter().map(|(hash, _)| *hash).collect::<Vec<_>>()
    );

    staging.close().await.expect("close");
}

/// Re-adding the same file via `retire_file` + `stage_chunks_batch`
/// must produce a clean chunk sequence starting at index 0.
/// Without the retire, the second add's rows collide on
/// `(file_hash, chunk_index)` with the survivors from the first
/// add and staging fails after appending bytes.
#[tokio::test(flavor = "multi_thread")]
async fn retire_then_restage_yields_fresh_zero_indexed_chunks() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open rw");

    let file_hash = compute_data_hash(b"re-add-file");
    let first = [make_chunk_pub(10, 4096), make_chunk_pub(11, 4096)];
    let second = [
        make_chunk_pub(20, 4096),
        make_chunk_pub(21, 4096),
        make_chunk_pub(22, 4096),
    ];

    let total_bytes: u64 = first.iter().map(|(_, d)| d.len() as u64).sum();
    staging
        .pre_register_file(&file_hash, total_bytes)
        .expect("pre-register 1");

    let first_refs: Vec<(&MerkleHash, &[u8])> =
        first.iter().map(|(h, d)| (h, d.as_slice())).collect();
    staging
        .stage_chunks_batch(&first_refs, &file_hash, 0)
        .await
        .expect("stage first add");
    staging.flush_pending().await.expect("flush 1");

    let after_first = staging.chunks_for_file(&file_hash).expect("chunks 1");
    assert_eq!(after_first.len(), 2);

    // Simulate re-add: retire, then restage with a different chunk set.
    let retired = staging.retire_file(&file_hash).expect("retire");
    assert_eq!(retired.rows_deleted, 2, "both first-add rows purged");

    let total_bytes_2: u64 = second.iter().map(|(_, d)| d.len() as u64).sum();
    staging
        .pre_register_file(&file_hash, total_bytes_2)
        .expect("pre-register 2");

    let second_refs: Vec<(&MerkleHash, &[u8])> =
        second.iter().map(|(h, d)| (h, d.as_slice())).collect();
    staging
        .stage_chunks_batch(&second_refs, &file_hash, 0)
        .await
        .expect("stage second add");
    staging.flush_pending().await.expect("flush 2");

    let after_second = staging.chunks_for_file(&file_hash).expect("chunks 2");
    assert_eq!(
        after_second.len(),
        3,
        "re-add after retire must produce exactly the new chunk set"
    );
    for (got, want) in after_second.iter().zip(second.iter().map(|(h, _)| h)) {
        assert_eq!(got, want, "re-add must reflect second chunk sequence");
    }

    staging.close().await.expect("close");
}

#[tokio::test(flavor = "multi_thread")]
async fn retired_file_batch_staging_yields_fresh_zero_indexed_chunks() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open rw");

    let file_hash = compute_data_hash(b"fresh-retired-re-add-file");
    let first = [make_chunk_pub(60, 4096), make_chunk_pub(61, 4096)];
    let second = [
        make_chunk_pub(70, 4096),
        make_chunk_pub(71, 4096),
        make_chunk_pub(72, 4096),
    ];

    let retired = staging.retire_file(&file_hash).expect("retire empty");
    assert_eq!(retired.rows_deleted, 0);

    let total_bytes: u64 = first.iter().map(|(_, d)| d.len() as u64).sum();
    staging
        .pre_register_file(&file_hash, total_bytes)
        .expect("pre-register 1");

    let first_refs: Vec<(&MerkleHash, &[u8])> =
        first.iter().map(|(h, d)| (h, d.as_slice())).collect();
    staging
        .stage_chunks_batch_for_retired_file(&first_refs, &file_hash, 0)
        .await
        .expect("stage first add");
    staging.flush_pending().await.expect("flush 1");

    let after_first = staging.chunks_for_file(&file_hash).expect("chunks 1");
    assert_eq!(after_first.len(), 2);

    let retired = staging.retire_file(&file_hash).expect("retire");
    assert_eq!(retired.rows_deleted, 2);

    let total_bytes_2: u64 = second.iter().map(|(_, d)| d.len() as u64).sum();
    staging
        .pre_register_file(&file_hash, total_bytes_2)
        .expect("pre-register 2");

    let second_refs: Vec<(&MerkleHash, &[u8])> =
        second.iter().map(|(h, d)| (h, d.as_slice())).collect();
    staging
        .stage_chunks_batch_for_retired_file(&second_refs, &file_hash, 0)
        .await
        .expect("stage second add");
    staging.flush_pending().await.expect("flush 2");

    let after_second = staging.chunks_for_file(&file_hash).expect("chunks 2");
    assert_eq!(
        after_second,
        second.iter().map(|(h, _)| *h).collect::<Vec<_>>()
    );

    staging.close().await.expect("close");
}

#[tokio::test(flavor = "multi_thread")]
async fn retired_file_batch_staging_still_rejects_position_collision() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open rw");

    let file_hash = compute_data_hash(b"fresh-retired-contract-violation");
    let first = [make_chunk_pub(80, 4096), make_chunk_pub(81, 4096)];
    let second = [make_chunk_pub(90, 4096), make_chunk_pub(91, 4096)];

    let total_bytes: u64 = first.iter().map(|(_, d)| d.len() as u64).sum();
    staging
        .pre_register_file(&file_hash, total_bytes)
        .expect("pre-register 1");
    let first_refs: Vec<(&MerkleHash, &[u8])> =
        first.iter().map(|(h, d)| (h, d.as_slice())).collect();
    staging
        .stage_chunks_batch(&first_refs, &file_hash, 0)
        .await
        .expect("stage first");
    staging.flush_pending().await.expect("flush 1");

    let second_refs: Vec<(&MerkleHash, &[u8])> =
        second.iter().map(|(h, d)| (h, d.as_slice())).collect();
    let err = staging
        .stage_chunks_batch_for_retired_file(&second_refs, &file_hash, 0)
        .await
        .expect_err("misused retired-file staging must reject conflicting positions");

    assert!(
        matches!(err, StagingError::StagingCorrupt(ref msg) if msg.contains("pending chunk collision")),
        "unexpected error: {err:?}"
    );
    assert_eq!(
        staging.chunks_for_file(&file_hash).expect("chunks"),
        first.iter().map(|(hash, _)| *hash).collect::<Vec<_>>()
    );

    staging.close().await.expect("close");
}
