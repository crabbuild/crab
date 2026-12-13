use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

#[derive(Default)]
struct CountingMetrics {
    fsyncs: AtomicU64,
    prepared_source_opens: AtomicU64,
    prepared_source_bytes: AtomicU64,
    prepared_readers: AtomicU64,
    max_prepared_readers: AtomicU64,
}

impl StagingMetrics for CountingMetrics {
    fn inc_staging_fsyncs(&self) {
        self.fsyncs.fetch_add(1, Ordering::Relaxed);
    }

    fn inc_prepared_source_xorb_open(&self) {
        self.prepared_source_opens.fetch_add(1, Ordering::Relaxed);
    }

    fn add_prepared_source_xorb_bytes_read(&self, value: u64) {
        self.prepared_source_bytes
            .fetch_add(value, Ordering::Relaxed);
    }

    fn prepared_source_reader_started(&self) {
        let current = self.prepared_readers.fetch_add(1, Ordering::Relaxed) + 1;
        self.max_prepared_readers
            .fetch_max(current, Ordering::Relaxed);
    }

    fn prepared_source_reader_finished(&self) {
        self.prepared_readers.fetch_sub(1, Ordering::Relaxed);
    }
}

impl CountingMetrics {
    fn fsyncs(&self) -> u64 {
        self.fsyncs.load(Ordering::Relaxed)
    }

    fn prepared_source_counts(&self) -> (u64, u64, u64) {
        (
            self.prepared_source_opens.load(Ordering::Relaxed),
            self.prepared_source_bytes.load(Ordering::Relaxed),
            self.max_prepared_readers.load(Ordering::Relaxed),
        )
    }
}

/// Build a deterministic chunk of `size` bytes seeded by `idx`.
fn make_chunk(idx: u32, size: usize) -> (MerkleHash, Vec<u8>) {
    let mut data = vec![0u8; size];
    data[..4].copy_from_slice(&idx.to_le_bytes());
    // Vary later bytes so chunks of the same idx+size differ only
    // by the seed — enough to produce distinct blake3 hashes.
    for (i, b) in data.iter_mut().enumerate().skip(4) {
        *b = ((i as u32).wrapping_mul(idx).wrapping_add(0x9E3779B9)) as u8;
    }
    let hash = compute_data_hash(&data);
    (hash, data)
}

pub(super) fn make_chunk_pub(idx: u32, size: usize) -> (MerkleHash, Vec<u8>) {
    make_chunk(idx, size)
}

#[tokio::test(flavor = "current_thread")]
async fn blocked_staging_index_does_not_block_async_runtime() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open staging");
    let (chunk_hash, data) = make_chunk(16, 4096);
    let file_hash = compute_data_hash(&data);
    staging
        .pre_register_file(&file_hash, data.len() as u64)
        .expect("register file");

    let blocked_index = Arc::clone(&staging.index);
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let blocker = std::thread::spawn(move || {
        let _guard = blocked_index.lock().expect("lock staging index");
        locked_tx.send(()).expect("signal locked index");
        std::thread::sleep(std::time::Duration::from_millis(200));
    });
    locked_rx.recv().expect("wait for blocked index");

    let started = std::time::Instant::now();
    let chunks = [(&chunk_hash, data.as_slice())];
    let stage = staging.stage_chunks_batch(&chunks, &file_hash, 0);
    let heartbeat = async {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        started.elapsed()
    };
    let (stage_result, heartbeat_elapsed) = tokio::join!(stage, heartbeat);
    stage_result.expect("stage after index unblocks");
    blocker.join().expect("join index blocker");

    assert!(
        heartbeat_elapsed < std::time::Duration::from_millis(150),
        "staging blocked the async runtime for {heartbeat_elapsed:?}"
    );
}

#[tokio::test]
async fn readonly_stats_include_pending_current_segment_payloads() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let (chunk_hash, data) = make_chunk(17, 4096);
    let file_hash = compute_data_hash(&data);

    {
        let staging = StagingArea::open(root.clone()).await.expect("open rw");
        staging
            .pre_register_file(&file_hash, data.len() as u64)
            .expect("register file");
        staging
            .stage_chunks_batch(&[(&chunk_hash, data.as_slice())], &file_hash, 0)
            .await
            .expect("stage pending chunk");
        staging.flush_pending().await.expect("flush pending");
        staging.close().await.expect("close rw");
    }

    let staging = StagingAreaReadOnly::open(root).await.expect("open ro");
    let stats = staging.stats().expect("read stats");
    assert_eq!(stats.current_segment_bytes, data.len() as u64 + 8);
    assert_eq!(stats.total_staged_bytes, data.len() as u64 + 8);
    assert_eq!(stats.chunk_count, 1);
    assert_eq!(stats.live_bytes, data.len() as u64 + 8);
    assert_eq!(stats.dead_bytes, 0);
}

pub(super) async fn stage_chunks_as_synthetic_file(
    staging: &StagingArea,
    chunks: &[(MerkleHash, Vec<u8>)],
) -> MerkleHash {
    let total_bytes: u64 = chunks.iter().map(|(_, d)| d.len() as u64).sum();
    let mut hasher = blake3::Hasher::new();
    for (_, data) in chunks {
        hasher.update(data);
    }
    let file_hash = MerkleHash::from(*hasher.finalize().as_bytes());
    staging
        .pre_register_file(&file_hash, total_bytes)
        .expect("pre-register");

    let refs: Vec<(&MerkleHash, &[u8])> = chunks.iter().map(|(h, d)| (h, d.as_slice())).collect();
    staging
        .stage_chunks_batch(&refs, &file_hash, 0)
        .await
        .expect("batch stage");
    file_hash
}

async fn stage_chunks_as_published_file(
    staging: &StagingArea,
    chunks: &[(MerkleHash, Vec<u8>)],
) -> MerkleHash {
    let file_hash = stage_chunks_as_synthetic_file(staging, chunks).await;
    let chunk_pairs = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect::<Vec<_>>();
    let file_size = chunk_pairs.iter().map(|(_, size)| *size).sum();
    let recipe = crate::recipe::FileRecipe::from_staged_chunks(
        crate::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        file_hash,
        file_size,
        &chunk_pairs,
    )
    .expect("published test recipe");
    staging
        .publish_verified_recipe_lease(
            &PathBuf::from(format!("published-{}.bin", file_hash.hex())),
            &recipe,
        )
        .expect("publish test recipe");
    file_hash
}

fn corrupt_first_chunk_size(root: &std::path::Path, file_hash: &MerkleHash) {
    let conn = rusqlite::Connection::open(root.join("index.db")).expect("open raw index db");
    let fh: [u8; 32] = (*file_hash).into();
    let committed = conn
        .execute(
            "UPDATE chunks
                 SET size = size + 1
                 WHERE file_hash = ?1 AND chunk_index = 0",
            rusqlite::params![fh.as_slice()],
        )
        .expect("corrupt committed first chunk size");
    let pending = conn
        .execute(
            "UPDATE pending_chunks
                 SET size = size + 1
                 WHERE file_hash = ?1 AND chunk_index = 0",
            rusqlite::params![fh.as_slice()],
        )
        .expect("corrupt pending first chunk size");
    assert_eq!(committed + pending, 1);
}

fn assert_prepared_xorb_without_file_coverage_error(error: StagingError) {
    assert!(
        matches!(
            error,
            StagingError::StagingCorrupt(ref message)
                if message.contains("prepared xorb") && message.contains("does not cover file")
        ),
        "unexpected error: {error}"
    );
}

#[tokio::test]
async fn released_upgrade_and_failed_compaction_preserve_real_payload_reads() {
    for fail_commit in [false, true] {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("staging");
        let staging = StagingArea::open(root.clone()).await.expect("staging");
        let (hash, data) = make_chunk(123, 4096);
        let file = MerkleHash::from(*blake3::hash(&data).as_bytes());
        staging
            .pre_register_file(&file, data.len() as u64)
            .expect("file");
        staging
            .stage_chunks_batch(&[(&hash, data.as_slice())], &file, 0)
            .await
            .expect("payload");
        staging
            .register_file(&file, data.len() as u64, &[(hash, data.len() as u64)])
            .expect("promote");
        let (dead_hash, dead_data) = make_chunk(124, 8192);
        let dead_file = MerkleHash::from(*blake3::hash(&dead_data).as_bytes());
        staging
            .pre_register_file(&dead_file, dead_data.len() as u64)
            .expect("dead file");
        staging
            .stage_chunks_batch(&[(&dead_hash, dead_data.as_slice())], &dead_file, 0)
            .await
            .expect("dead payload");
        let old = lock_index(&staging.index)
            .expect("index")
            .locate(&hash.into())
            .expect("locator")
            .expect("old payload");
        {
            let mut writer = staging.writer.lock().await;
            seal_current_segment_blocking(
                staging.root(),
                &staging.index,
                &staging.cfg,
                None,
                &mut writer,
            )
            .expect("seal");
        }
        staging
            .unregister_file(&dead_file)
            .expect("retire dead file");
        if fail_commit {
            lock_index(&staging.index).expect("index").connection().execute_batch(
            "CREATE TEMP TRIGGER reject_compaction BEFORE UPDATE ON chunk_payloads BEGIN SELECT RAISE(ABORT, 'compaction failure'); END;"
        ).expect("inject commit failure");
        }
        let result = staging.compact_force().await;
        let expected_outcome = if fail_commit {
            matches!(result, Err(StagingError::Io(ref source)) if source.get_ref().is_some_and(|source| source.is::<rusqlite::Error>()))
        } else {
            result.is_ok_and(|stats| stats.segments_compacted == 1)
        };
        let currents = lock_index(&staging.index)
            .expect("index")
            .all_segments()
            .expect("segments")
            .into_iter()
            .filter(|(_, sealed, _)| sealed.is_none())
            .count();
        staging.close().await.expect("close");
        if !fail_commit {
            let connection =
                rusqlite::Connection::open(root.join("index.db")).expect("released database");
            connection.execute("UPDATE chunk_payloads SET segment_id = ?1, segment_offset = ?2 WHERE chunk_hash = ?3", rusqlite::params![old.segment_id, old.offset, <[u8; 32]>::from(hash).as_slice()]).expect("released stale inventory");
            connection
                .execute_batch("DROP TABLE external_publications;")
                .unwrap();
            connection
                .execute(
                    "UPDATE staging_meta SET value = '1' WHERE key = 'layout_version'",
                    [],
                )
                .expect("released admission");
        }
        let actual = if fail_commit {
            let reopened = StagingArea::open(root.clone())
                .await
                .expect("recover failed compaction");
            let bytes = reopened
                .get_chunk(&hash)
                .await
                .expect("read original bytes");
            reopened.close().await.expect("close recovered");
            bytes
        } else {
            let upgraded = StagingAreaReadOnly::open(root.clone())
                .await
                .expect("upgrade shared reader");
            upgraded
                .get_chunk(&hash)
                .await
                .expect("read upgraded bytes")
        };
        let sealed_files = std::fs::read_dir(root.join("segments"))
            .expect("segments")
            .map(|entry| entry.expect("entry").file_name())
            .filter(|name| {
                name.to_str()
                    .is_some_and(|name| name.len() == 20 && name.ends_with(".seg"))
            })
            .count();
        assert!(
            expected_outcome
                && currents == 1
                && sealed_files == 1
                && actual.as_ref().is_some_and(|bytes| bytes.as_ref() == data)
        );
    }
}

