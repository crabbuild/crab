//! `crab hydrate` — materialize pointer files into full content.
//!
//! Walks the working tree, identifies crab-tracked pointer files
//! matching the resolved pattern set, and batch-hydrates them via the
//! [`Hydrator`] trait. Configured repositories use [`ShardHydrator`];
//! unconfigured repositories retain local staging reconstruction through
//! [`SmudgeSessionHydrator`]. A [`StubHydrator`] is available for tests.
//!
//! All writes go through a tempfile-then-rename pattern for crash
//! safety: a SIGINT mid-write leaves only a tempfile that the OS
//! cleans up, never a half-written working-tree file.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::{Stdout, Write};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use futures_util::stream::{self, FuturesUnordered, StreamExt};
use schemars::JsonSchema;
use serde::Serialize;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use tracing::{debug, info, warn};

use crate::core::config::Config;
use crate::core::context::AppContext;
use crate::core::cow_clone;
use crate::core::error::{self, Result};
use crate::core::output::event_payloads::{FileDonePayload, ProgressPayload};
use crate::core::output::{JsonlStream, OutputMode, emit_json};
use crate::core::pattern::{PatternFilter, build_filter};
use crate::engine::pointer::is_working_tree_pointer;
use crate::git::progress::{format_rate, is_tty, render_bar};
use crate::git::smudge::SmudgeSession;
use crate::git::worktree::{
    WorktreeContext, normalize_identity_path, parse_worktree_list_porcelain,
    refresh_verified_index_stats,
};
use crate::git::worktree_hydration::{
    WorktreeHydrationMode, WorktreeHydrationPolicyFile, WorktreeHydrationPolicyStatus,
    WorktreeHydrationSelector,
};
use crate::read::PointerCandidate;
use crab_metadata::file_index_lookup::SharedFileIndexLookup;
use crab_types::pointer::{MAX_POINTER_SIZE, Pointer};
use crab_xet::hash::MerkleHash;

mod execute;

/// Per-file hydration result sent through the progress channel.
///
/// Carries the timing and size data needed for JSONL per-file progress
/// rows. Sent by the hydrator as each file completes so the caller can
/// emit streaming JSONL without buffering.
#[derive(Debug, Clone)]
pub struct HydrateFileResult {
    /// Absolute path of the hydrated file.
    pub path: PathBuf,
    /// Outcome of the hydration attempt.
    pub outcome: HydrateFileOutcome,
    /// Wall-clock duration for this individual file.
    pub duration: Duration,
    /// Materialized file size in bytes (0 for failures).
    pub bytes: u64,
}

/// Outcome of a single file hydration attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HydrateFileOutcome {
    /// File was successfully hydrated.
    Hydrated,
    /// File was already hydrated and skipped.
    Skipped,
    /// Hydration failed for this file.
    Failed,
}

/// JSONL per-file progress row emitted during manifest hydration.
///
/// One row per file, streamed as each file completes.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ManifestHydrateFileRow {
    /// Relative path of the file.
    pub path: String,
    /// Hydration strategy used (e.g. `"shard_batch"`).
    pub strategy: String,
    /// Wall-clock duration for this file in milliseconds.
    pub duration_ms: u64,
    /// Materialized file size in bytes.
    pub bytes: u64,
}

/// JSONL final summary record emitted after all manifest files are processed.
///
/// Distinguished from per-file rows by the `"type": "summary"` field.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ManifestHydrateSummaryRow {
    /// Discriminator so consumers can tell this apart from per-file rows.
    #[serde(rename = "type")]
    pub row_type: String,
    /// Total number of files in the manifest.
    pub total: u64,
    /// Number of files successfully hydrated.
    pub hydrated: u64,
    /// Number of files skipped (already hydrated).
    pub skipped: u64,
    /// Number of files that failed to hydrate.
    pub failed: u64,
    /// Number of files materialized through a sibling-worktree CoW clone.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub cow_cloned: u64,
    /// Bytes materialized through sibling-worktree CoW clones.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub bytes_cow_cloned: u64,
    /// Total wall-clock duration in milliseconds.
    pub duration_ms: u64,
}

/// Arguments for the hydrate command.
#[derive(Debug, Clone)]
pub struct HydrateArgs {
    /// Positional glob patterns to hydrate.
    pub patterns: Vec<String>,
    /// Additional include patterns (`--include`).
    pub include: Vec<String>,
    /// Exclude patterns (`--exclude`).
    pub exclude: Vec<String>,
    /// Hydrate all pointer files.
    pub all: bool,
    /// Output mode resolved from `--json` / `--jsonl` flags.
    pub mode: OutputMode,
    /// Path to a newline-delimited manifest file, or `-` for stdin.
    pub manifest: Option<String>,
    /// Git ref to read the manifest from (e.g. `HEAD:.crab/manifests/ci.txt`).
    pub manifest_ref: Option<String>,
    /// Named prefetch profile from `crab.toml`.
    pub profile: Option<String>,
    /// Ignore sparse-checkout config during hydrate.
    ///
    /// When the `gix-worktree` feature gates on the worktree-state
    /// integration (Task 7.4), `crab hydrate --all` honors
    /// `.git/info/sparse-checkout` by default — a behavior change from
    /// the pre-adoption path, which hydrated every pointer regardless.
    /// This flag restores the legacy "everything" behavior for users
    /// who depend on it. The legacy code path (feature flag off)
    /// ignores the flag entirely.
    pub ignore_sparse: bool,
    /// Optional source for `--recover-from`: when set, every pointer
    /// is checked against a candidate file under this path before any
    /// remote fetch. Matching candidates are copied into place
    /// directly, bypassing the remote entirely. The path may be a
    /// single file (recovers exactly one pointer with the same
    /// content) or a directory (each pointer's basename is looked up
    /// inside).
    ///
    /// Designed for disaster-recovery: when a remote shard is missing
    /// chunks (an incomplete push, accidental GC), but the user still
    /// has the original file on local disk, this turns a fatal
    /// hydrate failure into a one-command recovery.
    pub recover_from: Option<PathBuf>,
}

/// Summary of a batch hydration run.
#[derive(Debug, Clone, Default)]
pub struct HydrateSummary {
    /// Number of files successfully hydrated.
    pub hydrated: u64,
    /// Total bytes written to the working tree.
    pub bytes_written: u64,
    /// Number of files skipped (already hydrated).
    pub skipped: u64,
    /// Total bytes in skipped (already hydrated) files.
    pub bytes_skipped: u64,
    /// Number of files that failed to hydrate.
    pub failed: u64,
    /// Number of files materialized from a local `--recover-from`
    /// source instead of the remote. Counted toward `hydrated` /
    /// `bytes_written` as well; this field is for the user-facing
    /// summary line that calls out the recovery path.
    pub recovered: u64,
    /// Bytes restored via `--recover-from`. Subset of `bytes_written`.
    pub bytes_recovered: u64,
    /// Files materialized through a verified sibling-worktree CoW clone.
    /// Subset of `hydrated`.
    pub cow_cloned: u64,
    /// Bytes materialized through verified sibling-worktree CoW clones.
    /// Subset of `bytes_written`.
    pub bytes_cow_cloned: u64,
    /// Exact post-publication stats for content verified during this run.
    pub(crate) verified_paths: Vec<crate::cache::add_validation::VerifiedPath>,
    // Retain one typed cause, not an unbounded list of per-file errors. Arc
    // preserves the published Clone contract without cloning error sources.
    first_failure: Option<Arc<error::CrabError>>,
}

impl HydrateSummary {
    fn record_failure(&mut self, source: error::CrabError) {
        self.failed += 1;
        if self.first_failure.is_none() {
            self.first_failure = Some(Arc::new(source));
        }
    }

    fn failure(&self) -> Option<error::CrabError> {
        if self.failed == 0 {
            return None;
        }
        // Public Hydrator implementations may return count-only summaries.
        // Report missing provenance explicitly; never invent a remote cause.
        let source = self.first_failure.clone().unwrap_or_else(|| {
            Arc::new(error::CrabError::Internal(
                "hydrator reported failed files without a cause".to_owned(),
            ))
        });
        Some(error::CrabError::HydrationFailed {
            failed: self.failed,
            source,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VerifiedWrite {
    bytes: u64,
    index_stat: crate::cmd::stream_stage::VerifiedIndexStat,
}

fn verified_path(
    path: &Path,
    pointer: &Pointer,
    write: VerifiedWrite,
) -> crate::cache::add_validation::VerifiedPath {
    crate::cache::add_validation::VerifiedPath {
        path: path.to_owned(),
        file_hash: pointer.file_hash,
        size: write.bytes,
        index_stat: write.index_stat,
    }
}

#[derive(Debug, Clone, Default)]
pub struct CachePrefetchSummary {
    pub prefetched: u64,
    pub bytes_prefetched: u64,
    pub failed: u64,
}

/// Serializable payload for `--json` / `--jsonl` result events.
#[derive(Debug, Serialize, JsonSchema)]
pub struct HydrateSummaryPayload {
    pub hydrated: u64,
    pub bytes_written: u64,
    pub skipped: u64,
    pub bytes_skipped: u64,
    pub failed: u64,
    pub duration_ms: u64,
    /// Files materialized from `--recover-from` (subset of `hydrated`).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub recovered: u64,
    /// Bytes restored via `--recover-from` (subset of `bytes_written`).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub bytes_recovered: u64,
    /// Files materialized through sibling-worktree CoW clones.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub cow_cloned: u64,
    /// Bytes materialized through sibling-worktree CoW clones.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub bytes_cow_cloned: u64,
}

struct PendingWorktreeHydration {
    args: HydrateArgs,
    policy: WorktreeHydrationPolicyFile,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes field values by reference"
)]
fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

impl HydrateSummaryPayload {
    fn from_summary(summary: &HydrateSummary, elapsed: Duration) -> Self {
        Self {
            hydrated: summary.hydrated,
            bytes_written: summary.bytes_written,
            skipped: summary.skipped,
            bytes_skipped: summary.bytes_skipped,
            failed: summary.failed,
            duration_ms: elapsed.as_millis() as u64,
            recovered: summary.recovered,
            bytes_recovered: summary.bytes_recovered,
            cow_cloned: summary.cow_cloned,
            bytes_cow_cloned: summary.bytes_cow_cloned,
        }
    }
}

/// Shared progress state for live hydration reporting.
///
/// Updated atomically by the hydrator as files complete. A background
/// ticker reads these counters to render a live progress bar on stderr.
pub struct HydrateProgress {
    /// Total number of files to hydrate (set once before the batch starts).
    pub total_files: AtomicU64,
    /// Total bytes across all files to hydrate.
    pub total_bytes: AtomicU64,
    /// Files completed so far (hydrated + skipped + failed).
    pub files_done: AtomicU64,
    /// Bytes completed so far (written + skipped).
    pub bytes_done: AtomicU64,
    /// Name of the file currently being hydrated (for display).
    current_file: std::sync::Mutex<String>,
    /// Timestamp when the batch started.
    start: Instant,
    /// Optional channel for streaming per-file results. When set, the
    /// hydrator sends a [`HydrateFileResult`] as each file completes so
    /// the caller can emit JSONL rows without buffering.
    file_result_tx: Option<tokio::sync::mpsc::UnboundedSender<HydrateFileResult>>,
}

impl HydrateProgress {
    fn new(total_files: u64, total_bytes: u64) -> Self {
        Self {
            total_files: AtomicU64::new(total_files),
            total_bytes: AtomicU64::new(total_bytes),
            files_done: AtomicU64::new(0),
            bytes_done: AtomicU64::new(0),
            current_file: std::sync::Mutex::new(String::new()),
            start: Instant::now(),
            file_result_tx: None,
        }
    }

    /// Create progress state with a per-file result channel for JSONL streaming.
    fn with_file_result_tx(
        total_files: u64,
        total_bytes: u64,
        tx: tokio::sync::mpsc::UnboundedSender<HydrateFileResult>,
    ) -> Self {
        Self {
            file_result_tx: Some(tx),
            ..Self::new(total_files, total_bytes)
        }
    }

    /// Send a per-file result through the channel (if configured).
    /// Failures are silently ignored — JSONL emission is best-effort.
    fn send_file_result(&self, result: HydrateFileResult) {
        if let Some(tx) = &self.file_result_tx {
            let _ = tx.send(result);
        }
    }

    fn add_bytes_done(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let total = self.total_bytes.load(Relaxed);
        let _ = self.bytes_done.try_update(Relaxed, Relaxed, |current| {
            let next = current.saturating_add(bytes);
            Some(if total > 0 { next.min(total) } else { next })
        });
    }

    fn set_current_file(&self, name: &str) {
        if let Ok(mut f) = self.current_file.lock() {
            f.clear();
            f.push_str(name);
        }
    }

    fn current_file_name(&self) -> String {
        self.current_file
            .lock()
            .map(|f| f.clone())
            .unwrap_or_default()
    }

    /// Render a single progress line for the terminal.
    fn render_line(&self, color: bool) -> String {
        let done = self.bytes_done.load(Relaxed);
        let total = self.total_bytes.load(Relaxed);
        let files_done = self.files_done.load(Relaxed);
        let total_files = self.total_files.load(Relaxed);

        let fraction = if total > 0 {
            done as f64 / total as f64
        } else {
            0.0
        };
        let pct = (fraction * 100.0).min(100.0);

        let elapsed = self.start.elapsed();
        let rate = if elapsed.as_secs_f64() > 0.0 {
            done as f64 / elapsed.as_secs_f64()
        } else {
            0.0
        };

        let bar = render_bar(fraction, 20, color);
        let current = self.current_file_name();
        let file_label = if current.is_empty() {
            String::new()
        } else {
            // Truncate long filenames to keep the line readable.
            let max_name = 30;
            if current.len() > max_name {
                format!(" …{}", &current[current.len() - max_name..])
            } else {
                format!(" {current}")
            }
        };

        format!(
            "Hydrating: {pct:5.1}% {bar} ({files_done}/{total_files}) {done_fmt} / {total_fmt} | {rate_fmt}{file_label}",
            done_fmt = format_bytes(done),
            total_fmt = format_bytes(total),
            rate_fmt = format_rate(rate),
        )
    }

    /// Spawn a background ticker that redraws the progress line on stderr.
    ///
    /// Returns `None` if stderr is not a TTY (CI, piped output).
    fn start_ticker(self: &Arc<Self>, cancel: &CancellationToken) -> Option<JoinHandle<()>> {
        if !is_tty() {
            return None;
        }
        let progress = Arc::clone(self);
        let cancel = cancel.clone();
        Some(tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(200));
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    _ = interval.tick() => (),
                }
                let line = progress.render_line(true);
                // Overwrite the current line with \r.
                eprint!("\r\x1b[2K{line}");
            }
        }))
    }
}

/// Trait for batch-hydrating pointer files into full content.
///
/// Implementations receive a batch of `(absolute_path, Pointer)` pairs
/// and are responsible for reconstructing the original content and
/// writing it to the working tree. Writes must be atomic (tempfile +
/// rename) so that cancellation never leaves a corrupt file.
pub trait Hydrator: Send + Sync {
    fn select_candidates<'a>(
        &'a self,
        candidates: Vec<PointerCandidate>,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<(PathBuf, Pointer)>>> + Send + 'a>>;

    fn shutdown(&self) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }

    fn hydrate_batch<'a>(
        &'a self,
        items: &'a [(PathBuf, Pointer)],
        cancel: &'a CancellationToken,
        progress: Option<&'a Arc<HydrateProgress>>,
    ) -> Pin<Box<dyn Future<Output = Result<HydrateSummary>> + Send + 'a>>;
}

