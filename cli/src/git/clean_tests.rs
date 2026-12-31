use super::*;
use crate::core::context::AppContext;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

fn git_repo_tempdir() -> Option<tempfile::TempDir> {
    let dir = tempfile::tempdir().ok()?;
    let status = std::process::Command::new("git")
        .args(["init", "-q", dir.path().to_str()?])
        .status()
        .ok()?;
    if !status.success() {
        return None;
    }
    Some(dir)
}

// --- Bloom filter tests ---

#[test]
fn bloom_insert_and_query() {
    let mut bloom = FileHashBloom::new(100);
    let hash = [0xABu8; 32];
    assert!(!bloom.maybe_contains(&hash));
    bloom.insert(&hash);
    assert!(bloom.maybe_contains(&hash));
}

#[test]
fn bloom_definite_miss() {
    let bloom = FileHashBloom::new(100);
    let hash = [0x42u8; 32];
    assert!(!bloom.maybe_contains(&hash));
}

#[test]
fn bloom_roundtrip_retains_known_hashes() {
    let mut bloom = FileHashBloom::new(100);
    bloom.insert(&[0xAB; 32]);
    let decoded = FileHashBloom::decode(&bloom.encode()).unwrap();
    assert!(decoded.maybe_contains(&[0xAB; 32]));
}

#[test]
fn bloom_decode_rejects_malformed_geometry() {
    for data in [vec![], vec![1], u64::MAX.to_le_bytes().to_vec(), vec![1; 9]] {
        assert!(FileHashBloom::decode(&data).is_none());
    }
}

#[test]
fn bloom_decode_rejects_zero_bit_cache() {
    assert!(
        FileHashBloom::decode(&0u64.to_le_bytes()).is_none(),
        "corrupt bloom cache must degrade to an empty bloom, not panic on modulo by zero"
    );
}

#[derive(Default)]
struct CountingChunkStageStats {
    calls: std::sync::Mutex<Vec<(usize, u64)>>,
    flushes: std::sync::Mutex<u32>,
}

struct CountingChunkStager {
    stats: Arc<CountingChunkStageStats>,
}

impl ChunkStager for CountingChunkStager {
    fn stage_chunks(
        &self,
        chunks: &[([u8; 32], Bytes)],
        _file_hash: &[u8; 32],
        _file_size: u64,
        chunk_index_offset: u64,
    ) -> Result<()> {
        self.stats
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((chunks.len(), chunk_index_offset));
        Ok(())
    }

    fn flush_pending(&self) -> Result<()> {
        let mut flushes = self
            .stats
            .flushes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *flushes += 1;
        Ok(())
    }
}

struct PreparedPromotionChunkStager {
    recipe: FileRecipe,
    prepared_chunks: Vec<Bytes>,
    stage_calls: Arc<AtomicUsize>,
    payload_reads: Arc<AtomicUsize>,
    publications: Arc<AtomicUsize>,
}

