//! Top-level coordinator for `crab import`.
//!
//! Wires the six pipeline stages — detect, enumerate, window
//! planning, ingest, assemble, publish — into one async entry
//! point. Each stage is a well-tested module on its own; this
//! file owns the plumbing that passes journal handles, staging
//! areas, and stats between them, plus the stage-level spans,
//! cancellation checkpoints, and journal cleanup on success.
//!
//! # Skeleton scope (V1)
//!
//! The function you're looking for is [`run_import_inner`]. It
//! parses `--from` / `--to` via [`ObjectUrl::parse`], validates
//! the scheme rules the CLI already enforces, and then hands the
//! resolved sides into [`run_import_with_stores`] for the actual
//! pipeline walk.
//!
//! URL-to-[`Store`] resolution lives in the shared storage resolver.
//! Raw cloud URLs force the matching storage provider, while
//! `crab://` targets use the configured provider just like normal
//! pushes. `file://` URLs are backed by `object_store`'s local
//! filesystem store so local dry-runs exercise the same coordinator
//! path as cloud imports.
//!
//! # Observability
//!
//! Every stage is wrapped in a `tracing::info_span!` carrying the
//! stage name so operators can filter logs per stage
//! (`enumerate`, `ingest`, `assemble`, `publish`, `detect`).
//! At each stage's exit the coordinator emits a second `info!`
//! line with the stage's duration and the headline counts from
//! the stage's stats — those numbers are also the ones that land
//! in the final [`ImportSummary`].
//!
//! # Cancellation
//!
//! [`check_cancelled`] runs between every stage. Individual
//! stages also honor the token internally (ingest, publish),
//! but the between-stage checks guarantee a user Ctrl+C never
//! drags us into the next stage's setup work.
//!
//! # Journal lifecycle
//!
//! The journal lives at `{into}/.crab/import-journal.db`.
//! On full success the coordinator removes it so a subsequent
//! `crab import` run doesn't trip the `--resume` path for a
//! plan that already completed. On any error the journal stays
//! put so the user can `--resume` later; preserving it across
//! failures is the whole point of having a journal in the first
//! place.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use object_store::path::Path as ObjectPath;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, debug, info, info_span, warn};

use crate::cmd::import::{ImportArgs, LfsSourceMode};
use crate::core::config::Config;
use crate::core::error::{CrabError, Result, check_cancelled};
use crate::core::metrics::Metrics;
use crate::git::url::{Cloud, ObjectUrl, UrlForm};
use crate::import::assemble::{AssembleInputs, AssembleProgressSink, run_assemble};
use crate::import::detect::{DetectArgs, SourceMode, detect_source_mode};
use crate::import::enumerate::{ProgressSink, enumerate as run_enumerate};
use crate::import::ingest::{
    DELETE_MARKER_FILE_HASH, IngestInputs, IngestProgressSink, ResolvedStore, StageEvent,
    run_ingest, validate_lfs_resume_entries,
};
use crate::import::journal::{EntryState, ImportEntry, Journal};
use crate::import::lfs_guard::{LfsDetection, detect_lfs_source};
use crate::import::publish::{PublishInputs, run_publish};
use crate::import::summary::{
    HistoryRange, ImportPlanSummary, SummaryVersioning, build_extension_histogram,
};
use crate::import::versions::{
    AzureVersionedList, FlatObjectStoreList, GcsVersionedList, LocalVersionedList, S3VersionedList,
    VersionedList, VersionedListImpl,
};
use crate::import::window::{
    CommitWindow, plan_commit_windows, plan_flat_single_commit, plan_snapshot,
    validate_history_range,
};
use crate::storage::resolve_object_url_store;
use crab_staging::{StagingArea, StagingAreaReadOnly};
use crab_xet::hash::MerkleHash;

pub use crate::import::summary::ImportSummary;

/// Default window width for versioned mode.
///
/// Requirement I1a calls out "1 h by default"; the CLI already
/// parses a user override into [`ImportArgs::window`] (as a raw
/// string for now). V1 treats an unset / unparsable window as
/// the 1 h default and leaves richer parsing to a follow-up task.
const DEFAULT_WINDOW: Duration = Duration::from_secs(3_600);

/// Soft cap on the number of commits the window planner may
/// emit. Requirement I1a suggests 100 000 as a default safety
/// rail; until the CLI grows a `--max-commits` flag we hardcode
/// that value here.
const DEFAULT_MAX_COMMITS: u32 = 100_000;

/// Top-level `crab import` pipeline entry point.
///
/// Parses the `--from` / `--to` URLs, rejects wrong-way-round and
/// cross-cloud raw URLs, resolves source and target stores, and
/// hands off to [`run_import_with_stores`].
///
/// # Errors
///
/// - [`CrabError::ImportSourceMustBeRaw`] when `--from` is
///   `crab://`.
/// - [`CrabError::ImportSchemeMismatch`] for cross-cloud raw
///   `--to`.
/// - Store-construction and credential errors from the configured
///   storage backend.
/// - Any error bubbled from the pipeline itself (detect,
///   enumerate, ingest, assemble, publish).
pub async fn run_import_inner(
    args: &ImportArgs,
    cancel: &CancellationToken,
) -> Result<ImportSummary> {
    let effective_args = resolve_import_args(args)?;
    let args = &effective_args;
    let from_raw = args.from_url()?;
    let to_raw = args.to_url()?;
    let from = ObjectUrl::parse(from_raw)?;
    let to = ObjectUrl::parse(to_raw)?;

    from.require_raw()?;
    if to.form == UrlForm::Raw && from.cloud != to.cloud {
        return Err(CrabError::ImportSchemeMismatch {
            from_scheme: cloud_label(from.cloud),
            to_scheme: cloud_label(to.cloud),
        });
    }

    check_cancelled(cancel)?;

    let config = Config::resolve_local()?;
    let into = resolve_into_dir(args, &to);
    let source = resolve_object_url_store(&from, &config, "fetch", cancel).await?;
    let target = resolve_object_url_store(&to, &config, "push", cancel).await?;
    let source_lists = source_lists_for_resolved_url(&from, &source)?;

    run_import_with_source_lists(args, source, target, source_lists, into, cancel).await
}

pub(crate) fn resolve_import_args(args: &ImportArgs) -> Result<ImportArgs> {
    let mut resolved = args.clone();
    apply_cli_shorthands(&mut resolved)?;
    validate_lfs_options(&resolved)?;

    let from_missing = resolved
        .from
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_none();
    let to_missing = resolved
        .to
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_none();
    let dest_prefix_missing = resolved
        .dest_prefix
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_none();
    if !resolved.resume {
        if from_missing || to_missing {
            return Err(CrabError::Configuration {
                key: "SOURCE or --from is required, and --to or --bucket/--name is required unless --resume is set".into(),
                origin: "crab import".into(),
            });
        }
        return Ok(resolved);
    }

    if !from_missing && !to_missing && !dest_prefix_missing {
        return Ok(resolved);
    }

    let journal_dir = resume_journal_dir(&resolved)?;
    let journal_path = journal_dir.join(".crab").join("import-journal.db");
    if !journal_path.exists() {
        return Err(CrabError::ImportNoJournal {
            path: journal_path.display().to_string(),
        });
    }
    let journal = Journal::open(&journal_dir)?;
    let Some(plan) = journal.load_plan()? else {
        return Err(CrabError::ImportNoJournal {
            path: journal_path.display().to_string(),
        });
    };

    if from_missing {
        resolved.from = Some(plan.inputs.source_url);
    }
    if to_missing {
        resolved.to = Some(plan.inputs.target_url);
    }
    if dest_prefix_missing && !plan.inputs.dest_prefix.is_empty() {
        resolved.dest_prefix = Some(plan.inputs.dest_prefix);
    }
    apply_cli_shorthands(&mut resolved)?;
    validate_lfs_options(&resolved)?;
    Ok(resolved)
}

fn apply_cli_shorthands(args: &mut ImportArgs) -> Result<()> {
    if present(args.source.as_deref()).is_some() && present(args.from.as_deref()).is_some() {
        return Err(CrabError::Configuration {
            key: "use either SOURCE or --from, not both".into(),
            origin: "crab import".into(),
        });
    }

    if present(args.to.as_deref()).is_some()
        && (present(args.bucket.as_deref()).is_some() || present(args.name.as_deref()).is_some())
    {
        return Err(CrabError::Configuration {
            key: "use either --to or --bucket/--name, not both".into(),
            origin: "crab import".into(),
        });
    }

    if present(args.from.as_deref()).is_none()
        && let Some(source) = present(args.source.as_deref())
    {
        args.from = Some(normalize_source_locator(source)?);
        args.source = None;
    }

    if let Some(from) = present(args.from.as_deref())
        && !looks_like_url(from)
    {
        args.from = Some(normalize_source_locator(from)?);
    }

    if present(args.to.as_deref()).is_none() {
        args.to = target_url_from_bucket_name(args.bucket.as_deref(), args.name.as_deref())?;
        if args.to.is_some() {
            args.bucket = None;
            args.name = None;
        }
    }

    args.dest_prefix = normalize_dest_prefix(args.dest_prefix.as_deref())?;
    Ok(())
}

fn validate_lfs_options(args: &ImportArgs) -> Result<()> {
    if args.effective_lfs_objects().is_some()
        && args.effective_lfs_source() != LfsSourceMode::Resolve
    {
        return Err(CrabError::Configuration {
            key: "--lfs-objects requires --lfs-source resolve".into(),
            origin: "crab import".into(),
        });
    }
    Ok(())
}