/// Production hydrator backed by [`SmudgeSession`].
///
/// For each pointer file, calls `SmudgeSession::smudge_file` to
/// reconstruct the original content via the full smudge pipeline
/// (file-index → shard → xorb Range GETs → blake3 verify), then
/// writes the result atomically to the working tree.
pub struct SmudgeSessionHydrator {
    session: SmudgeSession,
}

impl SmudgeSessionHydrator {
    pub fn new(ctx: AppContext) -> Self {
        Self {
            session: SmudgeSession::new(ctx),
        }
    }
}

impl Hydrator for SmudgeSessionHydrator {
    fn select_candidates<'a>(
        &'a self,
        candidates: Vec<PointerCandidate>,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<(PathBuf, Pointer)>>> + Send + 'a>> {
        Box::pin(async move {
            error::check_cancelled(cancel)?;
            Ok(candidates
                .into_iter()
                .map(PointerCandidate::into_managed)
                .collect())
        })
    }

    fn hydrate_batch<'a>(
        &'a self,
        items: &'a [(PathBuf, Pointer)],
        cancel: &'a CancellationToken,
        progress: Option<&'a Arc<HydrateProgress>>,
    ) -> Pin<Box<dyn Future<Output = Result<HydrateSummary>> + Send + 'a>> {
        Box::pin(async move {
            let mut summary = HydrateSummary::default();

            for (path, ptr) in items {
                error::check_cancelled(cancel)?;

                if let Some(p) = progress {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    p.set_current_file(&name);
                }

                let file_start = Instant::now();

                if is_already_hydrated(path, ptr, cancel)? {
                    debug!(path = %path.display(), "already hydrated, skipping");
                    summary.skipped += 1;
                    summary.bytes_skipped += ptr.size;
                    if let Some(p) = progress {
                        p.files_done.fetch_add(1, Relaxed);
                        p.bytes_done.fetch_add(ptr.size, Relaxed);
                        p.send_file_result(HydrateFileResult {
                            path: path.clone(),
                            outcome: HydrateFileOutcome::Skipped,
                            duration: file_start.elapsed(),
                            bytes: ptr.size,
                        });
                    }
                    continue;
                }

                let pointer_bytes = ptr.serialize();
                let result = match self.session.smudge_file(&pointer_bytes).await {
                    Ok(content) => {
                        atomic_write_with_progress(path, &content, None).map(|index_stat| {
                            VerifiedWrite {
                                bytes: content.len() as u64,
                                index_stat,
                            }
                        })
                    }
                    Err(remote_error) => match try_hydrate_from_staging(path, ptr, cancel).await {
                        Ok(Some(bytes)) => Ok(bytes),
                        Ok(None) => Err(remote_error),
                        Err(staging_error) => Err(staging_error),
                    },
                };
                match result {
                    Ok(write) => {
                        summary.hydrated += 1;
                        summary.bytes_written += write.bytes;
                        summary.verified_paths.push(verified_path(path, ptr, write));
                        if let Some(p) = progress {
                            p.files_done.fetch_add(1, Relaxed);
                            p.bytes_done.fetch_add(write.bytes, Relaxed);
                            p.send_file_result(HydrateFileResult {
                                path: path.clone(),
                                outcome: HydrateFileOutcome::Hydrated,
                                duration: file_start.elapsed(),
                                bytes: write.bytes,
                            });
                        }
                    }
                    Err(e) => {
                        debug!(path = %path.display(), err = %e, "smudge failed");
                        summary.record_failure(e);
                        if let Some(p) = progress {
                            p.files_done.fetch_add(1, Relaxed);
                            p.send_file_result(HydrateFileResult {
                                path: path.clone(),
                                outcome: HydrateFileOutcome::Failed,
                                duration: file_start.elapsed(),
                                bytes: 0,
                            });
                        }
                    }
                }
            }

            Ok(summary)
        })
    }
}

/// Shard-based hydrator that reconstructs files via the file-index and
/// MDB shard metadata.
///
/// Replaces the legacy manifest-based approach with O(1) file-index
/// lookups and cached shard downloads. Shares the unified `LocalCache`
/// with push and diff so shards downloaded by any command are
/// immediately available to all others.
pub struct HydrationRuntime {
    canonical: crab_read::ShardHydrator,
    file_index_lookup: SharedFileIndexLookup,
    store: crab_cache_store::CachingStore,
    #[cfg(test)]
    router: HydrateStoreLayout,
    /// Optional perf counters. When set, shard-hint hit/miss events are recorded.
    metrics: Option<Arc<crate::core::metrics::Metrics>>,
    /// Maximum number of files reconstructed concurrently in one batch.
    file_concurrency: usize,
}

/// Tag for the hydrate-path concurrency controller. `'static` because
/// `AdaptiveConcurrencyController` stores the tag for logging.
const MAX_HYDRATE_FILE_CONCURRENCY: usize = 4;
const MAX_PREFETCH_CANDIDATES: usize = 1_000_000;
const MAX_GIT_INVENTORY_BYTES: usize = 512 * 1024 * 1024;

fn hydrate_file_concurrency(download_concurrency: usize) -> usize {
    download_concurrency.clamp(1, MAX_HYDRATE_FILE_CONCURRENCY)
}

/// Storage-domain path router used by the hydrator Implementation.
pub type HydrateStoreLayout = crab_storage::StoreLayout<crab_storage::Store>;

fn hydrate_layout_from_cli(
    store: &crab_cache_store::CachingStore,
    router: &crate::storage::StoreLayout,
) -> HydrateStoreLayout {
    HydrateStoreLayout::with_global_prefix(
        store.origin().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    )
}

impl HydrationRuntime {
    /// Create a new shard hydrator honoring the hydrate section of
    /// [`Config`]. This is the preferred constructor for CLI entry
    /// points that already have a parsed config in hand.
    ///
    /// # Errors
    ///
    /// Returns an error when the xet runtime context for the download
    /// concurrency controller cannot be created.
    pub fn with_config(
        store: crab_cache_store::CachingStore,
        router: HydrateStoreLayout,
        config: &Config,
    ) -> Result<Self> {
        let canonical = crab_read::ReadRuntimeBuilder::new(
            store.clone(),
            router.clone(),
            config.hydrate.download_concurrency,
        )
        .with_buffer_budget(config.hydrate.prefetch_budget)
        .build()?;
        let storage = store.cache_aware_storage();
        let file_index_lookup =
            SharedFileIndexLookup::new_for_storage(&storage, router.repo_prefix());
        Ok(Self {
            canonical: canonical.with_file_index_lookup(file_index_lookup.clone()),
            file_index_lookup,
            store,
            #[cfg(test)]
            router,
            metrics: None,
            file_concurrency: hydrate_file_concurrency(config.hydrate.download_concurrency),
        })
    }

    /// Map the CLI storage layout into the shared read runtime.
    pub fn with_config_from_cli_layout(
        store: crab_cache_store::CachingStore,
        router: crate::storage::StoreLayout,
        config: &Config,
    ) -> Result<Self> {
        let router = hydrate_layout_from_cli(&store, &router);
        Self::with_config(store, router, config)
    }

    #[cfg(test)]
    pub(crate) async fn with_test_catalog(
        mut self,
        catalog: crab_metadata::capsule_protocol::PointerCatalog,
    ) -> Result<Self> {
        let catalog = crab_metadata::capsule_protocol::fold_checkpoint_catalog(
            &self.router,
            None,
            &[catalog],
            1024 * 1024,
        )
        .await?
        .ok_or_else(|| error::CrabError::Internal("test catalog is empty".into()))?;
        self.file_index_lookup = SharedFileIndexLookup::for_pointer_catalog(
            self.router.clone(),
            catalog.lookup(&self.router, 1024 * 1024)?,
        );
        self.canonical = self
            .canonical
            .with_file_index_lookup(self.file_index_lookup.clone());
        Ok(self)
    }

    /// Attach shared perf counters. When present, the hydrator records
    /// `shard_hint_hits` on fast-path success and `shard_hint_misses`
    /// on any fallback to the file-index path.
    #[must_use]
    pub fn with_metrics(mut self, metrics: Arc<crate::core::metrics::Metrics>) -> Self {
        self.canonical = self.canonical.with_metrics(Arc::clone(&metrics));
        self.metrics = Some(metrics);
        self
    }

    /// Build the delayed-smudge prefetch queue from the same store,
    /// router, cache, concurrency, and optional chunk cache as inline
    /// hydration.
    #[must_use]
    pub fn prefetch_queue(
        &self,
        cancel: tokio_util::sync::CancellationToken,
        handle: tokio::runtime::Handle,
    ) -> crate::git::prefetch::PrefetchQueue {
        let file_index_lookup = self.shared_file_index_lookup();
        let queue =
            crate::git::prefetch::PrefetchQueue::new(self.canonical.clone(), cancel, handle)
                .with_file_index_lookup(file_index_lookup);
        match self.metrics.clone() {
            Some(metrics) => queue.with_metrics(metrics),
            None => queue,
        }
    }

    pub async fn prefetch_batch(
        &self,
        items: &[(PathBuf, Pointer)],
        cancel: &CancellationToken,
    ) -> Result<CachePrefetchSummary> {
        let file_index_lookup = self.shared_file_index_lookup();
        let result = async {
            let mut summary = CachePrefetchSummary::default();
            let mut results = stream::iter(items.iter())
                .map(|(path, ptr)| {
                    let file_index_lookup = file_index_lookup.clone();
                    async move {
                        let result = async {
                            error::check_cancelled(cancel)?;
                            self.reconstruct_to_writer_with(
                                ptr,
                                std::io::sink(),
                                Some(&file_index_lookup),
                                cancel,
                            )
                            .await
                        }
                        .await;
                        (path, result)
                    }
                })
                .buffer_unordered(self.file_concurrency);
            while let Some((path, result)) = results.next().await {
                match result {
                    Ok(bytes) => {
                        summary.prefetched += 1;
                        summary.bytes_prefetched += bytes;
                        debug!(
                            path = %path.display(),
                            bytes,
                            "cache prefetch reconstructed selected pointer"
                        );
                    }
                    Err(e) => {
                        summary.failed += 1;
                        warn!(path = %path.display(), error = %e, "cache prefetch failed");
                    }
                }
            }

            Ok(summary)
        }
        .await;

        result
    }

    /// Attach archive restore handling for direct xorb fetches.
    #[must_use]
    pub fn with_restore(
        self,
        orchestrator: Option<Arc<crate::tier::restore::RestoreOrchestrator>>,
        auto_restore: bool,
    ) -> Self {
        let enabled = auto_restore && orchestrator.is_some();
        self.with_restore_gate(orchestrator, auto_restore, enabled)
    }

    /// Attach class probing even when restoration is disabled, so archived
    /// reads fail with the typed restore error instead of a raw GET failure.
    #[must_use]
    pub(crate) fn with_restore_gate(
        mut self,
        orchestrator: Option<Arc<crate::tier::restore::RestoreOrchestrator>>,
        auto_restore: bool,
        enabled: bool,
    ) -> Self {
        if enabled {
            let availability = Arc::new(crate::cmd::hydrate_restore::RestoreAvailability::new(
                crate::storage::Store::from_storage(self.store.origin().clone()),
                orchestrator,
                auto_restore,
            ));
            self.canonical = self.canonical.with_availability(availability);
        }
        self
    }

    /// Resolve a candidate before speculation, delayed work, or native size gates.
    pub async fn is_literal_pointer(&self, bytes: &[u8]) -> Result<bool> {
        if !matches!(crab_git::classify(bytes), crab_git::PointerKind::Crab(_)) {
            return Ok(false);
        }
        self.file_index_lookup.capture_literal_blobs().await?;
        let oid = crab_git::pointer_intent::blob_id(bytes).map_err(std::io::Error::other)?;
        self.file_index_lookup
            .is_literal_blob(&oid.to_string(), bytes.len() as u64)
            .map_err(Into::into)
    }

