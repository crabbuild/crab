//! `crab clone` — clone a repository in one step.
//!
//! For `crab://` remotes, wraps `git clone` with automatic filter
//! driver setup, lazy checkout configuration, and optional post-clone
//! hydration. Replaces the manual sequence of `git clone` → `crab init`
//! → `crab hydrate`. For ordinary Git remotes, delegates to `git clone`
//! without writing Crab configuration into the cloned repository.
//!
//! The `--lazy` flag (default) leaves files as pointer blobs so the clone
//! is fast even for multi-GB repos. Users can then selectively hydrate
//! with `crab hydrate *.safetensors`.

use std::future::Future;
use std::io::Stdout;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::core::error::{CrabError, Result, check_cancelled};
use crate::core::output::event_payloads::{
    FileDonePayload, PERF_PHASE_SCHEMA, PerfPhasePayload, ProgressPayload,
};
use crate::core::output::{JsonlStream, OutputMode};
use crate::core::perf_phase::PhaseTimer;

/// Arguments for the `crab clone` command.
#[derive(Clone)]
pub struct CloneArgs {
    /// Remote URL or path (e.g. `crab://bucket/repo` or a Git URL).
    pub url: String,
    /// Target directory (defaults to repo name extracted from URL).
    pub directory: Option<PathBuf>,
    /// Branch to check out after cloning.
    pub branch: Option<String>,
    /// Shallow clone depth (number of commits).
    pub depth: Option<u32>,
    /// Explicit hydration mode; absent values defer to committed configuration,
    /// then default to lazy checkout.
    pub lazy: Option<bool>,
    /// Glob patterns to hydrate immediately after clone (implies not fully lazy).
    pub include: Vec<String>,
    /// Glob patterns to exclude from post-clone hydration.
    pub exclude: Vec<String>,
    /// Warm the local chunk-index cache after clone.
    ///
    /// Disabled by default because it is a push-read optimization, not
    /// required for clone correctness.
    pub sync_chunk_index: bool,
    /// Output mode resolved from `--json` / `--jsonl` flags.
    pub mode: OutputMode,
}

/// Terminal result payload for `--json` / `--jsonl` structured output.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct CloneSummary {
    /// Remote URL that was cloned.
    pub url: String,
    /// Directory the repository was cloned into.
    pub directory: String,
    /// Branch checked out (if specified).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Whether the clone used lazy (pointer-only) checkout.
    pub lazy: bool,
    /// Wall-clock duration of the entire clone in milliseconds.
    pub duration_ms: u64,
}

/// Run `crab clone` from the current working directory.
pub async fn run_clone(args: &CloneArgs, cancel: &CancellationToken) -> Result<CloneSummary> {
    let cwd = std::env::current_dir()?;
    Box::pin(run_clone_in(&cwd, args, cancel)).await
}

fn emit_phase(stream: Option<&std::sync::Mutex<JsonlStream<Stdout>>>, payload: PerfPhasePayload) {
    if let Some(stream) = stream
        && let Ok(mut s) = stream.lock()
    {
        let output = s.emit_schema_event(PERF_PHASE_SCHEMA, "event", payload);
        crate::core::output::report_progress_output(output);
    }
}

