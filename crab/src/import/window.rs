//! Window planning for `crab import`.
//!
//! The assemble stage (Task 12) walks a sequence of
//! [`CommitWindow`] records and emits one git commit per window.
//! This module is the pure, I/O-free planner that turns a set of
//! already-enumerated [`ImportEntry`] rows into that sequence.
//!
//! Three entry points cover the three source modes:
//!
//! - [`plan_commit_windows`] — versioned buckets with default
//!   `--window <duration>`. Groups entries into
//!   wall-clock-aligned time buckets.
//! - [`plan_snapshot`] — `--at <rfc3339>` single-commit mode.
//!   Picks the latest version per key whose `last_modified ≤ at`
//!   and drops delete-marker entries.
//! - [`plan_flat_single_commit`] — flat buckets, one commit for
//!   the whole staged set.
//!
//! All three are synchronous `fn`s: unit tests do not need a
//! runtime, and the coordinator (Task 14) is free to call them
//! after the async enumerate pass has filled the journal.
//!
//! # Ordering invariant
//!
//! Within every window the entries are sorted by
//! `(last_modified, relative_path, version_id)` — the same key
//! used in [`Journal::iter_entries_sorted_by_time`] so repeated
//! imports of an unchanged bucket produce byte-identical commits.
//! Requirement I1a calls this out explicitly; the same tuple is
//! the tiebreaker across this module's tests.
//!
//! # Wall-clock alignment
//!
//! For a non-zero `window`, window start/end are snapped to
//! multiples of the window width (e.g. for 1 h:
//! `2025-01-01T00:00:00Z`, `2025-01-01T01:00:00Z`, …). This makes
//! the commit graph deterministic across reruns and independent
//! of when the first version in the bucket landed.
//!
//! [`Journal::iter_entries_sorted_by_time`]: crate::import::Journal::iter_entries_sorted_by_time

use std::time::Duration;

use crate::core::error::{CrabError, Result};
use crate::import::journal::{EntryState, ImportEntry};

/// One commit boundary: a window over the timeline plus the
/// staged entries that fall inside it.
///
/// `window_start` and `window_end` are epoch seconds (UTC).
/// `window_end` is exclusive for multi-entry buckets
/// (`[start, start+window_secs)`), but equals `window_start` when
/// the planner collapses a single instant (e.g. `Duration::ZERO`
/// or `plan_snapshot`). Consumers should treat the pair as a
/// closed-open range when `window_end > window_start` and as a
/// single-instant commit otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitWindow {
    pub window_start: i64,
    pub window_end: i64,
    pub entries: Vec<ImportEntry>,
}

/// Sort key for determinism within a window — matches the
/// invariant from requirement I1a.
fn sort_key(entry: &ImportEntry) -> (i64, &str, &str) {
    (
        entry.last_modified,
        entry.relative_path.as_str(),
        entry.version_id.as_str(),
    )
}

/// Validate a `--since` / `--until` pair up front.
///
/// Returns [`CrabError::ImportInvalidHistoryRange`] when both
/// bounds are present and `since > until`. A single-sided bound
/// (or neither) is always valid.
///
/// The error payload carries the raw epoch seconds as decimal
/// strings — the CLI layer overwrites them with the user's
/// RFC3339 input before surfacing if it wishes.
pub fn validate_history_range(since: Option<i64>, until: Option<i64>) -> Result<()> {
    if let (Some(s), Some(u)) = (since, until)
        && s > u
    {
        return Err(CrabError::ImportInvalidHistoryRange {
            since: s.to_string(),
            until: u.to_string(),
        });
    }
    Ok(())
}

