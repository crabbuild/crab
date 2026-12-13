//! Run-continuity xorb builder.
//!
//! [`XorbBuilder`] accumulates chunks into xorbs while keeping chunks from
//! the same source file (identified by [`RunId`]) together. A xorb is
//! finalized when it reaches [`TARGET_XORB_SIZE`] bytes of compressed data.
//!
//! Per-chunk compression is selected by a [`CompressionPolicy`]. The default
//! policy uses LZ4 for all chunks. The xorb content hash is the
//! [`MerkleHash`] over the ordered chunk-hash/chunk-size sequence,
//! computed via [`xorb_hash`].

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use xet_core_structures::merklehash::{MerkleHash, xorb_hash};
use xet_core_structures::xorb_object::Chunk;
use xet_core_structures::xorb_object::byte_grouping::BG4Predictor;
use xet_core_structures::xorb_object::constants::MAX_XORB_CHUNKS;

use bytes::Bytes;

use crate::defrag::DefragPrevention;
use crate::entropy::entropy_ratio;
use crate::error::{Result, XetError};
use crate::xorb::format::{ChunkMeta, ChunkPlacement, CompressionScheme, seal};

pub use crate::xorb::format::{
    CHUNK_META_ENTRY_SIZE, FOOTER_SIZE, MAX_XORB_SIZE, MIN_XORB_SIZE, TARGET_XORB_SIZE, XORB_MAGIC,
};

/// Minimum accumulated run size before a run break is allowed (1 MiB).
pub const MIN_RUN_SIZE: usize = 1024 * 1024;

/// Dedup threshold ratio — a chunk is deduped only when savings exceed this.
pub const DEDUP_THRESHOLD_RATIO: f64 = 0.25;

fn xorb_layout_overflow(field: &str, value: impl std::fmt::Display) -> XetError {
    XetError::Layout {
        field: field.to_string(),
        value: value.to_string(),
    }
}

/// Identifies a run of chunks from the same source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RunId(pub u64);

/// Outcome of pushing a chunk into the builder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackOutcome {
    /// Chunk was packed into the current xorb.
    Packed,
    /// Current xorb was full; chunk starts a new xorb.
    RolledOver,
    /// Chunk was already known (deduped); not packed.
    Deduped,
}

/// Per-chunk compression scheme selection policy.
///
/// Implementations inspect chunk data and return the compression scheme
/// to use. The builder calls [`CompressionPolicy::select`] before
/// compressing each chunk.
pub trait CompressionPolicy: Send + Sync {
    /// Choose a compression scheme for the given chunk data.
    fn select(&self, chunk_data: &[u8]) -> CompressionScheme;
}

/// Receives compression outcome counters from xorb packing.
pub trait CompressionMetrics: Send + Sync {
    /// Records chunks compressed with plain LZ4.
    fn add_chunks_compressed(&self, n: u64);

    /// Records chunks transformed with byte-grouping before LZ4.
    fn add_chunks_bg4_transformed(&self, n: u64);

    /// Records chunks stored without compression.
    fn add_chunks_stored_raw(&self, n: u64);

    /// Records bytes saved by compression.
    fn add_compression_bytes_saved(&self, n: u64);
}

/// A compression policy that always returns the same scheme.
///
/// This is the default policy, preserving the current fixed-compression
/// behavior. The scheme defaults to [`CompressionScheme::LZ4`].
pub struct FixedCompression {
    scheme: CompressionScheme,
}

impl FixedCompression {
    /// Creates a policy that always returns the given scheme.
    #[must_use]
    pub fn new(scheme: CompressionScheme) -> Self {
        Self { scheme }
    }
}

impl Default for FixedCompression {
    fn default() -> Self {
        Self {
            scheme: CompressionScheme::LZ4,
        }
    }
}

impl CompressionPolicy for FixedCompression {
    fn select(&self, _chunk_data: &[u8]) -> CompressionScheme {
        self.scheme
    }
}

/// Adaptive compression policy using xet-core's BG4 byte-grouping predictor.
///
/// Three-tier decision per chunk:
/// 1. If `BG4Predictor` recommends byte grouping → `ByteGrouping4LZ4`
/// 2. If Shannon entropy ratio < threshold → `LZ4`
/// 3. Otherwise → `None` (store raw)
///
/// BG4 is particularly effective for structured binary data like ML model
/// weights (float32 arrays), where byte-grouping exposes redundancy that
/// plain LZ4 misses.
pub struct AdaptiveCompression {
    entropy_threshold: f32,
}

impl AdaptiveCompression {
    /// Creates an adaptive policy with the given entropy threshold.
    ///
    /// Chunks with entropy ratio above the threshold are stored raw.
    /// A typical value is 0.95 (less than 5% expected savings from LZ4).
    #[must_use]
    pub fn new(entropy_threshold: f32) -> Self {
        Self { entropy_threshold }
    }
}