/// Clone a repository, creating the target directory under `parent`.
pub async fn run_clone_in(
    parent: &Path,
    args: &CloneArgs,
    cancel: &CancellationToken,
) -> Result<CloneSummary> {
    let start = Instant::now();

    check_cancelled(cancel)?;

    let resolved_args = CloneArgs {
        url: resolve_clone_url(&args.url)?,
        directory: args.directory.clone(),
        branch: args.branch.clone(),
        depth: args.depth,
        lazy: args.lazy,
        include: args.include.clone(),
        exclude: args.exclude.clone(),
        sync_chunk_index: args.sync_chunk_index,
        mode: args.mode,
    };
    let args = &resolved_args;

    let crab_remote = is_crab_url(&args.url);

    // Resolve the target directory name.
    let target_dir = match &args.directory {
        Some(d) => parent.join(d),
        None => parent.join(repo_name_from_url(&args.url)?),
    };

    let _span = tracing::info_span!(
        "clone",
        url = %args.url,
        target = %target_dir.display(),
        lazy = args.lazy.unwrap_or(true),
    )
    .entered();

    if !crab_remote {
        run_git_clone(parent, args, &target_dir)?;
        check_cancelled(cancel)?;

        let clone_summary = CloneSummary {
            url: args.url.clone(),
            directory: target_dir.display().to_string(),
            branch: args.branch.clone(),
            lazy: false,
            duration_ms: start.elapsed().as_millis() as u64,
        };

        if !args.mode.is_machine() {
            let counts = count_clone_files(&target_dir);
            eprintln!("Cloned {} ({} files).", args.url, counts.total);
        }

        return Ok(clone_summary);
    }

    // Set up JSONL stream for streaming mode.
    let jsonl_stream: Option<Arc<Mutex<JsonlStream<Stdout>>>> = if args.mode == OutputMode::Jsonl {
        Some(Arc::new(Mutex::new(JsonlStream::new(
            "clone.event",
            "1.0",
            std::io::stdout(),
        ))))
    } else {
        None
    };

    // Step 1: Fetch the repository without populating the worktree yet.
    // The checkout happens only after local checkout settings are
    // configured, otherwise lazy clones pay the non-lazy smudge cost during
    // their first materialization.
    if !args.mode.is_machine() {
        eprintln!("Reading repository metadata...");
    }

    // Emit progress for the git clone phase.
    if let Some(stream) = &jsonl_stream
        && let Ok(mut s) = stream.lock()
    {
        let output = s.emit_progress(ProgressPayload {
            operation: "cloning".to_owned(),
            current: 0,
            total: 0,
            bytes: 0,
            total_bytes: 0,
            rate_bytes_per_sec: 0.0,
            xorbs_produced: None,
        });
        crate::core::output::report_progress_output(output);
    }

    let phase = PhaseTimer::start("clone", "pack_fetch");
    if !args.mode.is_machine() {
        eprintln!("Fetching Git history...");
    }
    run_git_clone_no_checkout(parent, args, &target_dir)?;
    scrub_git_pack_appledouble_files(&target_dir)?;
    emit_phase(jsonl_stream.as_deref(), phase.finish(0, 0, 1));

    check_cancelled(cancel)?;

    // Step 2: Set up the .crab/ local config directory.
    if !args.mode.is_machine() {
        eprintln!("Configuring crab...");
    }
    setup_crab_config(&target_dir).await?;

    check_cancelled(cancel)?;

    // Step 3: Register the filter driver in the cloned repo's local config.
    crate::cmd::init::install_filter_driver(&target_dir)?;

    // Step 4: Read committed project config before checkout. The worktree is
    // still empty because we cloned with --no-checkout, so read crab.toml
    // from HEAD when available.
    let project_config = project_config_for_checkout(&target_dir)?;

    // Determine effective hydration behavior before checkout so the filter
    // process sees the right lazy/eager state during first materialization.
    let hydration =
        resolve_hydration_from_config(args.lazy, &args.include, project_config.as_ref());
    let checkout_lazy = hydration.lazy();
    let effective_include = hydration.patterns();

    if checkout_lazy {
        configure_lazy_checkout(&target_dir)?;
    }

    let has_lfs_pointers = configure_lfs_for_checkout(&target_dir, checkout_lazy)?;

    check_cancelled(cancel)?;

    // Step 5: Populate the working tree after crab config is ready.
    if !args.mode.is_machine() {
        eprintln!("Checking out files...");
    }
    let phase = PhaseTimer::start("clone", "checkout");
    checkout_head(&target_dir, &args.url, args.mode)?;
    emit_phase(jsonl_stream.as_deref(), phase.finish(0, 0, 1));

    // Historical revisions may predate project configuration. Persist the
    // explicit clone location for subsequent reads only after checkout, so
    // an existing project file remains authoritative and is never clobbered.
    check_cancelled(cancel)?;
    ensure_project_remote(&target_dir, &args.url)?;

    check_cancelled(cancel)?;

    // Optional warming primes local placement hints without making a
    // completed clone depend on the health of its derived cache.
    if args.sync_chunk_index {
        let phase = PhaseTimer::start("clone", "shard_sync");
        if let Err(e) = run_post_clone_shard_sync(&target_dir, &args.url, args.mode, cancel).await {
            // Publication still verifies placement authority when this
            // derived-cache optimization is unavailable.
            tracing::warn!(error = %e, "clone: post-clone shard sync failed (non-fatal)");
        }
        emit_phase(jsonl_stream.as_deref(), phase.finish(0, 0, 1));
    }

    check_cancelled(cancel)?;

    // Step 6: Report and optionally hydrate after checkout.
    if checkout_lazy && effective_include.is_empty() {
        if !args.mode.is_machine() {
            eprintln!(
                "Clone complete (lazy). Pointer files remain dehydrated.\n\
                 Hydrate Crab files selectively:  crab hydrate '*.safetensors'\n\
                 Hydrate all Crab files:          crab hydrate --all"
            );
            if has_lfs_pointers {
                eprintln!("Hydrate Git LFS files:            crab lfs pull");
            }
            eprintln!("Crab-native files also hydrate when opened.");
        }
    } else if !effective_include.is_empty() {
        check_cancelled(cancel)?;

        if !args.mode.is_machine() {
            eprintln!("Hydrating matching files...");
        }

        // Emit progress for the hydration phase.
        if let Some(stream) = &jsonl_stream
            && let Ok(mut s) = stream.lock()
        {
            let output = s.emit_progress(ProgressPayload {
                operation: "hydrating".to_owned(),
                current: 0,
                total: 0,
                bytes: 0,
                total_bytes: 0,
                rate_bytes_per_sec: 0.0,
                xorbs_produced: None,
            });
            crate::core::output::report_progress_output(output);
        }

        let hydrate_args = crate::cmd::hydrate::HydrateArgs {
            patterns: effective_include.to_vec(),
            include: vec![],
            exclude: args.exclude.clone(),
            all: false,
            mode: crate::core::output::OutputMode::Text,
            manifest: None,
            manifest_ref: None,
            profile: None,
            ignore_sparse: false,
            recover_from: None,
        };
        let phase = PhaseTimer::start("clone", "hydration");
        run_post_checkout_hydrate(&target_dir, &hydrate_args, cancel).await?;
        run_post_checkout_lfs_pull(
            &target_dir,
            has_lfs_pointers,
            effective_include,
            &args.exclude,
            cancel,
        )
        .await?;
        emit_phase(
            jsonl_stream.as_deref(),
            phase.finish(0, 0, effective_include.len() as u64),
        );

        // Emit file_done event for the hydration phase completion.
        if let Some(stream) = &jsonl_stream
            && let Ok(mut s) = stream.lock()
        {
            let output = s.emit_file_done(FileDonePayload {
                path: "(hydration complete)".to_owned(),
                bytes: 0,
                duration_ms: start.elapsed().as_millis() as u64,
                status: "ok".to_owned(),
            });
            crate::core::output::report_progress_output(output);
        }

        if !args.mode.is_machine() {
            eprintln!("Clone complete. Matched files hydrated, rest are pointers.");
        }
    } else {
        // Full hydration (non-lazy clone).
        check_cancelled(cancel)?;

        if !args.mode.is_machine() {
            eprintln!("Hydrating files...");
        }

        let hydrate_args = crate::cmd::hydrate::HydrateArgs {
            patterns: vec![],
            include: vec![],
            exclude: args.exclude.clone(),
            all: true,
            mode: crate::core::output::OutputMode::Text,
            manifest: None,
            manifest_ref: None,
            profile: None,
            ignore_sparse: false,
            recover_from: None,
        };
        let phase = PhaseTimer::start("clone", "hydration");
        run_post_checkout_hydrate(&target_dir, &hydrate_args, cancel).await?;
        run_post_checkout_lfs_pull(&target_dir, has_lfs_pointers, &[], &args.exclude, cancel)
            .await?;
        emit_phase(jsonl_stream.as_deref(), phase.finish(0, 0, 1));

        if !args.mode.is_machine() {
            eprintln!("Clone complete. All files hydrated.");
        }
    }

    let clone_summary = CloneSummary {
        url: args.url.clone(),
        directory: target_dir.display().to_string(),
        branch: args.branch.clone(),
        lazy: checkout_lazy,
        duration_ms: start.elapsed().as_millis() as u64,
    };

    // Print clone summary with file counts. On very large worktrees, avoid
    // re-reading every file just to count pointer stubs; the clone itself is
    // the work users are waiting on.
    if !args.mode.is_machine() {
        let counts = count_clone_files(&target_dir);
        if let Some(pointer_count) = counts.pointers {
            let hydrated_count = counts.total.saturating_sub(pointer_count);
            eprintln!(
                "Cloned {} ({} files, {} dehydrated). Hydrated {} files.",
                args.url, counts.total, pointer_count, hydrated_count
            );
        } else {
            eprintln!(
                "Cloned {} ({} files; dehydrated count skipped for large repo).",
                args.url, counts.total
            );
        }
    }

    // Step 6: Auto-hydrate the `always` prefetch profile if configured.
    // Runs after the working tree is fully set up (all branches above)
    // so that crab.toml is available on disk. Errors are warnings,
    // not fatal — the clone itself succeeded.
    auto_hydrate_always_profile(&target_dir, args.mode, cancel).await;

    Ok(clone_summary)
}

