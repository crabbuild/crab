//! `crab push [<remote>] [<refspec>...]` — native concurrent push that
//! bypasses git's serial remote helper protocol.
//!
//! Accepts either a Git remote name or a direct `crab://` URL, opens the
//! staging area, resolves refspecs, and drives the push pipeline directly.
//! Produces identical remote state to `git push` via the remote helper,
//! just faster for multi-file pushes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::Parser;
use rand::Rng as _;
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::audit::default_log_path;
use crate::core::error::{CrabError, Result};
use crate::core::output::{JsonlStream, OutputMode, emit_json};
use crate::git::push::{
    PushConfig, PushFailureStage, PushRejectReason, PushResult, RefPushOutcome,
    configure_active_active_push_coordinator, record_push_audit_event,
};
use crate::git::remote_helper::{AGENT_REBASE_FETCH_REF_FILTERING_ENV, PushSpec};
use crate::git::url::CrabUrl;

#[path = "push_stream.rs"]
mod stream;

const INTEGRATION_RETRY_BACKOFF_BASE: Duration = Duration::from_millis(250);
const INTEGRATION_RETRY_BACKOFF_CAP: Duration = Duration::from_secs(3);
const AGENT_INTEGRATION_LOCK_WAIT: Duration = Duration::from_secs(300);
const DEFAULT_AGENT_REBASE_RETRY_LIMIT: u32 = 256;

fn direct_ref_grants(repo_root: &Path) -> bool {
    // Enabling the grant changes remotely stored records. Never let a
    // global setting or an included file opt in unrelated repositories.
    gix_config::File::from_path_no_includes(
        repo_root.join(".git/config"),
        gix_config::Source::Local,
    )
    .is_ok_and(|git| matches!(git.boolean("crab.directRefGrants"), Some(Ok(true))))
}

/// Arguments for `crab push`.
#[derive(Debug, Clone, Parser)]
pub struct PushArgs {
    /// Git remote name or direct crab:// URL. Defaults to the Git push destination.
    pub remote: Option<String>,

    /// Refspecs to push (default: current branch).
    pub refspecs: Vec<String>,

    /// Read one full commit ID per line for an existing direct Git branch.
    #[arg(long, value_name="refs/heads/BRANCH", conflicts_with_all = [
        "refspecs", "force", "dry_run", "follow_tags", "json", "jsonl", "verbose",
        "no_incremental", "rebase_on_non_fast_forward", "upload_concurrency",
        "lock_wait_secs", "manifest_cas_retries"
    ])]
    pub stdin: Option<String>,

    /// Override the configured maximum concurrent xorb uploads.
    #[arg(long)]
    pub upload_concurrency: Option<usize>,

    /// Seconds to wait for contested push locks before failing.
    #[arg(long, value_name = "SECONDS")]
    pub lock_wait_secs: Option<u64>,

    /// Maximum manifest CAS retries before returning retryable stale-info.
    #[arg(long, value_name = "COUNT")]
    pub manifest_cas_retries: Option<u32>,

    /// Integrate the current branch and retry after non-fast-forward or lock contention.
    #[arg(long)]
    pub rebase_on_non_fast_forward: bool,

    /// Maximum integration retry attempts for --rebase-on-non-fast-forward.
    #[arg(long, default_value_t = DEFAULT_AGENT_REBASE_RETRY_LIMIT, requires = "rebase_on_non_fast_forward")]
    pub rebase_retry_limit: u32,

    /// Show what would be pushed without uploading.
    #[arg(long)]
    pub dry_run: bool,

    /// Bypass fast-forward checks.
    #[arg(long, short = 'f')]
    pub force: bool,

    /// Push annotated tags that point into the history being pushed.
    #[arg(long)]
    pub follow_tags: bool,

    /// Include transfer object counts in the live progress display.
    #[arg(long, short = 'v')]
    pub verbose: bool,

    /// Force full graph walk, bypassing incremental optimization.
    #[arg(long)]
    pub no_incremental: bool,

    /// Disable ANSI color in the progress display.
    #[arg(long)]
    pub no_color: bool,

    /// Structured JSON output (single envelope with terminal result).
    #[arg(long, conflicts_with = "jsonl")]
    pub json: bool,

    /// Streaming JSONL output (one event per line).
    #[arg(long, conflicts_with = "json")]
    pub jsonl: bool,
}

/// Summary payload for `--json` / `--jsonl` result events.
#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
pub struct PushSummaryPayload {
    /// Number of refs pushed.
    pub refs_pushed: u64,
    /// Per-ref outcomes.
    pub refs: Vec<PushRefOutcome>,
    /// Wall-clock duration of the operation in milliseconds.
    pub duration_ms: u64,
    /// Remote URL that was pushed to.
    pub remote_url: String,
    /// Command-layer integration retries consumed before this terminal result.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integration_retries: Option<u32>,
    /// Configured retry budget for agent integration mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integration_retry_limit: Option<u32>,
    /// Retried attempts grouped by stable push failure stage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integration_retry_stages: Option<BTreeMap<String, u32>>,
    /// Active-active operation id when the push is coordinator-backed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    /// Coordinator epoch that accepted the push.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coordinator_epoch: Option<u64>,
    /// Writer region used by active-active push ingress.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub writer_region: Option<String>,
    /// Coordinator transaction state for active-active push.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_state: Option<String>,
}

/// Serializable per-ref outcome for structured output.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct PushRefOutcome {
    /// Source refspec (e.g. `refs/heads/main`).
    pub src: String,
    /// Destination refspec.
    pub dst: String,
    /// `"ok"` or `"error"`.
    pub status: String,
    /// Error message when status is `"error"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Whether retrying can reasonably succeed without user edits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    /// Suggested delay before retrying, in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
}

struct PushAttemptFailure {
    repo_root: PathBuf,
    remote_name: String,
    remote_url: String,
    specs: Vec<PushSpec>,
    result: PushResult,
    elapsed: Duration,
    integration: Option<PushIntegrationSummary>,
    agent_integration_lock: bool,
}

struct RetryablePushContext<'a> {
    repo_root: &'a Path,
    remote_name: &'a str,
    remote_url: &'a str,
    repo_prefix: &'a str,
    integration: Option<PushIntegrationSummary>,
}

