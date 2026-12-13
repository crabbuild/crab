//! Ingest stage for `crab import`.
//!
//! A worker pool bounded by a [`tokio::sync::Semaphore`] drains the
//! resume journal: each worker calls
//! [`Journal::claim_next_pending`] in a loop, hands the entry to
//! [`process_entry`] (download → CDC → stage), and records the
//! outcome on the journal (`Staged { file_hash }`,
//! `Failed { message }`, or — for filter-aware skips identified
//! during ingest — `Skipped { reason }`). When
//! `claim_next_pending` returns `None` the worker exits; the
//! coordinator joins every worker before returning.
//!
//! # Per-entry pipeline
//!
//! 1. **Delete marker fast path.** If `entry.is_delete_marker`,
//!    skip download and CDC entirely and report a synthetic
//!    all-zero file hash. Assemble cross-references that sentinel
//!    to emit a `git rm` in the window's commit.
//! 2. **Small objects (< [`STREAM_THRESHOLD`]).** `store.get_opts`,
//!    `.bytes()` the full body into memory, wrap in
//!    [`std::io::Cursor`], chunk via
//!    [`engine::chunk_file::chunk_file`](crate::engine::chunk_file::chunk_file).
//! 3. **Large objects (≥ [`STREAM_THRESHOLD`]).** Read bounded byte
//!    ranges once to compute the raw BLAKE3 file hash, then read
//!    the same ranges again through CDC and stage chunks in bounded
//!    batches. The second pass is what lets staging use the final
//!    file hash as its key without buffering the whole object in
//!    memory, and bounded ranges keep each object-store request
//!    below whole-response timeouts.
//! 4. Call [`StagingArea::pre_register_file`] — the staging
//!    invariant requires the file row to exist before any chunk
//!    references it, otherwise a concurrent `flush_pending` trips
//!    the chunk→file FK.
//! 5. [`StagingArea::stage_chunks_batch`] with `(&hash, &data)`
//!    refs over the CDC output.
//! 6. Return [`Outcome::Staged`] and let the outer
//!    [`record_outcome`] flip the journal to `Staged { file_hash }`
//!    and emit the `stage.event` tick.
//!
//! Version-id handling: the enumerate stage puts `""` on flat
//! rows and the cloud-assigned id on versioned rows.
//! [`process_entry`] forwards a non-empty id verbatim into
//! [`GetOptions::version`], leaving it `None` for flat rows so the
//! backend does the ordinary current-version GET.
//!
//! # Concurrency model
//!
//! - One [`Semaphore`] governs in-flight worker count
//!   (`args.jobs`). Each worker holds a permit for the life of one
//!   entry and drops it at the end of each loop iteration.
//! - Journal access is shared via
//!   [`Arc<tokio::sync::Mutex<Journal>>`]. Workers serialize
//!   `claim_next_pending` / `mark_*` calls through the mutex; the
//!   lock is scoped so it never spans the download path.
//! - Cancellation is a claim boundary in normal mode: workers stop
//!   before claiming new rows, while already-claimed rows drain to a
//!   durable journal state. In `fail_fast` mode the shared token is
//!   also honored inside claimed work so sibling failures stop the
//!   stage aggressively.
//! - `fail_fast` flips the shared [`CancellationToken`] on the
//!   first worker failure, so every other worker stops on its
//!   next cancellation check.
//!
//! # Sync-mutex audit
//!
//! **Invariant:** no `std::sync::Mutex` (or other sync lock) is
//! ever held across an `.await` in the ingest path. Audited with
//! every change to this file; the enumerated locks are:
//!
//! - [`Arc<tokio::sync::Mutex<Journal>>`] — async-aware, so
//!   holding it across `.await` is legal by construction. In
//!   practice the guard is scoped tightly (claim / mark_* only)
//!   and is never held while downloads or CDC run.
//! - [`Arc<tokio::sync::Mutex<P>>`] for the progress sink —
//!   same rule; the guard lives only long enough to emit one
//!   `stage.event`.
//! - [`Arc<StagingArea>`] — `StagingArea` takes `&self` on every
//!   public method and owns its own synchronization internally;
//!   callers never hold an external lock around it.
//! - [`IngestStats`] — all fields are `AtomicU64`; no lock at all.
//! - [`tokio::sync::Semaphore`] permits — async-aware.
//!
//! Anything that does reach for `std::sync::Mutex` in the ingest
//! module (test sinks, for example) must drop the guard before
//! any `.await` in the same task.