    pub(crate) async fn require_native_only_operation(
        &self,
        operation: &str,
        cancel: &CancellationToken,
    ) -> Result<()> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(error::CrabError::Cancelled),
            captured = self.file_index_lookup.capture_literal_blobs() => captured?,
        }
        if self.file_index_lookup.has_literal_blobs()? {
            return Err(error::CrabError::Configuration {
                key: operation.to_owned(),
                origin: "this operation does not support repositories containing authenticated literal pointer-shaped Git content".to_owned(),
            });
        }
        Ok(())
    }

    pub(crate) fn shared_file_index_lookup(&self) -> SharedFileIndexLookup {
        self.file_index_lookup.clone()
    }

    /// Reconstruct a single file from its pointer using xet-core's
    /// [`FileReconstructor`].
    ///
    /// The reconstructor drives parallel xorb fetches through the
    /// [`StoreClient`] adapter, reassembles chunks in order, and
    /// respects the shared concurrency budget. Blake3 verification of
    /// the reassembled bytes is performed here (xet-core does not do
    /// it internally).
    ///
    /// Reconstruct a file from its pointer bytes, returning the full
    /// content. This is the public entry point used by the filter-process
    /// smudge path for inline (non-lazy) reconstruction.
    ///
    /// Parses the pointer, delegates to [`reconstruct_file`], and returns
    /// the byte-identical original content (blake3-verified).
    pub async fn reconstruct_from_pointer(&self, pointer_bytes: &[u8]) -> Result<Vec<u8>> {
        self.canonical
            .reconstruct_from_pointer(pointer_bytes)
            .await
            .map_err(Into::into)
    }

    /// Reconstruct a file from its pointer and stream the bytes
    /// directly into `dest`, verifying the blake3 hash on the fly.
    ///
    /// Memory bound is independent of file size: the reconstructor
    /// writes chunks into a tee writer that forwards them to the
    /// destination file and feeds them into a
    /// [`blake3::Hasher`] incrementally. Peak RSS during a
    /// reconstruction is dominated by the xet-core chunk pipeline
    /// itself (bounded by the shared [`AdaptiveConcurrencyController`]
    /// and the xorb-chunk LRU), not by a whole-file `Vec<u8>`.
    ///
    /// Integrity: the hasher is finalised after
    /// [`FileReconstructor::reconstruct_to_writer`] returns and
    /// compared against [`Pointer::file_hash`]. A mismatch deletes
    /// the destination file before returning so a caller that
    /// catches the error does not leave a half-corrupt file on disk
    /// under the target path.
    ///
    /// Atomicity: the write is not atomic on its own — we call
    /// `File::create(dest)`, which truncates. Callers that need
    /// atomic replacement should write to a sibling path and
    /// `rename(2)` on success. Keeping the semantics simple here
    /// mirrors `reconstruct_file` and matches what the CLI's
    /// `crab hydrate` actually wants (atomic write is a higher-
    /// layer concern around this primitive).
    ///
    /// # Returns
    ///
    /// Number of bytes written to `dest`. Guaranteed to equal
    /// `ptr.size` on a successful call — the blake3 check fails
    /// first if the size is off, so a successful return also
    /// witnesses size agreement.
    ///
    /// # Errors
    ///
    /// - [`error::CrabError::Io`] for destination-file failures
    ///   (can't create, partial write, flush failure). The
    ///   destination is removed on any post-create failure to
    ///   prevent half-written content from sticking around under
    ///   the target path.
    /// - [`error::CrabError::HashMismatch`] when the reconstructed
    ///   bytes hash to a different blake3 than the pointer declares.
    ///   The destination is removed.
    /// - Anything
    ///   [`xet_data::file_reconstruction::FileReconstructor::reconstruct_to_writer`]
    ///   can return (network failures, missing chunks, shard
    ///   resolution errors). The destination is removed.
    pub async fn reconstruct_to_path(&self, ptr: &Pointer, dest: &std::path::Path) -> Result<u64> {
        self.reconstruct_to_path_with_progress(ptr, dest, None)
            .await
    }

    /// Reconstruct a file using a caller-captured immutable file-index view.
    pub(crate) async fn reconstruct_to_path_with_lookup(
        &self,
        ptr: &Pointer,
        dest: &std::path::Path,
        file_index_lookup: &SharedFileIndexLookup,
    ) -> Result<u64> {
        let file = std::fs::File::create(dest).map_err(error::CrabError::Io)?;
        self.reconstruct_to_open_file(
            ptr,
            file,
            dest,
            None,
            Some(file_index_lookup),
            CancellationToken::new(),
        )
        .await
    }

    /// Reconstruct a file from its pointer into an arbitrary blocking writer.
    pub async fn reconstruct_to_writer<W>(&self, ptr: &Pointer, writer: W) -> Result<u64>
    where
        W: Write + Send + 'static,
    {
        self.reconstruct_to_writer_with(ptr, writer, None, &CancellationToken::new())
            .await
    }

    /// Reconstruct a file into a writer using a caller-captured immutable file-index view.
    pub(crate) async fn reconstruct_to_writer_with_lookup<W>(
        &self,
        ptr: &Pointer,
        writer: W,
        file_index_lookup: &SharedFileIndexLookup,
    ) -> Result<u64>
    where
        W: Write + Send + 'static,
    {
        self.reconstruct_to_writer_with(
            ptr,
            writer,
            Some(file_index_lookup),
            &CancellationToken::new(),
        )
        .await
    }

    async fn reconstruct_to_writer_with<W>(
        &self,
        ptr: &Pointer,
        writer: W,
        file_index_lookup: Option<&SharedFileIndexLookup>,
        cancel: &CancellationToken,
    ) -> Result<u64>
    where
        W: Write + Send + 'static,
    {
        self.canonical
            .reconstruct_to_writer_with_cancel(ptr, writer, file_index_lookup, cancel)
            .await
            .map_err(Into::into)
    }

    async fn reconstruct_to_path_with_progress(
        &self,
        ptr: &Pointer,
        dest: &std::path::Path,
        progress: Option<Arc<HydrateProgress>>,
    ) -> Result<u64> {
        let file = std::fs::File::create(dest).map_err(error::CrabError::Io)?;
        self.reconstruct_to_open_file(ptr, file, dest, progress, None, CancellationToken::new())
            .await
    }

    async fn reconstruct_to_atomic_path_with_cancel(
        &self,
        ptr: &Pointer,
        dest: &std::path::Path,
        progress: Option<Arc<HydrateProgress>>,
        file_index_lookup: Option<&SharedFileIndexLookup>,
        cancel: CancellationToken,
    ) -> Result<VerifiedWrite> {
        error::check_cancelled(&cancel)?;
        let parent = dest.parent().unwrap_or(Path::new("."));
        ensure_atomic_reconstruction_space(parent, ptr.size)?;
        let tmp = tempfile::NamedTempFile::new_in(parent).map_err(error::CrabError::Io)?;
        let tmp_path = tmp.path().to_owned();
        let file = tmp.reopen().map_err(error::CrabError::Io)?;
        let bytes = self
            .reconstruct_to_open_file(
                ptr,
                file,
                &tmp_path,
                progress,
                file_index_lookup,
                cancel.clone(),
            )
            .await?;
        error::check_cancelled(&cancel)?;
        persist_verified_temp(tmp, dest, bytes)
    }

    async fn reconstruct_to_open_file(
        &self,
        ptr: &Pointer,
        file: std::fs::File,
        cleanup_path: &std::path::Path,
        progress: Option<Arc<HydrateProgress>>,
        file_index_lookup: Option<&SharedFileIndexLookup>,
        cancel: CancellationToken,
    ) -> Result<u64> {
        let dest_for_cleanup = cleanup_path.to_owned();
        let tap_state = Arc::new(std::sync::Mutex::new(ProgressWriterState {
            file: Some(file),
            progress,
        }));
        let writer = ProgressWriter {
            shared: tap_state.clone(),
        };
        let cleanup = |err: error::CrabError| -> error::CrabError {
            let _ = std::fs::remove_file(&dest_for_cleanup);
            err
        };
        let result = self
            .canonical
            .reconstruct_to_writer_with_cancel(ptr, writer, file_index_lookup, &cancel)
            .await
            .map_err(error::CrabError::from)
            .map_err(cleanup);
        if let Ok(mut guard) = tap_state.lock() {
            drop(guard.file.take());
        }
        result
    }

    /// Variant of [`Self::reconstruct_to_path`] that accepts raw
    /// pointer bytes.
    ///
    /// Parses the pointer with
    /// [`crab_types::pointer::Pointer::parse`] and delegates.
    /// Handy for call sites that already have the pointer blob in
    /// hand and don't want to re-parse twice.
    pub async fn reconstruct_from_pointer_to_path(
        &self,
        pointer_bytes: &[u8],
        dest: &std::path::Path,
    ) -> Result<u64> {
        let ptr = crab_types::pointer::Pointer::parse(pointer_bytes)?;
        self.reconstruct_to_path(&ptr, dest).await
    }

    /// Reconstruct a byte range of a file from its pointer.
    ///
    /// Returns the bytes covering `[start, end)` of the original file.
    /// Used by the SDK's streaming [`crate::cmd::hydrate::HydrationService`]
    /// to fetch only the chunks overlapping a seek + read. The range
    /// is clamped to the pointer's declared size; `start >= size`
    /// returns an empty buffer, and `end > size` is treated as
    /// `end = size`.
    ///
    /// Unlike `reconstruct_file`, this path does **not** blake3-verify
    /// the returned bytes against the pointer hash — blake3 is a
    /// whole-file digest, and a partial range has no equivalent.
    /// xet-core's `FileReconstructor` still enforces per-chunk
    /// integrity internally, so a tampered chunk on the wire
    /// surfaces as a reconstruction error.
    ///
    /// # Errors
    ///
    /// - [`error::CrabError::Internal`] if range arithmetic is
    ///   malformed (`end < start`).
    /// - Any error
    ///   [`xet_data::file_reconstruction::FileReconstructor::reconstruct_to_writer`]
    ///   can return — network failures, missing chunks, shard
    ///   resolution errors — propagated with the full source chain.
    pub async fn reconstruct_range_from_pointer(
        &self,
        pointer_bytes: &[u8],
        start: u64,
        end: u64,
    ) -> Result<Vec<u8>> {
        self.canonical
            .reconstruct_range_from_pointer(pointer_bytes, start, end)
            .await
            .map_err(Into::into)
    }
}

impl HydrationRuntime {
    async fn hydrate_one(
        &self,
        path: &Path,
        ptr: &Pointer,
        cancel: &CancellationToken,
        progress: Option<&Arc<HydrateProgress>>,
        file_index_lookup: &SharedFileIndexLookup,
    ) -> Result<HydrateOneResult> {
        error::check_cancelled(cancel)?;

        if let Some(progress) = progress {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            progress.set_current_file(&name);
        }

        let file_start = Instant::now();
        if is_already_hydrated(path, ptr, cancel)? {
            tracing::debug!(path = %path.display(), "already hydrated, skipping");
            let result = HydrateFileResult {
                path: path.to_owned(),
                outcome: HydrateFileOutcome::Skipped,
                duration: file_start.elapsed(),
                bytes: ptr.size,
            };
            if let Some(progress) = progress {
                progress.files_done.fetch_add(1, Relaxed);
                progress.bytes_done.fetch_add(ptr.size, Relaxed);
                progress.send_file_result(result.clone());
            }
            return Ok(HydrateOneResult::Skipped(ptr.size));
        }

        let result = self
            .reconstruct_to_atomic_path_with_cancel(
                ptr,
                path,
                progress.cloned(),
                Some(file_index_lookup),
                cancel.clone(),
            )
            .await;
        error::check_cancelled(cancel)?;
        let result = match result {
            Ok(bytes) => Ok(bytes),
            Err(remote_error) => match try_hydrate_from_staging(path, ptr, cancel).await {
                Ok(Some(write)) => {
                    if let Some(progress) = progress {
                        progress.add_bytes_done(write.bytes);
                    }
                    Ok(write)
                }
                Ok(None) => Err(remote_error),
                Err(staging_error) => Err(staging_error),
            },
        };

        let result = match result {
            Ok(write) => HydrateOneResult::Hydrated(verified_path(path, ptr, write)),
            Err(e) => {
                tracing::warn!(path = %path.display(), err = %e, "reconstruction failed");
                HydrateOneResult::Failed(e)
            }
        };
        if let Some(progress) = progress {
            let (outcome, bytes) = match &result {
                HydrateOneResult::Hydrated(verified) => {
                    (HydrateFileOutcome::Hydrated, verified.size)
                }
                HydrateOneResult::Skipped(bytes) => (HydrateFileOutcome::Skipped, *bytes),
                HydrateOneResult::Failed(_) => (HydrateFileOutcome::Failed, 0),
            };
            progress.files_done.fetch_add(1, Relaxed);
            progress.send_file_result(HydrateFileResult {
                path: path.to_owned(),
                outcome,
                duration: file_start.elapsed(),
                bytes,
            });
        }
        Ok(result)
    }
}

enum HydrateOneResult {
    Hydrated(crate::cache::add_validation::VerifiedPath),
    Skipped(u64),
    Failed(error::CrabError),
}

impl Hydrator for HydrationRuntime {
    fn select_candidates<'a>(
        &'a self,
        candidates: Vec<PointerCandidate>,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<(PathBuf, Pointer)>>> + Send + 'a>> {
        Box::pin(async move {
            error::check_cancelled(cancel)?;
            if candidates.is_empty() {
                return Ok(Vec::new());
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(error::CrabError::Cancelled),
                captured = self.file_index_lookup.capture_literal_blobs() => captured?,
            }
            let mut selected = Vec::new();
            for candidate in candidates {
                error::check_cancelled(cancel)?;
                if !self
                    .file_index_lookup
                    .is_literal_blob(&candidate.oid.to_string(), candidate.git_size)?
                {
                    selected.push(candidate.into_managed());
                }
            }
            Ok(selected)
        })
    }

    fn shutdown(&self) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async {
            self.file_index_lookup
                .clone()
                .close()
                .await
                .map_err(Into::into)
        })
    }

    fn hydrate_batch<'a>(
        &'a self,
        items: &'a [(PathBuf, Pointer)],
        cancel: &'a CancellationToken,
        progress: Option<&'a Arc<HydrateProgress>>,
    ) -> Pin<Box<dyn Future<Output = Result<HydrateSummary>> + Send + 'a>> {
        Box::pin(async move {
            let file_index_lookup = self.shared_file_index_lookup();
            let result = async {
                let mut summary = HydrateSummary::default();
                let mut remaining = items.iter();
                let mut results = FuturesUnordered::new();
                for (path, ptr) in remaining.by_ref().take(self.file_concurrency) {
                    results.push(self.hydrate_one(path, ptr, cancel, progress, &file_index_lookup));
                }

                // Refill the bounded set as each file completes. Fixed-size waves
                // leave download slots idle behind one large straggler.
                while let Some(result) = results.next().await {
                    match result? {
                        HydrateOneResult::Hydrated(verified) => {
                            summary.hydrated += 1;
                            summary.bytes_written += verified.size;
                            summary.verified_paths.push(verified);
                        }
                        HydrateOneResult::Skipped(bytes) => {
                            summary.skipped += 1;
                            summary.bytes_skipped += bytes;
                        }
                        HydrateOneResult::Failed(source) => summary.record_failure(source),
                    }
                    if let Some((path, ptr)) = remaining.next() {
                        results.push(self.hydrate_one(
                            path,
                            ptr,
                            cancel,
                            progress,
                            &file_index_lookup,
                        ));
                    }
                }

                Ok(summary)
            }
            .await;

            result
        })
    }
}

struct ProgressWriterState {
    file: Option<std::fs::File>,
    progress: Option<Arc<HydrateProgress>>,
}

struct ProgressWriter {
    shared: Arc<std::sync::Mutex<ProgressWriterState>>,
}

impl std::io::Write for ProgressWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut guard = self
            .shared
            .lock()
            .map_err(|_| std::io::Error::other("progress writer mutex poisoned"))?;
        let written = guard
            .file
            .as_mut()
            .ok_or_else(|| std::io::Error::other("progress writer destination already taken"))?
            .write(buf)?;
        if let Some(progress) = &guard.progress {
            progress.add_bytes_done(written as u64);
        }
        Ok(written)
    }

    fn write_vectored(&mut self, bufs: &[std::io::IoSlice<'_>]) -> std::io::Result<usize> {
        let mut guard = self
            .shared
            .lock()
            .map_err(|_| std::io::Error::other("progress writer mutex poisoned"))?;
        let written = guard
            .file
            .as_mut()
            .ok_or_else(|| std::io::Error::other("progress writer destination already taken"))?
            .write_vectored(bufs)?;
        if let Some(progress) = &guard.progress {
            progress.add_bytes_done(written as u64);
        }
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut guard = self
            .shared
            .lock()
            .map_err(|_| std::io::Error::other("progress writer mutex poisoned"))?;
        match guard.file.as_mut() {
            Some(file) => file.flush(),
            // Dropped already — nothing to flush. Treat as success
            // so a late `flush` call from the reconstructor's
            // shutdown path doesn't trip a spurious error.
            None => Ok(()),
        }
    }
}

fn ensure_atomic_reconstruction_space(parent: &Path, needed: u64) -> Result<()> {
    if let Some(available) = crate::workflow::cache::available_disk_space(parent)
        && available < needed
    {
        return Err(error::CrabError::InsufficientSpace { needed, available });
    }
    Ok(())
}

/// Stub hydrator that writes pointer bytes back unchanged.
///
/// Useful for testing the walk/filter/atomic-write machinery without
/// requiring a real smudge pipeline. Exercises the full atomic-write
/// path (tempfile → rename) so crash-safety is validated.
pub struct StubHydrator;