fn resolve_clone_url(input: &str) -> Result<String> {
    let Some((organization, repository)) = managed_shorthand_parts(input) else {
        return Ok(input.to_owned());
    };
    let config = crate::core::config::Config::resolve_local()?;
    let token_cache =
        crab_auth::token_cache::expand_token_cache_path(&config.auth.token_cache_path);
    let profiles =
        crab_auth::ServiceProfileStore::new(crab_auth::service_profile_directory(&token_cache));
    expand_managed_shorthand(input, organization, repository, &profiles)
}

fn expand_managed_shorthand(
    input: &str,
    organization: &str,
    repository: &str,
    profiles: &crab_auth::ServiceProfileStore,
) -> Result<String> {
    let Some(profile) = profiles.active()? else {
        return Ok(input.to_owned());
    };
    crab_git::ManagedRepository::new(&profile.authority, organization, repository)
        .map(|repository| repository.canonical_url())
        .map_err(Into::into)
}

fn managed_shorthand_parts(input: &str) -> Option<(&str, &str)> {
    if input.contains("://") || input.starts_with(['.', '/', '\\', '~']) {
        return None;
    }
    let (organization, repository) = input.split_once('/')?;
    if repository.contains('/')
        || crab_git::ManagedRepository::new("crab.build", organization, repository).is_err()
    {
        return None;
    }
    Some((organization, repository))
}

