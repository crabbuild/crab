//! Clean pipeline: streaming chunker + blake3 + staging + index.db + pointer.
//!
//! The clean path runs at `git add` time. It hashes file content via blake3,
//! chunks it via CDC, stages chunks locally, records them in index.db, and
//! emits a pointer blob. The slow path is local-only; the fast path
//! performs bounded remote metadata/object HEADs before it skips staging.
//!
//! The fast path skips staging for files already known to
//! the file-index: when the file size exceeds `fastpath_min_size` and the
//! session-scoped bloom filter reports a hit, a HEAD request to the
//! file-index confirms existence and the referenced shard object exists.
//! On success the pointer is emitted directly with a `shard-hint`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::cache::ShardHintCache;
use crate::core::context::AppContext;
use crate::core::error::{CrabError, Result};
use crate::core::pattern::PatternFilter;
use crate::read::PointerCandidate;
use crate::storage::StoreLayout;
use bytes::{Bytes, BytesMut};
use crab_git::lfs_pointer::{LfsPointer, MAX_LFS_POINTER_SIZE};
use crab_git::pointer_detect::{PointerKind, classify};
use crab_staging::StagingArea;
use crab_staging::recipe::{ChunkingPolicyId, FileRecipe, RecipeChunk, RecipePage, RecipeRecorder};
use crab_types::pointer::Pointer;
use crab_xet::hash::MerkleHash;
use gix_object::Find;

/// Default capacity for the in-memory chunk-buffer ring (32 MiB).
pub const DEFAULT_CHUNK_BUFFER_CAP: usize = 32 * 1024 * 1024;

/// Default minimum file size for the fast path (64 MiB).
pub const DEFAULT_FASTPATH_MIN_SIZE: u64 = 64 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Session-scoped bloom filter
// ---------------------------------------------------------------------------

/// Lightweight bloom filter tracking known `file_hash` values from the local
/// file-index. Populated at session start and consulted on each clean to
/// decide whether the fast path is worth attempting.
///
/// Uses a simple bit-vector with k=3 hash functions derived from the
/// blake3 file hash. False positives are expected and tracked via the
/// `clean_fastpath_false_positives` counter.
#[derive(Debug)]
struct FileHashBloom {
    bits: Vec<u64>,
    num_bits: u64,
}

impl FileHashBloom {
    /// Create a bloom filter sized for `expected_items` with ~1% FPR.
    fn new(expected_items: usize) -> Self {
        // ~10 bits per item for ~1% FPR with k=3.
        let num_bits = ((expected_items as u64).max(64)) * 10;
        let words = num_bits.div_ceil(64) as usize;
        Self {
            bits: vec![0u64; words],
            num_bits,
        }
    }

    /// Insert a file hash into the bloom filter.
    fn insert(&mut self, file_hash: &[u8; 32]) {
        for idx in self.hash_indices(file_hash) {
            let word = (idx / 64) as usize;
            let bit = idx % 64;
            if word < self.bits.len() {
                self.bits[word] |= 1 << bit;
            }
        }
    }

    /// Check if a file hash might be in the bloom filter.
    ///
    /// Returns `false` for definite misses, `true` for possible hits
    /// (which may be false positives).
    fn maybe_contains(&self, file_hash: &[u8; 32]) -> bool {
        for idx in self.hash_indices(file_hash) {
            let word = (idx / 64) as usize;
            let bit = idx % 64;
            if word >= self.bits.len() || (self.bits[word] & (1 << bit)) == 0 {
                return false;
            }
        }
        true
    }

    /// Derive k=3 bit indices from the 32-byte hash.
    fn hash_indices(&self, hash: &[u8; 32]) -> [u64; 3] {
        // Use non-overlapping 8-byte slices from the hash as independent
        // hash values, then reduce modulo num_bits.
        let h1 = u64::from_le_bytes(hash[0..8].try_into().unwrap_or([0; 8]));
        let h2 = u64::from_le_bytes(hash[8..16].try_into().unwrap_or([0; 8]));
        let h3 = u64::from_le_bytes(hash[16..24].try_into().unwrap_or([0; 8]));
        [h1 % self.num_bits, h2 % self.num_bits, h3 % self.num_bits]
    }

    fn encode(&self) -> Vec<u8> {
        let mut data = Vec::with_capacity(8 + self.bits.len() * 8);
        data.extend_from_slice(&self.num_bits.to_le_bytes());
        for word in &self.bits {
            data.extend_from_slice(&word.to_le_bytes());
        }
        data
    }

    fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < 8 {
            return None;
        }
        let num_bits = u64::from_le_bytes(data[0..8].try_into().ok()?);
        if num_bits == 0 {
            return None;
        }
        let words_bytes = &data[8..];
        if words_bytes.len() % 8 != 0 {
            return None;
        }
        let bits: Vec<u64> = words_bytes
            .chunks_exact(8)
            .map(|chunk| u64::from_le_bytes(chunk.try_into().unwrap_or([0; 8])))
            .collect();
        let expected_words = num_bits.div_ceil(64) as usize;
        if bits.len() != expected_words {
            return None;
        }
        Some(Self { bits, num_bits })
    }
}

// ---------------------------------------------------------------------------
// File-index checker
// ---------------------------------------------------------------------------

/// Result of a file-index lookup for a given file hash.
#[derive(Debug)]
pub struct FileIndexHeadResult {
    /// Whether the file hash exists in the file-index.
    pub exists: bool,
    /// Shard hash hint from the response headers, if available.
    pub shard_hint: Option<[u8; 32]>,
}

/// Trait abstracting the file-index fast-path check for testability.
///
/// The real implementation resolves `file_hash -> shard_hash` through
/// the native pointer catalog and verifies the referenced shard object exists.
pub trait FileIndexChecker: Send {
    /// Check whether the file is already reconstructable from remote storage.
    ///
    /// Returns existence + optional shard-hint on success.
    fn head_file_index(&self, file_hash: &[u8; 32]) -> Result<FileIndexHeadResult>;

    /// Resolve exact Git intent through the same captured authority as recipes.
    fn is_literal_candidate(&self, candidate: &PointerCandidate) -> Result<bool>;
}

/// No-op checker that always reports files as unknown (disables fast path).
#[derive(Debug, Default)]
struct NoopFileIndexChecker;

impl FileIndexChecker for NoopFileIndexChecker {
    fn is_literal_candidate(&self, _candidate: &PointerCandidate) -> Result<bool> {
        // No configured catalog has the explicit local syntax contract.
        Ok(false)
    }

    fn head_file_index(&self, _file_hash: &[u8; 32]) -> Result<FileIndexHeadResult> {
        Ok(FileIndexHeadResult {
            exists: false,
            shard_hint: None,
        })
    }
}

/// Retain a configured capture failure without blocking ordinary offline clean.
pub struct FailedFileIndexChecker(pub Arc<CrabError>);

impl FileIndexChecker for FailedFileIndexChecker {
    fn head_file_index(&self, _file_hash: &[u8; 32]) -> Result<FileIndexHeadResult> {
        Ok(FileIndexHeadResult {
            exists: false,
            shard_hint: None,
        })
    }

    fn is_literal_candidate(&self, _candidate: &PointerCandidate) -> Result<bool> {
        Err(CrabError::PointerIntentUnknown {
            source: self.0.clone(),
        })
    }
}

/// Captures literal and native recipe authority in one owned shared lookup.
pub struct StoreFileIndexChecker {
    router: StoreLayout,
    handle: tokio::runtime::Handle,
    lookup: crab_metadata::file_index_lookup::SharedFileIndexLookup,
}

impl StoreFileIndexChecker {
    /// Create a lazy checker on the runtime used by the blocking filter worker.
    pub fn new(router: StoreLayout, handle: tokio::runtime::Handle) -> Self {
        let lookup = crab_metadata::file_index_lookup::SharedFileIndexLookup::new_for_storage(
            router.store().as_storage(),
            router.repo_prefix(),
        );
        Self {
            router,
            handle,
            lookup,
        }
    }
}

impl Drop for StoreFileIndexChecker {
    fn drop(&mut self) {
        // The synchronous filter owns this reader; drain it before the worker exits.
        let lookup = self.lookup.clone();
        let handle = self.handle.clone();
        let close = std::thread::Builder::new()
            .name("crab-file-index-close".to_owned())
            .spawn(move || handle.block_on(lookup.close()));
        match close {
            Ok(thread) => match thread.join() {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::warn!(error = %error, "clean file-index reader close failed")
                }
                Err(_) => tracing::warn!("clean file-index close worker panicked"),
            },
            Err(error) => {
                tracing::warn!(error = %error, "failed to start clean file-index close worker")
            }
        }
    }
}

impl FileIndexChecker for StoreFileIndexChecker {
    fn is_literal_candidate(&self, candidate: &PointerCandidate) -> Result<bool> {
        self.handle.block_on(self.lookup.capture_literal_blobs())?;
        candidate.is_literal(&self.lookup)
    }