impl Hydrator for StubHydrator {
    fn select_candidates<'a>(
        &'a self,
        candidates: Vec<PointerCandidate>,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<(PathBuf, Pointer)>>> + Send + 'a>> {
        Box::pin(async move {
            error::check_cancelled(cancel)?;
            Ok(candidates
                .into_iter()
                .map(PointerCandidate::into_managed)
                .collect())
        })
    }

    fn hydrate_batch<'a>(
        &'a self,
        items: &'a [(PathBuf, Pointer)],
        cancel: &'a CancellationToken,
        progress: Option<&'a Arc<HydrateProgress>>,
    ) -> Pin<Box<dyn Future<Output = Result<HydrateSummary>> + Send + 'a>> {
        Box::pin(async move {
            let mut summary = HydrateSummary::default();

            for (path, ptr) in items {
                error::check_cancelled(cancel)?;

                let file_start = Instant::now();

                if is_already_hydrated(path, ptr, cancel)? {
                    debug!(path = %path.display(), "already hydrated, skipping");
                    summary.skipped += 1;
                    summary.bytes_skipped += ptr.size;
                    if let Some(p) = progress {
                        p.files_done.fetch_add(1, Relaxed);
                        p.bytes_done.fetch_add(ptr.size, Relaxed);
                        p.send_file_result(HydrateFileResult {
                            path: path.clone(),
                            outcome: HydrateFileOutcome::Skipped,
                            duration: file_start.elapsed(),
                            bytes: ptr.size,
                        });
                    }
                    continue;
                }

                let content = ptr.serialize();
                match atomic_write(path, &content) {
                    Ok(()) => {
                        let bytes = content.len() as u64;
                        summary.hydrated += 1;
                        summary.bytes_written += bytes;
                        if let Some(p) = progress {
                            p.files_done.fetch_add(1, Relaxed);
                            p.bytes_done.fetch_add(bytes, Relaxed);
                            p.send_file_result(HydrateFileResult {
                                path: path.clone(),
                                outcome: HydrateFileOutcome::Hydrated,
                                duration: file_start.elapsed(),
                                bytes,
                            });
                        }
                    }
                    Err(e) => {
                        debug!(path = %path.display(), err = %e, "failed to hydrate file");
                        summary.record_failure(e);
                        if let Some(p) = progress {
                            p.files_done.fetch_add(1, Relaxed);
                            p.send_file_result(HydrateFileResult {
                                path: path.clone(),
                                outcome: HydrateFileOutcome::Failed,
                                duration: file_start.elapsed(),
                                bytes: 0,
                            });
                        }
                    }
                }
            }

            Ok(summary)
        })
    }
}

/// Verify a file that became hydrated after pointer discovery.
fn is_already_hydrated(path: &Path, ptr: &Pointer, cancel: &CancellationToken) -> Result<bool> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(false);
    };

    if meta.len() != ptr.size {
        return Ok(false);
    }

    // If the file parses as a pointer it hasn't been hydrated yet.
    if !matches!(is_working_tree_pointer(path), Ok(false)) {
        return Ok(false);
    }
    let mut file = std::fs::File::open(path)?;
    Ok(hash_file_blake3_cancellable(&mut file, cancel)? == ptr.file_hash)
}

/// Write `content` to `dest` atomically via a sibling tempfile and rename.
///
/// The tempfile is created in the same directory as `dest` so the rename
/// is guaranteed to be on the same filesystem (no cross-device link error).
///
/// SIGINT safety: if the process is interrupted during `write_all`, the
/// `NamedTempFile` is dropped and its destructor removes the tempfile.
/// The final path is only updated by `persist()` (an atomic rename), so
/// a signal can never leave a half-written file at `dest`.
fn atomic_write(dest: &Path, content: &[u8]) -> Result<()> {
    atomic_write_with_progress(dest, content, None).map(|_| ())
}

fn atomic_write_with_progress(
    dest: &Path,
    content: &[u8],
    progress: Option<&Arc<HydrateProgress>>,
) -> Result<crate::cmd::stream_stage::VerifiedIndexStat> {
    let parent = dest.parent().unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    for chunk in content.chunks(1024 * 1024) {
        tmp.write_all(chunk)?;
        if let Some(p) = progress {
            p.add_bytes_done(chunk.len() as u64);
        }
    }
    persist_verified_temp(tmp, dest, content.len() as u64).map(|write| write.index_stat)
}

fn persist_verified_temp(
    mut tmp: tempfile::NamedTempFile,
    dest: &Path,
    bytes: u64,
) -> Result<VerifiedWrite> {
    tmp.flush()?;
    preserve_destination_permissions(dest, tmp.as_file())?;
    crate::git::worktree::age_filter_output_mtime(tmp.as_file());
    let verified_stat = crate::cmd::stream_stage::VerifiedIndexStat::from_file(tmp.as_file())
        .ok_or_else(|| error::CrabError::Internal("stat verified hydration tempfile".to_owned()))?;
    if verified_stat.len != bytes {
        return Err(error::CrabError::Internal(format!(
            "verified hydration size mismatch for {}: expected {bytes}, got {}",
            dest.display(),
            verified_stat.len
        )));
    }
    // Rust's rename supports replacing an open destination on Windows.
    // Keep tempfile's Windows attribute normalization, and retain cleanup
    // ownership until the atomic replacement succeeds.
    let mut temporary_path = tempfile::TempPath::try_from_path(tmp.path().to_path_buf())?;
    let (file, _) = tmp.keep().map_err(|error| error.error)?;
    std::fs::rename(&temporary_path, dest)?;
    temporary_path.disable_cleanup(true);
    published_write(&file, verified_stat)
}

fn published_write(
    file: &std::fs::File,
    verified: crate::cmd::stream_stage::VerifiedIndexStat,
) -> Result<VerifiedWrite> {
    let published = crate::cmd::stream_stage::VerifiedIndexStat::from_file(file)
        .ok_or_else(|| error::CrabError::Internal("stat published hydration file".to_owned()))?;
    // Rename can change ctime, but not the verified payload's other stat fields.
    // A competing rename may replace the pathname; never adopt its inode/stat.
    // Git/cache consumers revalidate this descriptor proof against their path.
    let mut comparable = published;
    comparable.stat.ctime = verified.stat.ctime;
    if comparable != verified {
        return Err(error::CrabError::Internal(
            "verified hydration file changed during publication".to_owned(),
        ));
    }
    Ok(VerifiedWrite {
        bytes: verified.len,
        index_stat: published,
    })
}

fn preserve_destination_permissions(dest: &Path, temporary: &std::fs::File) -> Result<()> {
    match std::fs::metadata(dest) {
        Ok(metadata) => temporary
            .set_permissions(metadata.permissions())
            .map_err(Into::into),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

// Git clean delegates a verified recipe before Git accepts its index update.
// The canonical reader pins those retained bytes without granting push authority.
async fn try_hydrate_from_staging(
    dest: &Path,
    ptr: &Pointer,
    cancel: &CancellationToken,
) -> Result<Option<VerifiedWrite>> {
    let Some(parent) = dest.parent() else {
        return Ok(None);
    };
    // Export destinations outside a worktree have no staging candidate. Keep
    // the original remote failure there; discovery/setup failures still fail.
    let context = match crab_git::worktree::WorktreeContext::resolve_from_path(parent) {
        Ok(context) => WorktreeContext::from(context),
        Err(crab_git::worktree::WorktreeError::Discover {
            source:
                gix_discover::upwards::Error::NoGitRepository { .. }
                | gix_discover::upwards::Error::NoGitRepositoryWithinCeiling { .. }
                | gix_discover::upwards::Error::NoGitRepositoryWithinFs { .. },
            ..
        }) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let Some(reader) = crab_staging::StagedFileReader::open_with_cancel(
        context.shared_staging_dir(),
        MerkleHash::from(ptr.file_hash),
        ptr.size,
        cancel,
    )
    .await?
    else {
        return Ok(None);
    };
    let tmp = tempfile::NamedTempFile::new_in(parent)?;
    let written = reader.reconstruct_to_path(tmp.path(), cancel).await?;
    error::check_cancelled(cancel)?;
    let verified = persist_verified_temp(tmp, dest, written)?;
    debug!(path = %dest.display(), bytes = written, "hydrated unpushed pointer from local staging");
    Ok(Some(verified))
}

/// Result of attempting to recover a single pointer from a local source.
#[derive(Debug)]
enum RecoverOutcome {
    /// Candidate found and matched the pointer's blake3 hash. Bytes
    /// have already been written to `dest` (atomic rename completed).
    Recovered { write: VerifiedWrite },
    /// No candidate file at the resolved path — fall through to remote.
    NoCandidate,
    /// Candidate was found but its content does not match the pointer's
    /// `file_hash`. We never overwrite `dest` with mismatched content;
    /// the caller falls through to the remote hydrate path. The actual
    /// hash is logged for diagnostics.
    HashMismatch,
}

/// Resolve the candidate path for a single pointer under `recover_from`.
///
/// When `recover_from` is a regular file, only one pointer can match it
/// (callers enforce this when `to_hydrate.len() > 1`). When
/// `recover_from` is a directory, the candidate is `<dir>/<basename>`.
/// Returns `None` when neither shape applies (e.g. the path doesn't
/// exist, or it's a directory and the basename can't be derived).
fn resolve_recover_candidate(recover_from: &Path, dest: &Path) -> Option<PathBuf> {
    let meta = std::fs::metadata(recover_from).ok()?;
    if meta.is_file() {
        Some(recover_from.to_path_buf())
    } else if meta.is_dir() {
        let name = dest.file_name()?;
        Some(recover_from.join(name))
    } else {
        None
    }
}

/// Try to recover a single pointer from a local source path.
///
/// On match, copies the candidate to `dest` via the same
/// tempfile-then-rename dance [`atomic_write`] uses, so an interrupt
/// mid-copy never leaves a half-written file at the destination.
///
/// On mismatch (or no candidate present), returns the appropriate
/// [`RecoverOutcome`] without touching `dest`.
fn try_recover_one(recover_from: &Path, dest: &Path, ptr: &Pointer) -> Result<RecoverOutcome> {
    let Some(candidate) = resolve_recover_candidate(recover_from, dest) else {
        return Ok(RecoverOutcome::NoCandidate);
    };
    if !candidate.exists() {
        return Ok(RecoverOutcome::NoCandidate);
    }

    let candidate_size = std::fs::metadata(&candidate)
        .map(|m| m.len())
        .unwrap_or_default();
    if candidate_size != ptr.size {
        debug!(
            candidate = %candidate.display(),
            candidate_size,
            expected_size = ptr.size,
            "recover-from: candidate size mismatch, skipping"
        );
        return Ok(RecoverOutcome::HashMismatch);
    }

    // Copy and hash the exact published bytes in one bounded pass. Hashing the
    // source first and reopening it for copy leaves a TOCTOU window and doubles
    // source I/O for large recovery files.
    use std::io::Read;
    let parent = dest.parent().unwrap_or(Path::new("."));
    let mut src = std::fs::File::open(&candidate).map_err(error::CrabError::Io)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(error::CrabError::Io)?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut bytes = 0u64;
    loop {
        let read = src.read(&mut buffer).map_err(error::CrabError::Io)?;
        if read == 0 {
            break;
        }
        tmp.write_all(&buffer[..read])?;
        hasher.update(&buffer[..read]);
        bytes = bytes
            .checked_add(read as u64)
            .ok_or_else(|| error::CrabError::Internal("recovery size overflow".to_owned()))?;
    }
    let actual_hash = *hasher.finalize().as_bytes();
    if bytes != ptr.size || actual_hash != ptr.file_hash {
        debug!(
            candidate = %candidate.display(),
            expected_hash = %crab_types::pointer::hex_encode(&ptr.file_hash),
            actual_hash = %crab_types::pointer::hex_encode(&actual_hash),
            "recover-from: candidate changed or hash mismatched during copy"
        );
        return Ok(RecoverOutcome::HashMismatch);
    }
    let write = persist_verified_temp(tmp, dest, bytes)?;

    debug!(
        candidate = %candidate.display(),
        dest = %dest.display(),
        bytes,
        "recover-from: hash verified and copied to working tree"
    );
    Ok(RecoverOutcome::Recovered { write })
}

/// Walk the to-hydrate list, attempting `--recover-from` recovery for
/// each pointer, and return the residual list (those that could not be
/// recovered locally) along with summary counters for what was.
///
/// Pointers that recover successfully are removed from the residual
/// list — the normal hydrator never sees them and the remote is never
/// consulted. Pointers with no candidate fall through unchanged. A
/// hash-mismatch is treated as "no candidate" (we don't overwrite a
/// hydrated file with content that doesn't match its pointer); a
/// debug-level log records the mismatch for diagnosis.
///
/// Cancellation is honored at the per-pointer boundary so a `Ctrl-C`
/// during a large recovery run cuts in cleanly.
fn run_recover_phase(
    recover_from: &Path,
    to_hydrate: Vec<(PathBuf, Pointer)>,
    cancel: &CancellationToken,
    progress: Option<&Arc<HydrateProgress>>,
) -> Result<(Vec<(PathBuf, Pointer)>, RecoverPhaseStats)> {
    let mut residual = Vec::with_capacity(to_hydrate.len());
    let mut stats = RecoverPhaseStats::default();

    for (path, ptr) in to_hydrate {
        error::check_cancelled(cancel)?;

        if is_already_hydrated(&path, &ptr, cancel)? {
            // Defer to the normal hydrator's skip path so the summary
            // accounting stays in one place.
            residual.push((path, ptr));
            continue;
        }

        if let Some(p) = progress {
            p.set_current_file(&path.file_name().map_or_else(
                || path.to_string_lossy().into_owned(),
                |n| n.to_string_lossy().into_owned(),
            ));
        }

        let file_start = Instant::now();
        match try_recover_one(recover_from, &path, &ptr)? {
            RecoverOutcome::Recovered { write } => {
                stats.recovered += 1;
                stats.bytes_recovered += write.bytes;
                stats.verified_paths.push(verified_path(&path, &ptr, write));
                if let Some(p) = progress {
                    p.files_done.fetch_add(1, Relaxed);
                    p.bytes_done.fetch_add(write.bytes, Relaxed);
                    p.send_file_result(HydrateFileResult {
                        path: path.clone(),
                        outcome: HydrateFileOutcome::Hydrated,
                        duration: file_start.elapsed(),
                        bytes: write.bytes,
                    });
                }
                info!(
                    path = %path.display(),
                    bytes = write.bytes,
                    "recovered from local source"
                );
            }
            RecoverOutcome::NoCandidate | RecoverOutcome::HashMismatch => {
                residual.push((path, ptr));
            }
        }
    }

    Ok((residual, stats))
}

#[derive(Debug, Default)]
struct RecoverPhaseStats {
    recovered: u64,
    bytes_recovered: u64,
    verified_paths: Vec<crate::cache::add_validation::VerifiedPath>,
}

const MAX_COW_CANDIDATES_PER_POINTER: usize = 8;
type CowPointerKey = ([u8; 32], u64);

#[derive(Debug, Default)]
struct CowCandidateIndex {
    by_pointer: HashMap<CowPointerKey, Vec<PathBuf>>,
}

impl CowCandidateIndex {
    fn candidates(&self, pointer: &Pointer) -> &[PathBuf] {
        self.by_pointer
            .get(&(pointer.file_hash, pointer.size))
            .map_or(&[], Vec::as_slice)
    }

    fn insert(&mut self, pointer: &Pointer, path: PathBuf) {
        let candidates = self
            .by_pointer
            .entry((pointer.file_hash, pointer.size))
            .or_default();
        if candidates.len() < MAX_COW_CANDIDATES_PER_POINTER {
            candidates.push(path);
        }
    }
}

fn safe_cached_candidate(root: &Path, canonical_root: &Path, relative: &str) -> Option<PathBuf> {
    let relative = Path::new(relative);
    if relative.as_os_str().is_empty()
        || relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }

    let mut candidate = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        candidate.push(name);
        let metadata = std::fs::symlink_metadata(&candidate).ok()?;
        if metadata.file_type().is_symlink() {
            return None;
        }
    }

    let metadata = std::fs::symlink_metadata(&candidate).ok()?;
    if !metadata.file_type().is_file() {
        return None;
    }
    let canonical_candidate = std::fs::canonicalize(&candidate).ok()?;
    canonical_candidate
        .starts_with(canonical_root)
        .then_some(candidate)
}

/// Build one advisory index from sibling worktree caches. Cache entries only
/// locate candidates; a cloned destination is always hashed before publication.
fn sibling_cow_candidates(root: &Path) -> CowCandidateIndex {
    let current_context = match WorktreeContext::resolve_from_path(root) {
        Ok(context) => context,
        Err(error) => {
            debug!(error = %error, "CoW candidate discovery unavailable outside a worktree");
            return CowCandidateIndex::default();
        }
    };
    let current_identity = normalize_identity_path(&current_context.current_worktree_root);
    let output = match Command::new("git")
        .args(["-C"])
        .arg(&current_context.current_worktree_root)
        .args(["worktree", "list", "--porcelain", "-z"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .output()
    {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            debug!(status = %output.status, "git worktree list failed during CoW discovery");
            return CowCandidateIndex::default();
        }
        Err(error) => {
            debug!(error = %error, "could not list sibling worktrees for CoW discovery");
            return CowCandidateIndex::default();
        }
    };
    let records = match parse_worktree_list_porcelain(&output.stdout, true) {
        Ok(records) => records,
        Err(error) => {
            debug!(error = %error, "could not parse sibling worktrees for CoW discovery");
            return CowCandidateIndex::default();
        }
    };

    let mut index = CowCandidateIndex::default();
    for record in records {
        if record.bare || record.prunable {
            continue;
        }
        let worktree_root = PathBuf::from(record.path);
        if !worktree_root.is_dir() || normalize_identity_path(&worktree_root) == current_identity {
            continue;
        }
        let context = match WorktreeContext::resolve_from_path(&worktree_root) {
            Ok(context) => context,
            Err(error) => {
                debug!(path = %worktree_root.display(), error = %error, "ignoring unresolvable CoW sibling");
                continue;
            }
        };
        let cache_path = crate::cache::hydrated_pointer::cache_path_for_context(&context);
        let cache = crate::cache::HydratedPointerCache::load_sync(&cache_path);
        let Ok(canonical_root) = std::fs::canonicalize(&worktree_root) else {
            continue;
        };
        for (relative, entry) in cache.entries() {
            let Some(candidate) = safe_cached_candidate(&worktree_root, &canonical_root, relative)
            else {
                continue;
            };
            if !crate::cache::hydrated_pointer::matches_stat(&candidate, entry) {
                continue;
            }
            let Some(pointer_bytes) = crate::cache::hydrated_pointer::decode_pointer(entry) else {
                continue;
            };
            let Ok(pointer) = Pointer::parse(&pointer_bytes) else {
                continue;
            };
            if pointer.size != entry.size {
                continue;
            }
            index.insert(&pointer, candidate);
        }
    }
    index
}

fn hash_file_blake3_cancellable(
    file: &mut std::fs::File,
    cancel: &CancellationToken,
) -> Result<[u8; 32]> {
    use std::io::Read;

    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        error::check_cancelled(cancel)?;
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    error::check_cancelled(cancel)?;
    Ok(*hasher.finalize().as_bytes())
}

fn remove_file_if_present(path: &Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        debug!(path = %path.display(), error = %error, "failed to remove CoW temporary file");
    }
}

/// Clone and verify one candidate without exposing unverified bytes at `dest`.
/// Preparation failures are advisory misses; cancellation and failures after
/// publication propagate because the destination may already have changed.
fn try_cow_clone_candidate(
    source: &Path,
    dest: &Path,
    pointer: &Pointer,
    cancel: &CancellationToken,
) -> Result<Option<VerifiedWrite>> {
    error::check_cancelled(cancel)?;
    let parent = dest.parent().unwrap_or(Path::new("."));
    let reservation = match tempfile::Builder::new()
        .prefix(".crab-cow-")
        .tempfile_in(parent)
    {
        Ok(reservation) => reservation,
        Err(error) => {
            debug!(path = %dest.display(), error = %error, "could not reserve CoW temporary path");
            return Ok(None);
        }
    };
    let temporary = reservation.path().to_path_buf();
    if let Err(error) = reservation.close() {
        debug!(path = %temporary.display(), error = %error, "could not release CoW temporary reservation");
        return Ok(None);
    }

    if let Err(error) = cow_clone::clone_file(source, &temporary) {
        remove_file_if_present(&temporary);
        debug!(source = %source.display(), path = %dest.display(), error = %error, "CoW clone unavailable; falling back to hydration");
        return Ok(None);
    }

    let verified = (|| -> Result<Option<std::fs::File>> {
        error::check_cancelled(cancel)?;
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let mut file = options.open(&temporary)?;
        let metadata = file.metadata()?;
        if !metadata.file_type().is_file() || metadata.len() != pointer.size {
            return Ok(None);
        }
        if hash_file_blake3_cancellable(&mut file, cancel)? != pointer.file_hash {
            return Ok(None);
        }
        Ok(Some(file))
    })();
    let temporary_file = match verified {
        Ok(Some(file)) => file,
        Ok(None) => {
            remove_file_if_present(&temporary);
            debug!(source = %source.display(), path = %dest.display(), "CoW clone verification mismatch; falling back to hydration");
            return Ok(None);
        }
        Err(error::CrabError::Cancelled) => {
            remove_file_if_present(&temporary);
            return Err(error::CrabError::Cancelled);
        }
        Err(error) => {
            remove_file_if_present(&temporary);
            debug!(source = %source.display(), path = %dest.display(), error = %error, "CoW clone verification failed; falling back to hydration");
            return Ok(None);
        }
    };

    let prepare = (|| -> Result<crate::cmd::stream_stage::VerifiedIndexStat> {
        preserve_destination_permissions(dest, &temporary_file)?;
        crate::git::worktree::age_filter_output_mtime(&temporary_file);
        let pre_publish_stat =
            crate::cmd::stream_stage::VerifiedIndexStat::from_file(&temporary_file).ok_or_else(
                || error::CrabError::Internal("stat verified CoW hydration tempfile".to_owned()),
            )?;
        if pre_publish_stat.len != pointer.size {
            return Err(error::CrabError::Internal(format!(
                "verified CoW hydration size mismatch for {}",
                dest.display()
            )));
        }
        Ok(pre_publish_stat)
    })();
    let verified_stat = match prepare {
        Ok(verified_stat) => verified_stat,
        Err(error::CrabError::Cancelled) => {
            remove_file_if_present(&temporary);
            return Err(error::CrabError::Cancelled);
        }
        Err(error) => {
            remove_file_if_present(&temporary);
            debug!(source = %source.display(), path = %dest.display(), error = %error, "CoW clone publication failed; falling back to hydration");
            return Ok(None);
        }
    };
    if let Err(error) = error::check_cancelled(cancel) {
        remove_file_if_present(&temporary);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&temporary, dest) {
        remove_file_if_present(&temporary);
        debug!(source = %source.display(), path = %dest.display(), error = %error, "CoW clone publication failed; falling back to hydration");
        return Ok(None);
    }
    published_write(&temporary_file, verified_stat).map(Some)
}

#[derive(Debug, Default)]
struct CowPhaseStats {
    cloned: u64,
    bytes_cloned: u64,
    verified_paths: Vec<crate::cache::add_validation::VerifiedPath>,
}

async fn run_cow_phase(
    to_hydrate: Vec<(PathBuf, Pointer)>,
    candidates: &CowCandidateIndex,
    cancel: &CancellationToken,
    progress: Option<&Arc<HydrateProgress>>,
) -> Result<(Vec<(PathBuf, Pointer)>, CowPhaseStats)> {
    let mut residual = Vec::with_capacity(to_hydrate.len());
    let mut stats = CowPhaseStats::default();

    for (path, pointer) in to_hydrate {
        error::check_cancelled(cancel)?;
        if is_already_hydrated(&path, &pointer, cancel)? {
            residual.push((path, pointer));
            continue;
        }

        let mut cloned = false;
        for source in candidates.candidates(&pointer) {
            let file_start = Instant::now();
            let source = source.clone();
            let destination = path.clone();
            let pointer_for_clone = pointer.clone();
            let cancel_for_clone = cancel.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                try_cow_clone_candidate(
                    &source,
                    &destination,
                    &pointer_for_clone,
                    &cancel_for_clone,
                )
            })
            .await
            .map_err(|error| {
                error::CrabError::Internal(format!("CoW hydration worker failed: {error}"))
            })??;
            let Some(write) = outcome else {
                continue;
            };

            stats.cloned += 1;
            stats.bytes_cloned += write.bytes;
            stats
                .verified_paths
                .push(verified_path(&path, &pointer, write));
            if let Some(progress) = progress {
                progress.files_done.fetch_add(1, Relaxed);
                progress.bytes_done.fetch_add(write.bytes, Relaxed);
                progress.send_file_result(HydrateFileResult {
                    path: path.clone(),
                    outcome: HydrateFileOutcome::Hydrated,
                    duration: file_start.elapsed(),
                    bytes: write.bytes,
                });
            }
            info!(path = %path.display(), bytes = write.bytes, "hydrated through sibling-worktree CoW clone");
            cloned = true;
            break;
        }
        if !cloned {
            residual.push((path, pointer));
        }
    }

    Ok((residual, stats))
}