/// Named Git destination resolved for direct publication.
#[derive(Debug)]
pub struct PushTarget {
    pub(crate) remote: String,
    pub(crate) url: String,
    pub(crate) parsed_url: CrabUrl,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConfiguredRemote {
    name: String,
    url: String,
}

enum PushAttempt {
    Done(PushSummaryPayload),
    Failed(Box<PushAttemptFailure>),
}

#[derive(Clone)]
struct PushIntegrationSummary {
    retries: u32,
    retry_limit: u32,
    retry_stages: BTreeMap<String, u32>,
}

impl PushTarget {
    /// Pin a single unambiguous direct URL before loading project environment.
    /// Let Git resolve default destinations, push overrides and URL rewrites.
    pub fn direct(args: &PushArgs) -> Option<Self> {
        let name = args.remote.as_deref()?;
        if args.stdin.is_some()
            || name.is_empty()
            || name.starts_with('-')
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return None;
        }
        // Read the effective config once, including Git's includes and command
        // scope. Never expose unrelated remote URLs in a diagnostic.
        let pattern = format!(r"^(remote\.{name}\.(url|pushurl)$|url\.)");
        let output = Command::new("git")
            .args(["config", "--null", "--get-regexp", &pattern])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        Self::from_config(name, &output.stdout)
    }

    fn from_config(name: &str, config: &[u8]) -> Option<Self> {
        let record = std::str::from_utf8(config).ok()?.strip_suffix('\0')?;
        let (key, url) = record.split_once('\n')?;
        if key != format!("remote.{name}.url")
            || !url.starts_with("crab://")
            || url.chars().any(char::is_control)
        {
            return None;
        }
        Some(Self {
            remote: name.to_owned(),
            url: url.to_owned(),
            parsed_url: CrabUrl::parse(url).ok()?,
        })
    }

    /// Publish to the exact URL selected during dispatch.
    pub async fn run(self, args: &PushArgs, cancel: &CancellationToken) -> Result<()> {
        execute_push(args, cancel, true, None, None, Some(self))
            .await
            .map(|_| ())
    }
}

/// Entry point for `crab push`, following the existing subcommand pattern.
///
/// Resolves the remote, validates the URL, opens staging, resolves refspecs,
/// and runs the push pipeline. Updates push state on success.
pub async fn run_push(args: &PushArgs, cancel: &CancellationToken) -> Result<()> {
    if let Some(branch) = &args.stdin {
        return stream::run(args.remote.as_deref(), branch, cancel).await;
    }
    execute_push(args, cancel, true, None, None, None)
        .await
        .map(|_| ())
}

/// Run push without emitting its terminal result envelope.
pub(crate) async fn run_push_without_terminal_output(
    args: &PushArgs,
    cancel: &CancellationToken,
) -> Result<PushSummaryPayload> {
    execute_push(args, cancel, false, None, None, None).await
}

/// Run push for an explicit worktree without changing process-global cwd.
pub(crate) async fn run_push_without_terminal_output_in(
    repo_root: &Path,
    args: &PushArgs,
    cancel: &CancellationToken,
) -> Result<PushSummaryPayload> {
    execute_push(args, cancel, false, Some(repo_root), None, None).await
}

async fn execute_push(
    args: &PushArgs,
    cancel: &CancellationToken,
    emit_terminal: bool,
    repo_root: Option<&Path>,
    expected_refs: Option<&BTreeMap<String, Option<String>>>,
    mut selected: Option<PushTarget>,
) -> Result<PushSummaryPayload> {
    let mode = OutputMode::from_flags(args.json, args.jsonl);
    let mut retry_attempts = 0u32;
    let mut retry_stages = BTreeMap::new();

    loop {
        let target = match selected.take() {
            Some(target) => target,
            None => resolve_push_target(args.remote.as_deref())?,
        };
        match run_push_once(
            args,
            target,
            cancel,
            retry_attempts,
            &retry_stages,
            emit_terminal,
            repo_root,
            expected_refs,
        )
        .await?
        {
            PushAttempt::Done(summary) => return Ok(summary),
            PushAttempt::Failed(mut failure) => {
                if args.rebase_on_non_fast_forward
                    && retry_attempts < args.rebase_retry_limit
                    && let Some(branch) = rebase_retry_branch(&failure.specs, &failure.result)
                    && current_branch().as_deref() == Some(branch)
                {
                    let branch = branch.to_owned();
                    record_integration_retry_stage(&mut retry_stages, &failure.result);
                    retry_attempts += 1;
                    if !mode.is_machine() {
                        eprintln!(
                            "non-fast-forward; rebasing on {}/{} and retrying ({}/{})...",
                            failure.remote_name, branch, retry_attempts, args.rebase_retry_limit
                        );
                    }
                    rebase_for_integration(
                        &mut failure,
                        &branch,
                        retry_attempts,
                        mode,
                        emit_terminal,
                    )?;
                    tokio::time::sleep(integration_retry_delay(retry_attempts)).await;
                    continue;
                }
                if args.rebase_on_non_fast_forward
                    && retry_attempts < args.rebase_retry_limit
                    && let Some(branch) = lock_retry_branch(&failure.specs, &failure.result)
                    && current_branch().as_deref() == Some(branch)
                {
                    let branch = branch.to_owned();
                    record_integration_retry_stage(&mut retry_stages, &failure.result);
                    retry_attempts += 1;
                    if !mode.is_machine() {
                        let action = if failure.agent_integration_lock {
                            "waiting before retry"
                        } else {
                            "rebasing before retry"
                        };
                        eprintln!(
                            "push lock busy for {}; {action} ({}/{})...",
                            branch, retry_attempts, args.rebase_retry_limit
                        );
                    }
                    if !failure.agent_integration_lock {
                        rebase_for_integration(
                            &mut failure,
                            &branch,
                            retry_attempts,
                            mode,
                            emit_terminal,
                        )?;
                    }
                    tokio::time::sleep(integration_retry_delay(retry_attempts)).await;
                    continue;
                }
                if args.rebase_on_non_fast_forward
                    && retry_attempts < args.rebase_retry_limit
                    && let Some((branch, retry_after_secs)) =
                        transient_retry_branch(&failure.specs, &failure.result)
                    && current_branch().as_deref() == Some(branch)
                {
                    record_integration_retry_stage(&mut retry_stages, &failure.result);
                    retry_attempts += 1;
                    if !mode.is_machine() {
                        eprintln!(
                            "transient push failure for {}; retrying ({}/{})...",
                            branch, retry_attempts, args.rebase_retry_limit
                        );
                    }
                    let delay = integration_retry_delay(retry_attempts).max(
                        retry_after_secs
                            .map(Duration::from_secs)
                            .unwrap_or_default(),
                    );
                    tokio::time::sleep(delay).await;
                    continue;
                }

                if emit_terminal || mode == OutputMode::Text {
                    emit_push_failure(&failure, mode);
                }
                let source = push_failure_source(&failure.specs, &failure.result);
                return Err(CrabError::PushPartialOutcome {
                    outcomes: Box::new(failure.result),
                    source: Box::new(source),
                });
            }
        }
    }
}