/// Plan one commit per time bucket.
///
/// Versioned-mode entry point. The caller owns any `--since` /
/// `--until` filtering at enumerate time; this function receives
/// the already-filtered set and cares only about grouping and
/// ordering.
///
/// # Arguments
///
/// - `entries` — every staged / delete-marker row the assemble
///   stage plans to honor. Skipped / Failed rows should already
///   be filtered out by the caller.
/// - `window` — bucket width. `Duration::ZERO` means "one commit
///   per distinct `last_modified`"; the resulting windows each
///   contain a single instant (entries with equal timestamps
///   still share that instant).
/// - `max_commits` — hard cap on the number of windows. Exceeding
///   the cap returns [`CrabError::ImportCommitCeilingExceeded`]
///   so the user can widen `--window` and retry.
///
/// # Behavior
///
/// Empty input returns an empty `Vec`. No work to do is not an
/// error — the coordinator short-circuits upstream. Callers that
/// expect at least one commit (e.g. the CLI summary) should check
/// for emptiness themselves.
pub fn plan_commit_windows(
    entries: Vec<ImportEntry>,
    window: Duration,
    max_commits: u32,
) -> Result<Vec<CommitWindow>> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }

    // Sort by the deterministic tiebreaker first so the windowing
    // pass walks entries in monotonic timestamp order.
    let mut sorted = entries;
    sorted.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));

    let window_secs_raw = window.as_secs();

    // `Duration::ZERO` case: collapse runs of equal timestamps
    // into instant-sized windows (one commit per distinct
    // `last_modified`, since entries at the exact same instant
    // are indistinguishable at human time resolution).
    if window_secs_raw == 0 {
        let mut windows: Vec<CommitWindow> = Vec::new();
        let mut bucket: Vec<ImportEntry> = Vec::new();
        let mut bucket_ts: Option<i64> = None;
        for entry in sorted {
            match bucket_ts {
                Some(ts) if ts == entry.last_modified => {
                    bucket.push(entry);
                }
                _ => {
                    if let Some(ts) = bucket_ts.take() {
                        windows.push(CommitWindow {
                            window_start: ts,
                            window_end: ts,
                            entries: std::mem::take(&mut bucket),
                        });
                    }
                    bucket_ts = Some(entry.last_modified);
                    bucket.push(entry);
                }
            }
        }
        if let Some(ts) = bucket_ts {
            windows.push(CommitWindow {
                window_start: ts,
                window_end: ts,
                entries: bucket,
            });
        }
        enforce_commit_ceiling(windows.len(), max_commits)?;
        return Ok(windows);
    }

    // Non-zero window: snap each entry to `floor(ts/width) * width`
    // so boundaries align on wall-clock multiples of the window.
    // We cast to i64 once; widths larger than i64::MAX seconds are
    // not meaningful for this planner (and would be rejected by
    // the CLI layer long before here).
    let window_secs = i64::try_from(window_secs_raw).unwrap_or(i64::MAX);

    let mut windows: Vec<CommitWindow> = Vec::new();
    let mut current_start: Option<i64> = None;
    let mut bucket: Vec<ImportEntry> = Vec::new();

    for entry in sorted {
        let aligned_start = align_down(entry.last_modified, window_secs);
        match current_start {
            Some(start) if start == aligned_start => {
                bucket.push(entry);
            }
            _ => {
                if let Some(start) = current_start.take() {
                    windows.push(CommitWindow {
                        window_start: start,
                        window_end: start.saturating_add(window_secs),
                        entries: std::mem::take(&mut bucket),
                    });
                }
                current_start = Some(aligned_start);
                bucket.push(entry);
            }
        }
    }
    if let Some(start) = current_start {
        windows.push(CommitWindow {
            window_start: start,
            window_end: start.saturating_add(window_secs),
            entries: bucket,
        });
    }

    enforce_commit_ceiling(windows.len(), max_commits)?;
    Ok(windows)
}

/// Single-snapshot plan for `--at <timestamp>`.
///
/// Walks `entries` once, keeping per key the version with the
/// greatest `last_modified ≤ at`. Delete-marker entries that win
/// the per-key contest are dropped (they represent "this key does
/// not exist at `at`"). Non-marker entries are emitted in the
/// same `(last_modified, relative_path, version_id)` order the
/// rest of the planner uses.
///
/// The returned [`CommitWindow`] has both `window_start` and
/// `window_end` set to `at` — a single instant. Assemble writes
/// exactly one commit dated at that timestamp.
///
/// # Errors
///
/// Returns [`CrabError::Internal`] when `entries` is empty
/// after filtering; assemble has nothing to commit. Callers can
/// treat that as an early-exit signal (no import to perform) or
/// an upstream programmer error — the coordinator will never
/// produce an empty staged set in practice.
pub fn plan_snapshot(entries: Vec<ImportEntry>, at: i64) -> Result<CommitWindow> {
    // Pick the latest-per-key version whose timestamp is ≤ `at`.
    // Walk all entries and retain the best candidate per path.
    use std::collections::HashMap;

    let mut best: HashMap<String, ImportEntry> = HashMap::new();
    for entry in entries {
        if entry.last_modified > at {
            continue;
        }
        match best.get(&entry.relative_path) {
            Some(current) if current.last_modified > entry.last_modified => {}
            Some(current)
                if current.last_modified == entry.last_modified
                    && current.version_id.as_str() >= entry.version_id.as_str() =>
            {
                // Stable tiebreak: larger version_id wins, matching
                // the deterministic ordering invariant.
            }
            _ => {
                best.insert(entry.relative_path.clone(), entry);
            }
        }
    }

    // Drop delete markers — `at` observed a deletion for that
    // key, so it simply doesn't exist in the commit.
    let mut kept: Vec<ImportEntry> = best.into_values().filter(|e| !e.is_delete_marker).collect();

    if kept.is_empty() {
        return Err(CrabError::Internal(
            "plan_snapshot: no entries remain after filtering to --at timestamp".into(),
        ));
    }

    kept.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));

    Ok(CommitWindow {
        window_start: at,
        window_end: at,
        entries: kept,
    })
}