/// Run a shard sync against the remote after `git clone` finishes.
///
/// Builds a store from the cloned repo's config, resolves the repo
/// prefix from the remote URL, and delegates to
/// [`crate::metadata::shard_sync::run_post_fetch_shard_sync`]. A
/// sub-second no-op when the remote shard-list already matches the
/// locally-installed set.
async fn run_post_clone_shard_sync(
    repo_root: &Path,
    url: &str,
    mode: OutputMode,
    cancel: &CancellationToken,
) -> Result<()> {
    run_post_clone_shard_sync_with_selector(
        repo_root,
        url,
        mode,
        cancel,
        |config, parsed, cancel| async move {
            crate::replication::select_read_store(&config, &parsed, "clone:shard-sync", &cancel)
                .await
        },
    )
    .await
}

async fn run_post_checkout_hydrate(
    target_dir: &Path,
    args: &crate::cmd::hydrate::HydrateArgs,
    cancel: &CancellationToken,
) -> Result<()> {
    let config = crate::core::config::Config::resolve_for_repo(target_dir)?;
    crate::cmd::hydrate::hydrate_worktree(target_dir, args, &config, cancel).await
}

async fn run_post_checkout_lfs_pull(
    target_dir: &Path,
    has_lfs_pointers: bool,
    include: &[String],
    exclude: &[String],
    cancel: &CancellationToken,
) -> Result<()> {
    let Some(options) = post_checkout_lfs_pull_options(has_lfs_pointers, include, exclude) else {
        return Ok(());
    };
    crate::cmd::lfs::fetch::run_lfs_pull_in(target_dir, options, cancel).await
}

fn post_checkout_lfs_pull_options(
    has_lfs_pointers: bool,
    include: &[String],
    exclude: &[String],
) -> Option<crate::cmd::lfs::fetch::LfsPullOptions> {
    has_lfs_pointers.then(|| crate::cmd::lfs::fetch::LfsPullOptions {
        remote: None,
        include: (!include.is_empty()).then(|| include.join(",")),
        exclude: (!exclude.is_empty()).then(|| exclude.join(",")),
    })
}

async fn run_post_clone_shard_sync_with_selector<F, Fut>(
    repo_root: &Path,
    url: &str,
    mode: OutputMode,
    cancel: &CancellationToken,
    select_read: F,
) -> Result<()>
where
    F: FnOnce(crate::core::config::Config, crate::git::url::CrabUrl, CancellationToken) -> Fut,
    Fut: Future<Output = Result<crate::replication::ReadStoreSelection>>,
{
    check_cancelled(cancel)?;

    let parsed = crate::git::url::CrabUrl::parse(url)?;

    // Prefer the freshly-cloned repo's local config; fall back to defaults if
    // it isn't readable. Do not rely on process cwd: clone runs from the
    // parent directory, while the repo-local config lives in the target.
    let config = crate::core::config::Config::resolve_for_repo(repo_root).unwrap_or_default();

    let selection = select_read(config, parsed.clone(), cancel.clone()).await?;
    if let crate::replication::ReadSource::Replica { name } = &selection.source {
        tracing::debug!(replica = %name, "selected read replica for clone shard sync");
    }
    let router = selection.router;

    let cache_dir = crate::cache::default_cache_root();
    let repo_hash = crate::git::push::compute_repo_hash(&parsed.repo_path);

    let emit_progress = matches!(mode, OutputMode::Text);
    crate::metadata::shard_sync::run_post_fetch_shard_sync(
        router,
        &repo_hash,
        &cache_dir,
        None,
        emit_progress,
    )
    .await?;
    // The sync updates the persistent chunk index and local shard cache;
    // let that derived-state mutation settle before honoring cancellation.
    check_cancelled(cancel)?;

    Ok(())
}

