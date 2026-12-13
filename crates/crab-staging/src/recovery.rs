//! Crash recovery for the segment-based staging area.
//!
//! Called from `StagingArea::open`. Handles sealed-segment integrity
//! verification, torn-tail truncation on the current segment, and
//! orphan temp cleanup.

use std::fs;
use std::path::Path;

use tracing::debug;

use crate::error::{Result, StagingError};

use super::index::Index;

/// Information about a recovered current segment, if one existed.
#[derive(Debug)]
pub struct RecoveredSegment {
    /// The segment id of the recovered current segment.
    pub segment_id: u64,
    /// The write offset after truncation (byte position for next append).
    pub write_offset: u64,
}

/// Run crash recovery on the staging area.
///
/// For each segment in the index:
/// - Sealed segments: verify the on-disk file size is at least the
///   recorded `size_bytes`, returning `StagingCorrupt` on mismatch.
/// - Unsealed (current) segment: recover to the shorter of the recorded
///   committed boundary and actual file length, fsync when truncated, and
///   delete pending rows that no longer fit.
///
/// Finally, removes orphan temporary and unindexed sealed segment bodies.
///
/// Returns `Some(RecoveredSegment)` if an existing current segment was
/// found and recovered, or `None` if no current segment existed (fresh
/// staging or all segments were sealed).
///
/// # Errors
///
/// Returns [`StagingError::StagingCorrupt`] if a sealed segment is
/// missing or undersized, or [`StagingError::Io`] on filesystem failure.
pub fn recover(root: &Path, index: &Index) -> Result<Option<RecoveredSegment>> {
    let segments_dir = root.join("segments");
    let segments = index.all_segments()?;

    let mut recovered = None;

    for (segment_id, sealed_at, size_bytes) in &segments {
        if sealed_at.is_some() {
            verify_sealed_segment(&segments_dir, *segment_id, *size_bytes)?;
        } else {
            let write_offset = truncate_current_segment(&segments_dir, *segment_id, index)?;
            recovered = Some(RecoveredSegment {
                segment_id: *segment_id,
                write_offset,
            });
        }
    }

    cleanup_orphan_temps(&segments_dir)?;
    cleanup_orphan_segments(&segments_dir, index)?;

    debug!("crash recovery complete");
    Ok(recovered)
}

/// Verify a sealed segment file exists and has at least the recorded size.
fn verify_sealed_segment(
    segments_dir: &Path,
    segment_id: u64,
    expected_min_size: u64,
) -> Result<()> {
    let path = segments_dir.join(format!("{segment_id:016x}.seg"));
    let meta = fs::metadata(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            StagingError::StagingCorrupt(format!(
                "sealed segment {segment_id:016x}.seg missing: {e}"
            ))
        } else {
            StagingError::Io(e)
        }
    })?;

    if meta.len() < expected_min_size {
        return Err(StagingError::StagingCorrupt(format!(
            "sealed segment {segment_id:016x}.seg is {} bytes, expected at least {expected_min_size}",
            meta.len()
        )));
    }

    debug!(
        segment_id,
        file_size = meta.len(),
        expected_min = expected_min_size,
        "sealed segment verified"
    );
    Ok(())
}

/// Truncate the current segment to the recovered byte boundary and fsync.
///
/// Returns the write offset after truncation (the byte position for the
/// next append).
fn truncate_current_segment(segments_dir: &Path, segment_id: u64, index: &Index) -> Result<u64> {
    let path = segments_dir.join("current.seg");

    let recorded_offset = index.max_committed_offset(segment_id)?;
    let promoted_offset = index.max_promoted_chunk_offset(segment_id)?;

    // Only confirmed absence permits discarding pending locators. Lookup errors
    // do not prove bytes are missing and must leave the durable boundary intact.
    let file_size = match fs::metadata(&path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if promoted_offset > 0 {
                return Err(StagingError::StagingCorrupt(format!(
                    "current segment {segment_id:016x}.seg missing but promoted chunks require {promoted_offset} bytes"
                )));
            }
            index.delete_pending_beyond_offset(segment_id, 0)?;
            index.flush_pending(segment_id, 0)?;
            debug!(segment_id, "no current.seg to recover");
            return Ok(0);
        }
        Err(error) => return Err(error.into()),
    };
    if file_size < promoted_offset {
        return Err(StagingError::StagingCorrupt(format!(
            "current segment {segment_id:016x}.seg is {file_size} bytes, but promoted chunks require {promoted_offset}"
        )));
    }

    let recorded_boundary = recorded_offset.min(file_size);
    let pending_offset = index.max_recoverable_pending_offset(segment_id, recorded_boundary)?;
    let recovered_offset = promoted_offset.max(pending_offset);
    let file = fs::OpenOptions::new().write(true).open(&path)?;

    if file_size > recovered_offset {
        file.set_len(recovered_offset)?;
        file.sync_data()?;
    }

    // Discard pending rows whose full framed record crosses the recovered
    // boundary. Rows that start before the boundary but end after it are
    // incomplete and must not survive recovery.
    index.delete_pending_beyond_offset(segment_id, recovered_offset)?;
    // Keep SQLite's durable boundary in lockstep with the recovered file
    // length so future recovery and abandoned-segment cleanup do not reason
    // from a stale pre-crash size.
    index.flush_pending(segment_id, recovered_offset)?;

    debug!(
        segment_id,
        recorded_offset, file_size, pending_offset, recovered_offset, "current segment recovered"
    );
    Ok(recovered_offset)
}

/// Remove orphan `current.seg.tmp` files from the segments directory.
fn cleanup_orphan_temps(segments_dir: &Path) -> Result<()> {
    let tmp_path = segments_dir.join("current.seg.tmp");
    match fs::remove_file(&tmp_path) {
        Ok(()) => {
            debug!("removed orphan current.seg.tmp");
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn cleanup_orphan_segments(segments_dir: &Path, index: &Index) -> Result<()> {
    let owned = index
        .all_segments()?
        .into_iter()
        .map(|(id, _, _)| id)
        .collect::<std::collections::HashSet<_>>();
    let mut removed = false;
    // Compaction can crash after installing a body but before its SQL commit,
    // or after transferring ownership but before unlink. Under the exclusive
    // open lock, unnamed-by-index sealed bodies cannot belong to a writer.
    for entry in fs::read_dir(segments_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(identity) = name.strip_suffix(".seg").filter(|identity| {
            identity.len() == 16 && identity.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) else {
            continue;
        };
        let Ok(id) = u64::from_str_radix(identity, 16) else {
            continue;
        };
        if !owned.contains(&id) {
            if index.segment_has_payloads(id)? {
                return Err(StagingError::StagingCorrupt(format!(
                    "payload inventory references unregistered segment {id:016x}"
                )));
            }
            fs::remove_file(entry.path())?;
            removed = true;
        }
    }
    if removed {
        fs::File::open(segments_dir)?.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