use std::io::Cursor;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use bytes::Bytes;
use object_store::path::Path as ObjectPath;
use object_store::{GetOptions, GetRange};
use tokio::sync::{Mutex, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::core::error::{CrabError, Result, check_cancelled};
use crate::core::metrics::Metrics;
use crate::engine::chunk_file::chunk_file;
use crate::import::journal::{ImportEntry, Journal, LfsResolution, SkipReason};
use crate::storage::ResolvedObjectStore;
use crab_git::pointer_detect::{PointerKind, classify as classify_pointer};
use crab_staging::StagingArea;
use crab_staging::recipe::{ChunkingPolicyId, FileRecipe, RecipeRecorder};
use crab_storage::map_object_store_error;
use crab_xet::chunker::GearChunker;
use crab_xet::hash::MerkleHash;

/// Size threshold that flips the ingest path from "buffer in
/// memory" to bounded range reads. Matches the spec's
/// requirement I3 and the design-doc figure.
pub const STREAM_THRESHOLD: u64 = 64 * 1024 * 1024;

/// Per-request body size for large-object import reads.
const STREAM_RANGE_BYTES: u64 = 1024 * 1024;

/// Max staged chunks held in memory before flushing to the staging DB.
const STAGE_CHUNK_BATCH: usize = 512;

/// Upper bound on an LFS pointer blob (1 KiB per the LFS spec).
/// Objects strictly smaller than this are candidate pointers and
/// get run through [`classify_pointer`]; anything larger cannot
/// be a pointer and skips the check.
const LFS_POINTER_PROBE_SIZE: u64 = 1024;

/// Synthetic file-hash sentinel used for delete-marker entries.
///
/// Delete markers have no content, but the journal's
/// `mark_staged` contract expects a 32-byte hash. All-zeros is
/// reserved for this purpose — valid BLAKE3 output is effectively
/// never all-zeros, and Assemble recognizes this exact pattern
/// when deciding to emit a `git rm` rather than a pointer write
/// for the entry's path in its window's commit.
pub const DELETE_MARKER_FILE_HASH: [u8; 32] = [0u8; 32];

pub type ResolvedStore = ResolvedObjectStore;

/// One `stage.event` emitted after an entry's journal row lands.
///
/// Passed to [`IngestProgressSink::stage_event`] by reference so
/// sinks can hold onto the values without allocating their own
/// copies. The field set is intentionally narrow — richer events
/// (xorb counts, per-phase timings) belong to later pipeline
/// stages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageEvent<'a> {
    /// Source-prefix-relative path (same value the journal keys on).
    pub relative_path: &'a str,
    /// Version id for versioned entries; `""` for flat rows and
    /// delete markers.
    pub version_id: &'a str,
    /// Byte size reported by the enumerate stage.
    pub size: u64,
    /// Wall-clock elapsed from the start of `process_entry` to the
    /// moment the journal row was marked `Staged`.
    pub duration_ms: u64,
}