fn push_failure_source(specs: &[PushSpec], result: &PushResult) -> CrabError {
    for spec in specs {
        let Some(outcome) = result.outcomes.get(&spec.dst) else {
            continue;
        };
        match outcome {
            RefPushOutcome::Ok => {}
            RefPushOutcome::Rejected(PushRejectReason::NonFastForward { have, want }) => {
                return CrabError::NonFastForward {
                    ref_name: spec.dst.clone(),
                    have: have.clone(),
                    want: want.clone(),
                };
            }
            RefPushOutcome::Rejected(PushRejectReason::StaleInfo) => {
                return CrabError::CasConflict {
                    path: spec.dst.clone(),
                    expected_etag: None,
                };
            }
            RefPushOutcome::Rejected(PushRejectReason::IntegrationFailed { command, message }) => {
                return CrabError::PushIntegrationFailed {
                    command: command.clone(),
                    message: message.clone(),
                };
            }
            RefPushOutcome::Rejected(PushRejectReason::NetworkTransient(message)) => {
                return CrabError::NetworkTransient(object_store::Error::Generic {
                    store: "push",
                    source: Box::new(std::io::Error::other(message.clone())),
                });
            }
            RefPushOutcome::Rejected(PushRejectReason::Throttled { retry_after_secs }) => {
                return CrabError::Throttled {
                    retry_after: retry_after_secs.map(std::time::Duration::from_secs),
                    source: None,
                };
            }
            RefPushOutcome::Rejected(PushRejectReason::LockContention {
                holder,
                ttl_remaining_secs,
            }) => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |duration| duration.as_secs());
                return CrabError::PushLockHeld {
                    ref_name: spec.dst.clone(),
                    holder: holder.clone(),
                    expires_at_unix: Some(now.saturating_add(*ttl_remaining_secs)),
                };
            }
            RefPushOutcome::Rejected(reason) => {
                return CrabError::Internal(reason.to_string());
            }
        }
    }
    CrabError::Internal("push failed without a per-ref failure outcome".to_owned())
}

/// Publish a prevalidated hook batch through the canonical capsule pipeline.
pub(crate) async fn run_push_prepared_refspecs(
    remote: Option<&str>,
    refspecs: &[String],
    expected_refs: Option<BTreeMap<String, Option<String>>>,
    cancel: &CancellationToken,
) -> Result<PushSummaryPayload> {
    let args = PushArgs {
        remote: remote.map(str::to_owned),
        refspecs: refspecs.to_vec(),
        stdin: None,
        upload_concurrency: None,
        lock_wait_secs: None,
        manifest_cas_retries: None,
        rebase_on_non_fast_forward: false,
        rebase_retry_limit: DEFAULT_AGENT_REBASE_RETRY_LIMIT,
        dry_run: false,
        force: false,
        follow_tags: false,
        verbose: false,
        no_incremental: false,
        no_color: true,
        // Hook and recovery callers own output; do not add a second display.
        json: true,
        jsonl: false,
    };
    execute_push(&args, cancel, false, None, expected_refs.as_ref(), None).await
}