#[tokio::test]
async fn segment_reuse_survives_retirement_compaction_and_reopen() {
    for (seal_before_retirement, compact) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let tmp = tempfile::tempdir().expect("tempdir");
        let source = tmp.path().join("source.bin");
        let content = b"segment reuse lifetime".repeat(64 * 1024);
        std::fs::write(&source, &content).expect("source");
        let root = tmp.path().join("staging");
        let staging = StagingArea::open(root.clone()).await.expect("staging");
        let first = stream::stage_file_streaming(
            &source,
            tmp.path(),
            &staging,
            stream::StreamStageProgress::default(),
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect("source recipe");
        if compact {
            let mut writer = staging.writer.lock().await;
            seal_current_segment_blocking(
                staging.root(),
                &staging.index,
                &staging.cfg,
                None,
                &mut writer,
            )
            .expect("seal source segment");
        }
        let term = staging.recipe_page(&first.recipe, 0).expect("page").chunks[0];
        let bytes = &content[term.offset as usize..(term.offset + term.len) as usize];
        let incoming = bytes.repeat(2);
        let file_hash = MerkleHash::from(*blake3::hash(&incoming).as_bytes());
        let mut recorder = recipe::RecipeRecorder::new(first.recipe.policy());
        recorder
            .record(term.chunk_hash, term.len)
            .expect("first occurrence");
        recorder
            .record(term.chunk_hash, term.len)
            .expect("repeat occurrence");
        let recipe = recorder
            .seal(file_hash, incoming.len() as u64)
            .expect("recipe");
        let preparation = staging.create_add_preparation().expect("preparation");
        let batch = staging.create_batch().expect("batch");
        staging
            .attach_add_preparation_batch(&preparation, &batch)
            .expect("attach");
        staging
            .append_recipe_recording_terms(&batch, 0, 0, &[(term.chunk_hash, term.len); 2])
            .expect("occurrences");
        let claims = staging
            .claim_prepared_chunks(&preparation, &batch, &[(term.chunk_hash, term.len); 2])
            .expect("segment claims");
        if seal_before_retirement {
            staging
                .pre_register_file(&file_hash, recipe.file_size())
                .expect("file");
            staging
                .record_verified_recipe_lease(&batch, Path::new("reuse.bin"), &recipe)
                .expect("seal incoming");
            staging
                .finalize_add_preparation(&preparation)
                .expect("finalize");
        }
        staging
            .rollback_batch(&first.batch_id)
            .expect("retire original");
        let read = staging
            .get_chunks_batch(&[term.chunk_hash; 2])
            .await
            .expect("read retained payload");
        if !seal_before_retirement {
            staging
                .pre_register_file(&file_hash, recipe.file_size())
                .expect("file");
            staging
                .record_verified_recipe_lease(&batch, Path::new("reuse.bin"), &recipe)
                .expect("seal incoming");
            staging
                .finalize_add_preparation(&preparation)
                .expect("finalize");
        }
        staging.mark_batch_published(&batch).expect("publish");
        staging
            .clean_abandoned(true)
            .await
            .expect("preserve owned segment");
        let reader_pool = ReaderPool::new(staging.root().join("segments"), 1);
        let locators = {
            let index = lock_index(&staging.index).expect("index");
            let locator = index
                .locate(&term.chunk_hash.into())
                .expect("locator")
                .expect("payload");
            [StagedChunkLocator {
                hash: term.chunk_hash,
                size: term.len,
                locator,
            }; 2]
        };
        let pinned = pin_segment_read_groups(&reader_pool, &locators).expect("pin readers");
        let compacted = staging.compact_force().await.expect("compact");
        let current_id = staging.writer.lock().await.segment_id();
        reader_pool.get(current_id).expect("evict old pool entry");
        let captured_read = read_located_staged_chunks_batch(pinned, None, &locators)
            .await
            .expect("read captured bytes after unlink");
        let after_compaction = staging
            .get_chunks_batch(&[term.chunk_hash; 2])
            .await
            .expect("read compacted");
        staging.close().await.expect("close");
        let reopened = StagingArea::open(root).await.expect("reopen");
        let recovered = reopened
            .get_chunks_batch(&[term.chunk_hash; 2])
            .await
            .expect("read recovered");
        reopened
            .release_published_path(Path::new("reuse.bin"), &file_hash)
            .expect("release final owner");
        reopened.sweep_orphans().expect("sweep retired bytes");
        let retired = reopened
            .get_chunk(&term.chunk_hash)
            .await
            .expect("retired lookup");
        reopened.close().await.expect("close recovered");
        assert!(
            claims
                .iter()
                .all(|claim| matches!(claim, index::PreparedChunkClaim::Segment))
                && read.iter().all(|(_, data)| data.as_ref() == bytes)
                && after_compaction == read
                && captured_read == read
                && recovered == read
                && compacted.segments_compacted == u64::from(compact)
                && retired.is_none()
        );
    }
}

#[tokio::test]
async fn prepared_reuse_survives_original_rollback_until_new_owner_retires() {
    for publish in [false, true] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("first.bin");
        let content = b"prepared reuse lifetime".repeat(64 * 1024);
        std::fs::write(&path, &content).expect("source file");
        let staging = StagingArea::open(tmp.path().join("staging"))
            .await
            .expect("staging");
        let first = stream::stage_file_streaming(
            &path,
            tmp.path(),
            &staging,
            stream::StreamStageProgress {
                xorb_builder: Some(stream::StreamStageXorbBuilder::new(
                    1,
                    crab_xet::xorb::builder::XorbBuilder::new,
                )),
                ..stream::StreamStageProgress::default()
            },
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect("first prepared recipe");
        let terms = staging
            .recipe_page(&first.recipe, 0)
            .expect("recipe page")
            .chunks;
        let chunks = terms
            .iter()
            .map(|term| (term.chunk_hash, term.len))
            .collect::<Vec<_>>();
        let preparation = staging
            .create_add_preparation()
            .expect("reusing preparation");
        let batch = staging.create_batch().expect("reusing batch");
        staging
            .attach_add_preparation_batch(&preparation, &batch)
            .expect("attach batch");
        staging
            .append_recipe_recording_terms(&batch, 0, 0, &chunks)
            .expect("record occurrences");
        let claims = staging
            .claim_prepared_chunks(&preparation, &batch, &chunks)
            .expect("claim reusable bytes");
        staging
            .rollback_batch(&first.batch_id)
            .expect("retire original recipe");
        let hashes = chunks.iter().map(|(hash, _)| *hash).collect::<Vec<_>>();
        let retained = staging.get_chunks_batch(&hashes).await;
        let sealed_retained = if publish {
            let file_hash = first.recipe.file_hash();
            staging
                .pre_register_file(&file_hash, first.recipe.file_size())
                .expect("register reused file");
            staging
                .record_verified_recipe_lease(&batch, Path::new("second.bin"), &first.recipe)
                .expect("seal reused recipe");
            staging
                .finalize_add_preparation(&preparation)
                .expect("transfer preparation ownership");
            staging
                .mark_batch_published(&batch)
                .expect("publish reused recipe");
            let sealed = staging
                .get_chunks_batch(&hashes)
                .await
                .expect("published reused bytes");
            let unchanged = sealed == *retained.as_ref().expect("retained reusable bytes");
            staging
                .release_published_path(Path::new("second.bin"), &file_hash)
                .expect("release published owner");
            unchanged
        } else {
            staging
                .abort_add_preparation(&preparation)
                .expect("abort reusing preparation");
            true
        };
        let retired = staging
            .get_chunk(&hashes[0])
            .await
            .expect("read after retirement");
        staging.close().await.expect("close staging");
        let expected = terms
            .iter()
            .map(|term| &content[term.offset as usize..(term.offset + term.len) as usize])
            .collect::<Vec<_>>();
        assert!(
            claims
                .iter()
                .all(|claim| matches!(claim, index::PreparedChunkClaim::Prepared(_)))
                && retained
                    .expect("reused payload must survive original rollback")
                    .iter()
                    .map(|(_, bytes)| bytes.as_ref())
                    .collect::<Vec<_>>()
                    == expected
                && sealed_retained
                && retired.is_none()
        );
    }
}

