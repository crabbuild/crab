//! Enumerate stage for `crab import`.
//!
//! Walks the source bucket (flat or versioned) via the
//! [`VersionedList`] trait, applies the exclude-then-include filter
//! pipeline, classifies entries, and streams them into the resume
//! journal in 1 000-row batches. Downstream stages read from the
//! journal rather than holding the enumeration in memory, so this
//! module only keeps a single batch's worth of rows resident at a
//! time.
//!
//! The caller chooses the dispatch via [`SourceMode`]:
//!
//! - [`SourceMode::Flat`] — `source.enumerate(None, None, cb)`; all
//!   records land with `version_id = ""` and are never delete
//!   markers.
//! - [`SourceMode::Versioned`] — `source.enumerate(since, until, cb)`;
//!   the `since` / `until` bounds are pushed into the backend
//!   where the cloud can do the filtering server-side. A client-
//!   side bounds check runs against every record as a safety net
//!   so records the backend happens to return outside the window
//!   surface as `Skipped(OutsideHistoryWindow)` rather than leaking
//!   into the history plan.
//! - [`SourceMode::SingleSnapshot { at }`] —
//!   `source.enumerate_at(at, cb)`; the `since` / `until` bounds
//!   are not meaningful here (the snapshot timestamp is the bound)
//!   and the client-side check is skipped.
//!
//! # Filter pipeline
//!
//! Apply in this order to the **relative key** (the cloud key with
//! the source prefix stripped — the backend already does that):
//!
//! 1. Trailing `/` → zero-byte directory placeholder. These appear
//!    in consoles that create "folders" as empty objects. They are
//!    never useful to import; we count them and drop them. A single
//!    `debug!` fires on the first hit so logs don't pile up per
//!    key.
//! 2. Path validation → keys must map to a stable worktree path
//!    and must not collide with Git/Crab control files. Rather
//!    than letting the failure surface deep inside assemble we
//!    mark the row [`SkipReason::InvalidGitPath`] here. The check
//!    is a safety net, not a replacement: git itself ultimately
//!    guards the tree-entry write.
//! 3. Exclude globs (if any match → skipped silently, not even
//!    counted in a skip bucket — excludes are deliberate user
//!    intent).
//! 4. Include globs — **empty include means "match everything"**,
//!    diverging from [`crate::core::pattern::PatternFilter`] whose
//!    empty-include case matches nothing. The enumerate contract
//!    mirrors `git log` / `git ls-tree`: no include filter →
//!    everything lands.
//! 5. (Versioned mode only) `last_modified` bounds — records
//!    outside `[since, until]` become
//!    [`SkipReason::OutsideHistoryWindow`].
//!
//! # Progress events
//!
//! A [`ProgressSink`] receives an `enumerate.event` every 1 000
//! records or every 500 ms, whichever fires first. The first event
//! carries `versioning: true` when the source mode is anything
//! other than flat so text-mode consumers can switch progress-bar
//! style; JSONL consumers see the same flag on the wire. A final
//! event is emitted when enumeration finishes or is cancelled.
//!
//! # Cancel-safety
//!
//! The cancellation check runs between journal flushes, not
//! per-record — a tight-loop `is_cancelled()` on every cloud
//! callback is pointless given flushes already happen at a
//! bounded 1 000-row cadence. When cancellation fires we still
//! flush the in-flight batch before exiting so the journal never
//! sits with half a batch's worth of unlanded rows.

use std::collections::HashSet;
use std::time::Instant;

use globset::{Glob, GlobSet, GlobSetBuilder};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, trace};

use crate::core::error::{Result, check_cancelled};
use crate::import::detect::SourceMode;
use crate::import::journal::{EntryState, ImportEntry, Journal, SkipReason};
use crate::import::versions::{VersionRecord, VersionedList};

/// Trait through which enumerate surfaces progress.
///
/// Intentionally minimal for V1 — Task 16 (structured output) will
/// expand this into a full event family. The single method keeps
/// the plumbing honest: callers that don't care about progress use
/// the `impl ProgressSink for ()` blanket and everything compiles.
pub trait ProgressSink {
    /// Deliver one `enumerate.event`.
    fn enumerate_event(&mut self, event: EnumerateEvent);
}

impl ProgressSink for () {
    fn enumerate_event(&mut self, _event: EnumerateEvent) {}
}

/// One progress tick from the enumerate stage.
///
/// `done` is the cumulative count of records the stage has
/// considered (including those it ultimately skipped) — a raw
/// enumeration rate, not a "kept" rate. Callers rendering human
/// progress bars typically want to pair this with the skipped
/// counters in [`EnumerateStats`] for the summary line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumerateEvent {
    /// Total records observed so far.
    pub done: u64,
    /// Cumulative records that survived every filter.
    pub kept: u64,
    /// `true` for versioned / single-snapshot modes, `false` for
    /// flat. Present on every event (not just the first) so late
    /// subscribers still get the signal.
    pub versioning: bool,
    /// Set exactly once on the final event the stage emits.
    pub terminal: bool,
}