async fn run_push_once(
    args: &PushArgs,
    target: PushTarget,
    cancel: &CancellationToken,
    integration_retries: u32,
    integration_retry_stages: &BTreeMap<String, u32>,
    emit_terminal: bool,
    explicit_repo_root: Option<&Path>,
    prepared_expected_refs: Option<&BTreeMap<String, Option<String>>>,
) -> Result<PushAttempt> {
    let start = Instant::now();
    let mode = OutputMode::from_flags(args.json, args.jsonl);

    // Discover the shared Crab state root. The current worktree root is
    // where the user's files are; the main worktree root owns `.crab/`.
    let explicit_context = explicit_repo_root
        .map(crate::git::worktree::WorktreeContext::resolve_from_path)
        .transpose()?;
    let repo_root = explicit_context
        .as_ref()
        .map_or_else(resolve_push_repo_root, |context| {
            Ok(context.main_worktree_root.clone())
        })?;

    let remote_name = target.remote;
    let remote_url = target.url;
    let parsed_url = target.parsed_url;
    debug!(remote = %remote_name, url = %remote_url, "resolved push target");
    debug!(
        bucket = %parsed_url.bucket,
        prefix = %parsed_url.repo_path,
        "parsed crab URL"
    );

    // Resolve config early — needed for both store construction and push config.
    let config = if explicit_context.is_some() {
        crate::core::config::Config::resolve_for_repo(&repo_root)?
    } else {
        crate::core::config::Config::resolve_local()?
    };

    // Resolve refspecs.
    let mut specs = resolve_push_specs(&args.refspecs, &remote_name, args.force)?;
    if specs.is_empty() {
        if mode == OutputMode::Text {
            println!("Everything up-to-date");
        }
        let integration =
            push_integration_summary(args, integration_retries, integration_retry_stages);
        let summary = PushSummaryPayload {
            refs_pushed: 0,
            refs: vec![],
            duration_ms: start.elapsed().as_millis() as u64,
            remote_url: remote_url.clone(),
            integration_retries: integration.as_ref().map(|summary| summary.retries),
            integration_retry_limit: integration.as_ref().map(|summary| summary.retry_limit),
            integration_retry_stages: integration
                .as_ref()
                .filter(|summary| !summary.retry_stages.is_empty())
                .map(|summary| summary.retry_stages.clone()),
            operation_id: None,
            coordinator_epoch: None,
            writer_region: None,
            commit_state: None,
        };
        if emit_terminal && mode != OutputMode::Text {
            match mode {
                OutputMode::Json => emit_json("push", "1.0", &summary)?,
                OutputMode::Jsonl => {
                    let mut stream = JsonlStream::new("push.event", "1.0", std::io::stdout());
                    stream.emit_result(&summary)?;
                }
                OutputMode::Text => unreachable!(),
            }
        }
        return Ok(PushAttempt::Done(summary));
    }

    let explicit_destinations = specs
        .iter()
        .map(|spec| spec.dst.clone())
        .collect::<BTreeSet<_>>();
    if args.follow_tags {
        specs.extend(collect_followtag_candidates(
            &specs,
            explicit_context
                .as_ref()
                .map(|context| context.per_worktree_git_dir.as_path()),
        )?);
    }

    info!(
        remote = %remote_name,
        specs = specs.len(),
        "starting push"
    );

    // Dry-run: print what would be pushed and return.
    if args.dry_run && !args.follow_tags {
        print_dry_run(&remote_name, &remote_url, &specs);
        let integration =
            push_integration_summary(args, integration_retries, integration_retry_stages);
        return Ok(PushAttempt::Done(PushSummaryPayload {
            refs_pushed: 0,
            refs: Vec::new(),
            duration_ms: start.elapsed().as_millis() as u64,
            remote_url,
            integration_retries: integration.as_ref().map(|summary| summary.retries),
            integration_retry_limit: integration.as_ref().map(|summary| summary.retry_limit),
            integration_retry_stages: integration
                .as_ref()
                .filter(|summary| !summary.retry_stages.is_empty())
                .map(|summary| summary.retry_stages.clone()),
            operation_id: None,
            coordinator_epoch: None,
            writer_region: None,
            commit_state: None,
        }));
    }

    let retryable = RetryablePushContext {
        repo_root: &repo_root,
        remote_name: &remote_name,
        remote_url: &remote_url,
        repo_prefix: &parsed_url.repo_path,
        integration: push_integration_summary(args, integration_retries, integration_retry_stages),
    };

    // Build push config from resolved Config + CLI overrides.
    let mut push_config = PushConfig::from_config(&config);
    push_config.direct_ref_grants = explicit_context.is_none() && direct_ref_grants(&repo_root);
    let progress_stream = (mode == OutputMode::Jsonl).then(|| {
        Arc::new(Mutex::new(JsonlStream::new(
            "push.event",
            "1.0",
            std::io::stdout(),
        )))
    });
    push_config.progress = Some(Arc::new(
        crate::git::progress::NativePushProgress::with_mode(
            !args.no_color && console::colors_enabled_stderr(),
            args.verbose,
            mode,
            progress_stream,
        ),
    ));
    if let Some(context) = &explicit_context {
        push_config.git_dir = Some(context.per_worktree_git_dir.clone());
    }
    apply_push_cli_overrides(args, &mut push_config);
    if let Some(expected) = prepared_expected_refs {
        push_config.expected_refs.clone_from(expected);
        push_config.atomic = true;
    }
    if let Err(error) = configure_active_active_push_coordinator(
        &config,
        Some(&remote_url),
        &parsed_url.repo_path,
        &mut push_config,
    )
    .await
    {
        return retryable.fail(
            error,
            PushFailureStage::StoreResolve,
            &specs,
            start.elapsed(),
        );
    }
    // Crab Auth reads with a fetch grant before obtaining the scoped upload
    // grant below. A direct push must pin the repository before reading its root.
    let protected = config.auth.provider == crate::core::config::AuthProvider::CrabAuth;
    let operation = if protected { "fetch" } else { "push" };
    let selection = async {
        let store =
            crate::auth::build_store(&config, parsed_url.clone(), operation, cancel).await?;
        let router = crate::storage::StoreLayout::new(store.clone(), parsed_url.repo_path.clone());
        let root = if !protected
            && !args.follow_tags
            && !args.dry_run
            && specs.len() == 1
            && !specs[0].src.is_empty()
            && push_config.active_active_replication.is_none()
        {
            crate::core::cdn::verify_qualification_target(
                store.as_storage(),
                router.repo_prefix(),
            )?;
            None
        } else {
            Some(
                crate::auth::open_repository_root(&store, router.repo_prefix(), &remote_url)
                    .await?,
            )
        };
        Ok((store, router, root))
    }
    .await;
    let (read_store, router, root) = match selection {
        Ok(stores) => stores,
        Err(error) => {
            return retryable.fail(
                error,
                PushFailureStage::StoreResolve,
                &specs,
                start.elapsed(),
            );
        }
    };
    let caching_store = match crab_cache_store::CachingStore::new(read_store.clone(), &config.cache)
    {
        Ok(cache) => Some(cache),
        Err(error) => {
            warn!(%error, "failed to build CachingStore, using origin only");
            None
        }
    };
    let repo_prefix = router.repo_prefix().to_owned();
    let capsule_layout = crab_storage::StoreLayout::with_global_prefix(
        read_store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let requested_refs = specs
        .iter()
        .map(|spec| spec.dst.clone())
        .collect::<BTreeSet<_>>();
    // Read-only previews retain stable captures. Publishers freshly revalidate
    // edited heads, so unrelated ref movement need not restart tag discovery.
    let capsule_view = if let Some(root) = root {
        let view = match (args.follow_tags, args.dry_run) {
            (true, false) => {
                crab_read::capsule_protocol::open_ref_view_from_root_for_push_discovery(
                    &capsule_layout,
                    root,
                )
                .await?
            }
            (true, true) => {
                crab_read::capsule_protocol::open_ref_view_from_root(&capsule_layout, root).await?
            }
            (false, true) => {
                crab_read::capsule_protocol::open_ref_view_from_root_for_refs(
                    &capsule_layout,
                    root,
                    &requested_refs,
                )
                .await?
            }
            (false, false) => {
                crab_read::capsule_protocol::open_ref_view_from_root_for_push(
                    &capsule_layout,
                    root,
                    &requested_refs,
                )
                .await?
            }
        };
        if args.follow_tags {
            retain_missing_follow_tags(&mut specs, &explicit_destinations, view.refs());
        }
        Some(view)
    } else {
        None
    };
    if args.dry_run {
        print_dry_run(&remote_name, &remote_url, &specs);
        let integration =
            push_integration_summary(args, integration_retries, integration_retry_stages);
        return Ok(PushAttempt::Done(PushSummaryPayload {
            refs_pushed: 0,
            refs: Vec::new(),
            duration_ms: start.elapsed().as_millis() as u64,
            remote_url,
            integration_retries: integration.as_ref().map(|summary| summary.retries),
            integration_retry_limit: integration.as_ref().map(|summary| summary.retry_limit),
            integration_retry_stages: integration
                .as_ref()
                .filter(|summary| !summary.retry_stages.is_empty())
                .map(|summary| summary.retry_stages.clone()),
            operation_id: None,
            coordinator_epoch: None,
            writer_region: None,
            commit_state: None,
        }));
    }
    let staging =
        crate::git::push_staging::PushStaging::open(repo_root.join(".crab").join("staging"))
            .await?;
    let (publish_store, publish_router) =
        if config.auth.provider == crate::core::config::AuthProvider::CrabAuth {
            let prepared = crate::git::protected_push::prepare_crab_auth_push(
                &config,
                &parsed_url,
                &specs,
                cancel,
            )
            .await?;
            push_config.atomic = true;
            push_config.protected_push = Some(prepared.session);
            let router = crate::storage::StoreLayout::new(
                prepared.store.clone(),
                router.repo_prefix().to_owned(),
            );
            (prepared.store, router)
        } else {
            (read_store.clone(), router.clone())
        };
    let result = match crate::git::capsule_push::run(
        &push_config,
        &specs,
        &publish_store,
        &publish_router,
        capsule_view,
        &config.transfer_hide_refs,
        staging.reader(),
        caching_store.as_ref(),
        None,
        cancel,
    )
    .await
    {
        Ok((result, _)) => result,
        Err(CrabError::NotFound { path })
            if path == capsule_layout.capsule_root_path().to_string() =>
        {
            return retryable.fail(
                CrabError::RepositoryNotInitialized {
                    url: remote_url.clone(),
                },
                PushFailureStage::StoreResolve,
                &specs,
                start.elapsed(),
            );
        }
        Err(error) => {
            let stage = push_error_failure_stage(&error);
            return retryable.fail(error, stage, &specs, start.elapsed());
        }
    };

    if result.all_ok() {
        if let Err(err) = record_push_audit_event(
            &repo_root.join(default_log_path()),
            Some(&remote_url),
            &repo_prefix,
            &specs,
            &result,
            Some(start.elapsed().as_millis() as u64),
        ) {
            warn!(%err, "failed to append push audit event");
        }
        let elapsed = start.elapsed();
        let integration =
            push_integration_summary(args, integration_retries, integration_retry_stages);

        let summary =
            build_push_summary(&specs, &result, &remote_url, elapsed, integration.as_ref());
        match mode {
            OutputMode::Text => {
                print_push_summary(&remote_name, &remote_url, &specs, &result, elapsed);
            }
            OutputMode::Json => {
                if emit_terminal {
                    emit_json("push", "1.0", &summary)?;
                }
            }
            OutputMode::Jsonl => {
                if emit_terminal {
                    JsonlStream::new("push.event", "1.0", std::io::stdout())
                        .emit_result(&summary)?;
                }
            }
        }
        return Ok(PushAttempt::Done(summary));
    }

    let elapsed = start.elapsed();
    if let Err(err) = record_push_audit_event(
        &repo_root.join(default_log_path()),
        Some(&remote_url),
        &repo_prefix,
        &specs,
        &result,
        Some(elapsed.as_millis() as u64),
    ) {
        warn!(%err, "failed to append push audit event");
    }
    Ok(PushAttempt::Failed(Box::new(PushAttemptFailure {
        repo_root,
        remote_name,
        remote_url,
        specs,
        result,
        elapsed,
        integration: push_integration_summary(args, integration_retries, integration_retry_stages),
        agent_integration_lock: false,
    })))
}

fn emit_push_failure(failure: &PushAttemptFailure, mode: OutputMode) {
    match mode {
        OutputMode::Text => {
            for (ref_name, outcome) in &failure.result.outcomes {
                if !matches!(outcome, RefPushOutcome::Ok) {
                    eprintln!("error: {ref_name}: {outcome}");
                }
            }
        }
        OutputMode::Json => {
            let summary = build_push_summary(
                &failure.specs,
                &failure.result,
                &failure.remote_url,
                failure.elapsed,
                failure.integration.as_ref(),
            );
            if let Err(error) = emit_json("push", "1.0", &summary) {
                eprintln!("could not emit failed push summary: {error}");
            }
        }
        OutputMode::Jsonl => {
            let summary = build_push_summary(
                &failure.specs,
                &failure.result,
                &failure.remote_url,
                failure.elapsed,
                failure.integration.as_ref(),
            );
            let mut stream = JsonlStream::new("push.event", "1.0", std::io::stdout());
            if let Err(error) = stream.emit_result(&summary) {
                eprintln!("could not emit failed push summary: {error}");
            }
        }
    }
}

fn record_integration_retry_stage(stages: &mut BTreeMap<String, u32>, result: &PushResult) {
    let stage = result
        .failure_stage
        .map(PushFailureStage::as_str)
        .unwrap_or("unattributed");
    let count = stages.entry(stage.to_owned()).or_default();
    *count = count.saturating_add(1);
}

fn push_integration_summary(
    args: &PushArgs,
    retries: u32,
    retry_stages: &BTreeMap<String, u32>,
) -> Option<PushIntegrationSummary> {
    args.rebase_on_non_fast_forward
        .then_some(PushIntegrationSummary {
            retries,
            retry_limit: args.rebase_retry_limit,
            retry_stages: retry_stages.clone(),
        })
}

fn current_head_push_branch(specs: &[PushSpec]) -> Option<&str> {
    let [spec] = specs else {
        return None;
    };
    let branch = spec.dst.strip_prefix("refs/heads/")?;
    let pushes_current_head = spec.src == "HEAD" || spec.src == spec.dst || spec.src == branch;
    if spec.force || !pushes_current_head {
        return None;
    }

    Some(branch)
}

fn rebase_retry_branch<'a>(specs: &'a [PushSpec], result: &PushResult) -> Option<&'a str> {
    let branch = current_head_push_branch(specs)?;
    let [spec] = specs else {
        return None;
    };
    let outcome = result.outcomes.get(&spec.dst)?;
    if !matches!(
        outcome,
        RefPushOutcome::Rejected(
            PushRejectReason::NonFastForward { .. } | PushRejectReason::StaleInfo
        )
    ) {
        return None;
    }

    Some(branch)
}