/// Progress sink for the ingest stage.
///
/// Implementors can be `()` (no-op) for tests and the dry-run
/// path, or a structured-output collector for the `--jsonl` mode.
/// The trait is deliberately narrow; later pipeline stages each
/// own their own sink.
pub trait IngestProgressSink: Send {
    /// Deliver one `stage.event`. Implementations must not block
    /// for long — the worker calling this holds no locks, but the
    /// time spent here is part of the ingest critical path.
    fn stage_event(&mut self, event: &StageEvent<'_>);
}

impl IngestProgressSink for () {
    fn stage_event(&mut self, _event: &StageEvent<'_>) {}
}

/// Counters the ingest stage folds into the final `ImportSummary`.
///
/// All counters are [`AtomicU64`] so workers can increment them
/// concurrently without a lock. The coordinator reads the final
/// values once every worker has joined, so `Ordering::Relaxed` is
/// sufficient — there's no cross-counter invariant a relaxed reader
/// could trip over mid-drain.
#[derive(Debug, Default)]
pub struct IngestStats {
    /// Entries successfully staged (content written to staging).
    pub staged: AtomicU64,
    /// Entries that could not be processed; `Failed` in the journal.
    pub failed: AtomicU64,
    /// Entries skipped by ingest (LFS pointer, etc.).
    pub skipped: AtomicU64,
    /// LFS pointer entries resolved into Crab-native staged content.
    pub lfs_resolved: AtomicU64,
    /// LFS pointer entries intentionally skipped by policy.
    pub lfs_skipped: AtomicU64,
    /// LFS pointer entries that failed while resolving the companion object.
    pub lfs_failed: AtomicU64,
    /// Sum of source-object byte sizes across staged entries.
    pub bytes_source: AtomicU64,
    /// Sum of staging segment bytes written. For V1 this mirrors
    /// `bytes_source` because `stage_chunks_batch` does not yet
    /// surface a per-batch "new chunk bytes" figure; once it does
    /// we switch to that field without a data-model change.
    pub bytes_staged: AtomicU64,
}

impl IngestStats {
    /// Snapshot the counters into a plain struct for logging or
    /// summary rendering.
    #[must_use]
    pub fn snapshot(&self) -> IngestStatsSnapshot {
        IngestStatsSnapshot {
            staged: self.staged.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            skipped: self.skipped.load(Ordering::Relaxed),
            lfs_resolved: self.lfs_resolved.load(Ordering::Relaxed),
            lfs_skipped: self.lfs_skipped.load(Ordering::Relaxed),
            lfs_failed: self.lfs_failed.load(Ordering::Relaxed),
            bytes_source: self.bytes_source.load(Ordering::Relaxed),
            bytes_staged: self.bytes_staged.load(Ordering::Relaxed),
        }
    }
}

/// Plain-value snapshot of [`IngestStats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IngestStatsSnapshot {
    pub staged: u64,
    pub failed: u64,
    pub skipped: u64,
    pub lfs_resolved: u64,
    pub lfs_skipped: u64,
    pub lfs_failed: u64,
    pub bytes_source: u64,
    pub bytes_staged: u64,
}

/// Inputs the coordinator hands to [`run_ingest`].
///
/// Grouped into a struct both to keep the entry-point signature
/// readable and because later plumbing (resume, structured output)
/// will add fields without rippling through every call site.
pub struct IngestInputs<P: IngestProgressSink> {
    /// Source side: where raw objects live.
    pub source: ResolvedStore,
    /// Open resume journal. Shared across workers behind a
    /// `tokio::sync::Mutex` so claims and state transitions
    /// serialize cleanly.
    pub journal: Arc<Mutex<Journal>>,
    /// Staging area the workers populate. Shared by `Arc` because
    /// `StagingArea` methods take `&self` and several workers call
    /// `pre_register_file` + `stage_chunks_batch` concurrently.
    pub staging: Arc<StagingArea>,
    /// Path to the local repo directory. Held for later plumbing —
    /// e.g. a potential disk-backed cache for very large files.
    pub repo_root: PathBuf,
    /// Companion LFS object store for rehydrating LFS pointers during
    /// ingest. When `Some`, LFS pointer blobs are resolved against
    /// this store instead of skipped.
    pub lfs_store: Option<std::sync::Arc<crab_lfs::LfsObjectStore>>,
    /// Worker concurrency ceiling. Zero is not meaningful; the
    /// entry point clamps to at least 1.
    pub jobs: usize,
    /// `--fail-fast`: a single worker failure triggers cancellation
    /// of the whole stage rather than draining the rest.
    pub fail_fast: bool,
    /// Progress sink. Held behind a `Mutex` because the trait's
    /// `stage_event` takes `&mut self` and workers call it from
    /// their claim loops.
    pub progress: Arc<Mutex<P>>,
    /// Optional lifetime metrics handle. When present, the
    /// coordinator receives the same per-entry counter bumps
    /// that land in [`IngestStats`]. Absent in unit tests where
    /// the shared counter isn't observed.
    pub metrics: Option<Arc<Metrics>>,
    /// Cancellation token shared with the coordinator. Honored before
    /// claims; in `fail_fast` mode it is also honored inside claimed
    /// entry processing.
    pub cancel: CancellationToken,
}

/// Drain the journal's pending entries through a bounded worker
/// pool and return the aggregated stats.
///
/// Workers claim one entry at a time and hand it off to
/// [`process_entry`]. When `claim_next_pending` returns `None` the
/// worker exits cleanly; once every worker has exited the
/// coordinator returns the [`IngestStats`] snapshot.
///
/// # Errors
///
/// Returns [`CrabError::Cancelled`] if the cancellation token is
/// tripped before the pool drains. Per-entry failures are recorded
/// on the journal and in [`IngestStats::failed`]; they do not
/// propagate here unless `fail_fast` is set, in which case the
/// first failure cancels the token and the coordinator surfaces
/// `Cancelled` as the outer error. The individual failure still
/// lives on the journal and in the stats for post-mortem.
pub async fn run_ingest<P>(inputs: IngestInputs<P>) -> Result<IngestStats>
where
    P: IngestProgressSink + 'static,
{
    let IngestInputs {
        source,
        journal,
        staging,
        repo_root,
        lfs_store,
        jobs,
        fail_fast,
        progress,
        metrics,
        cancel,
    } = inputs;

    let jobs = jobs.max(1);
    let semaphore = Arc::new(Semaphore::new(jobs));
    let stats = Arc::new(IngestStats::default());

    info!(
        jobs,
        fail_fast,
        source_prefix = %source.prefix,
        "ingest: starting worker pool"
    );

    let mut workers = JoinSet::new();
    let source = Arc::new(source);
    let repo_root = Arc::new(repo_root);

    for worker_id in 0..jobs {
        let semaphore = Arc::clone(&semaphore);
        let journal = Arc::clone(&journal);
        let staging = Arc::clone(&staging);
        let stats = Arc::clone(&stats);
        let source = Arc::clone(&source);
        let repo_root = Arc::clone(&repo_root);
        let lfs_store = lfs_store.clone();
        let progress = Arc::clone(&progress);
        let metrics = metrics.clone();
        let cancel = cancel.clone();

        workers.spawn(async move {
            worker_loop(
                worker_id, semaphore, journal, staging, stats, source, repo_root, lfs_store,
                progress, metrics, cancel, fail_fast,
            )
            .await;
        });
    }

    // Drain the JoinSet. Workers don't propagate errors through
    // their return type — they either mark the journal + bump
    // counters and continue, or (on `fail_fast`) trip the
    // cancellation token and exit. A panicking worker is an
    // internal bug; surface it here rather than letting the
    // coordinator hang.
    while let Some(join) = workers.join_next().await {
        if let Err(err) = join {
            if err.is_panic() {
                return Err(CrabError::Internal(format!(
                    "ingest worker panicked: {err}"
                )));
            }
            // Cancellation of a worker task (not the stage) is
            // treated as an internal error — the stage owns
            // cancellation; individual tasks should run to their
            // natural exit.
            return Err(CrabError::Internal(format!("ingest worker aborted: {err}")));
        }
    }

    // Surface a cancellation that arrived mid-drain as the stage
    // error, after every worker has exited cleanly.
    check_cancelled(&cancel)?;

    let snapshot = stats.snapshot();
    info!(
        staged = snapshot.staged,
        failed = snapshot.failed,
        skipped = snapshot.skipped,
        bytes_source = snapshot.bytes_source,
        bytes_staged = snapshot.bytes_staged,
        "ingest: worker pool drained"
    );

    Arc::try_unwrap(stats).map_err(|_still_shared| {
        CrabError::Internal("ingest: stats Arc still shared after workers joined".into())
    })
}

/// Claim-and-process loop run by every worker.
///
/// The loop shape is deliberately simple:
///
/// 1. Wait for a permit — the semaphore throttles concurrent
///    claims; spawning beyond CPU count is safe because only
///    `jobs` permits ever exist.
/// 2. Check cancellation.
/// 3. Claim the next pending entry from the journal. `None` ends
///    the loop.
/// 4. Process the entry; fold outcomes into counters.
///
/// Every `return` path drops the permit via the
/// `OwnedSemaphorePermit` guard so in-flight counts stay honest.
#[allow(clippy::too_many_arguments)]
async fn worker_loop<P>(
    worker_id: usize,
    semaphore: Arc<Semaphore>,
    journal: Arc<Mutex<Journal>>,
    staging: Arc<StagingArea>,
    stats: Arc<IngestStats>,
    source: Arc<ResolvedStore>,
    repo_root: Arc<PathBuf>,
    lfs_store: Option<Arc<crab_lfs::LfsObjectStore>>,
    progress: Arc<Mutex<P>>,
    metrics: Option<Arc<Metrics>>,
    cancel: CancellationToken,
    fail_fast: bool,
) where
    P: IngestProgressSink,
{
    loop {
        // `.acquire_owned()` returns Err only if the semaphore is
        // closed, which we never do. Handle the error path anyway
        // so the no-unwrap policy stays intact — a surprise close
        // shouldn't panic, it should exit quietly.
        let permit = match Arc::clone(&semaphore).acquire_owned().await {
            Ok(p) => p,
            Err(err) => {
                warn!(worker_id, %err, "ingest: semaphore closed; worker exiting");
                return;
            }
        };

        if cancel.is_cancelled() {
            debug!(
                worker_id,
                "ingest: cancellation detected before claim; exiting"
            );
            drop(permit);
            return;
        }

        // Claim one entry. The journal mutex is scoped so the
        // worker holds it only for the claim itself — never across
        // any IO. rusqlite is synchronous but the claim is a
        // single short `UPDATE ... RETURNING`.
        let claim = {
            let journal = journal.lock().await;
            journal.claim_next_pending()
        };

        let entry = match claim {
            Ok(Some(entry)) => entry,
            Ok(None) => {
                debug!(worker_id, "ingest: no pending entries; worker exiting");
                drop(permit);
                return;
            }
            Err(err) => {
                warn!(worker_id, %err, "ingest: claim_next_pending failed; worker exiting");
                // A claim failure isn't per-entry; it's a journal
                // problem we can't keep working through. Trip
                // cancellation so sibling workers don't keep
                // hammering the same error.
                cancel.cancel();
                drop(permit);
                return;
            }
        };

        let relative_path = entry.relative_path.clone();
        let version_id = entry.version_id.clone();
        let size = entry.size;

        debug!(
            worker_id,
            relative_path = %relative_path,
            version_id = %version_id,
            size,
            is_delete_marker = entry.is_delete_marker,
            "ingest: claimed entry"
        );

        let entry_cancel = if fail_fast {
            if cancel.is_cancelled() {
                debug!(
                    worker_id,
                    "ingest: fail-fast cancellation detected after claim; exiting"
                );
                drop(permit);
                return;
            }
            cancel.clone()
        } else {
            if cancel.is_cancelled() {
                debug!(
                    worker_id,
                    "ingest: cancellation detected after claim; draining claimed entry"
                );
            }
            CancellationToken::new()
        };

        let start = Instant::now();
        let outcome = process_entry(
            &entry,
            source.as_ref(),
            &staging,
            repo_root.as_path(),
            lfs_store.as_deref(),
            &entry_cancel,
        )
        .await;
        let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);

        record_outcome(
            worker_id,
            outcome,
            &relative_path,
            &version_id,
            size,
            duration_ms,
            &journal,
            &stats,
            &progress,
            metrics.as_deref(),
            &cancel,
            fail_fast,
        )
        .await;

        drop(permit);
    }
}