/// Format a byte count as a human-readable string with binary units.
fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    const TIB: u64 = 1024 * GIB;

    if bytes >= TIB {
        format!("{:.2} TiB", bytes as f64 / TIB as f64)
    } else if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.2} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.2} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

/// Format a duration as `Xm Ys` or `Xs` for short durations.
fn format_elapsed(elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs();
    if secs >= 60 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// Wipe the speculation database (`access.db`).
///
/// Opens the current worktree's access DB, calls `clear()` to delete all rows
/// from both `access_events` and `co_access`, and prints a confirmation
/// message.
pub fn run_clear_speculation() -> Result<()> {
    let ctx = crate::git::worktree::WorktreeContext::resolve()?;
    let db_path = crate::speculation::access_db::path_for_context(&ctx);

    if !db_path.exists() {
        info!("no speculation database found, nothing to clear");
        println!("No speculation database found.");
        return Ok(());
    }

    let db = crate::speculation::access_db::AccessDb::open(&db_path)?;
    db.clear()?;
    info!(path = %db_path.display(), "speculation database cleared");
    println!("Speculation database cleared.");
    Ok(())
}

/// Run hydration at an explicit root using its resolved storage and restore policy.
///
/// Configured remotes fail closed; only an absent remote selects local staging.
/// Returns selection, reconstruction, filesystem and cancellation errors.
pub async fn run_hydrate(
    root: &Path,
    args: &HydrateArgs,
    config: &Config,
    restore_flags: &crate::cmd::hydrate_restore::RestoreFlags,
    cancel: &CancellationToken,
) -> Result<()> {
    let hydrator = ConfiguredHydrator::new(config, restore_flags, cancel)?;
    let result = run_hydrate_in(root, args, config, &hydrator, cancel).await;
    let cleanup = hydrator.shutdown().await;
    result.and(cleanup)
}

/// Hydrate as a step whose caller owns progress and the terminal result.
pub(crate) async fn hydrate_worktree(
    root: &Path,
    args: &HydrateArgs,
    config: &Config,
    cancel: &CancellationToken,
) -> Result<()> {
    let flags = crate::cmd::hydrate_restore::RestoreFlags::default();
    let hydrator = ConfiguredHydrator::new(config, &flags, cancel)?;
    let result = run_hydrate_in_with_reporting(root, args, config, &hydrator, None, cancel).await;
    let cleanup = hydrator.shutdown().await;
    result.and(cleanup)
}

struct ConfiguredHydrator<'a> {
    config: &'a Config,
    restore_flags: &'a crate::cmd::hydrate_restore::RestoreFlags,
    runtime: tokio::sync::OnceCell<Box<dyn Hydrator>>,
}

impl<'a> ConfiguredHydrator<'a> {
    fn new(
        config: &'a Config,
        restore_flags: &'a crate::cmd::hydrate_restore::RestoreFlags,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        error::check_cancelled(cancel)?;
        resolve_hydrate_remote_url(config)?;
        Ok(Self {
            config,
            restore_flags,
            runtime: tokio::sync::OnceCell::new(),
        })
    }

    async fn runtime(&self, cancel: &CancellationToken) -> Result<&dyn Hydrator> {
        self.runtime
            .get_or_try_init(|| configured_hydrator(self.config, self.restore_flags, cancel))
            .await
            .map(Box::as_ref)
    }
}

impl Hydrator for ConfiguredHydrator<'_> {
    fn select_candidates<'a>(
        &'a self,
        candidates: Vec<PointerCandidate>,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<(PathBuf, Pointer)>>> + Send + 'a>> {
        Box::pin(async move {
            error::check_cancelled(cancel)?;
            if candidates.is_empty() {
                return Ok(Vec::new());
            }
            self.runtime(cancel)
                .await?
                .select_candidates(candidates, cancel)
                .await
        })
    }

    fn shutdown(&self) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            if let Some(runtime) = self.runtime.get() {
                runtime.shutdown().await?;
            }
            Ok(())
        })
    }

    fn hydrate_batch<'a>(
        &'a self,
        items: &'a [(PathBuf, Pointer)],
        cancel: &'a CancellationToken,
        progress: Option<&'a Arc<HydrateProgress>>,
    ) -> Pin<Box<dyn Future<Output = Result<HydrateSummary>> + Send + 'a>> {
        Box::pin(async move {
            error::check_cancelled(cancel)?;
            // Selection and verified local recovery can leave no remote work.
            // Defer provider/auth setup so ordinary eager clones stay offline.
            if items.is_empty() {
                return Ok(HydrateSummary::default());
            }
            self.runtime(cancel)
                .await?
                .hydrate_batch(items, cancel, progress)
                .await
        })
    }
}

async fn configured_hydrator(
    config: &Config,
    restore_flags: &crate::cmd::hydrate_restore::RestoreFlags,
    cancel: &CancellationToken,
) -> Result<Box<dyn Hydrator>> {
    error::check_cancelled(cancel)?;
    if let Some(parsed) = resolve_hydrate_remote_url(config)? {
        let selection =
            crate::replication::select_read_store(config, &parsed, "hydrate", cancel).await?;
        if let crate::replication::ReadSource::Replica { name } = &selection.source {
            debug!(replica = %name, "selected read replica for hydrate");
        }
        let restore_store = selection.store.clone();
        let restore_repo_prefix = selection.router.repo_prefix().to_owned();
        let caching_store = crab_cache_store::CachingStore::new(selection.store, &config.cache)?;
        let mut hydrator =
            crate::read::build_cli_hydrator(caching_store, selection.router, config)?;
        let requested_restore = restore_flags.resolve_auto_restore(config.hydrate.auto_restore);
        if restore_flags.restore && !config.tier.enabled {
            return Err(error::CrabError::Configuration {
                key: "tier.enabled is false; cannot restore archived xorbs".into(),
                origin: "hydrate --restore".into(),
            });
        }
        if config.tier.enabled {
            let orchestrator = if requested_restore {
                let mut options = crate::tier::runtime::restore_options_from_config(config)?;
                if let Some(tier) = &restore_flags.restore_tier {
                    options.tier = crate::tier::runtime::parse_restore_tier(tier)?;
                }
                if let Some(days) = restore_flags.restore_duration_days {
                    options.duration = Duration::from_secs(u64::from(days) * 86_400);
                }
                let backend = crate::tier::runtime::build_restore_backend_for_store(
                    config,
                    &restore_store,
                    &restore_repo_prefix,
                )
                .await?;
                Some(Arc::new(
                    crate::tier::restore::RestoreOrchestrator::with_options(
                        backend,
                        config.tier.restore_max_concurrency,
                        Duration::from_secs(config.tier.restore_timeout_secs),
                        options,
                    ),
                ))
            } else {
                None
            };
            hydrator = hydrator.with_restore_gate(orchestrator, requested_restore, true);
        } else {
            hydrator = hydrator.with_restore_gate(None, false, false);
        }
        error::check_cancelled(cancel)?;
        return Ok(Box::new(hydrator));
    }

    // Local unpublished staging remains readable without a configured remote.
    // Never enter this path after a configured provider or replica fails.
    let ctx = AppContext::new(config.clone(), cancel.clone());
    Ok(Box::new(SmudgeSessionHydrator::new(ctx)))
}