fn lock_retry_branch<'a>(specs: &'a [PushSpec], result: &PushResult) -> Option<&'a str> {
    let branch = current_head_push_branch(specs)?;
    let [spec] = specs else {
        return None;
    };
    let outcome = result.outcomes.get(&spec.dst)?;
    if !matches!(
        outcome,
        RefPushOutcome::Rejected(PushRejectReason::LockContention { .. })
    ) {
        return None;
    }

    Some(branch)
}

fn transient_retry_branch<'a>(
    specs: &'a [PushSpec],
    result: &PushResult,
) -> Option<(&'a str, Option<u64>)> {
    let branch = current_head_push_branch(specs)?;
    let [spec] = specs else {
        return None;
    };
    let reason = match result.outcomes.get(&spec.dst)? {
        RefPushOutcome::Rejected(
            reason @ (PushRejectReason::NetworkTransient(_) | PushRejectReason::Throttled { .. }),
        ) => reason,
        _ => return None,
    };

    Some((branch, reason.retry_after_secs()))
}

fn push_error_failure_stage(error: &CrabError) -> PushFailureStage {
    if matches!(
        PushRejectReason::from_error(error),
        PushRejectReason::CommitIndeterminate { .. }
    ) {
        PushFailureStage::RefCommit
    } else {
        PushFailureStage::Discovery
    }
}

fn push_result_from_retryable_error(
    specs: &[PushSpec],
    error: &CrabError,
    stage: PushFailureStage,
) -> Option<PushResult> {
    // Publication admission failures do not move a ref, so lock contention is
    // safe to report as a per-ref retryable outcome just like transport
    // failures. A visibility write that may have committed is also surfaced
    // per-ref, but as indeterminate, so the integration loop cannot retry it.
    let reason = PushRejectReason::from_error(error);
    matches!(
        &reason,
        PushRejectReason::NetworkTransient(_)
            | PushRejectReason::Throttled { .. }
            | PushRejectReason::LockContention { .. }
            | PushRejectReason::CommitIndeterminate { .. }
    )
    .then(|| push_result_from_reason(specs, reason).with_failure_stage(stage))
}