fn present(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn looks_like_url(raw: &str) -> bool {
    raw.contains("://")
}

fn normalize_source_locator(raw: &str) -> Result<String> {
    let raw = raw.trim();
    if looks_like_url(raw) {
        return Ok(raw.to_owned());
    }

    let absolute = std::fs::canonicalize(raw).map_err(|e| CrabError::Configuration {
        key: format!("source path {raw:?} is not readable: {e}"),
        origin: "crab import".into(),
    })?;
    let mut path = absolute.to_string_lossy().replace('\\', "/");
    if !path.starts_with('/') {
        path = format!("/{path}");
    }
    Ok(format!("file://{path}"))
}

fn target_url_from_bucket_name(bucket: Option<&str>, name: Option<&str>) -> Result<Option<String>> {
    match (present(bucket), present(name)) {
        (None, None) => Ok(None),
        (Some(_), None) | (None, Some(_)) => Err(CrabError::Configuration {
            key: "--bucket and --name must be provided together".into(),
            origin: "crab import".into(),
        }),
        (Some(bucket), Some(name)) => {
            let repo_path = name.trim_matches('/');
            if repo_path.is_empty() {
                return Err(CrabError::Configuration {
                    key: "--name must include a repo path".into(),
                    origin: "crab import".into(),
                });
            }
            Ok(Some(format!("crab://{bucket}/{repo_path}")))
        }
    }
}

fn normalize_dest_prefix(prefix: Option<&str>) -> Result<Option<String>> {
    let Some(prefix) = present(prefix) else {
        return Ok(None);
    };
    let normalized = prefix.trim_matches('/');
    if normalized.is_empty() {
        return Ok(None);
    }
    if !crate::import::is_importable_relative_path(normalized) {
        return Err(CrabError::Configuration {
            key: format!("--dest-prefix {prefix:?} is not a safe Git path"),
            origin: "crab import".into(),
        });
    }
    Ok(Some(normalized.to_owned()))
}

fn resume_journal_dir(args: &ImportArgs) -> Result<PathBuf> {
    if let Some(into) = &args.into {
        return Ok(into.clone());
    }
    let Some(to) = args
        .to
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(PathBuf::from("."));
    };

    let target = ObjectUrl::parse(to)?;
    Ok(resolve_into_dir(args, &target))
}

fn resolve_into_dir(args: &ImportArgs, target: &ObjectUrl) -> PathBuf {
    if let Some(into) = &args.into {
        return into.clone();
    }

    let leaf = target
        .prefix
        .rsplit('/')
        .find(|part| !part.is_empty())
        .filter(|part| *part != ".")
        .unwrap_or({
            if target.bucket.is_empty() {
                "import"
            } else {
                target.bucket.as_str()
            }
        });
    PathBuf::from(leaf)
}

struct SourceLists {
    history: VersionedListImpl,
    current: VersionedListImpl,
}

impl SourceLists {
    fn single(source_list: VersionedListImpl) -> Self {
        Self {
            history: source_list.clone(),
            current: source_list,
        }
    }

    fn detect(&self) -> &dyn VersionedList {
        &self.history
    }

    fn enumerate_for(&self, mode: &SourceMode) -> &dyn VersionedList {
        match mode {
            SourceMode::Flat => &self.current,
            SourceMode::Versioned | SourceMode::SingleSnapshot { .. } => &self.history,
        }
    }
}

fn source_lists_for_resolved_url(url: &ObjectUrl, source: &ResolvedStore) -> Result<SourceLists> {
    match url.cloud {
        Cloud::Local => Ok(SourceLists::single(VersionedListImpl::Local(
            LocalVersionedList::new(PathBuf::from(&url.prefix)),
        ))),
        Cloud::S3 | Cloud::Gcs | Cloud::Azure => {
            let current = VersionedListImpl::FlatObjectStore(FlatObjectStoreList::new(
                source.store.inner().clone(),
                source.prefix.clone(),
            ));
            let history = match url.cloud {
                Cloud::S3 => VersionedListImpl::S3(S3VersionedList::new(
                    url.bucket.clone(),
                    source.prefix.clone(),
                )),
                Cloud::Gcs => VersionedListImpl::Gcs(GcsVersionedList::new(
                    url.bucket.clone(),
                    source.prefix.clone(),
                )),
                Cloud::Azure => {
                    let target = url.azure_storage_target()?;
                    VersionedListImpl::Azure(AzureVersionedList::new(
                        target.account,
                        target.container,
                        target.object_prefix,
                    ))
                }
                Cloud::Local => unreachable!("matched cloud branch above"),
            };
            Ok(SourceLists { history, current })
        }
    }
}

/// Run the import pipeline with pre-resolved source / target
/// stores.
///
/// This is the real pipeline body. Callers build source / target
/// [`ResolvedStore`]s and hand them in along with the `ImportArgs`.
///
/// See the module docstring for the stage order, span layout,
/// cancellation checkpoints, and journal-cleanup behavior.
pub async fn run_import_with_stores(
    args: &ImportArgs,
    source: ResolvedStore,
    target: ResolvedStore,
    source_list: VersionedListImpl,
    into: PathBuf,
    cancel: &CancellationToken,
) -> Result<ImportSummary> {
    run_import_with_source_lists(
        args,
        source,
        target,
        SourceLists::single(source_list),
        into,
        cancel,
    )
    .await
}

