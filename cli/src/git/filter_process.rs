//! Long-running filter protocol v2 implementation.
//!
//! Git invokes this as `git-filter-process` and communicates via stdin/stdout
//! using the packet-line framing from `gix-packetline`. The protocol declares
//! `clean`, `smudge`, and `delay` capabilities.
//!
//! Because the filter process is stdin/stdout bound (blocking I/O), all
//! packet-line reads and writes run inside `spawn_blocking`. The async
//! boundary lives in the command dispatch loop.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::core::context::AppContext;
use crate::core::error::{CrabError, Result};
use crate::git::prefetch::PrefetchQueue;
use crate::git::worktree::WorktreeContext;
use crate::speculation::access_db::AsyncAccessDb;
use crate::speculation::driver::SpeculativeDriver;
use crate::speculation::predictor::Predictor;
use crab_git::lfs_pointer::MAX_LFS_POINTER_SIZE;
use crab_git::pointer_detect::{PointerKind, classify};
use crab_lfs::LfsObjectStore;
use crab_staging::StagingArea;
use crab_types::pointer::{MAX_POINTER_SIZE, Pointer};

use bytes::Bytes;

/// Protocol version string sent by git during the handshake.
const GIT_FILTER_CLIENT: &str = "git-filter-client";

/// Protocol version we declare.
const FILTER_PROTOCOL_VERSION: &str = "version=2";

/// Capabilities we advertise to git.
const CAPABILITIES: &[&str] = &["clean", "smudge", "delay"];
const SPECULATION_DECAY_WINDOW_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Synchronously resolves an LFS object store when a non-lazy smudge needs it.
pub type LfsStoreLoader = Arc<dyn Fn() -> Option<Arc<LfsObjectStore>> + Send + Sync + 'static>;

#[derive(Clone)]
struct LfsStoreSource {
    eager: Option<Arc<LfsObjectStore>>,
    loader: Option<LfsStoreLoader>,
    resolved: Arc<std::sync::OnceLock<Option<Arc<LfsObjectStore>>>>,
}

impl LfsStoreSource {
    #[cfg(test)]
    fn eager(store: Option<Arc<LfsObjectStore>>) -> Self {
        Self::new(store, None)
    }

    fn new(store: Option<Arc<LfsObjectStore>>, loader: Option<LfsStoreLoader>) -> Self {
        Self {
            eager: store,
            loader,
            resolved: Arc::new(std::sync::OnceLock::new()),
        }
    }

    fn resolve(&self) -> Option<Arc<LfsObjectStore>> {
        if let Some(store) = &self.eager {
            return Some(Arc::clone(store));
        }

        let loader = self.loader.as_ref()?;
        self.resolved.get_or_init(|| loader()).clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FilterWorktreePaths {
    current_worktree_root: PathBuf,
    shared_staging_root: PathBuf,
}

#[derive(Debug)]
enum SmudgeOutput {
    Bytes(Bytes),
    LfsFile {
        path: PathBuf,
        oid: [u8; 32],
        size: u64,
    },
    TemporaryFile(tempfile::TempPath),
}

#[derive(Debug)]
enum SmudgeInput {
    PointerCandidate(Vec<u8>),
    PassthroughFile(tempfile::TempPath),
}

/// Interval for checking whether a silent filter's parent has exited.
///
/// Git can spend arbitrarily long consuming a large smudge result. Silence
/// alone must not terminate its filter; reparenting identifies an orphan even
/// when another process still holds the input pipe open.
#[cfg(unix)]
pub const FILTER_PARENT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Git may run a second Git that cleans through its own filter while this one
/// waits, as `git stash` does with `update-index`. That filter needs the staging
/// lock, so a session releases it once Git has been quiet this long.
#[cfg(unix)]
const STAGING_IDLE_RELEASE: std::time::Duration = std::time::Duration::from_millis(500);

/// Runs the long-running filter protocol v2 loop.
///
/// Reads packet-line framed commands from `input` and writes responses to
/// `output`. Each clean/smudge operation is dispatched to the provided
/// `handler`. Session state (bloom filter, chunk buffer) is maintained
/// across operations within a single invocation.
///
/// When `lfs_store` is provided, smudge operations can download LFS objects
/// for non-lazy mode. Pass `None` when LFS support is not configured.
///
/// When `prefetch` is provided, smudge commands that arrive with
/// `can-delay=1` are queued for background reconstruction via the
/// [`PrefetchQueue`]. Pass `None` to disable delayed-smudge handling
/// (e.g. when no remote is configured) — the filter falls back to the
/// inline smudge path for every request.
///
/// When `hydrator` is provided, non-lazy smudge of crab pointers
/// reconstructs the file inline via the shard-based hydration pipeline.
/// Pass `None` when no remote is configured — the filter falls back to
/// passing the pointer through unchanged.
///
/// Uses `spawn_blocking` internally since `gix-packetline` uses blocking I/O.
pub async fn run_filter_process<R, W>(
    input: R,
    output: W,
    ctx: AppContext,
    lfs_store: Option<Arc<LfsObjectStore>>,
    prefetch: Option<Arc<PrefetchQueue>>,
    hydrator: Option<Arc<crate::cmd::hydrate::HydrationRuntime>>,
    #[cfg(unix)] idle: Option<(std::os::fd::RawFd, std::time::Duration)>,
) -> Result<()>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    run_filter_process_with_lfs_loader(
        input,
        output,
        ctx,
        lfs_store,
        None,
        prefetch,
        Ok(hydrator),
        #[cfg(unix)]
        idle,
    )
    .await
}

/// Runs the filter protocol with an optional lazy LFS store resolver.
///
/// The resolver is called only after a non-lazy LFS smudge misses the local
/// cache. This keeps clean and cache-hit smudge operations independent of
/// remote configuration while preserving the existing eager-store API.
pub async fn run_filter_process_with_lfs_loader<R, W>(
    input: R,
    output: W,
    ctx: AppContext,
    lfs_store: Option<Arc<LfsObjectStore>>,
    lfs_store_loader: Option<LfsStoreLoader>,
    prefetch: Option<Arc<PrefetchQueue>>,
    hydrator: Result<Option<Arc<crate::cmd::hydrate::HydrationRuntime>>>,
    #[cfg(unix)] idle: Option<(std::os::fd::RawFd, std::time::Duration)>,
) -> Result<()>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    // Preserve provider/setup failure until a native candidate needs semantic
    // authority; ordinary clean and staging work remains independent of origin.
    let (hydrator, capture_error) = match hydrator {
        Ok(hydrator) => (hydrator, None),
        Err(error) => (None, Some(Arc::new(error))),
    };
    // Do NOT open the staging area here. Staging is only needed by
    // the `clean` command; deferring the open until the first clean
    // arrives means `git status` — which only drives smudge commands
    // through the filter — never acquires `LOCK_EX` on the staging
    // root and doesn't block on a concurrent `crab add`. The
    // blocking open still happens for sessions that actually do stage,
    // just one level deeper inside the dispatch loop.
    let staging_root = resolve_staging_root();

    let handle = tokio::runtime::Handle::current();

    // Lazy-open cell shared between the outer task (for final flush)
    // and the blocking loop. `std::sync::Mutex` is fine because the
    // cell is only inspected from synchronous code inside
    // `spawn_blocking`; the lock is never held across `.await`.
    let staging_cell: Arc<std::sync::Mutex<LazyStaging>> =
        Arc::new(std::sync::Mutex::new(LazyStaging::from_root(staging_root)));
    let lfs_store = LfsStoreSource::new(lfs_store, lfs_store_loader);

    // Lazily-initialized speculation state. Initialized on the first
    // smudge when `hydrate.speculative = true`; `None` otherwise.
    let speculation_cell: Arc<std::sync::Mutex<Option<Arc<SpeculationState>>>> =
        Arc::new(std::sync::Mutex::new(None));

    // Pre-initialize speculation if enabled so the first smudge doesn't
    // pay the SQLite open cost on the hot path.
    if ctx.config().hydrate.speculative {
        let concurrency = ctx.config().hydrate.speculative_concurrency;
        if let Some(state) = init_speculation(
            concurrency,
            hydrator.clone(),
            Some(Arc::clone(ctx.metrics_arc())),
        )
        .await
        {
            let mut guard = speculation_cell
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = Some(Arc::new(state));
        }
    }

    let prefetch_clone = prefetch.clone();
    let hydrator_clone = hydrator.clone();
    let staging_cell_clone = staging_cell.clone();
    let speculation_cell_clone = speculation_cell.clone();
    let handle_clone = handle.clone();
    #[cfg(unix)]
    let git_pipe = idle.map(|(fd, _)| fd);
    let result = tokio::task::spawn_blocking(move || {
        #[cfg(unix)]
        let input: Box<dyn Read + Send> = match idle {
            Some((fd, interval)) => Box::new(ParentRead::new(input, fd, interval)),
            None => Box::new(input),
        };
        #[cfg(not(unix))]
        let input: Box<dyn Read + Send> = Box::new(input);

        let input = BufReader::with_capacity(256 * 1024, input);
        let mut output = BufWriter::with_capacity(256 * 1024, output);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_filter_loop_with_lfs_source(
                input,
                &mut output,
                ctx,
                staging_cell_clone,
                lfs_store,
                prefetch_clone,
                hydrator_clone,
                capture_error,
                Some(handle_clone),
                speculation_cell_clone,
                #[cfg(unix)]
                git_pipe,
            )
        }));
        // Every complete response is explicitly flushed. On failure, discard
        // pending bytes so BufWriter's destructor cannot retry a broken frame.
        let _ = output.into_parts();
        result.unwrap_or_else(|panic_info| {
            Err(CrabError::Internal(format!(
                "filter session panicked: {}",
                panic_payload_to_string(&panic_info)
            )))
        })
    })
    .await
    .map_err(|e| CrabError::Internal(format!("filter process task panicked: {e}")))
    .and_then(|result| result);

    // Drain the prefetch queue so no background reconstructors outlive
    // the filter session. This fires the shared cancellation token and
    // joins every remaining task.
    if let Some(pf) = prefetch {
        pf.drain_for_shutdown().await;
    }

    if let Some(hydrator) = hydrator
        && let Err(error) = crate::cmd::hydrate::Hydrator::shutdown(hydrator.as_ref()).await
    {
        tracing::warn!(%error, "filter native capture shutdown failed");
    }

    // Final flush: only meaningful if the session actually opened the
    // staging area (at least one `clean` command arrived). Sessions
    // that only smudged never touched staging and there's nothing to
    // flush.
    let final_staging = {
        let mut cell = staging_cell
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::replace(&mut *cell, LazyStaging::Unavailable)
    };
    if let LazyStaging::Writer(sa) = final_staging {
        match Arc::try_unwrap(sa) {
            Ok(s) => {
                if let Err(e) = s.close().await {
                    tracing::warn!(error = %e, "failed to close staging area cleanly");
                }
            }
            Err(arc) => {
                // Another Arc<StagingArea> clone still exists — typically a
                // StagingChunkStager attached to the CleanSession, or a
                // background task that outlived the loop. Those clones keep
                // the staging flock alive until they drop, so log the strong
                // count to make leaks diagnosable. EOF or parent exit ends
                // the filter session and releases leaked flocks via fd close.
                tracing::warn!(
                    strong_count = Arc::strong_count(&arc),
                    "staging area still referenced; flock held until clones drop"
                );
            }
        }
    }

    result
}