/// Outcome a worker reports to the aggregator.
#[derive(Debug)]
enum Outcome {
    /// Entry processed and staged successfully.
    Staged {
        file_hash: [u8; 32],
        bytes_source: u64,
        bytes_staged: u64,
        lfs_resolution: Option<LfsResolution>,
    },
    /// Entry was recognized during ingest but intentionally not
    /// staged — currently only LFS-pointer blobs. The journal row
    /// flips to `Skipped { reason }` and the summary increments
    /// its `files_skipped` counter. No staging side effects.
    Skipped { reason: SkipReason },
}

/// Per-entry pipeline: download → CDC → stage.
///
/// See the module docstring for the full breakdown. Delete
/// markers short-circuit to the [`DELETE_MARKER_FILE_HASH`]
/// sentinel; everything else downloads via `get_opts`, chunks
/// with [`chunk_file`], and stages through [`StagingArea`].
///
/// # Errors
///
/// - Download failures surface through [`map_object_store_error`]
///   as the matching `CrabError` variant (typically
///   `NetworkTransient`, `Forbidden`, or `NotFound`).
/// - CDC and staging errors propagate their original variants
///   unchanged.
/// - [`CrabError::Cancelled`] is returned if the cancellation
///   token trips between IO phases.
async fn process_entry(
    entry: &ImportEntry,
    source: &ResolvedStore,
    staging: &StagingArea,
    _repo_root: &Path,
    lfs_store: Option<&crab_lfs::LfsObjectStore>,
    cancel: &CancellationToken,
) -> Result<Outcome> {
    // Delete markers: no bytes to fetch, no chunks to produce.
    // The sentinel file hash is how Assemble knows to emit a
    // `git rm` for this path in the commit window's tree.
    if entry.is_delete_marker {
        debug!(
            relative_path = %entry.relative_path,
            version_id = %entry.version_id,
            "ingest: delete-marker fast path"
        );
        return Ok(Outcome::Staged {
            file_hash: DELETE_MARKER_FILE_HASH,
            bytes_source: 0,
            bytes_staged: 0,
            lfs_resolution: None,
        });
    }

    check_cancelled(cancel)?;

    let object_path = build_object_path(&source.prefix, &entry.relative_path);
    let get_opts = GetOptions {
        version: normalize_version_id(&entry.version_id),
        ..GetOptions::default()
    };

    // Size gate: small objects buffer in RAM. Large objects take
    // the bounded two-pass path so import can handle multi-GiB
    // sources without retaining every chunk byte.
    if entry.size < STREAM_THRESHOLD {
        let bytes = download_to_bytes(source, &object_path, get_opts).await?;

        // LFS-pointer guard: pointer blobs are ≤ 1 KiB by spec.
        // Anything bigger cannot be a pointer and skips the check,
        // saving an allocation on the hot path for real payloads.
        // Classification is a cheap prefix match before any full
        // parse; false-positive rate is effectively zero.
        if entry.size < LFS_POINTER_PROBE_SIZE
            && let PointerKind::Lfs(pointer) = classify_pointer(&bytes)
        {
            // If LFS import is enabled, attempt to rehydrate the pointer.
            if let Some(store) = lfs_store {
                let real_bytes = rehydrate_lfs_pointer(&pointer, store).await?;
                info!(
                    relative_path = %entry.relative_path,
                    "ingest: rehydrated LFS pointer from companion store"
                );
                let chunk_result = chunk_file(Cursor::new(real_bytes)).await?;
                let mut outcome = stage_chunk_result(staging, entry, chunk_result).await?;
                attach_lfs_resolution(&mut outcome, &pointer);
                return Ok(outcome);
            }
            debug!(
                relative_path = %entry.relative_path,
                version_id = %entry.version_id,
                size = entry.size,
                "ingest: detected LFS-pointer blob; skipping"
            );
            return Ok(Outcome::Skipped {
                reason: SkipReason::LfsPointer,
            });
        }

        let chunk_result = chunk_file(Cursor::new(bytes)).await?;
        return stage_chunk_result(staging, entry, chunk_result).await;
    }
    stage_large_object(source, &object_path, entry, staging, cancel).await
}