impl Default for AdaptiveCompression {
    fn default() -> Self {
        Self {
            entropy_threshold: 0.95,
        }
    }
}

impl CompressionPolicy for AdaptiveCompression {
    fn select(&self, chunk_data: &[u8]) -> CompressionScheme {
        if chunk_data.is_empty() {
            return CompressionScheme::None;
        }

        // Sample the first 4 KiB for both BG4 prediction and entropy estimation.
        let sample = &chunk_data[..chunk_data.len().min(4096)];

        // Tier 1: BG4 predictor — fast KL-divergence heuristic on popcount
        // histograms. Effective for structured binary (ML weights, float arrays).
        let mut predictor = BG4Predictor::default();
        predictor.add_data(0, sample);
        if predictor.bg4_recommended() {
            return CompressionScheme::ByteGrouping4LZ4;
        }

        // Tier 2: Shannon entropy check — if data is compressible, use plain LZ4.
        if entropy_ratio(sample) < self.entropy_threshold {
            return CompressionScheme::LZ4;
        }

        // Tier 3: incompressible data — store raw.
        CompressionScheme::None
    }
}

/// Compresses chunk data according to the given scheme.
///
/// - `None`: returns raw bytes (no compression).
/// - `LZ4`: LZ4 frame compression via xet-core.
/// - `ByteGrouping4LZ4`: BG4 byte-grouping pre-transform then LZ4.
/// - `Auto`: resolves to a concrete scheme via `CompressionScheme::resolve_for_data`.
///
/// `Auto` is resolved before compression so serialized xorbs always carry a
/// concrete scheme.
pub fn compress_chunk(data: &[u8], scheme: CompressionScheme) -> Result<Vec<u8>> {
    match scheme {
        CompressionScheme::None => Ok(data.to_vec()),
        CompressionScheme::LZ4 | CompressionScheme::ByteGrouping4LZ4 => {
            let compressed =
                scheme
                    .compress_from_slice(data)
                    .map_err(|source| XetError::Compress {
                        scheme: scheme.into(),
                        source,
                    })?;
            Ok(compressed.into_owned())
        }
        CompressionScheme::Auto => {
            let resolved = scheme.resolve_for_data(data);
            compress_chunk(data, resolved)
        }
    }
}

/// Result of finalizing an xorb, containing both the serialized bytes
/// and the placement information for each chunk.
pub struct XorbResult {
    /// Serialized xorb bytes ready for upload.
    pub bytes: Bytes,
    /// Content hash of the xorb.
    pub hash: MerkleHash,
    /// BLAKE3 of the exact serialized compressed-payload region.
    pub payload_digest: [u8; 32],
    /// Placement info for each chunk, in xorb order.
    pub placements: Vec<ChunkPlacement>,
}

impl XorbResult {
    /// Number of chunks in this xorb.
    #[must_use]
    pub fn num_chunks(&self) -> u32 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "placement count bounded by xorb chunk count, well under u32::MAX"
        )]
        let n = self.placements.len() as u32;
        n
    }
}

impl std::fmt::Debug for XorbResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("XorbResult")
            .field("hash", &self.hash)
            .field("num_chunks", &self.placements.len())
            .field("bytes_len", &self.bytes.len())
            .finish()
    }
}

/// Bounded pool of serialized xorb allocations shared by cooperating builders.
#[derive(Clone)]
pub struct SerializedPayloadPool {
    buffers: Arc<Mutex<Vec<Vec<u8>>>>,
    max_buffers: usize,
}

impl SerializedPayloadPool {
    /// Creates a pool retaining at most `max_buffers` allocations.
    #[must_use]
    pub fn new(max_buffers: usize) -> Self {
        Self {
            buffers: Arc::new(Mutex::new(Vec::with_capacity(max_buffers.max(1)))),
            max_buffers: max_buffers.max(1),
        }
    }