/// State of the filter session's staging area, opened lazily.
///
/// The filter session starts in [`Unopened`] when a staging root can be
/// resolved, even if the directory has not been created yet. The first
/// `clean` command creates/opens it and transitions to [`Writer`] by
/// acquiring `LOCK_EX`; if that acquisition fails after the blocking
/// budget, the cell transitions to [`Locked`] so subsequent cleans
/// surface the same holder PID without retrying the flock. While Git is quiet
/// the session closes its writer and returns to [`Unopened`].
///
/// Smudge commands never touch this cell, so a `git status` that only
/// drives smudges never acquires a lock and can run concurrently with
/// `crab add`.
///
/// [`Unopened`]: LazyStaging::Unopened
/// [`Unavailable`]: LazyStaging::Unavailable
/// [`Writer`]: LazyStaging::Writer
/// [`Locked`]: LazyStaging::Locked
enum LazyStaging {
    /// Staging root has been resolved and has not been opened yet.
    /// First `clean` dispatch calls [`StagingArea::open_blocking_default`]
    /// and transitions the cell into one of the terminal variants below.
    Unopened { staging_root: PathBuf },
    /// Writable handle held for the rest of the session.
    Writer(Arc<StagingArea>),
    /// Lock was held by another process for the full blocking budget.
    /// Cached so repeated cleans in the same session don't each wait
    /// out their own `FLOCK_BLOCKING_DEFAULT_BUDGET`.
    Locked { holder_pid: Option<u32> },
    /// Either `.crab` couldn't be resolved or an `open` error other
    /// than `StagingLocked` surfaced. Clean refuses with `CRAB-E0081`;
    /// smudge continues.
    Unavailable,
}

impl LazyStaging {
    /// Build the initial cell state from a resolved staging root.
    fn from_root(root: Option<PathBuf>) -> Self {
        match root {
            Some(path) => Self::Unopened { staging_root: path },
            _ => Self::Unavailable,
        }
    }
}

/// Outcome of acquiring a writer handle on the first `clean`.
///
/// Mirrors the transitions out of [`LazyStaging::Unopened`]; the caller
/// uses the outcome to either attach a real stager to the clean
/// session or mark the session staging-unavailable.
enum StagingAcquire {
    /// Writable handle, ready to stage chunks.
    Writer(Arc<StagingArea>),
    /// Lock held elsewhere after the full wait budget.
    Locked { holder_pid: Option<u32> },
    /// Staging root doesn't exist or open failed for a non-lock reason.
    Unavailable,
}

// ---------------------------------------------------------------------------
// Speculative hydration session state
// ---------------------------------------------------------------------------

/// Lazily-initialized speculation system for the filter-process session.
///
/// Created once on the first smudge when `hydrate.speculative = true` and
/// reused for the rest of the session. Initialization failures are
/// swallowed — speculation bugs must never break smudge.
struct SpeculationState {
    access_db: AsyncAccessDb,
    driver: Arc<SpeculativeDriver>,
    run_id: String,
    /// Handle for the background roll-up task; aborted on drop.
    _rollup_handle: tokio::task::JoinHandle<()>,
    /// Handle for the daily decay task; aborted on drop.
    _decay_handle: tokio::task::JoinHandle<()>,
}

/// Lazily initialize the speculation system.
///
/// Opens the current worktree's access DB, creates a predictor and driver,
/// and spawns the background roll-up task. Returns `None` on any error —
/// speculation is strictly best-effort.
async fn init_speculation(
    concurrency: usize,
    hydrator: Option<Arc<crate::cmd::hydrate::HydrationRuntime>>,
    metrics: Option<Arc<crate::core::metrics::Metrics>>,
) -> Option<SpeculationState> {
    let worktree_ctx = crate::git::worktree::WorktreeContext::resolve().ok()?;
    let repo_root = worktree_ctx.current_worktree_root.clone();
    let db_path = crate::speculation::access_db::path_for_context(&worktree_ctx);
    if let Some(parent) = db_path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tracing::warn!(
            path = %parent.display(),
            error = %e,
            "speculation: failed to create per-worktree state directory"
        );
        return None;
    }

    let access_db = match AsyncAccessDb::open(db_path).await {
        Ok(db) => db,
        Err(e) => {
            tracing::warn!(error = %e, "speculation: failed to open access DB");
            return None;
        }
    };

    let predictor = Arc::new(Predictor::new(
        access_db.clone(),
        crate::speculation::predictor::DEFAULT_WINDOW_MS,
        crate::speculation::predictor::DEFAULT_TOP_K,
        crate::speculation::predictor::DEFAULT_MIN_COUNT,
    ));

    let rollup_handle = Arc::clone(&predictor)
        .spawn_background_rollup(crate::speculation::predictor::DEFAULT_DEBOUNCE_MS);

    // Build the hydrate callback. When a ShardHydrator is available,
    // use it for real reconstruction; otherwise the callback is a no-op
    // (speculation still records co-access for future sessions).
    let hydrate_fn: Arc<dyn crate::speculation::driver::HydrateFn> = if let Some(h) = hydrator {
        Arc::new(move |path: String| {
            let h = Arc::clone(&h);
            Box::pin(async move { warm_pointer_cache(Path::new(&path), &h).await })
                as std::pin::Pin<
                    Box<dyn std::future::Future<Output = crate::core::error::Result<()>> + Send>,
                >
        })
    } else {
        Arc::new(|_path: String| {
            Box::pin(async { Ok(()) })
                as std::pin::Pin<
                    Box<dyn std::future::Future<Output = crate::core::error::Result<()>> + Send>,
                >
        })
    };

    // The is_hydrated check reads the first bytes of the file on disk
    // to see if it's still a pointer (dehydrated) or real content.
    let repo_root_owned = repo_root;
    let is_hydrated_fn: Arc<dyn Fn(&str) -> bool + Send + Sync> =
        Arc::new(move |rel_path: &str| {
            let full = repo_root_owned.join(rel_path);
            path_is_hydrated(&full)
        });

    // Cache-pressure callback: when the chunk cache is ≥80% full,
    // speculation pauses to avoid evicting useful cached data.
    //
    // TODO(#cache-pressure): Wire to real ChunkCache usage metrics once
    // xet-core's DiskCache exposes a cheap current-size query. For now
    // this always reports no pressure so speculation runs unrestricted.
    let cache_pressure_fn: Option<Arc<dyn Fn() -> bool + Send + Sync>> = Some(Arc::new(|| false));

    let driver = if let Some(m) = metrics {
        Arc::new(SpeculativeDriver::with_metrics(
            predictor,
            concurrency,
            hydrate_fn,
            is_hydrated_fn,
            cache_pressure_fn,
            m,
        ))
    } else {
        Arc::new(SpeculativeDriver::new(
            predictor,
            concurrency,
            hydrate_fn,
            is_hydrated_fn,
            cache_pressure_fn,
        ))
    };

    let run_id = uuid::Uuid::now_v7().to_string();

    // One-time startup decay: remove entries older than 30 days.
    match access_db.decay(SPECULATION_DECAY_WINDOW_MS).await {
        Ok(removed) if removed > 0 => {
            tracing::info!(removed, "speculation: startup decay removed old entries");
        }
        Ok(_) => {
            tracing::debug!("speculation: startup decay found nothing to remove");
        }
        Err(e) => {
            tracing::warn!(error = %e, "speculation: startup decay failed");
        }
    }

    let decay_handle = spawn_daily_decay(access_db.clone());

    tracing::info!(run_id = %run_id, concurrency, "speculation system initialized");

    Some(SpeculationState {
        access_db,
        driver,
        run_id,
        _rollup_handle: rollup_handle,
        _decay_handle: decay_handle,
    })
}

async fn warm_pointer_cache(
    path: &Path,
    hydrator: &crate::cmd::hydrate::HydrationRuntime,
) -> Result<()> {
    // The file may have been hydrated since prediction; never collect its
    // payload merely to decide whether it is a pointer.
    let file = tokio::fs::File::open(path).await?;
    let mut reader = tokio::io::AsyncReadExt::take(file, MAX_POINTER_SIZE as u64 + 1);
    let mut content = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut content).await?;
    if hydrator.is_literal_pointer(&content).await? {
        return Ok(());
    }
    let pointer = Pointer::parse(&content)?;
    // Warming needs verified cache fills, not a retained whole file.
    hydrator.reconstruct_to_writer(&pointer, io::sink()).await?;
    Ok(())
}