async fn run_import_with_source_lists(
    args: &ImportArgs,
    source: ResolvedStore,
    target: ResolvedStore,
    source_lists: SourceLists,
    into: PathBuf,
    cancel: &CancellationToken,
) -> Result<ImportSummary> {
    let effective_args = resolve_import_args(args)?;
    let args = &effective_args;
    let from_raw = args.from_url()?;
    let to_raw = args.to_url()?;
    let to = ObjectUrl::parse(to_raw)?;
    let from = ObjectUrl::parse(from_raw)?;
    let total_start = Instant::now();
    let branch = args.branch.clone();
    let same_bucket = source.bucket == target.bucket;

    info!(
        from = %from_raw,
        to = %to_raw,
        into = %into.display(),
        branch = %branch,
        same_bucket,
        resume = args.resume,
        dry_run = args.dry_run,
        "import: pipeline starting"
    );

    // Short-circuit `--dry-run` to the plan path. No mutations,
    // no staging, no journal left on disk.
    if args.dry_run {
        return run_import_plan_with_source_lists(args, source, target, source_lists, into, cancel)
            .await;
    }

    // ── preflight safety rails ──────────────────────────────
    // Runs before any enumerate / ingest work so users see
    // configuration errors (non-empty target, existing remote,
    // LFS-format source, missing git identity) up front.
    let lfs_store = preflight_safety_checks(PreflightInputs {
        args,
        source: &source,
        target: &target,
        into: &into,
        source_url: &from,
        target_url: &to,
        cancel,
    })
    .await?;

    // Shared metrics handle — threaded through ingest, assemble,
    // and publish so lifetime totals aggregate across stages.
    // Staging / publish each take a handle; ingest and assemble
    // hold `Option` references so unit tests can pass `None`.
    let metrics = Arc::new(Metrics::new());

    let journal_dir = into.clone();
    let journal_path = journal_dir.join(".crab").join("import-journal.db");

    // ── resume vs fresh: detect + enumerate run only on fresh ──
    let (source_mode, kept_count, total_bytes_source, enumerate_skipped) = if args.resume {
        resume_preamble(args, &journal_dir, &journal_path)?
    } else {
        fresh_preamble(args, &source_lists, &journal_dir, cancel).await?
    };

    if kept_count == 0 {
        // Nothing to ingest; surface a clear error so users know
        // the filters dropped everything rather than silently
        // producing an empty repo.
        return Err(CrabError::Internal(
            "import: enumerate kept zero entries; check --include / --exclude filters".into(),
        ));
    }

    // Large-import confirmation runs on fresh runs only — resume
    // already passed confirmation on its original invocation, and
    // a late-arriving "no" would leave the journal stranded.
    if !args.resume {
        confirm_large_import(
            kept_count,
            total_bytes_source,
            args.yes,
            args.output_mode().is_machine(),
        )?;
    }

    // ── plan (pre-ingest pass) ──────────────────────────────
    //
    // Window planning runs twice. The first pass here gives us
    // an early commit count so we can surface
    // `ImportCommitCeilingExceeded` before wasting time on
    // ingest. Entries at this point are `Pending`; assemble
    // later re-plans over the `Staged` set so every window sees
    // its file hashes.
    check_cancelled(cancel)?;
    let journal = Journal::open(&journal_dir)?;
    let staging_root = journal_dir.join(".crab").join("staging");
    if args.resume {
        reset_staged_entries_missing_local_chunks(&journal, &staging_root).await?;
        let checked =
            validate_lfs_resume_state(&journal, &source, lfs_store.as_deref(), cancel).await?;
        if checked > 0 {
            info!(
                checked,
                "resume: validated staged LFS resolutions against source pointers"
            );
        }
    }
    let pending_entries = collect_entries(&journal, EntryFilter::PendingOnly)?;
    let pending_entries = map_entries_for_commit(pending_entries, args.dest_prefix.as_deref())?;
    let window = args
        .window
        .as_deref()
        .and_then(parse_duration_simple)
        .unwrap_or(DEFAULT_WINDOW);
    if !(args.resume && pending_entries.is_empty()) {
        let _pre_windows =
            plan_windows(&source_mode, pending_entries, window, DEFAULT_MAX_COMMITS)?;
    }

    // ── ingest ──────────────────────────────────────────────
    check_cancelled(cancel)?;
    let staging = Arc::new(StagingArea::open(staging_root.clone()).await?);
    let journal_arc = Arc::new(Mutex::new(journal));
    let ingest_span = info_span!("ingest");
    let ingest_stats = {
        let start = Instant::now();
        let progress: Arc<Mutex<NoOpIngest>> = Arc::new(Mutex::new(NoOpIngest));
        let inputs = IngestInputs {
            source,
            journal: Arc::clone(&journal_arc),
            staging: Arc::clone(&staging),
            repo_root: into.clone(),
            lfs_store: lfs_store.clone(),
            jobs: args.jobs.unwrap_or_else(default_jobs),
            fail_fast: args.fail_fast,
            progress,
            metrics: Some(Arc::clone(&metrics)),
            cancel: cancel.clone(),
        };
        match run_ingest(inputs).instrument(ingest_span.clone()).await {
            Ok(stats) => {
                let snap = stats.snapshot();
                info!(
                    parent: &ingest_span,
                    staged = snap.staged,
                    failed = snap.failed,
                    skipped = snap.skipped,
                    bytes_source = snap.bytes_source,
                    bytes_staged = snap.bytes_staged,
                    duration_ms = ms(start.elapsed()),
                    "ingest: complete"
                );
                snap
            }
            Err(err) => {
                warn!(stage = "ingest", error = %err, "import: stage failed");
                return Err(err);
            }
        }
    };

    if ingest_stats.failed > 0 {
        return Err(CrabError::Configuration {
            origin: "crab import".into(),
            key: format!(
                "ingest failed for {} entr{}; inspect the import log/journal and rerun with --resume after fixing the source error",
                ingest_stats.failed,
                if ingest_stats.failed == 1 { "y" } else { "ies" }
            ),
        });
    }

    // No commit may expose an import pointer until every segment locator is
    // durable. Recipe leases make ownership visible; this flush is the
    // physical publication barrier shared by all ingest workers.
    staging.flush_pending().await?;

    // ── assemble ────────────────────────────────────────────
    check_cancelled(cancel)?;

    // Re-read the journal now that every entry is `Staged |
    // Failed | Skipped`. Window planning against the `Staged`
    // set gives assemble the real file hashes it needs to write
    // pointer blobs.
    let staged_entries = {
        let guard = journal_arc.lock().await;
        collect_entries(&guard, EntryFilter::StagedOnly)?
    };
    let staged_entries = map_entries_for_commit(staged_entries, args.dest_prefix.as_deref())?;
    let windows = plan_windows(&source_mode, staged_entries, window, DEFAULT_MAX_COMMITS)?;

    let assemble_span = info_span!("assemble");
    let assemble_stats = {
        let start = Instant::now();
        let progress: Arc<Mutex<NoOpAssemble>> = Arc::new(Mutex::new(NoOpAssemble));
        let inputs = AssembleInputs {
            into: into.clone(),
            branch: branch.clone(),
            force: args.force,
            resume: args.resume,
            target_url: to_raw.to_owned(),
            windows,
            track: args.track.clone(),
            message_template: args.message.clone(),
            author_template: args.author_template.clone(),
            progress,
            metrics: Some(Arc::clone(&metrics)),
            cancel: cancel.clone(),
        };
        match run_assemble(inputs).instrument(assemble_span.clone()).await {
            Ok(stats) => {
                info!(
                    parent: &assemble_span,
                    commits = stats.commits_created,
                    files = stats.files_imported,
                    versions = stats.versions_imported,
                    head = ?stats.head_commit_oid,
                    duration_ms = ms(start.elapsed()),
                    "assemble: complete"
                );
                stats
            }
            Err(err) => {
                warn!(stage = "assemble", error = %err, "import: stage failed");
                return Err(err);
            }
        }
    };

    // ── publish ─────────────────────────────────────────────
    check_cancelled(cancel)?;
    let head_commit_oid = assemble_stats.head_commit_oid.clone().ok_or_else(|| {
        CrabError::Internal("import: assemble produced zero commits; nothing to publish".into())
    })?;

    // Drop the StagingArea Arc refs held by ingest so we can
    // reopen the staging path read-only for publish. The
    // `StagingAreaReadOnly` constructor opens its own handle
    // without contending with the writer.
    drop(staging);

    let staging_ro = Arc::new(StagingAreaReadOnly::open(staging_root.clone()).await?);
    let git_dir = into.join(".git");
    let publish_span = info_span!("publish");
    let publish_stats = {
        let start = Instant::now();
        let inputs = PublishInputs {
            target,
            repo_prefix: target_repo_prefix(&to),
            staging: staging_ro,
            branch: branch.clone(),
            head_commit_oid: head_commit_oid.clone(),
            git_dir,
            metrics: Some(Arc::clone(&metrics)),
            cancel: cancel.clone(),
        };
        match run_publish(inputs).instrument(publish_span.clone()).await {
            Ok(stats) => {
                info!(
                    parent: &publish_span,
                    refs_pushed = stats.refs_pushed,
                    bytes_uploaded = stats.bytes_uploaded,
                    head = %stats.head_commit_oid,
                    duration_ms = ms(start.elapsed()),
                    "publish: complete"
                );
                stats
            }
            Err(err) => {
                warn!(stage = "publish", error = %err, "import: stage failed");
                return Err(err);
            }
        }
    };

    // ── journal cleanup on success ──────────────────────────
    //
    // The journal only lives for crash recovery. A clean run
    // makes it stale — the next `crab import` (same args or
    // not) should start fresh, not trip the resume path.
    // Failures above short-circuit this cleanup and leave the
    // journal on disk for `--resume`.
    drop(journal_arc);
    if let Err(err) = remove_journal(&journal_path).await {
        // Failure to remove the journal is not fatal — the repo
        // is already published — but it does mean a later
        // `--resume` would see a stale plan. Warn, don't error.
        warn!(
            path = %journal_path.display(),
            %err,
            "import: failed to remove journal after success; subsequent runs may trigger --resume"
        );
    }

    let summary = ImportSummary {
        source_url: from_raw.to_owned(),
        target_url: to_raw.to_owned(),
        versioning: versioning_from_mode(&source_mode),
        files_imported: assemble_stats.files_imported,
        versions_imported: assemble_stats.versions_imported,
        commits_created: assemble_stats.commits_created,
        files_skipped: enumerate_skipped.saturating_add(ingest_stats.skipped),
        files_failed: ingest_stats.failed,
        lfs_resolved: ingest_stats.lfs_resolved,
        lfs_skipped: ingest_stats.lfs_skipped,
        lfs_failed: ingest_stats.lfs_failed,
        bytes_source: ingest_stats.bytes_source.max(total_bytes_source),
        bytes_staged: ingest_stats.bytes_staged,
        bytes_uploaded: publish_stats.bytes_uploaded,
        same_bucket,
        duration_ms: ms(total_start.elapsed()),
        head_commit_oid: assemble_stats.head_commit_oid,
        first_commit_oid: assemble_stats.first_commit_oid,
        branch,
        history_range: history_range_from_args(args),
        dry_run: false,
        plan: None,
    };

    info!(
        commits = summary.commits_created,
        files = summary.files_imported,
        versions = summary.versions_imported,
        bytes_source = summary.bytes_source,
        bytes_uploaded = summary.bytes_uploaded,
        duration_ms = summary.duration_ms,
        head = ?summary.head_commit_oid,
        "import: pipeline complete"
    );

    Ok(summary)
}

/// Which entries the coordinator wants off the journal.
enum EntryFilter {
    /// Everything in `Pending` state — used for the pre-ingest
    /// window plan that surfaces commit-ceiling errors early.
    PendingOnly,
    /// Everything in `Staged` state — used for the real window
    /// plan that assemble walks.
    StagedOnly,
}

/// Snapshot journal rows matching `filter` into an owned Vec.
///
/// The iterator callback is synchronous, so we pull the full set
/// into memory here. V1 imports are expected to fit comfortably
/// in RAM (the spec's 1 TiB / 10 000 object target is tens of
/// MiB of journal rows at worst); huge-bucket streaming plans
/// are a follow-up.
fn collect_entries(journal: &Journal, filter: EntryFilter) -> Result<Vec<ImportEntry>> {
    let mut out = Vec::new();
    journal.iter_entries_sorted_by_time(|e| {
        let keep = match filter {
            EntryFilter::PendingOnly => matches!(e.state, EntryState::Pending),
            EntryFilter::StagedOnly => matches!(e.state, EntryState::Staged { .. }),
        };
        if keep {
            out.push(e);
        }
        Ok(())
    })?;
    Ok(out)
}

fn map_entries_for_commit(
    entries: Vec<ImportEntry>,
    dest_prefix: Option<&str>,
) -> Result<Vec<ImportEntry>> {
    let Some(dest_prefix) = present(dest_prefix) else {
        return Ok(entries);
    };

    entries
        .into_iter()
        .map(|mut entry| {
            entry.relative_path = import_dest_path(dest_prefix, &entry.relative_path)?;
            Ok(entry)
        })
        .collect()
}