    fn lock_buffers(&self) -> std::sync::MutexGuard<'_, Vec<Vec<u8>>> {
        match self.buffers.lock() {
            Ok(buffers) => buffers,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn take(&self) -> Option<Vec<u8>> {
        self.lock_buffers().pop()
    }

    fn recycle_vec(&self, mut payload: Vec<u8>) {
        payload.clear();
        let mut buffers = self.lock_buffers();
        if buffers.len() < self.max_buffers {
            buffers.push(payload);
        }
    }

    /// Returns uniquely owned serialized bytes to the pool without copying.
    pub fn recycle_serialized_bytes(&self, bytes: Bytes) -> bool {
        let Ok(bytes) = bytes.try_into_mut() else {
            return false;
        };
        self.recycle_vec(Vec::from(bytes));
        true
    }
}

/// Internal record for a chunk that has been compressed and staged.
struct StagedChunk {
    hash: MerkleHash,
    uncompressed_len: u64,
    compressed_len: usize,
    scheme: CompressionScheme,
}

type CompressedBatchChunk = (usize, CompressionScheme, Option<Vec<u8>>);

/// Builds xorbs from a stream of chunks, maintaining run-continuity.
///
/// Chunks from the same [`RunId`] are kept together unless the current
/// run has accumulated at least [`MIN_RUN_SIZE`] bytes. When the xorb
/// reaches [`TARGET_XORB_SIZE`] compressed bytes, it is finalized and
/// a new one begins.
pub struct XorbBuilder {
    /// Compressed chunks in the current xorb.
    staged: Vec<StagedChunk>,
    /// Contiguous compressed payload for the current xorb.
    payload: Vec<u8>,
    /// Allocation owner shared across related builders.
    serialized_payload_pool: SerializedPayloadPool,
    /// Total compressed bytes in the current xorb.
    current_size: usize,
    /// Total original bytes in the current xorb.
    current_uncompressed_size: u64,
    /// Run id of the most recently pushed chunk.
    current_run: Option<RunId>,
    /// Compressed bytes accumulated for the current run.
    current_run_size: usize,
    /// Number of chunks in the current run (for fragmentation estimation).
    current_run_chunks: usize,
    /// Hashes of all chunks seen so far (for dedup).
    seen: HashSet<MerkleHash>,
    /// Completed xorbs with placement info.
    completed: Vec<XorbResult>,
    /// Whether this builder has sealed its initial xorb.
    /// The first payload reserves once; successors wait for pooled allocation.
    has_finalized_xorb: bool,
    /// Placement records for chunks in the current xorb, filled with a
    /// placeholder xorb_hash until `finalize_current()` computes the real one.
    pending_placements: Vec<ChunkPlacement>,
    /// Dynamic target size for the current xorb (bytes of compressed data).
    /// Defaults to [`TARGET_XORB_SIZE`]. Updated via [`set_target_size`].
    target_size: usize,
    /// Minimum allowed target size (bytes). Clamps `set_target_size` from below.
    min_size: usize,
    /// Maximum allowed target size (bytes). Clamps `set_target_size` from above.
    max_size: usize,
    /// Per-chunk compression scheme selection policy.
    compression_policy: Arc<dyn CompressionPolicy>,
    /// Optional shared metrics for recording compression outcomes.
    metrics: Option<Arc<dyn CompressionMetrics>>,
    /// Rolling fragmentation estimator for run-continuity-aware splitting.
    defrag_prevention: DefragPrevention,
    /// Maximum bytes the xorb may grow beyond `target_size` when
    /// extending for run continuity (default: 10% of target).
    max_xorb_overshoot: usize,
    /// True when the xorb has passed `target_size` but is continuing
    /// to pack chunks from the current run to reduce fragmentation.
    in_extension: bool,
}

impl Default for XorbBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl XorbBuilder {
    /// Creates a new empty builder with the default compression policy (LZ4).
    #[must_use]
    pub fn new() -> Self {
        Self::with_policy(Arc::new(FixedCompression::default()) as Arc<dyn CompressionPolicy>)
    }

    /// Creates a new empty builder with the given compression policy.
    ///
    /// Accepts anything convertible into an `Arc<dyn CompressionPolicy>` so
    /// callers can pass either `Box<dyn CompressionPolicy>` (which converts
    /// via the standard `From<Box<T>> for Arc<T>` impl) or an `Arc` directly.
    #[must_use]
    pub fn with_policy<P: Into<Arc<dyn CompressionPolicy>>>(policy: P) -> Self {
        Self {
            staged: Vec::new(),
            payload: Vec::new(),
            serialized_payload_pool: SerializedPayloadPool::new(1),
            current_size: 0,
            current_uncompressed_size: 0,
            current_run: None,
            current_run_size: 0,
            current_run_chunks: 0,
            seen: HashSet::new(),
            completed: Vec::new(),
            has_finalized_xorb: false,
            pending_placements: Vec::new(),
            target_size: TARGET_XORB_SIZE,
            min_size: MIN_XORB_SIZE,
            max_size: MAX_XORB_SIZE,
            compression_policy: policy.into(),
            metrics: None,
            defrag_prevention: DefragPrevention::default(),
            max_xorb_overshoot: TARGET_XORB_SIZE / 10,
            in_extension: false,
        }
    }

    /// Attaches shared metrics for recording compression outcomes.
    #[must_use]
    pub fn with_metrics<M>(mut self, metrics: Arc<M>) -> Self
    where
        M: CompressionMetrics + 'static,
    {
        self.metrics = Some(metrics);
        self
    }

    /// Uses a caller-owned pool for serialized xorb allocations.
    #[must_use]
    pub fn with_serialized_payload_pool(mut self, pool: SerializedPayloadPool) -> Self {
        self.serialized_payload_pool = pool;
        self
    }

    /// Sets the maximum overshoot beyond `target_size` allowed when
    /// extending a xorb for run continuity.
    #[must_use]
    pub fn with_max_overshoot(mut self, max_overshoot: usize) -> Self {
        self.max_xorb_overshoot = max_overshoot;
        self
    }