    fn head_file_index(&self, file_hash: &[u8; 32]) -> Result<FileIndexHeadResult> {
        let merkle = MerkleHash::from(*file_hash);
        let shard_hash = self.handle.block_on(self.lookup.lookup(&merkle))?;

        Ok(match shard_hash {
            Some(hash) => {
                let shard_path = self.router.shard_path(&hash);
                match self.handle.block_on(self.router.store().head(&shard_path)) {
                    Ok(_) => FileIndexHeadResult {
                        exists: true,
                        shard_hint: Some(hash.into()),
                    },
                    Err(CrabError::NotFound { .. }) => {
                        tracing::warn!(
                            file_hash = %merkle.hex(),
                            shard_hash = %hash.hex(),
                            "clean fast path: file-index hit points at missing shard"
                        );
                        FileIndexHeadResult {
                            exists: false,
                            shard_hint: None,
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
            None => FileIndexHeadResult {
                exists: false,
                shard_hint: None,
            },
        })
    }
}

// ---------------------------------------------------------------------------
// Staging trait
// ---------------------------------------------------------------------------

/// Trait abstracting chunk staging for testability.
///
/// The real implementation writes chunks to the segment-based staging area
/// and records them in index.db within a transaction.
pub trait ChunkStager: Send {
    /// Return the local reader-ingestion owner when this backend provides it.
    ///
    /// The default preserves custom stagers in the released v1.2.4 API.
    fn reader_stager(&self) -> Option<&StagingChunkStager> {
        None
    }

    /// Stage a batch of chunks transactionally.
    ///
    /// On success, all chunks are recorded in index.db. Callers must
    /// flush the stager before emitting the corresponding pointer so
    /// recovery preserves the durable segment boundary. On failure,
    /// callers must not emit that pointer; a later retry will retire
    /// stale rows before re-staging.
    ///
    /// Chunks are passed as `(hash, data)` pairs where `data` is `Bytes`
    /// (zero-copy reference-counted) to avoid copying chunk data out of
    /// the CDC output.
    ///
    /// `chunk_index_offset` is the number of chunks of this file that
    /// have already been staged by previous calls. The implementation
    /// must assign `chunk_index = offset + i` to each chunk so
    /// consecutive batches produce non-overlapping
    /// `(file_hash, chunk_index)` keys. Pass `0` for the first batch.
    fn stage_chunks(
        &self,
        chunks: &[([u8; 32], Bytes)],
        file_hash: &[u8; 32],
        file_size: u64,
        chunk_index_offset: u64,
    ) -> Result<()>;

    /// Persist the canonical recipe/path lease before emitting its pointer.
    fn publish_recipe(&self, _path: &Path, _recipe: &FileRecipe) -> Result<()> {
        Ok(())
    }

    /// Preserve a locally staged recipe already referenced by Git history.
    fn preserve_committed_recipe(&self, _pointer: &Pointer) -> Result<()> {
        Ok(())
    }

    /// Return whether the exact recipe already has durable local payload rows.
    fn has_recipe(&self, _recipe: &FileRecipe) -> Result<bool> {
        Ok(false)
    }

    /// Return a verified unpublished recipe that can be promoted without
    /// rewriting its locally retained payload.
    fn unpublished_local_recipe_for_path(&self, _path: &Path) -> Result<Option<FileRecipe>> {
        Ok(None)
    }

    /// Read one bounded metadata page from the prepared recipe.
    fn prepared_recipe_page(
        &self,
        _recipe: &FileRecipe,
        _start_occurrence: u64,
    ) -> Result<RecipePage> {
        Err(CrabError::Internal(
            "prepared recipe paging is unavailable".to_owned(),
        ))
    }

    /// Read a bounded ordered group of locally authoritative recipe chunks.
    fn prepared_chunk_payloads(&self, _chunks: &[RecipeChunk]) -> Result<Vec<Bytes>> {
        Err(CrabError::Internal(
            "prepared chunk replay is unavailable".to_owned(),
        ))
    }

    /// Adopt chunks staged under a provisional hash into the final file hash.
    ///
    /// Streaming clean callers use this after EOF, once Blake3 has
    /// finalized the real file hash. The default no-op keeps unit-test
    /// stagers lightweight; production stagers must make the rename
    /// durable before the pointer is emitted.
    fn adopt_staged_file(
        &self,
        _source_file_hash: &[u8; 32],
        _target_file_hash: &[u8; 32],
        _file_size: u64,
    ) -> Result<()> {
        Ok(())
    }

    /// Drop a provisional file and its staged rows when the clean fast path wins.
    fn discard_staged_file(&self, _file_hash: &[u8; 32]) -> Result<()> {
        Ok(())
    }

    /// Flush any staged bytes that must be durable before the pointer
    /// is emitted to Git.
    ///
    /// Implementations that only record in-memory/test state may leave
    /// this as a no-op.
    fn flush_pending(&self) -> Result<()> {
        Ok(())
    }
}

/// No-op stager that accepts all chunks for tests and dependency injection.
#[derive(Debug, Default)]
struct NoopChunkStager;

impl ChunkStager for NoopChunkStager {
    fn stage_chunks(
        &self,
        _chunks: &[([u8; 32], Bytes)],
        _file_hash: &[u8; 32],
        _file_size: u64,
        _chunk_index_offset: u64,
    ) -> Result<()> {
        Ok(())
    }
}

/// Real chunk stager backed by the segment-based [`StagingArea`].
///
/// Bridges the synchronous [`ChunkStager`] trait with the async
/// `StagingArea` API by using `Handle::block_on`. This is safe because
/// the filter-process loop runs inside `spawn_blocking`, so blocking on
/// async calls won't starve the tokio runtime.
#[derive(Clone)]
pub struct StagingChunkStager {
    staging: Arc<StagingArea>,
    handle: tokio::runtime::Handle,
}

impl StagingChunkStager {
    /// Create a new stager wrapping the given staging area.
    ///
    /// `handle` must be a handle to the tokio runtime that owns the
    /// staging area's async locks.
    pub fn new(staging: Arc<StagingArea>, handle: tokio::runtime::Handle) -> Self {
        Self { staging, handle }
    }

    fn stage_reader<R: tokio::io::AsyncRead + Unpin>(
        &self,
        reader: &mut R,
        path: &Path,
        ctx: &AppContext,
    ) -> Result<crab_staging::stream::StreamStageResult> {
        use crab_staging::stream::{StreamStageProgress, StreamStageXorbBuilder};
        use crab_xet::xorb::builder::XorbBuilder;

        let config = Arc::new(crate::git::push::PushConfig::from_config(ctx.config()));
        let builder = StreamStageXorbBuilder::new(1, move || {
            config.configure_builder(XorbBuilder::with_policy(config.compression_policy()))
        });
        self.handle
            .block_on(crab_staging::stream::stage_reader_streaming(
                reader,
                path,
                &self.staging,
                StreamStageProgress {
                    xorb_builder: Some(builder),
                    ..StreamStageProgress::default()
                },
                &ctx.cancel_token(),
            ))
            .map_err(CrabError::from)
    }
}

// SAFETY: StagingArea is Send (Arc-wrapped internals), and Handle is Send+Sync.
unsafe impl Send for StagingChunkStager {}

impl ChunkStager for StagingChunkStager {
    fn reader_stager(&self) -> Option<&StagingChunkStager> {
        Some(self)
    }

    fn stage_chunks(
        &self,
        chunks: &[([u8; 32], Bytes)],
        file_hash: &[u8; 32],
        file_size: u64,
        chunk_index_offset: u64,
    ) -> Result<()> {
        let file_merkle = MerkleHash::from(*file_hash);

        // Pre-insert the file row so the staging index can attach every
        // pending row to the final file hash before the pointer is emitted.
        self.staging.pre_register_file(&file_merkle, file_size)?;

        // Build the batch: convert hashes and borrow data slices.
        let batch: Vec<(MerkleHash, &[u8])> = chunks
            .iter()
            .map(|(hash, data)| (MerkleHash::from(*hash), data.as_ref()))
            .collect();

        let refs: Vec<(&MerkleHash, &[u8])> =
            batch.iter().map(|(hash, data)| (hash, *data)).collect();

        // Stage all chunks in a single batch — one writer lock, one
        // SQLite transaction, and the staging layer's own threshold
        // flush check. The clean checkpoint performs the final flush
        // before emitting the pointer, so mid-stream fsyncs are only a
        // crash-recovery boundary.
        self.handle.block_on(self.staging.stage_chunks_batch(
            &refs,
            &file_merkle,
            chunk_index_offset,
        ))?;

        tracing::debug!(
            file_hash = %file_merkle.hex(),
            chunks = chunks.len(),
            size = file_size,
            "staged chunks for file (batch)"
        );

        Ok(())
    }

    fn publish_recipe(&self, path: &Path, recipe: &FileRecipe) -> Result<()> {
        let batch_id = self.staging.create_batch()?;
        let file_hash = recipe.file_hash();
        let publish = (|| -> Result<()> {
            self.staging
                .pre_register_file(&file_hash, recipe.file_size())?;
            self.staging
                .record_verified_recipe_lease(&batch_id, path, recipe)?;
            self.staging
                .record_file_path(&file_hash, &path.to_string_lossy())?;
            self.staging.delegate_publication(&[(&batch_id, path)])?;
            Ok(())
        })();
        if let Err(error) = publish {
            let _ = self.staging.rollback_batch(&batch_id);
            let _ = self.staging.retire_file_if_unleased(&file_hash);
            return Err(error);
        }
        Ok(())
    }

    fn preserve_committed_recipe(&self, pointer: &Pointer) -> Result<()> {
        self.staging.preserve_published_history_recipe(
            &MerkleHash::from(pointer.file_hash),
            pointer.size,
        )?;
        Ok(())
    }

    fn has_recipe(&self, recipe: &FileRecipe) -> Result<bool> {
        self.staging
            .has_verified_local_recipe(recipe)
            .map_err(CrabError::from)
    }

    fn unpublished_local_recipe_for_path(&self, path: &Path) -> Result<Option<FileRecipe>> {
        self.staging
            .unpublished_local_recipe_for_path(path)
            .map_err(CrabError::from)
    }

    fn prepared_recipe_page(
        &self,
        recipe: &FileRecipe,
        start_occurrence: u64,
    ) -> Result<RecipePage> {
        self.staging
            .recipe_page(recipe, start_occurrence)
            .map_err(CrabError::from)
    }

    fn prepared_chunk_payloads(&self, chunks: &[RecipeChunk]) -> Result<Vec<Bytes>> {
        let hashes = chunks
            .iter()
            .map(|chunk| chunk.chunk_hash)
            .collect::<Vec<_>>();
        let payloads = self
            .handle
            .block_on(self.staging.get_chunks_batch(&hashes))?
            .into_iter()
            .map(|(_, payload)| payload)
            .collect::<Vec<_>>();
        if payloads.len() != chunks.len() {
            return Err(CrabError::StagingCorrupt(format!(
                "prepared replay returned {} chunks for {} recipe terms",
                payloads.len(),
                chunks.len()
            )));
        }
        Ok(payloads)
    }

    fn adopt_staged_file(
        &self,
        source_file_hash: &[u8; 32],
        target_file_hash: &[u8; 32],
        file_size: u64,
    ) -> Result<()> {
        let source = MerkleHash::from(*source_file_hash);
        let target = MerkleHash::from(*target_file_hash);
        let adopted = self
            .staging
            .adopt_staged_file(&source, &target, file_size)?;

        tracing::debug!(
            source_file_hash = %source.hex(),
            target_file_hash = %target.hex(),
            rows = adopted,
            size = file_size,
            "clean filter: adopted provisional staged file"
        );

        Ok(())
    }

    fn discard_staged_file(&self, file_hash: &[u8; 32]) -> Result<()> {
        let file_merkle = MerkleHash::from(*file_hash);
        let removed = self.staging.unregister_file(&file_merkle)?;
        let abandoned = self.handle.block_on(self.staging.clean_abandoned(true));

        tracing::debug!(
            file_hash = %file_merkle.hex(),
            removed,
            "clean filter: discarded provisional staged file"
        );

        match abandoned {
            Ok((segments_removed, bytes_reclaimed, pending_removed)) => {
                if segments_removed > 0 || bytes_reclaimed > 0 || pending_removed > 0 {
                    tracing::debug!(
                        file_hash = %file_merkle.hex(),
                        segments_removed,
                        bytes_reclaimed,
                        pending_removed,
                        "clean filter: reclaimed discarded provisional staging"
                    );
                }
            }
            Err(e) => {
                tracing::warn!(
                    file_hash = %file_merkle.hex(),
                    error = %e,
                    "clean filter: discarded provisional rows but could not reclaim abandoned staging bytes"
                );
            }
        }

        Ok(())
    }

    fn flush_pending(&self) -> Result<()> {
        self.handle.block_on(self.staging.flush_pending())?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// BatchedChunkStager
// ---------------------------------------------------------------------------

/// Maximum number of accumulated chunks before sealing a staging batch.
/// Keeps each SQLite transaction modest without fsyncing per chunk.
const STAGER_BATCH_THRESHOLD: usize = 64;

/// Buffers CDC chunks until the file hash is known or the memory cap is reached.
///
/// Small files keep the old no-I/O fast path: staging can be skipped after
/// EOF when the file-index already knows the hash. Larger streams spill into
/// [`ProvisionalChunkStager`] so chunk payload memory stays bounded.
struct BatchedChunkStager {
    /// Accumulated chunk batches, each ready for a single `stage_chunks` call.
    batches: Vec<Vec<([u8; 32], Bytes)>>,
    /// Current batch being filled during the CDC loop.
    current_batch: Vec<([u8; 32], Bytes)>,
    /// Total chunks accumulated across all batches.
    total_chunks: usize,
    /// Total chunk payload bytes currently buffered in memory.
    total_bytes: usize,
}

impl BatchedChunkStager {
    /// Create a new stager with pre-allocated capacity.
    fn new(estimated_chunks: usize) -> Self {
        Self {
            batches: Vec::new(),
            current_batch: Vec::with_capacity(estimated_chunks.min(STAGER_BATCH_THRESHOLD)),
            total_chunks: 0,
            total_bytes: 0,
        }
    }

    /// Add CDC chunks to the current batch. When the batch reaches the
    /// threshold, it is sealed and a new batch starts.
    fn add_chunks(&mut self, chunks: Vec<crab_xet::chunker::Chunk>) {
        for c in chunks {
            let hash_bytes: [u8; 32] = c.hash.into();
            self.total_bytes = self.total_bytes.saturating_add(c.data.len());
            self.current_batch.push((hash_bytes, c.data));
            self.total_chunks += 1;

            if self.current_batch.len() >= STAGER_BATCH_THRESHOLD {
                let full_batch = std::mem::replace(
                    &mut self.current_batch,
                    Vec::with_capacity(STAGER_BATCH_THRESHOLD),
                );
                self.batches.push(full_batch);
            }
        }
    }

    /// Total number of chunks accumulated so far.
    fn chunk_count(&self) -> usize {
        self.total_chunks
    }

    /// Buffered payload bytes currently held in memory.
    fn buffered_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Move all buffered chunks into provisional staging.
    fn spill_into(
        &mut self,
        provisional: &mut ProvisionalChunkStager,
        stager: &mut Box<dyn ChunkStager>,
    ) -> Result<()> {
        if !self.current_batch.is_empty() {
            let full_batch = std::mem::replace(
                &mut self.current_batch,
                Vec::with_capacity(STAGER_BATCH_THRESHOLD),
            );
            self.batches.push(full_batch);
        }

        let batches = std::mem::take(&mut self.batches);
        for batch in batches {
            provisional.stage_batch(batch, stager)?;
        }

        self.total_chunks = 0;
        self.total_bytes = 0;
        Ok(())
    }

    #[cfg(test)]
    fn checkpoint(
        &mut self,
        stager: &mut Box<dyn ChunkStager>,
        file_hash: &[u8; 32],
        file_size: u64,
    ) -> Result<()> {
        if !self.current_batch.is_empty() {
            let full_batch = std::mem::replace(
                &mut self.current_batch,
                Vec::with_capacity(STAGER_BATCH_THRESHOLD),
            );
            self.batches.push(full_batch);
        }
        let batches = std::mem::take(&mut self.batches);
        if batches.is_empty() {
            self.total_bytes = 0;
            return Ok(());
        }
        Self::stage_batches(batches, stager, file_hash, file_size)?;
        self.total_bytes = 0;
        stager.flush_pending()
    }

    #[cfg(test)]
    fn stage_batches(
        batches: Vec<Vec<([u8; 32], Bytes)>>,
        stager: &mut Box<dyn ChunkStager>,
        file_hash: &[u8; 32],
        file_size: u64,
    ) -> Result<()> {
        let mut offset = 0u64;
        for batch in batches {
            let batch_len = u64::try_from(batch.len()).map_err(|_| {
                CrabError::StagingCorrupt("clean staging batch length overflow".to_owned())
            })?;
            stager.stage_chunks(&batch, file_hash, file_size, offset)?;
            offset = offset.checked_add(batch_len).ok_or_else(|| {
                CrabError::StagingCorrupt("clean staging chunk index overflow".to_owned())
            })?;
        }
        Ok(())
    }
}

/// Stages chunks under a provisional file hash until the final hash is known.
struct ProvisionalChunkStager {
    file_hash: [u8; 32],
    current_batch: Vec<([u8; 32], Bytes)>,
    staged_chunks: u64,
}

impl ProvisionalChunkStager {
    fn new(pathname: &str) -> Self {
        Self {
            file_hash: provisional_file_hash(pathname),
            current_batch: Vec::with_capacity(STAGER_BATCH_THRESHOLD),
            staged_chunks: 0,
        }
    }

    fn add_chunks(
        &mut self,
        chunks: Vec<crab_xet::chunker::Chunk>,
        stager: &mut Box<dyn ChunkStager>,
    ) -> Result<()> {
        for c in chunks {
            let hash_bytes: [u8; 32] = c.hash.into();
            self.current_batch.push((hash_bytes, c.data));

            if self.current_batch.len() >= STAGER_BATCH_THRESHOLD {
                self.flush_current_batch(stager)?;
            }
        }
        Ok(())
    }

    fn chunk_count(&self) -> Result<usize> {
        let current = u64::try_from(self.current_batch.len()).map_err(|_| {
            CrabError::StagingCorrupt("provisional clean batch length overflow".to_owned())
        })?;
        let total = self.staged_chunks.checked_add(current).ok_or_else(|| {
            CrabError::StagingCorrupt("provisional clean chunk count overflow".to_owned())
        })?;
        usize::try_from(total).map_err(|_| {
            CrabError::StagingCorrupt("provisional clean chunk count cannot be represented".into())
        })
    }

    fn stage_batch(
        &mut self,
        batch: Vec<([u8; 32], Bytes)>,
        stager: &mut Box<dyn ChunkStager>,
    ) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }

        let batch_len = u64::try_from(batch.len()).map_err(|_| {
            CrabError::StagingCorrupt(format!(
                "provisional clean batch length {} cannot be represented",
                batch.len()
            ))
        })?;
        stager.stage_chunks(&batch, &self.file_hash, 0, self.staged_chunks)?;
        self.staged_chunks = self.staged_chunks.checked_add(batch_len).ok_or_else(|| {
            CrabError::StagingCorrupt(format!(
                "provisional clean chunk index overflow at offset {}",
                self.staged_chunks
            ))
        })?;
        Ok(())
    }

    fn flush_current_batch(&mut self, stager: &mut Box<dyn ChunkStager>) -> Result<()> {
        if self.current_batch.is_empty() {
            return Ok(());
        }
        let batch = std::mem::replace(
            &mut self.current_batch,
            Vec::with_capacity(STAGER_BATCH_THRESHOLD),
        );
        self.stage_batch(batch, stager)
    }

    fn checkpoint(
        &mut self,
        stager: &mut Box<dyn ChunkStager>,
        final_file_hash: &[u8; 32],
        file_size: u64,
    ) -> Result<()> {
        self.flush_current_batch(stager)?;
        stager.adopt_staged_file(&self.file_hash, final_file_hash, file_size)?;
        stager.flush_pending()
    }

    fn discard(&mut self, stager: &mut Box<dyn ChunkStager>) -> Result<()> {
        self.current_batch.clear();
        if let Err(e) = stager.discard_staged_file(&self.file_hash) {
            tracing::warn!(
                provisional_file_hash = %hex_encode(&self.file_hash),
                error = %e,
                "clean filter: failed to discard provisional staging after fast path"
            );
            return Err(e);
        }
        Ok(())
    }
}

fn discard_provisional_stager(
    provisional: &mut Option<ProvisionalChunkStager>,
    stager: &mut Box<dyn ChunkStager>,
) -> Result<()> {
    if let Some(mut provisional) = provisional.take() {
        provisional.discard(stager)?;
    }
    Ok(())
}

fn provisional_file_hash(pathname: &str) -> [u8; 32] {
    static NEXT_PROVISIONAL_FILE_ID: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(1);

    let id = NEXT_PROVISIONAL_FILE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"crab provisional clean staging v1\0");
    hasher.update(pathname.as_bytes());
    hasher.update(&std::process::id().to_le_bytes());
    hasher.update(&id.to_le_bytes());
    *hasher.finalize().as_bytes()
}

fn buffer_or_stage_clean_chunks(
    chunks: Vec<crab_xet::chunker::Chunk>,
    buffered: &mut BatchedChunkStager,
    provisional: &mut Option<ProvisionalChunkStager>,
    stager: &mut Box<dyn ChunkStager>,
    recipe_recorder: &mut RecipeRecorder,
    pathname: &str,
    buffer_cap: usize,
) -> Result<()> {
    if chunks.is_empty() {
        return Ok(());
    }

    record_clean_chunks(recipe_recorder, &chunks)?;

    if let Some(provisional) = provisional.as_mut() {
        return provisional.add_chunks(chunks, stager);
    }

    buffered.add_chunks(chunks);
    if buffered.buffered_bytes() <= buffer_cap {
        return Ok(());
    }

    let mut next = ProvisionalChunkStager::new(pathname);
    buffered.spill_into(&mut next, stager)?;
    *provisional = Some(next);
    Ok(())
}

fn record_clean_chunks(
    recorder: &mut RecipeRecorder,
    chunks: &[crab_xet::chunker::Chunk],
) -> Result<()> {
    for chunk in chunks {
        recorder.record(
            MerkleHash::from(<[u8; 32]>::from(chunk.hash)),
            u64::try_from(chunk.data.len()).map_err(|_| {
                CrabError::StagingCorrupt("clean chunk length cannot be represented".to_owned())
            })?,
        )?;
    }
    Ok(())
}

const PREPARED_REPLAY_BATCH_CHUNKS: usize = 64;

struct PreparedRecipeCursor {
    recipe: FileRecipe,
    page: Option<RecipePage>,
    page_index: usize,
    next_occurrence: u64,
    next_offset: u64,
}

impl PreparedRecipeCursor {
    fn new(recipe: FileRecipe) -> Self {
        Self {
            recipe,
            page: None,
            page_index: 0,
            next_occurrence: 0,
            next_offset: 0,
        }
    }

    fn next(&mut self, stager: &dyn ChunkStager) -> Result<Option<RecipeChunk>> {
        if self.next_occurrence == self.recipe.chunk_count() {
            return Ok(None);
        }
        if self.next_occurrence > self.recipe.chunk_count() {
            return Err(CrabError::StagingCorrupt(
                "prepared recipe cursor exceeded its chunk count".to_owned(),
            ));
        }

        if self
            .page
            .as_ref()
            .is_none_or(|page| self.page_index == page.chunks.len())
        {
            let page = stager.prepared_recipe_page(&self.recipe, self.next_occurrence)?;
            if page.start_occurrence != self.next_occurrence
                || page.start_offset != self.next_offset
                || page.chunks.is_empty()
                || page.next_occurrence() > self.recipe.chunk_count()
            {
                return Err(CrabError::StagingCorrupt(format!(
                    "prepared recipe page at occurrence {} is non-contiguous",
                    self.next_occurrence
                )));
            }
            self.page = Some(page);
            self.page_index = 0;
        }

        let chunk = self
            .page
            .as_ref()
            .and_then(|page| page.chunks.get(self.page_index))
            .copied()
            .ok_or_else(|| {
                CrabError::StagingCorrupt(
                    "prepared recipe page ended before its declared chunks".to_owned(),
                )
            })?;
        if chunk.offset != self.next_offset || chunk.len == 0 {
            return Err(CrabError::StagingCorrupt(format!(
                "prepared recipe chunk {} has an invalid byte range",
                self.next_occurrence
            )));
        }
        self.page_index += 1;
        self.next_occurrence = self.next_occurrence.checked_add(1).ok_or_else(|| {
            CrabError::StagingCorrupt("prepared recipe occurrence overflow".to_owned())
        })?;
        self.next_offset = self.next_offset.checked_add(chunk.len).ok_or_else(|| {
            CrabError::StagingCorrupt("prepared recipe byte offset overflow".to_owned())
        })?;
        Ok(Some(chunk))
    }
}

enum PreparedVerification {
    Matching,
    Exact,
    Changed {
        verified_occurrences: u64,
        bytes: Bytes,
    },
}

struct PreparedRecipeVerifier {
    cursor: PreparedRecipeCursor,
    expected: Option<RecipeChunk>,
    pending: BytesMut,
    verified_occurrences: u64,
}

impl PreparedRecipeVerifier {
    fn new(recipe: FileRecipe) -> Self {
        Self {
            cursor: PreparedRecipeCursor::new(recipe),
            expected: None,
            pending: BytesMut::new(),
            verified_occurrences: 0,
        }
    }

    fn feed(&mut self, mut input: &[u8], stager: &dyn ChunkStager) -> Result<PreparedVerification> {
        while !input.is_empty() {
            if self.expected.is_none() {
                self.expected = self.cursor.next(stager)?;
            }
            let Some(expected) = self.expected else {
                return Ok(self.changed(input));
            };
            let expected_len = usize::try_from(expected.len).map_err(|_| {
                CrabError::StagingCorrupt(
                    "prepared recipe chunk length cannot be represented".to_owned(),
                )
            })?;
            let needed = expected_len
                .checked_sub(self.pending.len())
                .ok_or_else(|| {
                    CrabError::StagingCorrupt(
                        "prepared verification buffered beyond its chunk boundary".to_owned(),
                    )
                })?;
            let take = needed.min(input.len());
            self.pending.extend_from_slice(&input[..take]);
            input = &input[take..];
            if self.pending.len() != expected_len {
                return Ok(PreparedVerification::Matching);
            }
            if crab_xet::hash::compute_data_hash(&self.pending) != expected.chunk_hash {
                return Ok(self.changed(input));
            }
            self.pending.clear();
            self.expected = None;
            self.verified_occurrences =
                self.verified_occurrences.checked_add(1).ok_or_else(|| {
                    CrabError::StagingCorrupt(
                        "prepared verification occurrence overflow".to_owned(),
                    )
                })?;
        }
        Ok(PreparedVerification::Matching)
    }

    fn finish(&mut self, stager: &dyn ChunkStager) -> Result<PreparedVerification> {
        if !self.pending.is_empty() {
            return Ok(self.changed(&[]));
        }
        if self.expected.is_none() {
            self.expected = self.cursor.next(stager)?;
        }
        if self.expected.is_some() {
            return Ok(self.changed(&[]));
        }
        Ok(PreparedVerification::Exact)
    }

    fn changed(&mut self, remaining: &[u8]) -> PreparedVerification {
        let mut bytes = std::mem::take(&mut self.pending);
        bytes.extend_from_slice(remaining);
        PreparedVerification::Changed {
            verified_occurrences: self.verified_occurrences,
            bytes: bytes.freeze(),
        }
    }
}

fn prepared_prefix_reader(
    stager: StagingChunkStager,
    recipe: FileRecipe,
    occurrences: u64,
    error: std::rc::Rc<std::cell::RefCell<Option<CrabError>>>,
) -> impl tokio::io::AsyncRead + Unpin {
    let state = (
        stager,
        PreparedRecipeCursor::new(recipe),
        occurrences,
        std::collections::VecDeque::<Bytes>::new(),
    );
    let chunks = futures_util::stream::try_unfold(state, move |state| {
        let error = error.clone();
        async move {
            let (stager, mut cursor, mut remaining, mut payloads) = state;
            let read = async {
                if payloads.is_empty() && remaining > 0 {
                    let mut terms = Vec::new();
                    while remaining > 0 && terms.len() < PREPARED_REPLAY_BATCH_CHUNKS {
                        let chunk = cursor.next(&stager)?.ok_or_else(|| {
                            CrabError::StagingCorrupt(
                                "prepared prefix ended before verified occurrences".to_owned(),
                            )
                        })?;
                        terms.push(chunk);
                        remaining -= 1;
                    }
                    let hashes = terms
                        .iter()
                        .map(|chunk| chunk.chunk_hash)
                        .collect::<Vec<_>>();
                    // This source is polled inside the engine's block_on.
                    // Await staging reads directly; a nested stager bridge
                    // would enter the runtime twice and panic.
                    let read = stager.staging.get_chunks_batch(&hashes).await?;
                    if read.len() != terms.len() {
                        return Err(CrabError::StagingCorrupt(
                            "prepared prefix lost an authoritative chunk".to_owned(),
                        ));
                    }
                    for ((hash, bytes), term) in read.into_iter().zip(terms) {
                        if hash != term.chunk_hash
                            || bytes.len() as u64 != term.len
                            || crab_xet::hash::compute_data_hash(&bytes) != term.chunk_hash
                        {
                            return Err(CrabError::StagingCorrupt(
                                "prepared prefix payload differs from verified input".to_owned(),
                            ));
                        }
                        payloads.push_back(bytes);
                    }
                }
                Ok(payloads.pop_front())
            }
            .await;
            match read {
                Ok(Some(bytes)) => Ok(Some((bytes, (stager, cursor, remaining, payloads)))),
                Ok(None) => Ok(None),
                Err(cause) => {
                    *error.borrow_mut() = Some(cause);
                    Err(std::io::Error::other("prepared prefix read failed"))
                }
            }
        }
    });
    tokio_util::io::StreamReader::new(Box::pin(chunks))
}

struct PreparedChangedReplay {
    chunker: Option<crab_xet::chunker::GearChunker>,
    buffered: BatchedChunkStager,
    provisional: Option<ProvisionalChunkStager>,
    recipe_recorder: RecipeRecorder,
}

impl PreparedChangedReplay {
    fn new() -> Self {
        Self {
            chunker: Some(crab_xet::chunker::GearChunker::new()),
            buffered: BatchedChunkStager::new(1),
            provisional: None,
            recipe_recorder: RecipeRecorder::new(ChunkingPolicyId::XetGearV1_64KiB),
        }
    }

    fn replay_prefix(
        &mut self,
        recipe: &FileRecipe,
        occurrence_count: u64,
        stager: &mut Box<dyn ChunkStager>,
        pathname: &str,
        buffer_cap: usize,
    ) -> Result<()> {
        let mut cursor = PreparedRecipeCursor::new(recipe.clone());
        let mut replayed = 0u64;
        while replayed < occurrence_count {
            let remaining = occurrence_count - replayed;
            let batch_len = usize::try_from(remaining)
                .unwrap_or(usize::MAX)
                .min(PREPARED_REPLAY_BATCH_CHUNKS);
            let mut terms = Vec::with_capacity(batch_len);
            for _ in 0..batch_len {
                terms.push(cursor.next(stager.as_ref())?.ok_or_else(|| {
                    CrabError::StagingCorrupt(
                        "prepared replay prefix exceeded the recipe".to_owned(),
                    )
                })?);
            }
            let payloads = stager.prepared_chunk_payloads(&terms)?;
            if payloads.len() != terms.len() {
                return Err(CrabError::StagingCorrupt(
                    "prepared replay payload cardinality mismatch".to_owned(),
                ));
            }
            for (term, payload) in terms.iter().zip(payloads) {
                if payload.len() as u64 != term.len
                    || crab_xet::hash::compute_data_hash(&payload) != term.chunk_hash
                {
                    return Err(CrabError::StagingCorrupt(format!(
                        "prepared replay payload does not match occurrence {replayed}"
                    )));
                }
                self.feed(&payload, stager, pathname, buffer_cap)?;
                replayed = replayed.checked_add(1).ok_or_else(|| {
                    CrabError::StagingCorrupt("prepared replay occurrence overflow".to_owned())
                })?;
            }
        }
        Ok(())
    }

    fn feed(
        &mut self,
        bytes: &[u8],
        stager: &mut Box<dyn ChunkStager>,
        pathname: &str,
        buffer_cap: usize,
    ) -> Result<()> {
        let chunks = self
            .chunker
            .as_mut()
            .ok_or_else(|| {
                CrabError::Internal("prepared replay chunker already finalized".to_owned())
            })?
            .feed(bytes);
        buffer_or_stage_clean_chunks(
            chunks,
            &mut self.buffered,
            &mut self.provisional,
            stager,
            &mut self.recipe_recorder,
            pathname,
            buffer_cap,
        )
    }

    fn finish(
        &mut self,
        stager: &mut Box<dyn ChunkStager>,
        pathname: &str,
        buffer_cap: usize,
    ) -> Result<()> {
        if let Some(last) = self
            .chunker
            .take()
            .ok_or_else(|| {
                CrabError::Internal("prepared replay chunker already finalized".to_owned())
            })?
            .finalize()
        {
            buffer_or_stage_clean_chunks(
                vec![last],
                &mut self.buffered,
                &mut self.provisional,
                stager,
                &mut self.recipe_recorder,
                pathname,
                buffer_cap,
            )?;
        }
        Ok(())
    }
}

fn feed_prepared_clean_bytes(
    bytes: &[u8],
    prepared: &FileRecipe,
    verifier: &mut Option<PreparedRecipeVerifier>,
    replay: &mut Option<PreparedChangedReplay>,
    stager: &mut Box<dyn ChunkStager>,
    pathname: &str,
    buffer_cap: usize,
) -> Result<()> {
    if let Some(replay) = replay.as_mut() {
        return replay.feed(bytes, stager, pathname, buffer_cap);
    }
    let outcome = verifier
        .as_mut()
        .ok_or_else(|| CrabError::Internal("prepared verifier disappeared".to_owned()))?
        .feed(bytes, stager.as_ref())?;
    if let PreparedVerification::Changed {
        verified_occurrences,
        bytes,
    } = outcome
    {
        *replay = Some(PreparedChangedReplay::new());
        *verifier = None;
        let changed = replay.as_mut().ok_or_else(|| {
            CrabError::Internal("prepared changed-content replay disappeared".to_owned())
        })?;
        changed.replay_prefix(prepared, verified_occurrences, stager, pathname, buffer_cap)?;
        changed.feed(&bytes, stager, pathname, buffer_cap)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// CleanSession
// ---------------------------------------------------------------------------

/// Per-session state for the clean pipeline.
///
/// Maintains the bloom filter, chunk buffer, and metrics across multiple
/// clean operations within a single filter-process invocation. Supports
/// both crab-native (Blake3 + CDC) and LFS (SHA-256) clean paths,
/// selected per-file based on `.gitattributes` `filter=` settings.
pub struct CleanSession {
    ctx: AppContext,
    bloom: FileHashBloom,
    /// File hashes confirmed via HEAD, with their shard hint if the file-index has one.
    confirmed_hashes: HashMap<[u8; 32], Option<[u8; 32]>>,
    file_index_checker: Box<dyn FileIndexChecker>,
    chunk_stager: Box<dyn ChunkStager>,
    chunk_buffer_cap: usize,
    fastpath_min_size: u64,
    /// Compiled include/exclude filter for auto-hydrate. `Some` when
    /// `hydrate.auto = true` and patterns compiled successfully.
    hydrate_filter: Option<PatternFilter>,
    /// Git LFS fetch include/exclude filters used by smudge paths.
    lfs_fetch_filter: Option<crate::lfs::fetch_filter::FetchPathFilter>,
    /// Preserve Git LFS's explicit skip-download-errors behavior for smudge.
    lfs_skip_download_errors: bool,
    /// Resolved local LFS storage for this filter-process session.
    lfs_storage_dir: Option<PathBuf>,
    /// Repository root directory, used to locate `.gitattributes`.
    /// `None` when the repo root could not be determined.
    repo_root: Option<PathBuf>,
    /// Cached LFS-tracked patterns from `.gitattributes`, parsed once at
    /// session start. Used by the legacy classifier and kept in both
    /// modes so the diagnostics in `set_repo_root` can report a count.
    lfs_patterns: Vec<String>,
    /// Consolidated attributes reader built by
    /// [`crate::core::attrs::AttrsReader`]. When `Some`, drives
    /// `is_lfs_tracked` in place of walking `lfs_patterns` with the
    /// hand-rolled glob matcher. Gated behind `gix-pathmatch` so the
    /// legacy classifier stays reachable until the flag flips
    /// default-on.
    ///
    /// Lazily initialized via `OnceLock`: the underlying tree walk +
    /// `gix_attributes` parse is only paid when `is_lfs_tracked` is
    /// actually called, which in current code paths is never (the
    /// filter-process dispatch uses `resolve_filter_for` →
    /// `FilterAttrCache` instead). Without this deferral the
    /// filter-process startup in `crab init` walks the entire working
    /// tree a third time for no benefit.
    #[cfg(feature = "gix-pathmatch")]
    lfs_attrs: std::sync::OnceLock<Option<Arc<crate::core::attrs::AttrsReader>>>,
    /// Persistent `file_hash → shard_hash` mapping used to populate the
    /// `shard-hint` field in emitted pointers. Loaded lazily via
    /// [`load_shard_hints_from_cache`](Self::load_shard_hints_from_cache);
    /// an empty cache (default) simply emits pointers without hints.
    shard_hints: ShardHintCache,
    /// Cached `.gitattributes` filter rules for LFS/XET dispatch.
    /// Built once at `set_repo_root` time and shared across all files
    /// in the session. Resolves `filter=lfs` vs `filter=crab` per file
    /// path with git's "last match wins" semantics.
    filter_attr_cache: Option<crate::git::filter_attr_cache::FilterAttrCache>,
    /// When `Some`, the backing staging area is unavailable for writes
    /// and the crab-native clean path must fail instead of producing
    /// a pointer that points at chunks we never staged. `None` means
    /// the stager is writable (or this is a unit-test session where
    /// staging simply isn't used — tests opt into that by leaving the
    /// flag unset).
    ///
    /// The inner `Option<u32>` carries the holder PID when known, so
    /// the surfaced `CRAB-E0081` error tells the user which process
    /// to resolve.
    #[expect(
        clippy::option_option,
        reason = "outer None means writable staging; inner None means blocked by an unknown holder"
    )]
    staging_unavailable: Option<Option<u32>>,
}

impl CleanSession {
    /// Create a new session with default configuration.
    pub fn new(ctx: AppContext) -> Self {
        let fastpath_min_size = ctx.perf().effective_fastpath_min_size();

        let hydrate_filter = Self::compile_hydrate_filter(&ctx);

        Self {
            ctx,
            bloom: FileHashBloom::new(1024),
            confirmed_hashes: HashMap::new(),
            file_index_checker: Box::new(NoopFileIndexChecker),
            chunk_stager: Box::new(NoopChunkStager),
            chunk_buffer_cap: DEFAULT_CHUNK_BUFFER_CAP,
            fastpath_min_size,
            hydrate_filter,
            lfs_fetch_filter: None,
            lfs_skip_download_errors: false,
            lfs_storage_dir: None,
            repo_root: None,
            lfs_patterns: Vec::new(),
            #[cfg(feature = "gix-pathmatch")]
            lfs_attrs: std::sync::OnceLock::new(),
            filter_attr_cache: None,
            shard_hints: ShardHintCache::new(),
            staging_unavailable: None,
        }
    }

    /// The application context for this session.
    #[must_use]
    pub fn ctx(&self) -> &AppContext {
        &self.ctx
    }

    /// Create a session with custom dependencies.
    pub fn with_deps(
        ctx: AppContext,
        checker: Box<dyn FileIndexChecker>,
        stager: Box<dyn ChunkStager>,
        bloom_items: &[[u8; 32]],
        fastpath_min_size: u64,
        chunk_buffer_cap: usize,
    ) -> Self {
        let mut bloom = FileHashBloom::new(bloom_items.len().max(64));
        for hash in bloom_items {
            bloom.insert(hash);
        }
        let hydrate_filter = Self::compile_hydrate_filter(&ctx);
        Self {
            ctx,
            bloom,
            confirmed_hashes: HashMap::new(),
            file_index_checker: checker,
            chunk_stager: stager,
            chunk_buffer_cap,
            fastpath_min_size,
            hydrate_filter,
            lfs_fetch_filter: None,
            lfs_skip_download_errors: false,
            lfs_storage_dir: None,
            repo_root: None,
            lfs_patterns: Vec::new(),
            #[cfg(feature = "gix-pathmatch")]
            lfs_attrs: std::sync::OnceLock::new(),
            filter_attr_cache: None,
            shard_hints: ShardHintCache::new(),
            staging_unavailable: None,
        }
    }

    /// Mark the session as having no writable staging area because
    /// another process holds the exclusive lock. The crab-native
    /// clean path will refuse with
    /// [`CrabError::StagingLocked`] instead of emitting a pointer
    /// against `NoopChunkStager`, which would produce a valid-looking
    /// pointer backed by no chunks — irrecoverably broken on push.
    pub fn set_staging_locked(&mut self, holder_pid: Option<u32>) {
        self.staging_unavailable = Some(holder_pid);
    }

    /// Mark the session as having no staging area at all (directory
    /// missing). Same effect on the clean path as
    /// [`set_staging_locked`](Self::set_staging_locked): refuse to
    /// emit crab-native pointers. Unit tests that exercise clean
    /// without a real staging area should not call this.
    pub fn set_staging_unavailable(&mut self) {
        self.staging_unavailable = Some(None);
    }

    /// Swap in a writable chunk stager after the session was created
    /// without one. The filter session defers staging-area open until
    /// a `clean` command actually arrives, so `git status` — which
    /// only issues `smudge` commands through the filter — never
    /// acquires `LOCK_EX` on the staging root and doesn't contend
    /// with a concurrent `crab add`.
    ///
    /// Clears any prior "staging unavailable" flag set at session
    /// construction: successful lazy-open means the crab-native
    /// clean path can now emit backed pointers. Callers that still
    /// want the session to refuse writes must re-assert via
    /// [`set_staging_locked`](Self::set_staging_locked) or
    /// [`set_staging_unavailable`](Self::set_staging_unavailable)
    /// after this call.
    pub fn set_chunk_stager(&mut self, stager: Box<dyn ChunkStager>) {
        self.chunk_stager = stager;
        self.staging_unavailable = None;
    }

    /// Drop the stager and its hold on the staging area. The caller must set a
    /// new one before the next clean.
    #[cfg(unix)]
    pub(crate) fn release_chunk_stager(&mut self) {
        self.chunk_stager = Box::new(NoopChunkStager);
    }

    /// Install the remote file-index checker used by the clean fast path.
    pub fn set_file_index_checker(&mut self, checker: Box<dyn FileIndexChecker>) {
        self.file_index_checker = checker;
    }

    /// If the session knows staging isn't backing writes, return the
    /// appropriate `StagingLocked` error so callers can bail before
    /// running CDC. Returns `Ok(())` otherwise.
    fn check_staging_available(&self) -> Result<()> {
        match self.staging_unavailable {
            None => Ok(()),
            Some(holder_pid) => Err(CrabError::StagingLocked { holder_pid }),
        }
    }

    /// Seed the bloom filter with known file hashes from the local file-index.
    pub fn seed_bloom(&mut self, file_hashes: &[[u8; 32]]) {
        for hash in file_hashes {
            self.bloom.insert(hash);
        }
    }

    /// Load advisory bloom state through the private cache owner.
    pub fn load_bloom_from_cache(&mut self) {
        let cache = crate::cache::LocalCache::with_limits(
            crate::cache::default_cache_root(),
            self.ctx.config().cache.max_bytes,
            None,
        );
        match cache.read_clean_bloom() {
            Ok(Some(data)) => {
                if let Some(bloom) = FileHashBloom::decode(&data) {
                    self.bloom = bloom;
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::debug!(%error, "clean bloom unavailable; using session bloom");
            }
        }
    }

    /// Persist advisory bloom state within the configured private-cache budget.
    pub fn save_bloom_to_cache(&self) {
        let cache = crate::cache::LocalCache::with_limits(
            crate::cache::default_cache_root(),
            self.ctx.config().cache.max_bytes,
            None,
        );
        let data = self.bloom.encode();
        if let Err(error) = cache.put_clean_bloom(&data) {
            tracing::debug!(%error, "failed to persist bloom filter (non-fatal)");
        }
    }

    /// Load persisted hints for one resolved global-content storage scope.
    ///
    /// Any unavailable or corrupt index degrades to an empty cache. Emitted
    /// pointers then omit `shard-hint` and hydrate uses the file-index path.
    pub fn load_shard_hints_from_cache(
        &mut self,
        scope: &crate::cache::shard_hints::ShardHintScope,
    ) {
        let root = crate::cache::default_cache_root();
        let path = crate::cache::shard_hints::database_path(&root);
        match ShardHintCache::load_sync(&root, scope) {
            Ok(cache) => {
                tracing::debug!(
                    path = %path.display(),
                    entries = cache.len(),
                    "loaded shard-hints cache for clean session"
                );
                self.shard_hints = cache;
            }
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "failed to load shard-hints cache, proceeding without hints"
                );
            }
        }
    }

    /// Compile the persistent hydrate include/exclude patterns into a
    /// [`PatternFilter`] when `hydrate.auto` is enabled. Returns `None`
    /// when auto-hydrate is off or when pattern compilation fails (with a
    /// warning logged so the session can fall back gracefully).
    fn compile_hydrate_filter(ctx: &AppContext) -> Option<PatternFilter> {
        let hydrate = &ctx.config().hydrate;
        if !hydrate.auto {
            return None;
        }
        if hydrate.include.is_empty() {
            tracing::debug!("hydrate.auto enabled but no include patterns configured");
            return None;
        }
        match crate::core::pattern::build_filter(&hydrate.include, &hydrate.exclude) {
            Ok(filter) => {
                tracing::debug!(
                    include_count = hydrate.include.len(),
                    exclude_count = hydrate.exclude.len(),
                    "compiled auto-hydrate pattern filter"
                );
                Some(filter)
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "failed to compile auto-hydrate patterns, falling back to lazy for all files"
                );
                None
            }
        }
    }

    /// Check whether a file should be eagerly smudged despite lazy mode.
    ///
    /// Returns `true` when `hydrate.auto` is enabled and the file path
    /// matches the persistent include/exclude patterns.
    pub fn should_auto_hydrate(&self, pathname: &str) -> bool {
        match self.hydrate_filter {
            Some(ref filter) => filter.matches(pathname),
            None => false,
        }
    }

    /// Set the repository root directory for `.gitattributes` lookup.
    ///
    /// Walks the working tree **once** to collect both LFS patterns
    /// (legacy `is_lfs_tracked` fallback) and the
    /// [`FilterAttrCache`](crate::git::filter_attr_cache::FilterAttrCache)
    /// entries, avoiding the redundant second tree walk that the
    /// previous two-call approach incurred.
    pub fn set_repo_root(&mut self, root: PathBuf) {
        let (entries, root_mtime) = crate::git::filter_attr_cache::collect_all_entries(&root);
        let lfs_config = crate::lfs::config::LfsConfig::resolve(&root);
        self.lfs_skip_download_errors = lfs_config
            .as_ref()
            .is_ok_and(|config| config.skip_download_errors);
        self.lfs_storage_dir = crate::git::worktree::WorktreeContext::resolve_from_path(&root)
            .ok()
            .map(|worktree| match lfs_config.as_ref() {
                Ok(config) => config.storage_dir(&worktree.common_git_dir),
                Err(error) => {
                    tracing::debug!(
                        root = %root.display(),
                        error = %error,
                        "invalid LFS config; using the default local cache path"
                    );
                    crate::lfs::config::LfsConfig::default().storage_dir(&worktree.common_git_dir)
                }
            });
        self.lfs_fetch_filter = match lfs_config
            .and_then(|config| crate::lfs::fetch_filter::FetchPathFilter::from_config(&config))
        {
            Ok(filter) => filter,
            Err(e) => {
                tracing::warn!(
                    root = %root.display(),
                    error = %e,
                    "failed to compile LFS fetch filters; process smudge will not apply path filters"
                );
                None
            }
        };

        // Extract LFS-tracked patterns for the legacy `is_lfs_tracked`
        // fallback (used when `gix-pathmatch` is disabled or the
        // AttrsReader fails to open). Produces the same `Vec<String>`
        // that `parse_lfs_patterns` would have returned.
        self.lfs_patterns = entries
            .iter()
            .filter(|e| e.filter == Some(crate::git::filter_attr_cache::FilterKind::Lfs))
            .map(|e| e.pattern.clone())
            .collect();

        self.filter_attr_cache =
            Some(crate::git::filter_attr_cache::FilterAttrCache::from_entries(entries, root_mtime));

        // AttrsReader is lazily initialized by `is_lfs_tracked` on first
        // call — we don't pay the tree-walk + gix_attributes parse cost
        // unless the legacy LFS classifier path is actually exercised.
        // The filter-process dispatch uses `resolve_filter_for` →
        // `FilterAttrCache` instead, so the lazy init keeps `crab init`
        // fast on large working trees.

        self.repo_root = Some(root);
    }

    /// Return the repository root bound to this filter session, when known.
    #[must_use]
    pub fn repo_root(&self) -> Option<&Path> {
        self.repo_root.as_deref()
    }

    fn preserve_committed_recipe_before_publication(
        &self,
        pathname: &str,
        new_file_hash: &[u8; 32],
    ) -> Result<()> {
        let Some(root) = self.repo_root.as_ref() else {
            return Ok(());
        };
        let path = PathBuf::from(pathname);
        let candidates =
            crate::git::worktree::committed_pointers_for_paths(root, std::slice::from_ref(&path))?;
        let mut hashes = std::collections::HashSet::new();
        for candidate in candidates.get(&path).into_iter().flatten() {
            // Exact Git intent precedes payload dedup: two encodings may share a hash.
            if self.file_index_checker.is_literal_candidate(candidate)? {
                continue;
            }
            let pointer = &candidate.pointer;
            if pointer.file_hash != *new_file_hash && hashes.insert(pointer.file_hash) {
                self.chunk_stager.preserve_committed_recipe(pointer)?;
            }
        }
        Ok(())
    }

    /// Return the resolved local LFS storage directory for this session.
    #[must_use]
    pub fn lfs_storage_dir(&self) -> Option<&Path> {
        self.lfs_storage_dir.as_deref()
    }

    /// Check whether an LFS-tracked path should be smudged under LFS fetch filters.
    #[must_use]
    pub fn should_lfs_smudge(&self, pathname: &str) -> bool {
        self.lfs_fetch_filter
            .as_ref()
            .is_none_or(|filter| filter.allows(pathname))
    }

    /// Check whether an explicit Git LFS setting permits pointer fallback.
    #[must_use]
    pub fn should_skip_lfs_download_errors(&self) -> bool {
        self.lfs_skip_download_errors
    }

    /// Check whether a file is LFS-tracked via `filter=lfs` in `.gitattributes`.
    ///
    /// Resolution order (first match wins):
    /// 1. [`crate::core::attrs::AttrsReader`] (when `gix-pathmatch` is enabled)
    /// 2. [`FilterAttrCache`](crate::git::filter_attr_cache::FilterAttrCache)
    ///    (same entries, O(n) scan with "last match wins" semantics)
    /// 3. Legacy `lfs_patterns` slice (hand-rolled glob match)
    ///
    /// Returns `false` when the repo root is unknown or `.gitattributes` is
    /// missing/unreadable.
    #[allow(dead_code)]
    fn is_lfs_tracked(&self, pathname: &str) -> bool {
        #[cfg(feature = "gix-pathmatch")]
        {
            // Lazily build the AttrsReader on first call. The underlying
            // tree walk + gix_attributes parse is expensive and never
            // needed by the filter-process clean dispatch (which uses
            // FilterAttrCache instead). Deferring keeps `crab init` fast
            // on large working trees.
            let reader_opt = self.lfs_attrs.get_or_init(|| {
                let root = self.repo_root.as_ref()?;
                match crate::core::attrs::AttrsReader::open(root) {
                    Ok(r) => {
                        tracing::debug!(
                            root = %root.display(),
                            "lazily initialized AttrsReader for is_lfs_tracked"
                        );
                        Some(Arc::new(r))
                    }
                    Err(err) => {
                        tracing::warn!(
                            root = %root.display(),
                            error = %err,
                            "failed to lazily open consolidated attributes reader; using legacy LFS patterns"
                        );
                        None
                    }
                }
            });
            if let Some(reader) = reader_opt.as_ref() {
                return reader.has_filter(pathname, "lfs");
            }
        }
        // Prefer the FilterAttrCache — it uses the same entries as
        // resolve_filter_for and has proper "last match wins" semantics.
        if let Some(ref cache) = self.filter_attr_cache {
            return cache.resolve_filter(pathname)
                == Some(crate::git::filter_attr_cache::FilterKind::Lfs);
        }
        self.lfs_patterns
            .iter()
            .any(|pattern| glob_matches(pattern, pathname))
    }

    /// Resolve the filter handler for a file path using the
    /// [`FilterAttrCache`](crate::git::filter_attr_cache::FilterAttrCache).
    ///
    /// Returns the filter kind from the last matching `.gitattributes` line.
    /// Returns `None` when no filter attribute matches or the cache hasn't
    /// been initialized (missing repo root).
    pub fn resolve_filter_for(
        &self,
        pathname: &str,
    ) -> Option<crate::git::filter_attr_cache::FilterKind> {
        let cache = self.filter_attr_cache.as_ref()?;
        let resolved = cache.resolve_filter(pathname);
        match resolved {
            Some(filter) => {
                tracing::debug!(
                    path = %pathname,
                    filter = ?filter,
                    "resolved filter for path"
                );
            }
            None => {
                tracing::trace!(path = %pathname, "no filter attribute matches, falling back to blob classification");
            }
        }
        resolved
    }

    /// Reset transient state after a failed operation.
    ///
    /// Called by the session-isolation wrapper to ensure a
    /// panic or error in one clean doesn't leave stale buffered data that
    /// could affect the next operation.
    pub fn reset_transient_state(&mut self) {
        // The chunk buffer is per-operation and created fresh each time,
        // so there's nothing to reset there. The bloom filter and
        // confirmed_hashes are session-scoped and remain valid.
        // This method exists as the hook point for any future transient
        // state that needs clearing.
        tracing::debug!("transient session state reset after operation failure");
    }

    /// Clean a file: hash, chunk, stage, and return the pointer bytes.
    ///
    /// Dispatches to the LFS path (SHA-256 + LFS pointer) when the file
    /// has `filter=lfs` in `.gitattributes` and an LFS object store is
    /// configured. Otherwise uses the crab path (Blake3 + CDC).
    ///
    /// Cancel-safe: if this function is interrupted (e.g. the filter process
    /// is killed), no partial index.db rows are left behind because staging
    /// uses a transaction that only commits on success.
    ///
    /// This is a thin wrapper that re-frames `content` as pkt-line data
    /// packets and delegates to [`clean_stream`](Self::clean_stream) so
    /// the buffered and streaming entry points share a single pipeline
    /// implementation. Output pointer bytes are byte-identical to the
    /// pre-wrapper behavior because CDC boundaries and blake3 hashing
    /// are both independent of input-feed granularity.
    pub fn clean_file(&mut self, pathname: &str, content: Vec<u8>) -> Result<Vec<u8>> {
        let framed = frame_as_pktlines(&content);
        let mut reader = crate::git::filter_process::PktLineReader::from_slice(&framed);
        self.clean_stream(pathname, &mut reader)
    }

    /// LFS clean path for callers that already materialized the input.
    fn lfs_clean_path(&self, pathname: &str, content: Vec<u8>) -> Result<Vec<u8>> {
        let lfs_dir = self.lfs_dir()?;
        let mut writer = crab_lfs::local::ObjectWriter::new(&lfs_dir)?;
        std::io::Write::write_all(&mut writer, &content).map_err(CrabError::Io)?;
        let extensions = crate::lfs::extension::configured_extensions_sorted()?;
        let cleaned = crate::lfs::extension::clean_staged_with_extensions(
            writer.finish()?,
            &lfs_dir,
            pathname,
            &extensions,
        )?;
        self.finish_lfs_clean(pathname, cleaned.staged, cleaned.pointer_extensions)
    }

    fn finish_lfs_clean(
        &self,
        pathname: &str,
        staged: crab_lfs::local::StagedObject,
        extensions: Vec<crab_git::lfs_pointer::LfsExtension>,
    ) -> Result<Vec<u8>> {
        let oid = *staged.oid();
        let size = staged.size();
        let lfs_dir = self.lfs_dir()?;
        staged.install(&lfs_dir)?;
        let oid_hex = crab_git::lfs_pointer::hex_encode(&oid);
        tracing::debug!(
            oid = %oid_hex,
            path = %pathname,
            size,
            "lfs clean: object verified and installed locally"
        );

        Ok(LfsPointer {
            oid,
            size,
            extensions,
        }
        .serialize())
    }

    fn lfs_dir(&self) -> Result<PathBuf> {
        let root = self
            .repo_root
            .as_ref()
            .ok_or_else(|| CrabError::Configuration {
                key: "lfs cache".to_owned(),
                origin: "repository root is unavailable".to_owned(),
            })?;
        let ctx = crate::git::worktree::WorktreeContext::resolve_from_path(root)?;
        if let Some(path) = self.lfs_storage_dir() {
            return Ok(path.to_path_buf());
        }
        let config = crate::lfs::config::LfsConfig::resolve(&ctx.current_worktree_root)?;
        Ok(config.storage_dir(&ctx.common_git_dir))
    }

    /// Crab clean path: Blake3 hash + CDC chunk in a single pass, stage, return pointer.
    ///
    /// Uses [`BatchedChunkStager`] to preserve chunk order while keeping each
    /// staging transaction bounded.
    ///
    /// The file hash isn't known until all data is consumed (single-pass
    /// blake3+CDC), so chunks are buffered during the loop and staged
    /// in batches once `checkpoint()` is called with the hash.
    ///
    /// The staging-availability check runs *after* the fast-path lookup
    /// so a file already known to the file-index doesn't need a
    /// writable staging area. That lets `git status` / `git diff` on
    /// hydrated files succeed even while another crab process holds
    /// `.crab/staging`.
    fn crab_clean_path(&mut self, pathname: &str, content: Vec<u8>) -> Result<Vec<u8>> {
        if self.staging_unavailable.is_none()
            && let Some(stager) = self.chunk_stager.reader_stager().cloned()
        {
            return self.crab_clean_reader(pathname, &mut std::io::Cursor::new(content), &stager);
        }
        // Custom stagers remain a released v1.2.4 library contract. Their
        // byte-to-chunk adapter is retained until a breaking library release;
        // the production local backend delegates ingestion to crab-staging.
        use crab_xet::chunker::GearChunker;

        let file_size = content.len() as u64;

        // Single-pass: compute blake3 file hash and CDC chunk boundaries
        // simultaneously. This eliminates a separate full-file hash pass
        // (~300ms saved per GB on modern hardware).
        let mut file_hasher = blake3::Hasher::new();
        let mut chunker = GearChunker::new();
        let estimated_chunks = (file_size / 65536).max(1) as usize;

        let mut batch_stager = BatchedChunkStager::new(estimated_chunks);
        let mut recipe_recorder = RecipeRecorder::new(ChunkingPolicyId::XetGearV1_64KiB);

        // Hash in one adaptive pass (serial loop or rayon-parallel based
        // on size), then feed the CDC chunker block-by-block. The CDC
        // chunker is stateful and still needs incremental feeding; the
        // hasher doesn't.
        let use_rayon = file_size >= crate::engine::hashing::BLAKE3_RAYON_THRESHOLD;
        tracing::debug!(
            hash_rayon = use_rayon,
            file_size,
            reason = if use_rayon {
                "above_threshold"
            } else {
                "below_threshold"
            },
            "clean: blake3 hash path selected",
        );
        crate::engine::hashing::update_blake3_adaptive(&mut file_hasher, &content);

        for block in content.chunks(128 * 1024) {
            let new_chunks = chunker.feed(block);
            if !new_chunks.is_empty() {
                record_clean_chunks(&mut recipe_recorder, &new_chunks)?;
                batch_stager.add_chunks(new_chunks);
            }
        }
        if let Some(last) = chunker.finalize() {
            record_clean_chunks(&mut recipe_recorder, std::slice::from_ref(&last))?;
            batch_stager.add_chunks(vec![last]);
        }

        let file_hash: [u8; 32] = *file_hasher.finalize().as_bytes();
        let total_chunks = batch_stager.chunk_count();

        tracing::debug!(
            path = %pathname,
            size = file_size,
            file_hash = %hex_encode(&file_hash),
            chunks = total_chunks,
            "clean: hash + CDC complete (single pass)"
        );

        // Before the bloom/file-index fast path, consult the git
        // index directly. If the working-tree content hashes to the
        // same file_hash as a pointer blob already committed for this
        // path, the file is a hydrated copy — emit the committed
        // pointer verbatim, no staging needed. Works with zero
        // network traffic and regardless of bloom state.
        if let Some(pointer_bytes) = self.try_index_pointer_match(pathname, &file_hash)? {
            return Ok(pointer_bytes);
        }

        // Attempt fast path with the computed hash. A hit emits a
        // pointer whose chunks already exist remotely — no staging
        // needed, so this works even when `.crab/staging` is locked.
        if let Some(pointer_bytes) = self.try_fast_path(file_size, &file_hash)? {
            return Ok(pointer_bytes);
        }

        // Slow path: we're about to stage chunks. Refuse now if the
        // stager is a no-op — otherwise we'd emit a correct-looking
        // pointer into git's index and lose every chunk byte, which
        // surfaces as "shard not found" the first time any other
        // clone tries to hydrate.
        self.check_staging_available()?;

        let recipe = recipe_recorder.seal(MerkleHash::from(file_hash), file_size)?;
        if self.chunk_stager.has_recipe(&recipe)? {
            self.preserve_committed_recipe_before_publication(pathname, &file_hash)?;
            self.chunk_stager
                .publish_recipe(Path::new(pathname), &recipe)?;
            let pointer = self.build_pointer(file_hash, file_size, None);
            let pointer_bytes = pointer.serialize();
            return Ok(pointer_bytes);
        }
        let mut provisional = ProvisionalChunkStager::new(pathname);
        batch_stager.spill_into(&mut provisional, &mut self.chunk_stager)?;
        provisional.checkpoint(&mut self.chunk_stager, &file_hash, file_size)?;
        self.preserve_committed_recipe_before_publication(pathname, &file_hash)?;
        self.chunk_stager
            .publish_recipe(Path::new(pathname), &recipe)?;

        let pointer = self.build_pointer(file_hash, file_size, None);
        let pointer_bytes = pointer.serialize();
        Ok(pointer_bytes)
    }

    /// Streaming variant of [`clean_file`] that feeds a pkt-line reader
    /// directly into the hasher and CDC chunker.
    ///
    /// On the crab path, peak chunk-payload memory is bounded by the
    /// session's `chunk_buffer_cap`: small files keep staging deferred
    /// until EOF, while larger files spill into provisional staging and
    /// later adopt those rows under the finalized Blake3 hash. For any
    /// given input, the output pointer bytes are identical to
    /// [`clean_file`] on the same content.
    ///
    /// Pointer passthrough is decided from the complete input only while it
    /// remains below Git LFS's pointer-size cutoff. Unextended LFS content
    /// streams to a temporary cache file while hashing, so memory use is
    /// independent of object size.
    pub fn clean_stream<R: std::io::Read>(
        &mut self,
        pathname: &str,
        reader: &mut crate::git::filter_process::PktLineReader<R>,
    ) -> Result<Vec<u8>> {
        // Resolve the filter handler for this path from .gitattributes.
        // This runs BEFORE blob classification so explicit user rules
        // always take precedence over pointer format detection.
        let resolved_filter = self.resolve_filter_for(pathname);

        // Buffer only the bounded pointer probe. A pointer may span packets,
        // and a pointer-shaped first packet may be followed by real content;
        // classification before either condition is known can bypass cleaning
        // or grow an unbounded passthrough Vec.
        let Some(mut prefix) = reader.read_packet()?.map(<[u8]>::to_vec) else {
            // Empty stream: mirror `clean_file(vec![])`.
            match resolved_filter {
                Some(crate::git::filter_attr_cache::FilterKind::Lfs) => {
                    return self.lfs_clean_path(pathname, Vec::new());
                }
                _ => {
                    return self.crab_clean_path(pathname, Vec::new());
                }
            }
        };

        let mut reached_flush = false;
        while prefix.len() < MAX_LFS_POINTER_SIZE {
            let Some(packet) = reader.read_packet()? else {
                reached_flush = true;
                break;
            };
            prefix.extend_from_slice(packet);
        }

        // Pointer passthrough with filter-awareness: if the complete content
        // is a pointer and it matches the resolved filter, pass it through.
        // If the stream exceeded the pointer cutoff or the format disagrees
        // with the filter rule, re-process it with the selected pipeline.
        let ptr_kind = if reached_flush {
            classify(&prefix)
        } else {
            PointerKind::NotAPointer
        };
        if let Some(candidate) = PointerCandidate::from_bytes(PathBuf::from(pathname), &prefix)?
            && self.file_index_checker.is_literal_candidate(&candidate)?
        {
            return Ok(prefix);
        }
        let should_passthrough = match (resolved_filter, &ptr_kind) {
            (Some(crate::git::filter_attr_cache::FilterKind::Lfs), PointerKind::Lfs(_)) => {
                !lfs_extensions_configured_for_clean()
            }
            (Some(crate::git::filter_attr_cache::FilterKind::Crab), PointerKind::Crab(_))
            | (None, PointerKind::Lfs(_) | PointerKind::Crab(_)) => true,
            // Filter disagrees with pointer → warn and re-process
            (Some(filter), kind) => {
                tracing::warn!(
                    path = %pathname,
                    resolved = ?filter,
                    blob = ?kind,
                    "pointer format mismatch: .gitattributes filter disagrees with blob content; re-processing"
                );
                false
            }
            _ => false,
        };

        if should_passthrough {
            tracing::debug!(
                path = %pathname,
                size = prefix.len(),
                "clean_stream: content is already a matching pointer, passing through"
            );
            return Ok(prefix);
        }

        // Explicit attributes are the routing contract. Unmatched paths
        // remain on Crab/XET because the filter does not yet have complete
        // file size and version-history evidence for an automatic decision.
        match resolved_filter {
            Some(crate::git::filter_attr_cache::FilterKind::Lfs) => {
                let extensions = crate::lfs::extension::configured_extensions_sorted()?;
                let lfs_dir = self.lfs_dir()?;
                let mut writer = crab_lfs::local::ObjectWriter::new(&lfs_dir)?;
                std::io::Write::write_all(&mut writer, &prefix).map_err(CrabError::Io)?;
                if !reached_flush {
                    while let Some(pkt) = reader.read_packet()? {
                        std::io::Write::write_all(&mut writer, pkt).map_err(CrabError::Io)?;
                    }
                }
                let cleaned = crate::lfs::extension::clean_staged_with_extensions(
                    writer.finish()?,
                    &lfs_dir,
                    pathname,
                    &extensions,
                )?;
                self.finish_lfs_clean(pathname, cleaned.staged, cleaned.pointer_extensions)
            }
            _ => {
                // Crab/XET path: stream into the hasher and chunker.
                // This is the default when no filter matches (backward compat).
                self.crab_clean_stream(pathname, prefix, reader, reached_flush)
            }
        }
    }

    /// Crab streaming clean: drives [`GearChunker::feed`] off a
    /// pkt-line reader, buffers chunks up to `chunk_buffer_cap`, spills
    /// larger streams into provisional staging, runs [`try_fast_path`]
    /// at EOF, and adopts staged rows under the final file hash before
    /// emitting the pointer.
    ///
    /// `first` holds the bounded pointer probe that [`clean_stream`] already
    /// consumed. When that probe reached the flush packet, `reached_flush`
    /// prevents a second read past the command boundary.
    ///
    /// [`GearChunker::feed`]: crab_xet::chunker::GearChunker::feed
    /// [`try_fast_path`]: Self::try_fast_path
    fn crab_clean_stream<R: std::io::Read>(
        &mut self,
        pathname: &str,
        first: Vec<u8>,
        reader: &mut crate::git::filter_process::PktLineReader<R>,
        reached_flush: bool,
    ) -> Result<Vec<u8>> {
        use crab_xet::chunker::GearChunker;

        if let Some(recipe) = self
            .chunk_stager
            .unpublished_local_recipe_for_path(Path::new(pathname))?
        {
            return self.crab_clean_prepared_stream(pathname, first, reader, reached_flush, recipe);
        }

        if self.staging_unavailable.is_none()
            && let Some(stager) = self.chunk_stager.reader_stager().cloned()
        {
            let cancel = self.ctx.cancel_token();
            let mut stream = reader.byte_stream(first, reached_flush, &cancel);
            let result = self.crab_clean_reader(pathname, &mut stream, &stager);
            if result.is_err()
                && let Some(error) = stream.take_error()
            {
                return Err(error);
            }
            return result;
        }
        let staging_available = self.staging_unavailable.is_none();
        let mut file_hasher = blake3::Hasher::new();
        let mut chunker = staging_available.then(GearChunker::new);
        let mut buffered_stager = BatchedChunkStager::new(1);
        let mut provisional_stager: Option<ProvisionalChunkStager> = None;
        let mut recipe_recorder = RecipeRecorder::new(ChunkingPolicyId::XetGearV1_64KiB);
        let mut file_size: u64 = 0;

        let result = (|| -> Result<Vec<u8>> {
            // Feed the previously-peeked first packet.
            if !first.is_empty() {
                file_size += first.len() as u64;
                file_hasher.update(&first);
                if let Some(chunker) = chunker.as_mut() {
                    let new_chunks = chunker.feed(&first);
                    buffer_or_stage_clean_chunks(
                        new_chunks,
                        &mut buffered_stager,
                        &mut provisional_stager,
                        &mut self.chunk_stager,
                        &mut recipe_recorder,
                        pathname,
                        self.chunk_buffer_cap,
                    )?;
                }
            }

            // Drain the remaining packets.
            if !reached_flush {
                while let Some(pkt) = reader.read_packet()? {
                    file_size += pkt.len() as u64;
                    file_hasher.update(pkt);
                    if let Some(chunker) = chunker.as_mut() {
                        let new_chunks = chunker.feed(pkt);
                        buffer_or_stage_clean_chunks(
                            new_chunks,
                            &mut buffered_stager,
                            &mut provisional_stager,
                            &mut self.chunk_stager,
                            &mut recipe_recorder,
                            pathname,
                            self.chunk_buffer_cap,
                        )?;
                    }
                }
            }

            if let Some(chunker) = chunker.take()
                && let Some(last) = chunker.finalize()
            {
                buffer_or_stage_clean_chunks(
                    vec![last],
                    &mut buffered_stager,
                    &mut provisional_stager,
                    &mut self.chunk_stager,
                    &mut recipe_recorder,
                    pathname,
                    self.chunk_buffer_cap,
                )?;
            }

            let file_hash: [u8; 32] = *file_hasher.finalize().as_bytes();
            let total_chunks = match provisional_stager.as_ref() {
                Some(provisional) => provisional.chunk_count()?,
                None => buffered_stager.chunk_count(),
            };

            tracing::debug!(
                path = %pathname,
                size = file_size,
                file_hash = %hex_encode(&file_hash),
                chunks = total_chunks,
                "clean_stream: hash + CDC complete (streaming)"
            );

            // Before the bloom/file-index fast path, consult the git
            // index for a matching pointer. Hydrated files always
            // produce content whose blake3 hash equals the pointer's
            // file_hash in the index — emit the pointer verbatim with
            // zero network traffic and no staging lock needed.
            if let Some(pointer_bytes) = self.try_index_pointer_match(pathname, &file_hash)? {
                discard_provisional_stager(&mut provisional_stager, &mut self.chunk_stager)?;
                return Ok(pointer_bytes);
            }

            // Fast-path check using the computed hash. On hit, the chunks
            // accumulated in memory are dropped; provisional rows are
            // explicitly discarded. No final staging is needed, so this
            // succeeds even when `.crab/staging` is locked — the
            // hydrated-file workflow depends on this.
            if let Some(pointer_bytes) = self.try_fast_path(file_size, &file_hash)? {
                discard_provisional_stager(&mut provisional_stager, &mut self.chunk_stager)?;
                return Ok(pointer_bytes);
            }

            // Slow path: we're about to stage chunks. Refuse now if the
            // stager is a no-op. See the mirror check in
            // [`crab_clean_path`] for the failure mode this prevents
            // (pointer emitted without backing chunks).
            self.check_staging_available()?;

            let recipe = recipe_recorder.seal(MerkleHash::from(file_hash), file_size)?;
            if self.chunk_stager.has_recipe(&recipe)? {
                discard_provisional_stager(&mut provisional_stager, &mut self.chunk_stager)?;
                self.preserve_committed_recipe_before_publication(pathname, &file_hash)?;
                self.chunk_stager
                    .publish_recipe(Path::new(pathname), &recipe)?;
                let pointer = self.build_pointer(file_hash, file_size, None);
                let pointer_bytes = pointer.serialize();
                return Ok(pointer_bytes);
            }
            if provisional_stager.is_none() {
                let mut provisional = ProvisionalChunkStager::new(pathname);
                buffered_stager.spill_into(&mut provisional, &mut self.chunk_stager)?;
                provisional_stager = Some(provisional);
            }
            provisional_stager
                .as_mut()
                .ok_or_else(|| CrabError::Internal("missing clean staging attempt".to_owned()))?
                .checkpoint(&mut self.chunk_stager, &file_hash, file_size)?;
            self.preserve_committed_recipe_before_publication(pathname, &file_hash)?;
            self.chunk_stager
                .publish_recipe(Path::new(pathname), &recipe)?;

            let pointer = self.build_pointer(file_hash, file_size, None);
            let pointer_bytes = pointer.serialize();
            Ok(pointer_bytes)
        })();

        if result.is_err()
            && let Err(e) =
                discard_provisional_stager(&mut provisional_stager, &mut self.chunk_stager)
        {
            tracing::warn!(error = %e, "clean filter: failed to discard provisional staging after error");
        }

        result
    }

    fn crab_clean_reader<R: tokio::io::AsyncRead + Unpin>(
        &mut self,
        pathname: &str,
        reader: &mut R,
        stager: &StagingChunkStager,
    ) -> Result<Vec<u8>> {
        let staged = stager.stage_reader(reader, Path::new(pathname), &self.ctx)?;
        let publication = (|| -> Result<(Vec<u8>, bool)> {
            self.ctx.check_cancelled()?;
            if let Some(pointer) = self.try_index_pointer_match(pathname, &staged.file_hash)? {
                return Ok((pointer, false));
            }
            if let Some(pointer) = self.try_fast_path(staged.size, &staged.file_hash)? {
                return Ok((pointer, false));
            }
            self.preserve_committed_recipe_before_publication(pathname, &staged.file_hash)?;
            let pointer = self
                .build_pointer(staged.file_hash, staged.size, None)
                .serialize();
            Ok((pointer, true))
        })();
        match publication {
            Ok((pointer, false)) => {
                stager.staging.rollback_batch(&staged.batch_id)?;
                Ok(pointer)
            }
            Ok((pointer, true)) => {
                if let Err(error) = stager
                    .staging
                    .delegate_publication(&[(&staged.batch_id, Path::new(pathname))])
                {
                    let _ = stager.staging.rollback_batch(&staged.batch_id);
                    return Err(error.into());
                }
                Ok(pointer)
            }
            Err(error) => {
                if let Err(cleanup) = stager.staging.rollback_batch(&staged.batch_id) {
                    tracing::warn!(error = %cleanup, path = %pathname, "clean reader rollback failed");
                }
                Err(error)
            }
        }
    }

    fn crab_clean_prepared_reader<R: std::io::Read>(
        &mut self,
        pathname: &str,
        first: Vec<u8>,
        reader: &mut crate::git::filter_process::PktLineReader<R>,
        reached_flush: bool,
        prepared: FileRecipe,
        stager: &StagingChunkStager,
    ) -> Result<Vec<u8>> {
        use tokio::io::AsyncReadExt;

        // Retain the source recipe before verification/replay. Original native
        // rollback cannot invalidate a prefix the filter already accepted.
        let batch = stager.staging.create_batch()?;
        if let Err(error) =
            stager
                .staging
                .record_verified_recipe_lease(&batch, Path::new(pathname), &prepared)
        {
            let _ = stager.staging.rollback_batch(&batch);
            return Err(error.into());
        }
        let mut delegated = false;
        let result = (|| {
            let mut verifier = PreparedRecipeVerifier::new(prepared.clone());
            let mut hasher = blake3::Hasher::new();
            let mut size = 0u64;
            let mut bytes = Bytes::from(first);
            let mut at_flush = reached_flush;
            let (occurrences, changed) = loop {
                self.ctx.check_cancelled()?;
                hasher.update(&bytes);
                size = size.checked_add(bytes.len() as u64).ok_or_else(|| {
                    CrabError::StagingCorrupt("prepared verification size overflow".to_owned())
                })?;
                match verifier.feed(&bytes, stager)? {
                    PreparedVerification::Changed {
                        verified_occurrences,
                        bytes,
                    } => break (verified_occurrences, bytes),
                    PreparedVerification::Matching => {}
                    PreparedVerification::Exact => {
                        return Err(CrabError::Internal(
                            "prepared verifier ended before EOF".to_owned(),
                        ));
                    }
                }
                if !at_flush {
                    if let Some(packet) = reader.read_packet()? {
                        bytes = Bytes::copy_from_slice(packet);
                        continue;
                    }
                    at_flush = true;
                }
                match verifier.finish(stager)? {
                    PreparedVerification::Changed {
                        verified_occurrences,
                        bytes,
                    } => break (verified_occurrences, bytes),
                    PreparedVerification::Exact => {
                        let hash = *hasher.finalize().as_bytes();
                        if prepared.file_hash() != MerkleHash::from(hash)
                            || prepared.file_size() != size
                        {
                            return Err(CrabError::StagingCorrupt(
                                "prepared chunks matched but file identity differed".to_owned(),
                            ));
                        }
                        self.preserve_committed_recipe_before_publication(pathname, &hash)?;
                        stager
                            .staging
                            .delegate_publication(&[(&batch, Path::new(pathname))])?;
                        delegated = true;
                        return Ok(self.build_pointer(hash, size, None).serialize());
                    }
                    PreparedVerification::Matching => {
                        return Err(CrabError::Internal(
                            "prepared verifier incomplete at EOF".to_owned(),
                        ));
                    }
                }
            };
            let original = std::rc::Rc::new(std::cell::RefCell::new(None));
            let prefix = prepared_prefix_reader(
                stager.clone(),
                prepared.clone(),
                occurrences,
                original.clone(),
            );
            let cancel = self.ctx.cancel_token();
            let tail = reader.byte_stream(changed.to_vec(), at_flush, &cancel);
            let mut source = prefix.chain(tail);
            let result = self.crab_clean_reader(pathname, &mut source, stager);
            if result.is_err() {
                if let Some(error) = original.borrow_mut().take() {
                    return Err(error);
                }
                if let Some(error) = source.get_mut().1.take_error() {
                    return Err(error);
                }
            }
            result
        })();
        if !delegated && let Err(error) = stager.staging.rollback_batch(&batch) {
            tracing::warn!(error = %error, path = %pathname, "prepared verification lease cleanup failed");
        }
        result
    }

    /// Verify a deferred recipe against its ordered local chunks and promote
    /// it without CDC, staging writes, or a full-file spool. A changed stream
    /// reconstructs only its verified prefix before continuing through the
    /// canonical clean path.
    fn crab_clean_prepared_stream<R: std::io::Read>(
        &mut self,
        pathname: &str,
        first: Vec<u8>,
        reader: &mut crate::git::filter_process::PktLineReader<R>,
        reached_flush: bool,
        prepared: FileRecipe,
    ) -> Result<Vec<u8>> {
        if self.staging_unavailable.is_none()
            && let Some(stager) = self.chunk_stager.reader_stager().cloned()
        {
            return self.crab_clean_prepared_reader(
                pathname,
                first,
                reader,
                reached_flush,
                prepared,
                &stager,
            );
        }
        let verify_start = std::time::Instant::now();
        let mut hasher = blake3::Hasher::new();
        let mut file_size = 0u64;
        let mut verifier = Some(PreparedRecipeVerifier::new(prepared.clone()));
        let mut replay: Option<PreparedChangedReplay> = None;
        let result = (|| -> Result<Vec<u8>> {
            self.check_staging_available()?;
            {
                let mut append = |bytes: &[u8]| -> Result<()> {
                    hasher.update(bytes);
                    file_size = file_size.checked_add(bytes.len() as u64).ok_or_else(|| {
                        CrabError::StagingCorrupt("clean promotion byte count overflow".to_owned())
                    })?;
                    feed_prepared_clean_bytes(
                        bytes,
                        &prepared,
                        &mut verifier,
                        &mut replay,
                        &mut self.chunk_stager,
                        pathname,
                        self.chunk_buffer_cap,
                    )
                };
                append(&first)?;
                if !reached_flush {
                    while let Some(packet) = reader.read_packet()? {
                        append(packet)?;
                    }
                }
            }

            if replay.is_none() {
                let outcome = verifier
                    .as_mut()
                    .ok_or_else(|| CrabError::Internal("prepared verifier disappeared".to_owned()))?
                    .finish(self.chunk_stager.as_ref())?;
                match outcome {
                    PreparedVerification::Exact => {}
                    PreparedVerification::Changed {
                        verified_occurrences,
                        bytes,
                    } => {
                        replay = Some(PreparedChangedReplay::new());
                        verifier = None;
                        let changed = replay.as_mut().ok_or_else(|| {
                            CrabError::Internal(
                                "prepared changed-content replay disappeared".to_owned(),
                            )
                        })?;
                        changed.replay_prefix(
                            &prepared,
                            verified_occurrences,
                            &mut self.chunk_stager,
                            pathname,
                            self.chunk_buffer_cap,
                        )?;
                        changed.feed(
                            &bytes,
                            &mut self.chunk_stager,
                            pathname,
                            self.chunk_buffer_cap,
                        )?;
                    }
                    PreparedVerification::Matching => {
                        return Err(CrabError::Internal(
                            "prepared verifier remained incomplete at EOF".to_owned(),
                        ));
                    }
                }
            }

            let file_hash = *hasher.finalize().as_bytes();
            if replay.is_none() {
                if prepared.file_hash() != MerkleHash::from(file_hash)
                    || prepared.file_size() != file_size
                {
                    return Err(CrabError::StagingCorrupt(
                        "prepared recipe chunks matched but its file identity did not".to_owned(),
                    ));
                }
                self.preserve_committed_recipe_before_publication(pathname, &file_hash)?;
                self.chunk_stager
                    .publish_recipe(Path::new(pathname), &prepared)?;
                let pointer_bytes = self.build_pointer(file_hash, file_size, None).serialize();
                tracing::info!(
                    path = %pathname,
                    size = file_size,
                    verification_duration_ms = verify_start.elapsed().as_millis() as u64,
                    "clean filter: promoted verified prepared recipe without CDC or spool"
                );
                return Ok(pointer_bytes);
            }

            let changed = replay.as_mut().ok_or_else(|| {
                CrabError::Internal("prepared changed-content replay disappeared".to_owned())
            })?;
            changed.finish(&mut self.chunk_stager, pathname, self.chunk_buffer_cap)?;

            if let Some(pointer_bytes) = self.try_index_pointer_match(pathname, &file_hash)? {
                discard_provisional_stager(&mut changed.provisional, &mut self.chunk_stager)?;
                return Ok(pointer_bytes);
            }
            if let Some(pointer_bytes) = self.try_fast_path(file_size, &file_hash)? {
                discard_provisional_stager(&mut changed.provisional, &mut self.chunk_stager)?;
                return Ok(pointer_bytes);
            }

            let recipe_recorder = std::mem::replace(
                &mut changed.recipe_recorder,
                RecipeRecorder::new(ChunkingPolicyId::XetGearV1_64KiB),
            );
            let recipe = recipe_recorder.seal(MerkleHash::from(file_hash), file_size)?;
            if self.chunk_stager.has_recipe(&recipe)? {
                discard_provisional_stager(&mut changed.provisional, &mut self.chunk_stager)?;
            } else {
                if changed.provisional.is_none() {
                    let mut provisional = ProvisionalChunkStager::new(pathname);
                    changed
                        .buffered
                        .spill_into(&mut provisional, &mut self.chunk_stager)?;
                    changed.provisional = Some(provisional);
                }
                changed
                    .provisional
                    .as_mut()
                    .ok_or_else(|| CrabError::Internal("missing clean staging attempt".to_owned()))?
                    .checkpoint(&mut self.chunk_stager, &file_hash, file_size)?;
            }
            self.preserve_committed_recipe_before_publication(pathname, &file_hash)?;
            self.chunk_stager
                .publish_recipe(Path::new(pathname), &recipe)?;
            let pointer_bytes = self.build_pointer(file_hash, file_size, None).serialize();
            tracing::info!(
                path = %pathname,
                size = file_size,
                verification_duration_ms = verify_start.elapsed().as_millis() as u64,
                "clean filter: prepared recipe changed; reconstructed verified prefix and replayed through CDC"
            );
            Ok(pointer_bytes)
        })();
        if result.is_err()
            && let Some(changed) = replay.as_mut()
            && let Err(error) =
                discard_provisional_stager(&mut changed.provisional, &mut self.chunk_stager)
        {
            tracing::warn!(
                path = %pathname,
                error = %error,
                "clean filter: failed to discard prepared-replay staging after error"
            );
        }
        result
    }

    /// Construct a [`Pointer`], attaching a `shard-hint` when one is
    /// available. An explicit `shard_hint` (e.g. from a file-index HEAD
    /// response on the fast path) takes precedence; otherwise the local
    /// shard-hints cache is consulted. Missing entries are the common
    /// case on first push and simply produce a hint-less pointer.
    fn build_pointer(
        &self,
        file_hash: [u8; 32],
        file_size: u64,
        shard_hint: Option<[u8; 32]>,
    ) -> Pointer {
        let pointer = self.shard_hints.pointer_for(file_hash, file_size);
        match shard_hint {
            Some(hint) => pointer.with_shard_hint(hint),
            None => pointer,
        }
    }

    /// Reuse exact managed index bytes after content and captured intent match.
    fn try_index_pointer_match(
        &self,
        pathname: &str,
        computed_hash: &[u8; 32],
    ) -> Result<Option<Vec<u8>>> {
        let Some((candidate, bytes)) = self.index_pointer_candidate(pathname)? else {
            return Ok(None);
        };
        if self.file_index_checker.is_literal_candidate(&candidate)?
            || &candidate.pointer.file_hash != computed_hash
        {
            return Ok(None);
        }
        Ok(Some(bytes))
    }

    fn index_pointer_candidate(
        &self,
        pathname: &str,
    ) -> Result<Option<(PointerCandidate, Vec<u8>)>> {
        let Some(root) = self.repo_root.as_ref() else {
            return Ok(None);
        };
        let read = || -> Option<Vec<u8>> {
            let ctx = crate::git::worktree::WorktreeContext::resolve_from_path(root).ok()?;
            let index = gix_index::File::at(
                ctx.index_path(),
                gix_hash::Kind::Sha1,
                true,
                gix_index::decode::Options::default(),
            )
            .ok()?;
            let entry = index
                .entries()
                .iter()
                .find(|e| e.path(&index) == pathname.as_bytes())?;
            let odb = gix_odb::at(ctx.objects_dir()).ok()?;
            let mut buf = Vec::new();
            let data = odb.try_find(&entry.id, &mut buf).ok()??;
            (data.kind == gix_object::Kind::Blob).then(|| data.data.to_vec())
        };
        let Some(bytes) = read() else {
            return Ok(None);
        };
        Ok(
            PointerCandidate::from_bytes(PathBuf::from(pathname), &bytes)?
                .map(|candidate| (candidate, bytes)),
        )
    }

    fn try_fast_path(&mut self, file_size: u64, file_hash: &[u8; 32]) -> Result<Option<Vec<u8>>> {
        // When staging is unavailable, the normal gates (size
        // threshold + bloom filter) are too strict: the bloom never
        // got seeded on fresh clones (it's populated by pushes), so
        // any hydrated file would fall through to the slow path and
        // fail with `StagingLocked`. In that state, issue an
        // unconditional HEAD against the file-index — paying one
        // extra HEAP per clean is cheap compared to failing the
        // user's `git status` / `git diff`.
        let staging_is_unavailable = self.staging_unavailable.is_some();

        // Gate: file must be large enough, unless we have to take
        // the fast path anyway.
        if !staging_is_unavailable && file_size < self.fastpath_min_size {
            return Ok(None);
        }

        // Gate: bloom filter must report a possible hit, unless we
        // have to take the fast path anyway.
        if !staging_is_unavailable && !self.bloom.maybe_contains(file_hash) {
            return Ok(None);
        }

        // Already confirmed in this session? Skip the HEAD.
        if let Some(shard_hint) = self.confirmed_hashes.get(file_hash).copied() {
            self.ctx.metrics().inc_clean_fastpath_taken();
            let pointer = self.build_pointer(*file_hash, file_size, shard_hint);
            return Ok(Some(pointer.serialize()));
        }

        // HEAD the file-index.
        let head_result = self.file_index_checker.head_file_index(file_hash)?;

        if head_result.exists {
            self.confirmed_hashes
                .insert(*file_hash, head_result.shard_hint);
            self.ctx.metrics().inc_clean_fastpath_taken();

            // Remember this hash so subsequent clean sessions also
            // fast-path it (seeds the persisted bloom filter).
            self.bloom.insert(file_hash);

            let pointer = self.build_pointer(*file_hash, file_size, head_result.shard_hint);

            tracing::debug!(
                file_hash = %hex_encode(file_hash),
                shard_hint = ?pointer.shard_hint.map(|h| hex_encode(&h)),
                staging_unavailable = staging_is_unavailable,
                "clean fast path: file already known"
            );

            return Ok(Some(pointer.serialize()));
        }

        // Bloom false positive: file not actually in the index.
        self.ctx.metrics().inc_clean_fastpath_false_positives();
        tracing::debug!(
            file_hash = %hex_encode(file_hash),
            "clean fast path: bloom false positive"
        );

        Ok(None)
    }
}

fn lfs_extensions_configured_for_clean() -> bool {
    crate::lfs::extension::configured_extensions()
        .map(|extensions| !extensions.is_empty())
        .unwrap_or(false)
}

/// Check whether a pathname matches an LFS track pattern in `.gitattributes`.
///
/// Reads `.gitattributes` from `root` and checks if any line with
/// `filter=lfs` has a glob pattern matching `pathname`. Returns `false`
/// when `.gitattributes` is missing or unreadable.
#[cfg(test)]
fn is_lfs_tracked_in(root: &std::path::Path, pathname: &str) -> bool {
    let ga_path = root.join(".gitattributes");
    let content = match std::fs::read_to_string(&ga_path) {
        Ok(s) => s,
        Err(_) => return false,
    };

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !trimmed.contains("filter=lfs") {
            continue;
        }
        // Extract the glob pattern (first whitespace-delimited token).
        if let Some(pattern) = trimmed.split_whitespace().next() {
            if glob_matches(pattern, pathname) {
                return true;
            }
        }
    }