/// Extract a directory name from a crab URL.
///
/// `crab://bucket/org/repo` → `repo`
/// `crab://bucket/repo` → `repo`
fn repo_name_from_url(url: &str) -> Result<String> {
    if !is_crab_url(url) {
        return repo_name_from_git_clone_source(url);
    }

    let parsed = crate::git::url::CrabUrl::parse(url)?;
    let name = parsed
        .repo_path
        .rsplit('/')
        .next()
        .unwrap_or(&parsed.repo_path)
        .to_owned();

    if name.is_empty() {
        return Err(CrabError::Configuration {
            key: "cannot derive directory name from URL".into(),
            origin: url.to_owned(),
        });
    }

    Ok(name)
}

fn is_crab_url(url: &str) -> bool {
    url.trim()
        .split_once("://")
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("crab"))
}

/// Extract Git's default destination name for common clone sources.
///
/// This mirrors the user-visible behavior of `git clone <repo>` for
/// URL, scp-like, and local-path sources closely enough that `crab
/// clone` can pass an explicit target path while still reporting the
/// directory it created.
fn repo_name_from_git_clone_source(source: &str) -> Result<String> {
    let trimmed = source.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return Err(CrabError::Configuration {
            key: "cannot derive directory name from empty clone source".into(),
            origin: source.to_owned(),
        });
    }

    if let Ok(parsed) = url::Url::parse(trimmed)
        && let Some(name) =
            repo_name_from_path_segments(parsed.path_segments().into_iter().flatten())
    {
        return Ok(name);
    }

    let path_like = if let Some((left, right)) = trimmed.rsplit_once(':') {
        if left.contains('@') { right } else { trimmed }
    } else {
        trimmed
    };

    if let Some(name) = repo_name_from_path_segments(path_like.split(['/', '\\'])) {
        return Ok(name);
    }

    Err(CrabError::Configuration {
        key: "cannot derive directory name from URL".into(),
        origin: source.to_owned(),
    })
}

fn repo_name_from_path_segments<'a>(segments: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut parts: Vec<&str> = segments.into_iter().filter(|s| !s.is_empty()).collect();
    if parts.last().is_some_and(|s| *s == ".git") {
        parts.pop();
    }

    let raw_name = parts.last()?.trim_end_matches(".git");
    if raw_name.is_empty() || raw_name == "." || raw_name == ".." {
        return None;
    }

    Some(raw_name.to_owned())
}

/// Run a regular `git clone` for non-Crab repositories.
fn run_git_clone(parent: &Path, args: &CloneArgs, target: &Path) -> Result<()> {
    let mut cmd = Command::new("git");
    cmd.arg("clone");

    if let Some(ref branch) = args.branch {
        cmd.arg("--branch").arg(branch);
    }

    if let Some(depth) = args.depth {
        cmd.arg("--depth").arg(depth.to_string());
    }

    cmd.arg("--");
    cmd.arg(&args.url);
    cmd.arg(target);
    cmd.current_dir(parent);

    cmd.stdout(std::process::Stdio::inherit());
    cmd.stderr(std::process::Stdio::inherit());

    tracing::info!(url = %args.url, "running git clone");

    let status = cmd.status()?;
    if !status.success() {
        return Err(CrabError::Protocol(format!(
            "git clone exited with status {}",
            status.code().unwrap_or(-1),
        )));
    }

    Ok(())
}

/// Run `git clone` without materializing the worktree.
///
/// Uses `--config filter.crab.process=...` to inject the filter driver
/// into the new repo. Checkout is intentionally deferred until `.crab/`
/// config has been written so lazy clones do not accidentally hydrate
/// during their first worktree update.
fn run_git_clone_no_checkout(parent: &Path, args: &CloneArgs, target: &Path) -> Result<()> {
    run_git_clone_no_checkout_from(parent, args, target, std::ffi::OsStr::new(&args.url), false)
}

