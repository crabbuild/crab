//! Delta-based file reconstruction for time-travel scenarios.
//!
//! When switching between file versions (e.g., `git checkout` to a different
//! commit), the naive approach reconstructs the target version from scratch
//! by fetching all chunks from object storage. For a 10 GB file where only
//! 45 MB changed, this wastes ~99.6% of the bandwidth.
//!
//! This module exploits crab's CDC (content-defined chunking) architecture
//! to reconstruct a target version by reusing unchanged chunks from a base
//! version that's already available locally. The algorithm:
//!
//! 1. Compare the base and target reconstruction term lists (metadata-only,
//!    zero data transfer) to identify which segments are unchanged vs. new.
//! 2. Copy unchanged segments directly from the base content (local I/O).
//! 3. Fetch only the new/changed segments from object storage.
//!
//! For typical ML workflows (model checkpoint with one layer updated), this
//! reduces reconstruction from minutes to seconds.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use bytes::Bytes;

use crate::cache::ChunkCache;
use crate::core::error::{CrabError, Result};
use crate::git::smudge::{ReconstructionTerm, XorbFetcher};
use crab_xet::xorb::format::MerkleHash;

// ---------------------------------------------------------------------------
// Segment identity — the key used to match segments across versions
// ---------------------------------------------------------------------------

/// Identity of a reconstruction segment: `(xorb_hash, chunk_hash)`.
///
/// Two segments are considered identical when they reference the same xorb
/// range and produce the same chunk hash. This is the same equality
/// semantics used by `crab_diff::chunk_comparator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SegmentId {
    xorb_hash: [u8; 32],
    chunk_hash: [u8; 32],
}

impl SegmentId {
    fn from_term(term: &ReconstructionTerm) -> Self {
        Self {
            xorb_hash: term.xorb_hash,
            chunk_hash: term.chunk_hash,
        }
    }
}

// ---------------------------------------------------------------------------
// DeltaPlan — the result of comparing base and target term lists
// ---------------------------------------------------------------------------

/// A step in the delta reconstruction plan.
#[derive(Debug, Clone)]
enum ReconstructionStep {
    /// Copy bytes from the base content at the given byte range.
    CopyFromBase { offset: u64, length: u64 },
    /// Fetch this term from object storage (or chunk cache).
    FetchNew { term: ReconstructionTerm },
}

/// Plan for reconstructing a target version from a base version.
///
/// Produced by [`plan_delta`], consumed by [`execute_delta`].
#[derive(Debug)]
struct DeltaPlan {
    steps: Vec<ReconstructionStep>,
    /// Total bytes in the target file.
    target_size: u64,
    /// Bytes reused from the base (local copy, no network).
    reused_bytes: u64,
    /// Bytes that must be fetched from object storage.
    fetch_bytes: u64,
    /// Number of segments reused from base.
    reused_segments: u32,
    /// Number of segments that need fetching.
    fetch_segments: u32,
}

/// Build a delta reconstruction plan by comparing base and target term lists.
///
/// Builds a lookup table from the base terms (segment identity → byte offset),
/// then walks the target terms. For each target segment, if a matching base
/// segment exists, emit a `CopyFromBase` step; otherwise emit `FetchNew`.
///
/// Runs in O(base_len + target_len) time and O(base_len) space.
fn plan_delta(base_terms: &[ReconstructionTerm], target_terms: &[ReconstructionTerm]) -> DeltaPlan {
    // Build index: segment identity → (byte_offset, length) in the base content.
    // When the same segment appears multiple times, we keep the first occurrence.
    let mut base_index: HashMap<SegmentId, (u64, u64)> = HashMap::with_capacity(base_terms.len());
    let mut base_offset: u64 = 0;
    for term in base_terms {
        let id = SegmentId::from_term(term);
        base_index.entry(id).or_insert((base_offset, term.length));
        base_offset += term.length;
    }

    let mut steps = Vec::with_capacity(target_terms.len());
    let mut reused_bytes: u64 = 0;
    let mut fetch_bytes: u64 = 0;
    let mut reused_segments: u32 = 0;
    let mut fetch_segments: u32 = 0;

    for term in target_terms {
        let id = SegmentId::from_term(term);
        if let Some(&(offset, length)) = base_index.get(&id) {
            steps.push(ReconstructionStep::CopyFromBase { offset, length });
            reused_bytes += length;
            reused_segments += 1;
        } else {
            steps.push(ReconstructionStep::FetchNew { term: term.clone() });
            fetch_bytes += term.length;
            fetch_segments += 1;
        }
    }

    let target_size = reused_bytes + fetch_bytes;

    DeltaPlan {
        steps,
        target_size,
        reused_bytes,
        fetch_bytes,
        reused_segments,
        fetch_segments,
    }
}

// ---------------------------------------------------------------------------
// Execution — run the plan against base content + xorb fetcher
// ---------------------------------------------------------------------------

/// Execute a delta plan, producing the target file content.
///
/// `base_content` is the fully materialized base version (e.g., the file
/// currently on disk). For `CopyFromBase` steps, bytes are copied directly
/// from this buffer. For `FetchNew` steps, chunks are fetched via the
/// `xorb_fetcher` (with chunk cache as a first-level lookup).
fn execute_delta(
    plan: &DeltaPlan,
    base_content: &[u8],
    xorb_fetcher: &dyn XorbFetcher,
    chunk_cache: Option<&ChunkCache>,
) -> Result<Vec<u8>> {
    let mut output = Vec::with_capacity(plan.target_size as usize);

    for step in &plan.steps {
        match step {
            ReconstructionStep::CopyFromBase { offset, length } => {
                let start = *offset as usize;
                let end = start + *length as usize;
                if end > base_content.len() {
                    return Err(CrabError::Internal(format!(
                        "delta copy out of bounds: offset={offset}, length={length}, \
                         base_len={}",
                        base_content.len()
                    )));
                }
                output.extend_from_slice(&base_content[start..end]);
            }
            ReconstructionStep::FetchNew { term } => {
                let chunk_data = fetch_chunk(term, xorb_fetcher, chunk_cache)?;
                output.extend_from_slice(&chunk_data);
            }
        }
    }

    Ok(output)
}

