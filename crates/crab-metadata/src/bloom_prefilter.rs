//! Shared bloom pre-filter for shard fetches.
//!
//! When a canonical v1 shard has a bloom trailer, a small Range GET on the tail
//! (≤ 4 KiB) can prove whether a file or chunk hash is definitely absent
//! before the full shard body is pulled over the wire. Both the push-path
//! shard synchronizer and the hydrate-path shard resolution use this to
//! cut unnecessary shard downloads.
//!
//! The trailer layout is identical to the one written by Crab's shard writer:
//!
//! ```text
//!   ... xet shard body ...
//!   [bloom section: variable, encoded by ShardBloom::encode]
//!   [bloom_offset: u64 LE]     ← start of bloom section
//!   [magic: "SH01" (4 bytes)]  ← last 4 bytes of object
//! ```
//!
//! The pre-filter is strictly advisory: on any I/O or parse failure we
//! return [`BloomCheck::NoBloom`] (or an error the caller falls back on)
//! so a transient network blip never masks a real shard.

use object_store::path::Path;

use crate::error::{MetadataError, Result};
use crab_storage::Store;
use crab_xet::shard_bloom::ShardBloom;
use crab_xet::shard_parse::MAX_SHARD_SIZE_BYTES;
use crab_xet::xorb::format::MerkleHash;

/// Size of the canonical v1 bloom trailer.
pub(crate) const SHARD_V1_TRAILER_SIZE: u64 = 12;

/// Magic bytes at the end of a canonical v1 shard bloom trailer.
pub(crate) const SHARD_V1_MAGIC: &[u8; 4] = b"SH01";

/// Maximum size of the bloom section we're willing to pull via Range GET.
///
/// The design bounds the bloom pre-filter at ≤ 4 KiB so a small Range
/// GET stays within a single round-trip's worth of TCP window. When a
/// shard's bloom section exceeds this budget (very large file sets), we
/// fall back to a full shard download — the pre-filter's goal is latency
/// reduction, not correctness, so skipping it is always safe.
const MAX_BLOOM_RANGE_BYTES: u64 = 4 * 1024;

/// Outcome of a bloom pre-filter check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BloomCheck {
    /// The bloom proves the queried hash is not in this shard. Callers
    /// should treat this as a negative answer: for the push path, the
    /// shard can be skipped; for the hydrate path, the file-index entry
    /// is stale or the shard is the wrong shard for this file.
    DefinitelyAbsent,
    /// The bloom reports a possible hit. The caller must download the
    /// full shard to determine presence authoritatively.
    PossiblyPresent,
    /// No bloom is available or usable: the v1 shard has no trailer, the trailer
    /// is too small to parse, or the bloom section exceeds the 4 KiB
    /// Range GET budget. Callers should proceed with a full download.
    NoBloom,
}

/// Check a shard's bloom against a single file hash.
///
/// Returns [`BloomCheck::DefinitelyAbsent`] only when the shard carries
/// a canonical v1 bloom and the bloom definitively excludes `file_hash`. Every
/// other outcome (plain shard, oversized bloom, unreadable trailer, bloom
/// says "maybe") resolves to [`BloomCheck::PossiblyPresent`] or
/// [`BloomCheck::NoBloom`] so the caller falls back to a full shard
/// download.
///
/// # Errors
///
/// Propagates I/O errors from [`Store::head`] and [`Store::range_get`]
/// so the caller can decide whether to retry or fall back. Parse errors
/// on an apparently-present trailer are surfaced as
/// [`MetadataError::CorruptObject`].
pub async fn check_shard_file_bloom(
    store: &Store,
    shard_path: &Path,
    file_hash: &MerkleHash,
) -> Result<BloomCheck> {
    let bloom = match load_bloom_if_any(store, shard_path).await? {
        Some(b) => b,
        None => return Ok(BloomCheck::NoBloom),
    };
    if bloom.maybe_contains_file(file_hash) {
        Ok(BloomCheck::PossiblyPresent)
    } else {
        Ok(BloomCheck::DefinitelyAbsent)
    }
}