fn import_dest_path(dest_prefix: &str, source_relative_path: &str) -> Result<String> {
    let Some(dest_prefix) = normalize_dest_prefix(Some(dest_prefix))? else {
        return Ok(source_relative_path.to_owned());
    };
    let mapped = format!("{dest_prefix}/{source_relative_path}");
    if !crate::import::is_importable_relative_path(&mapped) {
        return Err(CrabError::Configuration {
            key: format!("mapped import path {mapped:?} is not a safe Git path"),
            origin: "crab import".into(),
        });
    }
    Ok(mapped)
}

async fn reset_staged_entries_missing_local_chunks(
    journal: &Journal,
    staging_root: &Path,
) -> Result<u64> {
    let staged_entries = collect_entries(journal, EntryFilter::StagedOnly)?;
    if staged_entries.is_empty() {
        return Ok(0);
    }

    let staging = match StagingAreaReadOnly::open(staging_root.to_path_buf()).await {
        Ok(staging) => Some(staging),
        Err(crab_staging::StagingError::NotFound { .. }) => None,
        Err(err) => return Err(err.into()),
    };

    let mut reset = 0u64;
    for entry in staged_entries {
        let EntryState::Staged { file_hash } = entry.state else {
            continue;
        };
        if entry.is_delete_marker || file_hash == DELETE_MARKER_FILE_HASH {
            continue;
        }

        let has_local_chunks = match staging.as_ref() {
            Some(staging) => !staging
                .chunks_for_file(&MerkleHash::from(file_hash))?
                .is_empty(),
            None => false,
        };
        if has_local_chunks {
            continue;
        }

        journal.mark_pending(&entry.relative_path, &entry.version_id)?;
        reset += 1;
    }

    if reset > 0 {
        info!(
            reset,
            "resume: re-queued staged entries whose local staging chunks were already retired"
        );
    }

    Ok(reset)
}

async fn validate_lfs_resume_state(
    journal: &Journal,
    source: &ResolvedStore,
    lfs_store: Option<&crab_lfs::LfsObjectStore>,
    cancel: &CancellationToken,
) -> Result<u64> {
    if let Some(store) = lfs_store {
        return validate_lfs_resume_entries(journal, source, store, cancel).await;
    }

    let mut stale: Option<(String, String)> = None;
    journal.iter_staged_lfs_resolutions(|row| {
        if stale.is_none() {
            stale = Some((row.relative_path, row.version_id));
        }
        Ok(())
    })?;

    if let Some((relative_path, version_id)) = stale {
        return Err(CrabError::ImportPlanMismatch {
            recorded: format!(
                "{relative_path}:{} requires LFS object verification",
                if version_id.is_empty() {
                    "<flat>"
                } else {
                    &version_id
                }
            ),
            provided: "no LFS object store resolved for this resume".into(),
        });
    }

    Ok(0)
}

/// Dispatch on the detect decision to pick the right window
/// planner. Keeps the coordinator body linear and the planner
/// modules single-purpose.
fn plan_windows(
    mode: &SourceMode,
    entries: Vec<ImportEntry>,
    window: Duration,
    max_commits: u32,
) -> Result<Vec<CommitWindow>> {
    match mode {
        SourceMode::Flat => {
            let w = plan_flat_single_commit(entries)?;
            Ok(vec![w])
        }
        SourceMode::SingleSnapshot { at } => {
            let w = plan_snapshot(entries, *at)?;
            Ok(vec![w])
        }
        SourceMode::Versioned => plan_commit_windows(entries, window, max_commits),
    }
}

/// Parse the `ImportArgs` string field for `--at` / `--since` /
/// `--until` into epoch seconds. Accepts decimal epoch seconds
/// and RFC3339 timestamps with `Z` or numeric UTC offsets.
fn parse_at_seconds(raw: Option<&str>) -> Result<Option<i64>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if let Ok(v) = trimmed.parse::<i64>() {
        return Ok(Some(v));
    }
    if let Some(v) = parse_rfc3339_seconds(trimmed) {
        return Ok(Some(v));
    }
    Err(CrabError::Configuration {
        key: "unsupported timestamp format; expected epoch seconds or RFC3339".into(),
        origin: trimmed.to_owned(),
    })
}

fn parse_rfc3339_seconds(raw: &str) -> Option<i64> {
    if !raw.is_ascii() {
        return None;
    }
    let (date, time_with_zone) = raw.split_once('T').or_else(|| raw.split_once('t'))?;
    let (year, month, day) = parse_rfc3339_date(date)?;
    let (time, offset_seconds) = parse_rfc3339_time_zone(time_with_zone)?;
    let (hour, minute, second) = parse_rfc3339_time(time)?;
    let days = days_from_civil(year, month, day)?;
    days.checked_mul(86_400)?
        .checked_add(hour.checked_mul(3_600)?)?
        .checked_add(minute.checked_mul(60)?)?
        .checked_add(second)?
        .checked_sub(offset_seconds)
}

fn parse_rfc3339_date(date: &str) -> Option<(i64, i64, i64)> {
    if date.len() != 10 || &date[4..5] != "-" || &date[7..8] != "-" {
        return None;
    }
    let year = parse_digits(&date[0..4])?;
    let month = parse_digits(&date[5..7])?;
    let day = parse_digits(&date[8..10])?;
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month)? {
        return None;
    }
    Some((year, month, day))
}

fn parse_rfc3339_time_zone(time_with_zone: &str) -> Option<(&str, i64)> {
    if let Some(time) = time_with_zone
        .strip_suffix('Z')
        .or_else(|| time_with_zone.strip_suffix('z'))
    {
        return Some((time, 0));
    }

    let split = time_with_zone.rfind(['+', '-'])?;
    if split < 8 {
        return None;
    }
    let (time, offset) = time_with_zone.split_at(split);
    if offset.len() != 6 || &offset[3..4] != ":" {
        return None;
    }
    let sign = match &offset[0..1] {
        "+" => 1,
        "-" => -1,
        _ => return None,
    };
    let hours = parse_digits(&offset[1..3])?;
    let minutes = parse_digits(&offset[4..6])?;
    if hours > 23 || minutes > 59 {
        return None;
    }
    Some((time, sign * (hours * 3_600 + minutes * 60)))
}

fn parse_rfc3339_time(time: &str) -> Option<(i64, i64, i64)> {
    if time.len() < 8 || &time[2..3] != ":" || &time[5..6] != ":" {
        return None;
    }
    let hour = parse_digits(&time[0..2])?;
    let minute = parse_digits(&time[3..5])?;
    let second_part = &time[6..];
    let second = if let Some((whole, fraction)) = second_part.split_once('.') {
        if whole.len() != 2 || fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        parse_digits(whole)?
    } else {
        if second_part.len() != 2 {
            return None;
        }
        parse_digits(second_part)?
    };
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    Some((hour, minute, second))
}

fn parse_digits(raw: &str) -> Option<i64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

fn days_in_month(year: i64, month: i64) -> Option<i64> {
    Some(match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => return None,
    })
}

fn is_leap_year(year: i64) -> bool {
    year.rem_euclid(4) == 0 && (year.rem_euclid(100) != 0 || year.rem_euclid(400) == 0)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era.checked_mul(146_097)?
        .checked_add(doe)?
        .checked_sub(719_468)
}

/// Very small `--window` parser covering the shapes the V1 CLI
/// accepts: `<n>s`, `<n>m`, `<n>h`, or bare seconds. Anything
/// outside that set falls through to `None` so the caller picks
/// the default.
fn parse_duration_simple(raw: &str) -> Option<Duration> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let (digits, unit) = if let Some(rest) = raw.strip_suffix('s') {
        (rest, 1u64)
    } else if let Some(rest) = raw.strip_suffix('m') {
        (rest, 60)
    } else if let Some(rest) = raw.strip_suffix('h') {
        (rest, 3_600)
    } else {
        (raw, 1)
    };
    let n: u64 = digits.parse().ok()?;
    Some(Duration::from_secs(n.saturating_mul(unit)))
}

/// Render a [`Cloud`] label for [`CrabError::ImportSchemeMismatch`].
fn cloud_label(cloud: Cloud) -> String {
    match cloud {
        Cloud::S3 => "s3".into(),
        Cloud::Gcs => "gs".into(),
        Cloud::Azure => "az".into(),
        Cloud::Local => "file".into(),
    }
}

/// Pick the repo prefix the publish stage will route refs and
/// manifests under. For `crab://` this is the Crab repo path;
/// for raw cloud targets the URL's prefix plays the same role.
/// `file://` stores are rooted at the target directory, so their
/// repo prefix is empty.
fn target_repo_prefix(to: &ObjectUrl) -> String {
    if to.cloud == Cloud::Local {
        String::new()
    } else {
        to.prefix.clone()
    }
}

/// Default job count when `--jobs` is absent. Mirrors the
/// requirement I1 hint: "default: CPU count".
fn default_jobs() -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4)
}