    false
}

/// Simple glob matching for `.gitattributes` patterns.
///
/// Supports `*` (matches any sequence except `/`), `**` (matches any
/// sequence including `/`), and `?` (matches any single character except `/`).
/// Literal characters are compared case-sensitively.
#[allow(dead_code)]
fn glob_matches(pattern: &str, path: &str) -> bool {
    // Use the `glob` crate's pattern matching if available, otherwise
    // fall back to a simple implementation that handles the common cases.
    glob_match_impl(pattern.as_bytes(), path.as_bytes())
}

/// Recursive glob matcher operating on byte slices.
#[allow(dead_code)]
fn glob_match_impl(pattern: &[u8], text: &[u8]) -> bool {
    let mut pi = 0;
    let mut ti = 0;
    let mut star_pi = usize::MAX;
    let mut star_ti = 0;

    while ti < text.len() {
        if pi < pattern.len() && pattern[pi] == b'*' {
            // Check for `**` (matches path separators too).
            if pi + 1 < pattern.len() && pattern[pi + 1] == b'*' {
                // `**` — try matching the rest of the pattern at every
                // position in the remaining text.
                let rest = &pattern[pi + 2..];
                // Skip optional `/` after `**`.
                let rest = if rest.first() == Some(&b'/') {
                    &rest[1..]
                } else {
                    rest
                };
                // Try matching from every position.
                for i in ti..=text.len() {
                    if glob_match_impl(rest, &text[i..]) {
                        return true;
                    }
                }
                return false;
            }
            // Single `*` — matches anything except `/`.
            star_pi = pi;
            star_ti = ti;
            pi += 1;
        } else if pi < pattern.len()
            && (pattern[pi] == b'?' && text[ti] != b'/' || pattern[pi] == text[ti])
        {
            pi += 1;
            ti += 1;
        } else if star_pi != usize::MAX {
            // Backtrack to the last `*`.
            pi = star_pi + 1;
            star_ti += 1;
            // `*` must not match `/`.
            if text[star_ti - 1] == b'/' {
                return false;
            }
            ti = star_ti;
        } else {
            return false;
        }
    }

    // Consume trailing `*` patterns.
    while pi < pattern.len() && pattern[pi] == b'*' {
        pi += 1;
    }

    pi == pattern.len()
}