/// Flat-mode plan: one commit containing every entry.
///
/// `window_start` holds the oldest `last_modified` in the set and
/// `window_end` the newest, matching the decision in
/// requirements.md open question #12 (use the oldest
/// `last_modified` in the bucket as the commit timestamp so flat
/// imports are honest about when the data landed).
///
/// # Errors
///
/// Returns [`CrabError::Internal`] when `entries` is empty —
/// there is no first commit to assemble. The coordinator rejects
/// empty-after-filtering imports far upstream (I2 refuses with a
/// clear error when nothing matches), so hitting this in the
/// planner is a programmer bug.
pub fn plan_flat_single_commit(entries: Vec<ImportEntry>) -> Result<CommitWindow> {
    if entries.is_empty() {
        return Err(CrabError::Internal(
            "plan_flat_single_commit: no entries to plan".into(),
        ));
    }

    let mut sorted = entries;
    sorted.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));

    // Safe: non-empty by construction.
    let window_start = sorted.first().map_or(0, |e| e.last_modified);
    let window_end = sorted.last().map_or(window_start, |e| e.last_modified);

    Ok(CommitWindow {
        window_start,
        window_end,
        entries: sorted,
    })
}

/// Round `ts` down to the nearest multiple of `width`. Handles
/// negative timestamps (pre-1970) by biasing the division so the
/// result stays ≤ ts — Rust's integer division truncates toward
/// zero, which is not the same as floor division for negatives.
fn align_down(ts: i64, width: i64) -> i64 {
    if width <= 0 {
        return ts;
    }
    if ts >= 0 {
        (ts / width) * width
    } else {
        // e.g. ts = -1, width = 60 → want -60 (the bucket covering
        // [-60, 0)), not 0. Bias by (width - 1) toward negative
        // infinity before dividing, then subtract the bias back.
        let q = (ts - (width - 1)) / width;
        q * width
    }
}

fn enforce_commit_ceiling(planned: usize, ceiling: u32) -> Result<()> {
    let planned_u64 = u64::try_from(planned).unwrap_or(u64::MAX);
    let ceiling_u64 = u64::from(ceiling);
    if planned_u64 > ceiling_u64 {
        return Err(CrabError::ImportCommitCeilingExceeded {
            planned: planned_u64,
            ceiling: ceiling_u64,
        });
    }
    Ok(())
}

/// Build a `Staged` [`ImportEntry`] for tests and for callers
/// that need to hand the planner a synthetic entry. Lives here
/// rather than in `#[cfg(test)]` so downstream modules (the
/// coordinator smoke tests in particular) can reuse it.
#[doc(hidden)]
#[must_use]
pub fn staged_entry(
    relative_path: &str,
    version_id: &str,
    size: u64,
    last_modified: i64,
) -> ImportEntry {
    ImportEntry {
        relative_path: relative_path.into(),
        version_id: version_id.into(),
        size,
        etag: None,
        last_modified,
        is_delete_marker: false,
        state: EntryState::Staged {
            file_hash: [0u8; 32],
        },
    }
}

/// Build a delete-marker [`ImportEntry`] for tests. The entry is
/// recorded as `Staged` with a sentinel file hash so assemble
/// recognizes it as a deletion (Task 9.5 wires the sentinel
/// semantics end-to-end).
#[doc(hidden)]
#[must_use]
pub fn delete_marker_entry(
    relative_path: &str,
    version_id: &str,
    last_modified: i64,
) -> ImportEntry {
    ImportEntry {
        relative_path: relative_path.into(),
        version_id: version_id.into(),
        size: 0,
        etag: None,
        last_modified,
        is_delete_marker: true,
        state: EntryState::Staged {
            file_hash: [0u8; 32],
        },
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]
#[path = "window_tests.rs"]
mod tests;