async fn stage_large_object(
    source: &ResolvedStore,
    object_path: &ObjectPath,
    entry: &ImportEntry,
    staging: &StagingArea,
    cancel: &CancellationToken,
) -> Result<Outcome> {
    let (file_hash, total_bytes) =
        hash_object_ranges(source, object_path, &entry.version_id, entry.size, cancel).await?;

    if total_bytes != entry.size {
        warn!(
            relative_path = %entry.relative_path,
            expected = entry.size,
            actual = total_bytes,
            "ingest: source object size differs from enumerated size"
        );
    }
    check_cancelled(cancel)?;

    if let Some(recipe) = staging.published_recipe_for_file(&file_hash)? {
        if recipe.file_size() != total_bytes {
            return Err(CrabError::StagingCorrupt(format!(
                "published recipe for {} has size {}, expected {total_bytes}",
                file_hash.hex(),
                recipe.file_size()
            )));
        }
        staging.publish_verified_history_recipe(&recipe)?;
        return Ok(Outcome::Staged {
            file_hash: file_hash.into(),
            bytes_source: total_bytes,
            bytes_staged: 0,
            lfs_resolution: None,
        });
    }

    staging.retire_file_if_unleased(&file_hash)?;

    staging.pre_register_file_with_path(&file_hash, total_bytes, &entry.relative_path)?;

    let recipe = stage_object_ranges(
        source,
        object_path,
        &entry.version_id,
        total_bytes,
        staging,
        &file_hash,
        cancel,
    )
    .await?;
    staging.publish_verified_history_recipe(&recipe)?;

    let file_hash_bytes: [u8; 32] = file_hash.into();

    Ok(Outcome::Staged {
        file_hash: file_hash_bytes,
        bytes_source: total_bytes,
        bytes_staged: total_bytes,
        lfs_resolution: None,
    })
}

async fn read_object_range(
    source: &ResolvedStore,
    object_path: &ObjectPath,
    version_id: &str,
    range: Range<u64>,
) -> Result<Bytes> {
    let get_result = source
        .store
        .inner()
        .get_opts(
            object_path,
            GetOptions {
                version: normalize_version_id(version_id),
                range: Some(GetRange::Bounded(range)),
                ..GetOptions::default()
            },
        )
        .await
        .map_err(|e| CrabError::from(map_object_store_error(e, object_path.as_ref())))?;

    get_result
        .bytes()
        .await
        .map_err(|e| CrabError::from(map_object_store_error(e, object_path.as_ref())))
}

