//! Smudge pipeline: pointer → file-index → shard → reconstruction → coalesced
//! Range GETs → verify → stream.
//!
//! The smudge path runs at `git checkout` time. It resolves a pointer blob
//! back to the original file content by:
//!
//! 1. Parsing the pointer to extract `file_hash`, `size`, and optional
//!    `shard-hint`.
//! 2. Resolving the file-index (or falling back to shard-list scan) to
//!    find the shard describing this file.
//! 3. Loading the shard and extracting reconstruction terms (xorb ranges).
//! 4. Coalescing byte ranges across files within a batch (cross-file
//!    delayed-smudge coalescing with `COALESCE_GAP=5`).
//! 5. Issuing Range GETs for the coalesced plan.
//! 6. Verifying each chunk via blake3 + size, gating output until the
//!    final chunk is verified (smudge gate).
//!
//! The entire operation is wrapped in a per-operation timeout
//! (`network.operation_timeout`, default 300 s).

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use crate::cache::ChunkCache;
use crate::core::context::AppContext;
use crate::core::error::{CrabError, Result};
use crab_types::pointer::Pointer;
use crab_xet::xorb::format::MerkleHash;

/// Default memory cap for a smudge batch (1 GiB).
const DEFAULT_SMUDGE_BATCH_MEMORY_BYTES: u64 = 1024 * 1024 * 1024;

/// Maximum gap (in chunks) between two ranges that will be coalesced into
/// a single Range GET. Ranges separated by more than this many chunks are
/// fetched independently.
const COALESCE_GAP: u32 = 5;

/// Default chunk size estimate for gap coalescing (128 KiB).
const ESTIMATED_CHUNK_SIZE: u64 = 128 * 1024;

// ---------------------------------------------------------------------------
// Reconstruction term — one xorb range needed to reconstruct a file
// ---------------------------------------------------------------------------

pub use crab_vfs::data_plane::ReconstructionTerm;

// ---------------------------------------------------------------------------
// Coalesced range — result of merging nearby ranges within one xorb
// ---------------------------------------------------------------------------

/// A coalesced byte range within a single xorb, potentially serving
/// multiple files' reconstruction terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoalescedRange {
    /// The xorb this range belongs to.
    pub xorb_hash: [u8; 32],
    /// Byte range within the xorb to fetch.
    pub range: Range<u64>,
    /// Original terms served by this coalesced range, with their
    /// offsets relative to the start of the coalesced range.
    pub terms: Vec<CoalescedTerm>,
}

/// A term within a coalesced range, tracking its position relative to
/// the coalesced fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoalescedTerm {
    /// Offset of this term's data within the coalesced range's bytes.
    pub relative_offset: u64,
    /// Length of this term's data.
    pub length: u64,
    /// Blake3 hash for verification.
    pub chunk_hash: [u8; 32],
}

// ---------------------------------------------------------------------------
// Trait abstractions for the data plane
// ---------------------------------------------------------------------------

pub use crab_vfs::data_plane::{
    FileIndexResolver, NoopFileIndexResolver, NoopShardLoader, NoopXorbFetcher, ShardLoader,
    XorbFetcher,
};

// ---------------------------------------------------------------------------
// SmudgeSession — per-session state
// ---------------------------------------------------------------------------

/// Per-session state for the smudge pipeline.
///
/// Maintains shard cache references, bloom filter state, and trait
/// dependencies across multiple smudge operations within a single
/// filter-process invocation.
pub struct SmudgeSession {
    ctx: AppContext,
    file_index_resolver: Box<dyn FileIndexResolver>,
    shard_loader: Box<dyn ShardLoader>,
    xorb_fetcher: Box<dyn XorbFetcher>,
    /// Optional unified chunk cache — shared with hydrate and FUSE.
    chunk_cache: Option<Arc<ChunkCache>>,
    operation_timeout: Duration,
    #[expect(dead_code, reason = "skeleton — used when download pipeline is wired")]
    download_concurrency: usize,
    #[expect(
        dead_code,
        reason = "skeleton — used when batch splitting is wired into smudge_file"
    )]
    smudge_batch_memory_bytes: u64,
}

impl SmudgeSession {
    /// Create a new session with default configuration.
    pub fn new(ctx: AppContext) -> Self {
        let download_concurrency = ctx.config().download_concurrency;
        let operation_timeout = ctx.config().operation_timeout;
        Self {
            ctx,
            file_index_resolver: Box::new(NoopFileIndexResolver),
            shard_loader: Box::new(NoopShardLoader),
            xorb_fetcher: Box::new(NoopXorbFetcher),
            chunk_cache: None,
            operation_timeout,
            download_concurrency,
            smudge_batch_memory_bytes: DEFAULT_SMUDGE_BATCH_MEMORY_BYTES,
        }
    }