impl ChunkStager for PreparedPromotionChunkStager {
    fn stage_chunks(
        &self,
        _chunks: &[([u8; 32], Bytes)],
        _file_hash: &[u8; 32],
        _file_size: u64,
        _chunk_index_offset: u64,
    ) -> Result<()> {
        self.stage_calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn publish_recipe(&self, _path: &Path, _recipe: &FileRecipe) -> Result<()> {
        self.publications.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn unpublished_local_recipe_for_path(&self, _path: &Path) -> Result<Option<FileRecipe>> {
        Ok(Some(self.recipe.clone()))
    }

    fn prepared_recipe_page(
        &self,
        _recipe: &FileRecipe,
        start_occurrence: u64,
    ) -> Result<RecipePage> {
        use crab_diff::chunk_sequence::{ChunkOrigin, ChunkSpan};

        let start = usize::try_from(start_occurrence).map_err(|_| {
            CrabError::StagingCorrupt("prepared test recipe occurrence overflow".to_owned())
        })?;
        let start_offset =
            self.prepared_chunks
                .iter()
                .take(start)
                .try_fold(0u64, |offset, payload| {
                    offset.checked_add(payload.len() as u64).ok_or_else(|| {
                        CrabError::StagingCorrupt("prepared test recipe offset overflow".to_owned())
                    })
                })?;
        let mut offset = start_offset;
        let chunks = self
            .prepared_chunks
            .iter()
            .skip(start)
            .take(crab_staging::recipe::RECIPE_PAGE_ENTRIES)
            .map(|payload| {
                let len = payload.len() as u64;
                let chunk = ChunkSpan {
                    chunk_hash: crab_xet::hash::compute_data_hash(payload),
                    offset,
                    len,
                    origin: ChunkOrigin {
                        xorb_hash: None,
                        xorb_chunk_index: None,
                    },
                };
                offset = offset.saturating_add(len);
                chunk
            })
            .collect();
        Ok(RecipePage {
            start_occurrence,
            start_offset,
            chunks,
        })
    }

    fn prepared_chunk_payloads(&self, chunks: &[RecipeChunk]) -> Result<Vec<Bytes>> {
        self.payload_reads
            .fetch_add(chunks.len(), Ordering::Relaxed);
        chunks
            .iter()
            .map(|term| {
                self.prepared_chunks
                    .iter()
                    .find(|payload| {
                        payload.len() as u64 == term.len
                            && crab_xet::hash::compute_data_hash(payload) == term.chunk_hash
                    })
                    .cloned()
                    .ok_or_else(|| {
                        CrabError::StagingCorrupt(format!(
                            "prepared test payload {} is unavailable",
                            term.chunk_hash.hex()
                        ))
                    })
            })
            .collect()
    }
}

struct FailAfterFirstChunkStager {
    calls: Arc<AtomicUsize>,
}

impl ChunkStager for FailAfterFirstChunkStager {
    fn stage_chunks(
        &self,
        _chunks: &[([u8; 32], Bytes)],
        _file_hash: &[u8; 32],
        _file_size: u64,
        _chunk_index_offset: u64,
    ) -> Result<()> {
        let call = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
        if call > 1 {
            return Err(CrabError::Internal("injected staging failure".into()));
        }
        Ok(())
    }
}

#[derive(Default)]
struct RecordingChunkStagerStats {
    staged_hashes: std::sync::Mutex<Vec<[u8; 32]>>,
    adopted: std::sync::Mutex<Vec<([u8; 32], [u8; 32], u64)>>,
    discarded: std::sync::Mutex<Vec<[u8; 32]>>,
    flushes: AtomicUsize,
}

struct RecordingChunkStager {
    stats: Arc<RecordingChunkStagerStats>,
}

impl ChunkStager for RecordingChunkStager {
    fn stage_chunks(
        &self,
        _chunks: &[([u8; 32], Bytes)],
        file_hash: &[u8; 32],
        _file_size: u64,
        _chunk_index_offset: u64,
    ) -> Result<()> {
        self.stats
            .staged_hashes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(*file_hash);
        Ok(())
    }

    fn adopt_staged_file(
        &self,
        source_file_hash: &[u8; 32],
        target_file_hash: &[u8; 32],
        file_size: u64,
    ) -> Result<()> {
        self.stats
            .adopted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((*source_file_hash, *target_file_hash, file_size));
        Ok(())
    }

    fn discard_staged_file(&self, file_hash: &[u8; 32]) -> Result<()> {
        self.stats
            .discarded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(*file_hash);
        Ok(())
    }

    fn flush_pending(&self) -> Result<()> {
        self.stats.flushes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

struct FailSecondRecordingChunkStager {
    stats: Arc<RecordingChunkStagerStats>,
    calls: AtomicUsize,
}

impl ChunkStager for FailSecondRecordingChunkStager {
    fn stage_chunks(
        &self,
        _chunks: &[([u8; 32], Bytes)],
        file_hash: &[u8; 32],
        _file_size: u64,
        _chunk_index_offset: u64,
    ) -> Result<()> {
        let call = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
        if call > 1 {
            return Err(CrabError::Internal(
                "injected provisional staging failure".into(),
            ));
        }
        self.stats
            .staged_hashes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(*file_hash);
        Ok(())
    }

    fn discard_staged_file(&self, file_hash: &[u8; 32]) -> Result<()> {
        self.stats
            .discarded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(*file_hash);
        Ok(())
    }
}

struct FailDiscardRecordingChunkStager {
    stats: Arc<RecordingChunkStagerStats>,
}

impl ChunkStager for FailDiscardRecordingChunkStager {
    fn stage_chunks(
        &self,
        _chunks: &[([u8; 32], Bytes)],
        file_hash: &[u8; 32],
        _file_size: u64,
        _chunk_index_offset: u64,
    ) -> Result<()> {
        self.stats
            .staged_hashes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(*file_hash);
        Ok(())
    }

    fn discard_staged_file(&self, file_hash: &[u8; 32]) -> Result<()> {
        self.stats
            .discarded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(*file_hash);
        Err(CrabError::Internal(
            "injected provisional discard failure".into(),
        ))
    }
}

#[test]
fn batched_checkpoint_flushes_once_after_all_batches() {
    let mut batches = BatchedChunkStager {
        batches: vec![
            vec![([1; 32], Bytes::from_static(b"one"))],
            vec![
                ([2; 32], Bytes::from_static(b"two")),
                ([3; 32], Bytes::from_static(b"three")),
            ],
        ],
        current_batch: Vec::new(),
        total_chunks: 3,
        total_bytes: 11,
    };
    let stats = Arc::new(CountingChunkStageStats::default());
    let mut stager: Box<dyn ChunkStager> = Box::new(CountingChunkStager {
        stats: Arc::clone(&stats),
    });

    batches.checkpoint(&mut stager, &[9; 32], 11).unwrap();

    assert_eq!(
        *stats
            .flushes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        1
    );
    assert_eq!(
        *stats
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec![(1, 0), (2, 1)]
    );
}

#[test]
fn batched_stage_error_keeps_stager_in_place() {
    let batches = vec![
        vec![([1; 32], Bytes::from_static(b"one"))],
        vec![([2; 32], Bytes::from_static(b"two"))],
    ];
    let calls = Arc::new(AtomicUsize::new(0));
    let mut stager: Box<dyn ChunkStager> = Box::new(FailAfterFirstChunkStager {
        calls: Arc::clone(&calls),
    });

    let err = BatchedChunkStager::stage_batches(batches, &mut stager, &[9; 32], 11)
        .expect_err("second batch should fail");
    assert!(
        err.to_string().contains("injected staging failure"),
        "unexpected error: {err}"
    );

    let err = stager
        .stage_chunks(&[], &[9; 32], 11, 0)
        .expect_err("same stager should still fail, not accept as no-op");
    assert!(
        err.to_string().contains("injected staging failure"),
        "expected failing stager, got: {err}"
    );
    assert_eq!(calls.load(Ordering::Relaxed), 3);
}

// --- Mock file-index checker ---

struct MockFileIndexChecker {
    known_hashes: HashSet<[u8; 32]>,
    shard_hint: Option<[u8; 32]>,
}

impl FileIndexChecker for MockFileIndexChecker {
    fn is_literal_candidate(&self, _candidate: &PointerCandidate) -> Result<bool> {
        Ok(false)
    }

    fn head_file_index(&self, file_hash: &[u8; 32]) -> Result<FileIndexHeadResult> {
        Ok(FileIndexHeadResult {
            exists: self.known_hashes.contains(file_hash),
            shard_hint: if self.known_hashes.contains(file_hash) {
                self.shard_hint
            } else {
                None
            },
        })
    }
}

struct CountingFileIndexChecker {
    known_hashes: HashSet<[u8; 32]>,
    shard_hint: Option<[u8; 32]>,
    head_calls: Arc<AtomicUsize>,
}

impl FileIndexChecker for CountingFileIndexChecker {
    fn is_literal_candidate(&self, _candidate: &PointerCandidate) -> Result<bool> {
        Ok(false)
    }

    fn head_file_index(&self, file_hash: &[u8; 32]) -> Result<FileIndexHeadResult> {
        self.head_calls.fetch_add(1, Ordering::Relaxed);
        let exists = self.known_hashes.contains(file_hash);
        Ok(FileIndexHeadResult {
            exists,
            shard_hint: exists.then_some(self.shard_hint).flatten(),
        })
    }
}

fn seed_native_file_binding(
    rt: &tokio::runtime::Runtime,
    store: Arc<dyn object_store::ObjectStore>,
    repo_prefix: &str,
    file_hash: &MerkleHash,
    shard_hash: &MerkleHash,
) {
    seed_clean_catalog(rt, store, repo_prefix, file_hash, shard_hash, &[]);
}

fn seed_clean_catalog(
    rt: &tokio::runtime::Runtime,
    store: Arc<dyn object_store::ObjectStore>,
    repo_prefix: &str,
    file_hash: &MerkleHash,
    shard_hash: &MerkleHash,
    literals: &[Vec<u8>],
) {
    use crab_metadata::capsule_protocol::{
        Capsule, CapsulePointer, CapsuleRefEdit, CapsuleRun, CapsuleSection, CapsuleSectionKind,
        CapsuleTransaction, FileCatalogEntry, PointerCatalog, RepositoryRoot, RootRecord,
        ShardCatalogEntry,
    };

    rt.block_on(async {
        let storage = crab_storage::Store::new(store);
        let router = crab_storage::StoreLayout::new(storage.clone(), repo_prefix.to_owned());
        let mut catalog = PointerCatalog::new();
        for bytes in literals {
            catalog
                .insert_literal(
                    crab_git::pointer_intent::blob_id(bytes)
                        .unwrap()
                        .to_string(),
                    bytes.len() as u64,
                )
                .unwrap();
        }
        catalog
            .insert_file(file_hash.hex(), FileCatalogEntry::new(1, shard_hash.hex()))
            .unwrap();
        catalog
            .insert_shard(shard_hash.hex(), ShardCatalogEntry::new(10, vec![]))
            .unwrap();
        let base = RootRecord::encode(
            RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap(),
        )
        .unwrap();
        crab_metadata::capsule_protocol::create_root(&router, base.clone())
            .await
            .unwrap();
        let tip = "2".repeat(40);
        let edit = CapsuleRefEdit::new("refs/heads/main", None, Some(tip.clone()), None);
        let transaction = CapsuleTransaction::new(base.digest(), vec![edit]).unwrap();
        let section = CapsuleSection::new(
            CapsuleSectionKind::CatalogDelta,
            catalog.encode_delta().unwrap(),
        );
        let capsule = Capsule::build(&transaction, vec![], vec![section]).unwrap();
        let run = CapsuleRun::leaf(capsule).unwrap();
        storage
            .put(&router.capsule_path(run.hash()), run.bytes().clone())
            .await
            .unwrap();
        let pointer = CapsulePointer::new(
            run.hash(),
            run.bytes().len() as u64,
            run.control_offset(),
            run.control_size(),
            run.footer_hash(),
            run.level(),
            run.transaction_ids().to_vec(),
            run.newest_base_root_digest(),
        )
        .unwrap();
        let refs = std::collections::BTreeMap::from([("refs/heads/main".to_owned(), tip)]);
        let root = base
            .root()
            .advance(
                base.digest(),
                refs,
                Default::default(),
                vec![pointer],
                &transaction.id().unwrap(),
            )
            .unwrap();
        let root = RootRecord::encode(root).unwrap();
        storage
            .put_overwrite(&router.capsule_root_path(), root.bytes().clone())
            .await
            .unwrap();
    });
}

#[test]
fn clean_catalog_keeps_exact_literal_and_native_encodings_on_one_capture() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(object_store::memory::InMemory::new());
    let store = crate::storage::store::Store::new(inner.clone());
    let pointer = Pointer {
        file_hash: [31; 32],
        size: 1,
        shard_hint: None,
    };
    let literal = pointer.serialize();
    let native = pointer.with_shard_hint([32; 32]).serialize();
    seed_clean_catalog(
        &rt,
        inner.clone(),
        "clean-intent",
        &MerkleHash::from([31; 32]),
        &MerkleHash::from([32; 32]),
        &[literal.clone()],
    );
    let checker = StoreFileIndexChecker::new(
        StoreLayout::new(store.clone(), "clean-intent".into()),
        rt.handle().clone(),
    );
    let literal = PointerCandidate::from_bytes("report.bin".into(), &literal)
        .unwrap()
        .unwrap();
    let native = PointerCandidate::from_bytes("model.bin".into(), &native)
        .unwrap()
        .unwrap();
    assert!(checker.is_literal_candidate(&literal).unwrap());
    assert!(!checker.is_literal_candidate(&native).unwrap());
    // Changing current origin cannot change either side of this operation's authority.
    let layout =
        crab_storage::StoreLayout::new(store.as_storage().clone(), "clean-intent".to_owned());
    rt.block_on(store.put_overwrite(
        &layout.capsule_root_path(),
        Bytes::from_static(b"damaged latest root"),
    ))
    .unwrap();
    assert!(checker.is_literal_candidate(&literal).unwrap());
    assert!(checker.head_file_index(&[31; 32]).is_ok());
}

#[test]
fn configured_clean_capture_failure_is_deferred_until_a_pointer_candidate() {
    let cause = Arc::new(CrabError::Cancelled);
    let mut session = CleanSession::new(AppContext::default());
    session.set_file_index_checker(Box::new(FailedFileIndexChecker(cause.clone())));
    assert!(
        session
            .clean_file("notes.txt", b"ordinary offline content".to_vec())
            .is_ok()
    );
    let raw = Pointer {
        file_hash: [5; 32],
        size: u64::MAX,
        shard_hint: None,
    }
    .serialize();
    let error = session.clean_file("report.bin", raw).unwrap_err();
    assert!(
        matches!(error, CrabError::PointerIntentUnknown { source } if Arc::ptr_eq(&source, &cause))
    );
}

#[test]
fn store_file_index_checker_requires_file_index_and_shard_body() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let repo_prefix = "clean-fast-path-existing";
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(object_store::memory::InMemory::new());
    let store = crate::storage::store::Store::new(Arc::clone(&inner));
    let router = StoreLayout::new(store.clone(), repo_prefix.to_owned());
    let file_hash = MerkleHash::from([31_u64, 0, 0, 0]);
    let shard_hash = MerkleHash::from([32_u64, 0, 0, 0]);

    seed_native_file_binding(
        &rt,
        Arc::clone(&inner),
        repo_prefix,
        &file_hash,
        &shard_hash,
    );
    rt.block_on(async {
        store
            .put(
                &router.shard_path(&shard_hash),
                Bytes::from_static(b"shard body"),
            )
            .await
            .expect("seed shard body");
    });

    let checker = StoreFileIndexChecker::new(router, rt.handle().clone());
    let file_hash_raw: [u8; 32] = file_hash.into();
    let result = checker
        .head_file_index(&file_hash_raw)
        .expect("file-index check");

    assert!(result.exists);
    assert_eq!(result.shard_hint, Some(shard_hash.into()));
}

#[test]
fn store_file_index_checker_rejects_stale_file_index_missing_shard_body() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let repo_prefix = "clean-fast-path-stale";
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(object_store::memory::InMemory::new());
    let store = crate::storage::store::Store::new(Arc::clone(&inner));
    let router = StoreLayout::new(store, repo_prefix.to_owned());
    let file_hash = MerkleHash::from([33_u64, 0, 0, 0]);
    let shard_hash = MerkleHash::from([34_u64, 0, 0, 0]);

    seed_native_file_binding(
        &rt,
        Arc::clone(&inner),
        repo_prefix,
        &file_hash,
        &shard_hash,
    );

    let checker = StoreFileIndexChecker::new(router, rt.handle().clone());
    let file_hash_raw: [u8; 32] = file_hash.into();
    let result = checker
        .head_file_index(&file_hash_raw)
        .expect("file-index check");

    assert!(!result.exists);
    assert!(result.shard_hint.is_none());
}

// --- Clean pipeline tests ---

#[test]
fn clean_produces_valid_pointer() {
    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);
    let content = b"hello world";
    let pointer_bytes = session.clean_file("test.bin", content.to_vec()).unwrap();