/// Hydrate an already selected inventory without interpreting paths as patterns.
///
/// Paths are absolute members of `root`; pointers carry the selected identity.
/// Return verified batch counts to pull, which owns the terminal machine result.
pub(crate) async fn hydrate_selected(
    root: &Path,
    selected: Vec<PointerCandidate>,
    config: &Config,
    mode: OutputMode,
    cancel: &CancellationToken,
) -> Result<HydrateSummary> {
    error::check_cancelled(cancel)?;
    if selected.is_empty() {
        return Ok(HydrateSummary::default());
    }
    let flags = crate::cmd::hydrate_restore::RestoreFlags::default();
    let hydrator = ConfiguredHydrator::new(config, &flags, cancel)?;
    let result = run_selected_hydration(
        root,
        selected,
        &hydrator,
        HydrateReporting {
            mode: (!mode.is_machine()).then_some(mode),
            manifest: false,
            recover_from: None,
            pending_hydration: None,
        },
        cancel,
    )
    .await;
    let cleanup = hydrator.shutdown().await;
    match (result, cleanup) {
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
        (Ok(summary), Ok(())) => Ok(summary),
    }
}

/// Parse the configured hydration remote, distinguishing absence from invalid policy.
pub fn resolve_hydrate_remote_url(config: &Config) -> Result<Option<crate::git::url::CrabUrl>> {
    if let Some(checkout) = crate::auth::cdn_checkout::Checkout::load()? {
        return Ok(Some(checkout.source_url().into()));
    }
    let Some(url) = config.remote_url.as_deref() else {
        return Ok(None);
    };
    if url.trim().is_empty() {
        return Err(error::CrabError::Configuration {
            key: "remote.url".into(),
            origin: "crab.toml contains an empty [remote].url".into(),
        });
    }
    crate::git::url::CrabUrl::parse(url).map(Some)
}

/// Hydrate implementation that accepts an explicit root directory and hydrator.
pub async fn run_hydrate_in(
    root: &Path,
    args: &HydrateArgs,
    config: &Config,
    hydrator: &dyn Hydrator,
    cancel: &CancellationToken,
) -> Result<()> {
    run_hydrate_in_with_reporting(root, args, config, hydrator, Some(args.mode), cancel).await
}

async fn run_hydrate_in_with_reporting(
    root: &Path,
    args: &HydrateArgs,
    config: &Config,
    hydrator: &dyn Hydrator,
    mode: Option<OutputMode>,
    cancel: &CancellationToken,
) -> Result<()> {
    let pending_hydration = pending_worktree_hydration(root, args)?;
    let args = pending_hydration
        .as_ref()
        .map_or(args, |pending| &pending.args);

    // When a manifest or profile is provided, resolve it into a set of
    // paths/globs and use those as the hydrate filter instead of the
    // normal pattern resolution. --manifest, --manifest-ref, and
    // --profile are mutually exclusive (enforced by clap).
    let manifest_entries = resolve_manifest(args, root)?;

    let filter = if manifest_entries.is_some() {
        // Manifest mode: match everything — filtering is done by the
        // manifest entries themselves during the walk.
        Some(build_all_filter()?)
    } else {
        resolve_patterns(args, config)?
    };

    let Some(filter) = filter else {
        if mode == Some(OutputMode::Text) {
            print_help();
        }
        return Ok(());
    };

    let mut to_hydrate: Vec<PointerCandidate> = Vec::new();
    let manifest_filter;
    let selection_filter = if let Some(ref entries) = manifest_entries {
        manifest_filter = build_manifest_filter(entries, &args.exclude)?;
        &manifest_filter
    } else {
        &filter
    };

    let tracked = TrackedClassifier::open(root)?;
    if tracked.is_empty() {
        debug!("no crab-tracked attributes found in working tree");
    } else {
        debug!("loaded crab-tracked attributes");
        walk_and_parse_pointers(
            root,
            root,
            &tracked,
            selection_filter,
            cancel,
            &mut to_hydrate,
        )?;
        if let Some(ref entries) = manifest_entries {
            info!(
                manifest_entries = entries.len(),
                matched_files = to_hydrate.len(),
                "manifest: resolved entries to pointer files"
            );
        }
    }

    collect_index_pointers(root, selection_filter, cancel, &mut to_hydrate)?;

    run_selected_hydration(
        root,
        to_hydrate,
        hydrator,
        HydrateReporting {
            mode,
            manifest: manifest_entries.is_some(),
            recover_from: args.recover_from.as_deref(),
            pending_hydration: pending_hydration.as_ref(),
        },
        cancel,
    )
    .await
    .map(|_| ())
}

struct HydrateReporting<'a> {
    mode: Option<OutputMode>,
    manifest: bool,
    recover_from: Option<&'a Path>,
    pending_hydration: Option<&'a PendingWorktreeHydration>,
}

async fn run_selected_hydration(
    root: &Path,
    candidates: Vec<PointerCandidate>,
    hydrator: &dyn Hydrator,
    reporting: HydrateReporting<'_>,
    cancel: &CancellationToken,
) -> Result<HydrateSummary> {
    let to_hydrate = hydrator.select_candidates(candidates, cancel).await?;
    let HydrateReporting {
        mode,
        manifest,
        recover_from,
        pending_hydration,
    } = reporting;
    if to_hydrate.is_empty() {
        if let Some(pending) = pending_hydration.as_ref() {
            mark_pending_worktree_hydration_applied(root, &pending.policy)?;
        }
        if let Some(mode) = mode {
            emit_empty_hydrate_summary(mode)?;
        }
        return Ok(HydrateSummary::default());
    }

    info!(count = to_hydrate.len(), "hydrating files");

    // Compute totals for progress reporting.
    let total_bytes = to_hydrate.iter().try_fold(0_u64, |total, (_, pointer)| {
        total.checked_add(pointer.size).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "selected hydration byte total exceeds u64",
            )
        })
    })?;
    let total_files = to_hydrate.len() as u64;
    for (path, _) in &to_hydrate {
        if !path.exists()
            && let Some(parent) = path.parent()
        {
            std::fs::create_dir_all(parent)?;
        }
    }

    // All JSONL modes consume actual completion results; failed pointers
    // cannot distinguish failed attempts from skipped files after the fact.
    let is_manifest_jsonl = manifest && mode == Some(OutputMode::Jsonl);
    let (file_result_tx, file_result_rx) = if mode == Some(OutputMode::Jsonl) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<HydrateFileResult>();
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };

    let progress = Arc::new(if let Some(tx) = file_result_tx {
        HydrateProgress::with_file_result_tx(total_files, total_bytes, tx)
    } else {
        HydrateProgress::new(total_files, total_bytes)
    });

    // Build the optional JSONL stream for streaming mode.
    let jsonl_stream: Option<Arc<std::sync::Mutex<JsonlStream<Stdout>>>> = match mode {
        Some(OutputMode::Jsonl) => Some(Arc::new(std::sync::Mutex::new(JsonlStream::new(
            "hydrate.event",
            "1.0",
            std::io::stdout(),
        )))),
        _ => None,
    };

    // Spawn a background task that reads per-file results from the
    // channel and emits JSONL progress rows as each file completes.
    // The strategy is "shard_batch" for manifest-based hydration.
    let jsonl_emitter_handle =
        if let (Some(mut rx), Some(stream)) = (file_result_rx, jsonl_stream.clone()) {
            let root_buf = root.to_path_buf();
            Some(AbortOnDropHandle::new(tokio::spawn(async move {
                while let Some(file_result) = rx.recv().await {
                    if let Ok(mut s) = stream.lock() {
                        emit_hydrate_file_result(&mut s, &root_buf, file_result, is_manifest_jsonl);
                    }
                }
            })))
        } else {
            None
        };

    // Spawn a live progress ticker when stderr is a TTY (text mode only).
    let ticker = if mode == Some(OutputMode::Text) {
        progress.start_ticker(cancel).map(AbortOnDropHandle::new)
    } else {
        None
    };

    let start = Instant::now();
    let selected_to_hydrate = to_hydrate;

    if let Some(recover_path) = recover_from
        && mode == Some(OutputMode::Text)
    {
        eprintln!("Recovering from local source: {}", recover_path.display());
    }
    // Capture every phase error before joining reporters; recovery and CoW
    // failures must not bypass their cleanup.
    let result = execute::hydrate_selected_in(
        root,
        &selected_to_hydrate,
        hydrator,
        recover_from,
        Some(&progress),
        cancel,
    )
    .await;

    // Drop the progress Arc so the channel sender is closed and the
    // emitter task can drain remaining items and terminate. After
    // hydrate_batch returns, no more sends will happen.
    drop(progress);

    // Stop the ticker before printing the final summary.
    if let Some(handle) = ticker {
        handle.abort();
        let _ = handle.await;
        eprint!("\r\x1b[2K");
    }

    // Drain completed file outcomes before emitting the terminal result.
    if let Some(handle) = jsonl_emitter_handle {
        let _ = handle.await;
    }
    let summary = result?;
    let elapsed = start.elapsed();

    if let Some(pending) = pending_hydration.as_ref()
        && summary.failed == 0
    {
        mark_pending_worktree_hydration_applied(root, &pending.policy)?;
    }

    // Per-file events were drained above; finish ordinary progress counters.
    if !is_manifest_jsonl && let Some(stream) = &jsonl_stream {
        // Emit a final progress event.
        if let Ok(mut s) = stream.lock() {
            let rate = if elapsed.as_secs_f64() > 0.0 {
                summary.bytes_written as f64 / elapsed.as_secs_f64()
            } else {
                0.0
            };
            let output = s.emit_progress(ProgressPayload {
                operation: "hydrating".to_owned(),
                current: summary.hydrated + summary.skipped + summary.failed,
                total: total_files,
                bytes: summary.bytes_written + summary.bytes_skipped,
                total_bytes,
                rate_bytes_per_sec: rate,
                xorbs_produced: None,
            });
            crate::core::output::report_progress_output(output);
        }
    }

    let payload = HydrateSummaryPayload::from_summary(&summary, elapsed);

    // main owns the terminal error envelope for partially failed batches.
    if mode.is_some_and(|mode| mode.is_machine())
        && let Some(error) = summary.failure()
    {
        return Err(error);
    }

    match mode {
        Some(OutputMode::Text) => {
            let mut parts = Vec::new();
            parts.push(format!(
                "Hydrated {} file(s) ({})",
                summary.hydrated,
                format_bytes(summary.bytes_written),
            ));
            parts.push(format!("in {}", format_elapsed(elapsed)));
            if summary.recovered > 0 {
                parts.push(format!(
                    "{} recovered from local source ({})",
                    summary.recovered,
                    format_bytes(summary.bytes_recovered),
                ));
            }
            if summary.cow_cloned > 0 {
                parts.push(format!(
                    "{} CoW cloned from sibling worktrees ({})",
                    summary.cow_cloned,
                    format_bytes(summary.bytes_cow_cloned),
                ));
            }
            if summary.skipped > 0 {
                parts.push(format!(
                    "{} skipped ({}, already hydrated)",
                    summary.skipped,
                    format_bytes(summary.bytes_skipped),
                ));
            }
            if summary.failed > 0 {
                parts.push(format!("{} failed", summary.failed));
            }
            println!("{}", parts.join(", "));
            // When some files were recovered locally, surface the
            // remote-repair hint exactly once. The remote shard for
            // those files is still incomplete; the hydrate command
            // didn't push anything itself.
            if summary.recovered > 0 {
                println!(
                    "\nNote: recovered files are present in the working tree but the \
                     remote shard for them is still incomplete. To repair the remote, \
                     re-push:\n  \
                     crab add <files> && git add <files> && \
                     git commit --amend --no-edit && git push --force"
                );
            }
        }
        Some(OutputMode::Json) => {
            emit_json("hydrate", "1.0", &payload)?;
        }
        Some(OutputMode::Jsonl) => {
            if let Some(stream) = &jsonl_stream {
                if is_manifest_jsonl {
                    // Manifest mode: emit the typed summary record.
                    let summary_row = ManifestHydrateSummaryRow {
                        row_type: "summary".to_owned(),
                        total: total_files,
                        hydrated: summary.hydrated,
                        skipped: summary.skipped,
                        failed: summary.failed,
                        cow_cloned: summary.cow_cloned,
                        bytes_cow_cloned: summary.bytes_cow_cloned,
                        duration_ms: elapsed.as_millis() as u64,
                    };
                    if let Ok(mut s) = stream.lock() {
                        s.emit_result(&summary_row)?;
                    }
                } else if let Ok(mut s) = stream.lock() {
                    s.emit_result(&payload)?;
                }
            }
        }
        None => {}
    }

    if let Some(error) = summary.failure() {
        return Err(error);
    }

    Ok(summary)
}

fn emit_hydrate_file_result<W: Write>(
    stream: &mut JsonlStream<W>,
    root: &Path,
    result: HydrateFileResult,
    manifest: bool,
) {
    let path = result.path.strip_prefix(root).unwrap_or(&result.path);
    let path = path.to_string_lossy().into_owned();
    let duration_ms = result.duration.as_millis() as u64;
    let status = match result.outcome {
        HydrateFileOutcome::Hydrated => "ok",
        HydrateFileOutcome::Skipped => "skipped",
        HydrateFileOutcome::Failed => "failed",
    };
    if manifest {
        // Preserve the tagged public manifest row's Rust shape and strategy
        // field, adding the ordinary file_done status to its wire payload.
        #[derive(Serialize)]
        struct Completion {
            #[serde(flatten)]
            row: ManifestHydrateFileRow,
            status: &'static str,
        }
        let output = stream.emit_file_done(Completion {
            row: ManifestHydrateFileRow {
                path,
                strategy: "shard_batch".to_owned(),
                duration_ms,
                bytes: result.bytes,
            },
            status,
        });
        crate::core::output::report_progress_output(output);
    } else {
        let output = stream.emit_file_done(FileDonePayload {
            path,
            bytes: result.bytes,
            duration_ms,
            status: status.to_owned(),
        });
        crate::core::output::report_progress_output(output);
    }
}

fn refresh_hydrated_index_entries(
    root: &Path,
    verified_paths: &[crate::cache::add_validation::VerifiedPath],
) {
    let paths = verified_paths
        .iter()
        .map(|verified| {
            (
                verified.path.clone(),
                verified.index_stat.stat,
                verified.index_stat.len,
                verified.file_hash,
                verified.size,
            )
        })
        .collect::<Vec<_>>();
    if let Err(e) = refresh_verified_index_stats(root, &paths) {
        debug!(
            files = paths.len(),
            error = %e,
            "failed to refresh hydrated file index stat metadata"
        );
        return;
    }
    match crate::cache::add_validation::record_verified_paths(root, verified_paths) {
        Ok(validations) => {
            debug!(validations, "recorded verified hydrate validations");
        }
        Err(error) => {
            debug!(
                error = %error,
                "failed to persist verified hydrate validations; later add will rehash"
            );
        }
    }
}