    /// Configures the minimum and maximum bounds for adaptive target sizing.
    ///
    /// `set_target_size` clamps to these bounds. Defaults are
    /// [`MIN_XORB_SIZE`] (16 MiB) and [`MAX_XORB_SIZE`] (256 MiB).
    #[must_use]
    pub fn with_size_bounds(mut self, min: usize, max: usize) -> Self {
        self.min_size = min;
        self.max_size = max.max(min);
        // Re-clamp the current target in case it's now out of bounds.
        self.target_size = self.target_size.clamp(self.min_size, self.max_size);
        self.max_xorb_overshoot = self.target_size / 10;
        self
    }

    /// Updates the target xorb size, clamped to `[min_size, max_size]`.
    ///
    /// Takes effect on the next xorb — the xorb currently being built
    /// (if any) is unaffected because `push()` checks `would_exceed`
    /// before adding each chunk, and `finalize_current()` resets state.
    pub fn set_target_size(&mut self, target: usize) {
        self.target_size = target.clamp(self.min_size, self.max_size);
        self.max_xorb_overshoot = self.target_size / 10;
    }

    /// Configures the `DefragPrevention` rolling estimator parameters.
    ///
    /// - `window_size`: number of ranges in the sliding window
    /// - `min_chunks_per_range`: base threshold for fragmentation detection
    /// - `hysteresis`: low-threshold multiplier (0.0, 1.0]
    #[must_use]
    pub fn with_defrag_params(
        mut self,
        window_size: usize,
        min_chunks_per_range: f32,
        hysteresis: f32,
    ) -> Self {
        self.defrag_prevention =
            DefragPrevention::new(window_size, min_chunks_per_range, hysteresis);
        self
    }

    /// Pushes a chunk into the builder.
    ///
    /// Returns [`PackOutcome::Packed`] if the chunk was added to the current
    /// xorb, [`PackOutcome::RolledOver`] if the current xorb was finalized
    /// first, or [`PackOutcome::Deduped`] if the chunk was already seen.
    ///
    /// # Errors
    ///
    /// Returns [`XetError::Compress`] if compression fails.
    pub fn push(&mut self, chunk: &Chunk, run_id: RunId) -> Result<PackOutcome> {
        // Dedup: skip chunks we've already seen.
        if self.seen.contains(&chunk.hash) {
            return Ok(PackOutcome::Deduped);
        }

        // Select compression scheme via the policy.
        let scheme = self.compression_policy.select(&chunk.data);

        if scheme == CompressionScheme::None {
            return self.push_precompressed_with_reserve(
                chunk,
                scheme,
                chunk.data.as_ref(),
                run_id,
                true,
            );
        }

        let compressed = compress_chunk(&chunk.data, scheme)?;
        self.push_precompressed_with_reserve(chunk, scheme, &compressed, run_id, true)
    }

    /// Ingests an already-compressed chunk into the builder.
    ///
    /// This is the state-mutating half of [`push`](Self::push): scheme
    /// selection and compression are assumed to have already run on the
    /// caller's thread (or a rayon worker). Boundary decisions, placement
    /// tracking, seen-set updates, and run-continuity logic are identical
    /// to [`push`](Self::push), so output is byte-for-byte equivalent for
    /// any given chunk sequence.
    ///
    /// Returns [`PackOutcome::Deduped`] if the chunk hash is already in
    /// the seen-set — the caller's compression work is simply discarded
    /// in that case. This matches [`push`](Self::push)'s semantics.
    ///
    /// # Errors
    ///
    /// Currently infallible but returns `Result` for forward-compatibility
    /// with future boundary-decision failures.
    pub fn push_precompressed(
        &mut self,
        chunk: &Chunk,
        scheme: CompressionScheme,
        compressed: Vec<u8>,
        run_id: RunId,
    ) -> Result<PackOutcome> {
        self.push_precompressed_with_reserve(chunk, scheme, &compressed, run_id, true)
    }

    fn push_precompressed_with_reserve(
        &mut self,
        chunk: &Chunk,
        scheme: CompressionScheme,
        compressed: &[u8],
        run_id: RunId,
        reserve_full_payload: bool,
    ) -> Result<PackOutcome> {
        self.push_precompressed_with_reserve_and_admission(
            chunk,
            scheme,
            compressed,
            run_id,
            reserve_full_payload,
            &mut || Ok::<_, XetError>(()),
        )
    }