fn prepared_plan_for_first_chunk(
    file_hash: MerkleHash,
    total_bytes: u64,
    chunk_pairs: &[(MerkleHash, u64)],
    xorb_hash: MerkleHash,
    payload: &[u8],
) -> push_plan::FilePushPlan {
    let mut plan =
        push_plan::FilePushPlan::new_verified_staging(file_hash, total_bytes, chunk_pairs);
    plan.prepared_xorbs.push(push_plan::PlannedXorb {
        hash: xorb_hash.hex(),
        payload_hash: blake3::hash(payload).to_hex().to_string(),
        bytes: payload.len() as u64,
        upload: true,
        placements: vec![push_plan::PlannedPlacement {
            chunk_hash: chunk_pairs[0].0.hex(),
            xorb_hash: xorb_hash.hex(),
            chunk_index: 0,
            uncompressed_size: u32::try_from(chunk_pairs[0].1).expect("chunk size fits u32"),
        }],
    });
    plan
}

fn build_xorb_for_chunks(
    chunks: &[(MerkleHash, Vec<u8>)],
) -> (
    Bytes,
    MerkleHash,
    Vec<crab_xet::xorb::format::ChunkPlacement>,
) {
    let mut builder = crab_xet::xorb::builder::XorbBuilder::new();
    for (hash, data) in chunks {
        builder
            .push(
                &crab_xet::xorb::format::Chunk {
                    hash: *hash,
                    data: Bytes::from(data.clone()),
                },
                crab_xet::xorb::builder::RunId(0),
            )
            .expect("push test chunk");
    }
    let mut results = builder.finalize().expect("finalize test xorb");
    assert_eq!(results.len(), 1);
    let result = results.pop().expect("one test xorb");
    (result.bytes, result.hash, result.placements)
}

fn prepared_plan_for_xorb(
    file_hash: MerkleHash,
    chunk_pairs: &[(MerkleHash, u64)],
    xorb_bytes: &Bytes,
    xorb_hash: MerkleHash,
    placements: &[crab_xet::xorb::format::ChunkPlacement],
) -> push_plan::FilePushPlan {
    let total_bytes = chunk_pairs.iter().map(|(_, size)| *size).sum();
    let mut plan =
        push_plan::FilePushPlan::new_verified_staging(file_hash, total_bytes, chunk_pairs);
    plan.prepared_xorbs.push(push_plan::PlannedXorb {
        hash: xorb_hash.hex(),
        payload_hash: blake3::hash(xorb_bytes).to_hex().to_string(),
        bytes: xorb_bytes.len() as u64,
        upload: true,
        placements: placements
            .iter()
            .map(push_plan::PlannedPlacement::from_placement)
            .collect(),
    });
    plan
}

#[tokio::test]
async fn segment_authority_proof_pages_the_canonical_recipe() {
    let chunks = (0..=crate::recipe::RECIPE_PAGE_ENTRIES as u32)
        .map(|index| make_chunk(10_000 + index, 64))
        .collect::<Vec<_>>();
    let chunk_pairs = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect::<Vec<_>>();
    let mut file_hasher = blake3::Hasher::new();
    for (_, data) in &chunks {
        file_hasher.update(data);
    }
    let file_hash = MerkleHash::from(*file_hasher.finalize().as_bytes());
    let file_size = chunk_pairs.iter().map(|(_, size)| *size).sum();
    let recipe = crate::recipe::FileRecipe::from_staged_chunks(
        crate::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        file_hash,
        file_size,
        &chunk_pairs,
    )
    .expect("valid multi-page recipe");
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open staging");
    staging
        .pre_register_file(&file_hash, file_size)
        .expect("pre-register");
    let refs = chunks
        .iter()
        .map(|(hash, data)| (hash, data.as_slice()))
        .collect::<Vec<_>>();
    staging
        .stage_chunks_batch(&refs, &file_hash, 0)
        .await
        .expect("stage recipe chunks");
    staging.flush_pending().await.expect("flush");
    staging
        .publish_verified_recipe_lease(Path::new("paged-authority.bin"), &recipe)
        .expect("publish recipe");
    assert!(
        staging
            .has_complete_segment_authority_for_recipe(&recipe)
            .expect("complete segment authority")
    );

    let connection =
        rusqlite::Connection::open(tmp.path().join("index.db")).expect("open raw index");
    let file_hash_bytes: [u8; 32] = file_hash.into();
    let removed = connection
        .execute(
            "DELETE FROM pending_chunks WHERE file_hash = ?1 AND chunk_index = ?2",
            rusqlite::params![
                file_hash_bytes.as_slice(),
                crate::recipe::RECIPE_PAGE_ENTRIES as i64
            ],
        )
        .expect("remove second-page segment row");
    assert_eq!(removed, 1);
    assert!(
        !staging
            .has_complete_segment_authority_for_recipe(&recipe)
            .expect("incomplete segment authority")
    );
}

async fn prepared_residual_fixture() -> (tempfile::TempDir, Vec<(MerkleHash, Vec<u8>)>, Bytes) {
    let chunks = (0..8)
        .map(|index| make_chunk(100 + index, 4096))
        .collect::<Vec<_>>();
    let chunk_pairs = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect::<Vec<_>>();
    let total_bytes = chunk_pairs.iter().map(|(_, size)| *size).sum();
    let mut file_hasher = blake3::Hasher::new();
    for (_, data) in &chunks {
        file_hasher.update(data);
    }
    let file_hash = MerkleHash::from(*file_hasher.finalize().as_bytes());
    let recipe = crate::recipe::FileRecipe::from_staged_chunks(
        crate::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        file_hash,
        total_bytes,
        &chunk_pairs,
    )
    .expect("valid residual recipe");
    let (xorb_bytes, xorb_hash, placements) = build_xorb_for_chunks(&chunks);
    let plan = prepared_plan_for_xorb(file_hash, &chunk_pairs, &xorb_bytes, xorb_hash, &placements);
    let tmp = tempfile::tempdir().expect("tempdir");
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging");
        staging
            .pre_register_file(&file_hash, total_bytes)
            .expect("pre-register");
        let refs = chunks
            .iter()
            .map(|(hash, data)| (hash, data.as_slice()))
            .collect::<Vec<_>>();
        staging
            .stage_chunks_batch(&refs, &file_hash, 0)
            .await
            .expect("stage chunks");
        staging.flush_pending().await.expect("flush");
        staging
            .publish_verified_recipe_lease(Path::new("prepared-residual.bin"), &recipe)
            .expect("publish residual recipe");
        push_plan::write_prepared_xorb(staging.root(), &xorb_hash, xorb_bytes.clone())
            .await
            .expect("write prepared xorb");
        staging
            .write_file_push_plan(&plan)
            .await
            .expect("write prepared plan");
        staging.close().await.expect("close staging");
    }
    {
        let connection =
            rusqlite::Connection::open(tmp.path().join("index.db")).expect("open raw index");
        let file_hash_bytes: [u8; 32] = file_hash.into();
        connection
            .execute(
                "DELETE FROM chunks WHERE file_hash = ?1",
                rusqlite::params![file_hash_bytes.as_slice()],
            )
            .expect("remove segment authority");
        connection
            .execute(
                "DELETE FROM pending_chunks WHERE file_hash = ?1",
                rusqlite::params![file_hash_bytes.as_slice()],
            )
            .expect("remove pending segment authority");
    }

    (tmp, chunks, xorb_bytes)
}