/// Totals the stage returns to its caller.
///
/// Task 16 will render these into the structured `ImportSummary`;
/// holding them here keeps the per-reason counters out of the
/// event stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnumerateStats {
    /// Records that survived every filter and landed in the
    /// journal as `Pending` (or, for delete markers, still
    /// `Pending` — ingest handles the delete-marker fast path).
    pub kept: u64,
    /// Total bytes across `kept` records.
    pub total_bytes: u64,
    /// Whether the source was enumerated in versioned or single-
    /// snapshot mode. Mirrored on the first progress event.
    pub versioning: bool,
    /// Zero-byte placeholders (`foo/bar/`) dropped on sight.
    pub skipped_directory_placeholders: u64,
    /// Keys containing characters git rejects in tree entries.
    pub skipped_invalid_git_path: u64,
    /// Records whose `last_modified` fell outside the
    /// `--since` / `--until` window.
    pub skipped_outside_window: u64,
    /// Records an exclude or include filter dropped. Not split
    /// further — the difference is not actionable in the summary.
    pub skipped_filtered: u64,
}

/// Enumerate the source bucket into the journal.
///
/// Returns totals for the coordinator to fold into its summary.
/// On cancellation, the in-flight batch flushes first and then
/// the stage returns [`CrabError::Cancelled`].
///
/// # Arguments
///
/// - `source` — per-backend `VersionedList` (Local for `file://`
///   and tests, cloud backends via `VersionedListImpl`).
/// - `mode` — decision from the detect stage.
/// - `include`, `exclude` — compiled glob lists. An empty
///   `include` slice matches every key. Apply exclude first.
/// - `since`, `until` — epoch-second bounds applied client-side
///   to catch records the backend happens to return outside the
///   window.
/// - `journal` — open resume journal; batches land as
///   `Pending` / `Skipped` rows.
/// - `cancel` — checked between batches.
/// - `progress` — sink for `enumerate.event` ticks.
///
/// [`CrabError::Cancelled`]: crate::core::error::CrabError::Cancelled
#[expect(
    clippy::too_many_arguments,
    reason = "pipeline stage entry point; grouping would obscure which are filters vs outputs"
)]
pub async fn enumerate<'a>(
    source: &'a dyn VersionedList,
    mode: SourceMode,
    include: &'a [String],
    exclude: &'a [String],
    since: Option<i64>,
    until: Option<i64>,
    journal: &'a mut Journal,
    cancel: &'a CancellationToken,
    progress: &'a mut (dyn ProgressSink + Send),
) -> Result<EnumerateStats> {
    let include_set = compile_glob_set(include)?;
    let exclude_set = compile_glob_set(exclude)?;
    let include_empty = include.is_empty();

    let versioning = !matches!(mode, SourceMode::Flat);

    let mut state = EnumerateState::new(versioning, cancel, journal, progress);

    // Callback must be `FnMut + Send` to satisfy the trait. We
    // borrow `state` mutably rather than moving it so the
    // post-walk flush can still reach the buffers and progress
    // sink. The closure surfaces cancellation as a `Cancelled`
    // error that short-circuits the backend walk; the outer
    // post-walk path flushes the in-flight batch regardless of
    // which exit path we take.
    let walk_result: Result<()> = {
        let state_ref = &mut state;
        let include_set_ref = &include_set;
        let exclude_set_ref = &exclude_set;

        let mut cb = move |rec: VersionRecord| -> Result<()> {
            let rec_outcome = classify_record(
                &rec,
                include_empty,
                include_set_ref,
                exclude_set_ref,
                since,
                until,
                versioning,
            );
            state_ref.observe(rec, rec_outcome);

            // Flush + cancellation check happen at the batch
            // boundary. Per-record cancellation checks on a hot
            // callback path buy nothing — the cloud backends batch
            // at ~1 000 keys per paginated response anyway.
            if state_ref.pending.len() + state_ref.skipped.len() >= BATCH_SIZE {
                state_ref.flush_journal()?;
                state_ref.tick_progress(false);
                check_cancelled(state_ref.cancel)?;
            } else if state_ref.should_tick_on_time() {
                state_ref.tick_progress(false);
            }
            Ok(())
        };

        match mode {
            SourceMode::Flat => source.enumerate(None, None, &mut cb).await,
            SourceMode::Versioned => source.enumerate(since, until, &mut cb).await,
            SourceMode::SingleSnapshot { at } => source.enumerate_at(at, &mut cb).await,
        }
    };

    // Drain whatever landed in the buffer, whether the walk
    // completed or we're unwinding a cancellation. The journal
    // must never see half a batch of unlanded rows — a later
    // `--resume` has to find a consistent state regardless of
    // which path got us here.
    state.flush_journal()?;
    state.tick_progress(true);

    walk_result?;

    info!(
        kept = state.stats.kept,
        total_bytes = state.stats.total_bytes,
        skipped_directory_placeholders = state.stats.skipped_directory_placeholders,
        skipped_invalid_git_path = state.stats.skipped_invalid_git_path,
        skipped_outside_window = state.stats.skipped_outside_window,
        skipped_filtered = state.stats.skipped_filtered,
        versioning = state.stats.versioning,
        "enumerate stage complete"
    );

    Ok(state.stats)
}