    fn push_precompressed_with_reserve_and_admission<F, E>(
        &mut self,
        chunk: &Chunk,
        scheme: CompressionScheme,
        compressed: &[u8],
        run_id: RunId,
        reserve_full_payload: bool,
        before_rollover: &mut F,
    ) -> std::result::Result<PackOutcome, E>
    where
        F: FnMut() -> std::result::Result<(), E>,
        E: From<XetError>,
    {
        // Dedup: skip chunks we've already seen. `push_batch`'s outer
        // filter is an optimization; the authoritative check lives here.
        if self.seen.contains(&chunk.hash) {
            return Ok(PackOutcome::Deduped);
        }

        let compressed_len = compressed.len();
        let uncompressed_len = u64::try_from(chunk.data.len())
            .map_err(|_| xorb_layout_overflow("chunk length", chunk.data.len()))?;
        let uncompressed_size = u32::try_from(uncompressed_len)
            .map_err(|_| xorb_layout_overflow("uncompressed chunk length", uncompressed_len))?;

        let next_uncompressed = self
            .current_uncompressed_size
            .checked_add(uncompressed_len)
            .ok_or_else(|| xorb_layout_overflow("uncompressed xorb size", uncompressed_len))?;
        let mut rolled = false;
        // Format limits override run continuity: small or highly compressed
        // chunks must not produce a xorb that the parser will reject.
        if (next_uncompressed > u64::from(u32::MAX) || self.staged.len() >= *MAX_XORB_CHUNKS)
            && !self.staged.is_empty()
        {
            self.finalize_current_after_admission(before_rollover)?;
            rolled = true;
        }

        let next_compressed_size = self
            .current_size
            .checked_add(compressed_len)
            .ok_or_else(|| xorb_layout_overflow("compressed xorb size", compressed_len))?;

        // Check if adding this chunk would exceed the target size.
        let would_exceed = next_compressed_size > self.target_size && !self.staged.is_empty();

        // Check for run break: different run_id and current run is large enough.
        let run_break = match self.current_run {
            Some(cur) if cur != run_id => self.current_run_size >= MIN_RUN_SIZE,
            _ => false,
        };

        // Decide whether to seal the xorb or extend for run continuity.
        //
        // When the xorb exceeds the target size, we consult DefragPrevention:
        // if fragmentation is too high (dedup suppressed) and we're still
        // within the overshoot budget, we defer the seal to keep the current
        // run together. A run break always forces a seal since there's no
        // continuity benefit in extending across files.
        if would_exceed {
            let hard_limit = self
                .target_size
                .checked_add(self.max_xorb_overshoot)
                .ok_or_else(|| {
                    xorb_layout_overflow("compressed xorb hard limit", self.max_xorb_overshoot)
                })?;
            let hard_limit_exceeded = next_compressed_size > hard_limit;

            // During extension, a run break means the run we were preserving
            // has ended — seal now.
            let run_ended_during_extension = self.in_extension && run_break;

            if hard_limit_exceeded || run_ended_during_extension {
                self.finalize_current_after_admission(before_rollover)?;
                self.in_extension = false;
                rolled = true;
            } else {
                // Ask DefragPrevention whether fragmentation is acceptable.
                // If dedup is allowed (fragmentation OK), seal at the target
                // boundary. If dedup is suppressed (fragmentation high),
                // extend the xorb to preserve run continuity.
                //
                // We pass 1 as the range size to represent the worst case:
                // sealing now would create a small tail fragment in the next
                // xorb. When fragmentation is already high, even a tiny
                // fragment triggers extension.
                let same_run = self.current_run == Some(run_id);
                let should_extend =
                    same_run && !self.defrag_prevention.allow_dedup_on_next_range(1);

                if should_extend {
                    self.in_extension = true;
                } else {
                    self.finalize_current_after_admission(before_rollover)?;
                    self.in_extension = false;
                    rolled = true;
                }
            }
        }

        // Update run tracking: allow a run break only when the current run
        // has accumulated enough bytes, or when this is the first chunk.
        if self.current_run != Some(run_id)
            && (run_break || self.current_run.is_none() || self.staged.is_empty())
        {
            // Record the completed run's chunk count for fragmentation estimation.
            if self.current_run.is_some() && self.current_run_chunks > 0 {
                self.defrag_prevention
                    .add_range_to_fragmentation_estimate(self.current_run_chunks);
            }
            self.current_run = Some(run_id);
            self.current_run_size = 0;
            self.current_run_chunks = 0;
        }

        // Record placement before staging so chunk_index matches the staged position.
        let chunk_index = u32::try_from(self.staged.len())
            .map_err(|_| xorb_layout_overflow("chunk index", self.staged.len()))?;

        self.pending_placements.push(ChunkPlacement {
            chunk_hash: chunk.hash,
            xorb_hash: MerkleHash::default(),
            chunk_index,
            uncompressed_size,
        });

        self.seen.insert(chunk.hash);
        self.current_size = self
            .current_size
            .checked_add(compressed_len)
            .ok_or_else(|| xorb_layout_overflow("compressed xorb size", compressed_len))?;
        self.current_uncompressed_size = self
            .current_uncompressed_size
            .checked_add(uncompressed_len)
            .ok_or_else(|| xorb_layout_overflow("uncompressed xorb size", uncompressed_len))?;
        self.current_run_size = self
            .current_run_size
            .checked_add(compressed_len)
            .ok_or_else(|| xorb_layout_overflow("compressed run size", compressed_len))?;
        self.current_run_chunks += 1;
        if self.payload.is_empty() {
            if self.payload.capacity() == 0
                && let Some(recycled) = self.serialized_payload_pool.take()
            {
                self.payload = recycled;
            }
            let metadata_reserve = (*MAX_XORB_CHUNKS)
                .checked_mul(CHUNK_META_ENTRY_SIZE)
                .and_then(|bytes| bytes.checked_add(FOOTER_SIZE))
                .ok_or_else(|| xorb_layout_overflow("xorb payload capacity", self.target_size))?;
            let payload_capacity = self
                .target_size
                .checked_add(self.max_xorb_overshoot)
                .and_then(|bytes| bytes.checked_add(metadata_reserve))
                .ok_or_else(|| xorb_layout_overflow("xorb payload capacity", self.target_size))?;
            let reserve = if reserve_full_payload || !self.has_finalized_xorb {
                payload_capacity
            } else {
                compressed_len
            };
            self.payload.reserve(reserve);
        }
        self.payload.extend_from_slice(compressed);
        self.staged.push(StagedChunk {
            hash: chunk.hash,
            uncompressed_len,
            compressed_len,
            scheme,
        });

        // Record compression metrics.
        if let Some(ref m) = self.metrics {
            match scheme {
                CompressionScheme::LZ4 => m.add_chunks_compressed(1),
                CompressionScheme::ByteGrouping4LZ4 => m.add_chunks_bg4_transformed(1),
                CompressionScheme::None => m.add_chunks_stored_raw(1),
                _ => {}
            }
            let uncompressed = chunk.data.len() as u64;
            if uncompressed > compressed_len as u64 {
                m.add_compression_bytes_saved(uncompressed - compressed_len as u64);
            }
        }

        if rolled {
            Ok(PackOutcome::RolledOver)
        } else {
            Ok(PackOutcome::Packed)
        }
    }