fn path_is_hydrated(path: &Path) -> bool {
    // classify rejects this many bytes, so a bounded prefix preserves its
    // Crab/LFS size rules even if the worktree file is growing concurrently.
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut bytes = Vec::new();
    if file
        .take(crab_git::lfs_pointer::MAX_LFS_POINTER_SIZE as u64)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return false;
    }
    matches!(classify(&bytes), PointerKind::NotAPointer)
}

/// Spawn a background task that runs decay once every 24 hours.
///
/// Errors are logged and retried on the next cycle — the task never
/// terminates on its own (it runs until the process exits or the
/// handle is aborted).
fn spawn_daily_decay(db: AsyncAccessDb) -> tokio::task::JoinHandle<()> {
    const TWENTY_FOUR_HOURS: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

    tracing::info!("spawning daily speculation decay task");

    tokio::spawn(async move {
        let mut interval = tokio::time::interval(TWENTY_FOUR_HOURS);

        // The first tick completes immediately; consume it because
        // startup decay already ran in init_speculation.
        interval.tick().await;

        loop {
            interval.tick().await;

            match db.decay(SPECULATION_DECAY_WINDOW_MS).await {
                Ok(removed) if removed > 0 => {
                    tracing::info!(removed, "daily speculation decay removed old entries");
                }
                Ok(_) => {
                    tracing::debug!("daily speculation decay: nothing to remove");
                }
                Err(e) => {
                    tracing::warn!(error = %e, "daily speculation decay failed; will retry next cycle");
                }
            }
        }
    })
}

/// Resolve `.crab/staging` from the repo root, or `None` if the repo
/// can't be discovered. Captured once at session start so subsequent
/// lazy opens don't re-walk the filesystem on every clean.
fn filter_paths_from_context(ctx: &WorktreeContext) -> FilterWorktreePaths {
    FilterWorktreePaths {
        current_worktree_root: ctx.current_worktree_root.clone(),
        shared_staging_root: ctx.shared_staging_dir(),
    }
}

fn resolve_filter_worktree_paths() -> Option<FilterWorktreePaths> {
    WorktreeContext::resolve()
        .ok()
        .map(|ctx| filter_paths_from_context(&ctx))
}

fn resolve_staging_root() -> Option<PathBuf> {
    resolve_filter_worktree_paths().map(|paths| paths.shared_staging_root)
}

fn resolve_current_worktree_root() -> Option<PathBuf> {
    resolve_filter_worktree_paths().map(|paths| paths.current_worktree_root)
}

/// Flush staged chunks and drop the staging lock; the next clean reopens it.
#[cfg(unix)]
fn release_staging_writer(
    session: &mut super::clean::CleanSession,
    cell: &std::sync::Mutex<LazyStaging>,
    handle: &tokio::runtime::Handle,
) -> Result<()> {
    let mut guard = cell
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let writer = match std::mem::replace(&mut *guard, LazyStaging::Unavailable) {
        LazyStaging::Writer(writer) => writer,
        other => {
            *guard = other;
            return Ok(());
        }
    };
    // The session's stager holds its own reference to the writer.
    session.release_chunk_stager();
    match Arc::try_unwrap(writer) {
        Ok(writer) => {
            *guard = LazyStaging::Unopened {
                staging_root: writer.root().to_path_buf(),
            };
            drop(guard);
            // A failed flush loses staged chunks, so it must fail the session.
            handle.block_on(writer.close())?;
        }
        // Still in use elsewhere: reopening would contend with ourselves.
        Err(writer) => *guard = LazyStaging::Writer(writer),
    }
    Ok(())
}

/// Transition the lazy cell to a writer, or to a terminal failure
/// variant. Idempotent: once the cell reaches a terminal variant it
/// stays there for the rest of the session.
///
/// Uses the blocking-default flock budget so concurrent clean filters
/// and `crab add` invocations queue rather than erroring out on the
/// first collision. When the budget expires, the `Locked` variant is
/// cached and the error surfaces to git as `CRAB-E0081`.
async fn acquire_writer(cell: &std::sync::Mutex<LazyStaging>) -> StagingAcquire {
    // Phase 1: inspect current state without holding the lock across
    // `.await`. Short-circuit if already terminal.
    let staging_root = {
        let guard = cell
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &*guard {
            LazyStaging::Writer(sa) => return StagingAcquire::Writer(sa.clone()),
            LazyStaging::Locked { holder_pid } => {
                return StagingAcquire::Locked {
                    holder_pid: *holder_pid,
                };
            }
            LazyStaging::Unavailable => return StagingAcquire::Unavailable,
            LazyStaging::Unopened { staging_root } => staging_root.clone(),
        }
    };

    // Phase 2: open the staging area with the shared blocking budget.
    // A clean command is writing staged chunks, so ordinary `git add`
    // must queue behind concurrent `crab add` / clean-filter writers
    // instead of failing after a filter-specific short timeout. Smudge
    // and cache-hit clean paths never reach this branch.
    let open_result = StagingArea::open_blocking_default(staging_root).await;

    // Phase 3: install the outcome. Filter dispatch is serial today so
    // a concurrent acquire isn't expected, but the Mutex re-check is
    // cheap insurance against future refactors.
    let mut guard = cell
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match &*guard {
        LazyStaging::Writer(sa) => return StagingAcquire::Writer(sa.clone()),
        LazyStaging::Locked { holder_pid } => {
            return StagingAcquire::Locked {
                holder_pid: *holder_pid,
            };
        }
        LazyStaging::Unavailable => return StagingAcquire::Unavailable,
        LazyStaging::Unopened { .. } => {}
    }

    match open_result {
        Ok(sa) => {
            let arc = Arc::new(sa);
            *guard = LazyStaging::Writer(arc.clone());
            StagingAcquire::Writer(arc)
        }
        Err(crab_staging::StagingError::StagingLocked { holder_pid }) => {
            tracing::warn!(
                ?holder_pid,
                "staging area is locked after waiting for the default budget; \
                 clean operations will fail with E0081"
            );
            *guard = LazyStaging::Locked { holder_pid };
            StagingAcquire::Locked { holder_pid }
        }
        Err(e) => {
            tracing::warn!(error = %e, "could not open staging area");
            *guard = LazyStaging::Unavailable;
            StagingAcquire::Unavailable
        }
    }
}

/// Filter command parsed from the protocol stream.
#[derive(Debug, Clone)]
struct FilterCommand {
    command: FilterOperation,
    pathname: String,
    /// Additional key=value metadata from the command header. Used to
    /// observe the `can-delay=1` capability that git sets on smudge
    /// commands eligible for delayed processing.
    metadata: HashMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterOperation {
    Clean,
    Smudge,
    ListAvailableBlobs,
}

impl FilterCommand {
    /// Returns true when git sent `can-delay=1` on this command,
    /// indicating the filter may respond "delayed" and retrieve the
    /// real content later via `list_available_blobs`.
    fn can_delay(&self) -> bool {
        matches!(
            self.metadata.get("can-delay").map(String::as_str),
            Some("1")
        )
    }
}

/// Blocking filter protocol loop.
///
/// Performs the v2 handshake, then enters the command loop. Each operation
/// is isolated via `catch_unwind` so a panic in one clean/smudge does not
/// tear down the session.
#[allow(clippy::needless_pass_by_value)]
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
fn run_filter_loop<R: BufRead, W: Write>(
    input: R,
    output: W,
    ctx: AppContext,
    staging_cell: Arc<std::sync::Mutex<LazyStaging>>,
    lfs_store: Option<Arc<LfsObjectStore>>,
    prefetch: Option<Arc<PrefetchQueue>>,
    hydrator: Option<Arc<crate::cmd::hydrate::HydrationRuntime>>,
    handle: Option<tokio::runtime::Handle>,
    speculation: Arc<std::sync::Mutex<Option<Arc<SpeculationState>>>>,
) -> Result<()> {
    run_filter_loop_with_lfs_source(
        input,
        output,
        ctx,
        staging_cell,
        LfsStoreSource::eager(lfs_store),
        prefetch,
        hydrator,
        None,
        handle,
        speculation,
        #[cfg(unix)]
        None,
    )
}

#[allow(clippy::needless_pass_by_value)]
#[allow(clippy::too_many_arguments)]
fn run_filter_loop_with_lfs_source<R: BufRead, W: Write>(
    mut input: R,
    mut output: W,
    ctx: AppContext,
    staging_cell: Arc<std::sync::Mutex<LazyStaging>>,
    lfs_store: LfsStoreSource,
    prefetch: Option<Arc<PrefetchQueue>>,
    hydrator: Option<Arc<crate::cmd::hydrate::HydrationRuntime>>,
    capture_error: Option<Arc<CrabError>>,
    handle: Option<tokio::runtime::Handle>,
    speculation: Arc<std::sync::Mutex<Option<Arc<SpeculationState>>>>,
    #[cfg(unix)] git_pipe: Option<std::os::fd::RawFd>,
) -> Result<()> {
    handshake(&mut input, &mut output)?;

    // Start with a no-op stager. The first `clean` command lazily
    // opens the staging area (LOCK_EX) and swaps in a real
    // `StagingChunkStager` via `CleanSession::set_chunk_stager`.
    // Sessions that only receive smudge commands never touch staging
    // and never acquire `LOCK_EX` — that's what lets `git status` run
    // concurrently with `crab add`.
    let mut session = super::clean::CleanSession::new(ctx.clone());

    // Seed the session's staging-unavailable flag from the cell's
    // current state so a `clean` that arrives before any open attempt
    // still surfaces a truthful error in the edge cases (missing
    // `.crab/staging` or pre-cached Locked). Successful lazy open
    // later clears the flag via `set_chunk_stager`; a terminal failure
    // re-asserts it via `set_staging_locked` / `set_staging_unavailable`.
    {
        let cell = staging_cell
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &*cell {
            LazyStaging::Unopened { .. } | LazyStaging::Writer(_) => {
                // Optimistic: no open attempted yet (Unopened) or already
                // writable (Writer from a previous clean in this session).
                // Leave the flag unset so a clean can proceed normally.
            }
            LazyStaging::Locked { holder_pid } => {
                session.set_staging_locked(*holder_pid);
            }
            LazyStaging::Unavailable => {
                session.set_staging_unavailable();
            }
        }
    }

    // Load persisted bloom filter from a previous session so the fast
    // path is effective immediately (no cold-start penalty).
    session.load_bloom_from_cache();

    let mut file_index_checker_attempted = false;

    // Configure LFS support: set the current worktree root for
    // .gitattributes lookup and LFS store for content staging.
    if let Some(root) = resolve_current_worktree_root() {
        session.set_repo_root(root);
    }
    loop {
        // Check for cancellation between operations.
        ctx.check_cancelled()?;

        #[cfg(unix)]
        if let (Some(fd), Some(handle)) = (git_pipe, handle.as_ref())
            && !read_ready(fd, STAGING_IDLE_RELEASE).map_err(CrabError::Io)?
        {
            release_staging_writer(&mut session, &staging_cell, handle)?;
        }

        let Some(cmd) = read_command(&mut input)? else {
            break;
        };

        let is_lfs_clean = cmd.command == FilterOperation::Clean
            && session.resolve_filter_for(&cmd.pathname)
                == Some(crate::git::filter_attr_cache::FilterKind::Lfs);
        if cmd.command == FilterOperation::Clean && !is_lfs_clean && !file_index_checker_attempted {
            file_index_checker_attempted = true;
            if let Some(handle) = handle.as_ref() {
                install_clean_file_index_checker(&mut session, &ctx, handle);
            }
        }

        // Dispatch and recovery share the content boundary. A fresh reader
        // during recovery would consume the next request after a late failure.
        let mut content = PktLineReader::from_read(&mut input);
        let mut response = FilterResponse::new(&mut output);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            dispatch_command(
                &cmd,
                &mut content,
                &mut response,
                &mut session,
                &ctx,
                &staging_cell,
                &lfs_store,
                prefetch.as_ref(),
                hydrator.as_ref(),
                capture_error.as_ref(),
                handle.as_ref(),
                &speculation,
            )
        }));

        let error = match result {
            Ok(Ok(())) => continue,
            Ok(Err(e)) => {
                tracing::error!(
                    command = ?cmd.command,
                    path = %cmd.pathname,
                    error = %e,
                    "filter operation failed"
                );
                e
            }
            Err(panic_info) => {
                let msg = panic_payload_to_string(&panic_info);
                tracing::error!(
                    command = ?cmd.command,
                    path = %cmd.pathname,
                    panic = %msg,
                    "filter operation panicked"
                );
                CrabError::Internal(format!("filter operation panicked: {msg}"))
            }
        };
        session.reset_transient_state();
        if matches!(response.state, ResponseState::Complete) {
            continue;
        }
        // A partial response cannot be replaced with a new status list: Git
        // would parse that status as content or as the remainder of a packet.
        if matches!(response.state, ResponseState::Started)
            || matches!(content.state, ContentState::Failed)
        {
            return Err(error);
        }
        // Git requires the content flush before an error response. Delayed
        // blob-list requests have no body; malformed content ends the session
        // because its next packet boundary cannot be recovered safely.
        if matches!(
            cmd.command,
            FilterOperation::Clean | FilterOperation::Smudge
        ) {
            while content.read_packet()?.is_some() {}
        }
        write_status(&mut output, "error")?;
        write_flush(&mut output)?;
        output.flush().map_err(CrabError::Io)?;
    }

    // Persist the bloom filter so the next filter-process session
    // starts with a warm fast-path.
    session.save_bloom_to_cache();

    Ok(())
}