/// Check whether a shard may contain any file hash in a caller-owned set.
pub async fn check_shard_file_bloom_any(
    store: &Store,
    shard_path: &Path,
    file_hashes: &std::collections::HashSet<MerkleHash>,
) -> Result<BloomCheck> {
    let bloom = match load_bloom_if_any(store, shard_path).await? {
        Some(bloom) => bloom,
        None => return Ok(BloomCheck::NoBloom),
    };
    if file_hashes
        .iter()
        .any(|file_hash| bloom.maybe_contains_file(file_hash))
    {
        Ok(BloomCheck::PossiblyPresent)
    } else {
        Ok(BloomCheck::DefinitelyAbsent)
    }
}

/// Check a shard's bloom against a set of chunk hashes.
///
/// Returns [`BloomCheck::DefinitelyAbsent`] only when none of the chunk
/// hashes are reported as possibly present. If any chunk hash might be
/// in the shard, returns [`BloomCheck::PossiblyPresent`].
///
/// # Errors
///
/// Same semantics as [`check_shard_file_bloom`].
pub async fn check_shard_chunk_bloom(
    store: &Store,
    shard_path: &Path,
    chunk_hashes: &std::collections::HashSet<MerkleHash>,
) -> Result<BloomCheck> {
    let bloom = match load_bloom_if_any(store, shard_path).await? {
        Some(b) => b,
        None => return Ok(BloomCheck::NoBloom),
    };
    for hash in chunk_hashes {
        if bloom.maybe_contains_chunk(hash) {
            return Ok(BloomCheck::PossiblyPresent);
        }
    }
    Ok(BloomCheck::DefinitelyAbsent)
}

/// Fetch and decode a shard's bloom section when one exists and fits in
/// the Range GET budget. Returns `Ok(None)` for v1 shards without a bloom,
/// shards too small for a trailer, and shards whose bloom exceeds
/// [`MAX_BLOOM_RANGE_BYTES`].
async fn load_bloom_if_any(store: &Store, shard_path: &Path) -> Result<Option<ShardBloom>> {
    let meta = store.head(shard_path).await?;
    let shard_size = meta.size;

    if shard_size > MAX_SHARD_SIZE_BYTES as u64 {
        return Err(MetadataError::CorruptObject {
            path: shard_path.to_string(),
            reason: format!(
                "shard is {shard_size} bytes; format limit is {MAX_SHARD_SIZE_BYTES} bytes"
            ),
        });
    }

    if shard_size < SHARD_V1_TRAILER_SIZE {
        return Ok(None);
    }

    let trailer_start = shard_size - SHARD_V1_TRAILER_SIZE;
    let trailer = store
        .range_get(shard_path, trailer_start..shard_size)
        .await?;

    if trailer.len() < SHARD_V1_TRAILER_SIZE as usize {
        return Ok(None);
    }

    if &trailer[8..12] != SHARD_V1_MAGIC {
        // Canonical v1 shard without a bloom.
        return Ok(None);
    }

    let bloom_offset =
        u64::from_le_bytes(
            trailer[0..8]
                .try_into()
                .map_err(|_| MetadataError::CorruptObject {
                    path: shard_path.to_string(),
                    reason: "bad bloom_offset bytes in trailer".to_owned(),
                })?,
        );

    if bloom_offset >= trailer_start {
        return Err(MetadataError::CorruptObject {
            path: shard_path.to_string(),
            reason: "bloom_offset past bloom data".to_owned(),
        });
    }

    let bloom_bytes_len = trailer_start - bloom_offset;
    if bloom_bytes_len > MAX_BLOOM_RANGE_BYTES {
        // Bloom section is larger than the Range GET budget; fall back
        // to a full shard download. This keeps the pre-filter a cheap
        // tail-read rather than a partial body fetch.
        tracing::debug!(
            shard = %shard_path,
            bloom_bytes = bloom_bytes_len,
            cap = MAX_BLOOM_RANGE_BYTES,
            "shard bloom exceeds range-get budget, skipping pre-filter",
        );
        return Ok(None);
    }

    let bloom_bytes = store
        .range_get(shard_path, bloom_offset..trailer_start)
        .await?;
    let bloom = ShardBloom::decode(&bloom_bytes)?;
    Ok(Some(bloom))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
#[path = "bloom_prefilter_tests.rs"]
mod tests;