async fn hash_object_ranges(
    source: &ResolvedStore,
    object_path: &ObjectPath,
    version_id: &str,
    expected_size: u64,
    cancel: &CancellationToken,
) -> Result<(MerkleHash, u64)> {
    let mut hasher = blake3::Hasher::new();
    let mut total_bytes = 0u64;

    while total_bytes < expected_size {
        check_cancelled(cancel)?;
        let end = total_bytes
            .saturating_add(STREAM_RANGE_BYTES)
            .min(expected_size);
        let bytes = read_object_range(source, object_path, version_id, total_bytes..end).await?;
        let got = bytes.len() as u64;
        if got != end - total_bytes {
            return Err(CrabError::Internal(format!(
                "import: source object changed during ranged hash read at byte {total_bytes}; expected {} bytes, got {got}",
                end - total_bytes
            )));
        }
        hasher.update(&bytes);
        total_bytes = total_bytes.saturating_add(got);
    }

    Ok((MerkleHash::from(*hasher.finalize().as_bytes()), total_bytes))
}

async fn stage_object_ranges(
    source: &ResolvedStore,
    object_path: &ObjectPath,
    version_id: &str,
    total_bytes: u64,
    staging: &StagingArea,
    file_hash: &MerkleHash,
    cancel: &CancellationToken,
) -> Result<FileRecipe> {
    let mut chunker = GearChunker::new();
    let mut recipe = RecipeRecorder::new(ChunkingPolicyId::XetGearV1_64KiB);
    let mut batch: Vec<(MerkleHash, Bytes)> = Vec::with_capacity(STAGE_CHUNK_BATCH);
    let mut next_index = 0u64;
    let mut offset = 0u64;

    while offset < total_bytes {
        check_cancelled(cancel)?;
        let end = offset.saturating_add(STREAM_RANGE_BYTES).min(total_bytes);
        let bytes = read_object_range(source, object_path, version_id, offset..end).await?;
        let got = bytes.len() as u64;
        if got != end - offset {
            return Err(CrabError::Internal(format!(
                "import: source object changed during ranged chunk read at byte {offset}; expected {} bytes, got {got}",
                end - offset
            )));
        }

        for chunk in chunker.feed_bytes(&bytes) {
            let chunk_size = u64::try_from(chunk.data.len()).map_err(|_| {
                CrabError::StagingCorrupt(
                    "import chunk size cannot be represented as u64".to_owned(),
                )
            })?;
            recipe.record(chunk.hash, chunk_size)?;
            batch.push((chunk.hash, chunk.data));
            if batch.len() >= STAGE_CHUNK_BATCH {
                flush_stage_batch(staging, file_hash, &mut batch, &mut next_index).await?;
            }
        }
        offset = offset.saturating_add(got);
    }

    if let Some(chunk) = chunker.finalize() {
        let chunk_size = u64::try_from(chunk.data.len()).map_err(|_| {
            CrabError::StagingCorrupt("import chunk size cannot be represented as u64".to_owned())
        })?;
        recipe.record(chunk.hash, chunk_size)?;
        batch.push((chunk.hash, chunk.data));
    }
    flush_stage_batch(staging, file_hash, &mut batch, &mut next_index).await?;
    Ok(recipe.seal(*file_hash, total_bytes)?)
}

async fn flush_stage_batch(
    staging: &StagingArea,
    file_hash: &MerkleHash,
    batch: &mut Vec<(MerkleHash, Bytes)>,
    next_index: &mut u64,
) -> Result<()> {
    if batch.is_empty() {
        return Ok(());
    }

    let refs: Vec<(&MerkleHash, &[u8])> = batch
        .iter()
        .map(|(hash, data)| (hash, data.as_ref()))
        .collect();
    staging
        .stage_chunks_batch(&refs, file_hash, *next_index)
        .await?;
    let batch_len = u64::try_from(batch.len()).map_err(|_| {
        CrabError::StagingCorrupt(format!(
            "import staging batch length {} cannot be represented",
            batch.len()
        ))
    })?;
    *next_index = next_index.checked_add(batch_len).ok_or_else(|| {
        CrabError::StagingCorrupt(format!(
            "import staging chunk index overflow at offset {}",
            *next_index
        ))
    })?;
    batch.clear();
    Ok(())
}

/// Fetch the full body into `Bytes`. Split out so the small-
/// object path stays readable and the error mapping lives in one
/// place.
async fn download_to_bytes(
    source: &ResolvedStore,
    object_path: &ObjectPath,
    opts: GetOptions,
) -> Result<Bytes> {
    let get_result = source
        .store
        .inner()
        .get_opts(object_path, opts)
        .await
        .map_err(|e| CrabError::from(map_object_store_error(e, object_path.as_ref())))?;

    get_result
        .bytes()
        .await
        .map_err(|e| CrabError::from(map_object_store_error(e, object_path.as_ref())))
}

/// Build the full object-store path from the source prefix and
/// relative path. Empty prefixes map to "bucket root" and avoid
/// the leading slash that `Path::from` would otherwise normalize.
fn build_object_path(prefix: &str, relative_path: &str) -> ObjectPath {
    if prefix.is_empty() {
        ObjectPath::from(relative_path.to_owned())
    } else {
        ObjectPath::from(format!("{prefix}/{relative_path}"))
    }
}

/// Translate the journal's empty-string convention into
/// `GetOptions::version`. The journal stores `""` for flat
/// entries; `object_store` wants `None` for the ordinary GET and
/// `Some(version)` for a specific version.
fn normalize_version_id(version_id: &str) -> Option<String> {
    if version_id.is_empty() {
        None
    } else {
        Some(version_id.to_owned())
    }
}