fn install_clean_file_index_checker(
    session: &mut super::clean::CleanSession,
    ctx: &AppContext,
    handle: &tokio::runtime::Handle,
) {
    let Some(remote_url) = ctx.config().remote_url.as_deref() else {
        return;
    };
    let parsed = match crate::git::url::CrabUrl::parse(remote_url) {
        Ok(parsed) => parsed,
        Err(e) => {
            tracing::debug!(
                remote_url,
                error = %e,
                "filter clean: remote file-index fast path disabled; remote URL is not crab://"
            );
            session.set_file_index_checker(Box::new(super::clean::FailedFileIndexChecker(
                Arc::new(e),
            )));
            return;
        }
    };

    let cancel = ctx.cancel_token();
    let selection = match handle.block_on(
        crate::replication::StoreResolver::new(ctx.config(), &parsed, &cancel)
            .read_store("filter-clean-file-index"),
    ) {
        Ok(selection) => selection,
        Err(e) => {
            tracing::warn!(
                remote_url,
                error = %e,
                "filter clean: remote file-index fast path disabled; failed to build read store"
            );
            session.set_file_index_checker(Box::new(super::clean::FailedFileIndexChecker(
                Arc::new(e),
            )));
            return;
        }
    };

    let shard_hint_scope = crate::cache::shard_hints::ShardHintScope::new(
        &selection.store.bucket_identity(),
        selection.router.global_prefix(),
    );

    let router = file_index_checker_router(
        selection.store,
        selection.router.repo_prefix().to_owned(),
        ctx,
        handle,
    );
    session.load_shard_hints_from_cache(&shard_hint_scope);
    session.set_file_index_checker(Box::new(super::clean::StoreFileIndexChecker::new(
        router,
        handle.clone(),
    )));
}

fn file_index_checker_router(
    store: crate::storage::store::Store,
    repo_prefix: String,
    ctx: &AppContext,
    handle: &tokio::runtime::Handle,
) -> crate::storage::StoreLayout {
    let scope = store.storage_scope().cloned();
    let identity = store.bucket_identity();
    let checker_store = match handle.block_on(crab_cache_store::CachingStore::try_build_healthy(
        store.as_storage().clone(),
        &ctx.config().cache,
    )) {
        Some(cache) => {
            let mut wrapped = crate::storage::store::Store::new(cache.object_store())
                .with_bucket_identity(identity);
            if let Some(scope) = scope {
                wrapped = wrapped.with_storage_scope(scope);
            }
            wrapped
        }
        None => store,
    };

    crate::storage::StoreLayout::new(checker_store, repo_prefix)
}

/// Perform the git filter protocol v2 handshake.
///
/// Expects:
///   client: "git-filter-client\n" "version=2\n" flush
///   server: "git-filter-server\n" "version=2\n" flush
///   client: "capability=clean\n" ... flush
///   server: "capability=clean\n" "capability=smudge\n" "capability=delay\n" flush
fn handshake<R: Read, W: Write>(input: &mut R, output: &mut W) -> Result<()> {
    // Read client welcome.
    let welcome = read_text_line(input)?
        .ok_or_else(|| CrabError::Protocol("expected git-filter-client".into()))?;
    if welcome != GIT_FILTER_CLIENT {
        return Err(CrabError::Protocol(format!(
            "expected '{GIT_FILTER_CLIENT}', got '{welcome}'"
        )));
    }

    let version =
        read_text_line(input)?.ok_or_else(|| CrabError::Protocol("expected version=2".into()))?;
    if version != FILTER_PROTOCOL_VERSION {
        return Err(CrabError::Protocol(format!(
            "expected '{FILTER_PROTOCOL_VERSION}', got '{version}'"
        )));
    }

    // Consume flush after version.
    let flush_check = read_text_line(input)?;
    if flush_check.is_some() {
        return Err(CrabError::Protocol("expected flush after version".into()));
    }

    // Send server welcome.
    write_text_line(output, "git-filter-server")?;
    write_text_line(output, FILTER_PROTOCOL_VERSION)?;
    write_flush(output)?;
    // Flush immediately — git blocks until it receives our welcome
    // before sending capabilities. Without this flush, the bytes sit
    // in the BufWriter and we deadlock.
    output.flush().map_err(CrabError::Io)?;

    // Read client capabilities until flush.
    let mut client_caps = Vec::new();
    while let Some(line) = read_text_line(input)? {
        if let Some(cap) = line.strip_prefix("capability=") {
            client_caps.push(cap.to_owned());
        }
    }

    tracing::debug!(?client_caps, "client capabilities received");

    // Advertise our capabilities.
    for cap in CAPABILITIES {
        write_text_line(output, &format!("capability={cap}"))?;
    }
    write_flush(output)?;

    output.flush().map_err(CrabError::Io)?;

    Ok(())
}

/// Read a single filter command header (command + pathname + metadata + flush).
///
/// Returns `None` on EOF (git closed stdin).
fn read_command<R: BufRead>(input: &mut R) -> Result<Option<FilterCommand>> {
    // EOF is normal only between requests. Once any header byte arrives,
    // a missing packet or flush is a terminal framing error, not completion.
    if input.fill_buf().map_err(CrabError::Io)?.is_empty() {
        return Ok(None);
    }
    let command_line = read_text_line(input)?
        .ok_or_else(|| CrabError::Protocol("expected filter command, got flush".to_owned()))?;

    // Unknown operations have no agreed content shape. Reject them before
    // dispatch instead of acknowledging or guessing how to drain their body.
    let command = match command_line.strip_prefix("command=") {
        Some("clean") => FilterOperation::Clean,
        Some("smudge") => FilterOperation::Smudge,
        Some("list_available_blobs") => FilterOperation::ListAvailableBlobs,
        _ => {
            return Err(CrabError::Protocol(format!(
                "unsupported filter command: {command_line}"
            )));
        }
    };

    // Read remaining key=value pairs until flush.
    let mut pathname = String::new();
    let mut metadata = HashMap::new();

    while let Some(line) = read_text_line(input)? {
        if let Some(path) = line.strip_prefix("pathname=") {
            path.clone_into(&mut pathname);
        } else if let Some((k, v)) = line.split_once('=') {
            metadata.insert(k.to_owned(), v.to_owned());
        }
    }
    if command != FilterOperation::ListAvailableBlobs && pathname.is_empty() {
        return Err(CrabError::Protocol(
            "filter content request has no pathname".to_owned(),
        ));
    }

    Ok(Some(FilterCommand {
        command,
        pathname,
        metadata,
    }))
}