    /// Pushes a batch of chunks, parallelising compression across rayon workers.
    ///
    /// Produces the same completed xorbs, placements, and run-continuity
    /// state as feeding the batch one-by-one to [`push`](Self::push).
    /// Scheme selection and compression run inside rayon workers; state
    /// mutation (boundary decisions, seen-set, placement tracking) runs
    /// serially in input order inside [`push_precompressed`](Self::push_precompressed).
    ///
    /// Falls back to the serial path when the batch has fewer than 4 new
    /// chunks or when the rayon thread pool has fewer than 2 worker
    /// threads — parallel dispatch doesn't pay for its overhead at those
    /// sizes.
    ///
    /// # Errors
    ///
    /// Propagates [`XetError::Compress`] from compression failures and
    /// from [`push_precompressed`](Self::push_precompressed).
    #[tracing::instrument(
        level = "info",
        name = "xorb.pack",
        skip_all,
        fields(parallel_compress, reason)
    )]
    pub fn push_batch(&mut self, batch: &[(Chunk, RunId)]) -> Result<()> {
        for (i, scheme, compressed) in self.compress_batch(batch)? {
            let (chunk, run_id) = &batch[i];
            let compressed = compressed.as_deref().unwrap_or(chunk.data.as_ref());
            self.push_precompressed_with_reserve(chunk, scheme, compressed, *run_id, true)?;
        }

        Ok(())
    }

    /// Pushes a compressed batch with bounded handoff around each rollover.
    ///
    /// `admit` returns an ownership token immediately before sealing. `consume`
    /// receives that token and completed xorb immediately after sealing, before
    /// the next chunk is processed. This prevents one batch from retaining
    /// multiple admitted serialized results.
    ///
    /// # Errors
    ///
    /// Propagates admission, compression, handoff, and xorb-layout failures.
    /// Returns an internal error if the caller left an older completed xorb
    /// undrained.
    pub fn push_batch_with_rollover_admission<T, E, A, C>(
        &mut self,
        batch: &[(Chunk, RunId)],
        mut admit: A,
        mut consume: C,
    ) -> std::result::Result<(), E>
    where
        A: FnMut() -> std::result::Result<T, E>,
        C: FnMut(XorbResult, T) -> std::result::Result<(), E>,
        E: From<XetError>,
    {
        if !self.completed.is_empty() {
            return Err(E::from(XetError::Internal(
                "rollover admission requires previously completed xorbs to be drained".to_owned(),
            )));
        }
        self.adopt_recycled_payload();
        for (i, scheme, compressed) in self.compress_batch(batch)? {
            let (chunk, run_id) = &batch[i];
            let compressed = compressed.as_deref().unwrap_or(chunk.data.as_ref());
            let mut admission = None;
            let mut before_rollover = || -> std::result::Result<(), E> {
                if admission.is_some() {
                    return Err(E::from(XetError::Internal(
                        "one chunk attempted more than one admitted rollover".to_owned(),
                    )));
                }
                admission = Some(admit()?);
                Ok(())
            };
            self.push_precompressed_with_reserve_and_admission(
                chunk,
                scheme,
                compressed,
                *run_id,
                false,
                &mut before_rollover,
            )?;
            match (self.completed.pop(), admission) {
                (Some(result), Some(token)) if self.completed.is_empty() => {
                    consume(result, token)?;
                }
                (None, None) => {}
                (result, token) => {
                    return Err(E::from(XetError::Internal(format!(
                        "rollover admission/result mismatch: result={}, admission={}, remaining={}",
                        result.is_some(),
                        token.is_some(),
                        self.completed.len()
                    ))));
                }
            }
        }
        Ok(())
    }

    fn finalize_current_after_admission<F, E>(
        &mut self,
        before_rollover: &mut F,
    ) -> std::result::Result<(), E>
    where
        F: FnMut() -> std::result::Result<(), E>,
        E: From<XetError>,
    {
        before_rollover()?;
        // The writer releases admission only after pool return. Recheck here
        // so a stalled builder cannot miss the allocation it just waited for.
        self.adopt_recycled_payload();
        self.finalize_current()?;
        Ok(())
    }

    fn adopt_recycled_payload(&mut self) {
        if self.payload.is_empty() {
            return;
        }
        let Some(mut recycled) = self.serialized_payload_pool.take() else {
            return;
        };
        if recycled.capacity() <= self.payload.capacity() {
            self.serialized_payload_pool.recycle_vec(recycled);
            return;
        }
        recycled.extend_from_slice(&self.payload);
        let displaced = std::mem::replace(&mut self.payload, recycled);
        self.serialized_payload_pool.recycle_vec(displaced);
    }

    fn compress_batch(&self, batch: &[(Chunk, RunId)]) -> Result<Vec<CompressedBatchChunk>> {
        use rayon::prelude::*;

        if batch.is_empty() {
            let span = tracing::Span::current();
            span.record("parallel_compress", false);
            span.record("reason", "empty_batch");
            return Ok(Vec::new());
        }

        let mut batch_seen = HashSet::with_capacity(batch.len());
        let kept = batch
            .iter()
            .enumerate()
            .filter_map(|(i, (chunk, _))| {
                if self.seen.contains(&chunk.hash) || !batch_seen.insert(chunk.hash) {
                    None
                } else {
                    Some(i)
                }
            })
            .collect::<Vec<_>>();

        let rayon_threads = rayon::current_num_threads();
        let parallel = kept.len() >= 4 && rayon_threads >= 2;
        let span = tracing::Span::current();
        span.record("parallel_compress", parallel);
        span.record(
            "reason",
            if parallel {
                "parallel"
            } else if rayon_threads < 2 {
                "rayon_unavailable"
            } else {
                "batch_too_small"
            },
        );

        let policy = Arc::clone(&self.compression_policy);
        let compress = |&i: &usize| {
            let chunk = &batch[i].0;
            let scheme = policy.select(&chunk.data);
            let data = match scheme {
                CompressionScheme::None => None,
                _ => Some(compress_chunk(&chunk.data, scheme)?),
            };
            Ok::<_, XetError>((i, scheme, data))
        };
        if parallel {
            kept.par_iter().map(compress).collect()
        } else {
            kept.iter().map(compress).collect()
        }
    }

    /// Finalizes the builder, returning all completed xorbs with placement info.
    ///
    /// Any remaining staged chunks are packed into a final xorb.
    ///
    /// # Errors
    ///
    /// Returns [`XetError::Layout`] if chunk metadata cannot be
    /// represented by the current xorb layout.
    pub fn finalize(mut self) -> Result<Vec<XorbResult>> {
        self.adopt_recycled_payload();
        if !self.staged.is_empty() {
            self.finalize_current()?;
        }
        Ok(self.completed)
    }

    /// Returns the number of completed xorbs so far (not counting staged chunks).
    #[must_use]
    pub fn completed_count(&self) -> usize {
        self.completed.len()
    }

    /// Returns the number of chunks currently staged (not yet finalized).
    #[must_use]
    pub fn staged_count(&self) -> usize {
        self.staged.len()
    }

    /// Returns `true` if there is at least one completed xorb ready to take.
    ///
    /// Used by the streaming pipeline to check after each [`push`](Self::push)
    /// whether a xorb rolled over and can be sent to the upload channel.
    #[must_use]
    pub fn has_completed_xorb(&self) -> bool {
        !self.completed.is_empty()
    }

    /// Returns a mutable reference to the defrag prevention estimator.
    ///
    /// Used by the split decision logic to query whether dedup should be
    /// allowed on the next range.
    pub fn defrag_prevention_mut(&mut self) -> &mut DefragPrevention {
        &mut self.defrag_prevention
    }

    /// Returns `true` if the builder is in extension mode — past the target
    /// size but continuing to pack chunks for run continuity.
    #[must_use]
    pub fn in_extension(&self) -> bool {
        self.in_extension
    }

    /// Removes and returns the oldest completed xorb, if any.
    ///
    /// This is non-destructive to the builder's ongoing state — staged chunks
    /// and dedup tracking are unaffected. The existing [`finalize`](Self::finalize)
    /// method continues to work after completed xorbs have been taken.
    pub fn take_completed(&mut self) -> Option<XorbResult> {
        if self.completed.is_empty() {
            None
        } else {
            Some(self.completed.remove(0))
        }
    }

    /// Finalizes the current staged chunks into a completed xorb.
    ///
    /// The serialized format is:
    /// ```text
    /// [compressed_chunk_0][compressed_chunk_1]...[compressed_chunk_N]
    /// [chunk_meta_0: hash(32) + offset(4) + compressed_len(4) + uncompressed_len(4) + scheme(1)]...
    /// [footer: num_chunks(4) + meta_offset(8) + payload_digest(32) + magic(4)]
    /// ```
    fn finalize_current(&mut self) -> Result<()> {
        if self.staged.is_empty() {
            return Ok(());
        }

        let num_meta_entries = self.staged.len();
        u32::try_from(num_meta_entries)
            .map_err(|_| xorb_layout_overflow("chunk count", num_meta_entries))?;
        let metadata_size = num_meta_entries
            .checked_mul(CHUNK_META_ENTRY_SIZE)
            .and_then(|size| size.checked_add(FOOTER_SIZE))
            .ok_or_else(|| xorb_layout_overflow("metadata size", num_meta_entries))?;
        let total_compressed = self.staged.iter().try_fold(0usize, |total, chunk| {
            total
                .checked_add(chunk.compressed_len)
                .ok_or_else(|| xorb_layout_overflow("compressed data size", chunk.compressed_len))
        })?;
        let _total_uncompressed = self.staged.iter().try_fold(0u32, |total, chunk| {
            let len = u32::try_from(chunk.uncompressed_len).map_err(|_| {
                xorb_layout_overflow("uncompressed chunk length", chunk.uncompressed_len)
            })?;
            total.checked_add(len).ok_or_else(|| {
                xorb_layout_overflow("uncompressed xorb size", chunk.uncompressed_len)
            })
        })?;
        let data_capacity = total_compressed
            .checked_add(metadata_size)
            .ok_or_else(|| xorb_layout_overflow("xorb object size", total_compressed))?;

        let mut offset: u32 = 0;
        let mut chunk_metas = Vec::with_capacity(num_meta_entries);
        for chunk in &self.staged {
            let compressed_len = u32::try_from(chunk.compressed_len).map_err(|_| {
                xorb_layout_overflow("compressed chunk length", chunk.compressed_len)
            })?;
            let uncompressed_len = u32::try_from(chunk.uncompressed_len).map_err(|_| {
                xorb_layout_overflow("uncompressed chunk length", chunk.uncompressed_len)
            })?;
            chunk_metas.push(ChunkMeta {
                hash: chunk.hash,
                offset,
                compressed_len,
                uncompressed_len,
                scheme: chunk.scheme,
            });
            let next_offset = u64::from(offset) + u64::from(compressed_len);
            offset = offset
                .checked_add(compressed_len)
                .ok_or_else(|| xorb_layout_overflow("compressed data offset", next_offset))?;
        }

        // Compute xorb hash from chunk (hash, size) pairs.
        let hash_pairs: Vec<(MerkleHash, u64)> = self
            .staged
            .iter()
            .map(|c| (c.hash, c.uncompressed_len))
            .collect();
        let hash = xorb_hash(&hash_pairs);

        if self.payload.len() != total_compressed {
            return Err(XetError::Internal(format!(
                "xorb compressed payload length {} does not match staged metadata {total_compressed}",
                self.payload.len()
            )));
        }
        self.payload.reserve(data_capacity - total_compressed);
        let (data, payload_digest) = seal(std::mem::take(&mut self.payload), &chunk_metas);
        self.staged.clear();

        self.current_size = 0;
        self.current_uncompressed_size = 0;
        self.current_run = None;
        self.current_run_size = 0;
        self.in_extension = false;
        // Record the final run's chunk count before resetting.
        if self.current_run_chunks > 0 {
            self.defrag_prevention
                .add_range_to_fragmentation_estimate(self.current_run_chunks);
        }
        self.current_run_chunks = 0;

        // Fill in the real xorb hash for all pending placements.
        let mut placements = std::mem::take(&mut self.pending_placements);
        for p in &mut placements {
            p.xorb_hash = hash;
        }

        self.has_finalized_xorb = true;
        self.completed.push(XorbResult {
            bytes: Bytes::from(data),
            hash,
            payload_digest,
            placements,
        });
        Ok(())
    }
}

#[cfg(test)]
#[path = "builder_tests.rs"]
mod tests;