    let pointer = Pointer::parse(&pointer_bytes).unwrap();
    let expected_hash: [u8; 32] = *blake3::hash(content).as_bytes();
    assert_eq!(pointer.file_hash, expected_hash);
    assert_eq!(pointer.size, content.len() as u64);
}

#[test]
fn clean_empty_file() {
    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);
    let content = b"";
    let pointer_bytes = session.clean_file("empty.bin", content.to_vec()).unwrap();

    let pointer = Pointer::parse(&pointer_bytes).unwrap();
    assert_eq!(pointer.size, 0);
}

#[test]
fn fast_path_taken_when_file_known() {
    let content = vec![0xAA; 128 * 1024 * 1024]; // 128 MiB
    let file_hash: [u8; 32] = *blake3::hash(&content).as_bytes();
    let shard_hint = [0xBB; 32];

    let mut known = HashSet::new();
    known.insert(file_hash);

    let checker = MockFileIndexChecker {
        known_hashes: known,
        shard_hint: Some(shard_hint),
    };

    let ctx = AppContext::default();
    let mut session = CleanSession::with_deps(
        ctx.clone(),
        Box::new(checker),
        Box::new(NoopChunkStager),
        &[file_hash],
        64 * 1024 * 1024, // 64 MiB threshold
        DEFAULT_CHUNK_BUFFER_CAP,
    );

    let pointer_bytes = session.clean_file("big.bin", content.clone()).unwrap();
    let pointer = Pointer::parse(&pointer_bytes).unwrap();

    assert_eq!(pointer.file_hash, file_hash);
    assert_eq!(pointer.shard_hint, Some(shard_hint));
    assert_eq!(ctx.metrics().snapshot().clean_fastpath_taken, 1);
    assert_eq!(ctx.metrics().snapshot().clean_fastpath_false_positives, 0);
}

#[test]
fn fast_path_bloom_false_positive_counted() {
    let content = vec![0xCC; 128 * 1024 * 1024]; // 128 MiB
    let file_hash: [u8; 32] = *blake3::hash(&content).as_bytes();

    // Bloom seeded with this hash, but checker says it doesn't exist.
    let checker = MockFileIndexChecker {
        known_hashes: HashSet::new(),
        shard_hint: None,
    };

    let ctx = AppContext::default();
    let mut session = CleanSession::with_deps(
        ctx.clone(),
        Box::new(checker),
        Box::new(NoopChunkStager),
        &[file_hash],
        64 * 1024 * 1024,
        DEFAULT_CHUNK_BUFFER_CAP,
    );

    let _pointer_bytes = session.clean_file("big2.bin", content).unwrap();

    assert_eq!(ctx.metrics().snapshot().clean_fastpath_taken, 0);
    assert_eq!(ctx.metrics().snapshot().clean_fastpath_false_positives, 1);
}

#[test]
fn fast_path_skipped_for_small_files() {
    let content = b"small file";
    let file_hash: [u8; 32] = *blake3::hash(content).as_bytes();

    let mut known = HashSet::new();
    known.insert(file_hash);

    let checker = MockFileIndexChecker {
        known_hashes: known,
        shard_hint: None,
    };

    let ctx = AppContext::default();
    let mut session = CleanSession::with_deps(
        ctx.clone(),
        Box::new(checker),
        Box::new(NoopChunkStager),
        &[file_hash],
        64 * 1024 * 1024,
        DEFAULT_CHUNK_BUFFER_CAP,
    );

    let _pointer_bytes = session.clean_file("small.bin", content.to_vec()).unwrap();

    // Fast path not taken because file is too small.
    assert_eq!(ctx.metrics().snapshot().clean_fastpath_taken, 0);
}

#[test]
fn slow_path_pointer_carries_cached_shard_hint() {
    // When the shard-hint cache has an entry for the computed file
    // hash, the emitted pointer (slow path — no HEAD confirmation)
    // should include the hint so hydrate can skip the file-index GET.
    let content = b"hello world";
    let file_hash: [u8; 32] = *blake3::hash(content).as_bytes();
    let shard_hint: [u8; 32] = [0xCD; 32];

    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);
    session
        .shard_hints
        .insert(MerkleHash::from(file_hash), MerkleHash::from(shard_hint));

    let pointer_bytes = session.clean_file("test.bin", content.to_vec()).unwrap();
    let pointer = Pointer::parse(&pointer_bytes).unwrap();

    assert_eq!(pointer.file_hash, file_hash);
    assert_eq!(pointer.shard_hint, Some(shard_hint));
}

#[test]
fn slow_path_pointer_has_no_hint_when_cache_miss() {
    // With an empty shard-hint cache, the emitted pointer should have
    // no hint — this is the common case on first push.
    let content = b"hello world";

    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);

    let pointer_bytes = session.clean_file("test.bin", content.to_vec()).unwrap();
    let pointer = Pointer::parse(&pointer_bytes).unwrap();

    assert!(pointer.shard_hint.is_none());
}

#[test]
fn crab_clean_refuses_when_staging_is_locked() {
    // Regression guard for the silent-pointer-without-chunks bug:
    // when staging is unavailable, the clean path must return
    // `StagingLocked` instead of producing a valid-looking pointer
    // backed by `NoopChunkStager`. Emitting such a pointer advances
    // git's index past content that will never reach object storage,
    // which breaks hydration on every other clone of the repo.
    let content = b"large file content we would have chunked";

    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);
    session.set_staging_locked(Some(12345));

    let result = session.clean_file("big.bin", content.to_vec());

    match result {
        Err(CrabError::StagingLocked { holder_pid }) => {
            assert_eq!(holder_pid, Some(12345));
        }
        other => panic!("expected StagingLocked, got {other:?}"),
    }
}

#[test]
fn crab_clean_refuses_when_staging_is_unavailable() {
    // Same failure mode as the locked variant, but without a known
    // holder PID (e.g. staging directory simply doesn't exist).
    let content = b"another would-be chunked payload";

    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);
    session.set_staging_unavailable();

    let result = session.clean_file("big.bin", content.to_vec());

    match result {
        Err(CrabError::StagingLocked { holder_pid }) => {
            assert!(holder_pid.is_none());
        }
        other => panic!("expected StagingLocked, got {other:?}"),
    }
}

#[test]
fn session_isolation_after_reset() {
    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);

    // Simulate a failure + reset.
    session.reset_transient_state();

    // Next clean should still work.
    let content = b"after reset";
    let pointer_bytes = session.clean_file("ok.bin", content.to_vec()).unwrap();
    let pointer = Pointer::parse(&pointer_bytes).unwrap();
    assert_eq!(pointer.size, content.len() as u64);
}

#[cfg(unix)]
#[test]
fn clean_uses_supplied_content_when_path_cache_differs() {
    use crate::cache::{HydratedPointerCache, hydrated_pointer};

    let Some(dir) = git_repo_tempdir() else {
        eprintln!("SKIP: git unavailable or fixture setup failed");
        return;
    };
    let root = dir.path();
    let relative = "content.bin";
    let hydrated = b"hydrated bytes";
    let supplied = b"different bytes";
    let full_path = root.join(relative);
    std::fs::write(&full_path, hydrated).unwrap();
    let hydrated_pointer = Pointer {
        file_hash: *blake3::hash(hydrated).as_bytes(),
        size: hydrated.len() as u64,
        shard_hint: None,
    }
    .serialize();
    let entry = hydrated_pointer::entry_for_path(&full_path, &hydrated_pointer).unwrap();
    let cache_path = hydrated_pointer::cache_path_for_worktree_root(root).unwrap();
    HydratedPointerCache::update_on_disk(&cache_path, [(relative.to_owned(), entry)]).unwrap();

    let mut session = CleanSession::new(AppContext::default());
    session.set_repo_root(root.to_path_buf());
    let cleaned = session.clean_file(relative, supplied.to_vec()).unwrap();
    let pointer = Pointer::parse(&cleaned).unwrap();

    assert_eq!(pointer.file_hash, *blake3::hash(supplied).as_bytes());
}