impl RetryablePushContext<'_> {
    fn fail(
        &self,
        error: CrabError,
        stage: PushFailureStage,
        specs: &[PushSpec],
        elapsed: Duration,
    ) -> Result<PushAttempt> {
        // A batched push can fail after earlier batches committed. Report those
        // refs as published instead of rejecting the whole refspec list.
        let result = match error {
            CrabError::PushPartialOutcome { outcomes, .. } => (*outcomes).with_failure_stage(stage),
            error => match push_result_from_retryable_error(specs, &error, stage) {
                Some(result) => result,
                None => return Err(error),
            },
        };
        if let Err(err) = record_push_audit_event(
            &self.repo_root.join(default_log_path()),
            Some(self.remote_url),
            self.repo_prefix,
            specs,
            &result,
            Some(elapsed.as_millis() as u64),
        ) {
            warn!(%err, "failed to append push audit event");
        }
        Ok(PushAttempt::Failed(Box::new(PushAttemptFailure {
            repo_root: self.repo_root.to_owned(),
            remote_name: self.remote_name.to_owned(),
            remote_url: self.remote_url.to_owned(),
            specs: specs.to_vec(),
            result,
            elapsed,
            integration: self.integration.clone(),
            agent_integration_lock: false,
        })))
    }
}

fn collect_followtag_candidates(
    explicit_specs: &[PushSpec],
    git_dir_override: Option<&Path>,
) -> Result<Vec<PushSpec>> {
    // HEAD belongs to the selected worktree; objects and shared tag refs belong
    // to its common directory. Keeping both avoids following the main checkout.
    let (git_dir, common_git_dir) = if let Some(git_dir) = git_dir_override {
        (
            git_dir.to_owned(),
            crate::git::discover::resolve_common_dir(git_dir),
        )
    } else if (std::env::var_os("GIT_DIR").is_none() || std::env::var_os("GIT_WORK_TREE").is_some())
        && let Ok(context) = crate::git::worktree::WorktreeContext::resolve()
    {
        (context.per_worktree_git_dir, context.common_git_dir)
    } else {
        let git_dir = crate::git::discover::discover_git_dir()?;
        let common = crate::git::discover::resolve_common_dir(&git_dir);
        (git_dir, common)
    };
    let source_names = explicit_specs
        .iter()
        .filter(|spec| !spec.src.is_empty())
        .map(|spec| spec.src.as_str())
        .collect::<Vec<_>>();
    let resolved = crab_git::ref_resolve::resolve_refs_batch_at(&git_dir, &source_names)?;
    let direct_tips = explicit_specs
        .iter()
        .filter_map(|spec| {
            resolved
                .get(&spec.src)
                .map(|oid| (spec.src.clone(), oid.clone()))
        })
        .collect::<BTreeMap<_, _>>();
    if direct_tips.is_empty() {
        return Ok(Vec::new());
    }
    let peeled = crab_git::tag::peeled_revision_targets_at(&common_git_dir, &direct_tips)?;
    let mut reachable = std::collections::HashSet::new();
    let mut walked = std::collections::HashSet::new();
    for (name, direct_oid) in &direct_tips {
        let tip = peeled.get(name).unwrap_or(direct_oid);
        if walked.insert(tip) {
            reachable.extend(
                crate::git::incremental_walk::collect_entries_from_walk(&common_git_dir, tip)?
                    .into_iter()
                    .map(|entry| entry.oid),
            );
        }
    }
    Ok(
        crab_git::tag::annotated_tag_refs_strict_at(&common_git_dir)?
            .into_iter()
            .filter(|tag| {
                reachable.contains(&tag.peeled_commit)
                    && !explicit_specs.iter().any(|spec| spec.dst == tag.name)
            })
            .map(|tag| PushSpec {
                force: false,
                src: tag.name.clone(),
                dst: tag.name,
            })
            .collect(),
    )
}

fn retain_missing_follow_tags(
    specs: &mut Vec<PushSpec>,
    explicit_destinations: &BTreeSet<String>,
    remote_refs: &BTreeMap<String, String>,
) {
    specs.retain(|spec| {
        explicit_destinations.contains(&spec.dst) || !remote_refs.contains_key(&spec.dst)
    });
}

fn push_result_from_reason(specs: &[PushSpec], reason: PushRejectReason) -> PushResult {
    let outcomes = specs
        .iter()
        .map(|spec| (spec.dst.clone(), RefPushOutcome::Rejected(reason.clone())))
        .collect();
    PushResult::new(outcomes)
}

fn integration_retry_delay(attempt: u32) -> Duration {
    let exponent = attempt.saturating_sub(1);
    let shift = 1u32.checked_shl(exponent).unwrap_or(u32::MAX);
    let bound = INTEGRATION_RETRY_BACKOFF_BASE
        .saturating_mul(shift)
        .min(INTEGRATION_RETRY_BACKOFF_CAP);
    let bound_nanos = u64::try_from(bound.as_nanos()).unwrap_or(u64::MAX);
    if bound_nanos == 0 {
        return Duration::ZERO;
    }
    Duration::from_nanos(rand::rng().random_range(1..=bound_nanos))
}

fn apply_push_cli_overrides(args: &PushArgs, push_config: &mut PushConfig) {
    push_config.force_full_graph = args.no_incremental;
    if let Some(upload_concurrency) = args.upload_concurrency {
        push_config.upload_concurrency = effective_push_upload_concurrency(upload_concurrency);
    }
    if let Some(lock_wait_secs) = args.lock_wait_secs {
        push_config.lock_wait = Duration::from_secs(lock_wait_secs);
    } else if args.rebase_on_non_fast_forward && push_config.lock_wait.is_zero() {
        // Agent integration mode expects many clients to lose the first lock
        // race. Wait inside the push pipeline before retrying the whole command.
        push_config.lock_wait = AGENT_INTEGRATION_LOCK_WAIT;
    }
    if let Some(manifest_cas_retries) = args.manifest_cas_retries {
        push_config.max_cas_retries = manifest_cas_retries;
    }
}

fn effective_push_upload_concurrency(upload_concurrency: usize) -> usize {
    upload_concurrency.max(1)
}

fn run_git_pull_rebase(
    repo_root: &Path,
    remote: &str,
    branch: &str,
) -> std::result::Result<(), String> {
    let output = Command::new("git")
        .args(["pull", "--rebase", "--autostash", remote, branch])
        .current_dir(repo_root)
        .env(AGENT_REBASE_FETCH_REF_FILTERING_ENV, "1")
        .output()
        .map_err(|e| format!("failed to spawn git pull --rebase: {e}"))?;

    if output.status.success() {
        return Ok(());
    }

    Err(git_command_diagnostics(&output.stdout, &output.stderr))
}