/// Dispatch a parsed command to the appropriate handler.
///
/// When `prefetch` is attached and git sets `can-delay=1` on a smudge,
/// the request is queued for background reconstruction and the filter
/// immediately replies with `status=delayed`. On `list_available_blobs`
/// the queue is polled and completed pathnames are reported. Ordinary
/// smudge responses follow the standard content-then-flush protocol.
#[allow(clippy::too_many_arguments)]
fn dispatch_command<R: Read, W: Write>(
    cmd: &FilterCommand,
    input: &mut PktLineReader<R>,
    output: &mut FilterResponse<W>,
    session: &mut super::clean::CleanSession,
    ctx: &AppContext,
    staging_cell: &Arc<std::sync::Mutex<LazyStaging>>,
    lfs_store: &LfsStoreSource,
    prefetch: Option<&Arc<PrefetchQueue>>,
    hydrator: Option<&Arc<crate::cmd::hydrate::HydrationRuntime>>,
    capture_error: Option<&Arc<CrabError>>,
    handle: Option<&tokio::runtime::Handle>,
    speculation: &Arc<std::sync::Mutex<Option<Arc<SpeculationState>>>>,
) -> Result<()> {
    match cmd.command {
        FilterOperation::Clean => {
            // Resolve ownership before touching XET staging. LFS has its own
            // cache and remote publication path and must never contend on the
            // XET staging lock in a mixed-repository filter session.
            let is_lfs = session.resolve_filter_for(&cmd.pathname)
                == Some(crate::git::filter_attr_cache::FilterKind::Lfs);
            // Lazily acquire a writer handle on the first clean of the
            // session. Subsequent cleans reuse the cached handle
            // without re-flocking. Sessions that only smudge never
            // reach this branch and never acquire `LOCK_EX`, which is
            // what lets a concurrent `git status` coexist with a
            // long-running `crab add`.
            if is_lfs {
                tracing::debug!(
                    path = %cmd.pathname,
                    "filter clean: LFS route resolved, skipping XET staging"
                );
            } else if let Some(h) = handle {
                match h.block_on(acquire_writer(staging_cell.as_ref())) {
                    StagingAcquire::Writer(sa) => {
                        let stager = super::clean::StagingChunkStager::new(sa, h.clone());
                        session.set_chunk_stager(Box::new(stager));
                    }
                    StagingAcquire::Locked { holder_pid } => {
                        session.set_staging_locked(holder_pid);
                    }
                    StagingAcquire::Unavailable => {
                        session.set_staging_unavailable();
                    }
                }
            } else {
                // No runtime handle is only expected in unit tests
                // that drive `run_filter_loop` synchronously. Fall
                // back to the "unavailable" clean path so the session
                // surfaces the missing dependency instead of
                // producing an unbacked pointer.
                session.set_staging_unavailable();
            }

            // Stream pkt-line packets straight into the CDC chunker and
            // blake3 hasher, bounding peak memory to one packet
            // (≤64 KiB), the ≤1 KiB pointer probe, and the chunker's
            // internal window instead of the full file payload.
            let pointer_bytes = session.clean_stream(&cmd.pathname, input)?;

            output.content_response(|output| write_content(output, &pointer_bytes))?;
        }
        FilterOperation::Smudge => {
            let content = match read_smudge_input_until_flush(input)? {
                SmudgeInput::PointerCandidate(content) => content,
                SmudgeInput::PassthroughFile(path) => {
                    output.content_response(|output| write_content_file(output, &path))?;
                    return Ok(());
                }
            };
            let lazy = ctx.config().checkout.lazy;
            if matches!(classify(&content), PointerKind::Crab(_)) {
                if let Some(error) = capture_error {
                    return Err(CrabError::HydrationFailed {
                        failed: 1,
                        source: Arc::clone(error),
                    });
                }
                if let (Some(hydrator), Some(handle)) = (hydrator, handle)
                    && handle.block_on(hydrator.is_literal_pointer(&content))?
                {
                    output.content_response(|output| write_content(output, &content))?;
                    return Ok(());
                }
            }

            // Speculative hydration: on smudge of a dehydrated file
            // (crab pointer), fire-and-forget record the access event
            // and launch speculative pre-fetches for predicted neighbors.
            // Also check if this file was speculatively pre-hydrated in
            // a previous smudge — if so, record a speculation hit.
            // All errors are swallowed — speculation must never break smudge.
            if ctx.config().hydrate.speculative
                && let PointerKind::Crab(_) = classify(&content)
            {
                let spec_state = {
                    let guard = speculation
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.clone()
                };
                if let (Some(state), Some(h)) = (spec_state, handle) {
                    let pathname = cmd.pathname.clone();
                    let ts_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    let run_id = state.run_id.clone();

                    // Check if this file was speculatively pre-hydrated.
                    let driver_for_hit = Arc::clone(&state.driver);
                    let hit_path = pathname.clone();
                    h.block_on(async move {
                        driver_for_hit.record_hit_if_speculative(&hit_path).await;
                    });

                    // Fire-and-forget access recording.
                    state
                        .access_db
                        .record_access_fire_and_forget(pathname.clone(), ts_ms, run_id);

                    // Launch speculative hydrations for predicted neighbors.
                    let driver = Arc::clone(&state.driver);
                    h.block_on(async move {
                        driver.launch_speculative(&pathname).await;
                    });
                }
            }

            // Delayed-smudge fast path. When git advertises `can-delay=1`
            // and the filter has a prefetch queue wired up, parse the
            // crab pointer and kick off background reconstruction.
            // The filter replies `status=delayed` with no content; git
            // will come back later via `list_available_blobs` +
            // `command=smudge` (without `can-delay`) to collect the
            // reconstructed bytes.
            //
            // LFS pointers and non-pointer content do not benefit from
            // prefetch today — they fall through to the inline path.
            if cmd.can_delay()
                && let (Some(pf), Some(h)) = (prefetch, handle)
                && let PointerKind::Crab(pointer) = classify(&content)
            {
                let pathname = cmd.pathname.clone();
                let pf = pf.clone();
                h.block_on(async move {
                    pf.submit(pathname, pointer).await;
                });

                write_delayed_response(output)?;
                output.flush().map_err(CrabError::Io)?;
                return Ok(());
            }

            // Git retries delayed paths with empty input. A queued read failure
            // must stay an error: inline fallback would turn that empty request
            // into a successful zero-byte file.
            if let (Some(pf), Some(h)) = (prefetch, handle)
                && let Some(file) = h.block_on(pf.take_result_if_present(&cmd.pathname))?
            {
                output.content_response(|output| write_content_file(output, file.path()))?;
                return Ok(());
            }

            let result = match try_stream_lfs_smudge(
                &content,
                &cmd.pathname,
                lfs_store,
                session,
                lazy,
                handle,
            )? {
                Some(output) => output,
                None => smudge_content(
                    &content,
                    &cmd.pathname,
                    lazy,
                    lfs_store,
                    session,
                    hydrator,
                    handle,
                )?,
            };

            output.content_response(|output| write_smudge_output(output, &result))?;
        }
        FilterOperation::ListAvailableBlobs => {
            // Git asks which delayed blobs are ready. Drain the queue's
            // completed list; each pathname is echoed back so git
            // retrieves those first.
            let ready: Vec<String> = if let (Some(pf), Some(h)) = (prefetch, handle) {
                h.block_on(async { pf.wait_completed().await })
            } else {
                Vec::new()
            };

            write_available_blobs_response(output, &ready)?;
            output.flush().map_err(CrabError::Io)?;
        }
    }
    Ok(())
}

fn write_available_blobs_response<W: Write>(output: &mut W, ready: &[String]) -> Result<()> {
    for path in ready {
        write_text_line(output, &format!("pathname={path}"))?;
    }
    write_flush(output)?;
    write_status(output, "success")?;
    write_flush(output)?;
    Ok(())
}

fn write_delayed_response<W: Write>(output: &mut W) -> Result<()> {
    write_status(output, "delayed")?;
    write_flush(output)?;
    Ok(())
}

/// Stream a common LFS smudge case directly from the verified cache file.
///
/// The packet-line response can be written incrementally, so ordinary
/// extension-free LFS objects do not need to be retained as a second full
/// payload in the filter process. Extension-bearing objects fall back to the
/// existing byte-oriented pipeline because extensions transform the content.
fn try_stream_lfs_smudge(
    content: &[u8],
    pathname: &str,
    lfs_store: &LfsStoreSource,
    session: &super::clean::CleanSession,
    lazy: bool,
    handle: Option<&tokio::runtime::Handle>,
) -> Result<Option<SmudgeOutput>> {
    if lazy || !session.should_lfs_smudge(pathname) {
        return Ok(None);
    }
    if matches!(
        session.resolve_filter_for(pathname),
        Some(crate::git::filter_attr_cache::FilterKind::Crab)
    ) {
        return Ok(None);
    }

    let PointerKind::Lfs(pointer) = classify(content) else {
        return Ok(None);
    };
    if !pointer.extensions.is_empty() {
        return Ok(None);
    }

    let lfs_dir = match session_lfs_storage_dir(session) {
        Ok(Some(path)) => path,
        Ok(None) | Err(_) => return Ok(None),
    };
    let local_path = crate::lfs::cache::object_path(&lfs_dir, &pointer.oid);
    if crate::lfs::cache::is_valid(&lfs_dir, &pointer.oid, pointer.size)? {
        return Ok(Some(SmudgeOutput::LfsFile {
            path: local_path,
            oid: pointer.oid,
            size: pointer.size,
        }));
    }

    let Some(store) = lfs_store.resolve() else {
        return if session.should_skip_lfs_download_errors() {
            Ok(Some(SmudgeOutput::Bytes(Bytes::copy_from_slice(content))))
        } else {
            Ok(None)
        };
    };

    let Some(handle) = handle else {
        return Ok(None);
    };
    let temp = crate::lfs::cache::new_temp_path(&lfs_dir)?;
    let temp_path = temp.to_path_buf();
    let result = handle.block_on(store.download_to_file(&pointer.oid, pointer.size, &temp_path));
    match result {
        Ok(()) => {
            let installed = crate::lfs::cache::install_verified_temp_path(
                &lfs_dir,
                &pointer.oid,
                pointer.size,
                temp,
            )?;
            Ok(Some(SmudgeOutput::LfsFile {
                path: installed,
                oid: pointer.oid,
                size: pointer.size,
            }))
        }
        Err(error) if session.should_skip_lfs_download_errors() => {
            tracing::warn!(
                oid = %crab_git::lfs_pointer::hex_encode(&pointer.oid),
                error = %error,
                "smudge: LFS download failed; preserving pointer because skipdownloaderrors is enabled"
            );
            Ok(Some(SmudgeOutput::Bytes(Bytes::copy_from_slice(content))))
        }
        Err(error) => Err(CrabError::from(error)),
    }
}

