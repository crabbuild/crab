//! Chunk comparison: LCS-based segment diff producing ChunkDiffReport.

use crab_xet::shard::FileDataSequenceEntry;

use crate::ordered_match::greedy_ordered_matches;
use crate::types::{ChunkDiffReport, FileStatus, SegmentDiff, SegmentStatus};

/// Key used for segment equality: `(xorb_hash, chunk_index_start, chunk_index_end)`.
/// `unpacked_segment_bytes` and `xorb_flags` are excluded from equality.
type SegmentKey = ([u64; 4], u32, u32);

fn segment_key(entry: &FileDataSequenceEntry) -> SegmentKey {
    (
        *entry.xorb_hash,
        entry.chunk_index_start,
        entry.chunk_index_end,
    )
}

/// Compute the LCS length table for two segment lists.
/// `dp[i][j]` = length of LCS of `old[..i]` and `new[..j]`.
fn lcs_table(old: &[FileDataSequenceEntry], new: &[FileDataSequenceEntry]) -> Vec<Vec<u32>> {
    let m = old.len();
    let n = new.len();
    let mut dp = vec![vec![0u32; n + 1]; m + 1];
    for i in 1..=m {
        for j in 1..=n {
            dp[i][j] = if segment_key(&old[i - 1]) == segment_key(&new[j - 1]) {
                dp[i - 1][j - 1] + 1
            } else {
                dp[i - 1][j].max(dp[i][j - 1])
            };
        }
    }
    dp
}

// The exact table peaks near 64 MiB when both lists have 4,096 entries.
// Larger inputs use ordered greedy matching to keep memory linear.
const LCS_SEGMENT_CEILING: usize = 8_192;

/// Backtrace the LCS table to classify each segment.
/// Returns `(old_status, new_status)` where each element is either
/// `Unchanged` or `Removed`/`Added` respectively.
fn classify_segments(
    old: &[FileDataSequenceEntry],
    new: &[FileDataSequenceEntry],
    dp: &[Vec<u32>],
) -> (Vec<SegmentStatus>, Vec<SegmentStatus>) {
    let m = old.len();
    let n = new.len();
    let mut old_status = vec![SegmentStatus::Removed; m];
    let mut new_status = vec![SegmentStatus::Added; n];

    let mut i = m;
    let mut j = n;
    while i > 0 && j > 0 {
        if segment_key(&old[i - 1]) == segment_key(&new[j - 1]) {
            old_status[i - 1] = SegmentStatus::Unchanged;
            new_status[j - 1] = SegmentStatus::Unchanged;
            i -= 1;
            j -= 1;
        } else if dp[i - 1][j] >= dp[i][j - 1] {
            i -= 1;
        } else {
            j -= 1;
        }
    }

    (old_status, new_status)
}

/// Compare two reconstruction term lists and produce a diff report.
///
/// Uses exact LCS up to 8,192 combined terms, then linear-space ordered greedy
/// matching. Large-input matching preserves occurrences but may miss reuse.
/// Two entries are "equal" when `(xorb_hash, chunk_index_start, chunk_index_end)` match.
pub fn compare_terms(
    path: &str,
    old_terms: &[FileDataSequenceEntry],
    new_terms: &[FileDataSequenceEntry],
    old_size: u64,
    new_size: u64,
) -> ChunkDiffReport {
    let (status, old_size, new_size) = match (old_terms.is_empty(), new_terms.is_empty()) {
        (true, false) => (FileStatus::Added, 0, new_size),
        (false, true) => (FileStatus::Deleted, old_size, 0),
        _ => (FileStatus::Modified, old_size, new_size),
    };

    let (old_status, new_status) = if old_terms.is_empty() || new_terms.is_empty() {
        (
            vec![SegmentStatus::Removed; old_terms.len()],
            vec![SegmentStatus::Added; new_terms.len()],
        )
    } else if old_terms.len() + new_terms.len() > LCS_SEGMENT_CEILING {
        tracing::debug!(
            path,
            old = old_terms.len(),
            new = new_terms.len(),
            threshold = LCS_SEGMENT_CEILING,
            "using ordered greedy segment classification for large file"
        );
        let mut old_status = vec![SegmentStatus::Removed; old_terms.len()];
        let mut new_status = vec![SegmentStatus::Added; new_terms.len()];
        for (old_idx, new_idx) in greedy_ordered_matches(old_terms, new_terms, segment_key) {
            old_status[old_idx] = SegmentStatus::Unchanged;
            new_status[new_idx] = SegmentStatus::Unchanged;
        }
        (old_status, new_status)
    } else {
        let dp = lcs_table(old_terms, new_terms);
        classify_segments(old_terms, new_terms, &dp)
    };

    let mut unchanged_bytes: u64 = 0;
    let mut removed_bytes: u64 = 0;
    let mut added_bytes: u64 = 0;
    let mut unchanged_segments: u32 = 0;
    let mut removed_segments: u32 = 0;
    let mut added_segments: u32 = 0;

    for (entry, status) in old_terms.iter().zip(old_status.iter()) {
        let bytes = u64::from(entry.unpacked_segment_bytes);
        match status {
            SegmentStatus::Unchanged => {
                unchanged_bytes += bytes;
                unchanged_segments += 1;
            }
            SegmentStatus::Removed => {
                removed_bytes += bytes;
                removed_segments += 1;
            }
            SegmentStatus::Added => unreachable!(),
        }
    }

    for (entry, status) in new_terms.iter().zip(new_status.iter()) {
        let bytes = u64::from(entry.unpacked_segment_bytes);
        match status {
            SegmentStatus::Added => {
                added_bytes += bytes;
                added_segments += 1;
            }
            SegmentStatus::Unchanged => {
                // Already counted from old side.
            }
            SegmentStatus::Removed => unreachable!(),
        }
    }

    let delta_bytes = added_bytes;
    let dedup_ratio = compute_dedup_ratio(unchanged_bytes, old_size, new_size);

    // Added/deleted reports describe the whole file through status and byte
    // totals; changed ranges are the existing modified-file report contract.
    let changed_byte_ranges = if status == FileStatus::Modified {
        compute_changed_byte_ranges(new_terms, &new_status)
    } else {
        Vec::new()
    };

    let segment_details = build_segment_details(old_terms, &old_status, new_terms, &new_status);

    ChunkDiffReport {
        path: path.to_owned(),
        status,
        old_size,
        new_size,
        unchanged_segments,
        unchanged_bytes,
        removed_segments,
        removed_bytes,
        added_segments,
        added_bytes,
        delta_bytes,
        dedup_ratio,
        changed_byte_ranges,
        segment_details,
        annotations: Vec::new(),
        chunk_metrics: None,
    }
}