#[tokio::test(flavor = "multi_thread")]
async fn prepared_residual_plan_reads_each_unique_source_once() {
    let (tmp, chunks, xorb_bytes) = prepared_residual_fixture().await;
    let chunk_pairs = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect::<Vec<_>>();
    let metrics = Arc::new(CountingMetrics::default());
    let mut staging = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open staging readonly");
    staging.set_metrics(Arc::clone(&metrics));
    let mut plan = staging
        .begin_coalesced_chunk_read_plan()
        .expect("begin coalesced reads");
    for (hash, size) in &chunk_pairs {
        plan.append(&[(*hash, *size, 7u64)])
            .expect("append one residual page");
    }
    let decoded = plan
        .read_next(1, 1)
        .await
        .expect("read prepared source")
        .expect("one source group");
    assert_eq!(decoded.len(), chunks.len());
    for (_, _, data) in decoded {
        assert!(
            data.try_into_mut().is_ok(),
            "each decoded chunk must own its allocation instead of retaining the source xorb"
        );
    }
    assert!(
        plan.read_next(1, 1)
            .await
            .expect("finish residual plan")
            .is_none(),
        "one source xorb must produce one read unit"
    );
    assert_eq!(
        metrics.prepared_source_counts(),
        (1, xorb_bytes.len() as u64, 1),
        "the complete prepared source is opened once under a one-reader bound"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn bounded_prepared_reads_detach_batches_and_reopen_after_drop() {
    let (tmp, chunks, xorb_bytes) = prepared_residual_fixture().await;
    let metrics = Arc::new(CountingMetrics::default());
    let mut staging = StagingAreaReadOnly::open(tmp.path().to_owned())
        .await
        .unwrap();
    staging.set_metrics(metrics.clone());
    for stop_early in [true, false] {
        let mut plan = staging.begin_coalesced_chunk_read_plan().unwrap();
        let requests = chunks
            .iter()
            .map(|(hash, data)| (*hash, data.len() as u64, 7))
            .collect::<Vec<_>>();
        plan.append(&requests).unwrap();
        let mut actual = Vec::new();
        let mut batch_sizes = Vec::new();
        while let Some(batch) = plan.read_next_bounded(2, 8192).await.unwrap() {
            batch_sizes.push(batch.len());
            for (context, hash, data) in batch {
                assert_eq!(context, 7);
                assert!(
                    data.is_unique(),
                    "decoded batches cannot retain the source allocation"
                );
                actual.push((hash, data.to_vec()));
            }
            if stop_early {
                break;
            }
        }
        if !stop_early {
            assert_eq!((batch_sizes, actual), (vec![2; 4], chunks.clone()));
        }
    }
    assert_eq!(
        metrics.prepared_source_counts(),
        (2, 2 * xorb_bytes.len() as u64, 1)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn bounded_prepared_reads_reject_changed_payload_before_returning_chunks() {
    let (tmp, chunks, _) = prepared_residual_fixture().await;
    let staging = StagingAreaReadOnly::open(tmp.path().to_owned())
        .await
        .unwrap();
    let mut plan = staging.begin_coalesced_chunk_read_plan().unwrap();
    plan.append(&[(chunks[0].0, chunks[0].1.len() as u64, 0)])
        .unwrap();
    let files = std::fs::read_dir(tmp.path().join("push-plans/payloads"))
        .unwrap()
        .flat_map(|directory| std::fs::read_dir(directory.unwrap().path()).unwrap())
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 1);
    let mut bytes = std::fs::read(&files[0]).unwrap();
    bytes[0] ^= 1;
    std::fs::write(&files[0], bytes).unwrap();
    assert!(matches!(
        plan.read_next_bounded(2, 8192).await,
        Err(StagingError::StagingCorrupt(_))
    ));
}

#[test]
fn cancelled_bounded_read_resumes_its_queued_source() {
    use std::future::{Future, poll_fn};
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let (tmp, chunks, _) = runtime.block_on(prepared_residual_fixture());
    let staging = runtime
        .block_on(StagingAreaReadOnly::open(tmp.path().to_owned()))
        .unwrap();
    let mut plan = staging.begin_coalesced_chunk_read_plan().unwrap();
    let requests = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64, 0))
        .collect::<Vec<_>>();
    plan.append(&requests).unwrap();
    let (release, wait) = std::sync::mpsc::channel();
    let (ready, started) = std::sync::mpsc::channel();
    let blocker = runtime.handle().spawn_blocking(move || {
        ready.send(()).unwrap();
        let _ = wait.recv();
    });
    started.recv().unwrap();
    runtime.block_on(async {
        // Keep verification queued so cancellation occurs after source
        // ownership is captured and before its worker can return a batch.
        let mut read = Box::pin(plan.read_next_bounded(2, 8192));
        poll_fn(|cx| {
            assert!(read.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        drop(read);
        #[cfg(unix)]
        for directory in std::fs::read_dir(tmp.path().join("push-plans/payloads")).unwrap() {
            for entry in std::fs::read_dir(directory.unwrap().path()).unwrap() {
                std::fs::remove_file(entry.unwrap().path()).unwrap();
            }
        }
        release.send(()).unwrap();
        let mut actual = Vec::new();
        while let Some(batch) = plan.read_next_bounded(1, 4096).await.unwrap() {
            assert_eq!(
                batch.len(),
                1,
                "resuming with a smaller budget must bound the queued result"
            );
            actual.extend(
                batch
                    .into_iter()
                    .map(|(_, hash, data)| (hash, data.to_vec())),
            );
        }
        assert_eq!(actual, chunks);
        blocker.await.unwrap();
    });
}

fn insert_extra_prepared_xorb_row(
    root: &std::path::Path,
    _file_hash: MerkleHash,
    planned: &push_plan::PlannedXorb,
) {
    let conn = rusqlite::Connection::open(root.join("index.db")).expect("open raw index db");
    let xorb_hash = planned.hash().expect("planned xorb hash");
    let xh: [u8; 32] = xorb_hash.into();
    let payload_hash = planned.payload_hash_bytes().expect("payload hash");
    conn.execute(
        "INSERT INTO prepared_payloads (xorb_hash, payload_hash, bytes)
             VALUES (?1, ?2, ?3)",
        rusqlite::params![
            xh.as_slice(),
            payload_hash.as_slice(),
            i64::try_from(planned.bytes).expect("prepared bytes fit sqlite"),
        ],
    )
    .expect("insert extra prepared payload");
}

fn insert_invalid_prepared_xorb_key_row(root: &std::path::Path, _file_hash: MerkleHash) {
    let conn = rusqlite::Connection::open(root.join("index.db")).expect("open raw index db");
    let payload_hash = blake3::hash(b"invalid indexed prepared row");
    conn.execute(
        "INSERT INTO prepared_payloads (xorb_hash, payload_hash, bytes)
             VALUES (?1, ?2, ?3)",
        rusqlite::params![b"bad".as_slice(), payload_hash.as_bytes().as_slice(), 0_i64,],
    )
    .expect("insert invalid prepared payload key");
}

fn corrupt_indexed_prepared_xorb_row_bytes(
    root: &std::path::Path,
    _file_hash: MerkleHash,
    xorb_hash: MerkleHash,
) {
    let conn = rusqlite::Connection::open(root.join("index.db")).expect("open raw index db");
    let xh: [u8; 32] = xorb_hash.into();
    let updated = conn
        .execute(
            "UPDATE prepared_payloads SET bytes = bytes + 1 WHERE xorb_hash = ?1",
            rusqlite::params![xh.as_slice()],
        )
        .expect("corrupt prepared payload row bytes");
    assert_eq!(updated, 1);
}

/// Open a fresh writable staging area, stage `chunks`, flush, close,
/// then reopen read-only. Returns the read-only handle plus the
/// owned tempdir (kept alive by the caller).
///
/// Uses `stage_chunks_batch` under a synthetic file so each chunk
/// gets a distinct `(file_hash, chunk_index)` key in
/// `pending_chunks`.
async fn populate_and_reopen(
    chunks: &[(MerkleHash, Vec<u8>)],
) -> (StagingAreaReadOnly, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging rw");
        stage_chunks_as_synthetic_file(&staging, chunks).await;
        staging.flush_pending().await.expect("flush");
        staging.close().await.expect("close");
    }
    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open ro");
    (ro, tmp)
}

#[tokio::test(flavor = "multi_thread")]
async fn file_push_plan_is_loaded_from_index_without_json_cache() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks = [make_chunk(90, 4096), make_chunk(91, 4096)];
    let total_bytes: u64 = chunks.iter().map(|(_, data)| data.len() as u64).sum();
    let chunk_pairs: Vec<(MerkleHash, u64)> = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();

    let file_hash;
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging");
        file_hash = stage_chunks_as_published_file(&staging, &chunks).await;
        staging.flush_pending().await.expect("flush");
        let plan =
            push_plan::FilePushPlan::new_verified_staging(file_hash, total_bytes, &chunk_pairs);
        staging
            .write_file_push_plan(&plan)
            .await
            .expect("write file push plan");
        staging.close().await.expect("close staging");
    }

    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open readonly");
    let loaded = ro
        .load_file_push_plan(&file_hash)
        .await
        .expect("load DB push plan")
        .expect("push plan should exist in index");

    assert!(loaded.staged_chunk_sequence_verified);
    assert_eq!(loaded.file_hash().expect("file hash"), file_hash);
    assert_eq!(loaded.file_size, total_bytes);
    assert_eq!(loaded.chunk_count, chunk_pairs.len() as u64);
    assert_eq!(
        loaded.sequence_hash().expect("sequence hash"),
        push_plan::chunk_sequence_hash(&chunk_pairs)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn push_plan_stats_reads_index_when_json_cache_is_missing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks = [make_chunk(104, 4096), make_chunk(105, 4096)];
    let total_bytes: u64 = chunks.iter().map(|(_, data)| data.len() as u64).sum();
    let chunk_pairs: Vec<(MerkleHash, u64)> = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();

    let file_hash;
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging");
        file_hash = stage_chunks_as_published_file(&staging, &chunks).await;
        staging.flush_pending().await.expect("flush");
        let plan =
            push_plan::FilePushPlan::new_verified_staging(file_hash, total_bytes, &chunk_pairs);
        staging
            .write_file_push_plan(&plan)
            .await
            .expect("write file push plan");
        staging.close().await.expect("close staging");
    }

    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open readonly");
    let stats = ro
        .push_plan_stats(push_plan::PushPlanSummaryOptions::default())
        .await
        .expect("summarize indexed push plans");

    assert_eq!(stats.plan_files, 1);
    assert_eq!(stats.invalid_plan_files, 0);
    assert_eq!(stats.planned_file_bytes, total_bytes);
    assert_eq!(stats.planned_chunks, chunk_pairs.len() as u64);
}

#[tokio::test(flavor = "multi_thread")]
async fn push_plan_stats_verifies_indexed_prepared_xorb_payload() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks = [make_chunk(106, 4096), make_chunk(107, 4096)];
    let chunk_pairs: Vec<(MerkleHash, u64)> = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();

    let file_hash;
    let xorb_len;
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging");
        file_hash = stage_chunks_as_published_file(&staging, &chunks).await;
        staging.flush_pending().await.expect("flush");
        let (xorb_bytes, xorb_hash, placements) = build_xorb_for_chunks(&chunks);
        xorb_len = xorb_bytes.len() as u64;
        push_plan::write_prepared_xorb(staging.root(), &xorb_hash, xorb_bytes.clone())
            .await
            .expect("write prepared xorb");
        let plan =
            prepared_plan_for_xorb(file_hash, &chunk_pairs, &xorb_bytes, xorb_hash, &placements);
        staging
            .write_file_push_plan(&plan)
            .await
            .expect("write file push plan");
        staging.close().await.expect("close staging");
    }

    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open readonly");
    let stats = ro
        .push_plan_stats(push_plan::PushPlanSummaryOptions {
            verify_prepared_xorbs: true,
        })
        .await
        .expect("summarize indexed push plans");

    assert!(stats.verified_prepared_xorbs);
    assert_eq!(stats.plan_files, 1);
    assert_eq!(stats.prepared_xorbs, 1);
    assert_eq!(stats.indexed_prepared_xorbs, 1);
    assert_eq!(stats.orphaned_indexed_prepared_xorbs, 0);
    assert_eq!(stats.invalid_indexed_prepared_xorbs, 0);
    assert_eq!(stats.verified_prepared_xorb_files, 1);
    assert_eq!(stats.verified_prepared_xorb_file_bytes, xorb_len);
    assert_eq!(stats.payload_hash_mismatched_prepared_xorb_files, 0);
    assert_eq!(stats.corrupt_prepared_xorb_files, 0);
    assert_eq!(stats.metadata_mismatched_prepared_xorb_files, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn push_plan_stats_reports_orphaned_indexed_prepared_xorb_rows() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks = [make_chunk(116, 4096), make_chunk(117, 4096)];
    let chunk_pairs: Vec<(MerkleHash, u64)> = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();

    let file_hash;
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging");
        file_hash = stage_chunks_as_published_file(&staging, &chunks).await;
        staging.flush_pending().await.expect("flush");
        let (xorb_bytes, xorb_hash, placements) = build_xorb_for_chunks(&chunks);
        push_plan::write_prepared_xorb(staging.root(), &xorb_hash, xorb_bytes.clone())
            .await
            .expect("write prepared xorb");
        let plan =
            prepared_plan_for_xorb(file_hash, &chunk_pairs, &xorb_bytes, xorb_hash, &placements);
        staging
            .write_file_push_plan(&plan)
            .await
            .expect("write file push plan");
        staging.close().await.expect("close staging");
    }

    let extra_payload = Bytes::from_static(b"extra indexed prepared row");
    let extra_plan = prepared_plan_for_first_chunk(
        file_hash,
        chunk_pairs.iter().map(|(_, size)| *size).sum(),
        &chunk_pairs,
        MerkleHash::from([0xB3; 32]),
        &extra_payload,
    );
    let extra_planned_xorb = extra_plan
        .prepared_xorbs
        .first()
        .expect("extra prepared xorb");
    insert_extra_prepared_xorb_row(tmp.path(), file_hash, extra_planned_xorb);

    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open readonly");
    let stats = ro
        .push_plan_stats(push_plan::PushPlanSummaryOptions::default())
        .await
        .expect("summarize indexed push plans");

    assert_eq!(stats.plan_files, 1);
    assert_eq!(stats.prepared_xorbs, 1);
    assert_eq!(stats.indexed_prepared_xorbs, 2);
    assert_eq!(stats.orphaned_indexed_prepared_xorbs, 1);
    assert_eq!(stats.invalid_indexed_prepared_xorbs, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn push_plan_stats_reports_invalid_indexed_prepared_xorb_key_rows() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks = [make_chunk(118, 4096), make_chunk(119, 4096)];
    let total_bytes: u64 = chunks.iter().map(|(_, data)| data.len() as u64).sum();
    let chunk_pairs: Vec<(MerkleHash, u64)> = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();

    let file_hash;
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging");
        file_hash = stage_chunks_as_published_file(&staging, &chunks).await;
        staging.flush_pending().await.expect("flush");
        let plan =
            push_plan::FilePushPlan::new_verified_staging(file_hash, total_bytes, &chunk_pairs);
        staging
            .write_file_push_plan(&plan)
            .await
            .expect("write file push plan");
        staging.close().await.expect("close staging");
    }

    insert_invalid_prepared_xorb_key_row(tmp.path(), file_hash);

    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open readonly");
    let stats = ro
        .push_plan_stats(push_plan::PushPlanSummaryOptions::default())
        .await
        .expect("summarize indexed push plans");

    assert_eq!(stats.plan_files, 1);
    assert_eq!(stats.prepared_xorbs, 0);
    assert_eq!(stats.indexed_prepared_xorbs, 1);
    assert_eq!(stats.orphaned_indexed_prepared_xorbs, 0);
    assert_eq!(stats.invalid_indexed_prepared_xorbs, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn push_plan_stats_reports_payload_size_mismatch_from_canonical_metadata() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks = [make_chunk(120, 4096), make_chunk(121, 4096)];
    let chunk_pairs: Vec<(MerkleHash, u64)> = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();

    let file_hash;
    let xorb_hash;
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging");
        file_hash = stage_chunks_as_published_file(&staging, &chunks).await;
        staging.flush_pending().await.expect("flush");
        let (xorb_bytes, built_xorb_hash, placements) = build_xorb_for_chunks(&chunks);
        xorb_hash = built_xorb_hash;
        push_plan::write_prepared_xorb(staging.root(), &xorb_hash, xorb_bytes.clone())
            .await
            .expect("write prepared xorb");
        let plan =
            prepared_plan_for_xorb(file_hash, &chunk_pairs, &xorb_bytes, xorb_hash, &placements);
        staging
            .write_file_push_plan(&plan)
            .await
            .expect("write file push plan");
        staging.close().await.expect("close staging");
    }

    corrupt_indexed_prepared_xorb_row_bytes(tmp.path(), file_hash, xorb_hash);

    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open readonly");
    let stats = ro
        .push_plan_stats(push_plan::PushPlanSummaryOptions::default())
        .await
        .expect("summarize indexed push plans");

    assert_eq!(stats.plan_files, 1);
    assert_eq!(stats.prepared_xorbs, 1);
    assert_eq!(stats.indexed_prepared_xorbs, 1);
    assert_eq!(stats.orphaned_indexed_prepared_xorbs, 0);
    assert_eq!(stats.invalid_indexed_prepared_xorbs, 0);
    assert_eq!(stats.mismatched_prepared_xorb_files, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn indexed_file_push_plan_remains_bound_to_recipe_when_segment_rows_stale() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks = [make_chunk(98, 4096), make_chunk(99, 4096)];
    let total_bytes: u64 = chunks.iter().map(|(_, data)| data.len() as u64).sum();
    let chunk_pairs: Vec<(MerkleHash, u64)> = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();

    let file_hash;
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging");
        file_hash = stage_chunks_as_published_file(&staging, &chunks).await;
        staging.flush_pending().await.expect("flush");
        let plan =
            push_plan::FilePushPlan::new_verified_staging(file_hash, total_bytes, &chunk_pairs);
        staging
            .write_file_push_plan(&plan)
            .await
            .expect("write indexed plan");
        staging.close().await.expect("close staging");
    }

    corrupt_first_chunk_size(tmp.path(), &file_hash);

    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open readonly");
    let plan = ro
        .load_file_push_plan(&file_hash)
        .await
        .expect("load recipe-bound plan")
        .expect("recipe-bound plan exists");
    assert_eq!(
        plan.sequence_hash().expect("plan sequence"),
        push_plan::chunk_sequence_hash(&chunk_pairs)
    );
    let recipe = ro
        .published_recipe_for_file(&file_hash)
        .expect("load recipe")
        .expect("published recipe");
    assert!(
        !ro.has_complete_segment_authority_for_recipe(&recipe)
            .expect("check segment authority")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn file_push_plan_rejects_prepared_xorb_without_file_coverage() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks = [make_chunk(112, 4096), make_chunk(113, 4096)];
    let total_bytes: u64 = chunks.iter().map(|(_, data)| data.len() as u64).sum();
    let chunk_pairs: Vec<(MerkleHash, u64)> = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();

    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open staging");
    let file_hash = stage_chunks_as_published_file(&staging, &chunks).await;
    staging.flush_pending().await.expect("flush");
    let xorb_hash = MerkleHash::from([0xB1; 32]);
    let foreign_chunk = compute_data_hash(b"not part of this file");
    let mut plan =
        push_plan::FilePushPlan::new_verified_staging(file_hash, total_bytes, &chunk_pairs);
    plan.prepared_xorbs.push(push_plan::PlannedXorb {
        hash: xorb_hash.hex(),
        payload_hash: blake3::hash(b"unused payload").to_hex().to_string(),
        bytes: 14,
        upload: true,
        placements: vec![push_plan::PlannedPlacement {
            chunk_hash: foreign_chunk.hex(),
            xorb_hash: xorb_hash.hex(),
            chunk_index: 0,
            uncompressed_size: 14,
        }],
    });

    let error = staging
        .write_file_push_plan(&plan)
        .await
        .expect_err("plan with no file coverage should fail");
    assert_prepared_xorb_without_file_coverage_error(error);
}