    /// Create a session with a shared chunk cache.
    pub fn with_chunk_cache(ctx: AppContext, cache: Arc<ChunkCache>) -> Self {
        Self {
            chunk_cache: Some(cache),
            ..Self::new(ctx)
        }
    }

    /// Create a session with custom dependencies (for testing).
    #[cfg(test)]
    pub fn with_deps(
        ctx: AppContext,
        resolver: Box<dyn FileIndexResolver>,
        loader: Box<dyn ShardLoader>,
        fetcher: Box<dyn XorbFetcher>,
        operation_timeout: Duration,
        smudge_batch_memory_bytes: u64,
    ) -> Self {
        Self {
            ctx,
            file_index_resolver: resolver,
            shard_loader: loader,
            xorb_fetcher: fetcher,
            chunk_cache: None,
            operation_timeout,
            download_concurrency: 8,
            smudge_batch_memory_bytes,
        }
    }

    /// Smudge a single file: parse pointer → resolve → reconstruct → verify → output.
    ///
    /// The entire operation is wrapped in `operation_timeout`. On timeout,
    /// returns `CrabError::Protocol` with no partial output.
    ///
    /// `smudge_file_inner` is synchronous (the `XorbFetcher` trait uses
    /// blocking I/O). Running it inside `async { ... }` directly would
    /// not let the timeout fire during slow fetches — the inner call
    /// completes in a single poll and monopolises the tokio thread.
    /// We wrap in `block_in_place` so the runtime can schedule other
    /// tasks (including the timeout timer) while the inner work runs,
    /// and the timeout race works as intended. See finding S1-P2-2.
    ///
    /// `block_in_place` requires the multi-threaded runtime. In
    /// current-thread runtimes (tests, small CLI paths), we fall back
    /// to the original direct call — timeout behaviour there is
    /// cooperative only but tests don't exercise the long-fetch path.
    pub async fn smudge_file(&self, pointer_bytes: &[u8]) -> Result<Vec<u8>> {
        let run_inner = || self.smudge_file_inner(pointer_bytes);
        let fut = async {
            // `block_in_place` panics on current-thread runtimes; guard with
            // a runtime-flavor check so tests don't blow up.
            match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
                Ok(tokio::runtime::RuntimeFlavor::MultiThread) => {
                    tokio::task::block_in_place(run_inner)
                }
                _ => run_inner(),
            }
        };
        match tokio::time::timeout(self.operation_timeout, fut).await {
            Ok(result) => result,
            Err(_elapsed) => {
                tracing::warn!(
                    timeout_secs = self.operation_timeout.as_secs(),
                    "smudge operation timed out"
                );
                Err(CrabError::Protocol(format!(
                    "smudge timed out after {} s",
                    self.operation_timeout.as_secs(),
                )))
            }
        }
    }

    /// Delta-aware smudge: reconstruct a file by reusing chunks from a
    /// base version already available locally.
    ///
    /// When `base_terms` and `base_content` are provided, compares the
    /// base and target reconstruction term lists and copies unchanged
    /// segments from the base, fetching only the delta from storage.
    /// Falls back to full reconstruction if the base is empty or the
    /// delta path fails.
    ///
    /// The smudge gate (blake3 + size verification) is applied to the
    /// final output regardless of which path produced it.
    ///
    /// See [`smudge_file`](Self::smudge_file) for the timeout/block_in_place
    /// pattern; the same reasoning applies here.
    pub async fn smudge_file_delta(
        &self,
        pointer_bytes: &[u8],
        base_terms: &[ReconstructionTerm],
        base_content: &[u8],
    ) -> Result<Vec<u8>> {
        let run_inner = || self.smudge_file_delta_inner(pointer_bytes, base_terms, base_content);
        let fut = async {
            match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
                Ok(tokio::runtime::RuntimeFlavor::MultiThread) => {
                    tokio::task::block_in_place(run_inner)
                }
                _ => run_inner(),
            }
        };
        match tokio::time::timeout(self.operation_timeout, fut).await {
            Ok(result) => result,
            Err(_elapsed) => {
                tracing::warn!(
                    timeout_secs = self.operation_timeout.as_secs(),
                    "smudge delta operation timed out"
                );
                Err(CrabError::Protocol(format!(
                    "smudge timed out after {} s",
                    self.operation_timeout.as_secs(),
                )))
            }
        }
    }

    /// Inner delta smudge logic without the timeout wrapper.
    fn smudge_file_delta_inner(
        &self,
        pointer_bytes: &[u8],
        base_terms: &[ReconstructionTerm],
        base_content: &[u8],
    ) -> Result<Vec<u8>> {
        use crate::git::delta_reconstruct::{estimate_reuse_ratio, reconstruct_from_delta};

        let pointer = Pointer::parse(pointer_bytes)?;

        let shard_hash = self.resolve_shard(&pointer)?;
        let target_terms = self
            .shard_loader
            .load_reconstruction_terms(&shard_hash, &pointer.file_hash)?;

        if target_terms.is_empty() {
            return Err(CrabError::NotFound {
                path: format!(
                    "reconstruction terms for {}",
                    hex_encode(&pointer.file_hash)
                ),
            });
        }

        // Check if delta reconstruction is worthwhile (>10% reuse).
        let reuse_ratio = estimate_reuse_ratio(base_terms, &target_terms);

        let content = if !base_terms.is_empty() && reuse_ratio > 0.1 {
            tracing::debug!(
                file_hash = %hex_encode(&pointer.file_hash),
                reuse_ratio = format!("{:.1}%", reuse_ratio * 100.0),
                "smudge: using delta reconstruction"
            );

            let delta_result = reconstruct_from_delta(
                base_terms,
                base_content,
                &target_terms,
                self.xorb_fetcher.as_ref(),
                self.chunk_cache.as_ref(),
            )?;

            tracing::debug!(
                reused_bytes = delta_result.reused_bytes,
                fetched_bytes = delta_result.fetched_bytes,
                reused_segments = delta_result.reused_segments,
                fetched_segments = delta_result.fetched_segments,
                "delta reconstruction complete"
            );

            delta_result.content
        } else {
            tracing::debug!(
                file_hash = %hex_encode(&pointer.file_hash),
                reuse_ratio = format!("{:.1}%", reuse_ratio * 100.0),
                "smudge: delta not worthwhile, full reconstruction"
            );
            self.fetch_and_reconstruct(&target_terms)?
        };

        smudge_gate_verify(&content, &pointer.file_hash, pointer.size)?;
        Ok(content)
    }

    /// Resolve a pointer's reconstruction terms without fetching content.
    ///
    /// Useful for callers that need the term list for delta planning
    /// (e.g., the hydrate command comparing versions).
    pub fn resolve_terms(&self, pointer_bytes: &[u8]) -> Result<Vec<ReconstructionTerm>> {
        let pointer = Pointer::parse(pointer_bytes)?;
        let shard_hash = self.resolve_shard(&pointer)?;
        Ok(self
            .shard_loader
            .load_reconstruction_terms(&shard_hash, &pointer.file_hash)?)
    }

    /// Inner smudge logic without the timeout wrapper.
    fn smudge_file_inner(&self, pointer_bytes: &[u8]) -> Result<Vec<u8>> {
        // Phase: parse_pointer
        let pointer = {
            let _span = tracing::info_span!("smudge.parse_pointer").entered();
            Pointer::parse(pointer_bytes)?
        };

        tracing::debug!(
            file_hash = %hex_encode(&pointer.file_hash),
            size = pointer.size,
            shard_hint = ?pointer.shard_hint.map(|h| hex_encode(&h)),
            "smudge: resolving pointer"
        );

        // Phase: resolve_shard
        let shard_hash = {
            let _span = tracing::info_span!("smudge.resolve_shard").entered();
            self.resolve_shard(&pointer)?
        };

        // Phase: plan_ranges — load shard and extract reconstruction terms.
        let terms = {
            let _span = tracing::info_span!("smudge.plan_ranges").entered();
            let terms = self
                .shard_loader
                .load_reconstruction_terms(&shard_hash, &pointer.file_hash)?;

            if terms.is_empty() {
                return Err(CrabError::NotFound {
                    path: format!(
                        "reconstruction terms for {}",
                        hex_encode(&pointer.file_hash)
                    ),
                });
            }
            terms
        };

        // Phase: fetch_xorbs + decode_chunks — fetch and reconstruct.
        let content = self.fetch_and_reconstruct(&terms)?;

        // Phase: write_stdout — smudge gate verify before emitting output.
        {
            let _span = tracing::info_span!("smudge.write_stdout").entered();
            smudge_gate_verify(&content, &pointer.file_hash, pointer.size)?;
        }

        Ok(content)
    }

    /// Resolve the shard hash for a pointer, with file-index fallback.
    fn resolve_shard(&self, pointer: &Pointer) -> Result<[u8; 32]> {
        // Attempt file-index lookup (with shard-hint fast path).
        self.ctx.metrics().inc_shard_bloom_queries();

        if let Some(shard_hash) = self
            .file_index_resolver
            .resolve_file_index(&pointer.file_hash, pointer.shard_hint.as_ref())?
        {
            return Ok(shard_hash);
        }

        // File-index miss: fallback scan of shard-list.
        tracing::debug!(
            file_hash = %hex_encode(&pointer.file_hash),
            "file-index miss, scanning shard-list"
        );

        if let Some(shard_hash) = self
            .file_index_resolver
            .scan_shard_list_for_file(&pointer.file_hash)?
        {
            return Ok(shard_hash);
        }

        // No shard found anywhere.
        Err(CrabError::NotFound {
            path: format!("file-hash {}", hex_encode(&pointer.file_hash)),
        })
    }

    /// Fetch xorb ranges and reconstruct the file content.
    ///
    /// Checks the chunk cache before issuing Range GETs. Fetched chunks
    /// are stored in the cache for reuse by subsequent smudge, hydrate,
    /// or FUSE operations.
    fn fetch_and_reconstruct(&self, terms: &[ReconstructionTerm]) -> Result<Vec<u8>> {
        let mut content = Vec::new();
        for term in terms {
            let chunk_hash = MerkleHash::from_slice(&term.chunk_hash).ok();

            // Check chunk cache first.
            if let (Some(cache), Some(hash)) = (&self.chunk_cache, &chunk_hash)
                && let Some(cached) = cache.get(hash)
            {
                content.extend_from_slice(&cached);
                continue;
            }

            let chunk_data = {
                let _span = tracing::info_span!("smudge.fetch_xorbs").entered();
                self.xorb_fetcher
                    .fetch_range(&term.xorb_hash, term.offset..term.offset + term.length)?
            };

            // Per-chunk verification.
            {
                let _span = tracing::info_span!("smudge.decode_chunks").entered();
                let actual_hash = *blake3::hash(&chunk_data).as_bytes();
                if actual_hash != term.chunk_hash {
                    return Err(CrabError::HashMismatch {
                        requested: hex_encode(&term.chunk_hash),
                        actual: hex_encode(&actual_hash),
                    });
                }
            }

            // Store in chunk cache for reuse.
            if let (Some(cache), Some(hash)) = (&self.chunk_cache, chunk_hash) {
                cache.put(hash, bytes::Bytes::from(chunk_data.clone()));
            }

            content.extend_from_slice(&chunk_data);
        }
        Ok(content)
    }
}