/// Target batch size for journal upserts + progress ticks.
const BATCH_SIZE: usize = 1_000;

/// Wall-clock cap between progress ticks.
const PROGRESS_INTERVAL_MS: u128 = 500;

/// Outcome of classifying one [`VersionRecord`] against the filter
/// pipeline. Converted into journal rows by the state machine.
enum RecordOutcome {
    /// Keep the record as a Pending row for ingest.
    Keep,
    /// Drop silently (matched an exclude rule or fell outside the
    /// include set). Counted under `skipped_filtered`.
    Filtered,
    /// Skipped under a structured reason the summary surfaces.
    SkippedWithReason(SkipReason),
}

/// Per-enumeration mutable state — buffers, counters, last tick,
/// cancel token, and references to the journal + progress sink.
/// Held behind a `&mut` borrow so the callback closure can mutate
/// it while the outer function reaches it again after the walk.
struct EnumerateState<'a> {
    stats: EnumerateStats,
    /// Kept rows pending a journal flush. Never held across
    /// `.await` (the callback closure is sync).
    pending: Vec<ImportEntry>,
    /// Skipped rows pending a journal flush. Tracked separately
    /// only to keep the stats counters honest when a caller wants
    /// to inspect them in tests without draining `pending`.
    skipped: Vec<ImportEntry>,
    /// Cumulative records observed. Mirrored to progress events.
    records_observed: u64,
    last_tick: Instant,
    ticks_emitted: u64,
    cancel: &'a CancellationToken,
    journal: &'a mut Journal,
    progress: &'a mut (dyn ProgressSink + Send),
    /// Dedupe the directory-placeholder debug log so a bucket
    /// full of `foo/bar/` keys doesn't spam the log.
    directory_keys_warned: bool,
    /// Track duplicate `(path, version_id)` pairs within a single
    /// enumerate pass. The journal's `INSERT OR REPLACE` would
    /// swallow dupes silently; surfacing them at debug level
    /// helps chasing "why is my version count smaller than the
    /// cloud console"? questions.
    seen_keys: HashSet<(String, String)>,
}

impl<'a> EnumerateState<'a> {
    fn new(
        versioning: bool,
        cancel: &'a CancellationToken,
        journal: &'a mut Journal,
        progress: &'a mut (dyn ProgressSink + Send),
    ) -> Self {
        Self {
            stats: EnumerateStats {
                versioning,
                ..EnumerateStats::default()
            },
            pending: Vec::with_capacity(BATCH_SIZE),
            skipped: Vec::with_capacity(BATCH_SIZE / 4),
            records_observed: 0,
            last_tick: Instant::now(),
            ticks_emitted: 0,
            cancel,
            journal,
            progress,
            directory_keys_warned: false,
            seen_keys: HashSet::new(),
        }
    }