#[test]
fn set_repo_root_uses_linked_worktree_attributes() {
    use crate::git::filter_attr_cache::FilterKind;
    use std::process::Command;

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let linked = tmp.path().join("linked");
    if !Command::new("git")
        .args(["init", "-q", repo.to_str().unwrap()])
        .status()
        .is_ok_and(|status| status.success())
    {
        eprintln!("SKIP: git unavailable or fixture setup failed");
        return;
    }
    let _ = Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(&repo)
        .status();
    let _ = Command::new("git")
        .args(["config", "user.name", "test"])
        .current_dir(&repo)
        .status();
    std::fs::write(repo.join("README.md"), "initial\n").unwrap();
    let _ = Command::new("git")
        .args(["add", "README.md"])
        .current_dir(&repo)
        .status();
    if !Command::new("git")
        .args(["commit", "-q", "-m", "initial"])
        .current_dir(&repo)
        .status()
        .is_ok_and(|status| status.success())
    {
        eprintln!("SKIP: git commit unavailable or fixture setup failed");
        return;
    }
    if !Command::new("git")
        .args([
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
            "HEAD",
        ])
        .current_dir(&repo)
        .status()
        .is_ok_and(|status| status.success())
    {
        eprintln!("SKIP: git worktree fixture setup failed");
        return;
    }

    std::fs::write(
        repo.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    std::fs::write(
        linked.join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();

    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);
    session.set_repo_root(linked);
    assert_eq!(
        session.resolve_filter_for("model.bin"),
        Some(FilterKind::Lfs)
    );
}

#[test]
fn linked_worktree_index_pointer_match_uses_private_index_and_common_objects() {
    use std::process::Command;

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let linked = tmp.path().join("linked");
    if !Command::new("git")
        .args(["init", "-q", repo.to_str().unwrap()])
        .status()
        .is_ok_and(|status| status.success())
    {
        eprintln!("SKIP: git unavailable or fixture setup failed");
        return;
    }
    let _ = Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(&repo)
        .status();
    let _ = Command::new("git")
        .args(["config", "user.name", "test"])
        .current_dir(&repo)
        .status();

    let hydrated = b"linked hydrated content for index fast path".to_vec();
    let pointer = Pointer {
        file_hash: *blake3::hash(&hydrated).as_bytes(),
        size: hydrated.len() as u64,
        shard_hint: None,
    };
    let pointer_bytes = pointer.serialize();
    let rel = "big.bin";
    std::fs::write(repo.join(rel), &pointer_bytes).unwrap();
    let _ = Command::new("git")
        .args(["add", rel])
        .current_dir(&repo)
        .status();
    if !Command::new("git")
        .args(["commit", "-q", "-m", "add pointer"])
        .current_dir(&repo)
        .status()
        .is_ok_and(|status| status.success())
    {
        eprintln!("SKIP: git commit unavailable or fixture setup failed");
        return;
    }
    if !Command::new("git")
        .args([
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
            "HEAD",
        ])
        .current_dir(&repo)
        .status()
        .is_ok_and(|status| status.success())
    {
        eprintln!("SKIP: git worktree fixture setup failed");
        return;
    }

    std::fs::write(linked.join(rel), &hydrated).unwrap();

    let mut session = CleanSession::new(AppContext::default());
    session.set_repo_root(linked);
    session.set_staging_locked(Some(12345));

    let cleaned = session
        .clean_file(rel, hydrated)
        .expect("clean should use linked worktree index fast path");
    assert_eq!(cleaned, pointer_bytes);
}

#[test]
fn lfs_clean_in_linked_worktree_caches_in_common_git_dir() {
    use std::process::Command;

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let linked = tmp.path().join("linked");
    if !Command::new("git")
        .args(["init", "-q", repo.to_str().unwrap()])
        .status()
        .is_ok_and(|status| status.success())
    {
        eprintln!("SKIP: git unavailable or fixture setup failed");
        return;
    }
    let _ = Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(&repo)
        .status();
    let _ = Command::new("git")
        .args(["config", "user.name", "test"])
        .current_dir(&repo)
        .status();
    std::fs::write(repo.join("README.md"), "initial\n").unwrap();
    let _ = Command::new("git")
        .args(["add", "README.md"])
        .current_dir(&repo)
        .status();
    if !Command::new("git")
        .args(["commit", "-q", "-m", "initial"])
        .current_dir(&repo)
        .status()
        .is_ok_and(|status| status.success())
    {
        eprintln!("SKIP: git commit unavailable or fixture setup failed");
        return;
    }
    if !Command::new("git")
        .args([
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
            "HEAD",
        ])
        .current_dir(&repo)
        .status()
        .is_ok_and(|status| status.success())
    {
        eprintln!("SKIP: git worktree fixture setup failed");
        return;
    }

    std::fs::write(
        linked.join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();
    let content = b"linked lfs content";
    let mut session = CleanSession::new(AppContext::default());
    session.set_repo_root(linked.clone());

    let pointer_bytes = session.clean_file("model.bin", content.to_vec()).unwrap();
    let pointer = crab_git::lfs_pointer::LfsPointer::parse(&pointer_bytes).unwrap();
    let oid_hex = crab_git::lfs_pointer::hex_encode(&pointer.oid);
    let ctx = crate::git::worktree::WorktreeContext::resolve_from_path(&linked).unwrap();
    let cached_path = ctx
        .lfs_objects_dir()
        .join(&oid_hex[..2])
        .join(&oid_hex[2..4])
        .join(&oid_hex);

    assert_eq!(std::fs::read(cached_path).unwrap(), content);
}

#[test]
fn git_index_pointer_match_short_circuits_clean_without_staging() {
    // Regression guard for the hydrated-file UX: when the working
    // tree has a hydrated file and git's index has its committed
    // pointer blob, the clean filter must reconstruct the pointer
    // from the index (not the staging area). Exercises the
    // `try_index_pointer_match` path: no bloom hit, no hydrated
    // cache, no staging — just the git index + blake3 hash check.
    use std::process::Command;

    // Create a real git repo so gix_index + gix_odb work against it.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(root)
        .status();
    let Ok(s) = status else {
        // Git not available in test env — skip rather than fail.
        return;
    };
    if !s.success() {
        return;
    }
    let _ = Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(root)
        .status();
    let _ = Command::new("git")
        .args(["config", "user.name", "test"])
        .current_dir(root)
        .status();

    // Commit a crab pointer blob at a known path. The pointer's
    // file_hash must match the blake3 of the hydrated content we
    // later "clean" from.
    let hydrated = b"the hydrated content that matches the pointer".to_vec();
    let file_hash: [u8; 32] = *blake3::hash(&hydrated).as_bytes();
    let pointer = Pointer {
        file_hash,
        size: hydrated.len() as u64,
        shard_hint: None,
    };
    let pointer_bytes = pointer.serialize();

    let rel = "big.bin";
    std::fs::write(root.join(rel), &pointer_bytes).unwrap();
    let _ = Command::new("git")
        .args(["add", rel])
        .current_dir(root)
        .status();
    let _ = Command::new("git")
        .args(["commit", "-q", "-m", "add pointer"])
        .current_dir(root)
        .status();

    // Now replace the working-tree file with hydrated content
    // (simulating `crab hydrate`).
    std::fs::write(root.join(rel), &hydrated).unwrap();

    // Clean with staging locked — must still succeed via the
    // index-pointer-match path.
    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);
    session.set_repo_root(root.to_path_buf());
    session.set_staging_locked(Some(12345));

    let cleaned = session
        .clean_file(rel, hydrated)
        .expect("clean must succeed via git-index pointer match");

    // The cleaned bytes must parse as a pointer with the same
    // file_hash, proving we reproduced the committed pointer.
    let reparsed = Pointer::parse(&cleaned).expect("cleaned output is a valid pointer");
    assert_eq!(reparsed.file_hash, file_hash);
}

#[test]
fn fast_path_second_call_uses_confirmed_cache() {
    let content = b"duplicate content already present remotely".to_vec();
    let file_hash: [u8; 32] = *blake3::hash(&content).as_bytes();
    let shard_hint = [0xEE; 32];

    let mut known = HashSet::new();
    known.insert(file_hash);

    let head_calls = Arc::new(AtomicUsize::new(0));
    let checker = CountingFileIndexChecker {
        known_hashes: known,
        shard_hint: Some(shard_hint),
        head_calls: Arc::clone(&head_calls),
    };

    let ctx = AppContext::default();
    let mut session = CleanSession::with_deps(
        ctx.clone(),
        Box::new(checker),
        Box::new(NoopChunkStager),
        &[file_hash],
        0,
        DEFAULT_CHUNK_BUFFER_CAP,
    );

    session.clean_file("big.bin", content.clone()).unwrap();
    let pointer_bytes = session.clean_file("copy.bin", content).unwrap();
    let pointer = Pointer::parse(&pointer_bytes).unwrap();

    assert_eq!(pointer.file_hash, file_hash);
    assert_eq!(pointer.shard_hint, Some(shard_hint));
    assert_eq!(head_calls.load(Ordering::Relaxed), 1);
    assert_eq!(ctx.metrics().snapshot().clean_fastpath_taken, 2);
}

#[test]
fn should_auto_hydrate_returns_false_when_auto_disabled() {
    let ctx = AppContext::default();
    let session = CleanSession::new(ctx);
    assert!(!session.should_auto_hydrate("models/big.safetensors"));
}

#[test]
fn should_auto_hydrate_returns_true_when_path_matches_patterns() {
    use crate::core::config::{Config, HydrateConfig};
    use tokio_util::sync::CancellationToken;

    let config = Config {
        hydrate: HydrateConfig {
            include: vec!["*.safetensors".to_owned()],
            exclude: Vec::new(),
            auto: true,
            ..HydrateConfig::default()
        },
        ..Config::default()
    };
    let ctx = AppContext::new(config, CancellationToken::new());
    let session = CleanSession::new(ctx);
    assert!(session.should_auto_hydrate("models/big.safetensors"));
    assert!(!session.should_auto_hydrate("models/big.bin"));
}

// --- Glob matching tests ---

#[test]
fn glob_matches_extension_wildcard() {
    assert!(glob_matches("*.bin", "model.bin"));
    assert!(glob_matches("*.bin", "a.bin"));
    assert!(!glob_matches("*.bin", "model.txt"));
    // Single `*` does not cross directory boundaries.
    assert!(!glob_matches("*.bin", "dir/model.bin"));
}

#[test]
fn glob_matches_double_star() {
    assert!(glob_matches("**/*.bin", "model.bin"));
    assert!(glob_matches("**/*.bin", "dir/model.bin"));
    assert!(glob_matches("**/*.bin", "a/b/c/model.bin"));
    assert!(!glob_matches("**/*.bin", "model.txt"));
}

#[test]
fn glob_matches_exact_filename() {
    assert!(glob_matches("model.bin", "model.bin"));
    assert!(!glob_matches("model.bin", "other.bin"));
}

#[test]
fn glob_matches_question_mark() {
    assert!(glob_matches("?.bin", "a.bin"));
    assert!(!glob_matches("?.bin", "ab.bin"));
    // `?` does not match `/`.
    assert!(!glob_matches("?.bin", "/.bin"));
}

// --- .gitattributes LFS tracking tests ---

#[test]
fn is_lfs_tracked_matches_extension_pattern() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();

    assert!(is_lfs_tracked_in(dir.path(), "model.bin"));
    assert!(!is_lfs_tracked_in(dir.path(), "readme.txt"));
}