/// Milliseconds with saturation, for log fields.
fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Remove the journal file (and its SQLite sidecars) after a
/// successful run. Swallows `NotFound` because a best-effort
/// cleanup race doesn't block the summary.
async fn remove_journal(path: &std::path::Path) -> Result<()> {
    // Remove the main file and the WAL/SHM sidecars. Use the
    // async tokio API so we don't block the runtime thread.
    for suffix in ["", "-wal", "-shm"] {
        let candidate = if suffix.is_empty() {
            path.to_path_buf()
        } else {
            let mut p = path.as_os_str().to_owned();
            p.push(suffix);
            PathBuf::from(p)
        };
        match tokio::fs::remove_file(&candidate).await {
            Ok(()) => debug!(path = %candidate.display(), "import: removed journal sidecar"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(CrabError::Internal(format!(
                    "failed to remove {}: {e}",
                    candidate.display()
                )));
            }
        }
    }
    // Best-effort: give the SystemTime caller something deterministic.
    let _ = SystemTime::now().duration_since(UNIX_EPOCH);
    Ok(())
}

// ── No-op progress sinks ────────────────────────────────────────
//
// V1 wires the pipeline end-to-end before the structured-output
// plumbing. Real sinks land in task 16; these no-ops keep the
// pipeline compilable and the integration tests silent.

struct NoOpEnumerate;

impl ProgressSink for NoOpEnumerate {
    fn enumerate_event(&mut self, _event: crate::import::enumerate::EnumerateEvent) {}
}

struct NoOpIngest;

impl IngestProgressSink for NoOpIngest {
    fn stage_event(&mut self, _event: &StageEvent<'_>) {}
}

struct NoOpAssemble;

impl AssembleProgressSink for NoOpAssemble {
    fn assemble_event(&mut self, _event: &crate::import::assemble::AssembleEvent) {}
}

// ── Preflight safety rails ──────────────────────────────────────

/// Preflight inputs — one place for every check that must fire
/// before we touch enumerate/ingest/assemble/publish state.
pub struct PreflightInputs<'a> {
    pub args: &'a ImportArgs,
    pub source: &'a ResolvedStore,
    pub target: &'a ResolvedStore,
    pub into: &'a std::path::Path,
    pub source_url: &'a ObjectUrl,
    pub target_url: &'a ObjectUrl,
    pub cancel: &'a CancellationToken,
}

#[cfg(test)]
async fn expect_preflight_err(inputs: PreflightInputs<'_>) -> CrabError {
    match preflight_safety_checks(inputs).await {
        Ok(_) => panic!("preflight_safety_checks must fail"),
        Err(err) => err,
    }
}

/// Run every safety rail that can be checked *before* the
/// pipeline writes anything. Order matches requirement I11.
///
/// Any rail that requires pipeline state (commit-ceiling, large-
/// import confirmation) runs later; this helper is the pre-
/// mutation gate.
pub async fn preflight_safety_checks(
    inputs: PreflightInputs<'_>,
) -> Result<Option<std::sync::Arc<crab_lfs::LfsObjectStore>>> {
    check_cancelled(inputs.cancel)?;

    // 17.11 — `--since > --until` would produce an empty window.
    // Raise early so enumerate never runs against an empty range.
    validate_history_range(
        parse_at_seconds(inputs.args.since.as_deref())?,
        parse_at_seconds(inputs.args.until.as_deref())?,
    )?;

    // 17.1 — target directory must be empty (or an empty git repo).
    // `--force` bypasses. The assemble stage enforces this again
    // before `git init`, but hoisting it here saves the cost of
    // detect + enumerate when the user aimed --into at the wrong
    // place.
    if !inputs.args.resume {
        ensure_target_dir_preflight(inputs.into, inputs.args.force)?;
    }

    // 17.4 — source prefix collision with the target `.crab/`
    // layout. Hard error; no --force override. Must run before
    // any store work because the collision would corrupt reads
    // during ingest.
    ensure_no_prefix_collision(inputs.source, inputs.target)?;

    // 17.2 — target bucket already hosts a published repo. The
    // HEAD probe below is best-effort: a missing object maps to
    // `NotFound` and we proceed; any other error surfaces
    // verbatim so the user can correct creds etc. before work
    // starts.
    ensure_no_existing_remote(inputs.target, inputs.args.to_url()?, inputs.args.force).await?;

    // 17.3 — source prefix itself is a Crab repo. Same probe
    // shape as the target check but under the source.
    ensure_source_not_crab_repo(inputs.source, inputs.args.from_url()?, inputs.args.force).await?;

    // 17.5 — LFS-format source. Default policy refuses, `skip`
    // lets per-blob pointer skips surface in the summary, and
    // `resolve` wires a companion object root into ingest.
    let lfs_store = resolve_lfs_import_strategy(
        inputs.source,
        inputs.source_url,
        inputs.args.from_url()?,
        inputs.args.effective_lfs_source(),
        inputs.args.effective_lfs_objects(),
        inputs.cancel,
    )
    .await?;

    // 17.6 — git identity must be configured before we start
    // doing work that eventually asks git to make a commit.
    // Assemble checks this too but surfacing it here means the
    // user never waits for enumerate + ingest before hitting the
    // identity error.
    ensure_git_identity_preflight(inputs.into)?;

    Ok(lfs_store)
}

/// Non-empty target check. Accepts:
///
/// 1. Missing directory.
/// 2. Empty directory.
/// 3. Directory containing only `.git/` (a bare-inited empty
///    repo with no commits yet) or `.crab/` (the coordinator's
///    own bookkeeping from a prior partial run).
///
/// Anything else errors with [`CrabError::ImportTargetNotEmpty`]
/// unless `--force` is set.
fn ensure_target_dir_preflight(into: &std::path::Path, force: bool) -> Result<()> {
    if force || !into.exists() {
        return Ok(());
    }

    let entries = std::fs::read_dir(into)?;
    let mut has_git = false;
    let mut has_other = false;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if name == std::ffi::OsStr::new(".git") {
            has_git = true;
        } else if name != std::ffi::OsStr::new(".crab") {
            has_other = true;
        }
    }

    if has_other {
        return Err(CrabError::ImportTargetNotEmpty {
            path: into.display().to_string(),
        });
    }

    if !has_git {
        return Ok(());
    }

    // `.git/` exists — confirm no commits landed.
    let output = git_command_in(into)
        .args(["rev-parse", "--verify", "HEAD"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()?;
    if output.status.success() {
        return Err(CrabError::ImportTargetNotEmpty {
            path: into.display().to_string(),
        });
    }
    Ok(())
}

/// Verify the user has a git identity configured. Uses the
/// process-wide git lookup (global + system configs); callers
/// running with a per-directory config must have either a
/// `.git/` already initialized or global identity set.
fn ensure_git_identity_preflight(into: &std::path::Path) -> Result<()> {
    // If the target dir doesn't exist yet, fall back to checking
    // the user's global config.
    let check_dir = if into.exists() && into.join(".git").exists() {
        into
    } else {
        std::path::Path::new(".")
    };
    for key in &["user.name", "user.email"] {
        let output = git_command_in(check_dir)
            .args(["config", "--get", key])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()?;
        let value = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !output.status.success() || value.is_empty() {
            return Err(CrabError::ImportMissingGitIdentity);
        }
    }
    Ok(())
}

fn git_command_in(dir: &std::path::Path) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR");
    command
}

/// Reject same-bucket imports whose source prefix overlaps the
/// target `.crab/` layout or vice versa. The push pipeline
/// would read xorbs back from the same prefix it writes to.
fn ensure_no_prefix_collision(source: &ResolvedStore, target: &ResolvedStore) -> Result<()> {
    if source.bucket != target.bucket {
        return Ok(());
    }
    let src = normalize_prefix(&source.prefix);
    let tgt = normalize_prefix(&target.prefix);
    let tgt_crab = if tgt.is_empty() {
        ".crab".to_owned()
    } else {
        format!("{tgt}/.crab")
    };

    // Exact overlap
    if src == tgt {
        return Err(CrabError::ImportPrefixCollision {
            detail: format!("source prefix {src:?} equals target prefix {tgt:?}"),
        });
    }
    // Parent/child checks — src contains tgt, or tgt contains src,
    // or src sits under / above tgt/.crab.
    if is_ancestor_or_equal(&src, &tgt) || is_ancestor_or_equal(&tgt, &src) {
        return Err(CrabError::ImportPrefixCollision {
            detail: format!(
                "source prefix {src:?} overlaps target prefix {tgt:?} in the same bucket"
            ),
        });
    }
    if is_ancestor_or_equal(&src, &tgt_crab) || is_ancestor_or_equal(&tgt_crab, &src) {
        return Err(CrabError::ImportPrefixCollision {
            detail: format!("source prefix {src:?} overlaps target .crab layout {tgt_crab:?}"),
        });
    }
    Ok(())
}

/// Strip leading/trailing slashes so prefix comparisons work on
/// normalized strings. An empty prefix becomes `""` which compares
/// correctly against any prefix (everything is a descendant).
fn normalize_prefix(prefix: &str) -> String {
    prefix.trim_matches('/').to_owned()
}

/// Whether `a` is an ancestor of (or equal to) `b` in prefix-path
/// semantics. Empty `a` is an ancestor of everything.
fn is_ancestor_or_equal(a: &str, b: &str) -> bool {
    if a.is_empty() {
        return true;
    }
    if a == b {
        return true;
    }
    b.starts_with(a) && b.as_bytes().get(a.len()) == Some(&b'/')
}