    fn observe(&mut self, rec: VersionRecord, outcome: RecordOutcome) {
        self.records_observed = self.records_observed.saturating_add(1);

        match outcome {
            RecordOutcome::Keep => {
                let key = (rec.key.clone(), rec.version_id.clone());
                if !self.seen_keys.insert(key) {
                    // Duplicate pair within the same pass —
                    // possible for cloud backends that emit
                    // overlapping pages or clients that retry.
                    // INSERT OR REPLACE in the journal keeps the
                    // final state consistent; the debug line
                    // gives operators a breadcrumb.
                    debug!(
                        key = %rec.key,
                        version_id = %rec.version_id,
                        "enumerate: duplicate (key, version_id) observed"
                    );
                }

                let size = rec.size;
                self.pending
                    .push(version_record_to_entry(rec, EntryState::Pending));
                self.stats.kept = self.stats.kept.saturating_add(1);
                self.stats.total_bytes = self.stats.total_bytes.saturating_add(size);
            }
            RecordOutcome::Filtered => {
                self.stats.skipped_filtered = self.stats.skipped_filtered.saturating_add(1);
                trace!(key = %rec.key, "enumerate: dropped by include/exclude");
            }
            RecordOutcome::SkippedWithReason(reason) => {
                match &reason {
                    SkipReason::ZeroByteDirectoryKey => {
                        if !self.directory_keys_warned {
                            debug!(key = %rec.key, "enumerate: dropping zero-byte directory placeholder keys (logged once per run)");
                            self.directory_keys_warned = true;
                        }
                        self.stats.skipped_directory_placeholders =
                            self.stats.skipped_directory_placeholders.saturating_add(1);
                    }
                    SkipReason::InvalidGitPath => {
                        self.stats.skipped_invalid_git_path =
                            self.stats.skipped_invalid_git_path.saturating_add(1);
                    }
                    SkipReason::OutsideHistoryWindow => {
                        self.stats.skipped_outside_window =
                            self.stats.skipped_outside_window.saturating_add(1);
                    }
                    // LfsPointer is an ingest-stage decision, not
                    // enumerate's. Landing here would be a
                    // programmer bug; fold it into the filtered
                    // bucket rather than crashing.
                    SkipReason::LfsPointer => {
                        self.stats.skipped_filtered = self.stats.skipped_filtered.saturating_add(1);
                    }
                }
                self.skipped
                    .push(version_record_to_entry(rec, EntryState::Skipped { reason }));
            }
        }
    }

    fn flush_journal(&mut self) -> Result<()> {
        if self.pending.is_empty() && self.skipped.is_empty() {
            return Ok(());
        }
        // Combined upsert — one transaction for both buckets
        // keeps the journal's row count monotonic from the
        // observer's perspective. Capacity stays pinned to
        // BATCH_SIZE so the next round reuses the allocation.
        let mut batch = Vec::with_capacity(self.pending.len() + self.skipped.len());
        batch.append(&mut self.pending);
        batch.append(&mut self.skipped);
        self.journal.upsert_entry_batch(&batch)?;
        Ok(())
    }

    fn should_tick_on_time(&self) -> bool {
        self.last_tick.elapsed().as_millis() >= PROGRESS_INTERVAL_MS
    }

    fn tick_progress(&mut self, terminal: bool) {
        self.progress.enumerate_event(EnumerateEvent {
            done: self.records_observed,
            kept: self.stats.kept,
            versioning: self.stats.versioning,
            terminal,
        });
        self.last_tick = Instant::now();
        self.ticks_emitted = self.ticks_emitted.saturating_add(1);
    }
}

fn classify_record(
    rec: &VersionRecord,
    include_empty: bool,
    include_set: &GlobSet,
    exclude_set: &GlobSet,
    since: Option<i64>,
    until: Option<i64>,
    versioning: bool,
) -> RecordOutcome {
    // Skip zero-byte directory placeholders regardless of filter
    // state. A user-supplied exclude for `*/` would never see
    // them because we drop here first; the counter is the only
    // signal.
    if rec.key.ends_with('/') {
        return RecordOutcome::SkippedWithReason(SkipReason::ZeroByteDirectoryKey);
    }

    if !crate::import::is_importable_relative_path(&rec.key) {
        return RecordOutcome::SkippedWithReason(SkipReason::InvalidGitPath);
    }

    // Exclude first — matching an exclude shadows any include.
    if exclude_set.is_match(&rec.key) {
        return RecordOutcome::Filtered;
    }

    // Empty include = match everything, per module docstring.
    if !include_empty && !include_set.is_match(&rec.key) {
        return RecordOutcome::Filtered;
    }

    // Versioned client-side bounds safety net. Only meaningful
    // when the caller intends a time-bounded walk; single-
    // snapshot mode collapses the timeline to the `at`
    // timestamp and has no window to validate here.
    if versioning {
        if let Some(min) = since
            && rec.last_modified < min
        {
            return RecordOutcome::SkippedWithReason(SkipReason::OutsideHistoryWindow);
        }
        if let Some(max) = until
            && rec.last_modified > max
        {
            return RecordOutcome::SkippedWithReason(SkipReason::OutsideHistoryWindow);
        }
    }

    RecordOutcome::Keep
}

/// Convert a backend-provided version record into a journal row.
fn version_record_to_entry(rec: VersionRecord, state: EntryState) -> ImportEntry {
    ImportEntry {
        relative_path: rec.key,
        version_id: rec.version_id,
        size: rec.size,
        etag: rec.etag,
        last_modified: rec.last_modified,
        is_delete_marker: rec.is_delete_marker,
        state,
    }
}

fn compile_glob_set(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for p in patterns {
        builder.add(Glob::new(p)?);
    }
    Ok(builder.build()?)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]
#[path = "enumerate_tests.rs"]
mod tests;