fn run_git_clone_no_checkout_from(
    parent: &Path,
    args: &CloneArgs,
    target: &Path,
    source: &std::ffi::OsStr,
    local: bool,
) -> Result<()> {
    let bin = crate::cmd::init::crab_binary_path();

    let mut cmd = Command::new("git");
    cmd.arg("clone");

    // Inject the filter driver config so the initial checkout uses crab.
    cmd.arg("--config")
        .arg(format!("filter.crab.process={bin} filter-process"));
    cmd.arg("--config")
        .arg(format!("filter.crab.clean={bin} filter-process"));
    cmd.arg("--config")
        .arg(format!("filter.crab.smudge={bin} filter-process"));
    cmd.arg("--config").arg("filter.crab.required=true");

    if let Some(ref branch) = args.branch {
        cmd.arg("--branch").arg(branch);
    }

    if let Some(depth) = args.depth {
        cmd.arg("--depth").arg(depth.to_string());
    }
    if local {
        cmd.arg("--local");
    }

    cmd.arg("--no-checkout");

    cmd.arg(source);
    cmd.arg(target);
    cmd.current_dir(parent);

    // Inherit stdout/stderr so the user sees git's progress output.
    cmd.stdout(std::process::Stdio::inherit());
    cmd.stderr(std::process::Stdio::inherit());

    tracing::info!(source = ?source, "running git clone");

    let status = cmd.status()?;
    if !status.success() {
        return Err(CrabError::Protocol(format!(
            "git clone exited with status {}",
            status.code().unwrap_or(-1),
        )));
    }

    Ok(())
}

/// Populate the worktree from HEAD after crab config is ready.
fn checkout_head(target: &Path, remote_url: &str, mode: OutputMode) -> Result<()> {
    scrub_git_pack_appledouble_files(target)?;

    // An unborn clone has nothing to check out. Other checkout failures must
    // stop before hydration can conceal a broken Git/filter operation.
    let head = Command::new("git")
        .args(["rev-parse", "--verify", "-q", "HEAD"])
        .current_dir(target)
        .output()?;
    if head.status.code() == Some(1) {
        return Ok(());
    }
    if !head.status.success() {
        return Err(CrabError::Protocol(format!(
            "failed to inspect cloned repository HEAD: {}",
            String::from_utf8_lossy(&head.stderr).trim()
        )));
    }

    // Git's branch-status chatter is not part of a clone JSON envelope.
    // Keep stderr diagnostics and the existing human-readable checkout output.
    let stdout = if mode.is_machine() {
        std::process::Stdio::null()
    } else {
        std::process::Stdio::inherit()
    };
    let checkout_status = Command::new("git")
        .args(["checkout", "HEAD"])
        .env(crate::core::config::CLONE_REMOTE_URL_ENV, remote_url)
        .current_dir(target)
        .stdout(stdout)
        .stderr(std::process::Stdio::inherit())
        .status()?;

    if !checkout_status.success() {
        // A fetched object database is not a completed clone when a required
        // filter leaves checkout incomplete. Stop before hydration or success.
        return Err(CrabError::Protocol(format!(
            "git checkout exited with status {}",
            checkout_status.code().unwrap_or(-1),
        )));
    }

    Ok(())
}

