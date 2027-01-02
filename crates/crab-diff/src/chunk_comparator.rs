//! Chunk comparison: LCS-based segment diff producing ChunkDiffReport.

use crab_xet::shard::FileDataSequenceEntry;

use crate::ordered_match::{LCS_SEGMENT_CEILING, TieBreak, exact_matches, greedy_ordered_matches};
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

    let mut old_status = vec![SegmentStatus::Removed; old_terms.len()];
    let mut new_status = vec![SegmentStatus::Added; new_terms.len()];
    if old_terms.len() + new_terms.len() <= LCS_SEGMENT_CEILING {
        // Old terms are columns so a tie skips the old occurrence first.
        for (new_idx, old_idx) in
            exact_matches(new_terms, old_terms, segment_key, TieBreak::Diagonal)
        {
            old_status[old_idx] = SegmentStatus::Unchanged;
            new_status[new_idx] = SegmentStatus::Unchanged;
        }
    } else if !old_terms.is_empty() && !new_terms.is_empty() {
        tracing::debug!(
            path,
            old = old_terms.len(),
            new = new_terms.len(),
            threshold = LCS_SEGMENT_CEILING,
            "using ordered greedy segment classification for large file"
        );
        for (old_idx, new_idx) in greedy_ordered_matches(old_terms, new_terms, segment_key) {
            old_status[old_idx] = SegmentStatus::Unchanged;
            new_status[new_idx] = SegmentStatus::Unchanged;
        }
    }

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

    let segment_details = build_segment_details(
        old_terms,
        &old_status,
        new_terms,
        &new_status,
        added_segments,
    );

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
    added_segments: u32,
) -> Vec<SegmentDiff> {
    let mut details = Vec::with_capacity(old_terms.len() + added_segments as usize);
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
            // Matched terms have equal hashes even when their byte counts differ.
            let hash = old_e.xorb_hash.to_string();
            details.push(SegmentDiff {
                index: new_idx as u32,
                status: SegmentStatus::Unchanged,
                old_xorb_hash: Some(hash.clone()),
                new_xorb_hash: Some(hash),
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