/// Refuse when the target already hosts a published repository.
///
/// The v2 root is authoritative for current repositories. The legacy manifest
/// probe protects shipped v1 repositories from being overwritten by import.
async fn ensure_no_existing_remote(
    target: &ResolvedStore,
    target_url: &str,
    force: bool,
) -> Result<()> {
    if force {
        return Ok(());
    }
    for path in [
        capsule_root_path(&target.prefix),
        manifest_head_path(&target.prefix),
    ] {
        match target.store.head(&path).await {
            Ok(_) => {
                return Err(CrabError::ImportRemoteExists {
                    existing_url: target_url.to_owned(),
                    new_url: target_url.to_owned(),
                });
            }
            Err(CrabError::NotFound { .. }) => {}
            Err(other) => return Err(other),
        }
    }
    Ok(())
}

/// Detect current and shipped legacy Crab layouts before treating a source as raw.
async fn ensure_source_not_crab_repo(
    source: &ResolvedStore,
    source_url: &str,
    force: bool,
) -> Result<()> {
    if force {
        return Ok(());
    }
    for path in [
        capsule_root_path(&source.prefix),
        refs_head_path(&source.prefix),
        manifest_head_path(&source.prefix),
    ] {
        match source.store.head(&path).await {
            Ok(_) => {
                return Err(CrabError::ImportSourceIsCrabRepo {
                    url: source_url.to_owned(),
                });
            }
            Err(CrabError::NotFound { .. }) => {}
            Err(other) => return Err(other),
        }
    }
    Ok(())
}

/// Check whether the source is LFS-formatted and apply the selected LFS
/// import policy.
///
/// Returns `Some(store_url)` when LFS pointer resolution is requested and
/// the store was discovered. Returns `None` for plain sources and for
/// `--lfs-source skip`, where ingest records each pointer as skipped.
///
/// # Errors
///
/// Returns [`CrabError::ImportLfsSourceUnsupported`] when the source is
/// LFS-formatted and policy is `fail`.
/// Returns [`CrabError::ImportLfsStoreNotFound`] when policy is `resolve`
/// but no LFS object store could be discovered.
async fn resolve_lfs_import_strategy(
    source: &ResolvedStore,
    source_url: &ObjectUrl,
    source_url_raw: &str,
    mode: LfsSourceMode,
    explicit_lfs_objects: Option<&str>,
    cancel: &CancellationToken,
) -> Result<Option<std::sync::Arc<crab_lfs::LfsObjectStore>>> {
    match detect_lfs_source(source, cancel).await? {
        LfsDetection::Plain => Ok(None),
        LfsDetection::LfsFormat { .. } => match mode {
            LfsSourceMode::Fail => Err(CrabError::ImportLfsSourceUnsupported {
                url: source_url_raw.to_owned(),
            }),
            LfsSourceMode::Skip => {
                tracing::info!(
                    source = %source_url_raw,
                    "LFS source detected; unresolved pointers will be skipped"
                );
                Ok(None)
            }
            LfsSourceMode::Resolve => {
                let root = match explicit_lfs_objects {
                    Some(root) => root.to_owned(),
                    None => discover_lfs_objects_root(source, cancel)
                        .await?
                        .ok_or_else(|| CrabError::ImportLfsStoreNotFound {
                            url: source_url_raw.to_owned(),
                        })?,
                };
                let lfs_store = resolve_lfs_object_store(source, source_url, &root)?;

                tracing::info!(
                    source = %source_url_raw,
                    lfs_objects = %root,
                    lfs_prefix = %lfs_store.prefix(),
                    "LFS import enabled: will rehydrate LFS pointers"
                );
                Ok(Some(std::sync::Arc::new(lfs_store)))
            }
        },
    }
}

async fn discover_lfs_objects_root(
    source: &ResolvedStore,
    cancel: &CancellationToken,
) -> Result<Option<String>> {
    check_cancelled(cancel)?;

    let path = source_child_path(&source.prefix, ".lfsstore");
    match source.store.get_with_etag(&path).await {
        Ok((bytes, _etag)) => {
            let text = String::from_utf8_lossy(&bytes);
            Ok(text
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty() && !line.starts_with('#'))
                .map(ToOwned::to_owned))
        }
        Err(CrabError::NotFound { .. }) => Ok(None),
        Err(other) => Err(other),
    }
}

fn resolve_lfs_object_store(
    source: &ResolvedStore,
    source_url: &ObjectUrl,
    root: &str,
) -> Result<crab_lfs::LfsObjectStore> {
    let root = root.trim();
    if root.is_empty() {
        return Err(CrabError::Configuration {
            key: "--lfs-objects must not be empty".into(),
            origin: "crab import".into(),
        });
    }

    let prefix = if looks_like_url(root) {
        lfs_prefix_from_root_url(source, source_url, &ObjectUrl::parse(root)?)?
    } else {
        lfs_store_prefix_from_root(root)
    };
    Ok(crab_lfs::LfsObjectStore::new(
        source.store.as_storage().clone(),
        &prefix,
    ))
}

fn lfs_prefix_from_root_url(
    source: &ResolvedStore,
    source_url: &ObjectUrl,
    root_url: &ObjectUrl,
) -> Result<String> {
    root_url.require_raw()?;
    if root_url.cloud != source_url.cloud {
        return Err(CrabError::Configuration {
            key: "--lfs-objects must use the same storage scheme as --from".into(),
            origin: "crab import".into(),
        });
    }

    if root_url.cloud == Cloud::Local {
        return local_lfs_root_prefix(source_url, root_url);
    }

    if root_url.bucket_identity() != source.bucket {
        return Err(CrabError::Configuration {
            key: "--lfs-objects must point at the same bucket/container as --from".into(),
            origin: "crab import".into(),
        });
    }
    Ok(lfs_store_prefix_from_root(&root_url.prefix))
}

fn local_lfs_root_prefix(source_url: &ObjectUrl, root_url: &ObjectUrl) -> Result<String> {
    let source_root = std::path::Path::new(&source_url.prefix);
    let root = std::path::Path::new(&root_url.prefix);
    let relative = root
        .strip_prefix(source_root)
        .map_err(|_| CrabError::Configuration {
            key: "--lfs-objects file:// path must be inside the --from file:// tree".into(),
            origin: "crab import".into(),
        })?;
    let relative = relative.to_string_lossy().replace('\\', "/");
    Ok(lfs_store_prefix_from_root(&relative))
}

fn lfs_store_prefix_from_root(root_prefix: &str) -> String {
    let normalized = root_prefix.trim_matches('/');
    if normalized == "lfs/objects" {
        return String::new();
    }
    normalized
        .strip_suffix("/lfs/objects")
        .unwrap_or(normalized)
        .to_owned()
}

fn source_child_path(prefix: &str, child: &str) -> ObjectPath {
    if prefix.is_empty() {
        ObjectPath::from(child)
    } else {
        ObjectPath::from(format!("{prefix}/{child}"))
    }
}

fn manifest_head_path(repo_prefix: &str) -> ObjectPath {
    if repo_prefix.is_empty() {
        ObjectPath::from("manifests/HEAD")
    } else {
        ObjectPath::from(format!("{repo_prefix}/manifests/HEAD"))
    }
}

fn capsule_root_path(repo_prefix: &str) -> ObjectPath {
    if repo_prefix.is_empty() {
        ObjectPath::from("v2/root")
    } else {
        ObjectPath::from(format!("{repo_prefix}/v2/root"))
    }
}

fn refs_head_path(repo_prefix: &str) -> ObjectPath {
    if repo_prefix.is_empty() {
        ObjectPath::from("refs/HEAD")
    } else {
        ObjectPath::from(format!("{repo_prefix}/refs/HEAD"))
    }
}

// ── Dry-run + plan ─────────────────────────────────────────────

/// Build the [`PlanInputs`] for [`Journal::record_plan`] /
/// [`Journal::verify_plan`] from the current CLI arguments and
/// detected source mode.
///
/// The `target_prefix` / `source_prefix` come from the parsed
/// URLs rather than the resolved stores so the checksum is
/// independent of how bucket identity got built.
fn plan_inputs_from(
    args: &ImportArgs,
    source_url: &ObjectUrl,
    target_url: &ObjectUrl,
    source_mode: &SourceMode,
) -> Result<crate::import::journal::PlanInputs> {
    let window_secs = args
        .window
        .as_deref()
        .and_then(parse_duration_simple)
        .map(|d| d.as_secs());
    let snapshot_at = match source_mode {
        SourceMode::SingleSnapshot { at } => Some(*at),
        _ => parse_at_seconds(args.at.as_deref())?,
    };
    Ok(crate::import::journal::PlanInputs {
        source_url: args.from_url()?.to_owned(),
        target_url: args.to_url()?.to_owned(),
        source_prefix: source_url.prefix.clone(),
        target_prefix: target_url.prefix.clone(),
        dest_prefix: args.dest_prefix.clone().unwrap_or_default(),
        source_mode: source_mode.tag(),
        window_secs,
        snapshot_at,
        since_epoch: parse_at_seconds(args.since.as_deref())?,
        until_epoch: parse_at_seconds(args.until.as_deref())?,
        branch: args.branch.clone(),
        include: args.include.clone(),
        exclude: args.exclude.clone(),
        track: args.track.clone(),
        lfs_source: lfs_source_plan_tag(args.effective_lfs_source()).into(),
        lfs_objects: args.effective_lfs_objects().unwrap_or_default().to_owned(),
    })
}

fn lfs_source_plan_tag(mode: LfsSourceMode) -> &'static str {
    match mode {
        LfsSourceMode::Fail => "fail",
        LfsSourceMode::Resolve => "resolve",
        LfsSourceMode::Skip => "skip",
    }
}