/// Encode a 32-byte hash as lowercase hex.
fn hex_encode(bytes: &[u8; 32]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Wrap a raw byte slice as one or more pkt-line data packets followed by
/// a flush packet, suitable for feeding into
/// [`PktLineReader::from_slice`](crate::git::filter_process::PktLineReader::from_slice).
///
/// Chunks larger than the pkt-line body cap (65 516 B, per the git
/// protocol) are split across multiple packets. An empty input produces
/// just a flush packet, mirroring what git itself sends for empty files.
fn frame_as_pktlines(content: &[u8]) -> Vec<u8> {
    // The git protocol caps a pkt-line at 65 520 bytes total including the
    // 4-byte length header, so the body fits in 65 516 bytes.
    const PKT_LINE_MAX_BODY: usize = 65516;

    // Pre-size: 4-byte header per packet + 4-byte trailing flush.
    let header_overhead = content.len().div_ceil(PKT_LINE_MAX_BODY.max(1)) * 4 + 4;
    let mut out = Vec::with_capacity(content.len() + header_overhead);

    for chunk in content.chunks(PKT_LINE_MAX_BODY) {
        let len = chunk.len() + 4;
        // `len` <= 65 520, which fits in four hex digits.
        out.extend_from_slice(format!("{len:04x}").as_bytes());
        out.extend_from_slice(chunk);
    }
    out.extend_from_slice(b"0000");
    out
}

#[cfg(test)]
#[path = "clean_tests.rs"]
mod tests;