/// Fold a single entry's outcome into the journal, stats, and
/// progress sink. Centralizing this keeps the worker loop
/// readable and gives later plumbing (structured events, richer
/// skip reasons) a single site to grow.
#[allow(clippy::too_many_arguments)]
async fn record_outcome<P>(
    worker_id: usize,
    outcome: Result<Outcome>,
    relative_path: &str,
    version_id: &str,
    size: u64,
    duration_ms: u64,
    journal: &Arc<Mutex<Journal>>,
    stats: &IngestStats,
    progress: &Arc<Mutex<P>>,
    metrics: Option<&Metrics>,
    cancel: &CancellationToken,
    fail_fast: bool,
) where
    P: IngestProgressSink,
{
    match outcome {
        Ok(Outcome::Staged {
            file_hash,
            bytes_source,
            bytes_staged,
            lfs_resolution,
        }) => {
            // Flip the journal row first so observers never see a
            // `stage.event` for an entry that didn't land. If the
            // mark_staged write fails, we account it as a failure
            // and skip progress emission.
            let journal_ok = {
                let journal = journal.lock().await;
                let result = if let Some(resolution) = lfs_resolution.as_ref() {
                    journal.mark_staged_lfs(relative_path, version_id, file_hash, resolution)
                } else {
                    journal.mark_staged(relative_path, version_id, file_hash)
                };
                match result {
                    Ok(()) => true,
                    Err(err) => {
                        debug!(
                            worker_id,
                            %relative_path,
                            %version_id,
                            %err,
                            "ingest: mark_staged failed after successful process_entry"
                        );
                        false
                    }
                }
            };

            if journal_ok {
                stats.staged.fetch_add(1, Ordering::Relaxed);
                if lfs_resolution.is_some() {
                    stats.lfs_resolved.fetch_add(1, Ordering::Relaxed);
                }
                stats
                    .bytes_source
                    .fetch_add(bytes_source, Ordering::Relaxed);
                stats
                    .bytes_staged
                    .fetch_add(bytes_staged, Ordering::Relaxed);
                if let Some(m) = metrics {
                    m.add_import_bytes_source_total(bytes_source);
                    m.add_import_bytes_staged_total(bytes_staged);
                }

                let event = StageEvent {
                    relative_path,
                    version_id,
                    size,
                    duration_ms,
                };
                let mut progress = progress.lock().await;
                progress.stage_event(&event);
            } else {
                stats.failed.fetch_add(1, Ordering::Relaxed);
                if let Some(m) = metrics {
                    m.inc_import_failures_total();
                }
                if fail_fast {
                    cancel.cancel();
                }
            }
        }
        Ok(Outcome::Skipped { reason }) => {
            // Ingest-level skip: flip the journal row to `Skipped`
            // and bump the counter. Staging was never touched, so
            // there's nothing to undo. No `stage.event` is emitted
            // because the entry didn't actually stage — summary
            // output exposes the count instead.
            let journal_ok = {
                let journal = journal.lock().await;
                match journal.mark_skipped(relative_path, version_id, reason.clone()) {
                    Ok(()) => true,
                    Err(err) => {
                        debug!(
                            worker_id,
                            %relative_path,
                            %version_id,
                            %err,
                            "ingest: mark_skipped failed after skip decision"
                        );
                        false
                    }
                }
            };

            if journal_ok {
                stats.skipped.fetch_add(1, Ordering::Relaxed);
                if reason == SkipReason::LfsPointer {
                    stats.lfs_skipped.fetch_add(1, Ordering::Relaxed);
                }
                debug!(
                    worker_id,
                    %relative_path,
                    %version_id,
                    ?reason,
                    "ingest: entry skipped"
                );
            } else {
                stats.failed.fetch_add(1, Ordering::Relaxed);
                if let Some(m) = metrics {
                    m.inc_import_failures_total();
                }
                if fail_fast {
                    cancel.cancel();
                }
            }
        }
        Err(CrabError::Cancelled) => {
            debug!(
                worker_id,
                %relative_path,
                %version_id,
                "ingest: cancellation observed during entry processing; leaving row resumable"
            );
        }
        Err(err) => {
            if is_lfs_resolution_error(&err) {
                stats.lfs_failed.fetch_add(1, Ordering::Relaxed);
            }
            let message = err.to_string();
            handle_failure(
                worker_id,
                relative_path,
                version_id,
                &message,
                journal,
                stats,
                metrics,
                cancel,
                fail_fast,
            )
            .await;
        }
    }
}

fn is_lfs_resolution_error(err: &CrabError) -> bool {
    matches!(
        err,
        CrabError::LfsObjectMissing { .. } | CrabError::LfsObjectCorrupt { .. }
    )
}

/// Failure path: record the journal entry, bump the `failed`
/// counter, and (on `fail_fast`) trip the shared cancellation
/// token so sibling workers stop on their next check.
#[allow(clippy::too_many_arguments)]
async fn handle_failure(
    worker_id: usize,
    relative_path: &str,
    version_id: &str,
    message: &str,
    journal: &Arc<Mutex<Journal>>,
    stats: &IngestStats,
    metrics: Option<&Metrics>,
    cancel: &CancellationToken,
    fail_fast: bool,
) {
    stats.failed.fetch_add(1, Ordering::Relaxed);
    if let Some(m) = metrics {
        m.inc_import_failures_total();
    }

    let journal = journal.lock().await;
    if let Err(err) = journal.mark_failed(relative_path, version_id, message) {
        debug!(
            worker_id,
            %relative_path,
            %version_id,
            %err,
            "ingest: mark_failed itself failed"
        );
    }
    drop(journal);

    warn!(
        worker_id,
        %relative_path,
        %version_id,
        message,
        fail_fast,
        "ingest: entry failed"
    );

    if fail_fast {
        cancel.cancel();
    }
}