#[tokio::test(flavor = "multi_thread")]
async fn prepared_cache_survives_stale_segment_rows_for_recipe_bound_source() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks = [make_chunk(108, 4096), make_chunk(109, 4096)];
    let chunk_pairs: Vec<(MerkleHash, u64)> = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();
    let file_hash;
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging");
        file_hash = stage_chunks_as_published_file(&staging, &chunks).await;
        staging.flush_pending().await.expect("flush");
        let (xorb_bytes, xorb_hash, placements) = build_xorb_for_chunks(&chunks);
        push_plan::write_prepared_xorb(staging.root(), &xorb_hash, xorb_bytes.clone())
            .await
            .expect("write prepared xorb");
        let plan =
            prepared_plan_for_xorb(file_hash, &chunk_pairs, &xorb_bytes, xorb_hash, &placements);
        staging
            .write_file_push_plan(&plan)
            .await
            .expect("write file push plan");
        assert!(
            !staging
                .load_prepared_xorb_cache_for_chunks(&chunk_pairs)
                .expect("load prepared cache")
                .is_empty()
        );
        staging.close().await.expect("close staging");
    }

    corrupt_first_chunk_size(tmp.path(), &file_hash);

    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("reopen staging");
    assert!(
        !staging
            .load_prepared_xorb_cache_for_chunks(&chunk_pairs)
            .expect("load recipe-bound prepared cache")
            .is_empty(),
        "prepared xorb authority is independent of mutable segment rows"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn replacing_file_push_plan_prunes_stale_prepared_xorb_payloads() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks = [make_chunk(102, 4096), make_chunk(103, 4096)];
    let chunk_pairs: Vec<(MerkleHash, u64)> = chunks
        .iter()
        .map(|(hash, data)| (*hash, data.len() as u64))
        .collect();
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open staging");
    let file_hash = stage_chunks_as_published_file(&staging, &chunks).await;
    staging.flush_pending().await.expect("flush");

    let (first_payload, first_xorb, first_placements) = build_xorb_for_chunks(&chunks[..1]);
    push_plan::write_prepared_xorb(staging.root(), &first_xorb, first_payload.clone())
        .await
        .expect("write first prepared xorb");
    let first_plan = prepared_plan_for_xorb(
        file_hash,
        &chunk_pairs,
        &first_payload,
        first_xorb,
        &first_placements,
    );
    staging
        .write_file_push_plan(&first_plan)
        .await
        .expect("write first push plan");
    assert!(push_plan::prepared_xorb_path(staging.root(), &first_xorb).exists());

    let (second_payload, second_xorb, second_placements) = build_xorb_for_chunks(&chunks);
    push_plan::write_prepared_xorb(staging.root(), &second_xorb, second_payload.clone())
        .await
        .expect("write second prepared xorb");
    let second_plan = prepared_plan_for_xorb(
        file_hash,
        &chunk_pairs,
        &second_payload,
        second_xorb,
        &second_placements,
    );
    staging
        .write_file_push_plan(&second_plan)
        .await
        .expect("replace push plan");

    assert!(!push_plan::prepared_xorb_path(staging.root(), &first_xorb).exists());
    assert!(push_plan::prepared_xorb_path(staging.root(), &second_xorb).exists());
}