fn configure_lfs_for_checkout(target: &Path, skip_smudge: bool) -> Result<bool> {
    let head = Command::new("git")
        .args(["rev-parse", "--verify", "-q", "HEAD"])
        .current_dir(target)
        .output()?;
    if head.status.code() == Some(1) {
        return Ok(false);
    }
    if !head.status.success() {
        return Err(CrabError::Protocol(format!(
            "failed to inspect cloned repository HEAD: {}",
            String::from_utf8_lossy(&head.stderr).trim()
        )));
    }

    let output = Command::new("git")
        .args([
            "grep",
            "-I",
            "-q",
            "-e",
            "version https://git-lfs.github.com/spec/v1",
            "HEAD",
            "--",
            ".",
        ])
        .current_dir(target)
        .output()?;

    if output.status.code() == Some(1) {
        return Ok(false);
    }
    if !output.status.success() {
        return Err(CrabError::Protocol(format!(
            "failed to inspect cloned repository for Git LFS pointers: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }

    crate::cmd::lfs::install::run_lfs_install_in(
        target,
        crate::cmd::lfs::install::LfsInstallOptions {
            local: true,
            skip_smudge,
            ..crate::cmd::lfs::install::LfsInstallOptions::default()
        },
    )?;
    Ok(true)
}

fn scrub_git_pack_appledouble_files(target: &Path) -> Result<usize> {
    let pack_dir = target.join(".git").join("objects").join("pack");
    let entries = match std::fs::read_dir(&pack_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(CrabError::Io(e)),
    };

    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.starts_with("._") {
            continue;
        }

        // Git scans every `*.idx` in this directory. macOS AppleDouble
        // `._pack-*.idx` sidecars are metadata, not pack indexes, and make
        // checkout fail with "non-monotonic index" on external volumes.
        match std::fs::remove_file(&path) {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(CrabError::Io(e)),
        }
    }

    if removed > 0 {
        tracing::warn!(
            pack_dir = %pack_dir.display(),
            removed,
            "removed macOS AppleDouble sidecar files from Git pack directory"
        );
    }
    Ok(removed)
}

fn project_config_for_checkout(
    target: &Path,
) -> Result<Option<crate::core::project_config::ProjectConfig>> {
    // Only the cloned revision owns pre-checkout policy. Walking ancestors
    // when HEAD lacks this file can select an unrelated enclosing project.
    let output = Command::new("git")
        .args(["show", "HEAD:crab.toml"])
        .current_dir(target)
        .output()
        .map_err(CrabError::Io)?;

    if !output.status.success() {
        return Ok(None);
    }

    let content = String::from_utf8(output.stdout).map_err(|error| CrabError::Configuration {
        key: "crab.toml".to_owned(),
        origin: format!("committed config is not UTF-8: {error}"),
    })?;
    crate::core::project_config::ProjectConfig::parse(&content, "HEAD:crab.toml").map(Some)
}

/// Create the `.crab/` directory and its local settings file.
async fn setup_crab_config(target: &Path) -> Result<()> {
    let crab_dir = target.join(".crab");
    tokio::fs::create_dir_all(&crab_dir).await?;
    crate::cmd::init::ensure_crab_dir_excluded(target)?;

    let config_path = crab_dir.join("local.toml");
    if !config_path.exists() {
        tokio::fs::write(&config_path, b"# Crab local settings (not committed)\n").await?;
    }

    Ok(())
}

/// Set `checkout.lazy = true` in the local crab config.
fn configure_lazy_checkout(target: &Path) -> Result<()> {
    let config_path = target.join(".crab/local.toml");
    crate::cmd::config::run_config_set_at("checkout.lazy", "true", &config_path)
}

fn ensure_project_remote(target: &Path, url: &str) -> Result<()> {
    use crate::core::project_config::{CONFIG_FILE_NAME, ProjectConfig, RemoteConfig};

    let path = target.join(CONFIG_FILE_NAME);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => return ProjectConfig::load(&path).map(|_| ()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let config = ProjectConfig {
        version: 1,
        remote: RemoteConfig {
            url: url.to_owned(),
        },
        track: None,
        hydrate: None,
        mirror: None,
        replication: None,
        auth: None,
        prefetch: None,
        workflow: None,
    };
    let temporary = tempfile::NamedTempFile::new_in(target)?;
    ProjectConfig::write(temporary.path(), &config)?;
    temporary.as_file().sync_all()?;
    // A concurrently created project file must win without being overwritten.
    // Leave Git's index untouched; adopting this project policy is explicit.
    temporary
        .persist_noclobber(&path)
        .map_err(|error| error.error)?;
    Ok(())
}

/// Auto-hydrate the `always` prefetch profile after a clone.
///
/// Loads the `prefetch.profiles.always` entry from `crab.toml`. If the `always`
/// profile exists and `hydrate.auto_prefetch` is not `false` (default
/// is `true`), expands the profile's globs against the working tree
/// and hydrates matching pointer files.
///
/// Errors during auto-hydrate are logged as warnings and never
/// propagated — the clone itself already succeeded and the user can
/// always run `crab hydrate --profile=always` manually.
async fn auto_hydrate_always_profile(
    repo_root: &Path,
    mode: OutputMode,
    cancel: &CancellationToken,
) {
    let config = match crate::core::config::Config::resolve_for_repo(repo_root) {
        Ok(config) => config,
        Err(error) => {
            tracing::warn!(%error, "failed to load clone configuration, skipping auto-hydrate");
            return;
        }
    };

    if !config.hydrate.auto_prefetch {
        tracing::debug!("auto_prefetch disabled, skipping always-profile hydration");
        return;
    }

    let prefetch = match crate::hydrate::profile::load_prefetch(repo_root) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(error = %e, "failed to load prefetch config, skipping auto-hydrate");
            return;
        }
    };

    let always_globs = match prefetch.profiles.get("always") {
        Some(globs) if !globs.is_empty() => globs,
        Some(_) => {
            tracing::debug!("always profile has no patterns, skipping auto-hydrate");
            return;
        }
        None => {
            tracing::debug!("no always prefetch profile in crab.toml, skipping auto-hydrate");
            return;
        }
    };

    // Convert the profile's globs into pattern strings for the hydrate
    // command. The hydrate infrastructure already handles glob expansion
    // against the working tree.
    let patterns: Vec<String> = always_globs.iter().map(|g| g.glob().to_owned()).collect();

    tracing::info!(
        profile = "always",
        patterns = ?patterns,
        "auto-hydrating always prefetch profile"
    );

    if !mode.is_machine() {
        eprintln!("Auto-hydrating 'always' prefetch profile...");
    }

    let hydrate_args = crate::cmd::hydrate::HydrateArgs {
        patterns,
        include: vec![],
        exclude: vec![],
        all: false,
        mode: crate::core::output::OutputMode::Text,
        manifest: None,
        manifest_ref: None,
        profile: None,
        ignore_sparse: false,
        recover_from: None,
    };

    if let Err(e) =
        crate::cmd::hydrate::hydrate_worktree(repo_root, &hydrate_args, &config, cancel).await
    {
        tracing::warn!(
            error = %e,
            "auto-hydrate of always profile failed; clone succeeded, run \
             `crab hydrate --profile=always` to retry"
        );
        if !mode.is_machine() {
            eprintln!(
                "Warning: auto-hydrate of 'always' profile failed: {e}\n\
                 Run `crab hydrate --profile=always` to retry."
            );
        }
    } else {
        tracing::info!("auto-hydrate of always profile complete");
        if !mode.is_machine() {
            eprintln!("Auto-hydrate of 'always' profile complete.");
        }
    }
}

/// Resolve effective hydration behavior by merging CLI flags with `crab.toml` config.
///
/// Explicit CLI settings override the committed repository policy. With no
/// explicit setting, clone remains lazy unless `crab.toml` selects eager mode.
fn resolve_hydration_from_config(
    user_lazy: Option<bool>,
    user_include: &[String],
    project_config: Option<&crate::core::project_config::ProjectConfig>,
) -> crab_remote::config::CheckoutHydration {
    let repository = project_config
        .and_then(|config| config.hydrate.as_ref())
        .map(|hydrate| {
            let default = match hydrate.default {
                crate::core::project_config::HydrateMode::Lazy => {
                    crab_remote::config::HydrationMode::Lazy
                }
                crate::core::project_config::HydrateMode::Eager => {
                    crab_remote::config::HydrationMode::Eager
                }
            };
            crab_remote::config::RepositoryHydration::new(default, hydrate.auto_patterns.clone())
        });
    crab_remote::config::resolve_checkout_hydration(user_lazy, user_include, repository.as_ref())
}

const CLONE_POINTER_SUMMARY_SCAN_LIMIT: usize = 10_000;

struct CloneFileCounts {
    total: usize,
    pointers: Option<usize>,
}

/// Count total files and, for reasonably-sized worktrees, pointer files.
fn count_clone_files(target: &Path) -> CloneFileCounts {
    if let Some(files) = git_tracked_files(target) {
        let total = files.len();
        if total > CLONE_POINTER_SUMMARY_SCAN_LIMIT {
            return CloneFileCounts {
                total,
                pointers: None,
            };
        }
        let pointers = files.iter().filter(|p| is_clone_pointer(p)).count();
        return CloneFileCounts {
            total,
            pointers: Some(pointers),
        };
    }

    let mut total = 0usize;
    let mut pointers = 0usize;

    walk_clone_files_for_summary(target, &mut total, &mut pointers);
    CloneFileCounts {
        total,
        pointers: Some(pointers),
    }
}

fn walk_clone_files_for_summary(dir: &Path, total: &mut usize, pointers: &mut usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if name_str == ".git" || name_str == ".crab" {
            continue;
        }

        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            walk_clone_files_for_summary(&path, total, pointers);
        } else if ft.is_file() {
            *total += 1;
            if is_clone_pointer(&path) {
                *pointers += 1;
            }
        }
    }
}

fn is_clone_pointer(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if metadata.len() > crab_git::lfs_pointer::MAX_LFS_POINTER_SIZE as u64 {
        return false;
    }

    let Ok(content) = std::fs::read(path) else {
        return false;
    };
    !matches!(
        crab_git::pointer_detect::classify(&content),
        crab_git::pointer_detect::PointerKind::NotAPointer
    )
}

fn git_tracked_files(target: &Path) -> Option<Vec<PathBuf>> {
    let output = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(target)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(parse_nul_paths(target, &output.stdout))
}

fn parse_nul_paths(root: &Path, bytes: &[u8]) -> Vec<PathBuf> {
    bytes
        .split(|b| *b == 0)
        .filter(|raw| !raw.is_empty())
        .map(|raw| root.join(String::from_utf8_lossy(raw).as_ref()))
        .collect()
}

#[cfg(test)]
#[path = "clone_tests.rs"]
mod tests;