// ---------------------------------------------------------------------------
// Smudge gate — no output until blake3 + size verified
// ---------------------------------------------------------------------------

/// Verify that reconstructed content matches the expected blake3 hash and size.
///
/// This is the "smudge gate": no output is emitted to git until this check
/// passes. On mismatch, returns an error and the caller emits nothing.
fn smudge_gate_verify(content: &[u8], expected_hash: &[u8; 32], expected_size: u64) -> Result<()> {
    // Size check.
    let actual_size = content.len() as u64;
    if actual_size != expected_size {
        return Err(CrabError::CorruptObject {
            path: format!("file-hash {}", hex_encode(expected_hash)),
            reason: format!("size mismatch: expected {expected_size}, got {actual_size}"),
        });
    }

    // Blake3 check.
    let actual_hash = *blake3::hash(content).as_bytes();
    if actual_hash != *expected_hash {
        return Err(CrabError::CorruptObject {
            path: format!("file-hash {}", hex_encode(expected_hash)),
            reason: format!(
                "blake3 mismatch: expected {}, got {}",
                hex_encode(expected_hash),
                hex_encode(&actual_hash),
            ),
        });
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// SmudgeQueue — delay-capable queue with semaphore-bounded concurrency
// ---------------------------------------------------------------------------

/// Delay-capable smudge queue for the filter-process `delay` capability.
///
/// When git sends smudge requests with `can-delay`, files are enqueued
/// and processed in batches. A semaphore bounds the number of concurrent
/// smudge operations to `download_concurrency`.
pub struct SmudgeQueue {
    /// Pending smudge requests awaiting batch resolution.
    pending: Vec<SmudgeRequest>,
    /// Semaphore bounding concurrent smudge operations.
    semaphore: tokio::sync::Semaphore,
}

/// A pending smudge request in the queue.
#[derive(Debug, Clone)]
pub struct SmudgeRequest {
    /// The pathname git is smudging.
    pub pathname: String,
    /// Raw pointer bytes from git.
    pub pointer_bytes: Vec<u8>,
}

impl SmudgeQueue {
    /// Create a new queue with the given concurrency bound.
    pub fn new(concurrency: usize) -> Self {
        Self {
            pending: Vec::new(),
            semaphore: tokio::sync::Semaphore::new(concurrency),
        }
    }

    /// Enqueue a smudge request for delayed processing.
    pub fn enqueue(&mut self, request: SmudgeRequest) {
        self.pending.push(request);
    }

    /// Drain all pending requests into a batch for coalesced resolution.
    pub fn drain_batch(&mut self) -> Vec<SmudgeRequest> {
        std::mem::take(&mut self.pending)
    }

    /// Number of pending requests.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Acquire a concurrency permit before starting a smudge operation.
    ///
    /// Callers should hold the permit for the duration of the smudge.
    pub async fn acquire_permit(
        &self,
    ) -> std::result::Result<tokio::sync::SemaphorePermit<'_>, tokio::sync::AcquireError> {
        self.semaphore.acquire().await
    }
}

// ---------------------------------------------------------------------------
// SmudgeBatch — cross-file coalescing
// ---------------------------------------------------------------------------

/// A batch of smudge requests resolved together for cross-file coalescing.
///
/// Groups reconstruction terms by xorb hash and coalesces nearby byte
/// ranges (within `COALESCE_GAP` chunks) to minimize Range GET requests.
pub struct SmudgeBatch {
    /// Per-file reconstruction terms, keyed by file hash.
    file_terms: HashMap<[u8; 32], Vec<ReconstructionTerm>>,
    /// Memory cap for the batch.
    memory_cap: u64,
    /// Current estimated memory usage.
    current_memory: u64,
}

impl SmudgeBatch {
    /// Create a new batch with the given memory cap.
    pub fn new(memory_cap: u64) -> Self {
        Self {
            file_terms: HashMap::new(),
            memory_cap,
            current_memory: 0,
        }
    }

    /// Add a file's reconstruction terms to the batch.
    ///
    /// Returns `false` if adding this file would exceed the memory cap,
    /// in which case the caller should resolve the current batch first
    /// and start a new one.
    ///
    /// # Memory cap behaviour for oversized files
    ///
    /// When the batch is empty, this method accepts the file *even if*
    /// its terms exceed `memory_cap` — a file's reconstruction terms
    /// cannot be split across batches without breaking reconstruction,
    /// so the alternative is to reject oversized files outright. The
    /// caller logs a warning when `current_memory > memory_cap` after
    /// adding. See finding CR2-F23.
    pub fn try_add_file(&mut self, file_hash: [u8; 32], terms: Vec<ReconstructionTerm>) -> bool {
        let file_memory: u64 = terms.iter().map(|t| t.length).sum();

        if self.current_memory + file_memory > self.memory_cap && !self.file_terms.is_empty() {
            return false;
        }

        self.current_memory += file_memory;
        if self.current_memory > self.memory_cap {
            tracing::warn!(
                file_hash = %crab_types::pointer::hex_encode(&file_hash),
                file_memory,
                memory_cap = self.memory_cap,
                "single-file terms exceed smudge batch memory cap; processing in isolated batch"
            );
        }
        self.file_terms.insert(file_hash, terms);
        true
    }

    /// Resolve the batch: group by xorb, coalesce ranges, produce a
    /// coalesced fetch plan.
    ///
    /// The coalesced plan minimizes Range GET requests by merging nearby
    /// ranges within the same xorb. Two ranges are coalesced if the gap
    /// between them is ≤ `COALESCE_GAP` chunks (estimated at 128 KiB each).
    pub fn resolve(&self) -> Vec<CoalescedRange> {
        // Step 1: group all terms by xorb hash.
        let mut by_xorb: HashMap<[u8; 32], Vec<&ReconstructionTerm>> = HashMap::new();
        for terms in self.file_terms.values() {
            for term in terms {
                by_xorb.entry(term.xorb_hash).or_default().push(term);
            }
        }

        // Step 2: for each xorb, sort by offset and coalesce.
        let mut plan = Vec::new();
        for (xorb_hash, mut terms) in by_xorb {
            terms.sort_by_key(|t| t.offset);
            plan.extend(coalesce_terms(xorb_hash, &terms));
        }

        // Step 3: sort the plan to preserve first-file time-to-ready.
        // Ranges needed by the first file in insertion order come first.
        // Since HashMap doesn't preserve insertion order, we sort by the
        // minimum offset within each xorb as a reasonable heuristic.
        plan.sort_by_key(|r| (r.xorb_hash, r.range.start));

        plan
    }

    /// Number of files in the batch.
    pub fn file_count(&self) -> usize {
        self.file_terms.len()
    }

    /// Current estimated memory usage in bytes.
    pub fn current_memory(&self) -> u64 {
        self.current_memory
    }

    /// Split this batch into sub-batches that each fit within the memory cap.
    ///
    /// Files are split at file boundaries — a single file's terms are
    /// never split across sub-batches.
    pub fn split_if_needed(self) -> Vec<SmudgeBatch> {
        if self.current_memory <= self.memory_cap {
            return vec![self];
        }

        let mut batches = Vec::new();
        let mut current = SmudgeBatch::new(self.memory_cap);

        for (file_hash, terms) in self.file_terms {
            if !current.try_add_file(file_hash, terms.clone()) {
                batches.push(current);
                current = SmudgeBatch::new(self.memory_cap);
                // The file that didn't fit starts the new batch.
                current.try_add_file(file_hash, terms);
            }
        }

        if current.file_count() > 0 {
            batches.push(current);
        }

        batches
    }
}

/// Coalesce sorted terms within a single xorb into merged ranges.
///
/// Two adjacent terms are merged if the gap between them is ≤
/// `COALESCE_GAP * ESTIMATED_CHUNK_SIZE` bytes.
fn coalesce_terms(
    xorb_hash: [u8; 32],
    sorted_terms: &[&ReconstructionTerm],
) -> Vec<CoalescedRange> {
    if sorted_terms.is_empty() {
        return Vec::new();
    }

    let max_gap = u64::from(COALESCE_GAP) * ESTIMATED_CHUNK_SIZE;
    let mut ranges: Vec<CoalescedRange> = Vec::new();

    let first = sorted_terms[0];
    let mut current = CoalescedRange {
        xorb_hash,
        range: first.offset..first.offset + first.length,
        terms: vec![CoalescedTerm {
            relative_offset: 0,
            length: first.length,
            chunk_hash: first.chunk_hash,
        }],
    };

    for term in &sorted_terms[1..] {
        let term_start = term.offset;
        let term_end = term.offset + term.length;

        if term_start <= current.range.end + max_gap {
            // Coalesce: extend the current range.
            let relative_offset = term_start - current.range.start;
            if term_end > current.range.end {
                current.range.end = term_end;
            }
            current.terms.push(CoalescedTerm {
                relative_offset,
                length: term.length,
                chunk_hash: term.chunk_hash,
            });
        } else {
            // Gap too large: start a new range.
            ranges.push(current);
            current = CoalescedRange {
                xorb_hash,
                range: term_start..term_end,
                terms: vec![CoalescedTerm {
                    relative_offset: 0,
                    length: term.length,
                    chunk_hash: term.chunk_hash,
                }],
            };
        }
    }

    ranges.push(current);
    ranges
}

/// Compute coalescing metrics: how many requests were saved and bytes saved.
pub fn compute_coalescing_metrics(
    original_term_count: usize,
    coalesced_ranges: &[CoalescedRange],
) -> (u64, u64) {
    let coalesced_count = coalesced_ranges.len();
    let requests_saved = original_term_count.saturating_sub(coalesced_count) as u64;

    // Bytes saved = sum of gap bytes that were fetched as part of coalesced
    // ranges but would not have been fetched in per-term mode.
    let coalesced_total: u64 = coalesced_ranges
        .iter()
        .map(|r| r.range.end - r.range.start)
        .sum();
    let original_total: u64 = coalesced_ranges
        .iter()
        .flat_map(|r| r.terms.iter())
        .map(|t| t.length)
        .sum();

    // The "bytes saved" is the reduction in request overhead, not the gap
    // bytes. We approximate as requests_saved * typical HTTP overhead.
    // For a more accurate metric, we track the difference in total fetch bytes.
    let bytes_saved = original_total.saturating_sub(coalesced_total);

    (requests_saved, bytes_saved)
}

/// Encode a 32-byte hash as lowercase hex.
fn hex_encode(bytes: &[u8; 32]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[cfg(test)]
#[path = "smudge_tests.rs"]
mod tests;