pub fn resolve_git_pointer_prefetch_candidates(
    root: &Path,
    args: &HydrateArgs,
    config: &Config,
    cancel: &CancellationToken,
) -> Result<Vec<PointerCandidate>> {
    let manifest_entries = resolve_manifest(args, root)?;
    let filter = if manifest_entries.is_some() {
        build_all_filter()?
    } else {
        let Some(filter) = resolve_patterns(args, config)? else {
            return Ok(Vec::new());
        };
        filter
    };
    let manifest_filter;
    let selection_filter = if let Some(ref entries) = manifest_entries {
        manifest_filter = build_manifest_filter(entries, &args.exclude)?;
        &manifest_filter
    } else {
        &filter
    };
    let mut candidates = Vec::new();
    collect_git_pointer_blobs(root, selection_filter, cancel, &mut candidates)?;
    Ok(candidates)
}

/// Resolve unique Crab pointer files reachable from every local Git ref.
///
/// This is the `crab fetch --all` inventory path. It reads Git objects in two
/// batch processes, filtering large blobs before materializing pointer bodies.
pub fn resolve_all_ref_pointer_prefetch_candidates(
    root: &Path,
    include: &[String],
    exclude: &[String],
    cancel: &CancellationToken,
) -> Result<Vec<PointerCandidate>> {
    let include = if include.is_empty() {
        vec!["*".to_owned()]
    } else {
        include.to_vec()
    };
    let filter = build_filter(&include, exclude)?;
    let refs = git_refs(root)?;
    let mut entries = Vec::new();
    let mut seen_entries = HashSet::new();
    for git_ref in refs {
        error::check_cancelled(cancel)?;
        for entry in git_tree_entries(root, &git_ref)? {
            if filter.matches(&entry.path)
                && seen_entries.insert((entry.oid.clone(), entry.path.clone()))
            {
                if entries.len() >= MAX_PREFETCH_CANDIDATES {
                    return Err(error::CrabError::Configuration {
                        key: "fetch candidate count".to_owned(),
                        origin: format!(
                            "reachable Git pointer inventory exceeds the safety limit of {MAX_PREFETCH_CANDIDATES}"
                        ),
                    });
                }
                entries.push(entry);
            }
        }
    }

    let blobs = git_small_blobs(root, entries.iter().map(|entry| entry.oid.as_str()))?;
    let mut candidates = Vec::new();
    for entry in entries {
        error::check_cancelled(cancel)?;
        let Some(blob) = blobs.get(&entry.oid) else {
            continue;
        };
        let Some(candidate) = PointerCandidate::from_bytes(root.join(&entry.path), blob)? else {
            continue;
        };
        if candidate.oid.to_string() != entry.oid {
            return Err(error::CrabError::CorruptObject {
                path: entry.oid,
                reason: "Git candidate checksum differs".into(),
            });
        }
        {
            if candidates.len() >= MAX_PREFETCH_CANDIDATES {
                return Err(error::CrabError::Configuration {
                    key: "fetch candidate count".to_owned(),
                    origin: format!(
                        "reachable Crab pointer inventory exceeds the safety limit of {MAX_PREFETCH_CANDIDATES}"
                    ),
                });
            }
            candidates.push(candidate);
        }
    }
    Ok(candidates)
}

fn emit_empty_hydrate_summary(mode: OutputMode) -> Result<()> {
    let summary = HydrateSummary::default();
    let payload = HydrateSummaryPayload::from_summary(&summary, Duration::default());
    match mode {
        OutputMode::Text => {
            println!("No pointer files match the given patterns.");
        }
        OutputMode::Json => {
            emit_json("hydrate", "1.0", &payload)?;
        }
        OutputMode::Jsonl => {
            let mut stream = JsonlStream::new("hydrate.event", "1.0", std::io::stdout());
            stream.emit_result(&payload)?;
        }
    }
    Ok(())
}

fn pending_worktree_hydration(
    root: &Path,
    args: &HydrateArgs,
) -> Result<Option<PendingWorktreeHydration>> {
    if hydrate_args_has_explicit_selector(args) {
        return Ok(None);
    }

    let Some(policy) = WorktreeHydrationPolicyFile::read_for_worktree_root(root)? else {
        return Ok(None);
    };
    if policy.status != WorktreeHydrationPolicyStatus::Pending {
        return Ok(None);
    }

    Ok(hydrate_args_from_worktree_policy(args, &policy)
        .map(|args| PendingWorktreeHydration { args, policy }))
}

fn hydrate_args_has_explicit_selector(args: &HydrateArgs) -> bool {
    args.all
        || !args.patterns.is_empty()
        || !args.include.is_empty()
        || !args.exclude.is_empty()
        || args.manifest.is_some()
        || args.manifest_ref.is_some()
        || args.profile.is_some()
}

fn hydrate_args_from_worktree_policy(
    base: &HydrateArgs,
    policy: &WorktreeHydrationPolicyFile,
) -> Option<HydrateArgs> {
    let mut args = base.clone();
    args.patterns.clear();
    args.include.clear();
    args.exclude.clear();
    args.all = false;
    args.manifest = None;
    args.manifest_ref = None;
    args.profile = None;

    match &policy.selector {
        WorktreeHydrationSelector::All => {
            args.all = true;
        }
        WorktreeHydrationSelector::Patterns { include, exclude } => {
            args.include.clone_from(include);
            args.exclude.clone_from(exclude);
        }
        WorktreeHydrationSelector::Manifest { path, exclude } => {
            args.manifest = Some(path.clone());
            args.exclude.clone_from(exclude);
        }
        WorktreeHydrationSelector::ManifestRef { spec, exclude } => {
            args.manifest_ref = Some(spec.clone());
            args.exclude.clone_from(exclude);
        }
        WorktreeHydrationSelector::Profile { name, exclude } => {
            args.profile = Some(name.clone());
            args.exclude.clone_from(exclude);
        }
        WorktreeHydrationSelector::CloneDefaults => match policy.mode {
            WorktreeHydrationMode::Full => {
                args.all = true;
            }
            WorktreeHydrationMode::Lazy
            | WorktreeHydrationMode::PointerOnly
            | WorktreeHydrationMode::Selective => return None,
        },
    }

    Some(args)
}

fn mark_pending_worktree_hydration_applied(
    root: &Path,
    policy: &WorktreeHydrationPolicyFile,
) -> Result<()> {
    let ctx = WorktreeContext::resolve_from_path(root)?;
    let mut policy = policy.clone();
    policy.status = WorktreeHydrationPolicyStatus::Applied;
    policy.checkout_suppressed = false;
    policy.write_for_context(&ctx)
}

fn collect_index_pointers(
    root: &Path,
    filter: &PatternFilter,
    cancel: &CancellationToken,
    out: &mut Vec<PointerCandidate>,
) -> Result<()> {
    if WorktreeContext::resolve_from_path(root).is_err() {
        return Ok(());
    }
    collect_git_pointer_blobs(root, filter, cancel, out)
}

fn collect_git_pointer_blobs(
    root: &Path,
    filter: &PatternFilter,
    cancel: &CancellationToken,
    out: &mut Vec<PointerCandidate>,
) -> Result<()> {
    let mut entries = git_index_entries(root)?;
    if entries.is_empty() {
        entries = git_head_tree_entries(root)?;
    }
    let entries = entries
        .into_iter()
        .filter(|entry| filter.matches(&entry.path))
        .filter(|entry| is_safe_repo_relative_path(Path::new(&entry.path)))
        .collect::<Vec<_>>();
    if entries.len() > MAX_PREFETCH_CANDIDATES {
        return Err(error::CrabError::Configuration {
            key: "hydrate candidate count".to_owned(),
            origin: format!(
                "Git pointer inventory exceeds the safety limit of {MAX_PREFETCH_CANDIDATES}"
            ),
        });
    }
    let blobs = git_small_blobs(root, entries.iter().map(|entry| entry.oid.as_str()))?;
    let mut seen_paths: HashSet<PathBuf> =
        out.iter().map(|candidate| candidate.path.clone()).collect();
    for entry in entries {
        error::check_cancelled(cancel)?;
        let rel_path = Path::new(&entry.path);
        let full_path = root.join(rel_path);
        if seen_paths.contains(&full_path) {
            continue;
        }
        let Some(blob) = blobs.get(&entry.oid) else {
            continue;
        };
        let Some(candidate) = PointerCandidate::from_bytes(full_path.clone(), blob)? else {
            continue;
        };
        if candidate.oid.to_string() != entry.oid {
            return Err(error::CrabError::CorruptObject {
                path: entry.oid,
                reason: "Git candidate checksum differs".into(),
            });
        }
        if out.len() >= MAX_PREFETCH_CANDIDATES {
            return Err(error::CrabError::Configuration {
                key: "hydrate candidate count".to_owned(),
                origin: format!(
                    "Git pointer inventory exceeds the safety limit of {MAX_PREFETCH_CANDIDATES}"
                ),
            });
        }
        seen_paths.insert(full_path.clone());
        out.push(candidate);
    }
    Ok(())
}

#[derive(Debug)]
struct GitBlobEntry {
    oid: String,
    path: String,
}