#[test]
fn is_lfs_tracked_ignores_crab_filter() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();

    assert!(!is_lfs_tracked_in(dir.path(), "model.bin"));
}

#[test]
fn is_lfs_tracked_handles_mixed_filters() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n\
             *.safetensors filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();

    assert!(is_lfs_tracked_in(dir.path(), "model.bin"));
    assert!(!is_lfs_tracked_in(dir.path(), "weights.safetensors"));
}

#[test]
fn is_lfs_tracked_returns_false_when_no_gitattributes() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!is_lfs_tracked_in(dir.path(), "model.bin"));
}

#[test]
fn is_lfs_tracked_ignores_comments() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "# *.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();

    assert!(!is_lfs_tracked_in(dir.path(), "model.bin"));
}

#[cfg(feature = "gix-pathmatch")]
#[test]
fn set_repo_root_defers_attrs_reader_until_legacy_lfs_check() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();

    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);
    session.set_repo_root(dir.path().to_path_buf());

    assert!(
        session.lfs_attrs.get().is_none(),
        "set_repo_root must not initialize AttrsReader"
    );
    assert_eq!(
        session.resolve_filter_for("model.bin"),
        Some(crate::git::filter_attr_cache::FilterKind::Lfs)
    );
    assert!(
        session.lfs_attrs.get().is_none(),
        "filter-process cache lookup must not initialize AttrsReader"
    );

    assert!(session.is_lfs_tracked("model.bin"));
    assert!(
        session.lfs_attrs.get().is_some(),
        "legacy LFS classifier is the first AttrsReader user"
    );
}

// --- LFS clean path tests ---

#[test]
fn lfs_clean_produces_valid_lfs_pointer() {
    let Some(dir) = git_repo_tempdir() else {
        eprintln!("SKIP: git unavailable or fixture setup failed");
        return;
    };
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();

    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);
    session.set_repo_root(dir.path().to_path_buf());
    // No remote LFS store — content is cached locally in .git/lfs/objects/
    // and an LFS pointer is still produced.
    let content = b"hello lfs world";
    let pointer_bytes = session.clean_file("model.bin", content.to_vec()).unwrap();
    // Should produce a valid LFS pointer even without a remote store.
    let lfs_pointer = crab_git::lfs_pointer::LfsPointer::parse(&pointer_bytes).unwrap();
    assert_eq!(lfs_pointer.size, content.len() as u64);

    // Verify the content was cached locally.
    let oid_hex = crab_git::lfs_pointer::hex_encode(&lfs_pointer.oid);
    let worktree_ctx =
        crate::git::worktree::WorktreeContext::resolve_from_path(dir.path()).unwrap();
    let cached_path = worktree_ctx
        .lfs_objects_dir()
        .join(&oid_hex[..2])
        .join(&oid_hex[2..4])
        .join(&oid_hex);
    assert!(
        cached_path.is_file(),
        "LFS content should be cached locally"
    );
    assert_eq!(std::fs::read(&cached_path).unwrap(), content);
}

#[test]
fn lfs_clean_without_lfs_pattern_uses_crab_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.safetensors filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();

    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);
    session.set_repo_root(dir.path().to_path_buf());

    let content = b"crab content";
    let pointer_bytes = session
        .clean_file("weights.safetensors", content.to_vec())
        .unwrap();
    // Should produce a crab pointer (not LFS).
    let pointer = Pointer::parse(&pointer_bytes).unwrap();
    let expected_hash: [u8; 32] = *blake3::hash(content).as_bytes();
    assert_eq!(pointer.file_hash, expected_hash);
}

#[test]
fn unmatched_path_uses_crab_path() {
    let dir = tempfile::tempdir().unwrap();

    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);
    session.set_repo_root(dir.path().to_path_buf());

    let content = b"small unmatched candidate";
    let pointer_bytes = session.clean_file("model.bin", content.to_vec()).unwrap();
    let pointer = Pointer::parse(&pointer_bytes).unwrap();
    let expected_hash: [u8; 32] = *blake3::hash(content).as_bytes();
    assert_eq!(pointer.file_hash, expected_hash);
}

#[test]
fn lfs_clean_empty_file_produces_empty_pointer() {
    use crab_git::lfs_pointer::LfsPointer;

    let Some(dir) = git_repo_tempdir() else {
        eprintln!("SKIP: git unavailable or fixture setup failed");
        return;
    };
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();

    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);
    session.set_repo_root(dir.path().to_path_buf());

    let pointer_bytes = session.clean_file("empty.bin", Vec::new()).unwrap();

    // Empty content produces a zero-size LFS pointer (serialized as empty bytes).
    let pointer = LfsPointer::parse(&pointer_bytes).unwrap();
    assert_eq!(pointer.size, 0);
}

// --- clean_stream tests ---

/// Encode a single pkt-line data packet: `{len:04x}{body}`.
///
/// Body must be at most 65 516 bytes (pkt-line max body size).
fn encode_pktline(body: &[u8]) -> Vec<u8> {
    let len = body.len() + 4;
    assert!(len <= 0xffff, "pkt-line body too large for test helper");
    let mut out = format!("{len:04x}").into_bytes();
    out.extend_from_slice(body);
    out
}

/// Encode a pkt-line data packet followed by a flush.
fn encode_pktline_then_flush(body: &[u8]) -> Vec<u8> {
    let mut out = encode_pktline(body);
    out.extend_from_slice(b"0000");
    out
}

#[test]
fn clean_stream_matches_clean_file_for_same_content() {
    use crate::git::filter_process::PktLineReader;

    let content = b"hello streaming world".to_vec();

    let ctx = AppContext::default();
    let mut session_a = CleanSession::new(ctx.clone());
    let via_file = session_a.clean_file("test.bin", content.clone()).unwrap();

    let framed = frame_as_pktlines(&content);
    let mut session_b = CleanSession::new(ctx);
    let mut reader = PktLineReader::from_slice(&framed);
    let via_stream = session_b.clean_stream("test.bin", &mut reader).unwrap();

    assert_eq!(via_file, via_stream);
}