/// Fresh-run preamble: detect → journal → enumerate → record
/// plan. Returns the detected mode plus the enumerate stats the
/// main pipeline needs for the kept-count check.
async fn fresh_preamble(
    args: &ImportArgs,
    source_lists: &SourceLists,
    journal_dir: &std::path::Path,
    cancel: &CancellationToken,
) -> Result<(SourceMode, u64, u64, u64)> {
    fresh_preamble_inner(
        args,
        source_lists.detect(),
        |mode| source_lists.enumerate_for(mode),
        journal_dir,
        cancel,
    )
    .await
}

#[cfg(test)]
async fn fresh_preamble_with_list(
    args: &ImportArgs,
    source_list: &dyn VersionedList,
    journal_dir: &std::path::Path,
    cancel: &CancellationToken,
) -> Result<(SourceMode, u64, u64, u64)> {
    fresh_preamble_inner(args, source_list, |_| source_list, journal_dir, cancel).await
}

async fn fresh_preamble_inner<'a>(
    args: &ImportArgs,
    detect_list: &'a dyn VersionedList,
    enumerate_list: impl FnOnce(&SourceMode) -> &'a dyn VersionedList,
    journal_dir: &std::path::Path,
    cancel: &CancellationToken,
) -> Result<(SourceMode, u64, u64, u64)> {
    check_cancelled(cancel)?;
    let from_raw = args.from_url()?;
    let detect_args = DetectArgs {
        versions: args.versions,
        at: parse_at_seconds(args.at.as_deref())?,
        source_url: from_raw,
    };
    let detect_span = info_span!("detect");
    let source_mode = {
        let start = Instant::now();
        let mode = detect_source_mode(detect_list, &detect_args, cancel)
            .instrument(detect_span.clone())
            .await?;
        info!(
            parent: &detect_span,
            mode = ?mode,
            duration_ms = ms(start.elapsed()),
            "detect: complete"
        );
        mode
    };

    check_cancelled(cancel)?;
    let journal = Journal::open(journal_dir)?;

    check_cancelled(cancel)?;
    let enumerate_span = info_span!("enumerate");
    let (kept_count, total_bytes_source, skipped_count) = {
        let start = Instant::now();
        let mut journal_mut = journal;
        let mut sink: NoOpEnumerate = NoOpEnumerate;
        let stats = run_enumerate(
            enumerate_list(&source_mode),
            source_mode.clone(),
            &args.include,
            &args.exclude,
            parse_at_seconds(args.since.as_deref())?,
            parse_at_seconds(args.until.as_deref())?,
            &mut journal_mut,
            cancel,
            &mut sink,
        )
        .instrument(enumerate_span.clone())
        .await?;
        info!(
            parent: &enumerate_span,
            kept = stats.kept,
            total_bytes = stats.total_bytes,
            skipped_filtered = stats.skipped_filtered,
            skipped_invalid_git_path = stats.skipped_invalid_git_path,
            skipped_directory_placeholders = stats.skipped_directory_placeholders,
            skipped_outside_window = stats.skipped_outside_window,
            duration_ms = ms(start.elapsed()),
            "enumerate: complete"
        );

        // Record the canonical plan now that enumerate succeeded.
        // A later `--resume` invocation will verify its CLI args
        // against this row before claiming any entries.
        let source_url = ObjectUrl::parse(args.from_url()?)?;
        let target_url = ObjectUrl::parse(args.to_url()?)?;
        let plan_inputs = plan_inputs_from(args, &source_url, &target_url, &source_mode)?;
        journal_mut.record_plan(&plan_inputs, now_epoch_secs())?;

        let skipped_count = stats
            .skipped_filtered
            .saturating_add(stats.skipped_directory_placeholders)
            .saturating_add(stats.skipped_invalid_git_path)
            .saturating_add(stats.skipped_outside_window);

        (stats.kept, stats.total_bytes, skipped_count)
    };
    Ok((source_mode, kept_count, total_bytes_source, skipped_count))
}

/// Resume preamble: open the journal, reject missing, verify the
/// checksum, reconstitute the source mode, and report the count
/// of rows still in the Pending or Failed states. Enumerate is
/// deliberately skipped — the plan checksum + journal rows are
/// the canonical contract.
fn resume_preamble(
    args: &ImportArgs,
    journal_dir: &std::path::Path,
    journal_path: &std::path::Path,
) -> Result<(SourceMode, u64, u64, u64)> {
    if !journal_path.exists() {
        return Err(CrabError::ImportNoJournal {
            path: journal_path.display().to_string(),
        });
    }

    let journal = Journal::open(journal_dir)?;

    // `load_plan` returns `None` if the journal file exists but
    // was never populated (e.g. a `.db` file from an unrelated
    // tool). Treat that as a missing journal from the user's POV.
    let Some(plan) = journal.load_plan()? else {
        return Err(CrabError::ImportNoJournal {
            path: journal_path.display().to_string(),
        });
    };

    // Reconstitute the SourceMode so the rest of the pipeline
    // doesn't branch on resume/fresh.
    let source_mode = SourceMode::from_tag(plan.inputs.source_mode, plan.inputs.snapshot_at)?;

    // Verify the provided CLI arguments agree with the recorded
    // plan. `verify_plan` returns `ImportPlanMismatch` on drift.
    let source_url = ObjectUrl::parse(args.from_url()?)?;
    let target_url = ObjectUrl::parse(args.to_url()?)?;
    let provided = plan_inputs_from(args, &source_url, &target_url, &source_mode)?;
    journal.verify_plan(&provided)?;

    // Count rows still pending / failed so the caller's kept-
    // count short-circuit stays honest, and tally source bytes
    // across the full row set so the final summary has a
    // sensible `bytes_source` fallback when ingest hasn't yet
    // re-processed the rows.
    let mut total_rows: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut retryable: u64 = 0;
    journal.iter_entries_sorted_by_time(|e| {
        total_rows = total_rows.saturating_add(1);
        total_bytes = total_bytes.saturating_add(e.size);
        match e.state {
            EntryState::Pending | EntryState::InProgress | EntryState::Failed { .. } => {
                retryable = retryable.saturating_add(1);
            }
            _ => {}
        }
        Ok(())
    })?;

    // Flip retryable rows back to Pending so the ingest workers
    // retry them. `InProgress` means the previous process died
    // after claiming the row and before recording an outcome.
    journal.reset_retryable_to_pending()?;

    info!(
        rows = total_rows,
        retryable, "import: resume preamble complete"
    );

    // `kept_count` here is the number of rows the coordinator
    // believes still need work. A zero here is legal — ingest
    // will drain nothing and assemble will land zero commits.
    // Let the main pipeline decide.
    let kept = if retryable > 0 { retryable } else { total_rows };
    Ok((source_mode, kept, total_bytes, 0))
}

fn now_epoch_secs() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Short-circuit dry-run plan: detect → enumerate → window plan,
/// no ingest / assemble / publish, no staging writes.
///
/// Returns an [`ImportSummary`] with `dry_run = true` and a
/// populated `plan` field describing what the real run would have
/// done.
pub async fn run_import_plan(
    args: &ImportArgs,
    source: ResolvedStore,
    target: ResolvedStore,
    source_list: VersionedListImpl,
    into: PathBuf,
    cancel: &CancellationToken,
) -> Result<ImportSummary> {
    run_import_plan_with_source_lists(
        args,
        source,
        target,
        SourceLists::single(source_list),
        into,
        cancel,
    )
    .await
}

async fn run_import_plan_with_source_lists(
    args: &ImportArgs,
    source: ResolvedStore,
    target: ResolvedStore,
    source_lists: SourceLists,
    into: PathBuf,
    cancel: &CancellationToken,
) -> Result<ImportSummary> {
    run_import_plan_inner(
        args,
        source,
        target,
        source_lists.detect(),
        |mode| source_lists.enumerate_for(mode),
        into,
        cancel,
    )
    .await
}

/// Test-friendly variant of [`run_import_plan`] that accepts any
/// `&dyn VersionedList`. Keeps the public surface narrow while
/// letting unit tests plug in in-memory listers without
/// extending [`VersionedListImpl`].
#[cfg(test)]
pub(crate) async fn run_import_plan_with_list(
    args: &ImportArgs,
    source: ResolvedStore,
    target: ResolvedStore,
    source_list: &dyn crate::import::versions::VersionedList,
    into: PathBuf,
    cancel: &CancellationToken,
) -> Result<ImportSummary> {
    run_import_plan_inner(
        args,
        source,
        target,
        source_list,
        |_| source_list,
        into,
        cancel,
    )
    .await
}