fn compute_dedup_ratio(unchanged_bytes: u64, old_size: u64, new_size: u64) -> f64 {
    let max_size = old_size.max(new_size);
    if max_size == 0 {
        return 0.0;
    }
    unchanged_bytes as f64 / max_size as f64
}

/// Compute changed byte ranges from segment positions in the new file.
/// Walks through new-side segments, accumulating byte offsets. Contiguous
/// changed (Added) regions are merged into `(offset, length)` pairs.
fn compute_changed_byte_ranges(
    new_terms: &[FileDataSequenceEntry],
    new_status: &[SegmentStatus],
) -> Vec<(u64, u64)> {
    let mut ranges = Vec::new();
    let mut offset: u64 = 0;
    let mut current_start: Option<u64> = None;
    let mut current_len: u64 = 0;

    for (entry, status) in new_terms.iter().zip(new_status.iter()) {
        let bytes = u64::from(entry.unpacked_segment_bytes);
        match status {
            SegmentStatus::Added => {
                if current_start.is_none() {
                    current_start = Some(offset);
                    current_len = 0;
                }
                current_len += bytes;
            }
            SegmentStatus::Unchanged => {
                if let Some(start) = current_start.take() {
                    ranges.push((start, current_len));
                    current_len = 0;
                }
            }
            SegmentStatus::Removed => unreachable!(),
        }
        offset += bytes;
    }

    // Flush trailing changed region.
    if let Some(start) = current_start {
        ranges.push((start, current_len));
    }

    ranges
}

/// Build per-segment detail records for verbose output.
fn build_segment_details(
    old_terms: &[FileDataSequenceEntry],
    old_status: &[SegmentStatus],
    new_terms: &[FileDataSequenceEntry],
    new_status: &[SegmentStatus],
) -> Vec<SegmentDiff> {
    let mut details = Vec::new();
    let mut old_idx = 0;
    let mut new_idx = 0;

    // Interleave old and new segments in order, pairing unchanged segments.
    while old_idx < old_terms.len() || new_idx < new_terms.len() {
        // Emit removed segments from old side.
        if old_idx < old_terms.len() && old_status[old_idx] == SegmentStatus::Removed {
            let e = &old_terms[old_idx];
            details.push(SegmentDiff {
                index: old_idx as u32,
                status: SegmentStatus::Removed,
                old_xorb_hash: Some(e.xorb_hash.to_string()),
                new_xorb_hash: None,
                old_chunk_range: Some((e.chunk_index_start, e.chunk_index_end)),
                new_chunk_range: None,
                bytes: u64::from(e.unpacked_segment_bytes),
            });
            old_idx += 1;
            continue;
        }

        // Emit added segments from new side.
        if new_idx < new_terms.len() && new_status[new_idx] == SegmentStatus::Added {
            let e = &new_terms[new_idx];
            details.push(SegmentDiff {
                index: new_idx as u32,
                status: SegmentStatus::Added,
                old_xorb_hash: None,
                new_xorb_hash: Some(e.xorb_hash.to_string()),
                old_chunk_range: None,
                new_chunk_range: Some((e.chunk_index_start, e.chunk_index_end)),
                bytes: u64::from(e.unpacked_segment_bytes),
            });
            new_idx += 1;
            continue;
        }

        // Both are unchanged — emit as unchanged and advance both.
        if old_idx < old_terms.len() && new_idx < new_terms.len() {
            let old_e = &old_terms[old_idx];
            let new_e = &new_terms[new_idx];
            details.push(SegmentDiff {
                index: new_idx as u32,
                status: SegmentStatus::Unchanged,
                old_xorb_hash: Some(old_e.xorb_hash.to_string()),
                new_xorb_hash: Some(new_e.xorb_hash.to_string()),
                old_chunk_range: Some((old_e.chunk_index_start, old_e.chunk_index_end)),
                new_chunk_range: Some((new_e.chunk_index_start, new_e.chunk_index_end)),
                bytes: u64::from(new_e.unpacked_segment_bytes),
            });
            old_idx += 1;
            new_idx += 1;
            continue;
        }

        // Shouldn't reach here, but advance to avoid infinite loop.
        old_idx += 1;
        new_idx += 1;
    }

    details
}

#[cfg(test)]
#[path = "chunk_comparator_tests.rs"]
mod tests;