/// Common staging logic: pre-register the file, stage all chunks, and
/// return an `Outcome::Staged`.
async fn stage_chunk_result(
    staging: &StagingArea,
    entry: &ImportEntry,
    chunk_result: crate::engine::chunk_file::ChunkResult,
) -> Result<Outcome> {
    let chunks = chunk_result
        .chunks
        .iter()
        .map(|chunk| {
            u64::try_from(chunk.data.len())
                .map(|size| (chunk.hash, size))
                .map_err(|_| {
                    CrabError::StagingCorrupt(
                        "import chunk size cannot be represented as u64".to_owned(),
                    )
                })
        })
        .collect::<Result<Vec<_>>>()?;
    let recipe = FileRecipe::from_staged_chunks(
        ChunkingPolicyId::XetGearV1_64KiB,
        chunk_result.file_hash,
        chunk_result.total_bytes,
        &chunks,
    )?;

    if let Some(published) = staging.published_recipe_for_file(&chunk_result.file_hash)? {
        if published != recipe {
            return Err(CrabError::StagingCorrupt(format!(
                "published recipe for {} differs from deterministic import output",
                chunk_result.file_hash.hex()
            )));
        }
        staging.publish_verified_history_recipe(&recipe)?;
        return Ok(Outcome::Staged {
            file_hash: chunk_result.file_hash.into(),
            bytes_source: chunk_result.total_bytes,
            bytes_staged: 0,
            lfs_resolution: None,
        });
    }

    staging.retire_file_if_unleased(&chunk_result.file_hash)?;
    staging.pre_register_file_with_path(
        &chunk_result.file_hash,
        chunk_result.total_bytes,
        &entry.relative_path,
    )?;

    let refs: Vec<(&MerkleHash, &[u8])> = chunk_result
        .chunks
        .iter()
        .map(|c| (&c.hash, c.data.as_ref()))
        .collect();

    staging
        .stage_chunks_batch(&refs, &chunk_result.file_hash, 0)
        .await?;
    staging.publish_verified_history_recipe(&recipe)?;

    let file_hash_bytes: [u8; 32] = chunk_result.file_hash.into();

    Ok(Outcome::Staged {
        file_hash: file_hash_bytes,
        bytes_source: chunk_result.total_bytes,
        bytes_staged: chunk_result.total_bytes,
        lfs_resolution: None,
    })
}

fn attach_lfs_resolution(outcome: &mut Outcome, pointer: &crab_git::lfs_pointer::LfsPointer) {
    if let Outcome::Staged { lfs_resolution, .. } = outcome {
        *lfs_resolution = Some(LfsResolution {
            oid: pointer.oid,
            size: pointer.size,
        });
    }
}

/// Verify staged LFS imports still match the source pointers before
/// a resumed run reuses them.
pub async fn validate_lfs_resume_entries(
    journal: &Journal,
    source: &ResolvedStore,
    lfs_store: &crab_lfs::LfsObjectStore,
    cancel: &CancellationToken,
) -> Result<u64> {
    let mut rows = Vec::new();
    journal.iter_staged_lfs_resolutions(|row| {
        rows.push(row);
        Ok(())
    })?;

    for row in &rows {
        check_cancelled(cancel)?;
        let object_path = build_object_path(&source.prefix, &row.relative_path);
        let bytes = download_to_bytes(
            source,
            &object_path,
            GetOptions {
                version: normalize_version_id(&row.version_id),
                ..GetOptions::default()
            },
        )
        .await?;

        let current = match classify_pointer(&bytes) {
            PointerKind::Lfs(pointer) => pointer,
            PointerKind::Crab(_) | PointerKind::NotAPointer => {
                return Err(lfs_resume_mismatch(
                    row,
                    "source no longer contains an LFS pointer".to_string(),
                ));
            }
        };

        if current.oid != row.resolution.oid || current.size != row.resolution.size {
            return Err(lfs_resume_mismatch(
                row,
                format!(
                    "oid sha256:{} size {}",
                    crab_git::lfs_pointer::hex_encode(&current.oid),
                    current.size
                ),
            ));
        }

        lfs_store.verify(&row.resolution.oid).await?;
    }

    Ok(u64::try_from(rows.len()).unwrap_or(u64::MAX))
}

fn lfs_resume_mismatch(
    row: &crate::import::journal::StagedLfsResolution,
    provided: String,
) -> CrabError {
    CrabError::ImportPlanMismatch {
        recorded: format!(
            "{}:{} oid sha256:{} size {}",
            row.relative_path,
            if row.version_id.is_empty() {
                "<flat>"
            } else {
                &row.version_id
            },
            crab_git::lfs_pointer::hex_encode(&row.resolution.oid),
            row.resolution.size
        ),
        provided,
    }
}

/// Attempt to rehydrate an LFS pointer blob by downloading the real content
/// from the companion LFS object store.
///
/// Downloads the real content from the provided LFS object store and verifies
/// SHA-256 integrity before the caller chunks it as Crab-native content.
async fn rehydrate_lfs_pointer(
    pointer: &crab_git::lfs_pointer::LfsPointer,
    lfs_store: &crab_lfs::LfsObjectStore,
) -> Result<Bytes> {
    Ok(lfs_store.verify(&pointer.oid).await?)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]
#[path = "ingest_tests.rs"]
mod tests;