/// Fetch a single chunk, checking the cache first.
///
/// On cache miss, fetches from the xorb via Range GET, verifies the blake3
/// hash, and stores the result in the cache for future reuse.
fn fetch_chunk(
    term: &ReconstructionTerm,
    xorb_fetcher: &dyn XorbFetcher,
    chunk_cache: Option<&ChunkCache>,
) -> Result<Vec<u8>> {
    let chunk_hash = MerkleHash::from_slice(&term.chunk_hash).ok();

    // Check chunk cache first.
    if let (Some(cache), Some(hash)) = (chunk_cache, &chunk_hash)
        && let Some(cached) = cache.get(hash)
    {
        return Ok(cached.to_vec());
    }

    // Cache miss — fetch from object storage.
    let range: Range<u64> = term.offset..term.offset + term.length;
    let chunk_data = xorb_fetcher.fetch_range(&term.xorb_hash, range)?;

    // Per-chunk blake3 verification.
    let actual_hash = *blake3::hash(&chunk_data).as_bytes();
    if actual_hash != term.chunk_hash {
        return Err(CrabError::HashMismatch {
            requested: hex_encode(&term.chunk_hash),
            actual: hex_encode(&actual_hash),
        });
    }

    // Store in cache for reuse.
    if let (Some(cache), Some(hash)) = (chunk_cache, chunk_hash) {
        cache.put(hash, Bytes::from(chunk_data.clone()));
    }

    Ok(chunk_data)
}

/// Encode a 32-byte hash as lowercase hex.
fn hex_encode(bytes: &[u8; 32]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Result of a delta reconstruction, including the content and metrics.
#[derive(Debug)]
pub struct DeltaResult {
    /// The fully reconstructed target file content.
    pub content: Vec<u8>,
    /// Bytes reused from the base version (zero network I/O).
    pub reused_bytes: u64,
    /// Bytes fetched from object storage.
    pub fetched_bytes: u64,
    /// Number of segments reused from base.
    pub reused_segments: u32,
    /// Number of segments fetched from storage.
    pub fetched_segments: u32,
}

/// Reconstruct a target file version by reusing unchanged chunks from a
/// base version.
///
/// This is the primary entry point for delta-based reconstruction. Given:
/// - `base_terms`: reconstruction terms for the version we already have
/// - `base_content`: the fully materialized base file (bytes on disk)
/// - `target_terms`: reconstruction terms for the version we want
/// - `xorb_fetcher`: fetches byte ranges from xorbs on object storage
/// - `chunk_cache`: optional shared chunk cache
///
/// Returns the reconstructed target content along with transfer metrics.
///
/// When the base and target share most chunks (typical for consecutive
/// versions of large files), this avoids fetching the shared chunks
/// entirely — only the delta is transferred.
///
/// # Errors
///
/// Returns `CrabError::HashMismatch` if any fetched chunk fails blake3
/// verification. Returns `CrabError::Internal` if the base content is
/// shorter than expected by the reconstruction terms.
pub fn reconstruct_from_delta(
    base_terms: &[ReconstructionTerm],
    base_content: &[u8],
    target_terms: &[ReconstructionTerm],
    xorb_fetcher: &dyn XorbFetcher,
    chunk_cache: Option<&Arc<ChunkCache>>,
) -> Result<DeltaResult> {
    let plan = plan_delta(base_terms, target_terms);

    tracing::debug!(
        reused_segments = plan.reused_segments,
        fetch_segments = plan.fetch_segments,
        reused_bytes = plan.reused_bytes,
        fetch_bytes = plan.fetch_bytes,
        target_size = plan.target_size,
        "delta reconstruction plan"
    );

    let cache_ref = chunk_cache.map(std::convert::AsRef::as_ref);
    let content = execute_delta(&plan, base_content, xorb_fetcher, cache_ref)?;

    Ok(DeltaResult {
        content,
        reused_bytes: plan.reused_bytes,
        fetched_bytes: plan.fetch_bytes,
        reused_segments: plan.reused_segments,
        fetched_segments: plan.fetch_segments,
    })
}

/// Check whether delta reconstruction is worthwhile for the given term lists.
///
/// Returns the fraction of target segments that can be reused from the base
/// (0.0 = no overlap, 1.0 = identical). Callers can use this to decide
/// whether to take the delta path or fall back to full reconstruction.
///
/// This is a metadata-only check — no data is fetched.
pub fn estimate_reuse_ratio(
    base_terms: &[ReconstructionTerm],
    target_terms: &[ReconstructionTerm],
) -> f64 {
    if target_terms.is_empty() {
        return 0.0;
    }

    let base_set: std::collections::HashSet<SegmentId> =
        base_terms.iter().map(SegmentId::from_term).collect();

    let reusable = target_terms
        .iter()
        .filter(|t| base_set.contains(&SegmentId::from_term(t)))
        .count();

    reusable as f64 / target_terms.len() as f64
}

#[cfg(test)]
#[path = "delta_reconstruct_tests.rs"]
mod tests;