fn reconstruct_crab_to_temp(
    hydrator: &crate::cmd::hydrate::HydrationRuntime,
    handle: &tokio::runtime::Handle,
    pointer_bytes: &[u8],
) -> Result<tempfile::TempPath> {
    // Git has not consumed this output yet; it is operation state, not an
    // evictable cache entry. A disabled cache must not disable smudging.
    let path = tempfile::NamedTempFile::new()
        .map_err(CrabError::Io)?
        .into_temp_path();
    handle.block_on(hydrator.reconstruct_from_pointer_to_path(pointer_bytes, &path))?;
    Ok(path)
}

/// Classify incoming smudge content and return its bounded output source.
///
/// Dispatches based on pointer type:
/// - LFS pointer + lazy mode → pass through unchanged
/// - LFS pointer + non-lazy mode → download content from LFS object store
/// - Crab pointer + lazy mode → pass through for on-demand hydration
/// - Crab pointer + non-lazy mode → reconstruct from xorbs if store available
/// - Not a pointer → pass through unchanged
fn smudge_content(
    content: &[u8],
    pathname: &str,
    lazy: bool,
    lfs_store: &LfsStoreSource,
    session: &super::clean::CleanSession,
    hydrator: Option<&Arc<crate::cmd::hydrate::HydrationRuntime>>,
    handle: Option<&tokio::runtime::Handle>,
) -> Result<SmudgeOutput> {
    // Resolve filter from .gitattributes before blob classification.
    let resolved_filter = session.resolve_filter_for(pathname);

    match resolved_filter {
        Some(crate::git::filter_attr_cache::FilterKind::Lfs) => {
            // User explicitly chose LFS for this path. If the blob is already
            // an LFS pointer, smudge it. If it's a Crab pointer, warn and try
            // LFS smudge anyway (re-processing will happen on next clean).
            if lazy {
                tracing::debug!(path = %pathname, "smudge: LFS-filtered path in lazy mode, passing through");
                return Ok(SmudgeOutput::Bytes(Bytes::copy_from_slice(content)));
            }
            if !session.should_lfs_smudge(pathname) {
                tracing::debug!(path = %pathname, "smudge: LFS fetch filters excluded path, passing through");
                return Ok(SmudgeOutput::Bytes(Bytes::copy_from_slice(content)));
            }
            // Git LFS deliberately leaves empty tracked files as empty Git
            // blobs. They are not pointers and have no remote dependency.
            if content.is_empty() {
                return Ok(SmudgeOutput::Bytes(Bytes::new()));
            }
            // Try LFS smudge regardless of blob content type.
            if let Ok(ptr) = crab_git::lfs_pointer::LfsPointer::parse(content) {
                let oid_hex = crab_git::lfs_pointer::hex_encode(&ptr.oid);
                if let Some(local) = try_local_lfs_cache(&ptr, session)? {
                    tracing::debug!(oid = %oid_hex, "smudge: LFS-filtered path resolved from local cache");
                    let content = crate::lfs::extension::smudge_content(&ptr, local, pathname)?;
                    return Ok(SmudgeOutput::Bytes(Bytes::from(content)));
                }
                if let Some(store) = lfs_store.resolve() {
                    tracing::debug!(oid = %oid_hex, "smudge: downloading LFS object for LFS-filtered path");
                    let rt = tokio::runtime::Handle::current();
                    let bytes = match rt.block_on(store.verify(&ptr.oid)) {
                        Ok(bytes) => bytes,
                        Err(error) if session.should_skip_lfs_download_errors() => {
                            tracing::warn!(
                                oid = %oid_hex,
                                error = %error,
                                "smudge: LFS download failed; preserving pointer because skipdownloaderrors is enabled"
                            );
                            return Ok(SmudgeOutput::Bytes(Bytes::copy_from_slice(content)));
                        }
                        Err(error) => return Err(CrabError::from(error)),
                    };
                    cache_lfs_locally(&ptr, &bytes, session)?;
                    let content =
                        crate::lfs::extension::smudge_content(&ptr, bytes.to_vec(), pathname)?;
                    return Ok(SmudgeOutput::Bytes(Bytes::from(content)));
                }
                if session.should_skip_lfs_download_errors() {
                    tracing::warn!(
                        oid = %oid_hex,
                        "smudge: LFS object unavailable; preserving pointer because skipdownloaderrors is enabled"
                    );
                    return Ok(SmudgeOutput::Bytes(Bytes::copy_from_slice(content)));
                }
                tracing::warn!(oid = %oid_hex, "smudge: LFS object not available for LFS-filtered path");
                return Err(CrabError::Configuration {
                    key: "lfs remote".to_owned(),
                    origin: "non-lazy LFS smudge could not resolve a remote store".to_owned(),
                });
            }
            // Content isn't an LFS pointer — pass through.
            tracing::debug!(path = %pathname, "smudge: LFS-filtered path, content is not an LFS pointer, passing through");
            Ok(SmudgeOutput::Bytes(Bytes::copy_from_slice(content)))
        }
        Some(crate::git::filter_attr_cache::FilterKind::Crab) => {
            // User explicitly chose XET for this path. Try Crab reconstruction.
            if lazy && !session.should_auto_hydrate(pathname) {
                tracing::debug!(path = %pathname, "smudge: Crab-filtered path in lazy mode, passing through");
                return Ok(SmudgeOutput::Bytes(Bytes::copy_from_slice(content)));
            }
            if let Ok(pointer) = crab_types::pointer::Pointer::parse(content)
                && let (Some(h), Some(rt)) = (hydrator, handle)
            {
                tracing::debug!(
                    file_hash = %crab_types::pointer::hex_encode(&pointer.file_hash),
                    "smudge: reconstructing Crab-filtered path inline"
                );
                match reconstruct_crab_to_temp(h, rt, content) {
                    Ok(path) => return Ok(SmudgeOutput::TemporaryFile(path)),
                    Err(e) => {
                        tracing::warn!(
                            file_hash = %crab_types::pointer::hex_encode(&pointer.file_hash),
                            error = %e,
                            "smudge: inline reconstruction failed for Crab-filtered path"
                        );
                    }
                }
            }
            tracing::debug!(path = %pathname, "smudge: Crab-filtered path, passing through");
            Ok(SmudgeOutput::Bytes(Bytes::copy_from_slice(content)))
        }
        None => {
            // No .gitattributes filter — fall back to blob classification.
            smudge_by_blob_classification(
                content, pathname, lazy, lfs_store, session, hydrator, handle,
            )
        }
    }
}