#[test]
fn clean_stream_pointer_passthrough() {
    use crate::git::filter_process::PktLineReader;

    // Build a real crab pointer payload; classify() must recognize it.
    let file_hash = [0xA5u8; 32];
    let pointer = Pointer {
        file_hash,
        size: 123,
        shard_hint: None,
    };
    let pointer_bytes = pointer.serialize();

    let framed = encode_pktline_then_flush(&pointer_bytes);

    let ctx = AppContext::default();
    let mut session = CleanSession::new(ctx);
    let mut reader = PktLineReader::from_slice(&framed);
    let out = session.clean_stream("test.bin", &mut reader).unwrap();

    assert_eq!(out, pointer_bytes);
}

#[test]
fn clean_stream_recognizes_pointer_split_across_packets() {
    use crate::git::filter_process::PktLineReader;

    let pointer_bytes = Pointer {
        file_hash: [0xA5u8; 32],
        size: 123,
        shard_hint: None,
    }
    .serialize();
    let split = pointer_bytes.len() / 2;
    let mut framed = encode_pktline(&pointer_bytes[..split]);
    framed.extend_from_slice(&encode_pktline(&pointer_bytes[split..]));
    framed.extend_from_slice(b"0000");

    let mut session = CleanSession::new(AppContext::default());
    let mut reader = PktLineReader::from_slice(&framed);
    let out = session.clean_stream("test.bin", &mut reader).unwrap();

    assert_eq!(out, pointer_bytes);
}

#[test]
fn clean_stream_pointer_prefix_does_not_bypass_cleaning() {
    use crate::git::filter_process::PktLineReader;

    let pointer_bytes = Pointer {
        file_hash: [0xA5u8; 32],
        size: 123,
        shard_hint: None,
    }
    .serialize();
    let tail = vec![0x5a; 2 * 1024];
    let mut content = pointer_bytes.clone();
    content.extend_from_slice(&tail);

    let mut expected_session = CleanSession::new(AppContext::default());
    let expected = expected_session.clean_file("test.bin", content).unwrap();

    let mut framed = encode_pktline(&pointer_bytes);
    framed.extend_from_slice(&encode_pktline(&tail));
    framed.extend_from_slice(b"0000");
    let mut session = CleanSession::new(AppContext::default());
    let mut reader = PktLineReader::from_slice(&framed);
    let out = session.clean_stream("test.bin", &mut reader).unwrap();

    assert_eq!(out, expected);
}

#[test]
fn clean_stream_empty_content() {
    use crate::git::filter_process::PktLineReader;

    let flush_only = b"0000".to_vec();

    let ctx = AppContext::default();
    let mut session_a = CleanSession::new(ctx.clone());
    let via_file = session_a.clean_file("empty.bin", Vec::new()).unwrap();

    let mut session_b = CleanSession::new(ctx);
    let mut reader = PktLineReader::from_slice(&flush_only);
    let via_stream = session_b.clean_stream("empty.bin", &mut reader).unwrap();

    let pointer = Pointer::parse(&via_stream).unwrap();
    assert_eq!(pointer.size, 0);
    assert_eq!(via_file, via_stream);
}

#[test]
fn clean_stream_spills_buffered_chunks_to_provisional_staging() {
    use crate::git::filter_process::PktLineReader;

    let content = b"streaming spill adoption".repeat(1024);
    let expected_hash: [u8; 32] = *blake3::hash(&content).as_bytes();
    let stats = Arc::new(RecordingChunkStagerStats::default());
    let stager: Box<dyn ChunkStager> = Box::new(RecordingChunkStager {
        stats: Arc::clone(&stats),
    });
    let mut session = CleanSession::with_deps(
        AppContext::default(),
        Box::new(NoopFileIndexChecker),
        stager,
        &[],
        u64::MAX,
        1,
    );
    let framed = frame_as_pktlines(&content);
    let mut reader = PktLineReader::from_slice(&framed);

    let pointer_bytes = session.clean_stream("large.bin", &mut reader).unwrap();

    let pointer = Pointer::parse(&pointer_bytes).unwrap();
    assert_eq!(pointer.file_hash, expected_hash);
    assert_eq!(pointer.size, content.len() as u64);

    let adopted = stats
        .adopted
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(adopted.len(), 1);
    assert_eq!(adopted[0].1, expected_hash);
    assert_eq!(adopted[0].2, content.len() as u64);
    assert_ne!(adopted[0].0, expected_hash);

    let staged_hashes = stats
        .staged_hashes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(!staged_hashes.is_empty());
    assert!(staged_hashes.iter().all(|hash| *hash == adopted[0].0));
    assert_eq!(stats.flushes.load(Ordering::Relaxed), 1);
}

#[test]
fn clean_stream_exact_prepared_promotion_skips_cdc_staging() {
    use crate::git::filter_process::PktLineReader;

    let content = b"prepared promotion payload".repeat(512 * 1024);
    let file_hash = MerkleHash::from(*blake3::hash(&content).as_bytes());
    let chunk_hash = crab_xet::hash::compute_data_hash(&content);
    let recipe = FileRecipe::from_staged_chunks(
        ChunkingPolicyId::XetGearV1_64KiB,
        file_hash,
        content.len() as u64,
        &[(chunk_hash, content.len() as u64)],
    )
    .unwrap();
    let stage_calls = Arc::new(AtomicUsize::new(0));
    let payload_reads = Arc::new(AtomicUsize::new(0));
    let publications = Arc::new(AtomicUsize::new(0));
    let stager: Box<dyn ChunkStager> = Box::new(PreparedPromotionChunkStager {
        recipe,
        prepared_chunks: vec![Bytes::from(content.clone())],
        stage_calls: Arc::clone(&stage_calls),
        payload_reads: Arc::clone(&payload_reads),
        publications: Arc::clone(&publications),
    });
    let mut session = CleanSession::with_deps(
        AppContext::default(),
        Box::new(NoopFileIndexChecker),
        stager,
        &[],
        u64::MAX,
        1,
    );
    let framed = frame_as_pktlines(&content);
    let mut reader = PktLineReader::from_slice(&framed);

    let pointer = session.clean_stream("model.bin", &mut reader).unwrap();

    assert_eq!(
        Pointer::parse(&pointer).unwrap().file_hash,
        <[u8; 32]>::from(file_hash)
    );
    assert_eq!(stage_calls.load(Ordering::Relaxed), 0);
    assert_eq!(payload_reads.load(Ordering::Relaxed), 0);
    assert_eq!(publications.load(Ordering::Relaxed), 1);
}

#[test]
fn clean_stream_changed_prepared_content_replays_into_staging() {
    use crate::git::filter_process::PktLineReader;

    let prepared_content = b"prepared payload".repeat(1024);
    let incoming = b"changed payload".repeat(1024 * 128);
    let prepared_hash = MerkleHash::from(*blake3::hash(&prepared_content).as_bytes());
    let prepared_chunk_hash = crab_xet::hash::compute_data_hash(&prepared_content);
    let recipe = FileRecipe::from_staged_chunks(
        ChunkingPolicyId::XetGearV1_64KiB,
        prepared_hash,
        prepared_content.len() as u64,
        &[(prepared_chunk_hash, prepared_content.len() as u64)],
    )
    .unwrap();
    let stage_calls = Arc::new(AtomicUsize::new(0));
    let payload_reads = Arc::new(AtomicUsize::new(0));
    let publications = Arc::new(AtomicUsize::new(0));
    let stager: Box<dyn ChunkStager> = Box::new(PreparedPromotionChunkStager {
        recipe,
        prepared_chunks: vec![Bytes::from(prepared_content)],
        stage_calls: Arc::clone(&stage_calls),
        payload_reads: Arc::clone(&payload_reads),
        publications: Arc::clone(&publications),
    });
    let mut session = CleanSession::with_deps(
        AppContext::default(),
        Box::new(NoopFileIndexChecker),
        stager,
        &[],
        u64::MAX,
        1,
    );
    let framed = frame_as_pktlines(&incoming);
    let mut reader = PktLineReader::from_slice(&framed);

    let pointer = session.clean_stream("model.bin", &mut reader).unwrap();

    assert_eq!(
        Pointer::parse(&pointer).unwrap().file_hash,
        *blake3::hash(&incoming).as_bytes()
    );
    assert!(stage_calls.load(Ordering::Relaxed) > 0);
    assert_eq!(payload_reads.load(Ordering::Relaxed), 0);
    assert_eq!(publications.load(Ordering::Relaxed), 1);
}