fn rebase_for_integration(
    failure: &mut PushAttemptFailure,
    branch: &str,
    retries: u32,
    mode: OutputMode,
    emit_terminal: bool,
) -> Result<()> {
    if let Err(message) = run_git_pull_rebase(&failure.repo_root, &failure.remote_name, branch) {
        let command = integration_command(&failure.remote_name, branch);
        mark_integration_failed(failure, command.clone(), message.clone(), retries);
        if emit_terminal || mode == OutputMode::Text {
            emit_push_failure(failure, mode);
        }
        return Err(CrabError::PushIntegrationFailed { command, message });
    }

    Ok(())
}

fn mark_integration_failed(
    failure: &mut PushAttemptFailure,
    command: String,
    message: String,
    retries: u32,
) {
    let Some(spec) = failure.specs.first() else {
        return;
    };
    failure.result.outcomes.insert(
        spec.dst.clone(),
        RefPushOutcome::Rejected(PushRejectReason::IntegrationFailed { command, message }),
    );
    if let Some(integration) = failure.integration.as_mut() {
        integration.retries = retries;
    }
}

fn integration_command(remote: &str, branch: &str) -> String {
    format!("git pull --rebase --autostash {remote} {branch}")
}

fn git_command_diagnostics(stdout: &[u8], stderr: &[u8]) -> String {
    let stdout = String::from_utf8_lossy(stdout);
    let stderr = String::from_utf8_lossy(stderr);
    let stdout = stdout.trim();
    let stderr = stderr.trim();
    let mut parts = Vec::new();
    if !stderr.is_empty() {
        parts.push(stderr);
    }
    if !stdout.is_empty() {
        parts.push(stdout);
    }
    if parts.is_empty() {
        "no diagnostic output".to_owned()
    } else {
        parts.join("\n")
    }
}

fn resolve_push_repo_root() -> Result<PathBuf> {
    if let Ok(ctx) = crate::git::worktree::WorktreeContext::resolve() {
        return Ok(ctx.main_worktree_root);
    }

    crate::git::discover::resolve_main_worktree_root()
        .ok_or_else(|| CrabError::Internal("could not resolve main worktree root".into()))
}

/// Build a structured push summary from the result and specs.
fn build_push_summary(
    specs: &[PushSpec],
    result: &PushResult,
    remote_url: &str,
    elapsed: std::time::Duration,
    integration: Option<&PushIntegrationSummary>,
) -> PushSummaryPayload {
    let refs: Vec<PushRefOutcome> = specs
        .iter()
        .map(|spec| {
            let outcome = result.outcomes.get(&spec.dst);
            let (status, error, retryable, retry_after_secs) = match outcome {
                Some(crate::git::push::RefPushOutcome::Ok) | None => {
                    ("ok".to_owned(), None, None, None)
                }
                Some(crate::git::push::RefPushOutcome::Rejected(reason)) => {
                    // Structured reject reasons expose a stable tag
                    // first; the human-readable detail is still
                    // available via the reason's Display impl and lands
                    // in `error` for the JSON envelope.
                    (
                        reason.protocol_tag().to_owned(),
                        Some(reason.to_string()),
                        Some(reason.is_retryable()),
                        reason.retry_after_secs(),
                    )
                }
            };
            PushRefOutcome {
                src: spec.src.clone(),
                dst: spec.dst.clone(),
                status,
                error,
                retryable,
                retry_after_secs,
            }
        })
        .collect();

    let refs_pushed = refs.iter().filter(|r| r.status == "ok").count() as u64;

    PushSummaryPayload {
        refs_pushed,
        refs,
        duration_ms: elapsed.as_millis() as u64,
        remote_url: remote_url.to_owned(),
        integration_retries: integration.map(|summary| summary.retries),
        integration_retry_limit: integration.map(|summary| summary.retry_limit),
        integration_retry_stages: integration
            .filter(|summary| !summary.retry_stages.is_empty())
            .map(|summary| summary.retry_stages.clone()),
        operation_id: result
            .active_active_commit
            .as_ref()
            .map(|commit| commit.operation_id.clone()),
        coordinator_epoch: result
            .active_active_commit
            .as_ref()
            .map(|commit| commit.coordinator_epoch),
        writer_region: result
            .active_active_commit
            .as_ref()
            .map(|commit| commit.writer_region.clone()),
        commit_state: result
            .active_active_commit
            .as_ref()
            .map(|commit| commit.commit_state_name().to_owned()),
    }
}

/// Resolve the remote name from the user argument or Git configuration.
///
/// When no remote is specified, a Crab-compatible upstream is preferred,
/// followed by a remote named `crab` or the only other Crab-compatible
/// remote. Non-Crab upstream/origin fallback is retained so the final target
/// validation can provide the existing actionable error.
pub(crate) fn resolve_remote_name(explicit: Option<&str>) -> Result<String> {
    if let Some(name) = explicit {
        return Ok(name.to_owned());
    }

    let branch_remote =
        current_branch().and_then(|branch| git_config_value(&format!("branch.{branch}.remote")));
    let configured_remotes = configured_git_remotes();
    if let Some(remote) = select_default_crab_remote(branch_remote.as_deref(), &configured_remotes)?
    {
        return Ok(remote);
    }

    Ok(branch_remote.unwrap_or_else(|| "origin".to_owned()))
}

/// Resolve and validate the target used by a higher-level command before it
/// performs local mutations such as staging or committing.
pub(crate) fn resolve_push_remote(explicit: Option<&str>) -> Result<String> {
    Ok(resolve_push_target(explicit)?.remote)
}

fn configured_git_remotes() -> Vec<ConfiguredRemote> {
    let output = match Command::new("git")
        .args(["remote"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return Vec::new(),
    };

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let name = line.trim();
            if name.is_empty() {
                return None;
            }
            let url = git_config_value(&format!("remote.{name}.url"))?;
            Some(ConfiguredRemote {
                name: name.to_owned(),
                url,
            })
        })
        .collect()
}

fn select_default_crab_remote(
    branch_remote: Option<&str>,
    configured_remotes: &[ConfiguredRemote],
) -> Result<Option<String>> {
    let crab_remotes: Vec<&ConfiguredRemote> = configured_remotes
        .iter()
        .filter(|remote| remote.url.starts_with("crab://"))
        .collect();

    if let Some(branch_remote) = branch_remote
        && crab_remotes
            .iter()
            .any(|remote| remote.name == branch_remote)
    {
        return Ok(Some(branch_remote.to_owned()));
    }

    if let Some(remote) = crab_remotes.iter().find(|remote| remote.name == "crab") {
        return Ok(Some(remote.name.clone()));
    }

    match crab_remotes.as_slice() {
        [] => Ok(None),
        [remote] => Ok(Some(remote.name.clone())),
        _ => {
            let names = crab_remotes
                .iter()
                .map(|remote| format!("'{}'", remote.name))
                .collect::<Vec<_>>()
                .join(", ");
            Err(CrabError::Configuration {
                key: format!(
                    "multiple Crab remotes detected ({names}); choose one with `--remote <name>`"
                ),
                origin: "git remotes".into(),
            })
        }
    }
}