/// Original smudge logic based on blob content classification.
/// Used as fallback when no .gitattributes filter matches.
fn smudge_by_blob_classification(
    content: &[u8],
    pathname: &str,
    lazy: bool,
    lfs_store: &LfsStoreSource,
    session: &super::clean::CleanSession,
    hydrator: Option<&Arc<crate::cmd::hydrate::HydrationRuntime>>,
    handle: Option<&tokio::runtime::Handle>,
) -> Result<SmudgeOutput> {
    match classify(content) {
        PointerKind::Lfs(pointer) => {
            if lazy {
                tracing::debug!(
                    oid = %crab_git::lfs_pointer::hex_encode(&pointer.oid),
                    "smudge: LFS pointer in lazy mode, passing through"
                );
                return Ok(SmudgeOutput::Bytes(Bytes::copy_from_slice(content)));
            }
            if !session.should_lfs_smudge(pathname) {
                tracing::debug!(path = %pathname, "smudge: LFS fetch filters excluded path, passing through");
                return Ok(SmudgeOutput::Bytes(Bytes::copy_from_slice(content)));
            }

            let oid_hex = crab_git::lfs_pointer::hex_encode(&pointer.oid);

            // Non-lazy: try local .git/lfs/objects/ cache first, then remote.
            if let Some(local) = try_local_lfs_cache(&pointer, session)? {
                tracing::debug!(oid = %oid_hex, "smudge: resolved from local LFS cache");
                let content = crate::lfs::extension::smudge_content(&pointer, local, pathname)?;
                return Ok(SmudgeOutput::Bytes(Bytes::from(content)));
            }

            // Fall back to remote store download.
            if let Some(store) = lfs_store.resolve() {
                tracing::debug!(
                    oid = %oid_hex,
                    size = pointer.size,
                    "smudge: downloading LFS object from remote"
                );
                let rt = tokio::runtime::Handle::current();
                let bytes = match rt.block_on(store.verify(&pointer.oid)) {
                    Ok(bytes) => bytes,
                    Err(error) if session.should_skip_lfs_download_errors() => {
                        tracing::warn!(
                            oid = %oid_hex,
                            error = %error,
                            "smudge: LFS download failed; preserving pointer because skipdownloaderrors is enabled"
                        );
                        return Ok(SmudgeOutput::Bytes(Bytes::copy_from_slice(content)));
                    }
                    Err(error) => return Err(CrabError::from(error)),
                };
                // Cache locally for future checkouts.
                cache_lfs_locally(&pointer, &bytes, session)?;
                let content =
                    crate::lfs::extension::smudge_content(&pointer, bytes.to_vec(), pathname)?;
                return Ok(SmudgeOutput::Bytes(Bytes::from(content)));
            }

            if session.should_skip_lfs_download_errors() {
                tracing::warn!(
                    oid = %oid_hex,
                    "smudge: LFS object unavailable; preserving pointer because skipdownloaderrors is enabled"
                );
                return Ok(SmudgeOutput::Bytes(Bytes::copy_from_slice(content)));
            }

            // Non-lazy smudge must not silently materialize a pointer when
            // the required remote is unavailable.
            tracing::warn!(
                oid = %oid_hex,
                "smudge: LFS object not in local cache and no remote store available"
            );
            Err(CrabError::Configuration {
                key: "lfs remote".to_owned(),
                origin: "non-lazy LFS smudge could not resolve a remote store".to_owned(),
            })
        }
        PointerKind::Crab(pointer) => {
            // Lazy mode: pass the pointer through for on-demand hydration,
            // UNLESS the pathname matches an auto-hydrate pattern
            // (`checkout.auto_hydrate_patterns` config). The previous
            // code passed the empty string here, making the match always
            // fail. See finding CR4-F2.
            if lazy && !session.should_auto_hydrate(pathname) {
                tracing::debug!(path = %pathname, "smudge: crab pointer in lazy mode, passing through");
                return Ok(SmudgeOutput::Bytes(Bytes::copy_from_slice(content)));
            }

            // Non-lazy or auto-hydrate: attempt inline reconstruction
            // via the ShardHydrator when available.
            if let (Some(h), Some(rt)) = (hydrator, handle) {
                tracing::debug!(
                    file_hash = %crab_types::pointer::hex_encode(&pointer.file_hash),
                    size = pointer.size,
                    "smudge: reconstructing crab pointer inline"
                );
                match reconstruct_crab_to_temp(h, rt, content) {
                    Ok(path) => return Ok(SmudgeOutput::TemporaryFile(path)),
                    Err(e) => {
                        tracing::warn!(
                            file_hash = %crab_types::pointer::hex_encode(&pointer.file_hash),
                            error = %e,
                            "smudge: inline reconstruction failed, deferring to hydrate command"
                        );
                    }
                }
            }

            // No hydrator available or reconstruction failed — pass
            // through. The user can run `crab hydrate` to reconstruct.
            tracing::debug!(
                file_hash = %crab_types::pointer::hex_encode(&pointer.file_hash),
                size = pointer.size,
                "smudge: crab pointer, deferring to hydrate command"
            );
            Ok(SmudgeOutput::Bytes(Bytes::copy_from_slice(content)))
        }
        PointerKind::NotAPointer => {
            // Not a recognized pointer — pass through unchanged.
            tracing::debug!("smudge: not a pointer, passing through");
            Ok(SmudgeOutput::Bytes(Bytes::copy_from_slice(content)))
        }
    }
}

// --- Packet-line I/O helpers ---
//
// These wrap `gix_packetline::blocking_io` for the specific patterns used
// in the filter protocol. The filter protocol uses text mode (lines end
// with \n) and flush packets as delimiters.

// Keep a live parent's session open across slow checkout writes, while
// releasing staging ownership after reparenting even if stdin remains open.
#[cfg(unix)]
struct ParentRead<R> {
    inner: R,
    fd: std::os::fd::RawFd,
    interval: std::time::Duration,
    parent: libc::pid_t,
    finished: bool,
}

#[cfg(unix)]
impl<R> ParentRead<R> {
    fn new(inner: R, fd: std::os::fd::RawFd, interval: std::time::Duration) -> Self {
        Self {
            inner,
            fd,
            interval,
            // SAFETY: getppid has no arguments or memory preconditions.
            parent: unsafe { libc::getppid() },
            finished: false,
        }
    }
}

#[cfg(unix)]
impl<R: Read> Read for ParentRead<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished || buf.is_empty() {
            return Ok(0);
        }
        loop {
            if read_ready(self.fd, self.interval)? {
                return self.inner.read(buf);
            }
            // SAFETY: getppid has no arguments or memory preconditions.
            if unsafe { libc::getppid() } != self.parent {
                tracing::info!("filter-process parent exited, shutting down");
                self.finished = true;
                return Ok(0);
            }
        }
    }
}

#[cfg(unix)]
fn read_ready(fd: std::os::fd::RawFd, timeout: std::time::Duration) -> io::Result<bool> {
    // SAFETY: `pollfd` is a plain struct; we pass exactly one with the fd
    // and POLLIN. `poll(2)` blocks the calling thread up to `timeout` and
    // is the standard way to bound a std read on a pipe. POLLIN covers both
    // "data available" and "peer closed" (read returns 0/EOF), so a real
    // EOF from git reports `true` immediately and the loop exits cleanly.
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: `poll` is FFI-safe with the above struct; timeout is a
        // bounded `c_int` of milliseconds (FILTER_PARENT_POLL_INTERVAL ≤ 60s).
        #[expect(
            clippy::cast_possible_truncation,
            reason = "timeout fits in c_int for any value ≤ ~24 days"
        )]
        let rc = unsafe {
            libc::poll(
                std::ptr::addr_of_mut!(pfd),
                1,
                timeout.as_millis() as libc::c_int,
            )
        };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
        return Ok(rc > 0);
    }
}

/// Read a text line, stripping the trailing newline. Returns `None` on flush.
fn read_text_line<R: Read>(input: &mut R) -> Result<Option<String>> {
    let mut buf = [0u8; 4];
    input.read_exact(&mut buf).map_err(CrabError::Io)?;

    if &buf == b"0000" {
        return Ok(None);
    }

    let hex = std::str::from_utf8(&buf)
        .map_err(|_| CrabError::Protocol("invalid packet-line hex".into()))?;
    let len: usize = u16::from_str_radix(hex, 16)
        .map_err(|_| CrabError::Protocol(format!("invalid packet-line length: {hex}")))?
        .into();

    if len < 4 {
        return Err(CrabError::Protocol(format!(
            "packet-line length too small: {len}"
        )));
    }

    let data_len = len - 4;
    let mut data = vec![0u8; data_len];
    input.read_exact(&mut data).map_err(CrabError::Io)?;

    // Strip trailing newline if present.
    if data.last() == Some(&b'\n') {
        data.pop();
    }

    String::from_utf8(data)
        .map(Some)
        .map_err(|_| CrabError::Protocol("non-UTF-8 packet-line data".into()))
}

/// Read one complete smudge request without retaining a non-pointer body.
///
/// Git requires the request flush before the filter starts its response.
/// Direct LFS parsing accepts `MAX_LFS_POINTER_SIZE` bytes, so only after that
/// boundary is exceeded can the body be classified as passthrough and
/// spooled packet-by-packet to disk with bounded memory.
fn read_smudge_input_until_flush<R: Read>(reader: &mut PktLineReader<R>) -> Result<SmudgeInput> {
    let mut pointer_candidate = Vec::with_capacity(MAX_LFS_POINTER_SIZE);
    let mut passthrough: Option<tempfile::NamedTempFile> = None;
    while let Some(packet) = reader.read_packet()? {
        if let Some(file) = passthrough.as_mut() {
            file.write_all(packet).map_err(CrabError::Io)?;
            continue;
        }
        let next_len = pointer_candidate
            .len()
            .checked_add(packet.len())
            .ok_or_else(|| CrabError::Protocol("smudge input length overflow".to_owned()))?;
        if next_len <= MAX_LFS_POINTER_SIZE {
            pointer_candidate.extend_from_slice(packet);
            continue;
        }

        let mut file = tempfile::NamedTempFile::new().map_err(CrabError::Io)?;
        file.write_all(&pointer_candidate).map_err(CrabError::Io)?;
        file.write_all(packet).map_err(CrabError::Io)?;
        pointer_candidate.clear();
        passthrough = Some(file);
    }

    match passthrough {
        Some(mut file) => {
            file.flush().map_err(CrabError::Io)?;
            Ok(SmudgeInput::PassthroughFile(file.into_temp_path()))
        }
        None => Ok(SmudgeInput::PointerCandidate(pointer_candidate)),
    }
}

struct FilterResponse<W: Write> {
    inner: W,
    state: ResponseState,
    failed: bool,
}

enum ResponseState {
    NotStarted,
    Started,
    Complete,
}

impl<W: Write> FilterResponse<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            state: ResponseState::NotStarted,
            failed: false,
        }
    }

    fn content_response(&mut self, emit: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        write_status(self, "success")?;
        write_flush(self)?;
        let result = emit(self);
        if self.failed {
            return result;
        }
        // Content readers fail between packets; finish that response with a
        // final error status. Transport failures and panics may split a packet
        // and must instead terminate the session without another response.
        write_flush(self)?;
        if result.is_err() {
            write_status(self, "error")?;
        }
        write_flush(self)?;
        self.flush().map_err(CrabError::Io)?;
        self.state = ResponseState::Complete;
        result
    }
}

impl<W: Write> Write for FilterResponse<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.state = ResponseState::Started;
        // Poison before calling the transport so a panic cannot look like a
        // recoverable source-read failure after partially writing a packet.
        self.failed = true;
        let count = self.inner.write(bytes)?;
        self.failed = count == 0 && !bytes.is_empty();
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.state = ResponseState::Started;
        self.failed = true;
        self.inner.flush()?;
        self.failed = false;
        Ok(())
    }
}

/// Write a text line (with trailing newline) in packet-line format.
fn write_text_line<W: Write>(output: &mut W, text: &str) -> Result<()> {
    let data = format!("{text}\n");
    let len = data.len() + 4;
    write!(output, "{len:04x}").map_err(CrabError::Io)?;
    output.write_all(data.as_bytes()).map_err(CrabError::Io)?;
    Ok(())
}

/// Write a status=<value> line.
fn write_status<W: Write>(output: &mut W, status: &str) -> Result<()> {
    write_text_line(output, &format!("status={status}"))
}