#[test]
fn clean_stream_changed_prepared_content_reconstructs_verified_prefix() {
    use crate::git::filter_process::PktLineReader;
    use crab_xet::chunker::GearChunker;

    let mut state = 0x0123_4567_89ab_cdefu64;
    let prepared_content = (0..8 * 1024 * 1024)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect::<Vec<_>>();
    let mut chunker = GearChunker::new();
    let mut chunks = chunker.feed(&prepared_content);
    if let Some(chunk) = chunker.finalize() {
        chunks.push(chunk);
    }
    assert!(chunks.len() > 4);

    let prepared_chunks = chunks
        .iter()
        .map(|chunk| chunk.data.clone())
        .collect::<Vec<_>>();
    let recipe_terms = chunks
        .iter()
        .map(|chunk| (chunk.hash, chunk.data.len() as u64))
        .collect::<Vec<_>>();
    let prepared_hash = MerkleHash::from(*blake3::hash(&prepared_content).as_bytes());
    let recipe = FileRecipe::from_staged_chunks(
        ChunkingPolicyId::XetGearV1_64KiB,
        prepared_hash,
        prepared_content.len() as u64,
        &recipe_terms,
    )
    .unwrap();
    let verified_prefix_size = chunks
        .iter()
        .take(3)
        .map(|chunk| chunk.data.len())
        .sum::<usize>();
    let mut incoming = prepared_content;
    incoming[verified_prefix_size + 17] ^= 0xff;

    let stage_calls = Arc::new(AtomicUsize::new(0));
    let payload_reads = Arc::new(AtomicUsize::new(0));
    let publications = Arc::new(AtomicUsize::new(0));
    let stager: Box<dyn ChunkStager> = Box::new(PreparedPromotionChunkStager {
        recipe,
        prepared_chunks,
        stage_calls: Arc::clone(&stage_calls),
        payload_reads: Arc::clone(&payload_reads),
        publications: Arc::clone(&publications),
    });
    let mut session = CleanSession::with_deps(
        AppContext::default(),
        Box::new(NoopFileIndexChecker),
        stager,
        &[],
        u64::MAX,
        1,
    );
    let framed = frame_as_pktlines(&incoming);
    let mut reader = PktLineReader::from_slice(&framed);

    let pointer = session.clean_stream("model.bin", &mut reader).unwrap();

    assert_eq!(
        Pointer::parse(&pointer).unwrap().file_hash,
        *blake3::hash(&incoming).as_bytes()
    );
    assert!(stage_calls.load(Ordering::Relaxed) > 0);
    assert!(payload_reads.load(Ordering::Relaxed) >= 3);
    assert_eq!(publications.load(Ordering::Relaxed), 1);
}

#[test]
fn clean_stream_discards_provisional_rows_when_fast_path_wins() {
    use crate::git::filter_process::PktLineReader;

    let content = b"streaming fast path discard".repeat(1024);
    let file_hash: [u8; 32] = *blake3::hash(&content).as_bytes();
    let stats = Arc::new(RecordingChunkStagerStats::default());
    let stager: Box<dyn ChunkStager> = Box::new(RecordingChunkStager {
        stats: Arc::clone(&stats),
    });
    let checker = MockFileIndexChecker {
        known_hashes: HashSet::from([file_hash]),
        shard_hint: None,
    };
    let mut session = CleanSession::with_deps(
        AppContext::default(),
        Box::new(checker),
        stager,
        &[file_hash],
        0,
        1,
    );
    let framed = encode_pktline_then_flush(&content);
    let mut reader = PktLineReader::from_slice(&framed);

    let pointer_bytes = session.clean_stream("known.bin", &mut reader).unwrap();

    let pointer = Pointer::parse(&pointer_bytes).unwrap();
    assert_eq!(pointer.file_hash, file_hash);

    let adopted = stats
        .adopted
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(adopted.is_empty());

    let discarded = stats
        .discarded
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(discarded.len(), 1);

    let staged_hashes = stats
        .staged_hashes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(!staged_hashes.is_empty());
    assert!(staged_hashes.iter().all(|hash| *hash == discarded[0]));
    assert_eq!(stats.flushes.load(Ordering::Relaxed), 0);
}

#[test]
fn clean_stream_fails_fast_path_when_provisional_discard_fails() {
    use crate::git::filter_process::PktLineReader;

    let content = b"streaming discard failure".repeat(1024);
    let file_hash: [u8; 32] = *blake3::hash(&content).as_bytes();
    let stats = Arc::new(RecordingChunkStagerStats::default());
    let stager: Box<dyn ChunkStager> = Box::new(FailDiscardRecordingChunkStager {
        stats: Arc::clone(&stats),
    });
    let checker = MockFileIndexChecker {
        known_hashes: HashSet::from([file_hash]),
        shard_hint: None,
    };
    let mut session = CleanSession::with_deps(
        AppContext::default(),
        Box::new(checker),
        stager,
        &[file_hash],
        0,
        1,
    );
    let framed = frame_as_pktlines(&content);
    let mut reader = PktLineReader::from_slice(&framed);

    let err = session
        .clean_stream("known-discard-fails.bin", &mut reader)
        .expect_err("fast path must not publish a pointer when provisional discard fails");
    assert!(
        err.to_string()
            .contains("injected provisional discard failure"),
        "unexpected error: {err}"
    );

    let staged_hashes = stats
        .staged_hashes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
        !staged_hashes.is_empty(),
        "test should stage provisional rows before the fast path wins"
    );

    let discarded = stats
        .discarded
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(discarded.len(), 1);
    assert!(staged_hashes.iter().all(|hash| *hash == discarded[0]));
    assert!(
        stats
            .adopted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );
}

#[test]
fn clean_stream_discards_provisional_rows_on_stage_error() {
    use crate::git::filter_process::PktLineReader;

    let mut content = Vec::with_capacity(9 * 1024 * 1024);
    for i in 0..content.capacity() {
        content.push((u64::try_from(i).unwrap().wrapping_mul(2_654_435_761) >> 24) as u8);
    }

    let stats = Arc::new(RecordingChunkStagerStats::default());
    let stager: Box<dyn ChunkStager> = Box::new(FailSecondRecordingChunkStager {
        stats: Arc::clone(&stats),
        calls: AtomicUsize::new(0),
    });
    let mut session = CleanSession::with_deps(
        AppContext::default(),
        Box::new(NoopFileIndexChecker),
        stager,
        &[],
        u64::MAX,
        1,
    );
    let framed = frame_as_pktlines(&content);
    let mut reader = PktLineReader::from_slice(&framed);

    let err = session
        .clean_stream("large-fails.bin", &mut reader)
        .expect_err("second provisional staging batch should fail");
    assert!(
        err.to_string()
            .contains("injected provisional staging failure"),
        "unexpected error: {err}"
    );

    let staged_hashes = stats
        .staged_hashes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
        !staged_hashes.is_empty(),
        "test should stage at least one provisional batch before failing"
    );
    let discarded = stats
        .discarded
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(
        discarded.len(),
        1,
        "failed streaming clean should discard its provisional rows"
    );
    assert!(staged_hashes.iter().all(|hash| *hash == discarded[0]));
    assert!(
        stats
            .adopted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );
}

#[test]
fn clean_fast_path_discards_real_provisional_staging_bytes() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let staging = Arc::new(
        rt.block_on(crab_staging::StagingArea::open(tmp.path().join("staging")))
            .expect("open staging"),
    );

    let mut state = 0xC0FF_EE42_D15C_A11Du64;
    let mut content = Vec::with_capacity(9 * 1024 * 1024);
    for _ in 0..content.capacity() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        content.push((state >> 33) as u8);
    }

    let file_hash: [u8; 32] = *blake3::hash(&content).as_bytes();
    let checker = MockFileIndexChecker {
        known_hashes: HashSet::from([file_hash]),
        shard_hint: None,
    };
    let stager: Box<dyn ChunkStager> = Box::new(StagingChunkStager::new(
        Arc::clone(&staging),
        rt.handle().clone(),
    ));
    let mut session = CleanSession::with_deps(
        AppContext::default(),
        Box::new(checker),
        stager,
        &[file_hash],
        0,
        1,
    );

    let pointer_bytes = session.clean_file("known-large.bin", content).unwrap();

    let pointer = Pointer::parse(&pointer_bytes).unwrap();
    assert_eq!(pointer.file_hash, file_hash);

    let stats = staging.stats().expect("staging stats");
    assert_eq!(stats.file_count, 0);
    assert_eq!(stats.current_segment_bytes, 0);
    assert_eq!(stats.total_staged_bytes, 0);
    assert_eq!(stats.live_bytes, 0);
    assert_eq!(stats.chunk_count, 0);
}

#[test]
fn clean_slow_path_persists_recipe_and_reuses_identical_payloads() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let staging = Arc::new(
        rt.block_on(crab_staging::StagingArea::open(tmp.path().join("staging")))
            .expect("open staging"),
    );
    let content = b"shared clean recipe payload".repeat(64 * 1024);
    let expected_hash = *blake3::hash(&content).as_bytes();
    let stager: Box<dyn ChunkStager> = Box::new(StagingChunkStager::new(
        Arc::clone(&staging),
        rt.handle().clone(),
    ));
    let mut session = CleanSession::with_deps(
        AppContext::default(),
        Box::new(NoopFileIndexChecker),
        stager,
        &[],
        u64::MAX,
        DEFAULT_CHUNK_BUFFER_CAP,
    );

    let first = session.clean_file("first.bin", content.clone()).unwrap();
    let after_first = staging.stats().unwrap();
    let second = session.clean_file("second.bin", content).unwrap();
    let after_second = staging.stats().unwrap();

    assert_eq!(Pointer::parse(&first).unwrap().file_hash, expected_hash);
    assert_eq!(first, second);
    assert_eq!(after_first.file_count, 1);
    assert_eq!(after_second.file_count, 1);
    assert_eq!(after_second.chunk_count, after_first.chunk_count);
    assert_eq!(
        after_second.current_segment_bytes, after_first.current_segment_bytes,
        "an exact recipe hit must not rewrite identical chunk payloads"
    );
}