#[tokio::test]
async fn writable_open_sweeps_unindexed_and_unsealed_prepared_bodies() {
    let tmp = tempfile::tempdir().expect("tempdir");
    StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("create staging")
        .close()
        .await
        .expect("close staging");
    let chunks = [make_chunk(104, 4096)];
    let (payload, xorb_hash, _) = build_xorb_for_chunks(&chunks);
    push_plan::write_prepared_xorb(tmp.path(), &xorb_hash, payload)
        .await
        .expect("write unindexed prepared body");
    let payload_path = push_plan::prepared_xorb_path(tmp.path(), &xorb_hash);
    let stream_temp = tmp
        .path()
        .join("stream-prepared-xorbs")
        .join("abandoned")
        .join("body.xorb");
    std::fs::create_dir_all(stream_temp.parent().expect("stream temp parent"))
        .expect("create stream temp parent");
    std::fs::write(&stream_temp, b"unsealed").expect("write stream temp");

    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("recover staging");

    assert!(!payload_path.exists());
    assert!(!stream_temp.exists());
    staging.close().await.expect("close recovered staging");
}

#[tokio::test]
async fn flush_pending_skips_when_no_bytes_are_pending() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let metrics = Arc::new(CountingMetrics::default());
    let mut staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open");
    staging.set_metrics(Arc::clone(&metrics));

    let chunk = make_chunk(1, 4096);
    stage_chunks_as_synthetic_file(&staging, &[chunk]).await;
    staging.flush_pending().await.expect("first flush");
    staging.flush_pending().await.expect("second flush");
    staging.close().await.expect("close");

    assert_eq!(
        metrics.fsyncs(),
        1,
        "only the first flush should sync newly appended bytes"
    );
}

#[tokio::test]
async fn verify_checks_staged_file_layout_and_payloads() {
    let chunks = vec![make_chunk(1, 1024), make_chunk(2, 2048)];
    let (ro, _tmp) = populate_and_reopen(&chunks).await;

    let summary = ro.verify().await.expect("verify");

    assert_eq!(summary.files_checked, 1);
    assert_eq!(summary.chunk_refs_checked, 2);
    assert_eq!(summary.unique_chunks_checked, 2);
    assert_eq!(summary.bytes_checked, 3072);
}

#[tokio::test]
async fn verify_rejects_file_size_mismatch() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let (chunk_hash, chunk_data) = make_chunk(3, 1024);
    let file_hash = compute_data_hash(b"size-mismatch-file");

    {
        let staging = StagingArea::open(root.clone()).await.expect("open rw");
        staging
            .pre_register_file(&file_hash, chunk_data.len() as u64)
            .expect("pre-register");
        staging
            .stage_chunks_batch(&[(&chunk_hash, chunk_data.as_slice())], &file_hash, 0)
            .await
            .expect("stage");
        staging.flush_pending().await.expect("flush");
        staging.close().await.expect("close");
    }

    let index = Index::open(&root.join("index.db")).expect("open index");
    let file_hash_bytes: [u8; 32] = file_hash.into();
    index
        .connection()
        .execute(
            "UPDATE files SET total_bytes = ?1 WHERE file_hash = ?2",
            rusqlite::params![2048_i64, file_hash_bytes.as_slice()],
        )
        .expect("corrupt file size");
    drop(index);

    let ro = StagingAreaReadOnly::open(root).await.expect("open ro");
    let err = ro.verify().await.expect_err("verify should fail");

    assert!(matches!(err, StagingError::StagingCorrupt(_)));
    assert!(err.to_string().contains("staged chunks total 1024 bytes"));
    assert!(err.to_string().contains("expected 2048"));
}

#[tokio::test]
async fn verify_rejects_wrong_file_reconstruction_order() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let (first_hash, first_data) = make_chunk(4, 1024);
    let (second_hash, second_data) = make_chunk(5, 2048);

    let mut hasher = blake3::Hasher::new();
    hasher.update(&first_data);
    hasher.update(&second_data);
    let file_hash = MerkleHash::from(*hasher.finalize().as_bytes());
    let total_bytes = (first_data.len() + second_data.len()) as u64;

    {
        let staging = StagingArea::open(root.clone()).await.expect("open rw");
        staging
            .pre_register_file(&file_hash, total_bytes)
            .expect("pre-register");
        staging
            .stage_chunks_batch(
                &[
                    (&second_hash, second_data.as_slice()),
                    (&first_hash, first_data.as_slice()),
                ],
                &file_hash,
                0,
            )
            .await
            .expect("stage wrong order");
        staging.flush_pending().await.expect("flush");
        staging.close().await.expect("close");
    }

    let ro = StagingAreaReadOnly::open(root).await.expect("open ro");
    let err = ro.verify().await.expect_err("verify should fail");

    assert!(matches!(err, StagingError::StagingCorrupt(_)));
    assert!(
        err.to_string().contains("reconstruct to"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn retirement_marker_blocks_new_push_markers() {
    let tmp = tempfile::tempdir().expect("tempdir");
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging rw");
        staging.close().await.expect("close staging");
    }
    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open ro");

    ro.mark_push_inflight("active-push")
        .expect("mark active push");
    let guard = ro
        .begin_retirement("active-push")
        .expect("begin retirement")
        .expect("no other push should block retirement");

    let err = ro
        .mark_push_inflight("new-push")
        .expect_err("new push must not mark while retirement is active");
    assert!(matches!(err, StagingError::StagingLocked { .. }));

    let inflight = ro.list_inflight().expect("list inflight");
    assert!(inflight.iter().any(|id| id == "active-push"));
    assert!(
        inflight.iter().any(|id| id == "retire-active-push"),
        "retirement guard marker should be visible while active"
    );
    assert!(
        inflight.iter().all(|id| id != "new-push"),
        "failed mark must clean up its own marker"
    );

    drop(guard);
    let after_drop = ro.list_inflight().expect("list after drop");
    assert!(
        after_drop.iter().all(|id| id != "retire-active-push"),
        "dropping the guard should clear the retirement marker"
    );
    ro.clear_push_inflight("active-push")
        .expect("clear active marker");
}

#[tokio::test]
async fn retirement_marker_does_not_block_another_retirement() {
    let tmp = tempfile::tempdir().expect("tempdir");
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging rw");
        staging.close().await.expect("close staging");
    }
    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open ro");

    let first = ro
        .begin_retirement("first-push")
        .expect("begin first retirement")
        .expect("first retirement should start");
    let second = ro
        .begin_retirement("second-push")
        .expect("begin second retirement")
        .expect("retirement markers must not pin cleanup");

    let err = ro
        .mark_push_inflight("new-push")
        .expect_err("retirement must still block new push readers");
    assert!(matches!(err, StagingError::StagingLocked { .. }));

    drop(first);
    drop(second);
    assert!(
        ro.list_inflight().expect("list inflight").is_empty(),
        "retirement guards should clear their marker files"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn stale_retirement_marker_from_dead_pid_does_not_block_new_push() {
    let tmp = tempfile::tempdir().expect("tempdir");
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging rw");
        staging.close().await.expect("close staging");
    }
    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open ro");

    let stale_id = "retire-crashed-push";
    std::fs::write(
        inflight_marker_path(tmp.path(), stale_id),
        "pid=999999\nid=retire-crashed-push\n",
    )
    .expect("write stale marker");

    ro.mark_push_inflight("new-push")
        .expect("stale retirement marker should be pruned");

    let inflight = ro.list_inflight().expect("list inflight");
    assert!(inflight.iter().any(|id| id == "new-push"));
    assert!(
        inflight.iter().all(|id| id != stale_id),
        "dead retirement marker should be removed before accepting a new push"
    );
    ro.clear_push_inflight("new-push")
        .expect("clear new marker");
}

#[tokio::test]
async fn malformed_retirement_marker_does_not_block_new_push() {
    let tmp = tempfile::tempdir().expect("tempdir");
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging rw");
        staging.close().await.expect("close staging");
    }
    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open ro");

    let stale_id = "retire-crashed-push";
    std::fs::write(
        inflight_marker_path(tmp.path(), stale_id),
        "id=retire-crashed-push\n",
    )
    .expect("write malformed marker");

    ro.mark_push_inflight("new-push")
        .expect("malformed retirement marker should be pruned");

    let inflight = ro.list_inflight().expect("list inflight");
    assert!(inflight.iter().any(|id| id == "new-push"));
    assert!(
        inflight.iter().all(|id| id != stale_id),
        "malformed retirement marker should be removed before accepting a new push"
    );
    ro.clear_push_inflight("new-push")
        .expect("clear new marker");
}