pub(crate) fn resolve_push_target(explicit: Option<&str>) -> Result<PushTarget> {
    let remote = resolve_remote_name(explicit)?;
    if remote.contains("://") {
        let parsed_url = CrabUrl::parse(&remote)?;
        return Ok(PushTarget {
            url: remote.clone(),
            remote,
            parsed_url,
        });
    }

    let url = git_config_value(&format!("remote.{remote}.url")).ok_or_else(|| {
        CrabError::Configuration {
            key: format!("remote.{remote}.url"),
            origin: "git config".into(),
        }
    })?;
    if !url.starts_with("crab://") {
        return Err(CrabError::Configuration {
            key: format!(
                "remote '{remote}' is not a crab remote (url: {url}). Use 'git push' instead."
            ),
            origin: url,
        });
    }
    let parsed_url = CrabUrl::parse(&url)?;
    Ok(PushTarget {
        remote,
        url,
        parsed_url,
    })
}

/// Resolve push refspecs from user arguments or git config defaults.
///
/// When no refspecs are given, pushes the current branch to its upstream
/// tracking ref (from `git config branch.<name>.merge`).
fn resolve_push_specs(refspecs: &[String], remote: &str, force: bool) -> Result<Vec<PushSpec>> {
    if !refspecs.is_empty() {
        return refspecs.iter().map(|rs| parse_refspec(rs, force)).collect();
    }

    // Default: current branch → upstream tracking ref.
    let branch = current_branch().ok_or_else(|| CrabError::Configuration {
        key: "cannot determine current branch (detached HEAD?)".into(),
        origin: "git symbolic-ref HEAD".into(),
    })?;

    // Try to get the upstream merge ref (e.g. refs/heads/main).
    let dst = git_config_value(&format!("branch.{branch}.merge"))
        .unwrap_or_else(|| format!("refs/heads/{branch}"));

    let src = format!("refs/heads/{branch}");

    debug!(src = %src, dst = %dst, remote = %remote, "resolved default refspec");

    let spec = PushSpec { force, src, dst };
    validate_push_spec(&spec)?;
    Ok(vec![spec])
}

/// Parse a single refspec string into a `PushSpec`.
///
/// Supports `+src:dst` (force), `src:dst`, and bare `src` (dst = src).
fn parse_refspec(spec: &str, global_force: bool) -> Result<PushSpec> {
    let (force, rest) = if let Some(stripped) = spec.strip_prefix('+') {
        (true, stripped)
    } else {
        (global_force, spec)
    };

    let (src, dst) = if let Some((s, d)) = rest.split_once(':') {
        (s.to_owned(), d.to_owned())
    } else {
        let full_ref = if rest.starts_with("refs/") {
            rest.to_owned()
        } else {
            format!("refs/heads/{rest}")
        };
        (full_ref.clone(), full_ref)
    };

    let spec = PushSpec { force, src, dst };
    validate_push_spec(&spec)?;
    Ok(spec)
}

fn validate_push_spec(spec: &PushSpec) -> Result<()> {
    if spec.dst.is_empty() {
        return Err(CrabError::Configuration {
            key: "push refspec".into(),
            origin: "empty destination ref".into(),
        });
    }
    validate_refspec_name("destination", &spec.dst)?;
    if !spec.src.is_empty() {
        validate_refspec_name("source", &spec.src)?;
    }
    Ok(())
}

fn validate_refspec_name(position: &str, name: &str) -> Result<()> {
    crate::git::refname::validate_push_refname(name).map_err(|_| CrabError::Configuration {
        key: format!("invalid {position} ref name"),
        origin: name.to_owned(),
    })?;
    Ok(())
}

/// Get the current branch name (short form, e.g. "main").
///
/// On `--features gix-facade`, resolves through `gix::Repository::head_ref()`.
/// Default builds shell out to `git symbolic-ref HEAD`.
pub(super) fn current_branch() -> Option<String> {
    #[cfg(feature = "gix-facade")]
    {
        let repo = crate::git::facade::open().ok()?;
        crate::git::facade::current_branch_name(&repo)
            .ok()
            .flatten()
    }

    #[cfg(not(feature = "gix-facade"))]
    {
        let output = Command::new("git")
            .args(["symbolic-ref", "HEAD"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()?;

        if !output.status.success() {
            return None;
        }

        let full_ref = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        // Strip refs/heads/ prefix to get the short branch name.
        full_ref
            .strip_prefix("refs/heads/")
            .map(ToOwned::to_owned)
            .or(Some(full_ref))
            .filter(|s| !s.is_empty())
    }
}

/// Read a single git config value.
///
/// On `--features gix-config`, reads go through [`GixConfigResolver`].
/// Default builds shell out to `git config <key>`.
pub(crate) fn git_config_value(key: &str) -> Option<String> {
    #[cfg(feature = "gix-config")]
    {
        let git_dir = crate::git::discover::discover_git_dir().ok()?;
        let resolver = crate::core::config_resolver::GixConfigResolver::open(&git_dir).ok()?;
        resolver.string(key)
    }

    #[cfg(not(feature = "gix-config"))]
    {
        let output = Command::new("git")
            .args(["config", key])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()?;

        if !output.status.success() {
            return None;
        }

        let value = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if value.is_empty() { None } else { Some(value) }
    }
}

/// Print dry-run summary showing what would be pushed.
fn print_dry_run(remote: &str, url: &str, specs: &[PushSpec]) {
    println!("Would push to {remote} ({url}):");
    for spec in specs {
        if spec.src.is_empty() {
            println!("  (delete) {}", spec.dst);
        } else {
            let force_marker = if spec.force { " (force)" } else { "" };
            println!("  {} → {}{}", spec.src, spec.dst, force_marker);
        }
    }
}

/// Print the final push summary to stdout.
fn print_push_summary(
    _remote: &str,
    url: &str,
    specs: &[PushSpec],
    _result: &PushResult,
    elapsed: std::time::Duration,
) {
    println!("\nTo {url}");
    for spec in specs {
        if spec.src.is_empty() {
            println!("   (deleted) {}", spec.dst);
        } else {
            println!("   {} → {}", spec.src, spec.dst);
        }
    }
    println!(
        "   {} ref(s) pushed in {:.1}s",
        specs.len(),
        elapsed.as_secs_f64()
    );
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "push_tests.rs"]
mod tests;

#[cfg(test)]
#[expect(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
#[path = "push_followtag_tests.rs"]
mod followtag_tests;