/// Write raw content as packet-line data packets.
fn write_content<W: Write>(output: &mut W, data: &[u8]) -> Result<()> {
    // Split into chunks that fit in a single packet-line (max 65516 data bytes).
    const MAX_CHUNK: usize = 65516;
    for chunk in data.chunks(MAX_CHUNK) {
        let len = chunk.len() + 4;
        write!(output, "{len:04x}").map_err(CrabError::Io)?;
        output.write_all(chunk).map_err(CrabError::Io)?;
    }
    Ok(())
}

fn write_smudge_output<W: Write>(output: &mut W, content: &SmudgeOutput) -> Result<()> {
    match content {
        SmudgeOutput::Bytes(data) => write_content(output, data),
        SmudgeOutput::LfsFile { path, oid, size } => {
            crate::lfs::cache::stream_verified(path, oid, *size, |bytes| {
                write_content(output, bytes)
            })
        }
        SmudgeOutput::TemporaryFile(path) => write_content_file(output, path),
    }
}

fn write_content_file<W: Write>(output: &mut W, path: &Path) -> Result<()> {
    let mut file = std::fs::File::open(path).map_err(CrabError::Io)?;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(CrabError::Io)?;
        if read == 0 {
            return Ok(());
        }
        write_content(output, &buffer[..read])?;
    }
}

/// Write a flush packet (0000).
fn write_flush<W: Write>(output: &mut W) -> Result<()> {
    output.write_all(b"0000").map_err(CrabError::Io)?;
    Ok(())
}

fn session_lfs_storage_dir(session: &super::clean::CleanSession) -> Result<Option<PathBuf>> {
    if let Some(path) = session.lfs_storage_dir() {
        return Ok(Some(path.to_path_buf()));
    }
    let Some(root) = session.repo_root() else {
        return Ok(None);
    };
    let worktree = match WorktreeContext::resolve_from_path(root) {
        Ok(worktree) => worktree,
        Err(error) => {
            tracing::debug!(
                root = %root.display(),
                error = %error,
                "local LFS cache unavailable outside a Git worktree"
            );
            return Ok(None);
        }
    };
    let config = match crate::lfs::config::LfsConfig::resolve(&worktree.current_worktree_root) {
        Ok(config) => config,
        Err(error) => {
            tracing::debug!(
                root = %root.display(),
                error = %error,
                "invalid LFS config; using the default local cache path"
            );
            crate::lfs::config::LfsConfig::default()
        }
    };
    Ok(Some(config.storage_dir(&worktree.common_git_dir)))
}

/// Try to read an LFS object from the configured local cache.
fn try_local_lfs_cache(
    pointer: &crab_git::lfs_pointer::LfsPointer,
    session: &super::clean::CleanSession,
) -> Result<Option<Vec<u8>>> {
    let Some(lfs_dir) = session_lfs_storage_dir(session)? else {
        return Ok(None);
    };
    match crate::lfs::cache::read_pointer(&lfs_dir, pointer) {
        Err(CrabError::LfsObjectCorrupt { .. }) => Ok(None),
        result => result,
    }
}

/// Cache an LFS object in the configured local LFS directory.
fn cache_lfs_locally(
    pointer: &crab_git::lfs_pointer::LfsPointer,
    content: &[u8],
    session: &super::clean::CleanSession,
) -> Result<()> {
    let Some(lfs_dir) = session_lfs_storage_dir(session)? else {
        return Ok(());
    };
    crate::lfs::cache::install_bytes(&lfs_dir, &pointer.oid, pointer.size, content)?;
    Ok(())
}

/// Extract a human-readable message from a panic payload.
fn panic_payload_to_string(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_owned()
    }
}

/// Maximum body length (bytes) of a single pkt-line packet.
///
/// The git protocol caps a pkt-line at 65 520 bytes total including the
/// 4-byte length header, so the body fits in 65 516 bytes.
const PKT_LINE_MAX_BODY: usize = 65516;

/// Streaming reader for git's pkt-line framing.
///
/// Each pkt-line has a 4-byte ASCII-hex length header covering the whole
/// packet (header + body). A length of `0000` is the flush packet and
/// signals end of stream. The reader surfaces data packets as borrowed
/// slices from its internal buffer and `Ok(None)` on flush.
///
/// Designed for the streaming clean filter: we want to feed packet bodies
/// directly into the CDC chunker and blake3 hasher without copying into an
/// accumulator first, so peak memory stays at one packet (≤64 KiB) instead
/// of the full file.
pub struct PktLineReader<R: Read> {
    inner: R,
    buf: Vec<u8>,
    state: ContentState,
}

enum ContentState {
    Reading,
    Finished,
    Failed,
}

impl<R: Read> PktLineReader<R> {
    /// Construct a reader wrapping an arbitrary `Read` source.
    pub fn from_read(inner: R) -> Self {
        Self {
            inner,
            buf: Vec::with_capacity(PKT_LINE_MAX_BODY),
            state: ContentState::Reading,
        }
    }

    /// Read the next pkt-line packet.
    ///
    /// Returns `Ok(Some(body))` for a data packet, `Ok(None)` for a flush
    /// packet (`0000`), or an error on I/O failure or malformed framing.
    /// Flush is terminal for this reader. After a framing failure the reader
    /// rejects further reads rather than guessing the next packet boundary.
    ///
    /// The returned slice borrows from the reader's internal buffer and is
    /// invalidated by the next call to `read_packet`. Callers that need to
    /// retain packet bytes past the next read must copy them.
    pub fn read_packet(&mut self) -> Result<Option<&[u8]>> {
        match self.state {
            ContentState::Finished => return Ok(None),
            ContentState::Failed => {
                return Err(CrabError::Protocol(
                    "filter content framing lost".to_owned(),
                ));
            }
            ContentState::Reading => {}
        }
        // A partial read or panic loses framing. Only a complete packet makes
        // subsequent draining safe; never reinterpret its remainder as a header.
        self.state = ContentState::Failed;
        let mut hdr = [0u8; 4];
        self.inner.read_exact(&mut hdr).map_err(CrabError::Io)?;

        // Only flush ends filter content. Delimiter/response-end belong to
        // other Git protocols and cannot certify a complete filter request.
        if &hdr == b"0000" {
            self.state = ContentState::Finished;
            return Ok(None);
        }

        let hex = std::str::from_utf8(&hdr).map_err(|_| {
            CrabError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "pkt-line length header is not ASCII",
            ))
        })?;
        let len: usize = u16::from_str_radix(hex, 16)
            .map_err(|_| {
                CrabError::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("pkt-line length header is not hex: {hex:?}"),
                ))
            })?
            .into();

        if len < 4 {
            return Err(CrabError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("pkt-line length {len} shorter than header"),
            )));
        }
        if len - 4 > PKT_LINE_MAX_BODY {
            return Err(CrabError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("pkt-line body exceeds {PKT_LINE_MAX_BODY} bytes"),
            )));
        }

        let body_len = len - 4;
        self.buf.clear();
        self.buf.resize(body_len, 0);
        self.inner
            .read_exact(&mut self.buf[..])
            .map_err(CrabError::Io)?;
        self.state = ContentState::Reading;
        Ok(Some(&self.buf[..]))
    }
}

/// Bounded byte view of one filter request, preserving the terminal flush.
pub(crate) struct PktLineByteStream<'a, R: Read> {
    reader: &'a mut PktLineReader<R>,
    pending: Bytes,
    finished: bool,
    error: Option<CrabError>,
    cancel: &'a tokio_util::sync::CancellationToken,
}

impl<R: Read> PktLineReader<R> {
    /// Join a consumed pointer probe with the remaining request's packet bytes.
    pub(crate) fn byte_stream<'a>(
        &'a mut self,
        prefix: Vec<u8>,
        reached_flush: bool,
        cancel: &'a tokio_util::sync::CancellationToken,
    ) -> PktLineByteStream<'a, R> {
        PktLineByteStream {
            reader: self,
            pending: prefix.into(),
            finished: reached_flush,
            error: None,
            cancel,
        }
    }
}

impl<R: Read> PktLineByteStream<'_, R> {
    /// Recover the original framing error after the ingestion engine cleans up.
    pub(crate) fn take_error(&mut self) -> Option<CrabError> {
        self.error.take()
    }
}

impl<R: Read> tokio::io::AsyncRead for PktLineByteStream<'_, R> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        output: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = output.filled().len();
        while output.remaining() > 0 {
            if this.error.is_some() {
                // AsyncRead cannot report an error after appending bytes in
                // the same poll. Return that prefix first, then fail the next
                // read; the product boundary restores the original error.
                if output.filled().len() == before {
                    return std::task::Poll::Ready(Err(io::Error::other(
                        "filter packet input failed",
                    )));
                }
                break;
            }
            if this.cancel.is_cancelled() {
                this.error = Some(CrabError::Cancelled);
                continue;
            }
            if !this.pending.is_empty() {
                let take = this.pending.len().min(output.remaining());
                output.put_slice(&this.pending[..take]);
                this.pending = this.pending.slice(take..);
                continue;
            }
            if this.finished {
                break;
            }
            match this.reader.read_packet() {
                Ok(Some(packet)) => {
                    let take = packet.len().min(output.remaining());
                    output.put_slice(&packet[..take]);
                    if take < packet.len() {
                        this.pending = Bytes::copy_from_slice(&packet[take..]);
                    }
                }
                Ok(None) => this.finished = true,
                Err(error) => this.error = Some(error),
            }
        }
        std::task::Poll::Ready(Ok(()))
    }
}

impl<'a> PktLineReader<&'a [u8]> {
    /// Construct a reader from an in-memory byte slice.
    ///
    /// `&[u8]` implements `Read`, so this is just a thin wrapper around
    /// `from_read`. Useful for the `clean_file` code path that already
    /// owns the full payload.
    pub fn from_slice(data: &'a [u8]) -> Self {
        Self::from_read(data)
    }
}

#[cfg(test)]
#[path = "filter_process_tests.rs"]
mod tests;