fn git_index_entries(root: &Path) -> Result<Vec<GitBlobEntry>> {
    let output = Command::new("git")
        .args(["ls-files", "-s", "-z"])
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .map_err(error::CrabError::Io)?;
    if !output.status.success() {
        return Err(error::CrabError::Internal(format!(
            "`git ls-files -s -z` failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    if output.stdout.len() > MAX_GIT_INVENTORY_BYTES {
        return Err(error::CrabError::Configuration {
            key: "Git index inventory size".to_owned(),
            origin: format!(
                "Git index listing exceeds the safety limit of {MAX_GIT_INVENTORY_BYTES} bytes"
            ),
        });
    }
    parse_git_blob_records(&output.stdout, GitBlobRecordFormat::Index)
}

fn git_head_tree_entries(root: &Path) -> Result<Vec<GitBlobEntry>> {
    if !git_ref_exists(root, "HEAD")? {
        return Ok(Vec::new());
    }
    git_tree_entries(root, "HEAD")
}

fn git_tree_entries(root: &Path, git_ref: &str) -> Result<Vec<GitBlobEntry>> {
    let output = Command::new("git")
        .args(["ls-tree", "-r", "-z", git_ref])
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .map_err(error::CrabError::Io)?;
    if !output.status.success() {
        return Err(error::CrabError::Internal(format!(
            "`git ls-tree -r -z {git_ref}` failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    if output.stdout.len() > MAX_GIT_INVENTORY_BYTES {
        return Err(error::CrabError::Configuration {
            key: "Git tree inventory size".to_owned(),
            origin: format!(
                "Git tree listing exceeds the safety limit of {MAX_GIT_INVENTORY_BYTES} bytes"
            ),
        });
    }
    parse_git_blob_records(&output.stdout, GitBlobRecordFormat::Tree)
}

fn git_refs(root: &Path) -> Result<Vec<String>> {
    let output = Command::new("git")
        .args(["for-each-ref", "--format=%(refname)"])
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .map_err(error::CrabError::Io)?;
    if !output.status.success() {
        return Err(error::CrabError::Internal(format!(
            "`git for-each-ref` failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    if output.stdout.len() > MAX_GIT_INVENTORY_BYTES {
        return Err(error::CrabError::Configuration {
            key: "Git ref inventory size".to_owned(),
            origin: format!(
                "Git ref listing exceeds the safety limit of {MAX_GIT_INVENTORY_BYTES} bytes"
            ),
        });
    }
    let mut refs = output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| String::from_utf8_lossy(line).into_owned())
        .collect::<Vec<_>>();
    if git_ref_exists(root, "HEAD")? {
        refs.push("HEAD".to_owned());
    }
    refs.sort();
    refs.dedup();
    if refs.len() > MAX_PREFETCH_CANDIDATES {
        return Err(error::CrabError::Configuration {
            key: "Git ref count".to_owned(),
            origin: format!(
                "Git ref inventory exceeds the safety limit of {MAX_PREFETCH_CANDIDATES}"
            ),
        });
    }
    Ok(refs)
}

fn git_ref_exists(root: &Path, git_ref: &str) -> Result<bool> {
    let status = Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", git_ref])
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(error::CrabError::Io)?;
    Ok(status.success())
}

#[derive(Debug, Clone, Copy)]
enum GitBlobRecordFormat {
    Index,
    Tree,
}

fn parse_git_blob_records(bytes: &[u8], format: GitBlobRecordFormat) -> Result<Vec<GitBlobEntry>> {
    if bytes.len() > MAX_GIT_INVENTORY_BYTES {
        return Err(error::CrabError::Configuration {
            key: "Git blob inventory size".to_owned(),
            origin: format!(
                "Git blob listing exceeds the safety limit of {MAX_GIT_INVENTORY_BYTES} bytes"
            ),
        });
    }
    let mut entries = Vec::new();
    for record in bytes
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let meta = String::from_utf8_lossy(&record[..tab]);
        let path = String::from_utf8_lossy(&record[tab + 1..]).into_owned();
        let fields = meta.split_whitespace().collect::<Vec<_>>();
        let oid = match format {
            GitBlobRecordFormat::Index if fields.len() >= 3 => fields[1],
            GitBlobRecordFormat::Tree if fields.len() >= 3 && fields[1] == "blob" => fields[2],
            GitBlobRecordFormat::Tree | GitBlobRecordFormat::Index => continue,
        };
        if entries.len() >= MAX_PREFETCH_CANDIDATES {
            return Err(error::CrabError::Configuration {
                key: "Git blob entry count".to_owned(),
                origin: format!(
                    "Git blob inventory exceeds the safety limit of {MAX_PREFETCH_CANDIDATES}"
                ),
            });
        }
        entries.push(GitBlobEntry {
            oid: oid.to_owned(),
            path,
        });
    }
    Ok(entries)
}

fn git_small_blobs<'a>(
    root: &Path,
    oids: impl Iterator<Item = &'a str>,
) -> Result<HashMap<String, Vec<u8>>> {
    let mut oids = oids.map(str::to_owned).collect::<Vec<_>>();
    oids.sort();
    oids.dedup();
    if oids.is_empty() {
        return Ok(HashMap::new());
    }
    let input = format!("{}\n", oids.join("\n"));
    if input.len() > MAX_GIT_INVENTORY_BYTES {
        return Err(error::CrabError::Configuration {
            key: "Git blob request size".to_owned(),
            origin: format!(
                "Git blob request exceeds the safety limit of {MAX_GIT_INVENTORY_BYTES} bytes"
            ),
        });
    }

    let check = Command::new("git")
        .args([
            "cat-file",
            "--batch-check=%(objectname) %(objecttype) %(objectsize)",
        ])
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(error::CrabError::Io)?;
    let checked = command_output_with_input(check, input, "git cat-file --batch-check")?;
    if !checked.status.success() {
        return Err(error::CrabError::Internal(format!(
            "`git cat-file --batch-check` failed: {}",
            String::from_utf8_lossy(&checked.stderr)
        )));
    }
    if checked.stdout.len() > MAX_GIT_INVENTORY_BYTES {
        return Err(error::CrabError::Configuration {
            key: "Git blob metadata response size".to_owned(),
            origin: format!(
                "Git blob metadata response exceeds the safety limit of {MAX_GIT_INVENTORY_BYTES} bytes"
            ),
        });
    }
    let small_oids = String::from_utf8_lossy(&checked.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let oid = fields.next()?;
            let kind = fields.next()?;
            let size = fields.next()?.parse::<usize>().ok()?;
            (kind == "blob" && size <= MAX_POINTER_SIZE).then(|| oid.to_owned())
        })
        .collect::<Vec<_>>();
    if small_oids.is_empty() {
        return Ok(HashMap::new());
    }

    let batch = Command::new("git")
        .args(["cat-file", "--batch"])
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(error::CrabError::Io)?;
    let batch_input = format!("{}\n", small_oids.join("\n"));
    if batch_input.len() > MAX_GIT_INVENTORY_BYTES {
        return Err(error::CrabError::Configuration {
            key: "Git blob request size".to_owned(),
            origin: format!(
                "Git blob request exceeds the safety limit of {MAX_GIT_INVENTORY_BYTES} bytes"
            ),
        });
    }
    let output = command_output_with_input(batch, batch_input, "git cat-file --batch")?;
    if !output.status.success() {
        return Err(error::CrabError::Internal(format!(
            "`git cat-file --batch` failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    if output.stdout.len() > MAX_GIT_INVENTORY_BYTES {
        return Err(error::CrabError::Configuration {
            key: "Git blob response size".to_owned(),
            origin: format!(
                "Git blob response exceeds the safety limit of {MAX_GIT_INVENTORY_BYTES} bytes"
            ),
        });
    }

    let mut blobs = HashMap::new();
    let mut cursor = 0usize;
    while cursor < output.stdout.len() {
        let Some(header_len) = output.stdout[cursor..]
            .iter()
            .position(|byte| *byte == b'\n')
        else {
            return Err(error::CrabError::Internal(
                "git cat-file batch response ended inside a header".to_owned(),
            ));
        };
        let header_end = cursor + header_len;
        let header = String::from_utf8_lossy(&output.stdout[cursor..header_end]);
        let mut fields = header.split_whitespace();
        let oid = fields.next().ok_or_else(|| {
            error::CrabError::Internal("git cat-file returned an empty header".to_owned())
        })?;
        let kind = fields.next().ok_or_else(|| {
            error::CrabError::Internal("git cat-file returned a malformed header".to_owned())
        })?;
        let size = fields
            .next()
            .ok_or_else(|| {
                error::CrabError::Internal("git cat-file omitted object size".to_owned())
            })?
            .parse::<usize>()
            .map_err(|e| {
                error::CrabError::Internal(format!("git cat-file returned bad object size: {e}"))
            })?;
        let content_start = header_end + 1;
        let content_end = content_start.checked_add(size).ok_or_else(|| {
            error::CrabError::Internal("git cat-file object size overflow".to_owned())
        })?;
        if kind != "blob" || content_end >= output.stdout.len() {
            return Err(error::CrabError::Internal(
                "git cat-file returned a truncated or non-blob response".to_owned(),
            ));
        }
        blobs.insert(
            oid.to_owned(),
            output.stdout[content_start..content_end].to_vec(),
        );
        cursor = content_end + 1;
    }
    Ok(blobs)
}

fn command_output_with_input(
    mut child: std::process::Child,
    input: String,
    operation: &str,
) -> Result<std::process::Output> {
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| error::CrabError::Internal(format!("{operation} stdin unavailable")))?;
    // Read output while input is written. Large Git batches can fill both OS
    // pipes and deadlock if either side is drained only after the other.
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let output = child.wait_with_output().map_err(error::CrabError::Io)?;
    let write_result = writer
        .join()
        .map_err(|_| error::CrabError::Internal(format!("{operation} stdin writer panicked")))?;
    if output.status.success() {
        write_result.map_err(error::CrabError::Io)?;
    }
    Ok(output)
}

fn is_safe_repo_relative_path(path: &Path) -> bool {
    !path.is_absolute()
        && path
            .components()
            .all(|component| !matches!(component, Component::ParentDir | Component::Prefix(_)))
}

/// Resolve a manifest from `--manifest`, `--manifest-ref`, or `--profile` args.
///
/// Returns `None` when none of the flags are set. The three flags are
/// mutually exclusive (enforced by clap's `conflicts_with_all`).
///
/// `--manifest <path>` reads from a file (or stdin when `path` is `-`).
/// `--manifest-ref <ref>` reads from a Git ref via `git show <ref>`.
/// `--profile <name>` loads the named profile from `crab.toml`.
fn resolve_manifest(
    args: &HydrateArgs,
    root: &Path,
) -> Result<Option<Vec<crate::hydrate::manifest::ManifestEntry>>> {
    use crate::hydrate::manifest::{parse_manifest, parse_manifest_from};

    // Handle --profile: load the prefetch config and convert the named
    // profile's globs into manifest entries.
    if let Some(ref profile_name) = args.profile {
        debug!(profile = %profile_name, "resolving manifest from prefetch profile");
        let config = crate::hydrate::profile::load_prefetch(root)?;
        let globs = config.profile(profile_name.as_str())?;
        let entries: Vec<crate::hydrate::manifest::ManifestEntry> = globs
            .iter()
            .map(|g| crate::hydrate::manifest::ManifestEntry::Glob(g.clone()))
            .collect();
        info!(
            profile = %profile_name,
            entries = entries.len(),
            "resolved prefetch profile to manifest entries"
        );
        return Ok(Some(entries));
    }

    match (&args.manifest, &args.manifest_ref) {
        (Some(_), Some(_)) => Err(error::CrabError::Configuration {
            key: "--manifest / --manifest-ref".to_string(),
            origin: "CLI flags are mutually exclusive".to_string(),
        }),
        (Some(path), None) => {
            debug!(path = %path, "resolving manifest from file");
            let entries = parse_manifest_from(path)?;
            info!(entries = entries.len(), path = %path, "parsed manifest file");
            Ok(Some(entries))
        }
        (None, Some(git_ref)) => {
            debug!(git_ref = %git_ref, "resolving manifest from git ref");
            let content = git_show_ref(git_ref)?;
            let reader = std::io::Cursor::new(content);
            let entries = parse_manifest(reader)?;
            info!(entries = entries.len(), git_ref = %git_ref, "parsed manifest from git ref");
            Ok(Some(entries))
        }
        (None, None) => Ok(None),
    }
}

/// Read the contents of a Git object via `git show <ref>`.
///
/// Used by `--manifest-ref` to extract a manifest file from a committed
/// tree (e.g. `HEAD:.crab/manifests/ci.txt`).
fn git_show_ref(git_ref: &str) -> Result<String> {
    let output = std::process::Command::new("git")
        .args(["show", git_ref])
        .output()
        .map_err(|e| error::CrabError::Internal(format!("failed to run `git show`: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(error::CrabError::Internal(format!(
            "`git show {git_ref}` failed: {stderr}"
        )));
    }
    if output.stdout.len() > crate::hydrate::manifest::MAX_MANIFEST_BYTES {
        return Err(error::CrabError::Configuration {
            key: "manifest-ref size".to_owned(),
            origin: format!(
                "git show output exceeds the safety limit of {} bytes",
                crate::hydrate::manifest::MAX_MANIFEST_BYTES
            ),
        });
    }

    String::from_utf8(output.stdout).map_err(|e| {
        error::CrabError::Internal(format!("`git show {git_ref}` produced invalid UTF-8: {e}"))
    })
}

/// Build a [`PatternFilter`] from parsed manifest entries.
///
/// Literal paths are converted to exact-match globs; glob entries are
/// used directly. The resulting filter matches any path that appears in
/// the manifest.
fn build_manifest_filter(
    entries: &[crate::hydrate::manifest::ManifestEntry],
    exclude: &[String],
) -> Result<PatternFilter> {
    let mut patterns: Vec<String> = Vec::with_capacity(entries.len());
    for entry in entries {
        match entry {
            crate::hydrate::manifest::ManifestEntry::Path(p) => {
                // Literal paths need to match exactly. Convert to a
                // string pattern that build_filter can compile.
                patterns.push(p.to_string_lossy().into_owned());
            }
            crate::hydrate::manifest::ManifestEntry::Glob(g) => {
                patterns.push(g.glob().to_owned());
            }
        }
    }
    build_filter(&patterns, exclude)
}

/// Resolve effective patterns from args and config.
///
/// Priority: `--all` > positional globs > `--include/--exclude` >
/// config `hydrate.include/exclude` > `None` (print help).
fn resolve_patterns(args: &HydrateArgs, config: &Config) -> Result<Option<PatternFilter>> {
    // --all: match everything.
    if args.all {
        let filter = build_all_filter()?;
        return Ok(Some(filter));
    }

    // Positional globs take priority.
    if !args.patterns.is_empty() {
        let filter = build_filter(&args.patterns, &[])?;
        return Ok(Some(filter));
    }

    // Explicit --include/--exclude flags.
    if !args.include.is_empty() || !args.exclude.is_empty() {
        let include = if args.include.is_empty() {
            vec!["*".to_owned()]
        } else {
            args.include.clone()
        };
        let filter = build_filter(&include, &args.exclude)?;
        return Ok(Some(filter));
    }

    // Fall back to persistent config patterns.
    if !config.hydrate.include.is_empty() || !config.hydrate.exclude.is_empty() {
        let include = if config.hydrate.include.is_empty() {
            vec!["*".to_owned()]
        } else {
            config.hydrate.include.clone()
        };
        let filter = build_filter(&include, &config.hydrate.exclude)?;
        return Ok(Some(filter));
    }

    // Nothing specified — caller should print help.
    Ok(None)
}

fn build_all_filter() -> Result<PatternFilter> {
    // Git pathspec `**/*` excludes repository-root files; bare `*`
    // matches both root and nested paths.
    build_filter(&["*".to_owned()], &[])
}

/// Print a help message when no patterns are provided.
fn print_help() {
    eprintln!("Usage: crab hydrate <glob>... [--include=<pattern>] [--exclude=<pattern>] [--all]");
    eprintln!("       crab hydrate --manifest <path>");
    eprintln!("       crab hydrate --manifest-ref <ref>");
    eprintln!("       crab hydrate --profile <name>");
    eprintln!();
    eprintln!("Materialize pointer files into full content.");
    eprintln!();
    eprintln!("Examples:");
    eprintln!("  crab hydrate \"*.safetensors\"");
    eprintln!("  crab hydrate --include=\"models/**\" --exclude=\"models/archive/**\"");
    eprintln!("  crab hydrate --all");
    eprintln!("  crab hydrate --manifest .crab/manifests/ci.txt");
    eprintln!("  git ls-files | crab hydrate --manifest -");
    eprintln!("  crab hydrate --manifest-ref HEAD:.crab/manifests/ci.txt");
    eprintln!("  crab hydrate --profile ci");
    eprintln!();
    eprintln!("Or set persistent patterns in .crab/local.toml:");
    eprintln!("  [hydrate]");
    eprintln!("  include = [\"models/current/**\"]");
    eprintln!("  exclude = [\"models/current/archive/**\"]");
}

/// Per-site classifier for `.gitattributes filter=crab` lookup.
///
/// Under `gix-pathmatch`, wraps the consolidated
/// [`core::attrs::TrackedClassifier`] (backed by `gix_attributes::Search`).
/// Otherwise falls back to the legacy suffix-matching helper driven by
/// patterns parsed out of the root `.gitattributes` line-by-line.
#[cfg(feature = "gix-pathmatch")]
struct TrackedClassifier(crate::core::attrs::TrackedClassifier);

#[cfg(not(feature = "gix-pathmatch"))]
struct TrackedClassifier {
    patterns: Vec<String>,
}

impl TrackedClassifier {
    fn open(root: &Path) -> Result<Self> {
        #[cfg(feature = "gix-pathmatch")]
        {
            Ok(TrackedClassifier(
                crate::core::attrs::TrackedClassifier::open(root, "crab")?,
            ))
        }
        #[cfg(not(feature = "gix-pathmatch"))]
        {
            Ok(TrackedClassifier {
                patterns: parse_gitattributes_globs_legacy(root)?,
            })
        }
    }

    fn is_empty(&self) -> bool {
        #[cfg(feature = "gix-pathmatch")]
        {
            false
        }
        #[cfg(not(feature = "gix-pathmatch"))]
        {
            self.patterns.is_empty()
        }
    }

    fn is_tracked(&self, rel_path: &Path) -> bool {
        let rel_str = rel_path.to_string_lossy();
        #[cfg(feature = "gix-pathmatch")]
        {
            self.0.is_tracked(&rel_str)
        }
        #[cfg(not(feature = "gix-pathmatch"))]
        {
            let _ = rel_str;
            matches_any_tracked_legacy(rel_path, &self.patterns)
        }
    }
}

/// Legacy fallback for builds without `gix-pathmatch`. The consolidated
/// matcher lives in `core::attrs`.
#[cfg(not(feature = "gix-pathmatch"))]
fn parse_gitattributes_globs_legacy(root: &Path) -> Result<Vec<String>> {
    let ga_path = root.join(".gitattributes");
    let content = match std::fs::read_to_string(&ga_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };

    let globs = content
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && !trimmed.starts_with('#') && trimmed.contains("filter=crab")
        })
        .filter_map(|line| line.split_whitespace().next().map(String::from))
        .collect();

    Ok(globs)
}

/// Legacy suffix-matching helper retained for builds without
/// `gix-pathmatch`.
#[cfg(not(feature = "gix-pathmatch"))]
fn matches_any_tracked_legacy(rel_path: &Path, patterns: &[String]) -> bool {
    let path_str = rel_path.to_string_lossy();

    for pattern in patterns {
        if pattern == "*" || pattern == "**" || pattern == "**/*" {
            return true;
        }
        if let Some(suffix) = pattern.strip_prefix('*')
            && path_str.ends_with(suffix)
        {
            return true;
        }
        if *pattern == *path_str {
            return true;
        }
    }
    false
}

/// Recursively walk the directory tree, collecting pointer files that
/// match both the tracked patterns and the user's hydrate filter.
///
/// Each collected entry is the absolute path paired with its parsed
/// [`Pointer`], ready for batch hydration.
fn walk_and_parse_pointers(
    root: &Path,
    dir: &Path,
    tracked: &TrackedClassifier,
    filter: &PatternFilter,
    cancel: &CancellationToken,
    out: &mut Vec<PointerCandidate>,
) -> Result<()> {
    error::check_cancelled(cancel)?;

    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            debug!(dir = %dir.display(), "skipping unreadable directory");
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };

    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;

        // Skip hidden directories (.git, .crab, etc.).
        if file_type.is_dir() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with('.') {
                continue;
            }
            walk_and_parse_pointers(root, &path, tracked, filter, cancel, out)?;
            continue;
        }

        if !file_type.is_file() {
            continue;
        }

        let Ok(rel_path) = path.strip_prefix(root) else {
            continue;
        };

        // Must be a crab-tracked file.
        if !tracked.is_tracked(rel_path) {
            continue;
        }

        let rel_str = rel_path.to_string_lossy();

        // Must match the user's hydrate pattern filter.
        if !filter.matches(&rel_str) {
            continue;
        }

        // Must be in pointer state (unhydrated). Parse the pointer for
        // the hydration batch.
        let metadata = std::fs::metadata(&path)?;
        if metadata.len() > crab_types::pointer::MAX_POINTER_SIZE as u64 {
            continue;
        }
        let content = std::fs::read(&path)?;
        if let Some(candidate) = PointerCandidate::from_bytes(path, &content)? {
            out.push(candidate);
        }
    }

    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests;