#[test]
fn native_and_git_clean_crossover_reuses_payloads_and_reconstructs_edits() {
    for native_first in [false, true] {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("model.bin");
        let staging = Arc::new(
            rt.block_on(StagingArea::open(tmp.path().join("staging")))
                .unwrap(),
        );
        let mut random = 0x4352_4142_2d53_4841u64;
        let mut content = (0..4 * 1024 * 1024)
            .map(|_| {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                random as u8
            })
            .collect::<Vec<_>>();
        let mut initial_recipe = None;
        let mut initial_payload_inventory = None;
        for version in 0..6 {
            if version == 2 {
                let offset = content.len() / 2;
                content[offset] ^= 127;
            }
            if version == 3 {
                let offset = content.len() - 17;
                content[offset] ^= 63;
            }
            if version == 4 {
                content.extend_from_slice(b"appended tail");
            }
            if version == 5 {
                content.truncate(content.len() - 123);
            }
            let native = native_first == (version % 2 == 0);
            let expected_hash = *blake3::hash(&content).as_bytes();
            let recipe = if native {
                std::fs::write(&path, &content).unwrap();
                let staged = rt
                    .block_on(crab_staging::stream::stage_file_streaming(
                        &path,
                        tmp.path(),
                        &staging,
                        crab_staging::stream::StreamStageProgress {
                            xorb_builder: Some(crab_staging::stream::StreamStageXorbBuilder::new(
                                1,
                                crab_xet::xorb::builder::XorbBuilder::new,
                            )),
                            ..crab_staging::stream::StreamStageProgress::default()
                        },
                        &tokio_util::sync::CancellationToken::new(),
                    ))
                    .unwrap();
                // A deferred native first version exercises changed-prefix replay.
                if version > 0 {
                    staging.mark_batch_published(&staged.batch_id).unwrap();
                }
                staged.recipe
            } else {
                let mut session = CleanSession::with_deps(
                    AppContext::default(),
                    Box::new(NoopFileIndexChecker),
                    Box::new(StagingChunkStager::new(
                        staging.clone(),
                        rt.handle().clone(),
                    )),
                    &[],
                    u64::MAX,
                    DEFAULT_CHUNK_BUFFER_CAP,
                );
                let framed = frame_as_pktlines(&content);
                let mut reader = crate::git::filter_process::PktLineReader::from_slice(&framed);
                let pointer = session.clean_stream("model.bin", &mut reader).unwrap();
                assert_eq!(Pointer::parse(&pointer).unwrap().file_hash, expected_hash);
                staging
                    .unpublished_local_recipe_for_path(Path::new("model.bin"))
                    .unwrap()
                    .unwrap()
            };
            let payloads = std::fs::read_dir(staging.root().join("push-plans/payloads"))
                .unwrap()
                .flat_map(|directory| std::fs::read_dir(directory.unwrap().path()).unwrap())
                .map(|file| {
                    let file = file.unwrap();
                    (file.file_name(), file.metadata().unwrap().len())
                })
                .collect::<std::collections::BTreeMap<_, _>>();
            if version == 0 {
                initial_recipe = Some(recipe.clone());
                initial_payload_inventory = Some(payloads.clone());
            } else if version == 1 {
                assert!(
                    Some(&recipe) == initial_recipe.as_ref()
                        && Some(&payloads) == initial_payload_inventory.as_ref(),
                    "switching add paths without editing must reuse identical physical payloads"
                );
            } else {
                let original_bytes = initial_payload_inventory
                    .as_ref()
                    .unwrap()
                    .values()
                    .sum::<u64>();
                assert!(
                    payloads.values().sum::<u64>() < original_bytes + 2 * 1024 * 1024,
                    "small edits must retain reused payloads without another full-file copy"
                );
            }
            let mut hashes = Vec::new();
            let mut occurrence = 0;
            while occurrence < recipe.chunk_count() {
                let page = staging.recipe_page(&recipe, occurrence).unwrap();
                occurrence = page.next_occurrence();
                hashes.extend(page.chunks.into_iter().map(|chunk| chunk.chunk_hash));
            }
            let reconstructed = rt
                .block_on(staging.get_chunks_batch(&hashes))
                .unwrap()
                .into_iter()
                .flat_map(|(_, bytes)| bytes.to_vec())
                .collect::<Vec<_>>();
            let health = staging.lifecycle_health().unwrap();
            let stats = staging.stats().unwrap();
            assert!(
                reconstructed == content
                    && recipe.file_hash() == MerkleHash::from(expected_hash)
                    && stats.total_staged_bytes == 0
                    && health.current_head_prepared_bytes < 2 * content.len() as u64,
                "crossover version {version} must retain one shared payload representation"
            );
        }
        rt.block_on(Arc::try_unwrap(staging).ok().unwrap().close())
            .unwrap();
    }
}

#[test]
fn failed_packet_input_preserves_prepared_version_and_releases_attempt_leases() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("model.bin");
    let original = vec![0x71; 3 * 1024 * 1024];
    std::fs::write(&path, &original).unwrap();
    let staging = Arc::new(
        rt.block_on(StagingArea::open(tmp.path().join("staging")))
            .unwrap(),
    );
    let prepared = rt
        .block_on(crab_staging::stream::stage_file_streaming(
            &path,
            tmp.path(),
            &staging,
            crab_staging::stream::StreamStageProgress {
                xorb_builder: Some(crab_staging::stream::StreamStageXorbBuilder::new(
                    1,
                    crab_xet::xorb::builder::XorbBuilder::new,
                )),
                ..crab_staging::stream::StreamStageProgress::default()
            },
            &tokio_util::sync::CancellationToken::new(),
        ))
        .unwrap();
    let before = staging.lifecycle_health().unwrap();
    let mut session = CleanSession::with_deps(
        AppContext::default(),
        Box::new(NoopFileIndexChecker),
        Box::new(StagingChunkStager::new(
            staging.clone(),
            rt.handle().clone(),
        )),
        &[],
        u64::MAX,
        DEFAULT_CHUNK_BUFFER_CAP,
    );
    let mut changed = original;
    changed[0] ^= 0x7f;
    let mut framed = frame_as_pktlines(&changed);
    // A complete payload without Git's flush is not a complete request.
    // The prepared prefix pin and reader attempt must both roll back.
    framed.truncate(framed.len() - 4);
    let mut reader = crate::git::filter_process::PktLineReader::from_slice(&framed);
    let result = session.clean_stream("model.bin", &mut reader);
    drop(session);
    let after = staging.lifecycle_health().unwrap();
    assert!(
        matches!(result, Err(CrabError::Io(ref error))
            if error.kind() == std::io::ErrorKind::UnexpectedEof)
            && staging
                .unpublished_local_recipe_for_path(Path::new("model.bin"))
                .unwrap()
                == Some(prepared.recipe)
            && before.path_leases == after.path_leases
            && before.open_batches_without_publication == after.open_batches_without_publication
            && staging.stats().unwrap().total_staged_bytes == 0,
        "failed framing must retain the original owner and release only attempt ownership"
    );
    rt.block_on(Arc::try_unwrap(staging).ok().unwrap().close())
        .unwrap();
}

#[test]
fn clean_stream_promotes_unpublished_prepared_recipe_without_segment_rewrite() {
    use crate::git::filter_process::PktLineReader;

    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("model.bin");
    let content = (0..9 * 1024 * 1024)
        .map(|index| (index as u64).wrapping_mul(2_654_435_761).to_le_bytes()[3])
        .collect::<Vec<_>>();
    std::fs::write(&path, &content).unwrap();
    let staging = Arc::new(
        rt.block_on(crab_staging::StagingArea::open(
            tmp.path().join(".crab/staging"),
        ))
        .expect("open staging"),
    );
    let prepared = rt
        .block_on(crab_staging::stream::stage_file_streaming(
            &path,
            tmp.path(),
            &staging,
            crab_staging::stream::StreamStageProgress {
                xorb_builder: Some(crab_staging::stream::StreamStageXorbBuilder::new(
                    1,
                    crab_xet::xorb::builder::XorbBuilder::new,
                )),
                ..crab_staging::stream::StreamStageProgress::default()
            },
            &tokio_util::sync::CancellationToken::new(),
        ))
        .expect("prepare file");
    assert_eq!(staging.stats().unwrap().current_segment_bytes, 0);
    assert_eq!(
        staging
            .unpublished_local_recipe_for_path(Path::new("model.bin"))
            .unwrap(),
        Some(prepared.recipe.clone())
    );

    let stager: Box<dyn ChunkStager> = Box::new(StagingChunkStager::new(
        Arc::clone(&staging),
        rt.handle().clone(),
    ));
    let mut session = CleanSession::with_deps(
        AppContext::default(),
        Box::new(NoopFileIndexChecker),
        stager,
        &[],
        u64::MAX,
        1,
    );
    let framed = frame_as_pktlines(&content);
    let mut reader = PktLineReader::from_slice(&framed);

    let pointer = session.clean_stream("model.bin", &mut reader).unwrap();

    assert_eq!(
        Pointer::parse(&pointer).unwrap().file_hash,
        prepared.file_hash
    );
    assert_eq!(
        staging.stats().unwrap().current_segment_bytes,
        0,
        "promotion must reuse the prepared authority without provisional segment writes"
    );
}