#[tokio::test(flavor = "multi_thread")]
async fn clean_completes_committed_snapshot_retirement_before_removing_journal() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let file_path = tmp.path().join("large.bin");
    std::fs::write(&file_path, vec![0x5a; 2 * 1024 * 1024]).expect("write fixture");
    let staging = StagingArea::open(tmp.path().join("staging"))
        .await
        .expect("open staging");
    let staged = crate::stream::stage_file_streaming(
        &file_path,
        tmp.path(),
        &staging,
        crate::stream::StreamStageProgress::default(),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .expect("stage file");
    staging
        .mark_batch_published(&staged.batch_id)
        .expect("publish batch");
    {
        let index = lock_index(&staging.index).expect("lock index");
        index
            .create_push_snapshot("committed-push", std::slice::from_ref(&staged.recipe))
            .expect("snapshot");
        index
            .commit_push_snapshot("committed-push")
            .expect("commit snapshot");
    }

    staging.clean().expect("clean staging");

    let file_hash = MerkleHash::from(staged.file_hash);
    assert!(
        staging
            .chunks_for_file(&file_hash)
            .expect("chunks")
            .is_empty()
    );
    let health = staging.lifecycle_health().expect("health");
    assert_eq!(health.committed_push_snapshots, 0);
    assert_eq!(health.path_leases, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn clean_reclaims_file_left_after_path_head_publication_crash() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let first_path = tmp.path().join("first.bin");
    let second_path = tmp.path().join("second.bin");
    std::fs::write(&first_path, vec![0x31; 2 * 1024 * 1024]).expect("write first");
    std::fs::write(&second_path, vec![0x42; 2 * 1024 * 1024]).expect("write second");
    let staging = StagingArea::open(tmp.path().join("staging"))
        .await
        .expect("open staging");
    let cancel = tokio_util::sync::CancellationToken::new();
    let logical_path = std::path::Path::new("model.bin");
    let first = crate::stream::stage_file_streaming_as(
        &first_path,
        tmp.path(),
        logical_path,
        &staging,
        crate::stream::StreamStageProgress::default(),
        &cancel,
    )
    .await
    .expect("stage first");
    staging
        .mark_batch_published(&first.batch_id)
        .expect("publish first");
    let second = crate::stream::stage_file_streaming_as(
        &second_path,
        tmp.path(),
        logical_path,
        &staging,
        crate::stream::StreamStageProgress::default(),
        &cancel,
    )
    .await
    .expect("stage second");

    let unowned = lock_index(&staging.index)
        .expect("lock index")
        .mark_batch_published(second.batch_id.as_str())
        .expect("commit path-head replacement");
    assert_eq!(unowned, vec![first.file_hash]);
    let before = staging.lifecycle_health().expect("health before clean");
    assert_eq!(before.path_heads, 1);
    assert_eq!(before.path_leases, 1);
    assert_eq!(before.reclaimable_files, 1);
    assert!(
        !staging
            .chunks_for_file(&MerkleHash::from(first.file_hash))
            .expect("first chunks before clean")
            .is_empty()
    );

    staging.clean().expect("clean staging");

    assert!(
        staging
            .chunks_for_file(&MerkleHash::from(first.file_hash))
            .expect("first chunks after clean")
            .is_empty()
    );
    assert!(
        !staging
            .chunks_for_file(&MerkleHash::from(second.file_hash))
            .expect("second chunks after clean")
            .is_empty()
    );
    let after = staging.lifecycle_health().expect("health after clean");
    assert_eq!(after.path_heads, 1);
    assert_eq!(after.path_leases, 1);
    assert_eq!(after.reclaimable_files, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn stale_push_marker_from_dead_pid_does_not_defer_retirement() {
    let tmp = tempfile::tempdir().expect("tempdir");
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging rw");
        staging.close().await.expect("close staging");
    }
    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open ro");

    let stale_id = "crashed-push";
    std::fs::write(
        inflight_marker_path(tmp.path(), stale_id),
        "pid=999999\nid=crashed-push\n",
    )
    .expect("write stale marker");

    let guard = ro
        .begin_retirement("new-push")
        .expect("begin retirement")
        .expect("dead push marker should not defer retirement");

    let inflight = ro.list_inflight().expect("list inflight");
    assert!(
        inflight.iter().all(|id| id != stale_id),
        "dead push marker should be removed before retirement checks sibling pushes"
    );
    assert!(inflight.iter().any(|id| id == "retire-new-push"));
    drop(guard);
}

#[tokio::test]
async fn malformed_push_marker_does_not_defer_retirement() {
    let tmp = tempfile::tempdir().expect("tempdir");
    {
        let staging = StagingArea::open(tmp.path().to_path_buf())
            .await
            .expect("open staging rw");
        staging.close().await.expect("close staging");
    }
    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open ro");

    let stale_id = "crashed-push";
    std::fs::write(
        inflight_marker_path(tmp.path(), stale_id),
        "pid=123\nid=some-other-push\n",
    )
    .expect("write malformed marker");

    let guard = ro
        .begin_retirement("new-push")
        .expect("begin retirement")
        .expect("malformed push marker should not defer retirement");

    let inflight = ro.list_inflight().expect("list inflight");
    assert!(
        inflight.iter().all(|id| id != stale_id),
        "malformed push marker should be removed before retirement checks sibling pushes"
    );
    assert!(inflight.iter().any(|id| id == "retire-new-push"));
    drop(guard);
}

#[tokio::test]
async fn get_chunks_batch_empty_input_returns_empty() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let staging = StagingArea::open(tmp.path().to_path_buf())
        .await
        .expect("open");
    staging.close().await.expect("close");
    let ro = StagingAreaReadOnly::open(tmp.path().to_path_buf())
        .await
        .expect("open ro");

    let result = ro.get_chunks_batch(&[]).await.expect("batch");
    assert!(result.is_empty());
}

#[tokio::test]
async fn get_chunks_batch_returns_chunks_in_input_order() {
    let chunks: Vec<_> = (0..5u32).map(|i| make_chunk(i, 1024)).collect();
    let (ro, _tmp) = populate_and_reopen(&chunks).await;

    // Request in a shuffled order.
    let order = [3usize, 0, 4, 1, 2];
    let hashes: Vec<MerkleHash> = order.iter().map(|&i| chunks[i].0).collect();

    let result = ro.get_chunks_batch(&hashes).await.expect("batch");

    assert_eq!(result.len(), order.len());
    for (pos, &src_idx) in order.iter().enumerate() {
        assert_eq!(result[pos].0, chunks[src_idx].0);
        assert_eq!(result[pos].1.as_ref(), chunks[src_idx].1.as_slice());
    }
}

#[tokio::test]
async fn get_chunks_batch_preserves_duplicate_input_positions() {
    let chunks: Vec<_> = (0..2u32).map(|i| make_chunk(i, 1024)).collect();
    let (ro, _tmp) = populate_and_reopen(&chunks).await;
    let hashes = vec![chunks[0].0, chunks[1].0, chunks[0].0];

    let result = ro.get_chunks_batch(&hashes).await.expect("batch");

    assert_eq!(result.len(), hashes.len());
    assert_eq!(result[0].0, chunks[0].0);
    assert_eq!(result[0].1.as_ref(), chunks[0].1.as_slice());
    assert_eq!(result[1].0, chunks[1].0);
    assert_eq!(result[1].1.as_ref(), chunks[1].1.as_slice());
    assert_eq!(result[2].0, chunks[0].0);
    assert_eq!(result[2].1.as_ref(), chunks[0].1.as_slice());
}

#[tokio::test]
async fn get_chunks_batch_matches_get_chunk_per_hash() {
    let chunks: Vec<_> = (0..20u32)
        .map(|i| make_chunk(i, 2048 + i as usize))
        .collect();
    let (ro, _tmp) = populate_and_reopen(&chunks).await;

    let hashes: Vec<MerkleHash> = chunks.iter().map(|(h, _)| *h).collect();

    let per_chunk: Vec<Bytes> = {
        let mut v = Vec::with_capacity(hashes.len());
        for h in &hashes {
            v.push(ro.get_chunk(h).await.expect("get").expect("some"));
        }
        v
    };

    let batched = ro.get_chunks_batch(&hashes).await.expect("batch");

    assert_eq!(batched.len(), per_chunk.len());
    for (i, (h, data)) in batched.iter().enumerate() {
        assert_eq!(*h, hashes[i]);
        assert_eq!(data.as_ref(), per_chunk[i].as_ref());
    }
}

#[tokio::test]
async fn get_chunks_batch_missing_chunk_returns_error() {
    let chunks: Vec<_> = (0..3u32).map(|i| make_chunk(i, 512)).collect();
    let (ro, _tmp) = populate_and_reopen(&chunks).await;

    // Invent a hash that isn't in staging.
    let (ghost, _) = make_chunk(9999, 512);
    let hashes = vec![chunks[0].0, ghost, chunks[1].0];

    let err = ro.get_chunks_batch(&hashes).await.expect_err("should fail");
    match err {
        StagingError::ChunkNotFound { hash } => {
            assert_eq!(hash, ghost.hex());
        }
        other => panic!("expected ChunkNotFound, got {other:?}"),
    }
}

#[tokio::test]
async fn get_chunks_batch_groups_reads_by_segment() {
    // Stage enough chunks to span multiple segments. The default
    // flush threshold is 8 MiB, but segments don't roll over until
    // the soft cap is hit. For coverage of the grouping code path
    // a single-segment run is sufficient — the HashMap<u64,_> path
    // is exercised regardless of how many unique segment_ids exist.
    let chunks: Vec<_> = (0..16u32).map(|i| make_chunk(i, 256 * 1024)).collect();
    let (ro, _tmp) = populate_and_reopen(&chunks).await;

    let hashes: Vec<MerkleHash> = chunks.iter().map(|(h, _)| *h).collect();
    let result = ro.get_chunks_batch(&hashes).await.expect("batch");

    assert_eq!(result.len(), chunks.len());
    for (i, (h, data)) in result.iter().enumerate() {
        assert_eq!(*h, chunks[i].0);
        assert_eq!(data.as_ref(), chunks[i].1.as_slice());
    }
}

/// Regression: concurrent `StagingArea::open` calls on the same
/// root used to be fatal — the second caller bounced off
/// `LOCK_NB` after a 3-second retry budget and returned
/// `StagingLocked`, which then surfaced as
/// `clean filter 'crab' failed` when multiple git invocations
/// (status, add, IDE integrations) overlap. The blocking variant
/// queues up instead of failing.
#[tokio::test(flavor = "multi_thread")]
async fn open_blocking_waits_for_writer_to_release() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();

    // Pre-create the staging area so both opens hit the flock path.
    let first = StagingArea::open(root.clone()).await.expect("first open");

    // Second open should block, not immediately fail. We prove it
    // by releasing the first open after a short delay and asserting
    // the second open eventually succeeds.
    let root_clone = root.clone();
    let second_task = tokio::spawn(async move {
        let start = std::time::Instant::now();
        let sa = StagingArea::open_blocking(root_clone, std::time::Duration::from_secs(10))
            .await
            .expect("blocking open must eventually succeed");
        (sa, start.elapsed())
    });

    // Give the second task a moment to hit the flock and block.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // Release the first lock.
    first.close().await.expect("close first");

    let (second, waited) = second_task.await.expect("second task must not panic");

    // Must have waited at least a short while (couldn't have
    // succeeded instantly — first was still holding the lock).
    assert!(
        waited >= std::time::Duration::from_millis(80),
        "second open completed too fast ({waited:?}); the blocking \
             path apparently didn't wait for the first holder"
    );

    second.close().await.expect("close second");
}