async fn run_import_plan_inner<'a>(
    args: &ImportArgs,
    source: ResolvedStore,
    target: ResolvedStore,
    detect_list: &'a dyn VersionedList,
    enumerate_list: impl FnOnce(&SourceMode) -> &'a dyn VersionedList,
    into: PathBuf,
    cancel: &CancellationToken,
) -> Result<ImportSummary> {
    let total_start = Instant::now();
    let branch = args.branch.clone();
    let same_bucket = source.bucket == target.bucket;
    let from_raw = args.from_url()?;
    let to_raw = args.to_url()?;

    info!(
        from = %from_raw,
        to = %to_raw,
        "import: dry-run plan starting"
    );

    // Preflight — no mutations, so this runs exactly as in the
    // real pipeline. `--dry-run` respects the same safety rails.
    let source_url = ObjectUrl::parse(from_raw)?;
    let target_url = ObjectUrl::parse(to_raw)?;
    preflight_safety_checks(PreflightInputs {
        args,
        source: &source,
        target: &target,
        into: &into,
        source_url: &source_url,
        target_url: &target_url,
        cancel,
    })
    .await?;

    // Detect
    check_cancelled(cancel)?;
    let detect_args = DetectArgs {
        versions: args.versions,
        at: parse_at_seconds(args.at.as_deref())?,
        source_url: from_raw,
    };
    let source_mode = detect_source_mode(detect_list, &detect_args, cancel).await?;

    // Collision warnings (gathered during preflight; surface in
    // the plan summary as empty). If we reach this point, no
    // collisions fired — leave empty for now. Later we can fold
    // soft warnings (same-account, different bucket, etc.) in.
    let collision_warnings: Vec<String> = Vec::new();

    // Enumerate into a temp-backed journal that lives under
    // `<into>/.crab/import-journal.db` — but we tear it down at
    // the end so dry-run leaves no state behind.
    let journal_dir = into.clone();
    let mut journal = Journal::open(&journal_dir)?;
    let journal_path = journal_dir.join(".crab").join("import-journal.db");

    let mut sink: NoOpEnumerate = NoOpEnumerate;
    let enum_stats = run_enumerate(
        enumerate_list(&source_mode),
        source_mode.clone(),
        &args.include,
        &args.exclude,
        parse_at_seconds(args.since.as_deref())?,
        parse_at_seconds(args.until.as_deref())?,
        &mut journal,
        cancel,
        &mut sink,
    )
    .await?;

    // Collect Pending entries for histogram + LFS probe.
    let pending = collect_entries(&journal, EntryFilter::PendingOnly)?;

    // LFS-pointer count: run the cheap prefix classifier against
    // only entries small enough to *be* pointer blobs. Real
    // content ignores it.
    let lfs_pointer_count: u64 = count_lfs_pointers(&source, &pending, cancel).await?;
    let mapped_pending = map_entries_for_commit(pending, args.dest_prefix.as_deref())?;

    let extension_histogram = build_extension_histogram(
        mapped_pending
            .iter()
            .map(|e| (e.relative_path.as_str(), e.size)),
    );

    // Commit plan — respects commit ceiling already.
    let window = args
        .window
        .as_deref()
        .and_then(parse_duration_simple)
        .unwrap_or(DEFAULT_WINDOW);
    let windows = plan_windows(
        &source_mode,
        mapped_pending.clone(),
        window,
        DEFAULT_MAX_COMMITS,
    )?;

    // Tear down the journal so dry-run leaves no trace. Best-
    // effort: if cleanup fails, log and continue — the summary is
    // still correct.
    journal.close().ok();
    if let Err(err) = remove_journal(&journal_path).await {
        warn!(
            path = %journal_path.display(),
            %err,
            "dry-run: failed to clean up journal after plan"
        );
    }

    let versioning = versioning_from_mode(&source_mode);
    let plan = ImportPlanSummary {
        extension_histogram,
        files_total: enum_stats.kept,
        bytes_total: enum_stats.total_bytes,
        lfs_pointer_count,
        same_bucket,
        collision_warnings,
        versioning,
        planned_commit_count: u64::try_from(windows.len()).unwrap_or(u64::MAX),
    };

    let summary = ImportSummary {
        source_url: from_raw.to_owned(),
        target_url: to_raw.to_owned(),
        versioning,
        files_imported: enum_stats.kept,
        versions_imported: enum_stats.kept,
        commits_created: plan.planned_commit_count,
        files_skipped: enum_stats
            .skipped_filtered
            .saturating_add(enum_stats.skipped_directory_placeholders)
            .saturating_add(enum_stats.skipped_invalid_git_path)
            .saturating_add(enum_stats.skipped_outside_window),
        files_failed: 0,
        lfs_resolved: 0,
        lfs_skipped: 0,
        lfs_failed: 0,
        bytes_source: enum_stats.total_bytes,
        bytes_staged: 0,
        bytes_uploaded: 0,
        same_bucket,
        duration_ms: ms(total_start.elapsed()),
        head_commit_oid: None,
        first_commit_oid: None,
        branch,
        history_range: history_range_from_args(args),
        dry_run: true,
        plan: Some(plan),
    };

    info!(
        files = summary.files_imported,
        bytes_source = summary.bytes_source,
        commits = summary.commits_created,
        duration_ms = summary.duration_ms,
        "import: dry-run complete"
    );

    Ok(summary)
}

/// Count how many of the enumerated entries look like Git LFS
/// pointer blobs. Only probes objects smaller than 1 KiB per
/// the LFS spec — anything bigger can't be a pointer. Errors
/// (e.g. NotFound between list and get) are swallowed and do
/// not count against the total.
async fn count_lfs_pointers(
    source: &ResolvedStore,
    entries: &[ImportEntry],
    cancel: &CancellationToken,
) -> Result<u64> {
    use crab_git::pointer_detect::{PointerKind, classify as classify_pointer};
    const LFS_POINTER_PROBE_SIZE: u64 = 1024;
    let mut count: u64 = 0;
    for entry in entries {
        check_cancelled(cancel)?;
        if entry.is_delete_marker || entry.size >= LFS_POINTER_PROBE_SIZE {
            continue;
        }
        let path = if source.prefix.is_empty() {
            ObjectPath::from(entry.relative_path.clone())
        } else {
            ObjectPath::from(format!("{}/{}", source.prefix, entry.relative_path))
        };
        let Ok((bytes, _etag)) = source.store.get_with_etag(&path).await else {
            continue;
        };
        if matches!(classify_pointer(&bytes), PointerKind::Lfs(_)) {
            count = count.saturating_add(1);
        }
    }
    Ok(count)
}

// ── Large-import confirmation ──────────────────────────────────

/// Thresholds for the "are you sure?" large-import confirmation
/// required by requirement I11.
const LARGE_IMPORT_FILES: u64 = 1_000_000;
const LARGE_IMPORT_BYTES: u64 = 1024 * 1024 * 1024 * 1024; // 1 TiB

/// Check whether the enumerated set requires confirmation and,
/// if so, either read `y/yes` from stdin (text mode) or require
/// `--yes` (machine modes).
///
/// V1 scope: text-mode interactive prompt reads a single line
/// from stdin. Returns
/// [`CrabError::Internal`] with a clear message rather than a
/// dedicated error variant — this path is extremely rare in
/// practice and the message is the whole UX.
fn confirm_large_import(
    kept: u64,
    total_bytes: u64,
    yes_flag: bool,
    mode_is_machine: bool,
) -> Result<()> {
    if kept <= LARGE_IMPORT_FILES && total_bytes <= LARGE_IMPORT_BYTES {
        return Ok(());
    }
    if yes_flag {
        return Ok(());
    }
    if mode_is_machine {
        return Err(CrabError::Configuration {
            key: "--yes required for large imports".into(),
            origin: format!(
                "import planned {kept} files / {total_bytes} bytes exceeds thresholds \
                 ({LARGE_IMPORT_FILES} files / {LARGE_IMPORT_BYTES} bytes) — pass --yes to confirm"
            ),
        });
    }
    // Text-mode interactive prompt. Best-effort read from stdin;
    // EOF / read error treated as "no".
    let stderr = std::io::stderr();
    let mut lock = stderr.lock();
    let _ = writeln!(
        lock,
        "import: planned {kept} files / {total_bytes} bytes exceeds thresholds \
         ({LARGE_IMPORT_FILES} files / {LARGE_IMPORT_BYTES} bytes)"
    );
    let _ = writeln!(lock, "Continue? [y/N]");
    let _ = lock.flush();
    drop(lock);

    let stdin = std::io::stdin();
    let mut line = String::new();
    if stdin.lock().read_line(&mut line).is_err() {
        return Err(CrabError::Configuration {
            key: "large-import confirmation aborted".into(),
            origin: "failed to read confirmation from stdin".into(),
        });
    }
    let response = line.trim().to_ascii_lowercase();
    if response == "y" || response == "yes" {
        Ok(())
    } else {
        Err(CrabError::Configuration {
            key: "large-import confirmation declined".into(),
            origin: "pass --yes to skip the interactive prompt in the future".into(),
        })
    }
}

/// Convert [`SourceMode`] to the serializable [`SummaryVersioning`]
/// used in [`ImportSummary`] and [`ImportPlanSummary`].
fn versioning_from_mode(mode: &SourceMode) -> SummaryVersioning {
    match mode {
        SourceMode::Flat => SummaryVersioning::Flat,
        SourceMode::Versioned => SummaryVersioning::Versioned,
        SourceMode::SingleSnapshot { .. } => SummaryVersioning::SingleSnapshot,
    }
}

/// Assemble the [`HistoryRange`] field from the user's args.
/// Returns `None` when both bounds are absent.
fn history_range_from_args(args: &ImportArgs) -> Option<HistoryRange> {
    let since = args
        .since
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let until = args
        .until
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if since.is_none() && until.is_none() {
        return None;
    }
    Some(HistoryRange {
        since: since.unwrap_or_default().to_owned(),
        until: until.unwrap_or_default().to_owned(),
    })
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]
#[path = "coordinator_tests.rs"]
mod tests;