/// Counterpart: if the budget elapses before the holder releases,
/// the blocking variant still surfaces `StagingLocked` — we never
/// want it to wait forever, because a genuinely stuck holder
/// should still be reported.
#[tokio::test(flavor = "multi_thread")]
async fn open_blocking_times_out_when_holder_never_releases() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();

    let _first = StagingArea::open(root.clone()).await.expect("first open");

    let result = StagingArea::open_blocking(root, std::time::Duration::from_millis(200)).await;

    match result {
        Err(StagingError::StagingLocked { .. }) => {}
        Err(other) => panic!("expected StagingLocked, got {other:?}"),
        Ok(_) => panic!("blocking open must time out when holder never releases"),
    }
}

/// A stale PID in the lockfile is not enough to break the lock while
/// the kernel flock is still held. Shared push readers do not update
/// the PID text, so unlinking on PID alone can let `staging clean
/// --force` run on a new lockfile while the push still reads segments.
#[tokio::test(flavor = "multi_thread")]
async fn open_blocking_does_not_unlink_live_holder_with_stale_pid() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();

    let lock_path = root.join(LOCKFILE_NAME);
    let holder_fd = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .expect("open lockfile");
    assert!(
        holder_fd
            .try_lock_exclusive()
            .expect("acquire exclusive lock on holder fd"),
        "holder fd should acquire exclusive lock"
    );

    // Overwrite the PID with one guaranteed to be dead. PID 1 (init)
    // is always alive, so pick a high PID that no process holds.
    let dead_pid = 999_999u32;
    std::fs::write(&lock_path, dead_pid.to_string()).expect("write dead PID to lockfile");

    let start = std::time::Instant::now();
    let result = StagingArea::open_blocking(root, std::time::Duration::from_millis(300)).await;
    let elapsed = start.elapsed();

    match result {
        Err(StagingError::StagingLocked { holder_pid }) => {
            assert_eq!(holder_pid, Some(dead_pid));
            assert!(
                elapsed >= std::time::Duration::from_millis(250),
                "stale-PID live flock returned too fast ({elapsed:?}); lockfile may have been unlinked"
            );
        }
        Err(other) => panic!("expected StagingLocked, got {other:?}"),
        Ok(_) => panic!("must not acquire while a live holder keeps the flock"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn open_force_reuses_free_stale_pid_lockfile_without_double_locking() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();

    let lock_path = root.join(LOCKFILE_NAME);
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .expect("open lockfile");

    let dead_pid = 999_999u32;
    std::fs::write(&lock_path, dead_pid.to_string()).expect("write dead PID to lockfile");

    let lock_file = force_break_stale_lock(&root)
        .expect("force check")
        .expect("free stale-PID lockfile should be reusable");
    let cfg = StagingConfig::default();
    cfg.validate().expect("valid config");
    let staging = StagingArea::open_with_acquired_lock(root.clone(), cfg, lock_file)
        .expect("open with recovered lock");

    let (hash, data) = make_chunk(88, 1024);
    stage_chunks_as_synthetic_file(&staging, &[(hash, data.clone())]).await;
    staging.flush_pending().await.expect("flush");
    let got = staging.get_chunk(&hash).await.expect("get").expect("chunk");
    assert_eq!(got.as_ref(), data.as_slice());

    staging.close().await.expect("close staging");
}

#[tokio::test(flavor = "multi_thread")]
async fn open_force_does_not_bypass_live_shared_reader_with_stale_pid() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let (hash, data) = make_chunk(89, 1024);

    {
        let staging = StagingArea::open(root.clone()).await.expect("open staging");
        stage_chunks_as_synthetic_file(&staging, &[(hash, data.clone())]).await;
        staging.flush_pending().await.expect("flush");
        staging.close().await.expect("close staging");
    }

    let ro = StagingAreaReadOnly::open(root.clone())
        .await
        .expect("open shared reader");
    let lock_path = root.join(LOCKFILE_NAME);
    let dead_pid = 999_999u32;
    std::fs::write(&lock_path, dead_pid.to_string()).expect("write stale PID");

    match StagingArea::open_force(root.clone()).await {
        Err(StagingError::StagingLocked { holder_pid }) => {
            assert_eq!(holder_pid, Some(dead_pid));
        }
        Err(other) => panic!("expected StagingLocked, got {other:?}"),
        Ok(_) => panic!("force-open must not bypass a live shared staging reader"),
    }

    let got = ro.get_chunk(&hash).await.expect("get").expect("chunk");
    assert_eq!(got.as_ref(), data.as_slice());
}

/// Sanity for the conservative side of the self-heal: a lock held by
/// a provably-alive process is NOT broken, even after retries. This
/// guards against the self-heal incorrectly breaking a legitimate
/// concurrent operation. Reuses the existing timeout test's setup.
#[tokio::test(flavor = "multi_thread")]
async fn open_blocking_does_not_break_alive_holder() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();

    // Real open writes this process's PID and holds the flock.
    let _first = StagingArea::open(root.clone()).await.expect("first open");

    let start = std::time::Instant::now();
    let result = StagingArea::open_blocking(root, std::time::Duration::from_millis(300)).await;
    let elapsed = start.elapsed();

    match result {
        Err(StagingError::StagingLocked { .. }) => {
            // Must have waited roughly the full budget — the alive
            // holder was not broken, just polled until timeout.
            assert!(
                elapsed >= std::time::Duration::from_millis(250),
                "alive-holder open returned too fast ({elapsed:?}); self-heal may have broken a live holder"
            );
        }
        Err(other) => panic!("expected StagingLocked, got {other:?}"),
        Ok(_) => panic!("must not acquire while a live holder holds the lock"),
    }
}
