//! Git remote helper protocol loop for `crab://` URLs.
//!
//! Implements the line-framed stdin/stdout protocol that Git uses to
//! communicate with remote helpers. Commands are read line-by-line,
//! batched until a blank line, then dispatched.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::io::Stderr;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tracing::{Instrument, warn};

use crate::audit::default_log_path;
use crate::core::cdn::{
    qualification_target, verify_qualification_cache, verify_qualification_read,
    verify_qualification_target,
};
use crate::core::error::{CrabError, Result};
use crate::core::metrics::{Metrics, MetricsSummary, persist_metrics_delta};
use crate::core::output::{JsonlStream, OutputMode};
#[cfg(test)]
use crate::git::fetch::{CommitGraphProvider, PackInfo, PackStore};
use crate::git::push::{
    PushConfig, PushRejectReason, PushResult, RefPushOutcome,
    configure_active_active_push_coordinator, duplicate_destination_result,
    record_push_audit_event,
};
use crate::git::push_staging::PushStaging;
use crate::replication::fetch::{
    primary_store_for_batch, read_store_for_batch_with_selector, select_fetch_replica,
};
use crate::storage::StoreLayout;
use crab_metadata::commit_graph::CommitGraphTraversal;
#[cfg(test)]
use crab_metadata::manifests::{PackEntry, PackList, PackManifestEntry};

pub(crate) const AGENT_REBASE_FETCH_REF_FILTERING_ENV: &str =
    "CRAB_INTERNAL_AGENT_FETCH_REF_FILTERING";

#[derive(Debug, Serialize)]
struct PushResultEventPayload {
    refs: Vec<PushResultRefPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    coordinator_epoch: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    writer_region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit_state: Option<String>,
}

#[derive(Debug, Serialize)]
struct PushResultRefPayload {
    dst: String,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// A ref entry returned by the object store: a SHA and its ref name.
///
/// `peeled` carries the final target-object SHA for annotated tags so the
/// `list` response can emit the `{peeled} {ref}^{{}}\n` line git
/// expects for tag disambiguation. Non-tag refs and lightweight tags
/// leave it `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefEntry {
    pub sha: String,
    pub ref_name: String,
    pub peeled: Option<String>,
}

/// Output of the `list` command: concrete refs plus an optional HEAD symref.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListOutput {
    /// Concrete refs (e.g. `refs/heads/main` → SHA).
    pub refs: Vec<RefEntry>,
    /// If HEAD is a symref, the target (e.g. `refs/heads/main`).
    pub head_symref: Option<String>,
}

/// Parse a HEAD object body to extract the symref target.
///
/// Expected format: `ref: refs/heads/{name}\n`. Returns the full
/// target ref path (e.g. `refs/heads/main`).
///
/// # Errors
///
/// Returns [`CrabError::Protocol`] if the body doesn't match the
/// expected symref format.
pub fn parse_head_symref(body: &[u8]) -> Result<String> {
    let text = std::str::from_utf8(body)
        .map_err(|_| CrabError::Protocol("HEAD object body is not valid UTF-8".into()))?;

    let trimmed = text.strip_suffix('\n').unwrap_or(text);

    let target = trimmed.strip_prefix("ref: ").ok_or_else(|| {
        CrabError::Protocol(format!(
            "HEAD object body does not start with 'ref: ': {trimmed:?}"
        ))
    })?;

    if !target.starts_with("refs/") {
        return Err(CrabError::Protocol(format!(
            "HEAD symref target is not under refs/: {target:?}"
        )));
    }

    Ok(target.to_owned())
}

/// Format a [`ListOutput`] into the git remote helper `list` response.
///
/// Each concrete ref is emitted as `{sha} {ref_name}\n`. Annotated tags
/// carrying a `peeled` target additionally emit `{peeled} {ref}^{{}}\n`
/// immediately after so clients can resolve the tag's target without a
/// second round trip. A HEAD symref whose target occurs in the concrete refs
/// is emitted first as `@{target} HEAD\n`. The response ends with a blank line.
pub fn format_list_output(output: &ListOutput) -> String {
    use std::fmt::Write;
    let mut buf = String::new();
    // Git's helper-list parser leaves an unresolved symref with a null OID.
    // Only protocol v2 can represent unborn HEAD without inventing an object.
    if let Some(target) = &output.head_symref
        && output.refs.iter().any(|entry| &entry.ref_name == target)
    {
        let _ = writeln!(buf, "@{target} HEAD");
    }
    for entry in &output.refs {
        let _ = writeln!(buf, "{} {}", entry.sha, entry.ref_name);
        if let Some(peeled) = &entry.peeled {
            let _ = writeln!(buf, "{} {}^{{}}", peeled, entry.ref_name);
        }
    }
    buf.push('\n');
    buf
}

/// Apply `list for-push` filtering to a [`ListOutput`].
///
/// When `for_push` is true, omits the HEAD symref and annotated-tag peeled
/// targets because neither is an addressable push destination. Concrete refs
/// are preserved in both cases.
pub fn filter_list_for_push(mut output: ListOutput, for_push: bool) -> ListOutput {
    if for_push {
        output.head_symref = None;
        for entry in &mut output.refs {
            entry.peeled = None;
        }
    }
    output
}

/// Format a [`PushResult`] into the git remote helper push response.
///
/// Each spec's destination ref is looked up in the result's outcomes map.
/// Refs are emitted in the order of the original `specs` slice (important
/// for git). Missing outcomes are treated as errors. The response is
/// terminated by a blank line.
pub fn format_push_response(result: &PushResult, specs: &[PushSpec]) -> String {
    use std::fmt::Write;
    let mut buf = String::new();
    for spec in specs {
        match result.outcomes.get(&spec.dst) {
            Some(RefPushOutcome::Ok) => {
                let _ = writeln!(buf, "ok {}", spec.dst);
            }
            Some(RefPushOutcome::Rejected(reason)) => {
                // Structured reason: emit the stable protocol tag first
                // so scripts can parse reliably, followed by human
                // detail on the same line. Git's receive-pack uses the
                // same convention (e.g. `error refs/heads/main
                // non-fast-forward`).
                let detail = one_line_protocol_text(&reason.to_string());
                let _ = writeln!(
                    buf,
                    "error {} {} ({})",
                    spec.dst,
                    reason.protocol_tag(),
                    detail
                );
            }
            None => {
                let _ = writeln!(buf, "error {} missing outcome", spec.dst);
            }
        }
    }
    buf.push('\n');
    buf
}

fn one_line_protocol_text(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut previous_was_separator = false;
    for character in value.chars() {
        if character.is_control() {
            if !previous_was_separator && !output.is_empty() {
                output.push(' ');
            }
            previous_was_separator = true;
        } else {
            output.push(character);
            previous_was_separator = character.is_whitespace();
        }
    }
    output.trim().to_owned()
}

/// Abstraction over stdin/stdout for testing.
///
/// Splits into a reader/writer pair so the protocol loop can read and
/// write concurrently without borrow conflicts.
pub trait StdIo {
    type Reader: tokio::io::AsyncBufRead + Unpin;
    type Writer: tokio::io::AsyncWrite + Unpin;

    fn split(self) -> (Self::Reader, Self::Writer);
}

/// A single fetch entry from a `fetch` command batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchEntry {
    pub sha: String,
    pub ref_name: String,
}

/// A single push refspec from a `push` command batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushSpec {
    pub force: bool,
    pub src: String,
    pub dst: String,
}

/// Partial-clone filter values retained for the legacy helper API.
///
/// Protocol-v2 clients send this value inside the upload-pack request. The
/// legacy batched `fetch` path does not receive this option for a v2 fetch;
/// it remains for callers that exercise the released helper API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterSpec {
    /// `blob:none` — exclude all blob objects.
    BlobNone,
}

impl fmt::Display for FilterSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BlobNone => write!(f, "blob:none"),
        }
    }
}

/// Fetch constraints passed to the pack download pipeline.
///
/// The remote helper populates the shallow selectors. The public `filter` field is retained
/// for the legacy helper API; filtered fetches use protocol-v2 instead.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchOptions {
    /// Shallow clone depth (`--depth N`). `None` means full clone.
    pub depth: Option<u32>,
    /// Include commits at or newer than this committer timestamp.
    pub deepen_since: Option<i64>,
    /// Exclude commits reachable from these references.
    pub deepen_not: Vec<String>,
    /// Whether `depth` extends the repository's current shallow boundary.
    pub deepen_relative: bool,
    /// Legacy helper filter. A populated value is rejected before legacy pack
    /// I/O; protocol-v2 carries the supported filtered request separately.
    pub filter: Option<FilterSpec>,
}

impl FetchOptions {
    /// Whether any shallow or filter constraint is active.
    pub fn has_constraints(&self) -> bool {
        self.depth.is_some()
            || self.deepen_since.is_some()
            || !self.deepen_not.is_empty()
            || self.deepen_relative
            || self.filter.is_some()
    }
}

/// Options set by Git via the `option` command.
#[derive(Debug, Clone)]
pub struct HelperOptions {
    pub progress: bool,
    pub verbosity: u32,
    /// Git asked the helper to prove that a clone is self-contained and
    /// connected. Crab acknowledges only after an unconstrained fetch installs
    /// the complete, producer-validated manifest inventory.
    pub check_connectivity: bool,
    /// Fetch constraints accumulated from supported option commands.
    pub fetch_options: FetchOptions,
    /// Git requested a filtered legacy fetch. The request is retained even
    /// when the option is reported unsupported so fetch cannot silently
    /// degrade to a complete pack.
    pub filter_requested: bool,
    /// Parsed wire filter shared by classic capsule fetch and upload-pack.
    /// The released `FetchOptions::filter` API retains its refusal contract.
    pub filter: Option<crab_read::UploadPackFilter>,
    /// When `true`, the whole batch either commits or rolls back — no
    /// partial writes when any ref is rejected. Set by git via
    /// `option atomic true` during smart-HTTP receive-pack.
    pub atomic: bool,
    /// Preview Git's proposed ref batch without entering the write pipeline.
    pub dry_run: bool,
    /// Exact old values supplied by Git's `option cas`; `None` requires absence.
    pub expected_refs: BTreeMap<String, Option<String>>,
    /// When `true`, Git asked fetch to include annotated tag objects whose
    /// targets are transferred. Crab fetches complete packs, so accepting this
    /// hint requires no separate object-transfer path.
    pub followtags: bool,
}

#[derive(Debug, Default)]
struct FetchBatchResult {
    connectivity_lock: Option<std::path::PathBuf>,
    connectivity_ok: bool,
}

impl Default for HelperOptions {
    fn default() -> Self {
        Self {
            progress: true,
            verbosity: 1,
            check_connectivity: false,
            fetch_options: FetchOptions::default(),
            filter_requested: false,
            filter: None,
            atomic: false,
            dry_run: false,
            expected_refs: BTreeMap::new(),
            followtags: false,
        }
    }
}

/// Parsed helper command. Commands are batched until a blank line.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HelperCommand {
    Capabilities,
    StatelessConnect {
        service: String,
    },
    List {
        for_push: bool,
    },
    Fetch(FetchEntry),
    Push(PushSpec),
    /// A `push` line whose ref name failed `gix_validate::reference::
    /// name_partial`. The batch collector appends this as a pre-rejected
    /// marker so one bad refname rejects only that ref, not the whole
    /// batch. Genuine protocol syntax errors (missing `:`, unknown
    /// command) still abort via [`CrabError::Protocol`] — those
    /// signal a broken client, not a bad ref.
    PushRejected {
        dst: String,
        reason: PushRejectReason,
    },
    Option {
        key: String,
        value: String,
    },
}

impl fmt::Display for HelperCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capabilities => write!(f, "capabilities"),
            Self::StatelessConnect { service } => {
                write!(f, "stateless-connect {service}")
            }
            Self::List { for_push } => {
                if *for_push {
                    write!(f, "list for-push")
                } else {
                    write!(f, "list")
                }
            }
            Self::Fetch(entry) => write!(f, "fetch {} {}", entry.sha, entry.ref_name),
            Self::Push(spec) => {
                let prefix = if spec.force { "+" } else { "" };
                write!(f, "push {prefix}{}:{}", spec.src, spec.dst)
            }
            Self::PushRejected { dst, reason } => {
                write!(f, "push-rejected {dst} ({reason})")
            }
            Self::Option { key, value } => write!(f, "option {key} {value}"),
        }
    }
}

/// One entry of a push batch: either a real [`PushSpec`] forwarded to
/// the pipeline, or a ref rejected at parse time (bad refname) that
/// short-circuits straight to the response map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PushItem {
    Spec(PushSpec),
    Rejected {
        dst: String,
        reason: PushRejectReason,
    },
}

/// Dispatched batch of commands after collecting until a blank line.
#[derive(Debug)]
enum Batch {
    Capabilities,
    StatelessConnect { service: String },
    List { for_push: bool },
    Fetch(Vec<FetchEntry>),
    Push(Vec<PushItem>),
}

fn batch_requires_repository(batch: &Batch, options: &HelperOptions) -> bool {
    // An atomic parse rejection cannot publish siblings. It must not acquire
    // store, staging or auth state merely to report that known rejection.
    !matches!(batch, Batch::Push(items) if
        items.iter().all(|item| matches!(item, PushItem::Rejected { .. }))
        || (options.atomic && items.iter().any(|item| matches!(item, PushItem::Rejected { .. }))))
}

#[derive(Debug, Clone, Copy)]
enum BatchKind {
    Fetch,
    Push,
}

/// Parse a single line into a `HelperCommand`.
fn parse_command(line: &str) -> Result<HelperCommand> {
    let line = line.trim_end_matches('\n');

    if line == "capabilities" {
        return Ok(HelperCommand::Capabilities);
    }
    if let Some(service) = line.strip_prefix("stateless-connect ") {
        if service.is_empty() || service.contains(char::is_whitespace) {
            return Err(CrabError::Protocol(format!(
                "malformed stateless-connect command: {line}"
            )));
        }
        return Ok(HelperCommand::StatelessConnect {
            service: service.to_owned(),
        });
    }
    if line == "list" {
        return Ok(HelperCommand::List { for_push: false });
    }
    if line == "list for-push" {
        return Ok(HelperCommand::List { for_push: true });
    }
    if let Some(rest) = line.strip_prefix("fetch ") {
        let (sha, ref_name) = rest
            .split_once(' ')
            .ok_or_else(|| CrabError::Protocol(format!("malformed fetch: {line}")))?;
        return Ok(HelperCommand::Fetch(FetchEntry {
            sha: sha.to_owned(),
            ref_name: ref_name.to_owned(),
        }));
    }
    if let Some(rest) = line.strip_prefix("push ") {
        let (force, refspec) = if let Some(stripped) = rest.strip_prefix('+') {
            (true, stripped)
        } else {
            (false, rest)
        };
        let (src, dst) = refspec
            .split_once(':')
            .ok_or_else(|| CrabError::Protocol(format!("malformed push refspec: {line}")))?;

        // An empty `dst` cannot be turned into a per-ref rejection —
        // there is no address to report `error {dst} bad-refname`
        // against — so it stays a genuine protocol error that aborts
        // the batch, matching the remote-helper spec.
        if dst.is_empty() {
            return Err(CrabError::Protocol(format!(
                "empty dst in push refspec: {line}"
            )));
        }

        // `dst` is the addressable ref on the remote; a bad-refname
        // rejection is keyed on it. A non-empty but malformed `src`
        // also rejects against `dst` (the target is the reportable
        // identifier). An empty `src` is a legal `git push :ref`
        // delete and must not be validated as a refname.
        if crate::git::refname::validate_push_refname(dst).is_err() {
            tracing::debug!(name = %dst, "rejected bad refname");
            return Ok(HelperCommand::PushRejected {
                dst: dst.to_owned(),
                reason: PushRejectReason::BadRefname(dst.to_owned()),
            });
        }
        if !src.is_empty() && crate::git::refname::validate_push_refname(src).is_err() {
            tracing::debug!(name = %src, "rejected bad refname");
            return Ok(HelperCommand::PushRejected {
                dst: dst.to_owned(),
                reason: PushRejectReason::BadRefname(src.to_owned()),
            });
        }

        return Ok(HelperCommand::Push(PushSpec {
            force,
            src: src.to_owned(),
            dst: dst.to_owned(),
        }));
    }
    if let Some(rest) = line.strip_prefix("option ") {
        let (key, value) = rest
            .split_once(' ')
            .ok_or_else(|| CrabError::Protocol(format!("malformed option: {line}")))?;
        return Ok(HelperCommand::Option {
            key: key.to_owned(),
            value: value.to_owned(),
        });
    }

    Err(CrabError::Protocol(format!("unknown command: {line}")))
}

fn finalize_batch(
    kind: Option<BatchKind>,
    fetch_entries: Vec<FetchEntry>,
    push_items: Vec<PushItem>,
) -> Result<Batch> {
    match kind {
        Some(BatchKind::Fetch) => Ok(Batch::Fetch(fetch_entries)),
        Some(BatchKind::Push) => Ok(Batch::Push(push_items)),
        None => Err(CrabError::Protocol("empty batch".into())),
    }
}

/// Per-session cache that avoids redundant config resolution, pack-list
/// fetches, and commit-graph probes within a single `run_remote_helper`
/// invocation.
struct SessionCache {
    git_runtime: Arc<crab_remote_git::RemoteGitRuntime>,
    /// Session config, augmented once by replica discovery before the first read operation.
    config: crate::core::config::Config,
    /// Primary v2 root retained from `list for-push` as the publication CAS base.
    capsule_root: Option<crab_metadata::capsule_protocol::RootSnapshot>,
    /// One provider, layout and captured root across wire and classic read batches.
    read_repository: Option<crate::replication::ReadStoreSelection>,
    // Ref heads can advance while Root stays fixed. Discovery and every fetch
    // detail level must retain the same validated heads and activation set.
    read_capture: Option<crab_read::capsule_protocol::CapsuleRepositoryCapture>,
    /// Materialized v2 refs and capsules retained across one Git protocol session.
    capsule_view: Option<crab_read::capsule_protocol::CapsuleRepositoryView>,
    /// Payload-free primary ref state retained from `list for-push`.
    push_ref_view: Option<crab_read::capsule_protocol::CapsuleRefView>,
    metrics: Arc<Metrics>,
    persisted_metrics: MetricsSummary,
}

impl SessionCache {
    fn new(config: crate::core::config::Config) -> Self {
        Self {
            git_runtime: Arc::new(crab_remote_git::RemoteGitRuntime::default()),
            config,
            capsule_root: None,
            capsule_view: None,
            read_capture: None,
            read_repository: None,
            push_ref_view: None,
            metrics: Arc::new(Metrics::new()),
            persisted_metrics: MetricsSummary::zeroed(),
        }
    }

    fn config(&self) -> &crate::core::config::Config {
        &self.config
    }

    fn persist_pending_metrics(&mut self, repo_root: &std::path::Path) -> Result<()> {
        if !self.config.perf_persist {
            return Ok(());
        }
        let current = self.metrics.snapshot().summary();
        let delta = current.delta_since(&self.persisted_metrics);
        let path = repo_root.join(&self.config.perf_path);
        persist_metrics_delta(&path, &delta)?;
        self.persisted_metrics = current;
        Ok(())
    }
}

fn resolve_remote_helper_config() -> Result<crate::core::config::Config> {
    // Git may launch a nested promisor helper while a push is still running.
    // That helper can start outside the worktree, so resolve the shared repo
    // config from Git's explicit directory instead of trusting its cwd.
    let git_dir = super::discover::discover_git_dir()?;
    let repo_root = repo_root_from_git_dir(&git_dir);
    let mut config = crate::core::config::Config::resolve_for_repo(&repo_root)?;
    apply_internal_remote_helper_overrides(&mut config);
    Ok(config)
}

fn apply_internal_remote_helper_overrides(config: &mut crate::core::config::Config) {
    apply_internal_remote_helper_overrides_for_agent_rebase(
        config,
        internal_bool_env(AGENT_REBASE_FETCH_REF_FILTERING_ENV),
    );
}

fn apply_internal_remote_helper_overrides_for_agent_rebase(
    config: &mut crate::core::config::Config,
    enabled: bool,
) {
    if enabled {
        config.fetch_ref_filtering = true;
    }
}

fn internal_bool_env(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .as_deref()
        .is_some_and(internal_bool_value)
}

fn internal_bool_value(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Run the git remote helper protocol loop.
///
/// Reads line-framed commands from stdin, batches them until a blank line,
/// dispatches each batch, and writes responses to stdout. Returns when
/// stdin reaches EOF.
///
/// The caller owns the shutdown token so process-level SIGINT/SIGTERM
/// cancellation reaches fetch and push operations instead of only
/// terminating after the current batch returns.
///
/// # Errors
///
/// Returns [`CrabError::Protocol`] on malformed input or
/// [`CrabError::Io`] on I/O failures.
pub async fn run_remote_helper(
    remote_name: &str,
    url: &gix_url::Url,
    io: impl StdIo,
    cancel: tokio_util::sync::CancellationToken,
) -> Result<()> {
    // Serialize the helper-invocation URL once for routing and replica
    // discovery. `gix_url::Url::to_bstring` produces the same canonical form
    // Git itself used to spawn us.
    let invocation_url: String = url.to_bstring().to_string();

    // Check CRAB_PROGRESS_FORMAT env var for structured output mode.
    // When set to "jsonl", progress events are emitted as JSONL to stderr.
    // Git owns stdout in the remote helper context, so JSONL MUST go to
    // stderr. The Electron UI sets this env var when spawning `git push`
    // and reads JSONL from the child's stderr.
    let progress_mode = match std::env::var("CRAB_PROGRESS_FORMAT").as_deref() {
        Ok("jsonl") => OutputMode::Jsonl,
        _ => OutputMode::Text,
    };

    // Build the shared JSONL stderr stream when in JSONL mode.
    // JsonlStream<Stderr> writes structured events to stderr because git
    // owns stdout — this is the only context where JSONL goes to stderr
    // instead of stdout.
    let jsonl_stderr_stream: Option<Arc<Mutex<JsonlStream<Stderr>>>> =
        if progress_mode == OutputMode::Jsonl {
            Some(Arc::new(Mutex::new(JsonlStream::new(
                "push.event",
                "1.0",
                std::io::stderr(),
            ))))
        } else {
            None
        };

    // Resolve config early — needed for store construction and CachingStore.
    let config = resolve_remote_helper_config()?;
    verify_qualification_cache(&config.cache)?;

    let (mut reader, mut writer) = io.split();
    let mut options = HelperOptions::default();
    let mut line_buf = String::new();
    let mut preflight_cache = SessionCache::new(config.clone());
    let first_repository_batch = loop {
        let Some(batch) = read_batch(
            &mut reader,
            &mut line_buf,
            &mut options,
            &mut writer,
            &cancel,
        )
        .await?
        else {
            return Ok(());
        };
        if batch_requires_repository(&batch, &options) {
            break batch;
        }
        Box::pin(dispatch_batch(
            &batch,
            &options,
            &mut writer,
            None,
            &PushStaging::Missing,
            "",
            &mut preflight_cache,
            remote_name,
            None,
            progress_mode,
            jsonl_stderr_stream.as_ref(),
            Some(invocation_url.as_str()),
            None,
            None,
            &cancel,
        ))
        .await?;
    };

    // Classify before constructing any store. A corrupt configured profile is
    // an error, never a reason to reinterpret a logical authority as a bucket.
    let cache_dir = crab_auth::token_cache::expand_token_cache_path(&config.auth.token_cache_path);
    let resolver = crab_auth_store::ManagedRepositoryResolver::new(cache_dir);
    let locator = resolver.classify(&url.to_bstring().to_string())?;
    let managed_repository = match &locator {
        crab_git::RepositoryLocator::Managed(repository) => Some(repository.clone()),
        crab_git::RepositoryLocator::Direct(_) => None,
    };
    let resolved = crate::auth::build_repository_store(
        &config,
        locator,
        crab_auth::TransferOperation::Fetch,
        crab_storage::cdn::CdnConsumer::Cli,
        &cancel,
    )
    .await?;

    // Protocol parsing and option handling do not depend on storage. Defer the
    // optional discovery read until Git requests repository data.
    let replica_discovery_pending = managed_repository.is_none() && config.replication.is_none();

    // Wrap with CachingStore when a cache service is configured.
    // The caching store routes immutable reads (packs, shards) through
    // the local disk cache and optional remote cache service.
    let caching_store =
        match crab_cache_store::CachingStore::new(resolved.store.clone(), &config.cache) {
            Ok(cache) => Some(cache),
            Err(error) => {
                tracing::warn!(error = %error, "failed to build CachingStore, using origin only");
                None
            }
        };

    let mut cache = SessionCache::new(config);
    cache.capsule_root = Some(resolved.capsule_root);
    let context = RemoteHelperContext {
        store: resolved.store,
        prefix: resolved.repository_prefix,
        cache,
        progress_mode,
        jsonl_stderr_stream,
        invocation_url,
        managed_repository,
        caching_store,
        replica_discovery_pending,
    };

    Box::pin(run_remote_helper_loop(
        remote_name,
        reader,
        writer,
        context,
        cancel,
        options,
        line_buf,
        Some(first_repository_batch),
    ))
    .await
}

struct RemoteHelperContext {
    store: crate::storage::store::Store,
    prefix: String,
    cache: SessionCache,
    progress_mode: OutputMode,
    jsonl_stderr_stream: Option<Arc<Mutex<JsonlStream<Stderr>>>>,
    invocation_url: String,
    managed_repository: Option<crab_git::ManagedRepository>,
    caching_store: Option<crab_cache_store::CachingStore>,
    replica_discovery_pending: bool,
}

#[cfg(test)]
async fn run_remote_helper_with_context(
    remote_name: &str,
    io: impl StdIo,
    context: RemoteHelperContext,
    cancel: tokio_util::sync::CancellationToken,
) -> Result<()> {
    let (reader, writer) = io.split();
    Box::pin(run_remote_helper_loop(
        remote_name,
        reader,
        writer,
        context,
        cancel,
        HelperOptions::default(),
        String::new(),
        None,
    ))
    .await
}

async fn run_remote_helper_loop<R, W>(
    remote_name: &str,
    mut reader: R,
    mut writer: W,
    context: RemoteHelperContext,
    cancel: tokio_util::sync::CancellationToken,
    mut options: HelperOptions,
    mut line_buf: String,
    mut pending_batch: Option<Batch>,
) -> Result<()>
where
    R: tokio::io::AsyncBufRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let git_runtime = Arc::clone(&context.cache.git_runtime);
    let result = Box::pin(async {
        let RemoteHelperContext {
            store,
            prefix,
            mut cache,
            progress_mode,
            jsonl_stderr_stream,
            invocation_url,
            managed_repository,
            caching_store,
            mut replica_discovery_pending,
        } = context;
        loop {
            let batch = if let Some(batch) = pending_batch.take() {
                batch
            } else {
                let Some(batch) = read_batch(
                    &mut reader,
                    &mut line_buf,
                    &mut options,
                    &mut writer,
                    &cancel,
                )
                .await?
                else {
                    return Ok(());
                };
                batch
            };
            let uses_read_routing = match &batch {
                Batch::Capabilities | Batch::List { for_push: false } | Batch::Fetch(_) => true,
                Batch::StatelessConnect { service } => service == "git-upload-pack",
                Batch::List { for_push: true } | Batch::Push(_) => false,
            };
            if replica_discovery_pending && uses_read_routing {
                replica_discovery_pending = false;
                crate::replication::discovery::load_if_unconfigured(
                    &store,
                    &prefix,
                    &invocation_url,
                    &mut cache.config,
                )
                .await?;
            }
            if let Batch::StatelessConnect { service } = &batch {
                let hidden_ref_patterns = cache.config().transfer_hide_refs.clone();
                let fetch_policy = fetch_admission_policy(cache.config());
                let result = if service == "git-upload-pack" {
                    let selected = pinned_read_store_for_batch(
                        &mut cache.read_repository,
                        &store,
                        &prefix,
                        cache.capsule_root.as_ref(),
                        Some(invocation_url.as_str()),
                        &cache.config,
                        &cancel,
                    )
                    .await?;
                    verify_qualification_read(selected.store.as_storage())?;
                    // Bind the cache facade to the selected primary or replica.
                    // Reusing the primary facade after replica routing would read
                    // a different repository view than the pinned layout.
                    let stateless_store = cache_aware_storage_for_selected_read(
                        &selected.store,
                        &cache.config().cache,
                    );
                    crate::git::upload_pack_wire::serve(
                        &mut reader,
                        &mut writer,
                        &stateless_store,
                        selected.router.repo_prefix(),
                        &hidden_ref_patterns,
                        &fetch_policy,
                        options.progress,
                        selected.capsule_root,
                        &cache.git_runtime,
                        &cancel,
                    )
                    .await
                } else {
                    // The helper protocol defines `fallback` as the only
                    // non-error response that lets Git select another fetch or
                    // push mechanism before terminal stdio takeover.
                    writer.write_all(b"fallback\n").await?;
                    writer.flush().await?;
                    Ok(())
                };
                return result;
            }
            // Ref discovery may run outside Git. Capture a shared state owner
            // only for a real push, before staging/auth admission. Read-only
            // sessions must not require metadata or rewrite push-state files.
            let repo_root = if matches!(batch, Batch::Push(_))
                && !options.dry_run
                && batch_requires_repository(&batch, &options)
            {
                Some(push_repo_root()?)
            } else {
                None
            };
            let staging = match repo_root.as_ref() {
                Some(root) => PushStaging::open(root.join(".crab").join("staging")).await?,
                None => PushStaging::Missing,
            };
            Box::pin(dispatch_batch(
                &batch,
                &options,
                &mut writer,
                Some(&store),
                &staging,
                &prefix,
                &mut cache,
                remote_name,
                repo_root.as_deref(),
                progress_mode,
                jsonl_stderr_stream.as_ref(),
                Some(invocation_url.as_str()),
                managed_repository.as_ref(),
                caching_store.as_ref(),
                &cancel,
            ))
            .await?;
        }
    })
    .await;
    // The helper owns this runtime, including producers that outlive cancelled
    // cache waiters. Drain them before process exit can strand their leases.
    git_runtime.shutdown().await;
    result
}

fn push_repo_root() -> Result<std::path::PathBuf> {
    // Git can provide GIT_DIR alone while cwd belongs to another repository.
    // Both staging and telemetry must follow the selected shared metadata.
    let common_dir = super::discover::discover_common_git_dir()?.canonicalize()?;
    common_dir
        .parent()
        .map(std::path::Path::to_path_buf)
        .ok_or_else(|| CrabError::Protocol("Git common directory has no parent".into()))
}

/// Read commands until a blank line, returning the collected batch.
///
/// `option` commands are handled inline (they produce immediate responses
/// and are not batched). Returns `None` on EOF before any command is read.
async fn read_batch<R, W>(
    reader: &mut R,
    line_buf: &mut String,
    options: &mut HelperOptions,
    writer: &mut W,
    cancellation: &tokio_util::sync::CancellationToken,
) -> Result<Option<Batch>>
where
    R: tokio::io::AsyncBufRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut fetch_entries: Vec<FetchEntry> = Vec::new();
    let mut push_items: Vec<PushItem> = Vec::new();
    let mut batch_kind: Option<BatchKind> = None;
    loop {
        line_buf.clear();
        let n = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(CrabError::Cancelled),
            result = reader.read_line(line_buf) => result?,
        };
        if n == 0 {
            return if batch_kind.is_some() {
                Ok(Some(finalize_batch(batch_kind, fetch_entries, push_items)?))
            } else {
                Ok(None)
            };
        }

        let trimmed = line_buf.trim();
        if trimmed.is_empty() {
            return if let Some(kind) = batch_kind {
                Ok(Some(finalize_batch(Some(kind), fetch_entries, push_items)?))
            } else {
                continue;
            };
        }

        let cmd = parse_command(trimmed)?;

        match cmd {
            HelperCommand::Option { key, value } => {
                tokio::select! {
                    biased;
                    () = cancellation.cancelled() => return Err(CrabError::Cancelled),
                    result = handle_option(&key, &value, options, writer) => result?,
                }
            }
            HelperCommand::Capabilities => {
                return Ok(Some(Batch::Capabilities));
            }
            HelperCommand::StatelessConnect { service } => {
                if batch_kind.is_some() {
                    return Err(CrabError::Protocol(
                        "stateless-connect cannot be mixed with another command".into(),
                    ));
                }
                // Git's transport-helper sends this command without a
                // terminating blank line, then waits for the positive blank
                // response before writing the protocol-v2 request bytes.
                return Ok(Some(Batch::StatelessConnect { service }));
            }
            HelperCommand::List { for_push } => {
                return Ok(Some(Batch::List { for_push }));
            }
            HelperCommand::Fetch(entry) => {
                if batch_kind.is_none() {
                    batch_kind = Some(BatchKind::Fetch);
                }
                if !matches!(batch_kind, Some(BatchKind::Fetch)) {
                    return Err(CrabError::Protocol("mixed command types in batch".into()));
                }
                fetch_entries.push(entry);
            }
            HelperCommand::Push(spec) => {
                if batch_kind.is_none() {
                    batch_kind = Some(BatchKind::Push);
                }
                if !matches!(batch_kind, Some(BatchKind::Push)) {
                    return Err(CrabError::Protocol("mixed command types in batch".into()));
                }
                push_items.push(PushItem::Spec(spec));
            }
            HelperCommand::PushRejected { dst, reason } => {
                if batch_kind.is_none() {
                    batch_kind = Some(BatchKind::Push);
                }
                if !matches!(batch_kind, Some(BatchKind::Push)) {
                    return Err(CrabError::Protocol("mixed command types in batch".into()));
                }
                push_items.push(PushItem::Rejected { dst, reason });
            }
        }
    }
}

/// Handle an `option` command: acknowledge known keys, reject unknown.
async fn handle_option<W: tokio::io::AsyncWrite + Unpin>(
    key: &str,
    value: &str,
    options: &mut HelperOptions,
    writer: &mut W,
) -> Result<()> {
    match key {
        "dry-run" => {
            options.dry_run = match value {
                "true" => true,
                "false" => false,
                _ => {
                    return Err(CrabError::Protocol(format!(
                        "invalid dry-run value: {value}"
                    )));
                }
            };
            writer.write_all(b"ok\n").await?;
        }
        "cas" => {
            let (name, expected) = parse_ref_lease(value)?;
            if options
                .expected_refs
                .get(&name)
                .is_some_and(|old| old != &expected)
            {
                return Err(CrabError::Protocol(
                    "conflicting ref lease expectations".to_owned(),
                ));
            }
            options.expected_refs.insert(name, expected);
            writer.write_all(b"ok\n").await?;
        }
        "progress" => {
            options.progress = value == "true";
            writer.write_all(b"ok\n").await?;
        }
        "verbosity" => {
            options.verbosity = value
                .parse()
                .map_err(|_| CrabError::Protocol(format!("invalid verbosity: {value}")))?;
            writer.write_all(b"ok\n").await?;
        }
        "depth" => {
            let depth: u32 = value
                .parse()
                .map_err(|_| CrabError::Protocol(format!("invalid depth: {value}")))?;
            options.fetch_options.depth = Some(depth);
            tracing::debug!(depth, "shallow depth set");
            writer.write_all(b"ok\n").await?;
        }
        "deepen-relative" => match value {
            "true" => {
                options.fetch_options.deepen_relative = true;
                writer.write_all(b"ok\n").await?;
            }
            "false" => {
                options.fetch_options.deepen_relative = false;
                writer.write_all(b"ok\n").await?;
            }
            other => {
                writer
                    .write_all(format!("error invalid deepen-relative value: {other}\n").as_bytes())
                    .await?;
            }
        },
        "deepen-since" => {
            if options.fetch_options.deepen_since.is_some() {
                return Err(CrabError::Protocol(
                    "duplicate deepen-since option".to_owned(),
                ));
            }
            // Helpers receive Git date expressions; only upload-pack wire requests
            // contain epoch seconds. Use Git's approxidate parser for the same grammar.
            let date = decode_option_value(value)?;
            let output = tokio::process::Command::new("git")
                .arg("rev-parse")
                .arg(format!("--since={date}"))
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true)
                .output()
                .await?;
            if !output.status.success() {
                return Err(CrabError::Protocol(format!(
                    "cannot parse deepen-since date: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )));
            }
            let timestamp = std::str::from_utf8(&output.stdout)
                .ok()
                .and_then(|line| line.trim().strip_prefix("--max-age="))
                .and_then(|seconds| seconds.parse::<i64>().ok())
                .ok_or_else(|| {
                    CrabError::Protocol("invalid Git deepen-since timestamp".to_owned())
                })?;
            options.fetch_options.deepen_since = Some(timestamp);
            writer.write_all(b"ok\n").await?;
        }
        "deepen-not" => {
            let value = decode_option_value(value)?;
            if value.is_empty() || value.bytes().any(|byte| byte.is_ascii_whitespace()) {
                return Err(CrabError::Protocol(
                    "deepen-not requires one non-empty reference".to_owned(),
                ));
            }
            if !options
                .fetch_options
                .deepen_not
                .iter()
                .any(|name| name == &value)
            {
                options.fetch_options.deepen_not.push(value);
            }
            writer.write_all(b"ok\n").await?;
        }
        // Crab remotes are never shallow themselves. The option therefore
        // cannot expose additional upstream history, and either valid value
        // is already honored by the normal transactional shallow update.
        "update-shallow" => match value {
            "true" | "false" => writer.write_all(b"ok\n").await?,
            other => {
                writer
                    .write_all(format!("error invalid update-shallow value: {other}\n").as_bytes())
                    .await?;
            }
        },
        "filter" => {
            options.filter_requested = true;
            options.filter = crab_read::parse_upload_pack_filter(value).ok();
            if options.filter.is_some() {
                writer.write_all(b"ok\n").await?;
            } else {
                tracing::debug!(
                    filter = %value,
                    "filter option is outside the upload-pack support matrix"
                );
                writer.write_all(b"unsupported\n").await?;
            }
        }
        "check-connectivity" => match value {
            "true" => {
                options.check_connectivity = true;
                writer.write_all(b"ok\n").await?;
            }
            "false" => {
                options.check_connectivity = false;
                writer.write_all(b"ok\n").await?;
            }
            other => {
                let msg = format!("invalid check-connectivity value: {other}");
                writer
                    .write_all(format!("error {msg}\n").as_bytes())
                    .await?;
            }
        },
        "atomic" => match value {
            "true" => {
                options.atomic = true;
                tracing::debug!(atomic = true, "atomic push mode enabled");
                writer.write_all(b"ok\n").await?;
            }
            "false" => {
                options.atomic = false;
                tracing::debug!(atomic = false, "atomic push mode disabled");
                writer.write_all(b"ok\n").await?;
            }
            // Invalid bool — git's send-pack only ever sends
            // `true`/`false`, so anything else is a protocol violation
            // rather than "merely unknown". Report `error` per the
            // remote-helper spec so the client surfaces it rather
            // than silently assuming the default.
            other => {
                let msg = format!("invalid atomic value: {other}");
                tracing::warn!(value = other, "invalid atomic option value");
                writer
                    .write_all(format!("error {msg}\n").as_bytes())
                    .await?;
            }
        },
        "followtags" | "include-tag" => match value {
            "true" => {
                options.followtags = true;
                tracing::debug!(followtags = true, option = key, "follow-tags mode enabled");
                writer.write_all(b"ok\n").await?;
            }
            "false" => {
                options.followtags = false;
                tracing::debug!(
                    followtags = false,
                    option = key,
                    "follow-tags mode disabled"
                );
                writer.write_all(b"ok\n").await?;
            }
            // Same reasoning as `atomic`: git only ever sends the
            // canonical boolean tokens, so anything else is a client
            // bug the pusher deserves to see.
            other => {
                let msg = format!("invalid followtags value: {other}");
                tracing::warn!(
                    value = other,
                    option = key,
                    "invalid followtags option value"
                );
                writer
                    .write_all(format!("error {msg}\n").as_bytes())
                    .await?;
            }
        },
        _ => {
            writer.write_all(b"unsupported\n").await?;
        }
    }
    writer.flush().await?;
    Ok(())
}

fn decode_option_value(value: &str) -> Result<String> {
    if value.starts_with('"') && !value.ends_with('"') {
        return Err(CrabError::Protocol(
            "unterminated quoted helper option".to_owned(),
        ));
    }
    let (decoded, consumed) = gix_quote::ansi_c::undo(value.as_bytes().into())
        .map_err(|error| CrabError::Protocol(format!("invalid quoted helper option: {error}")))?;
    if consumed != value.len() {
        return Err(CrabError::Protocol(
            "trailing data in helper option".to_owned(),
        ));
    }
    String::from_utf8(decoded.to_vec())
        .map_err(|error| CrabError::Protocol(format!("helper option is not UTF-8: {error}")))
}

fn parse_ref_lease(value: &str) -> Result<(String, Option<String>)> {
    let decoded = decode_option_value(value)?;
    let (name, oid) = decoded
        .rsplit_once(':')
        .ok_or_else(|| CrabError::Protocol("ref lease requires ref:oid".to_owned()))?;
    if !name.starts_with("refs/")
        || crate::git::refname::validate_push_refname(name).is_err()
        || oid.len() != 40
        || !oid.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(CrabError::Protocol(
            "invalid ref lease name or SHA-1".to_owned(),
        ));
    }
    let expected = (!oid.bytes().all(|byte| byte == b'0')).then(|| oid.to_ascii_lowercase());
    Ok((name.to_owned(), expected))
}

async fn dispatch_capabilities<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    router: &StoreLayout,
    root: &crab_metadata::capsule_protocol::RootSnapshot,
    cache: &mut SessionCache,
    _cancel: &tokio_util::sync::CancellationToken,
) -> Result<()> {
    tracing::debug!("responding to capabilities");
    let mut v2_ready = true;
    if local_git_object_store_is_empty() {
        let captured_before_probe = cache.read_capture.is_some();
        let maximum = capsule_fetch_maximum(cache.config());
        let probe = async {
            let capture = capsule_read_capture(
                &mut cache.read_capture,
                router,
                root,
                cache.config.cache.max_bytes,
            )
            .await?;
            if !capture.may_have_layered_cold_clone_packs() {
                return Ok::<_, CrabError>(None);
            }
            let view = open_capsule_fetch_view_minimal(capture, maximum, true, None).await?;
            let direct = view
                .layered_cold_clone_packs(capture.layout(), maximum)
                .map(|packs| packs.is_some());
            Ok::<_, CrabError>(Some((view, direct)))
        }
        .await;
        match probe {
            Ok(Some((view, direct))) => {
                // Preserve the eligibility validator's fatal error boundary;
                // optional probe misses must not hide descriptor corruption.
                if direct? {
                    cache.capsule_view = Some(view);
                    v2_ready = false;
                    tracing::debug!(
                        "advertising classic fetch for authenticated layered cold clone"
                    );
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::debug!(%error, "cold-clone capability probe unavailable; keeping protocol-v2");
            }
        }
        // Only a cached direct view will supply later discovery. A declined probe
        // must not freeze refs before Git receives any advertisement.
        if v2_ready && !captured_before_probe {
            cache.read_capture = None;
        }
    }
    let caps = format_capabilities_with_v2(true, v2_ready);
    writer.write_all(caps.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

fn local_git_object_store_is_empty() -> bool {
    let Ok(git_dir) = super::discover::discover_common_git_dir() else {
        return false;
    };
    local_git_object_store_is_empty_at(&git_dir)
}

fn local_git_object_store_is_empty_at(git_dir: &std::path::Path) -> bool {
    let objects = git_dir.join("objects");
    let Ok(entries) = std::fs::read_dir(&objects) else {
        // Require a readable object database before probing clone optimizations.
        return false;
    };
    let alternates = objects.join("info").join("alternates");
    if std::fs::read_to_string(alternates)
        .is_ok_and(|content| content.lines().any(|line| !line.trim().is_empty()))
    {
        return false;
    }
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "info" || name == "pack" {
            if name == "pack" {
                let Ok(pack_entries) = std::fs::read_dir(path) else {
                    continue;
                };
                if pack_entries.flatten().any(|pack| pack.path().is_file()) {
                    return false;
                }
            } else if path.is_file() {
                if std::fs::metadata(path).is_ok_and(|metadata| metadata.len() > 0) {
                    return false;
                }
            }
            continue;
        }
        if name.len() == 2 && path.is_dir() {
            let Ok(loose_entries) = std::fs::read_dir(path) else {
                continue;
            };
            if loose_entries
                .flatten()
                .any(|object| object.path().is_file())
            {
                return false;
            }
        }
    }
    true
}

/// Dispatch a collected batch and write the response.
#[expect(
    clippy::too_many_arguments,
    reason = "remote-helper batch dispatch carries protocol state, stores, cache, progress, and cancellation handles"
)]
async fn dispatch_batch<W: tokio::io::AsyncWrite + Unpin>(
    batch: &Batch,
    options: &HelperOptions,
    writer: &mut W,
    store: Option<&crate::storage::store::Store>,
    staging: &PushStaging,
    prefix: &str,
    cache: &mut SessionCache,
    _remote_name: &str,
    repo_root: Option<&std::path::Path>,
    progress_mode: OutputMode,
    jsonl_stderr_stream: Option<&Arc<Mutex<JsonlStream<Stderr>>>>,
    remote_url: Option<&str>,
    managed_repository: Option<&crab_git::ManagedRepository>,
    caching_store: Option<&crab_cache_store::CachingStore>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<()> {
    match batch {
        Batch::StatelessConnect { .. } => {
            return Err(CrabError::Protocol(
                "terminal stateless-connect batch reached ordinary dispatcher".into(),
            ));
        }
        Batch::Capabilities => {
            if let Some(store) = store {
                let selected = pinned_read_store_for_batch(
                    &mut cache.read_repository,
                    store,
                    prefix,
                    cache.capsule_root.as_ref(),
                    remote_url,
                    &cache.config,
                    cancel,
                )
                .await?;
                dispatch_capabilities(
                    writer,
                    &selected.router,
                    &selected.capsule_root,
                    cache,
                    cancel,
                )
                .await?;
            } else {
                let caps = format_capabilities_with_v2(false, false);
                writer.write_all(caps.as_bytes()).await?;
                writer.flush().await?;
            }
        }
        Batch::List { for_push } => {
            tracing::debug!(for_push, "list requested");
            let output = if let Some(s) = store {
                if *for_push {
                    let hidden_ref_patterns = cache.config().transfer_hide_refs.clone();
                    let (output, view) = match cache.push_ref_view.take() {
                        Some(view) => {
                            (list_output_from_ref_view(&view, &hidden_ref_patterns), view)
                        }
                        None => {
                            let router = StoreLayout::new(s.clone(), prefix.to_owned());
                            read_remote_refs_for_push_with_snapshot(
                                s,
                                &router,
                                &hidden_ref_patterns,
                                cache.capsule_root.take(),
                            )
                            .await
                            .map_err(map_missing_capsule_root)?
                        }
                    };
                    cache.push_ref_view = Some(view);
                    output
                } else {
                    let selected = match cache.read_repository.clone() {
                        Some(selected) => selected,
                        None => {
                            let selected = read_store_for_list_batch(
                                s,
                                prefix,
                                cache.capsule_root.as_ref(),
                                remote_url,
                                cache.config(),
                                false,
                                cancel,
                            )
                            .await?;
                            cache.read_repository = Some(selected.clone());
                            selected
                        }
                    };
                    let capture = capsule_read_capture(
                        &mut cache.read_capture,
                        &selected.router,
                        &selected.capsule_root,
                        cache.config.cache.max_bytes,
                    )
                    .await
                    .map_err(map_missing_capsule_root)?;
                    let view = capture.ref_view()?;
                    list_output_from_ref_view(&view, &cache.config.transfer_hide_refs)
                }
            } else {
                ListOutput {
                    refs: Vec::new(),
                    head_symref: None,
                }
            };
            let output = filter_list_for_push(output, *for_push);
            let response = format_list_output(&output);
            writer.write_all(response.as_bytes()).await?;
            writer.flush().await?;
        }
        Batch::Fetch(entries) => {
            let span = tracing::info_span!("fetch", refs = entries.len());
            async {
                dispatch_fetch_batch_with_selector(
                    entries,
                    options,
                    writer,
                    store,
                    prefix,
                    cache,
                    remote_url,
                    cancel,
                    select_fetch_replica,
                )
                .await
            }
            .instrument(span)
            .await?;
        }
        Batch::Push(items) => {
            let span = tracing::info_span!("push", refs = items.len());
            async {
                tracing::debug!("push batch");

                // Split the ordered push batch into real specs (which
                // flow into the pipeline) and parse-time rejections
                // (which short-circuit to the response map). The
                // original `items` ordering drives response emission
                // so clients see `ok`/`error` lines in the same order
                // they pushed.
                let mut specs: Vec<PushSpec> = Vec::with_capacity(items.len());
                let mut pre_rejected: Vec<(String, PushRejectReason)> = Vec::new();
                // Synthetic spec sequence preserving per-line order so
                // `format_push_response` emits one line per original
                // `push` input. Pre-rejected entries use an empty
                // `src` since they never reach the pipeline.
                let mut ordered_specs: Vec<PushSpec> = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        PushItem::Spec(spec) => {
                            specs.push(spec.clone());
                            ordered_specs.push(spec.clone());
                        }
                        PushItem::Rejected { dst, reason } => {
                            pre_rejected.push((dst.clone(), reason.clone()));
                            ordered_specs.push(PushSpec {
                                force: false,
                                src: String::new(),
                                dst: dst.clone(),
                            });
                        }
                    }
                }

                if options.dry_run {
                    // Git has already checked advertised refs, ancestry, and
                    // leases. Like send-pack's dry-run, these are previews,
                    // not receipts: do not prepare auth sessions or acquire locks.
                    let blocker = pre_rejected.first().filter(|_| options.atomic);
                    let mut result =
                        duplicate_destination_result(&ordered_specs).unwrap_or_else(|| {
                            PushResult::new(
                                specs
                                    .iter()
                                    .map(|spec| {
                                        let outcome = match blocker {
                                            Some((dst, _)) => RefPushOutcome::Rejected(
                                                PushRejectReason::AtomicAbort {
                                                    blocked_by: dst.clone(),
                                                },
                                            ),
                                            None => RefPushOutcome::Ok,
                                        };
                                        (spec.dst.clone(), outcome)
                                    })
                                    .collect(),
                            )
                        });
                    for (dst, reason) in pre_rejected {
                        result
                            .outcomes
                            .insert(dst, RefPushOutcome::Rejected(reason));
                    }
                    writer
                        .write_all(format_push_response(&result, &ordered_specs).as_bytes())
                        .await?;
                    writer.flush().await?;
                    return Ok(());
                }

                // Parse-only rejections need no repository. Every actual push
                // must carry its captured owner before setup can write any state.
                let requires_repository = batch_requires_repository(batch, options);
                if requires_repository && repo_root.is_none() {
                    return Err(CrabError::Protocol(
                        "push batch has no local repository owner".into(),
                    ));
                }
                let config = cache.config().clone();
                // The guarded workload proves one native ref-head CAS.
                // A delegated writer can publish beyond the resolved store.
                let delegated_writer = config.auth.provider
                    == crate::core::config::AuthProvider::CrabAuth
                    || config
                        .replication
                        .as_ref()
                        .is_some_and(|replication| replication.is_active_active());
                if requires_repository
                    && (delegated_writer || managed_repository.is_some())
                    && qualification_target()?.is_some()
                {
                    return Err(CrabError::AuthFailed {
                        path: "the CDN qualification workload requires a single native writer"
                            .into(),
                    });
                }
                let mut push_config = PushConfig::from_config(&config);
                let mut push_setup_error = if requires_repository {
                    configure_active_active_push_coordinator(
                        &config,
                        remote_url,
                        prefix,
                        &mut push_config,
                    )
                    .await
                    .err()
                } else {
                    None
                };
                let mut push_config = push_config_for_helper(push_config, options);
                let mut push_store = store.cloned();
                if requires_repository && push_setup_error.is_none() {
                    if let Some(repository) = managed_repository {
                        match store {
                            Some(read_store) => {
                                match crate::git::protected_push::prepare_managed_push(
                                    &config,
                                    repository,
                                    read_store,
                                    prefix,
                                    &specs,
                                    staging.reader(),
                                    cancel,
                                )
                                .await
                                {
                                    Ok(protected) => {
                                        push_config.atomic = true;
                                        push_config.protected_push = Some(protected.session);
                                        push_store = Some(protected.store);
                                    }
                                    Err(error) => push_setup_error = Some(error),
                                }
                            }
                            None => {
                                push_setup_error = Some(CrabError::Configuration {
                                    key: "managed push store".to_owned(),
                                    origin:
                                        "managed protected push requires its resolved read store"
                                            .to_owned(),
                                });
                            }
                        }
                    } else if matches!(
                        config.auth.provider,
                        crate::core::config::AuthProvider::CrabAuth
                    ) {
                        match remote_url
                            .ok_or_else(|| CrabError::Protocol("missing remote URL".into()))
                            .and_then(crate::git::url::CrabUrl::parse)
                        {
                            Ok(parsed) => match crate::git::protected_push::prepare_crab_auth_push(
                                &config, &parsed, &specs, cancel,
                            )
                            .await
                            {
                                Ok(protected) => {
                                    push_config.atomic = true;
                                    push_config.protected_push = Some(protected.session);
                                    push_store = Some(protected.store);
                                }
                                Err(e) => push_setup_error = Some(e),
                            },
                            Err(e) => push_setup_error = Some(e),
                        }
                    }
                }

                let router = if let Some(s) = push_store.as_ref() {
                    StoreLayout::new(s.clone(), prefix.to_owned())
                } else {
                    StoreLayout::new(
                        crate::storage::store::Store::new(std::sync::Arc::new(
                            object_store::memory::InMemory::new(),
                        )),
                        prefix.to_owned(),
                    )
                };

                // Parse-time rejections participate in the atomic contract;
                // valid siblings must not reach a pipeline that could commit.
                let atomic_parse_blocker = if push_config.atomic {
                    pre_rejected.first().map(|(dst, _)| dst.clone())
                } else {
                    None
                };
                let mut result = if let Some(blocked_by) = atomic_parse_blocker {
                    let outcomes = specs
                        .iter()
                        .map(|spec| {
                            (
                                spec.dst.clone(),
                                RefPushOutcome::Rejected(PushRejectReason::AtomicAbort {
                                    blocked_by: blocked_by.clone(),
                                }),
                            )
                        })
                        .collect();
                    PushResult::new(outcomes)
                } else if specs.is_empty() {
                    PushResult::empty()
                } else if let Some(e) = push_setup_error {
                    tracing::error!(error = %e, "push setup failed");
                    reject_specs_for_error(&specs, &e)
                } else {
                    let push_store =
                        push_store
                            .as_ref()
                            .ok_or_else(|| CrabError::Configuration {
                                key: "capsule-protocol push store".to_owned(),
                                origin: "push requires a resolved object store".to_owned(),
                            })?;
                    verify_qualification_target(push_store.as_storage(), router.repo_prefix())?;
                    // Git owns stdout and negotiates quiet/progress per session.
                    // Keep the shared publisher's display on this caller's stderr.
                    push_config.progress = options.progress.then(|| {
                        Arc::new(super::progress::NativePushProgress::with_mode_stderr(
                            console::colors_enabled_stderr(),
                            options.verbosity > 1,
                            progress_mode,
                            jsonl_stderr_stream.cloned(),
                        ))
                    });
                    match crate::git::capsule_push::run(
                        &push_config,
                        &specs,
                        push_store,
                        &router,
                        cache.push_ref_view.take(),
                        &config.transfer_hide_refs,
                        staging.reader(),
                        caching_store,
                        Some(cache.metrics.as_ref()),
                        cancel,
                    )
                    .await
                    {
                        Ok((r, view)) => {
                            cache.push_ref_view = view;
                            r
                        }
                        // Partial outcomes carry per-ref state the pipeline
                        // already computed — unwrap so siblings keep the
                        // outcomes they earned instead of collapsing to the
                        // aggregate error string below.
                        Err(CrabError::PushPartialOutcome { outcomes, .. }) => *outcomes,
                        Err(e) => {
                            // Structured per-ref rejection for truly batch-
                            // global failures (protocol, cancellation,
                            // store open). Using the structured `Internal`
                            // variant keeps the `error {ref} internal`
                            // response shape and preserves the stringified
                            // chain for logs while dropping the old
                            // `Error(String)` shape.
                            tracing::error!(error = %e, "push pipeline failed");
                            reject_specs_for_error(&specs, &e)
                        }
                    }
                };

                // Merge parse-time rejections into the outcome map.
                // Pipeline outcomes never key on a pre-rejected `dst`
                // (those specs were filtered out before publication), so
                // inserting preserves both sides without a collision.
                for (dst, reason) in pre_rejected {
                    result
                        .outcomes
                        .insert(dst, RefPushOutcome::Rejected(reason));
                }
                if let Some(repo_root) = repo_root {
                    // Daemon helpers may run from /. Telemetry belongs to the
                    // same selected repository as local state, never that cwd.
                    let audit_path = repo_root.join(default_log_path());
                    if let Err(err) = record_push_audit_event(
                        &audit_path,
                        remote_url,
                        prefix,
                        &ordered_specs,
                        &result,
                        None,
                    ) {
                        warn!(%err, "failed to append push audit event");
                    }
                    if let Err(error) = cache.persist_pending_metrics(repo_root) {
                        warn!(%error, "failed to persist performance counters");
                    }
                }

                let response = format_push_response(&result, &ordered_specs);
                writer.write_all(response.as_bytes()).await?;
                writer.flush().await?;
                if progress_mode == OutputMode::Jsonl
                    && let Some(stream) = jsonl_stderr_stream
                    && let Ok(mut s) = stream.lock()
                {
                    // Git already received the authoritative ref outcomes on stdout.
                    // Optional stderr diagnostics must not turn that reply into failure.
                    let output = s.emit_result(build_push_result_event(&result, &ordered_specs));
                    crate::core::output::report_progress_output(output);
                }
                Ok::<(), CrabError>(())
            }
            .instrument(span)
            .await?;
        }
    }
    Ok(())
}

fn reject_specs_for_error(specs: &[PushSpec], err: &CrabError) -> PushResult {
    let reason = PushRejectReason::from_error(err);
    let mut outcomes = std::collections::HashMap::new();
    for spec in specs {
        outcomes.insert(spec.dst.clone(), RefPushOutcome::Rejected(reason.clone()));
    }
    PushResult::new(outcomes)
}

fn push_config_for_helper(mut config: PushConfig, options: &HelperOptions) -> PushConfig {
    config.atomic = options.atomic;
    config.expected_refs.clone_from(&options.expected_refs);
    config.mirror_plan_id = std::env::var(crab_remote::local::PUBLICATION_PLAN_ID_ENV).ok();
    config
}

fn build_push_result_event(
    result: &PushResult,
    ordered_specs: &[PushSpec],
) -> PushResultEventPayload {
    let refs = ordered_specs
        .iter()
        .map(|spec| {
            let outcome = result.outcomes.get(&spec.dst);
            let (status, error) = match outcome {
                Some(RefPushOutcome::Ok) => ("ok".to_owned(), None),
                Some(RefPushOutcome::Rejected(reason)) => {
                    (reason.protocol_tag().to_owned(), Some(reason.to_string()))
                }
                None => ("internal".to_owned(), Some("missing outcome".to_owned())),
            };
            PushResultRefPayload {
                dst: spec.dst.clone(),
                status,
                error,
            }
        })
        .collect();

    PushResultEventPayload {
        refs,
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

#[expect(
    clippy::too_many_arguments,
    reason = "testable fetch dispatch boundary includes selector injection plus protocol state"
)]
async fn dispatch_fetch_batch_with_selector<W, F, Fut>(
    entries: &[FetchEntry],
    options: &HelperOptions,
    writer: &mut W,
    store: Option<&crate::storage::store::Store>,
    prefix: &str,
    cache: &mut SessionCache,
    remote_url: Option<&str>,
    cancel: &tokio_util::sync::CancellationToken,
    select_read: F,
) -> Result<()>
where
    W: tokio::io::AsyncWrite + Unpin,
    F: FnOnce(
        crate::core::config::Config,
        crate::git::url::CrabUrl,
        tokio_util::sync::CancellationToken,
    ) -> Fut,
    Fut: Future<Output = Result<crate::replication::ReadStoreSelection>>,
{
    tracing::debug!(entries = entries.len(), "fetch batch");
    let raw_object_fetch = classify_raw_object_fetch(entries)?;
    if options.fetch_options.filter.is_some() && !raw_object_fetch {
        return Err(CrabError::Protocol(
            "filtered fetch requires protocol v2".to_owned(),
        ));
    }
    if options.filter_requested && options.filter.is_none() && !raw_object_fetch {
        return Err(CrabError::Protocol("unsupported fetch filter".to_owned()));
    }
    let mut fetch_result = FetchBatchResult::default();
    if let Some(s) = store {
        let cfg = cache.config().clone();
        let selected = match cache.read_repository.clone() {
            Some(selected) => selected,
            None => {
                let selected = read_store_for_batch_with_selector(
                    s,
                    prefix,
                    cache.capsule_root.as_ref(),
                    remote_url,
                    &cfg,
                    cancel,
                    select_read,
                )
                .await?;
                cache.read_repository = Some(selected.clone());
                selected
            }
        };
        let router = selected.router;
        let root = selected.capsule_root;
        verify_qualification_read(router.store().as_storage())?;
        // Classic, constrained and raw-object fetches share one admission
        // owner. Direct pack installation must not bypass the repository's
        // reader limit or acquire a separate ticket for each pack source.
        fetch_result = crate::git::upload_pack_wire::with_read_admission(
            router.store().as_storage(),
            router.repo_prefix(),
            cancel,
            Box::pin(fetch_packs(
                &router, &root, entries, options, &cfg, cache, cancel,
            )),
        )
        .await?;
    } else {
        tracing::warn!("no store available for fetch");
    }
    let response = async {
        if let Some(keep_path) = &fetch_result.connectivity_lock {
            let line = format!("lock {}\n", keep_path.display());
            writer.write_all(line.as_bytes()).await?;
        }
        if fetch_result.connectivity_ok {
            writer.write_all(b"connectivity-ok\n").await?;
        }
        writer.write_all(b"\n").await?;
        writer.flush().await
    }
    .await;
    if response.is_err()
        && let Some(keep_path) = &fetch_result.connectivity_lock
    {
        let _ = std::fs::remove_file(keep_path);
    }
    response?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListReadAuthority {
    Primary,
    ReplicaEligible,
}

fn list_read_authority(for_push: bool) -> ListReadAuthority {
    if for_push {
        ListReadAuthority::Primary
    } else {
        ListReadAuthority::ReplicaEligible
    }
}

async fn read_store_for_list_batch(
    primary_store: &crate::storage::store::Store,
    prefix: &str,
    primary_root: Option<&crab_metadata::capsule_protocol::RootSnapshot>,
    remote_url: Option<&str>,
    config: &crate::core::config::Config,
    for_push: bool,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<crate::replication::ReadStoreSelection> {
    read_store_for_list_batch_with_selector(
        primary_store,
        prefix,
        primary_root,
        remote_url,
        config,
        for_push,
        cancel,
        select_fetch_replica,
    )
    .await
}

async fn read_store_for_list_batch_with_selector<F, Fut>(
    primary_store: &crate::storage::store::Store,
    prefix: &str,
    primary_root: Option<&crab_metadata::capsule_protocol::RootSnapshot>,
    remote_url: Option<&str>,
    config: &crate::core::config::Config,
    for_push: bool,
    cancel: &tokio_util::sync::CancellationToken,
    select_read: F,
) -> Result<crate::replication::ReadStoreSelection>
where
    F: FnOnce(
        crate::core::config::Config,
        crate::git::url::CrabUrl,
        tokio_util::sync::CancellationToken,
    ) -> Fut,
    Fut: Future<Output = Result<crate::replication::ReadStoreSelection>>,
{
    match list_read_authority(for_push) {
        // Git asks `list for-push` before sending updates. That ref
        // advertisement is part of write admission, so stale replicas are
        // unsafe even when they are healthy enough for clone/fetch reads.
        ListReadAuthority::Primary => {
            let origin = crate::storage::store::Store::from_storage(
                primary_store.as_storage().clone().without_cdn_route(),
            );
            primary_store_for_batch(&origin, prefix, primary_root, cancel).await
        }
        ListReadAuthority::ReplicaEligible => {
            read_store_for_batch_with_selector(
                primary_store,
                prefix,
                primary_root,
                remote_url,
                config,
                cancel,
                select_read,
            )
            .await
        }
    }
}

async fn pinned_read_store_for_batch(
    pinned: &mut Option<crate::replication::ReadStoreSelection>,
    primary_store: &crate::storage::store::Store,
    prefix: &str,
    primary_root: Option<&crab_metadata::capsule_protocol::RootSnapshot>,
    remote_url: Option<&str>,
    config: &crate::core::config::Config,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<crate::replication::ReadStoreSelection> {
    pinned_read_store_for_batch_with_selector(
        pinned,
        primary_store,
        prefix,
        primary_root,
        remote_url,
        config,
        cancel,
        select_fetch_replica,
    )
    .await
}

async fn pinned_read_store_for_batch_with_selector<F, Fut>(
    pinned: &mut Option<crate::replication::ReadStoreSelection>,
    primary_store: &crate::storage::store::Store,
    prefix: &str,
    primary_root: Option<&crab_metadata::capsule_protocol::RootSnapshot>,
    remote_url: Option<&str>,
    config: &crate::core::config::Config,
    cancel: &tokio_util::sync::CancellationToken,
    select_read: F,
) -> Result<crate::replication::ReadStoreSelection>
where
    F: FnOnce(
        crate::core::config::Config,
        crate::git::url::CrabUrl,
        tokio_util::sync::CancellationToken,
    ) -> Fut,
    Fut: Future<Output = Result<crate::replication::ReadStoreSelection>>,
{
    if let Some(selected) = pinned {
        return Ok(selected.clone());
    }

    let selected = read_store_for_batch_with_selector(
        primary_store,
        prefix,
        primary_root,
        remote_url,
        config,
        cancel,
        select_read,
    )
    .await?;
    *pinned = Some(selected.clone());
    Ok(selected)
}

fn cache_aware_storage_for_selected_read(
    read_store: &crate::storage::store::Store,
    config: &crate::core::config::CacheConfig,
) -> crab_storage::Store {
    match crab_cache_store::CachingStore::new(read_store.clone(), config) {
        Ok(cache) => cache.cache_aware_storage(),
        Err(error) => {
            tracing::warn!(
                error = %error,
                "failed to build selected-read cache facade, using selected store directly"
            );
            read_store.as_storage().clone()
        }
    }
}

/// Build the legacy remote-helper capability response.
///
/// Always advertises `fetch`, `push`, `option`, and `check-connectivity`.
/// When the committed manifest has a complete split graph, it also advertises
/// `shallow`. The proof-gated v2 capability is added only by
/// [`format_capabilities_with_v2`].
pub fn format_capabilities(has_commit_graph: bool) -> String {
    format_capabilities_with_v2(has_commit_graph, false)
}

/// Build the remote-helper capability response, including the terminal
/// upload-pack wire when the selected repository has a verified read path.
pub fn format_capabilities_with_v2(has_commit_graph: bool, v2_ready: bool) -> String {
    let mut caps = String::from("fetch\npush\noption\ncheck-connectivity\n");
    if has_commit_graph {
        caps.push_str("shallow\n");
    }
    if v2_ready {
        caps.push_str("stateless-connect\n");
    }
    caps.push_str("agent=crab/");
    caps.push_str(env!("CARGO_PKG_VERSION"));
    caps.push('\n');
    caps.push('\n');
    caps
}

#[cfg(test)]
async fn read_remote_refs(
    store: &crate::storage::store::Store,
    router: &StoreLayout,
    hidden_ref_patterns: &[String],
) -> Result<ListOutput> {
    read_remote_refs_payload_free_with_snapshot(store, router, hidden_ref_patterns, None)
        .await
        .map(|(output, _)| output)
}

#[cfg(test)]
async fn read_remote_refs_payload_free_with_snapshot(
    store: &crate::storage::store::Store,
    router: &StoreLayout,
    hidden_ref_patterns: &[String],
    root: Option<crab_metadata::capsule_protocol::RootSnapshot>,
) -> Result<(ListOutput, crab_read::capsule_protocol::CapsuleRefView)> {
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let root = match root {
        Some(root) => root,
        None => crab_write::capsule_protocol::open_root(&layout).await?,
    };
    let view = crab_read::capsule_protocol::open_ref_view_from_root(&layout, root).await?;
    Ok((list_output_from_ref_view(&view, hidden_ref_patterns), view))
}

async fn read_remote_refs_for_push_with_snapshot(
    store: &crate::storage::store::Store,
    router: &StoreLayout,
    hidden_ref_patterns: &[String],
    root: Option<crab_metadata::capsule_protocol::RootSnapshot>,
) -> Result<(ListOutput, crab_read::capsule_protocol::CapsuleRefView)> {
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let root = match root {
        Some(root) => root,
        None => crab_write::capsule_protocol::open_root(&layout).await?,
    };
    // Push admission re-reads selected refs before CAS; unrelated heads may move.
    // Fetch discovery retains its stable capture for advertised object reads.
    let view =
        crab_read::capsule_protocol::open_ref_view_from_root_for_push_discovery(&layout, root)
            .await?;
    Ok((list_output_from_ref_view(&view, hidden_ref_patterns), view))
}

fn list_output_from_ref_view(
    view: &crab_read::capsule_protocol::CapsuleRefView,
    hidden_ref_patterns: &[String],
) -> ListOutput {
    let advertisement = crab_read::capsule_ref_view_advertisement(view, hidden_ref_patterns);
    tracing::debug!(
        ref_count = view.refs().len(),
        head_symref = ?advertisement.head_symref,
        "read remote refs from payload-free capsule ref view"
    );
    list_output_from_advertisement(advertisement)
}

fn list_output_from_advertisement(
    advertisement: crab_read::ManifestRefAdvertisement,
) -> ListOutput {
    let refs = advertisement
        .refs
        .into_iter()
        .map(|entry| RefEntry {
            sha: entry.sha,
            ref_name: entry.ref_name,
            peeled: entry.peeled,
        })
        .collect();
    ListOutput {
        refs,
        head_symref: advertisement.head_symref,
    }
}

#[cfg(test)]
async fn read_remote_refs_for_advertisement(
    store: &crate::storage::store::Store,
    router: &StoreLayout,
    hidden_ref_patterns: &[String],
) -> Result<ListOutput> {
    read_remote_refs(store, router, hidden_ref_patterns)
        .await
        .map_err(map_missing_capsule_root)
}

fn map_missing_capsule_root(error: CrabError) -> CrabError {
    match error {
        CrabError::NotFound { path } if path.ends_with("/v2/root") => CrabError::CorruptObject {
            path,
            reason: "canonical capsule-protocol root is missing; retry `crab init` for this isolated development repository".to_owned(),
        },
        other => other,
    }
}

/// Adapts remote-helper fetch entries to the read-domain upload-pack policy.
#[must_use]
pub fn validate_fetch_entries_with_manifest(
    entries: &[FetchEntry],
    manifest: &crate::metadata::manifest::Manifest,
    graph: Option<&dyn CommitGraphTraversal>,
    config: &crate::core::config::Config,
) -> Vec<(
    FetchEntry,
    std::result::Result<(), crate::git::reject_reason::FetchRejectReason>,
)> {
    let wants = entries
        .iter()
        .map(|entry| crab_read::FetchWant::new(&entry.sha, &entry.ref_name))
        .collect::<Vec<_>>();
    let policy = fetch_admission_policy(config);
    crab_read::validate_fetch_wants_with_manifest(&wants, manifest, graph, &policy)
        .into_iter()
        .map(|(want, outcome)| {
            (
                FetchEntry {
                    sha: want.sha,
                    ref_name: want.ref_name,
                },
                outcome.map_err(map_fetch_admission_reject),
            )
        })
        .collect()
}

fn fetch_admission_policy(config: &crate::core::config::Config) -> crab_read::FetchAdmissionPolicy {
    crab_read::FetchAdmissionPolicy {
        allow_any_sha_in_want: config.uploadpack_allow_any_sha_in_want,
        allow_tip_sha_in_want: config.uploadpack_allow_tip_sha_in_want,
        allow_reachable_sha_in_want: config.uploadpack_allow_reachable_sha_in_want,
        transfer_hide_refs: config.transfer_hide_refs.clone(),
    }
}

fn map_fetch_admission_reject(
    reason: crab_read::FetchAdmissionReject,
) -> crate::git::reject_reason::FetchRejectReason {
    use crate::git::reject_reason::FetchRejectReason;

    match reason {
        crab_read::FetchAdmissionReject::NotReachable { sha } => {
            FetchRejectReason::NotReachable { sha }
        }
        crab_read::FetchAdmissionReject::NotAtTip { sha } => FetchRejectReason::NotAtTip { sha },
        crab_read::FetchAdmissionReject::NotAllowed { sha, reason } => {
            FetchRejectReason::NotAllowed { sha, reason }
        }
    }
}

#[derive(Clone)]
#[cfg(test)]
struct RemoteFetchStore {
    store: crate::storage::store::Store,
    router: StoreLayout,
    generation: u64,
    packs: Vec<PackManifestEntry>,
    caching_store: Option<crab_cache_store::CachingStore>,
    pack_list: Arc<tokio::sync::Mutex<Option<PackList>>>,
}

#[cfg(test)]
impl RemoteFetchStore {
    fn new(
        store: crate::storage::store::Store,
        router: StoreLayout,
        generation: u64,
        packs: Vec<PackManifestEntry>,
        caching_store: Option<crab_cache_store::CachingStore>,
    ) -> Self {
        Self {
            store,
            router,
            generation,
            packs,
            caching_store,
            pack_list: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    async fn load_pack_list(&self) -> Result<PackList> {
        if let Some(cached) = self.pack_list.lock().await.clone() {
            return Ok(cached);
        }

        let entries: Vec<PackEntry> = self
            .packs
            .iter()
            .cloned()
            .map(|entry| PackEntry::new(entry.pack_id, entry.size, entry.ref_tips))
            .collect();

        let pack_list = PackList {
            generation: self.generation,
            entries,
        };
        *self.pack_list.lock().await = Some(pack_list.clone());
        Ok(pack_list)
    }

    async fn download_pack_to_local_path(
        &self,
        pack_id: &str,
        dest: &std::path::Path,
    ) -> Result<u64> {
        let path = self.router.pack_path(pack_id);
        let expected_size = self
            .packs
            .iter()
            .find(|pack| pack.pack_id == pack_id)
            .map(|pack| pack.size)
            .ok_or_else(|| CrabError::CorruptObject {
                path: path.to_string(),
                reason: "pack is absent from the pinned manifest inventory".to_owned(),
            })?;
        if let Some(caching_store) = &self.caching_store {
            return caching_store
                .download_to_path_bounded(&path, dest, expected_size)
                .await
                .map_err(Into::into);
        }
        self.store
            .download_to_path_bounded(&path, dest, expected_size)
            .await
    }
}

#[cfg(test)]
impl PackStore for RemoteFetchStore {
    async fn list_remote_packs(&self) -> Result<Vec<PackInfo>> {
        let pack_list = self.load_pack_list().await?;
        Ok(pack_list
            .entries
            .into_iter()
            .map(|entry| PackInfo {
                pack_id: entry.pack_id,
                size: entry.size,
            })
            .collect())
    }

    async fn download_pack_to_path(&self, pack_id: &str, dest: &std::path::Path) -> Result<u64> {
        self.download_pack_to_local_path(pack_id, dest).await
    }

    async fn validate_pack_index(&self, pack_id: &str) -> Result<Option<String>> {
        let path = self.router.pack_index_path(pack_id);
        let object_count = self
            .packs
            .iter()
            .find(|pack| pack.pack_id == pack_id)
            .map(|pack| pack.object_count)
            .ok_or_else(|| CrabError::CorruptObject {
                path: path.as_ref().to_owned(),
                reason: "pack is absent from the pinned manifest inventory".to_owned(),
            })?;
        let maximum =
            crab_git::pack_locator::max_pack_index_size(object_count).ok_or_else(|| {
                CrabError::CorruptObject {
                    path: path.as_ref().to_owned(),
                    reason: "Git pack index size overflows its bound".to_owned(),
                }
            })?;
        let temp = tempfile::NamedTempFile::new()?;
        if let Some(caching_store) = &self.caching_store {
            caching_store
                .download_to_path_bounded(&path, temp.path(), maximum)
                .await
                .map_err(CrabError::from)?;
        } else {
            self.store
                .download_to_path_bounded(&path, temp.path(), maximum)
                .await?;
        }
        let display_path = path.to_string();
        let checksum = tokio::task::spawn_blocking(move || {
            crab_git::pack::verify_pack_index_file(temp.path())
        })
        .await
        .map_err(|error| CrabError::Internal(format!("pack index validation join: {error}")))?
        .map_err(|error| CrabError::CorruptObject {
            path: display_path,
            reason: error.to_string(),
        })?;
        Ok(Some(checksum))
    }
}

#[cfg(test)]
impl CommitGraphProvider for RemoteFetchStore {
    async fn fetch_commit_graph(&self) -> Result<Option<Arc<dyn CommitGraphTraversal>>> {
        let snapshot =
            crate::metadata::manifest::read_repository_snapshot(&self.store, &self.router).await?;
        let manifest = snapshot.materialized_manifest();
        let Some(hash) = manifest.commit_graph_hash.as_deref() else {
            return Ok(None);
        };
        let storage_router = crab_storage::StoreLayout::new(
            self.store.as_storage().clone(),
            self.router.repo_prefix().to_owned(),
        );
        let graph = crab_metadata::split_commit_graph::load_split_commit_graph(
            self.store.as_storage(),
            &storage_router,
            hash,
            crab_metadata::split_commit_graph::DEFAULT_MAX_SPLIT_COMMIT_GRAPH_BYTES,
        )
        .await?;
        let identity_matches = graph.descriptor.generation == manifest.generation
            && graph.descriptor.pack_index_hash == manifest.pack_index_hash
            && graph.descriptor.git_validation_digest == manifest.git_validation_digest;
        let roots_complete = crab_read::manifest_ref_advertisement(&manifest, &[])
            .refs
            .iter()
            .map(|entry| entry.peeled.as_ref().unwrap_or(&entry.sha))
            .map(|oid| remote_graph_oid(oid))
            .collect::<Result<Vec<_>>>()?
            .iter()
            .all(|root| graph.contains(root));
        if !identity_matches || !roots_complete {
            return Err(CrabError::CorruptObject {
                path: storage_router
                    .bulk_manifest_path("commit-graph", hash)
                    .to_string(),
                reason: "commit graph does not match the complete committed Git state".to_owned(),
            });
        }
        Ok(Some(Arc::new(graph)))
    }

    async fn fetch_pack_list(&self) -> Result<PackList> {
        self.load_pack_list().await
    }
}

#[cfg(test)]
fn remote_graph_oid(value: &str) -> Result<[u8; 20]> {
    let oid = gix_hash::ObjectId::from_hex(value.as_bytes()).map_err(|error| {
        CrabError::CorruptObject {
            path: "manifest".to_owned(),
            reason: format!("invalid commit graph root {value}: {error}"),
        }
    })?;
    match oid {
        gix_hash::ObjectId::Sha1(bytes) => Ok(bytes),
        _ => Err(CrabError::CorruptObject {
            path: "manifest".to_owned(),
            reason: "commit graph requires SHA-1 object IDs".to_owned(),
        }),
    }
}

/// Fetch packs from the remote and install them into the local git repo.
///
/// Keeps the remote-helper upload-pack policy gate local, then delegates
/// pack selection, concurrent download, and atomic installation to the shared
/// fetch pipeline.
///
async fn fetch_packs(
    router: &StoreLayout,
    root: &crab_metadata::capsule_protocol::RootSnapshot,
    entries: &[FetchEntry],
    options: &HelperOptions,
    config: &crate::core::config::Config,
    cache: &mut SessionCache,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<FetchBatchResult> {
    let runtime = Arc::clone(&cache.git_runtime);
    let fetch_options = &options.fetch_options;
    let raw_object_fetch = classify_raw_object_fetch(entries)?;
    if raw_object_fetch {
        if fetch_options.depth.is_some()
            || fetch_options.deepen_since.is_some()
            || !fetch_options.deepen_not.is_empty()
            || fetch_options.deepen_relative
        {
            return Err(CrabError::Protocol(
                "raw object fetch cannot carry shallow constraints".to_owned(),
            ));
        }
    }
    if !raw_object_fetch {
        if fetch_options.filter.is_some() {
            return Err(CrabError::Protocol(
                "filtered fetch requires protocol v2".to_owned(),
            ));
        }
        if fetch_options.deepen_relative && fetch_options.depth.is_none() {
            return Err(CrabError::Protocol(
                "relative deepening requires a depth".to_owned(),
            ));
        }
        if fetch_options.depth.is_some()
            && (fetch_options.deepen_since.is_some() || !fetch_options.deepen_not.is_empty())
        {
            return Err(CrabError::Protocol(
                "depth cannot be combined with deepen-since or deepen-not".to_owned(),
            ));
        }
        if fetch_options.deepen_relative
            && (fetch_options.deepen_since.is_some() || !fetch_options.deepen_not.is_empty())
        {
            return Err(CrabError::Protocol(
                "deepen-relative cannot be combined with deepen-since or deepen-not".to_owned(),
            ));
        }
    }
    let cached_view = cache.capsule_view.take();
    let capture = capsule_read_capture(
        &mut cache.read_capture,
        router,
        root,
        cache.config.cache.max_bytes,
    )
    .await?;
    if raw_object_fetch {
        fetch_capsule_promisor_objects(
            router,
            capture,
            entries,
            config,
            options.filter_requested || fetch_options.filter.is_some(),
            cached_view,
            &runtime,
            cancel,
        )
        .await?;
        return Ok(FetchBatchResult::default());
    }
    // Annotated tags need complete tag-object visibility beyond the requested
    // ref tips. Tag-free follow-tags requests retain ordinary fetch admission.
    let followtags_requires_complete_view = options.followtags
        && capture
            .ref_view()?
            .refs()
            .keys()
            .any(|name| name.starts_with("refs/tags/"));
    if fetch_options.depth.is_some()
        || fetch_options.deepen_since.is_some()
        || !fetch_options.deepen_not.is_empty()
        || fetch_options.deepen_relative
        || options.filter.is_some()
        || !config.transfer_hide_refs.is_empty()
        || followtags_requires_complete_view
    {
        fetch_capsule_constrained_pack(
            router,
            capture,
            entries,
            options,
            config,
            cached_view,
            &runtime,
            cancel,
        )
        .await?;
        return Ok(FetchBatchResult::default());
    }
    fetch_capsule_packs(
        router,
        capture,
        entries,
        config,
        cached_view,
        options.check_connectivity,
        &runtime,
        cancel,
    )
    .await
}

fn capsule_fetch_maximum(config: &crate::core::config::Config) -> u64 {
    if config.uploadpack_max_egress_bytes == 0 {
        u64::MAX
    } else {
        config.uploadpack_max_egress_bytes
    }
}

async fn capsule_read_capture<'a>(
    captured: &'a mut Option<crab_read::capsule_protocol::CapsuleRepositoryCapture>,
    router: &StoreLayout,
    root: &crab_metadata::capsule_protocol::RootSnapshot,
    cache_max_bytes: Option<u64>,
) -> Result<&'a crab_read::capsule_protocol::CapsuleRepositoryCapture> {
    if captured.is_none() {
        let layout = crab_storage::StoreLayout::with_global_prefix(
            crab_cache_store::cache_capsule_controls(
                router.store().as_storage().clone(),
                cache_max_bytes,
            ),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        *captured = Some(
            crab_read::capsule_protocol::CapsuleRepositoryCapture::from_root(layout, root.clone())
                .await?,
        );
    }
    captured
        .as_ref()
        .ok_or_else(|| CrabError::Internal("read capture was not retained".to_owned()))
}

async fn open_capsule_fetch_view(
    capture: &crab_read::capsule_protocol::CapsuleRepositoryCapture,
    maximum: u64,
    cached_view: Option<crab_read::capsule_protocol::CapsuleRepositoryView>,
) -> Result<crab_read::capsule_protocol::CapsuleRepositoryView> {
    if let Some(view) = cached_view {
        let footer_only = view
            .layered_checkpoint()
            .is_some_and(|checkpoint| checkpoint.is_control_only())
            || (view.capsules().is_empty()
                && view.capsule_controls().is_empty()
                && !view.capsule_run_pointers().is_empty());
        if !footer_only {
            return Ok(view);
        }
    }
    capture
        .owned_git_metadata_view(crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: maximum,
            max_frontier_bytes: maximum,
        })
        .await
        .map_err(Into::into)
}

async fn open_capsule_fetch_view_minimal(
    capture: &crab_read::capsule_protocol::CapsuleRepositoryCapture,
    maximum: u64,
    cold_clone: bool,
    cached_view: Option<crab_read::capsule_protocol::CapsuleRepositoryView>,
) -> Result<crab_read::capsule_protocol::CapsuleRepositoryView> {
    if let Some(view) = cached_view {
        return Ok(view);
    }
    let limits = crab_read::capsule_protocol::CapsuleReadLimits {
        max_capsule_bytes: maximum,
        max_frontier_bytes: maximum,
    };
    // Cold installation needs complete member admission. Warm classic fetches
    // share wire fetch's paged controls and expand only requested transitions.
    if cold_clone {
        capture.layered_control_view(limits).await
    } else {
        capture.tip_bound_control_view(limits).await
    }
    .map_err(Into::into)
}

async fn fetch_capsule_packs(
    router: &StoreLayout,
    capture: &crab_read::capsule_protocol::CapsuleRepositoryCapture,
    entries: &[FetchEntry],
    config: &crate::core::config::Config,
    cached_view: Option<crab_read::capsule_protocol::CapsuleRepositoryView>,
    check_connectivity: bool,
    runtime: &Arc<crab_remote_git::RemoteGitRuntime>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<FetchBatchResult> {
    let store = router.store();
    let maximum = capsule_fetch_maximum(config);
    let git_dir_started = std::time::Instant::now();
    // Fetch owns shared objects, config and shallow state. A linked worktree's
    // private Git directory would hide installed packs from Git and its siblings.
    let git_dir = super::discover::discover_common_git_dir()?;
    let git_dir_discovery_ms = git_dir_started.elapsed().as_millis() as u64;
    let haves_started = std::time::Instant::now();
    let haves = local_fetch_have_tips(&git_dir)?;
    let local_haves_ms = haves_started.elapsed().as_millis() as u64;
    let view_started = std::time::Instant::now();
    let mut view =
        open_capsule_fetch_view_minimal(capture, maximum, haves.is_empty(), cached_view).await?;
    let view_open_ms = view_started.elapsed().as_millis() as u64;
    let advertisement = crab_read::capsule_ref_advertisement(&view, &config.transfer_hide_refs);
    let visible = advertisement
        .refs
        .iter()
        .map(|entry| (entry.ref_name.as_str(), entry.sha.as_str()))
        .collect::<std::collections::BTreeMap<_, _>>();
    for entry in entries {
        if visible.get(entry.ref_name.as_str()).copied() != Some(entry.sha.as_str()) {
            return Err(CrabError::Protocol(format!(
                "fetch ref {} at {} is not visible in the pinned capsule-protocol root",
                entry.ref_name, entry.sha
            )));
        }
    }
    // A warm fetch has a client base independently of checkpoint maintenance.
    // Reinstalling the whole frontier also installs unrelated ref objects.
    if haves.is_empty() {
        let layout = capture.layout();
        let direct_layered_cold_clone =
            haves.is_empty() && view.layered_cold_clone_packs(layout, maximum)?.is_some();
        if haves.is_empty()
            && view.root().root().checkpoint().is_none()
            && !direct_layered_cold_clone
        {
            // The installer consumes authenticated source ranges directly. Reopening
            // heads or loading every Git body would change admission and duplicate
            // the payloads that the installer is about to read.
            view = capture
                .owned_git_metadata_view(crab_read::capsule_protocol::CapsuleReadLimits {
                    max_capsule_bytes: maximum,
                    max_frontier_bytes: maximum,
                })
                .await?;
        }
        let pack_cache = match crab_cache_store::CachingStore::new(store.clone(), &config.cache) {
            Ok(cache) => Some(cache),
            Err(error) => {
                tracing::warn!(%error, "failed to build selected-read pack cache, using selected origin");
                None
            }
        };
        let installed = crab_read::capsule_protocol::install_git_packs_from_store(
            &view,
            layout,
            &git_dir,
            maximum,
            pack_cache.as_ref(),
            cancel,
        )
        .await?;
        let complete_layered_admission = installed.complete_visibility;
        let installed = installed.paths;
        if !complete_layered_admission {
            crate::git::pack::validate_fetched_ref_tips(
                &git_dir,
                &entries
                    .iter()
                    .map(|entry| entry.sha.clone())
                    .collect::<Vec<_>>(),
            )
            .await?;
        }
        configure_fetched_repository(&git_dir)?;
        tracing::info!(
            installed_packs = installed.len(),
            generation = view.root().root().generation(),
            "capsule-protocol fetch installed authenticated capsule packs"
        );
        if !check_connectivity {
            return Ok(FetchBatchResult::default());
        }
        if direct_layered_cold_clone || view.layered_checkpoint().is_some() {
            let ref_tips = entries
                .iter()
                .map(|entry| entry.sha.clone())
                .collect::<Vec<_>>();
            if complete_layered_admission {
                let connectivity_lock =
                    crate::git::pack::create_existing_pack_connectivity_lock(&installed, &ref_tips)
                        .await?;
                // Git associates connectivity-ok with one kept pack. If tips
                // span layers, provide a small tip-only pack, not a repository
                // repack or a misleading lock on a pack missing requested tips.
                let connectivity_lock = match connectivity_lock {
                    Some(lock) => Some(lock),
                    None => {
                        crate::git::pack::create_connectivity_proof_pack(
                            &git_dir,
                            &ref_tips,
                            view.root().digest(),
                        )
                        .await?
                    }
                };
                tracing::debug!(
                    admitted_objects = view
                        .layered_checkpoint()
                        .and_then(|checkpoint| checkpoint.object_count().ok())
                        .unwrap_or_default(),
                    "layered cold clone used authenticated visibility admission"
                );
                return Ok(FetchBatchResult {
                    connectivity_lock,
                    connectivity_ok: true,
                });
            }
            let connectivity =
                crate::git::connectivity::check_connectivity_with_fsck(&git_dir, &ref_tips, cancel)
                    .await?;
            if !connectivity.complete || !connectivity.missing.is_empty() {
                return Err(CrabError::Protocol(format!(
                    "layered fetch is not connected (complete={}, missing={})",
                    connectivity.complete,
                    connectivity.missing.len()
                )));
            }
            tracing::debug!(
                objects_checked = connectivity.objects_checked,
                "layered full fetch proved connectivity without response pack"
            );
            return Ok(FetchBatchResult {
                connectivity_lock: None,
                connectivity_ok: true,
            });
        }
        let connectivity_lock = crate::git::pack::create_connectivity_proof_pack(
            &git_dir,
            &entries
                .iter()
                .map(|entry| entry.sha.clone())
                .collect::<Vec<_>>(),
            view.root().digest(),
        )
        .await?;
        return Ok(FetchBatchResult {
            connectivity_lock,
            connectivity_ok: check_connectivity,
        });
    }
    let visible_ref_names = advertisement
        .refs
        .iter()
        .map(|reference| reference.ref_name.clone())
        .collect::<Vec<_>>();
    tracing::info!(
        git_dir_discovery_ms,
        local_haves_ms,
        view_open_ms,
        haves = haves.len(),
        visible_refs = visible_ref_names.len(),
        generation = view.root().root().generation(),
        "capsule-protocol incremental fetch view prepared"
    );
    // Keep the large upload-pack planner and response-pack state off this
    // legacy fetch future's worker stack. Classic shallow fetches do not need
    // the layered path, but the compiler otherwise gives both paths the same
    // large async frame and can overflow Tokio's default test worker stack.
    return Box::pin(fetch_capsule_incremental_packs(
        &view,
        store,
        router,
        entries,
        config,
        visible_ref_names,
        git_dir,
        haves,
        maximum,
        check_connectivity,
        runtime,
        cancel,
    ))
    .await;
}

async fn fetch_capsule_incremental_packs(
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    store: &crate::storage::store::Store,
    router: &StoreLayout,
    entries: &[FetchEntry],
    config: &crate::core::config::Config,
    visible_ref_names: Vec<String>,
    git_dir: std::path::PathBuf,
    haves: Vec<gix_hash::ObjectId>,
    maximum: u64,
    check_connectivity: bool,
    runtime: &Arc<crab_remote_git::RemoteGitRuntime>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<FetchBatchResult> {
    let wants = entries
        .iter()
        .map(|entry| {
            gix_hash::ObjectId::from_hex(entry.sha.as_bytes()).map_err(|error| {
                CrabError::Protocol(format!("invalid fetch ref tip {}: {error}", entry.sha))
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let repository_started = std::time::Instant::now();
    let repository = capsule_git_repository(view, store, router, config, runtime, cancel).await?;
    let repository_open_ms = repository_started.elapsed().as_millis() as u64;
    let request = crab_read::UploadPackRequest {
        wants,
        haves,
        include_tags: false,
        ..Default::default()
    };
    let planning_started = std::time::Instant::now();
    let requested_refs = crab_read::tip_bound_requested_refs(
        &repository.refs().entries,
        &visible_ref_names,
        &request.wants,
    )?;
    // This caller admits only ordinary advertised-ref fetches. Use the same
    // tip-bound planner for empty-base frontiers and checkpointed repositories;
    // it proves haves and physical dependencies before direct installation.
    let plan = crab_read::plan_upload_pack_tip_bound_with_transitions(
        &repository,
        &visible_ref_names,
        &request,
        Some(&view.tip_bound_transitions(&requested_refs).await?),
        cancel,
    )
    .await
    .map_err(CrabError::from)?;
    let planning_ms = planning_started.elapsed().as_millis() as u64;
    let mut member_admission_ms = 0;
    let mut direct_install_ms = 0;
    let mut install_lock_wait_ms = 0;
    let mut pack_generation_ms = 0;
    let mut pack_install_ms = 0;
    let ref_validation_ms;
    if !plan.object_ids.is_empty() {
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let pack_dir = git_dir.join("objects").join("pack");
        // Direct layered installation publishes several immutable files. Keep
        // the same per-repository install fence as generated response packs so
        // concurrent fetches cannot observe or create a partial pack set.
        let lock_wait_started = std::time::Instant::now();
        let direct_install_lock = crate::git::fetch::acquire_fetch_install_lock(&pack_dir).await?;
        install_lock_wait_ms += lock_wait_started.elapsed().as_millis() as u64;
        // Compact frontier admission normally identifies the exact members
        // without another lookup. A ref update can, however, reintroduce an
        // object from an older stable layer; join those misses once against
        // the authenticated locator instead of falling through to a full
        // response-pack materialization.
        let admission_started = std::time::Instant::now();
        let complete_local_base = local_fetch_thin_pack_eligible(&git_dir);
        let (selected, selection_source) = if !complete_local_base {
            // A shallow or promisor repository cannot use its local haves as
            // a complete delta base. Keep the response self-contained rather
            // than installing a member that depends on an unproven object.
            (None, "incomplete_local_base")
        } else {
            let selected =
                crab_read::capsule_protocol::layered_fetch_pack_selection(view, &plan.object_ids)
                    .map_err(CrabError::from)?;
            match selected {
                Some(selected) => (Some(selected), "frontier_admission"),
                None => {
                    let pack_ids = repository
                        .pack_ids_for_objects(&plan.object_ids, cancel)
                        .await
                        .map_err(CrabError::from)?;
                    let selected = pack_ids
                        .into_iter()
                        .map(|pack_id| pack_id.to_string())
                        .collect::<BTreeSet<_>>();
                    ((!selected.is_empty()).then_some(selected), "locator_join")
                }
            }
        };
        member_admission_ms = admission_started.elapsed().as_millis() as u64;
        tracing::debug!(
            selection_source,
            selected_members = selected.as_ref().map_or(0, BTreeSet::len),
            planned_objects = plan.object_ids.len(),
            "incremental layered member admission resolved"
        );
        let direct_install_started = std::time::Instant::now();
        let direct_install = if let Some(selected) = selected.as_ref() {
            crab_read::capsule_protocol::install_layered_git_packs_for_fetch_selected(
                view,
                &layout,
                &git_dir,
                maximum,
                &plan.object_ids,
                &plan.common_haves,
                selected,
                cancel,
            )
            .await?
        } else {
            None
        };
        direct_install_ms = direct_install_started.elapsed().as_millis() as u64;
        if let Some(installed) = direct_install {
            let ref_tips = entries
                .iter()
                .map(|entry| entry.sha.clone())
                .collect::<Vec<_>>();
            let frontier = plan
                .common_haves
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            // One batch-check validates both the new tips and the exact
            // common-have frontier. Keeping this as one Git process avoids a
            // second startup on every warm incremental fetch; the graph walk
            // below still proves the complete delta closure.
            let mut validation_tips = ref_tips.clone();
            validation_tips.extend(frontier.iter().cloned());
            let validation_started = std::time::Instant::now();
            crate::git::pack::validate_fetched_ref_tips(&git_dir, &validation_tips).await?;
            configure_fetched_repository(&git_dir)?;
            ref_validation_ms = validation_started.elapsed().as_millis() as u64;
            tracing::info!(
                common_haves = plan.common_haves.len(),
                planned_objects = plan.object_ids.len(),
                installed_packs = installed.len(),
                generation = view.root().root().generation(),
                repository_open_ms,
                planning_ms,
                member_admission_ms,
                direct_install_ms,
                install_lock_wait_ms,
                ref_validation_ms,
                strategy = "direct_layered_members",
                "capsule-protocol fetch installed authenticated layered packs"
            );
            if !check_connectivity {
                return Ok(FetchBatchResult::default());
            }
            // The authenticated member-admission check already proved the
            // complete delta closure: every required object is covered by a
            // selected self-contained member, and no selected member contains
            // an object outside the requested delta/common-have set. Running a
            // second `git rev-list --objects` walk here only rereads the same
            // large trees and blobs locally. Ref-tip plus frontier validation
            // above still catches an incomplete local installation.
            tracing::debug!(
                planned_objects = plan.object_ids.len(),
                "incremental layered fetch used authenticated connectivity proof"
            );
            return Ok(FetchBatchResult {
                connectivity_lock: None,
                connectivity_ok: true,
            });
        }
        drop(direct_install_lock);
        // A complete, unfiltered local repository has already proven these
        // common haves. Let Git retain deltas against them, avoiding source
        // materialization and response bytes. Shallow/partial repositories
        // stay on the self-contained path because their haves do not prove a
        // complete local base closure.
        let use_external_bases =
            !plan.common_haves.is_empty() && local_fetch_thin_pack_eligible(&git_dir);
        let pack_generation_started = std::time::Instant::now();
        let pack = if use_external_bases {
            repository
                .generate_pack_with_external_bases(&plan.object_ids, &plan.common_haves, cancel)
                .await
        } else {
            repository
                .generate_pack_with_bases(&plan.object_ids, &[], cancel)
                .await
        }
        .map_err(CrabError::from)?;
        pack_generation_ms = pack_generation_started.elapsed().as_millis() as u64;
        let pack_dir = git_dir.join("objects").join("pack");
        let lock_wait_started = std::time::Instant::now();
        let _install_lock = crate::git::fetch::acquire_fetch_install_lock(&pack_dir).await?;
        install_lock_wait_ms += lock_wait_started.elapsed().as_millis() as u64;
        let canonical_name = format!("incremental-{}", pack.checksum_hex());
        let pack_was_present = pack_dir
            .join(format!("pack-{canonical_name}.pack"))
            .exists()
            && pack_dir.join(format!("pack-{canonical_name}.idx")).exists();
        let pack_install_started = std::time::Instant::now();
        let install = if use_external_bases {
            crate::git::pack::install_thin_pack_file_locally_with_timeout(
                &pack_dir,
                pack.path(),
                &canonical_name,
                maximum,
            )
            .await
        } else {
            crate::git::pack::install_pack_file_locally_with_timeout(
                &pack_dir,
                pack.path(),
                &canonical_name,
                maximum,
            )
            .await
        };
        pack_install_ms = pack_install_started.elapsed().as_millis() as u64;
        if let Err(error) = install {
            if !pack_was_present
                && let Err(rollback_error) =
                    crate::git::pack::rollback_installed_pack(&pack_dir, &canonical_name).await
            {
                return Err(CrabError::Internal(format!(
                    "{error}; failed to roll back incremental fetch pack: {rollback_error}"
                )));
            }
            return Err(error);
        }
    }
    let validation_started = std::time::Instant::now();
    crate::git::pack::validate_fetched_ref_tips(
        &git_dir,
        &entries
            .iter()
            .map(|entry| entry.sha.clone())
            .collect::<Vec<_>>(),
    )
    .await?;
    configure_fetched_repository(&git_dir)?;
    ref_validation_ms = validation_started.elapsed().as_millis() as u64;
    tracing::info!(
        common_haves = plan.common_haves.len(),
        planned_objects = plan.object_ids.len(),
        generation = view.root().root().generation(),
        repository_open_ms,
        planning_ms,
        member_admission_ms,
        direct_install_ms,
        install_lock_wait_ms,
        pack_generation_ms,
        pack_install_ms,
        ref_validation_ms,
        strategy = if plan.object_ids.is_empty() {
            "empty_delta"
        } else {
            "response_pack"
        },
        "capsule-protocol fetch installed authenticated incremental pack"
    );
    if !check_connectivity {
        return Ok(FetchBatchResult::default());
    }
    let ref_tips = entries
        .iter()
        .map(|entry| entry.sha.clone())
        .collect::<Vec<_>>();
    let frontier = plan
        .common_haves
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let connectivity_started = std::time::Instant::now();
    let connectivity = crate::git::connectivity::check_connectivity_with_frontier_quiet(
        &git_dir, &ref_tips, &frontier, cancel,
    )
    .await?;
    let connectivity_ms = connectivity_started.elapsed().as_millis() as u64;
    if !connectivity.complete || !connectivity.missing.is_empty() {
        return Err(CrabError::Protocol(format!(
            "incremental fetch is not connected (complete={}, missing={})",
            connectivity.complete,
            connectivity.missing.len()
        )));
    }
    tracing::debug!(
        objects_checked = connectivity.objects_checked,
        connectivity_ms,
        "incremental fetch proved connectivity without response pack"
    );
    // An empty delta can still carry Git's requested connectivity proof.
    // Its kept pack must contain the tips before Git can consume that proof.
    let connectivity_lock = if plan.object_ids.is_empty() {
        crate::git::pack::create_connectivity_proof_pack(&git_dir, &ref_tips, view.root().digest())
            .await?
    } else {
        None
    };
    Ok(FetchBatchResult {
        connectivity_lock,
        connectivity_ok: true,
    })
}

fn configure_fetched_repository(git_dir: &std::path::Path) -> Result<()> {
    let repo_root = repo_root_from_git_dir(git_dir);
    if let Err(error) = crate::cmd::init::install_filter_driver(&repo_root) {
        tracing::warn!(%error, "failed to install filter driver after capsule-protocol fetch");
    }
    if let Err(error) = crate::cmd::init::ensure_crab_dir_excluded(&repo_root) {
        tracing::warn!(%error, "failed to exclude local Crab state after capsule-protocol fetch");
    }
    std::fs::create_dir_all(repo_root.join(".crab"))?;
    ensure_lazy_checkout_config_for_new_helper_repo(&repo_root);
    Ok(())
}

const MAX_REMOTE_HELPER_HAVE_TIPS: usize = 512;

fn local_fetch_have_tips(git_dir: &std::path::Path) -> Result<Vec<gix_hash::ObjectId>> {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(git_dir)
        .args(["for-each-ref", "--format=%(refname) %(objectname)"])
        .output()
        .map_err(CrabError::Io)?;
    if !output.status.success() {
        return Err(CrabError::Protocol(format!(
            "failed to read local fetch haves: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let mut refs = output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let line = std::str::from_utf8(line).ok()?.trim();
            let (name, object) = line.split_once(' ')?;
            let oid = gix_hash::ObjectId::from_hex(object.as_bytes()).ok()?;
            let priority = if name.starts_with("refs/remotes/") {
                0_u8
            } else if name.starts_with("refs/heads/") {
                1
            } else {
                2
            };
            Some((priority, name.to_owned(), oid))
        })
        .collect::<Vec<_>>();
    refs.sort_unstable_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    let mut seen = BTreeSet::new();
    Ok(refs
        .into_iter()
        .filter_map(|(_, _, oid)| seen.insert(oid.to_string()).then_some(oid))
        .take(MAX_REMOTE_HELPER_HAVE_TIPS)
        .collect())
}

fn local_fetch_thin_pack_eligible(git_dir: &std::path::Path) -> bool {
    if git_dir.join("shallow").exists() {
        return false;
    }
    let Ok(config) = std::fs::read_to_string(git_dir.join("config")) else {
        // An unreadable config cannot prove that the repository is complete;
        // fall back to a self-contained response rather than risk an
        // unresolvable external delta base.
        return false;
    };
    !config.lines().any(|line| {
        let line = line.trim();
        line.eq_ignore_ascii_case("promisor = true")
            || line.to_ascii_lowercase().starts_with("partialclone = ")
    })
}

async fn capsule_git_repository(
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    store: &crate::storage::store::Store,
    router: &StoreLayout,
    config: &crate::core::config::Config,
    runtime: &Arc<crab_remote_git::RemoteGitRuntime>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<crab_remote_git::RemoteGitRepository> {
    let bucket = store.as_storage().bucket_identity();
    let provider = format!("{:?}:{}:{}", bucket.cloud, bucket.host, bucket.container);
    let identity =
        crab_remote_git::RepositoryIdentity::new(provider, router.repo_prefix().to_owned(), 1)
            .map_err(CrabError::from)?;
    let options = crab_read::upload_pack_repository_options().map_err(CrabError::from)?;
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let repository = view
        .git_repository_from_store(
            layout,
            identity,
            Arc::clone(runtime),
            options,
            capsule_fetch_maximum(config),
            cancel,
            None,
        )
        .await?;
    // Every caller runs inside `fetch_packs`, whose session read admission
    // covers production and cache downloads. The lease makes identical
    // constrained fetches in other processes wait for one producer.
    Ok(repository.with_generated_pack_lease_provider(
        crate::git::upload_pack_wire::session_admitted_generated_pack_leases(
            Arc::clone(store.as_storage().inner()),
            router.repo_prefix().to_owned(),
        ),
    ))
}

async fn fetch_capsule_constrained_pack(
    router: &StoreLayout,
    capture: &crab_read::capsule_protocol::CapsuleRepositoryCapture,
    entries: &[FetchEntry],
    options: &HelperOptions,
    config: &crate::core::config::Config,
    cached_view: Option<crab_read::capsule_protocol::CapsuleRepositoryView>,
    runtime: &Arc<crab_remote_git::RemoteGitRuntime>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<()> {
    let store = router.store();
    let fetch_options = &options.fetch_options;
    let wants = entries
        .iter()
        .map(|entry| {
            gix_hash::ObjectId::from_hex(entry.sha.as_bytes()).map_err(|error| {
                CrabError::Protocol(format!(
                    "invalid constrained fetch ref tip {}: {error}",
                    entry.sha
                ))
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let view = open_capsule_fetch_view(capture, capsule_fetch_maximum(config), cached_view).await?;
    let advertisement = crab_read::capsule_ref_advertisement(&view, &config.transfer_hide_refs);
    let visible = advertisement
        .refs
        .iter()
        .map(|entry| (entry.ref_name.as_str(), entry.sha.as_str()))
        .collect::<BTreeMap<_, _>>();
    for entry in entries {
        if visible.get(entry.ref_name.as_str()).copied() != Some(entry.sha.as_str()) {
            return Err(CrabError::Protocol(format!(
                "fetch ref {} at {} is not visible in the pinned capsule-protocol root",
                entry.ref_name, entry.sha
            )));
        }
    }
    let visible_refs = advertisement
        .refs
        .iter()
        .map(|reference| reference.ref_name.clone())
        .collect::<Vec<_>>();
    let git_dir = super::discover::discover_common_git_dir()?;
    let existing_shallow = crate::git::shallow::read_shallow_file(&git_dir)
        .await?
        .into_iter()
        .map(|oid| {
            gix_hash::ObjectId::from_hex(oid.as_bytes()).map_err(|error| {
                CrabError::Protocol(format!("invalid local shallow boundary {oid}: {error}"))
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let full_depth = fetch_options.depth == Some(0);
    // Classic `fetch` carries no haves. A shallow client's ordinary fetch
    // offers its local tips, as protocol-v2 negotiation does; without them
    // Git's walk past merges resends history the client already holds.
    let shallow_negotiation = !existing_shallow.is_empty()
        && fetch_options.depth.is_none()
        && fetch_options.deepen_since.is_none()
        && fetch_options.deepen_not.is_empty()
        && !fetch_options.deepen_relative
        && options.filter.is_none();
    let request = crab_read::UploadPackRequest {
        wants,
        haves: if shallow_negotiation {
            local_fetch_have_tips(&git_dir)?
        } else {
            Vec::new()
        },
        shallow: (!full_depth)
            .then_some(existing_shallow.clone())
            .unwrap_or_default(),
        deepen: (!full_depth).then_some(fetch_options.depth).flatten(),
        deepen_since: (!full_depth)
            .then_some(fetch_options.deepen_since)
            .flatten(),
        deepen_not: (!full_depth)
            .then_some(fetch_options.deepen_not.clone())
            .unwrap_or_default(),
        deepen_relative: !full_depth && fetch_options.deepen_relative,
        include_tags: options.followtags,
        filter: options.filter.clone().unwrap_or_default(),
    };
    let repository = capsule_git_repository(&view, store, router, config, runtime, cancel).await?;
    let (pack, shallow, unshallow) =
        if fresh_constrained_clone(&request) && repository.shares_generated_responses() {
            let pack =
                shared_constrained_clone_pack(&repository, &view, &visible_refs, &request, cancel)
                    .await?;
            let shallow = pack.shallow_boundary().to_vec();
            (pack, shallow, Vec::new())
        } else {
            let visibility = view.git_visibility_index().await?;
            let native =
                crab_read::native_fetch(&repository, &visibility, &visible_refs, &request, cancel)
                    .await?;
            if let Some(selection) = native {
                let pack = repository
                    .generate_native_fetch_pack(&selection, cancel)
                    .await
                    .map_err(CrabError::from)?;
                let shallow = pack.shallow_boundary().to_vec();
                (pack, shallow, Vec::new())
            } else {
                let plan = crab_read::plan_upload_pack(
                    &repository,
                    &visibility,
                    &visible_refs,
                    &request,
                    cancel,
                )
                .await?;
                let pack = if crab_remote_git::RemoteGitRepository::shares_generated_pack(
                    plan.object_ids.len(),
                ) {
                    let authorization_digest = visibility
                        .authorization_digest_for_refs(visible_refs.iter().map(String::as_str));
                    let cache_key = repository.generated_pack_cache_key(
                        authorization_digest,
                        &plan.object_ids,
                        false,
                    );
                    repository
                        .generate_pack_cached(&plan.object_ids, cache_key, cancel)
                        .await
                } else {
                    repository.generate_pack(&plan.object_ids, cancel).await
                }
                .map_err(CrabError::from)?;
                (pack, plan.shallow, plan.unshallow)
            }
        };
    let pack_dir = git_dir.join("objects").join("pack");
    let _install_lock = crate::git::fetch::acquire_fetch_install_lock(&pack_dir).await?;
    let pack_kind = if options.filter.is_some() {
        "filtered"
    } else {
        "shallow"
    };
    let canonical_name = format!("{pack_kind}-{}", pack.checksum_hex());
    let pack_was_present = pack_dir
        .join(format!("pack-{canonical_name}.pack"))
        .exists()
        && pack_dir.join(format!("pack-{canonical_name}.idx")).exists();
    crate::git::pack::install_pack_file_locally_with_timeout(
        &pack_dir,
        pack.path(),
        &canonical_name,
        0,
    )
    .await?;
    let apply_result = async {
        crate::git::pack::validate_fetched_ref_tips(
            &git_dir,
            &entries
                .iter()
                .map(|entry| entry.sha.clone())
                .collect::<Vec<_>>(),
        )
        .await?;
        configure_fetched_repository(&git_dir)?;
        if options.filter.is_some() {
            install_promisor_sidecar(&pack_dir, &canonical_name).await?;
        }
        let mut boundary = existing_shallow.into_iter().collect::<BTreeSet<_>>();
        for oid in unshallow {
            boundary.remove(&oid);
        }
        boundary.extend(shallow);
        if full_depth || boundary.is_empty() {
            crate::git::shallow::remove_shallow_file(&git_dir).await?;
        } else {
            let boundary = boundary
                .into_iter()
                .map(|oid| oid.to_string())
                .collect::<Vec<_>>();
            crate::git::shallow::write_shallow_file(&git_dir, &boundary).await?;
        }
        Ok(())
    }
    .await;
    if let Err(error) = apply_result {
        if !pack_was_present
            && let Err(rollback_error) =
                crate::git::pack::rollback_installed_pack(&pack_dir, &canonical_name).await
        {
            return Err(CrabError::Internal(format!(
                "{error}; failed to roll back constrained fetch pack: {rollback_error}"
            )));
        }
        return Err(error);
    }
    tracing::info!(
        storage_protocol_version = 2,
        transport = "remote-helper-fetch",
        deepen = fetch_options.depth,
        deepen_since = fetch_options.deepen_since,
        deepen_not = fetch_options.deepen_not.len(),
        deepen_relative = fetch_options.deepen_relative,
        filter = %request.filter.canonical_spec(),
        planned_objects = pack.object_count(),
        transferred_bytes = pack.size(),
        "capsule-protocol constrained fetch installed generated pack"
    );
    Ok(())
}

/// Whether a constrained fetch is a fresh depth or filtered clone whose
/// response other identical clones can share.
///
/// Classic fetch sends no haves, so the response depends only on the wants,
/// depth, filter and tag following, never on the local object store.
fn fresh_constrained_clone(request: &crab_read::UploadPackRequest) -> bool {
    (request.deepen.is_some() || !matches!(request.filter, crab_read::UploadPackFilter::None))
        && request.haves.is_empty()
        && request.shallow.is_empty()
        && request.deepen_since.is_none()
        && request.deepen_not.is_empty()
        && !request.deepen_relative
}

/// Serve identical fresh depth or filtered clones from one response.
///
/// The key binds the pinned snapshot and the visible ref names, so waiters
/// skip the complete visibility proof that only the producer needs to plan.
async fn shared_constrained_clone_pack(
    repository: &crab_remote_git::RemoteGitRepository,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    visible_refs: &[String],
    request: &crab_read::UploadPackRequest,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<crab_remote_git::GeneratedPack> {
    let key = repository.generated_pack_request_cache_key(
        crate::git::upload_pack_wire::tip_bound_authorization_digest(visible_refs),
        constrained_clone_request_digest(request),
    );
    let producer = |producer_cancel: tokio_util::sync::CancellationToken| async move {
        let visibility = view.git_visibility_index().await?;
        if let Some(selection) = crab_read::native_fetch(
            repository,
            &visibility,
            visible_refs,
            request,
            &producer_cancel,
        )
        .await?
        {
            return Ok(repository
                .generate_native_fetch_pack(&selection, &producer_cancel)
                .await?);
        }
        let plan = crab_read::plan_upload_pack(
            repository,
            &visibility,
            visible_refs,
            request,
            &producer_cancel,
        )
        .await?;
        let pack = repository
            .generate_pack(&plan.object_ids, &producer_cancel)
            .await?;
        Ok::<_, CrabError>(pack.with_shallow_boundary(plan.shallow))
    };
    repository
        .generate_pack_request_cached(key, producer, cancel)
        .await
        .map_err(|error| match error {
            crab_remote_git::GeneratedPackRequestCacheError::Producer(error) => error,
            crab_remote_git::GeneratedPackRequestCacheError::Cache(error) => error.into(),
        })
}

fn constrained_clone_request_digest(request: &crab_read::UploadPackRequest) -> [u8; 32] {
    let mut wants = request.wants.clone();
    wants.sort_unstable();
    wants.dedup();
    let mut hash = blake3::Hasher::new();
    hash.update(b"crab.remote-helper.constrained-clone-request.v1\0");
    // A fresh clone never deepens by zero, so zero stands for no depth.
    hash.update(&request.deepen.unwrap_or_default().to_be_bytes());
    let filter = request.filter.canonical_spec();
    hash.update(&(filter.len() as u64).to_be_bytes());
    hash.update(filter.as_bytes());
    hash.update(&[u8::from(request.include_tags)]);
    hash.update(&(wants.len() as u64).to_be_bytes());
    for oid in wants {
        hash.update(oid.as_bytes());
    }
    *hash.finalize().as_bytes()
}

fn classify_raw_object_fetch(entries: &[FetchEntry]) -> Result<bool> {
    let raw_object_count = entries
        .iter()
        .filter(|entry| entry.sha == entry.ref_name)
        .count();
    if raw_object_count > 0 && raw_object_count != entries.len() {
        return Err(CrabError::Protocol(
            "raw object fetches cannot be mixed with ref fetches".to_owned(),
        ));
    }
    Ok(raw_object_count > 0)
}

async fn fetch_capsule_promisor_objects(
    router: &StoreLayout,
    capture: &crab_read::capsule_protocol::CapsuleRepositoryCapture,
    entries: &[FetchEntry],
    config: &crate::core::config::Config,
    filtered_promisor: bool,
    cached_view: Option<crab_read::capsule_protocol::CapsuleRepositoryView>,
    runtime: &Arc<crab_remote_git::RemoteGitRuntime>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<()> {
    let store = router.store();
    let started = std::time::Instant::now();
    let wants = entries
        .iter()
        .map(|entry| {
            gix_hash::ObjectId::from_hex(entry.sha.as_bytes()).map_err(|_| {
                CrabError::Protocol(format!(
                    "promisor fetch object ID is not a full SHA-1: {}",
                    entry.sha
                ))
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let view = open_capsule_fetch_view(capture, capsule_fetch_maximum(config), cached_view).await?;
    let advertisement = crab_read::capsule_ref_advertisement(&view, &config.transfer_hide_refs);
    let visible_refs = advertisement
        .refs
        .iter()
        .map(|reference| reference.ref_name.clone())
        .collect::<Vec<_>>();
    let visible_tips = advertisement
        .refs
        .iter()
        .flat_map(|reference| [Some(reference.sha.as_str()), reference.peeled.as_deref()])
        .flatten()
        .map(|oid| {
            gix_hash::ObjectId::from_hex(oid.as_bytes()).map_err(|error| CrabError::CorruptObject {
                path: router.repo_prefix().to_owned(),
                reason: format!("invalid advertised object ID {oid}: {error}"),
            })
        })
        .collect::<Result<std::collections::HashSet<_>>>()?;
    validate_raw_object_policy(
        &wants,
        &visible_tips,
        config.uploadpack_allow_any_sha_in_want,
        config.uploadpack_allow_tip_sha_in_want,
        config.uploadpack_allow_reachable_sha_in_want,
        filtered_promisor,
    )?;
    let repository = capsule_git_repository(&view, store, router, config, runtime, cancel).await?;
    let visibility = view.git_visibility_index().await?;
    let request = crab_read::UploadPackRequest {
        wants,
        filter: crab_read::UploadPackFilter::None,
        ..Default::default()
    };
    let plan =
        crab_read::plan_upload_pack(&repository, &visibility, &visible_refs, &request, cancel)
            .await?;
    let pack = repository
        .generate_pack(&plan.object_ids, cancel)
        .await
        .map_err(CrabError::from)?;
    tracing::info!(
        storage_protocol_version = 2,
        transport = "remote-helper-fetch",
        canonical_filter = "none",
        lazy = true,
        requested_objects = entries.len(),
        planned_objects = pack.object_count(),
        reconstructed_objects = pack.object_count(),
        transferred_bytes = pack.size(),
        lazy_fetch_latency_ms = started.elapsed().as_millis() as u64,
        "capsule-protocol promisor pack generated"
    );
    let git_dir = super::discover::discover_common_git_dir()?;
    let pack_dir = git_dir.join("objects").join("pack");
    let canonical_name = format!("promisor-{}", pack.checksum_hex());
    let pack_was_present = pack_dir
        .join(format!("pack-{canonical_name}.pack"))
        .exists()
        && pack_dir.join(format!("pack-{canonical_name}.idx")).exists();
    crate::git::pack::install_pack_file_locally_with_timeout(
        &pack_dir,
        pack.path(),
        &canonical_name,
        0,
    )
    .await?;
    if let Err(error) = install_promisor_sidecar(&pack_dir, &canonical_name).await {
        if !pack_was_present
            && let Err(rollback_error) =
                crate::git::pack::rollback_installed_pack(&pack_dir, &canonical_name).await
        {
            tracing::warn!(
                error = %rollback_error,
                pack = %canonical_name,
                "failed to roll back a promisor pack after sidecar installation failed"
            );
        }
        return Err(error);
    }
    tracing::debug!(
        objects = plan.object_ids.len(),
        pack = %canonical_name,
        "installed promised Git objects"
    );
    Ok(())
}

fn validate_raw_object_policy(
    wants: &[gix_hash::ObjectId],
    visible_tips: &std::collections::HashSet<gix_hash::ObjectId>,
    allow_any: bool,
    allow_tip: bool,
    allow_reachable: bool,
    filtered_promisor: bool,
) -> Result<()> {
    // A filter option identifies Git's lazy partial-clone object recovery.
    // Other exact-OID fetches are user wants and must obey upload-pack policy;
    // the catalog planner still proves visible-ref reachability afterward.
    if filtered_promisor || allow_any || allow_reachable {
        return Ok(());
    }
    if allow_tip && wants.iter().all(|want| visible_tips.contains(want)) {
        return Ok(());
    }
    Err(CrabError::Protocol(
        "raw object want is denied by upload-pack policy".to_owned(),
    ))
}

static PROMISOR_SIDECAR_COUNTER: AtomicU64 = AtomicU64::new(0);

async fn install_promisor_sidecar(pack_dir: &std::path::Path, canonical_name: &str) -> Result<()> {
    let sidecar = pack_dir.join(format!("pack-{canonical_name}.promisor"));
    if tokio::fs::try_exists(&sidecar).await? {
        return Ok(());
    }
    let suffix = PROMISOR_SIDECAR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temporary = pack_dir.join(format!(
        ".{canonical_name}.promisor.tmp-{}-{suffix}",
        std::process::id()
    ));
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .await?;
    if let Err(error) = file.write_all(b"").await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error.into());
    }
    if let Err(error) = file.sync_all().await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error.into());
    }
    if let Err(error) = tokio::fs::rename(&temporary, &sidecar).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        if tokio::fs::try_exists(&sidecar).await? {
            return Ok(());
        }
        return Err(error.into());
    }
    Ok(())
}

fn ensure_lazy_checkout_config_for_new_helper_repo(repo_root: &std::path::Path) {
    let config_path = repo_root.join(".crab").join("local.toml");
    if config_path.exists() {
        return;
    }

    if let Err(e) = crate::cmd::config::run_config_set_at("checkout.lazy", "true", &config_path) {
        tracing::warn!(
            path = %config_path.display(),
            error = %e,
            "failed to seed lazy checkout config after fetch"
        );
    } else {
        tracing::debug!(
            path = %config_path.display(),
            "seeded lazy checkout config after fetch"
        );
    }
}

/// Resolve a usable repo-root path from a discovered `git_dir`.
///
/// Prefer the current [`WorktreeContext`] so linked worktree private git dirs
/// resolve to the linked worktree root, not `$GIT_COMMON_DIR/worktrees`.
/// Falls back to the `gitdir` back-pointer and then the historical parent
/// logic for non-worktree test harnesses and partial repos.
///
/// Prior implementations returned `git_dir.parent().unwrap_or(&git_dir)`,
/// which produced an empty `PathBuf` when `git_dir == ".git"`. Passing
/// `""` as `current_dir` to a spawned subprocess fails with ENOENT on
/// POSIX, surfacing as the misleading "filter driver install failed"
/// warning during `git pull`.
fn repo_root_from_git_dir(git_dir: &std::path::Path) -> std::path::PathBuf {
    if let Ok(ctx) = crate::git::worktree::WorktreeContext::resolve() {
        let resolved_git_dir = absolute_git_dir_path(git_dir);
        if same_path(&ctx.per_worktree_git_dir, &resolved_git_dir) {
            return ctx.current_worktree_root;
        }
    }

    if let Some(root) = linked_worktree_root_from_git_dir(git_dir) {
        return root;
    }

    if git_dir.is_absolute() {
        return git_dir
            .parent()
            .map_or_else(|| git_dir.to_path_buf(), std::path::Path::to_path_buf);
    }

    if let Ok(canonical) = git_dir.canonicalize() {
        if let Some(parent) = canonical.parent() {
            return parent.to_path_buf();
        }
        return canonical;
    }

    // Last-resort fallback: the remote helper's cwd is the repo work tree
    // when git invokes it for a non-bare repository.
    std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
}

fn absolute_git_dir_path(git_dir: &std::path::Path) -> std::path::PathBuf {
    if git_dir.is_absolute() {
        return git_dir.to_path_buf();
    }
    std::env::current_dir().map_or_else(|_| git_dir.to_path_buf(), |cwd| cwd.join(git_dir))
}

fn same_path(left: &std::path::Path, right: &std::path::Path) -> bool {
    let left = left.canonicalize().unwrap_or_else(|_| left.to_path_buf());
    let right = right.canonicalize().unwrap_or_else(|_| right.to_path_buf());
    left == right
}

fn linked_worktree_root_from_git_dir(git_dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let gitdir_text = std::fs::read_to_string(git_dir.join("gitdir")).ok()?;
    let gitfile_path = std::path::PathBuf::from(gitdir_text.trim());
    let gitfile_path = if gitfile_path.is_absolute() {
        gitfile_path
    } else {
        git_dir.join(gitfile_path)
    };
    let root = gitfile_path.parent()?.to_path_buf();
    Some(root.canonicalize().unwrap_or(root))
}

#[cfg(test)]
#[path = "remote_helper_capture_tests.rs"]
mod capture_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test::git_repo::{CacheDirGuard, CleanGitEnvGuard, GIT_DIR_MUTEX, TEST_GIT_REPO};
    use std::io::Cursor;
    use std::sync::MutexGuard;
    use tokio::io::{AsyncReadExt, BufReader, duplex};

    #[test]
    fn cold_clone_probe_requires_existing_object_database() {
        let dir = tempfile::tempdir().unwrap();
        let git_dir = dir.path().join(".git");
        assert!(!local_git_object_store_is_empty_at(&git_dir));
        std::fs::create_dir(&git_dir).unwrap();
        assert!(!local_git_object_store_is_empty_at(&git_dir));
        std::fs::write(git_dir.join("objects"), b"not a directory").unwrap();
        assert!(!local_git_object_store_is_empty_at(&git_dir));
    }

    #[test]
    fn cold_clone_probe_allows_existing_empty_object_database() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("objects/pack")).unwrap();
        std::fs::create_dir_all(dir.path().join("objects/info")).unwrap();
        assert!(local_git_object_store_is_empty_at(dir.path()));
    }

    #[test]
    fn cold_clone_probe_rejects_local_objects_and_alternates() {
        let dir = tempfile::tempdir().unwrap();
        let objects = dir.path().join("objects");
        std::fs::create_dir_all(objects.join("pack")).unwrap();
        std::fs::create_dir_all(objects.join("info")).unwrap();
        let pack = objects.join("pack/input.pack");
        std::fs::write(&pack, b"local pack").unwrap();
        assert!(!local_git_object_store_is_empty_at(dir.path()));
        std::fs::remove_file(pack).unwrap();
        std::fs::create_dir(objects.join("ab")).unwrap();
        let loose = objects.join("ab/object");
        std::fs::write(&loose, b"local object").unwrap();
        assert!(!local_git_object_store_is_empty_at(dir.path()));
        std::fs::remove_file(loose).unwrap();
        std::fs::write(objects.join("info/alternates"), b"alternate-objects\n").unwrap();
        assert!(!local_git_object_store_is_empty_at(dir.path()));
    }

    struct DuplexIo {
        reader: BufReader<std::io::Cursor<Vec<u8>>>,
        writer: tokio::io::DuplexStream,
    }

    impl StdIo for DuplexIo {
        type Reader = BufReader<std::io::Cursor<Vec<u8>>>;
        type Writer = tokio::io::DuplexStream;

        fn split(self) -> (Self::Reader, Self::Writer) {
            (self.reader, self.writer)
        }
    }

    #[test]
    fn internal_bool_value_accepts_only_truthy_values() {
        for value in ["1", "true", "TRUE", "yes", "on", " on "] {
            assert!(internal_bool_value(value), "{value}");
        }

        for value in ["", "0", "false", "no", "off", "maybe"] {
            assert!(!internal_bool_value(value), "{value}");
        }
    }

    #[test]
    fn internal_agent_rebase_override_only_enables_ref_filtering() {
        let mut config = crate::core::config::Config::default();
        config.fetch_ref_filtering = false;
        apply_internal_remote_helper_overrides_for_agent_rebase(&mut config, true);
        assert!(config.fetch_ref_filtering);

        let mut config = crate::core::config::Config::default();
        config.fetch_ref_filtering = false;
        apply_internal_remote_helper_overrides_for_agent_rebase(&mut config, false);
        assert!(!config.fetch_ref_filtering);
    }

    fn test_url() -> gix_url::Url {
        gix_url::Url::from_bytes(b"crab://bucket/repo".into()).unwrap()
    }

    struct GitWorktreeGuard {
        _lock: MutexGuard<'static, ()>,
        prev_git_dir: Option<String>,
        prev_cwd: Option<std::path::PathBuf>,
    }

    impl GitWorktreeGuard {
        fn new() -> Self {
            let lock = GIT_DIR_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
            let prev_git_dir = std::env::var("GIT_DIR").ok();
            let prev_cwd = std::env::current_dir().ok();
            let worktree = TEST_GIT_REPO
                .git_dir
                .parent()
                .expect("test git repo must have a worktree");
            // SAFETY: access is serialised by GIT_DIR_MUTEX.
            unsafe { std::env::set_var("GIT_DIR", &TEST_GIT_REPO.git_dir) };
            std::env::set_current_dir(worktree).expect("set test git repo cwd");
            Self {
                _lock: lock,
                prev_git_dir,
                prev_cwd,
            }
        }
    }

    impl Drop for GitWorktreeGuard {
        fn drop(&mut self) {
            if let Some(cwd) = &self.prev_cwd {
                let _ = std::env::set_current_dir(cwd);
            }
            // SAFETY: access is serialised by GIT_DIR_MUTEX.
            match &self.prev_git_dir {
                Some(value) => unsafe { std::env::set_var("GIT_DIR", value) },
                None => unsafe { std::env::remove_var("GIT_DIR") },
            }
        }
    }

    pub(super) struct GitEnvCwdGuard {
        _lock: MutexGuard<'static, ()>,
        prev_git_dir: Option<String>,
        prev_git_work_tree: Option<String>,
        prev_git_common_dir: Option<String>,
        prev_cwd: Option<std::path::PathBuf>,
    }

    impl GitEnvCwdGuard {
        pub(super) fn set(
            cwd: &std::path::Path,
            git_dir: &std::path::Path,
            work_tree: &std::path::Path,
        ) -> Self {
            let lock = GIT_DIR_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
            let prev_git_dir = std::env::var("GIT_DIR").ok();
            let prev_git_work_tree = std::env::var("GIT_WORK_TREE").ok();
            let prev_git_common_dir = std::env::var("GIT_COMMON_DIR").ok();
            let prev_cwd = std::env::current_dir().ok();

            // SAFETY: access is serialised by GIT_DIR_MUTEX.
            unsafe {
                std::env::set_var("GIT_DIR", git_dir);
                std::env::set_var("GIT_WORK_TREE", work_tree);
                std::env::remove_var("GIT_COMMON_DIR");
            }
            std::env::set_current_dir(cwd).expect("set git cwd");

            Self {
                _lock: lock,
                prev_git_dir,
                prev_git_work_tree,
                prev_git_common_dir,
                prev_cwd,
            }
        }
    }

    impl Drop for GitEnvCwdGuard {
        fn drop(&mut self) {
            if let Some(cwd) = &self.prev_cwd {
                let _ = std::env::set_current_dir(cwd);
            }
            // SAFETY: access is serialised by GIT_DIR_MUTEX.
            unsafe {
                match &self.prev_git_dir {
                    Some(value) => std::env::set_var("GIT_DIR", value),
                    None => std::env::remove_var("GIT_DIR"),
                }
                match &self.prev_git_work_tree {
                    Some(value) => std::env::set_var("GIT_WORK_TREE", value),
                    None => std::env::remove_var("GIT_WORK_TREE"),
                }
                match &self.prev_git_common_dir {
                    Some(value) => std::env::set_var("GIT_COMMON_DIR", value),
                    None => std::env::remove_var("GIT_COMMON_DIR"),
                }
            }
        }
    }

    fn test_context(store: crate::storage::store::Store, prefix: &str) -> RemoteHelperContext {
        RemoteHelperContext {
            store,
            prefix: prefix.to_owned(),
            cache: SessionCache::new(crate::core::config::Config::default()),
            progress_mode: OutputMode::Text,
            jsonl_stderr_stream: None,
            invocation_url: format!("crab://bucket/{prefix}"),
            managed_repository: None,
            caching_store: None,
            replica_discovery_pending: false,
        }
    }

    async fn run_with_context(
        input: &str,
        context: RemoteHelperContext,
        cancel: tokio_util::sync::CancellationToken,
    ) -> (String, Result<()>) {
        let (writer_tx, mut writer_rx) = duplex(64 * 1024);
        let io = DuplexIo {
            reader: BufReader::new(Cursor::new(input.as_bytes().to_vec())),
            writer: writer_tx,
        };
        let mut output = Vec::new();
        let helper = run_remote_helper_with_context("origin", io, context, cancel);
        let reader = writer_rx.read_to_end(&mut output);
        let (helper_result, read_result) = tokio::join!(helper, reader);
        read_result.expect("read helper output");
        (
            String::from_utf8(output).expect("utf8 helper output"),
            helper_result,
        )
    }

    async fn initialize_test_remote(store: &crate::storage::store::Store, prefix: &str) {
        let router = StoreLayout::new(store.clone(), prefix.to_owned());
        crate::cmd::init::initialize_remote_repository_store(store, &router, "refs/heads/main")
            .await
            .expect("initialize canonical test remote");
    }

    async fn publish_capsule_test_refs(
        store: &crate::storage::store::Store,
        router: &StoreLayout,
        refs: &std::collections::BTreeMap<String, String>,
        head: &str,
    ) {
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let base = crab_write::capsule_protocol::initialize(&layout, &"9".repeat(64), head)
            .await
            .expect("initialize capsule-protocol test root");
        let edits = refs
            .iter()
            .map(|(name, oid)| {
                crab_metadata::capsule_protocol::CapsuleRefEdit::new(
                    name.clone(),
                    None,
                    Some(oid.clone()),
                    None,
                )
            })
            .collect();
        let transaction =
            crab_metadata::capsule_protocol::CapsuleTransaction::new(base.record().digest(), edits)
                .expect("build capsule-protocol test transaction");
        let capsule =
            crab_metadata::capsule_protocol::Capsule::build(&transaction, Vec::new(), Vec::new())
                .expect("build capsule-protocol test capsule");
        crab_write::capsule_protocol::publish(&layout, base, &transaction, capsule)
            .await
            .expect("publish capsule-protocol test refs");
    }

    /// Run the production protocol loop with a resolved in-memory context.
    async fn run(input: &str) -> String {
        let store = crate::storage::store::Store::new(std::sync::Arc::new(
            object_store::memory::InMemory::new(),
        ));
        initialize_test_remote(&store, "remote-helper-unit").await;
        let context = test_context(store, "remote-helper-unit");
        let (output, result) =
            run_with_context(input, context, tokio_util::sync::CancellationToken::new()).await;
        result.expect("remote helper protocol session");
        output
    }

    #[test]
    fn helper_config_does_not_read_an_unrelated_cwd_project() {
        let temporary = tempfile::tempdir().unwrap();
        let selected = temporary.path().join("selected");
        let unrelated = temporary.path().join("unrelated");
        std::fs::create_dir_all(&selected).unwrap();
        std::fs::create_dir_all(&unrelated).unwrap();
        run_git(&selected, &["init", "-q"]);
        std::fs::create_dir_all(selected.join(".crab")).unwrap();
        std::fs::write(
            selected.join(".crab/local.toml"),
            "[uploadpack]\nallowReachableSHA1InWant = true\n",
        )
        .unwrap();
        std::fs::write(unrelated.join("crab.toml"), "invalid = [").unwrap();
        let git_dir = selected.join(".git");
        let _guard = GitEnvCwdGuard::set(&unrelated, &git_dir, &selected);
        let config = resolve_remote_helper_config().unwrap();
        assert!(config.uploadpack_allow_reachable_sha_in_want);
    }

    #[test]
    fn metrics_paths_preserve_repository_relative_and_absolute_configuration() {
        let temporary = tempfile::tempdir().unwrap();
        let owner = temporary.path().join("selected");
        let absolute = temporary.path().join("absolute.json");
        for (path, enabled) in [
            ("metrics/state.json".to_owned(), true),
            (absolute.to_str().unwrap().to_owned(), true),
            ("disabled/state.json".to_owned(), false),
        ] {
            let config = crate::core::config::Config {
                perf_path: path.clone(),
                perf_persist: enabled,
                ..Default::default()
            };
            let mut cache = SessionCache::new(config);
            cache.metrics.add_bytes_uploaded(7);
            cache.persist_pending_metrics(&owner).unwrap();
            cache.metrics.add_bytes_uploaded(5);
            cache.persist_pending_metrics(&owner).unwrap();
            let output = owner.join(path);
            let actual = output.exists().then(|| {
                crate::core::metrics::load_metrics_summary(&output)
                    .unwrap()
                    .bytes_uploaded
            });
            assert_eq!(actual, enabled.then_some(12));
        }
    }

    #[tokio::test]
    async fn parse_only_rejection_does_not_create_cwd_telemetry() {
        let temporary = tempfile::tempdir().unwrap();
        let _guard = GitEnvCwdGuard::set(
            temporary.path(),
            &temporary.path().join(".git"),
            temporary.path(),
        );
        for (input, atomic_abort) in [
            ("push refs/tags/v1^{}:refs/tags/v1^{}\n\n", false),
            (
                "option atomic true\npush refs/heads/main:refs/heads/main\npush refs/tags/v1^{}:refs/tags/v1^{}\n\n",
                true,
            ),
        ] {
            let (writer, mut read) = duplex(64 * 1024);
            let io = DuplexIo {
                reader: BufReader::new(Cursor::new(input.as_bytes().to_vec())),
                writer,
            };
            let url = test_url();
            let helper = Box::pin(run_remote_helper(
                "origin",
                &url,
                io,
                tokio_util::sync::CancellationToken::new(),
            ));
            let mut bytes = Vec::new();
            let (result, received) = tokio::join!(helper, read.read_to_end(&mut bytes));
            result.unwrap();
            received.unwrap();
            let output = String::from_utf8(bytes).unwrap();
            assert_eq!(
                (
                    output.contains("bad-refname"),
                    output.contains("atomic-abort"),
                    temporary.path().join(".crab").exists()
                ),
                (true, atomic_abort, false)
            );
        }
    }

    #[tokio::test]
    async fn read_only_sessions_do_not_write_push_state() {
        let root = tempfile::tempdir().unwrap();
        let _guard = GitEnvCwdGuard::set(root.path(), &root.path().join(".git"), root.path());
        let store =
            crate::storage::store::Store::new(Arc::new(object_store::memory::InMemory::new()));
        initialize_test_remote(&store, "read-only-session").await;
        for (input, expected) in [
            ("list\n", "\n"),
            ("list for-push\n", "\n"),
            ("stateless-connect git-receive-pack\n", "fallback\n"),
        ] {
            let context = test_context(store.clone(), "read-only-session");
            let (output, result) =
                run_with_context(input, context, tokio_util::sync::CancellationToken::new()).await;
            result.unwrap();
            assert_eq!(
                (output.as_str(), root.path().join(".crab").exists()),
                (expected, false)
            );
        }
    }

    #[tokio::test]
    async fn actual_push_requires_a_captured_repository_owner() {
        let batch = Batch::Push(vec![PushItem::Spec(PushSpec {
            force: false,
            src: "refs/heads/main".into(),
            dst: "refs/heads/main".into(),
        })]);
        let mut cache = SessionCache::new(crate::core::config::Config::default());
        let mut writer = Vec::new();
        let cancel = tokio_util::sync::CancellationToken::new();
        let result = dispatch_batch(
            &batch,
            &HelperOptions::default(),
            &mut writer,
            None,
            &PushStaging::Missing,
            "",
            &mut cache,
            "origin",
            None,
            OutputMode::Text,
            None,
            None,
            None,
            None,
            &cancel,
        )
        .await;
        assert!(
            matches!(result, Err(CrabError::Protocol(message)) if message == "push batch has no local repository owner")
                && writer.is_empty()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn push_telemetry_stays_with_the_selected_repository() {
        let temporary = tempfile::tempdir().unwrap();
        let selected = temporary.path().join("selected");
        let unrelated = temporary.path().join("unrelated");
        std::fs::create_dir_all(&selected).unwrap();
        std::fs::create_dir_all(&unrelated).unwrap();
        run_git(&selected, &["init", "-q", "-b", "main"]);
        run_git(
            &selected,
            &["config", "user.email", "audit@example.invalid"],
        );
        run_git(&selected, &["config", "user.name", "Telemetry test"]);
        std::fs::write(selected.join("base.txt"), b"selected repository bytes").unwrap();
        run_git(&selected, &["add", "."]);
        run_git(&selected, &["commit", "-qm", "seed"]);
        let git_dir = selected.join(".git");
        let _guard = GitEnvCwdGuard::set(&unrelated, &git_dir, &selected);
        let store =
            crate::storage::store::Store::new(Arc::new(object_store::memory::InMemory::new()));
        initialize_test_remote(&store, "telemetry-owner").await;
        let context = test_context(store, "telemetry-owner");
        let (output, result) = Box::pin(run_with_context(
            "push refs/heads/main:refs/heads/main\n\n",
            context,
            tokio_util::sync::CancellationToken::new(),
        ))
        .await;
        result.unwrap();
        assert_eq!(
            (
                output,
                selected.join(".crab/perf-state.json").is_file(),
                selected.join(default_log_path()).is_file(),
                unrelated.join(".crab").exists()
            ),
            ("ok refs/heads/main\n\n".to_owned(), true, true, false),
        );
    }

    #[tokio::test]
    async fn helper_exit_closes_its_owned_git_runtime() {
        for (input, cancelled) in [("", false), ("unknown-command\n", false), ("", true)] {
            let store =
                crate::storage::store::Store::new(Arc::new(object_store::memory::InMemory::new()));
            let prefix = "helper-runtime-shutdown";
            let layout =
                crab_storage::StoreLayout::new(store.as_storage().clone(), prefix.to_owned());
            crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
                .await
                .unwrap();
            let context = test_context(store.clone(), prefix);
            let view = crab_read::capsule_protocol::open_view(
                &layout,
                crab_read::capsule_protocol::CapsuleReadLimits {
                    max_capsule_bytes: 8 * 1024 * 1024,
                    max_frontier_bytes: 8 * 1024 * 1024,
                },
            )
            .await
            .unwrap();
            let repository = view
                .git_repository_from_store(
                    layout,
                    crab_remote_git::RepositoryIdentity::new("memory", prefix, 1).unwrap(),
                    Arc::clone(&context.cache.git_runtime),
                    crab_remote_git::RepositoryOptions::default(),
                    8 * 1024 * 1024,
                    &tokio_util::sync::CancellationToken::new(),
                    None,
                )
                .await
                .unwrap();
            let cancellation = tokio_util::sync::CancellationToken::new();
            if cancelled {
                cancellation.cancel();
            }
            let (_, result) = run_with_context(input, context, cancellation).await;
            assert_eq!(result.is_ok(), input.is_empty() && !cancelled);
            let operation = repository
                .operation(
                    crab_remote_git::OperationKind::Repository,
                    &tokio_util::sync::CancellationToken::new(),
                )
                .await;
            let closed = matches!(operation, Err(crab_remote_git::Error::Cancelled));
            if let Ok(operation) = operation {
                operation.finish(Ok(())).await.unwrap();
            }
            assert!(
                closed,
                "helper exit left its runtime open: {input:?}, cancelled={cancelled}"
            );
        }
    }

    #[tokio::test]
    async fn capabilities_response() {
        let output = run("capabilities\n").await;
        let expected = format!(
            "fetch\npush\noption\ncheck-connectivity\nshallow\nstateless-connect\nagent=crab/{}\n\n",
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(output, expected);
    }

    #[tokio::test]
    async fn option_progress_true() {
        let output = run("option progress true\n").await;
        assert_eq!(output, "ok\n");
    }

    #[tokio::test]
    async fn option_progress_false() {
        let output = run("option progress false\n").await;
        assert_eq!(output, "ok\n");
    }

    #[tokio::test]
    async fn option_verbosity() {
        let output = run("option verbosity 2\n").await;
        assert_eq!(output, "ok\n");
    }

    #[tokio::test]
    async fn option_unknown_yields_unsupported() {
        let output = run("option foobar baz\n").await;
        assert_eq!(output, "unsupported\n");
    }

    #[tokio::test]
    async fn list_returns_empty_stub() {
        let output = run("list\n").await;
        assert_eq!(output, "\n");
    }

    #[tokio::test]
    async fn list_for_push_returns_empty_stub() {
        let output = run("list for-push\n").await;
        assert_eq!(output, "\n");
    }

    #[tokio::test]
    async fn push_discovery_revalidates_selected_heads_after_one_inventory() {
        use crab_metadata::capsule_protocol::{Capsule, CapsuleRefEdit, CapsuleTransaction};
        use crab_storage::{StorageObservation, StorageObserver, StorageOperation, StorageOutcome};
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Default)]
        struct Lists(AtomicUsize);
        impl StorageObserver for Lists {
            fn started(&self, _operation: StorageOperation) {}
            fn finished(&self, observation: StorageObservation) {
                if observation.operation == StorageOperation::List
                    && observation.outcome == StorageOutcome::Success
                {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
        let lists = Arc::new(Lists::default());
        let raw = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
            .with_storage_observer(lists.clone());
        let store = crate::storage::store::Store::from_storage(raw);
        let router = StoreLayout::new(store.clone(), "push-discovery".to_owned());
        let name = "refs/heads/main";
        let first_oid = "2".repeat(40);
        let refs = std::collections::BTreeMap::from([
            (name.to_owned(), first_oid.clone()),
            ("refs/heads/feature".to_owned(), "3".repeat(40)),
        ]);
        publish_capsule_test_refs(&store, &router, &refs, name).await;
        lists.0.store(0, Ordering::SeqCst);
        let (_, advertised) = read_remote_refs_for_push_with_snapshot(&store, &router, &[], None)
            .await
            .unwrap();
        assert_eq!(advertised.refs(), &refs);
        assert_eq!(lists.0.load(Ordering::SeqCst), 1);
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let winner = CapsuleTransaction::new(
            advertised.root_snapshot().record().digest(),
            vec![CapsuleRefEdit::new(
                name,
                Some(first_oid.clone()),
                Some("3".repeat(40)),
                None,
            )],
        )
        .unwrap();
        let capsule = Capsule::build(&winner, Vec::new(), Vec::new()).unwrap();
        crab_write::capsule_protocol::publish(
            &layout,
            advertised.root_snapshot().clone(),
            &winner,
            capsule,
        )
        .await
        .unwrap();
        let late = CapsuleTransaction::new(
            advertised.root_snapshot().record().digest(),
            vec![CapsuleRefEdit::new(
                name,
                Some(first_oid),
                Some("4".repeat(40)),
                None,
            )],
        )
        .unwrap();
        let capsule = Capsule::build(&late, Vec::new(), Vec::new()).unwrap();
        let error = crab_write::capsule_protocol::publish_with_ref_head_bases(
            &layout,
            advertised.root_snapshot().clone(),
            &late,
            capsule,
            advertised.push_ref_head_bases(),
        )
        .await
        .expect_err("publication must revalidate the selected expected old value");
        assert!(matches!(error, crab_write::WriteError::RefChanged { .. }));
    }

    #[tokio::test]
    async fn list_session_does_not_open_a_damaged_staging_index() {
        let temporary = tempfile::tempdir().expect("tempdir");
        let repo = temporary.path();
        run_git(repo, &["init", "-q"]);
        let staging = repo.join(".crab/staging");
        std::fs::create_dir_all(&staging).expect("create staging directory");
        std::fs::write(staging.join("index.db"), b"not a SQLite database")
            .expect("write damaged index");
        let _git_guard = GitEnvCwdGuard::set(repo, &repo.join(".git"), repo);
        assert!(PushStaging::open(staging).await.is_err());
        let store =
            crate::storage::store::Store::new(Arc::new(object_store::memory::InMemory::new()));
        initialize_test_remote(&store, "damaged-staging-read").await;
        let context = test_context(store, "damaged-staging-read");

        let (output, result) = run_with_context(
            "list\nlist for-push\n",
            context,
            tokio_util::sync::CancellationToken::new(),
        )
        .await;

        result.expect("read-only sessions must ignore local staging damage");
        assert_eq!(output, "\n\n");
    }

    #[test]
    fn list_for_push_reads_write_authoritative_refs() {
        assert_eq!(list_read_authority(true), ListReadAuthority::Primary);
        assert_eq!(
            list_read_authority(false),
            ListReadAuthority::ReplicaEligible
        );
    }

    #[tokio::test]
    async fn read_only_list_batch_uses_selected_replica_refs() {
        let (primary_store, _primary_router) = memory_store_with_manifest(
            "refs/heads/main",
            "1111111111111111111111111111111111111111",
        )
        .await;
        let (replica_store, replica_router) = memory_store_with_manifest_at_prefix(
            "replica/repo",
            "refs/heads/main",
            "2222222222222222222222222222222222222222",
        )
        .await;
        let config = config_with_read_replica();
        let cancel = tokio_util::sync::CancellationToken::new();

        let selected = read_store_for_list_batch_with_selector(
            &primary_store,
            "org/repo",
            None,
            Some("crab://primary/org/repo"),
            &config,
            false,
            &cancel,
            move |_, _, _| {
                let replica_store = replica_store.clone();
                let replica_router = replica_router.clone();
                async move {
                    let layout = crab_storage::StoreLayout::new(
                        replica_store.as_storage().clone(),
                        replica_router.repo_prefix().to_owned(),
                    );
                    let capsule_root = crab_metadata::capsule_protocol::load_root(&layout).await?;
                    Ok(crate::replication::ReadStoreSelection {
                        view_retention: None,
                        capsule_root,
                        store: replica_store,
                        router: replica_router,
                        source: crate::replication::ReadSource::Replica {
                            name: "west".into(),
                        },
                    })
                }
            },
        )
        .await
        .expect("select rooted read store");
        let read_store = selected.store;
        let router = selected.router;

        let output = read_remote_refs(&read_store, &router, &[])
            .await
            .expect("read replica refs");

        assert_eq!(
            output.refs[0].sha,
            "2222222222222222222222222222222222222222"
        );
    }

    #[tokio::test]
    async fn list_for_push_batch_skips_replica_selector() {
        let (primary_store, _primary_router) = memory_store_with_manifest(
            "refs/heads/main",
            "3333333333333333333333333333333333333333",
        )
        .await;
        let config = crate::core::config::Config::default();
        let cancel = tokio_util::sync::CancellationToken::new();

        let selected = read_store_for_list_batch_with_selector(
            &primary_store,
            "org/repo",
            None,
            Some("crab://primary/org/repo"),
            &config,
            true,
            &cancel,
            |_, _, _| async {
                Err(CrabError::Internal(
                    "list for-push must not select a read replica".into(),
                ))
            },
        )
        .await
        .expect("select rooted read store");
        let read_store = selected.store;
        let router = selected.router;

        let output = read_remote_refs(&read_store, &router, &[])
            .await
            .expect("read primary refs");

        assert_eq!(
            output.refs[0].sha,
            "3333333333333333333333333333333333333333"
        );
    }

    #[tokio::test]
    async fn scoped_managed_list_skips_direct_replica_selection() {
        let (primary_store, _primary_router) = memory_store_with_manifest(
            "refs/heads/main",
            "5555555555555555555555555555555555555555",
        )
        .await;
        let primary_store = primary_store.with_storage_scope(crab_types::storage::StorageScope {
            repo_prefix: "org/repo".to_owned(),
            global_prefix: "org/repo/.crab".to_owned(),
            source_repo: "org/repo".to_owned(),
            scope_hash: "5".repeat(64),
        });
        let config = crate::core::config::Config::default();
        let cancel = tokio_util::sync::CancellationToken::new();

        let selected = read_store_for_list_batch_with_selector(
            &primary_store,
            "org/repo",
            None,
            Some("crab://crab.crab.test/acme/models"),
            &config,
            false,
            &cancel,
            |_, _, _| async {
                Err(CrabError::Internal(
                    "managed store must not enter direct replica selection".into(),
                ))
            },
        )
        .await
        .expect("select rooted read store");
        let read_store = selected.store;
        let router = selected.router;

        let output = read_remote_refs(&read_store, &router, &[])
            .await
            .expect("read scoped primary refs");

        assert_eq!(
            output.refs[0].sha,
            "5555555555555555555555555555555555555555"
        );
        assert_eq!(router.global_prefix(), "org/repo/.crab");
    }

    #[tokio::test]
    async fn direct_read_without_replicas_uses_resolved_primary_store() {
        let (primary_store, _primary_router) = memory_store_with_manifest(
            "refs/heads/main",
            "7777777777777777777777777777777777777777",
        )
        .await;
        let config = crate::core::config::Config::default();
        let cancel = tokio_util::sync::CancellationToken::new();
        let selector_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let selector_called_in_closure = std::sync::Arc::clone(&selector_called);

        let selected = read_store_for_batch_with_selector(
            &primary_store,
            "org/repo",
            None,
            Some("crab://primary/org/repo"),
            &config,
            &cancel,
            move |_, _, _| {
                selector_called_in_closure.store(true, std::sync::atomic::Ordering::SeqCst);
                async { Err(CrabError::Internal("selector must not run".into())) }
            },
        )
        .await
        .expect("select rooted read store");
        let read_store = selected.store;
        let router = selected.router;

        let output = read_remote_refs(&read_store, &router, &[])
            .await
            .expect("read resolved primary refs");

        assert!(!selector_called.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            output.refs[0].sha,
            "7777777777777777777777777777777777777777"
        );
    }

    #[tokio::test]
    async fn protocol_v2_read_store_is_selected_once_and_pinned() {
        let (primary_store, _primary_router) = memory_store_with_manifest(
            "refs/heads/main",
            "1111111111111111111111111111111111111111",
        )
        .await;
        let (replica_store, replica_router) = memory_store_with_manifest_at_prefix(
            "replica/repo",
            "refs/heads/main",
            "2222222222222222222222222222222222222222",
        )
        .await;
        let config = config_with_read_replica();
        let cancel = tokio_util::sync::CancellationToken::new();
        let selector_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut pinned = None;

        for attempt in 0..2 {
            let selector_calls = std::sync::Arc::clone(&selector_calls);
            let replica_store = replica_store.clone();
            let replica_router = replica_router.clone();
            let selected = pinned_read_store_for_batch_with_selector(
                &mut pinned,
                &primary_store,
                "org/repo",
                None,
                Some("crab://primary/org/repo"),
                &config,
                &cancel,
                move |_, _, _| async move {
                    selector_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let layout = crab_storage::StoreLayout::new(
                        replica_store.as_storage().clone(),
                        replica_router.repo_prefix().to_owned(),
                    );
                    let capsule_root = crab_metadata::capsule_protocol::load_root(&layout).await?;
                    Ok(crate::replication::ReadStoreSelection {
                        view_retention: None,
                        capsule_root,
                        store: replica_store,
                        router: replica_router,
                        source: crate::replication::ReadSource::Replica {
                            name: "west".into(),
                        },
                    })
                },
            )
            .await
            .expect("select rooted read store");
            let read_store = selected.store;
            let router = selected.router;
            let (output, _) = read_remote_refs_payload_free_with_snapshot(
                &read_store,
                &router,
                &[],
                Some(selected.capsule_root),
            )
            .await
            .expect("read pinned replica refs");
            assert_eq!(
                output.refs[0].sha,
                "2222222222222222222222222222222222222222"
            );
            assert_eq!(router.repo_prefix(), "replica/repo");
            if attempt == 0 {
                read_store
                    .delete(&router.capsule_root_path())
                    .await
                    .expect("remove mutable root after capture");
            }
        }

        assert_eq!(selector_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn replica_read_advertisement_cannot_supply_push_admission() {
        let (primary, _) = memory_store_with_manifest("refs/heads/main", &"1".repeat(40)).await;
        let (replica, router) = memory_store_with_manifest_at_prefix(
            "replica/repo",
            "refs/heads/main",
            &"2".repeat(40),
        )
        .await;
        let layout = crab_storage::StoreLayout::new(
            replica.as_storage().clone(),
            router.repo_prefix().to_owned(),
        );
        let capsule_root = crab_metadata::capsule_protocol::load_root(&layout)
            .await
            .expect("replica root");
        let mut context = test_context(primary, "org/repo");
        context.cache.read_repository = Some(crate::replication::ReadStoreSelection {
            view_retention: None,
            store: replica,
            router,
            capsule_root,
            source: crate::replication::ReadSource::Replica {
                name: "west".to_owned(),
            },
        });
        let (output, result) = run_with_context(
            "list\n\nlist for-push\n\n",
            context,
            tokio_util::sync::CancellationToken::new(),
        )
        .await;
        result.expect("read and push advertisements");
        let refs = output
            .lines()
            .filter(|line| line.ends_with(" refs/heads/main"))
            .collect::<Vec<_>>();
        assert_eq!(
            refs,
            vec![
                format!("{} refs/heads/main", "2".repeat(40)),
                format!("{} refs/heads/main", "1".repeat(40))
            ]
        );
    }

    #[tokio::test]
    async fn protocol_v2_cache_facade_reads_from_selected_store() {
        let (selected_store, _) = memory_store_with_manifest(
            "refs/heads/main",
            "2222222222222222222222222222222222222222",
        )
        .await;
        let unique = tempfile::tempdir().expect("temporary path");
        let suffix = unique
            .path()
            .file_name()
            .expect("temporary path name")
            .to_string_lossy();
        let path = object_store::path::Path::from(format!(
            "org/repo/.crab/git/packs/selected-read-{suffix}.pack"
        ));
        let expected = bytes::Bytes::from_static(b"selected replica pack");
        selected_store
            .put(&path, expected.clone())
            .await
            .expect("write selected replica pack");

        let facade = cache_aware_storage_for_selected_read(
            &selected_store,
            &crate::core::config::CacheConfig::default(),
        );
        let (actual, _) = facade
            .get_with_etag(&path)
            .await
            .expect("read selected replica pack through cache facade");

        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn fetch_batch_accepts_refs_from_selected_replica_manifest() {
        let _guard = GitWorktreeGuard::new();
        let replica_tip = TEST_GIT_REPO.commit_sha.clone();
        let (primary_store, _primary_router) = memory_store_with_manifest(
            "refs/heads/main",
            "4444444444444444444444444444444444444444",
        )
        .await;
        let (replica_store, replica_router) =
            memory_store_with_manifest("refs/heads/main", &replica_tip).await;
        let options = HelperOptions {
            check_connectivity: true,
            ..HelperOptions::default()
        };
        let mut cache = fetch_test_cache_with_replica();
        let cancel = tokio_util::sync::CancellationToken::new();
        let entries = vec![FetchEntry {
            sha: replica_tip,
            ref_name: "refs/heads/main".into(),
        }];
        let mut writer = Vec::new();

        dispatch_fetch_batch_with_selector(
            &entries,
            &options,
            &mut writer,
            Some(&primary_store),
            "org/repo",
            &mut cache,
            Some("crab://primary/org/repo"),
            &cancel,
            move |_, _, _| {
                let replica_store = replica_store.clone();
                let replica_router = replica_router.clone();
                async move {
                    let layout = crab_storage::StoreLayout::new(
                        replica_store.as_storage().clone(),
                        replica_router.repo_prefix().to_owned(),
                    );
                    let capsule_root = crab_metadata::capsule_protocol::load_root(&layout).await?;
                    Ok(crate::replication::ReadStoreSelection {
                        view_retention: None,
                        capsule_root,
                        store: replica_store,
                        router: replica_router,
                        source: crate::replication::ReadSource::Replica {
                            name: "west".into(),
                        },
                    })
                }
            },
        )
        .await
        .expect("fetch batch");

        let output = String::from_utf8(writer).expect("utf8 output");
        let mut lines = output.lines();
        let keep_path = lines
            .next()
            .and_then(|line| line.strip_prefix("lock "))
            .map(std::path::PathBuf::from)
            .expect("fetch response must identify its connectivity proof pack");
        assert!(keep_path.is_file());
        assert!(keep_path.with_extension("idx").is_file());
        assert_eq!(lines.next(), Some("connectivity-ok"));
        assert_eq!(lines.next(), Some(""));
        assert_eq!(lines.next(), None);
        let mut repeated = Vec::new();
        dispatch_fetch_batch_with_selector(
            &entries,
            &options,
            &mut repeated,
            Some(&primary_store),
            "org/repo",
            &mut cache,
            Some("crab://primary/org/repo"),
            &cancel,
            |_, _, _| async {
                Err(CrabError::Internal(
                    "read source must remain pinned".to_owned(),
                ))
            },
        )
        .await
        .expect("repeat fetch from the admitted replica without selecting again");
    }

    #[tokio::test]
    async fn fetch_batch_selector_failure_uses_primary_root_policy() {
        let _guard = GitWorktreeGuard::new();
        let (primary_store, _primary_router) = memory_store_with_manifest(
            "refs/heads/main",
            "6666666666666666666666666666666666666666",
        )
        .await;
        let options = HelperOptions::default();
        let mut cache = fetch_test_cache_with_replica();
        let cancel = tokio_util::sync::CancellationToken::new();
        let entries = vec![FetchEntry {
            sha: "7777777777777777777777777777777777777777".into(),
            ref_name: "refs/heads/main".into(),
        }];
        let mut writer = Vec::new();

        let error = dispatch_fetch_batch_with_selector(
            &entries,
            &options,
            &mut writer,
            Some(&primary_store),
            "org/repo",
            &mut cache,
            Some("crab://primary/org/repo"),
            &cancel,
            |_, _, _| async {
                Err(CrabError::Internal(
                    "replica selection unavailable in test".into(),
                ))
            },
        )
        .await
        .expect_err("unadvertised object must fail closed");

        assert!(matches!(error, CrabError::Protocol(message) if message.contains("not visible")));
        assert!(writer.is_empty());
    }

    #[tokio::test]
    async fn fetch_store_selection_does_not_fall_back_after_replica_authorization_denial() {
        let (primary_store, _) = memory_store_with_manifest(
            "refs/heads/main",
            "6666666666666666666666666666666666666666",
        )
        .await;
        let config = config_with_read_replica();
        let cancel = tokio_util::sync::CancellationToken::new();

        let result = read_store_for_batch_with_selector(
            &primary_store,
            "org/repo",
            None,
            Some("crab://primary/org/repo"),
            &config,
            &cancel,
            |_, _, _| async {
                Err(CrabError::AuthFailed {
                    path: "replica viewer".into(),
                })
            },
        )
        .await;

        assert!(matches!(result, Err(CrabError::AuthFailed { path }) if path == "replica viewer"));
    }

    async fn memory_store_with_manifest(
        ref_name: &str,
        sha: &str,
    ) -> (crate::storage::store::Store, StoreLayout) {
        memory_store_with_manifest_at_prefix("org/repo", ref_name, sha).await
    }

    async fn memory_store_with_manifest_at_prefix(
        prefix: &str,
        ref_name: &str,
        sha: &str,
    ) -> (crate::storage::store::Store, StoreLayout) {
        use crate::metadata::manifest::{Manifest, create_manifest};
        use crate::storage::store::Store;
        use object_store::memory::InMemory;
        use std::collections::BTreeMap;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), prefix.to_owned());
        let refs = BTreeMap::from([(ref_name.to_owned(), sha.to_owned())]);
        publish_capsule_test_refs(&store, &router, &refs, ref_name).await;
        let mut manifest = Manifest {
            version: crate::metadata::manifest::MANIFEST_VERSION,
            generation: 1,
            created_at: "2026-06-16T00:00:00Z".to_owned(),
            pusher: None,
            session_id: "remote-helper-test".to_owned(),
            refs,
            peeled_refs: BTreeMap::new(),
            head: ref_name.to_owned(),
            shard_index_hash: String::new(),
            pack_index_hash: String::new(),
            git_validation_digest: String::new(),
            commit_graph_hash: None,
            path_state_hash: None,
            ref_registry_hash: None,
        };
        manifest.seal_git_validation();
        crate::core::remote_layout::initialize(&store, &router)
            .await
            .unwrap();
        create_manifest(&store, &router, &manifest)
            .await
            .expect("write manifest");
        (store, router)
    }

    #[tokio::test]
    async fn remote_fetch_store_uses_the_admitted_manifest_snapshot() {
        let (store, router) = memory_store_with_manifest(
            "refs/heads/main",
            "6666666666666666666666666666666666666666",
        )
        .await;
        let (admitted, etag) = crate::metadata::manifest::read_manifest(&store, &router)
            .await
            .expect("read admitted manifest");
        let fetch_store = RemoteFetchStore::new(
            store.clone(),
            router.clone(),
            admitted.generation,
            Vec::new(),
            None,
        );

        let mut newer = admitted;
        newer.generation += 1;
        newer.seal_git_validation();
        crate::metadata::manifest::write_manifest_cas(&store, &router, &newer, &etag)
            .await
            .expect("advance remote manifest");

        let pack_list = fetch_store
            .load_pack_list()
            .await
            .expect("load admitted pack list");
        assert_eq!(pack_list.generation, 1);
    }

    #[tokio::test]
    async fn remote_fetch_store_rejects_missing_empty_and_corrupt_pack_index() {
        let (store, router) = memory_store_with_manifest(
            "refs/heads/main",
            "6666666666666666666666666666666666666666",
        )
        .await;
        let (manifest, _) = crate::metadata::manifest::read_manifest(&store, &router)
            .await
            .expect("read manifest");
        let pack_id = "a".repeat(64);
        let fetch_store = RemoteFetchStore::new(
            store.clone(),
            router.clone(),
            manifest.generation,
            vec![PackManifestEntry {
                pack_id: pack_id.clone(),
                size: 1024,
                content_hash: pack_id.clone(),
                ref_tips: Vec::new(),
                object_count: 1,
            }],
            None,
        );

        let missing = fetch_store
            .validate_pack_index(&pack_id)
            .await
            .expect_err("missing remote index must fail fetch");
        assert!(matches!(
            missing,
            CrabError::NotFound { path } if path == router.pack_index_path(&pack_id).as_ref()
        ));

        store
            .put_overwrite(&router.pack_index_path(&pack_id), bytes::Bytes::new())
            .await
            .expect("write empty index");
        let empty = fetch_store
            .validate_pack_index(&pack_id)
            .await
            .expect_err("empty remote index must fail fetch");
        assert!(matches!(
            empty,
            CrabError::CorruptObject { path, .. }
                if path == router.pack_index_path(&pack_id).as_ref()
        ));

        store
            .put_overwrite(
                &router.pack_index_path(&pack_id),
                bytes::Bytes::from_static(b"not a git pack index"),
            )
            .await
            .expect("write corrupt index");
        let corrupt = fetch_store
            .validate_pack_index(&pack_id)
            .await
            .expect_err("non-empty corrupt remote index must fail fetch");
        assert!(matches!(
            corrupt,
            CrabError::CorruptObject { path, .. }
                if path == router.pack_index_path(&pack_id).as_ref()
        ));
    }

    pub(super) fn run_git(repo: &std::path::Path, args: &[&str]) -> Vec<u8> {
        run_git_with_env(repo, args, &[])
    }

    fn run_git_with_env(repo: &std::path::Path, args: &[&str], envs: &[(&str, String)]) -> Vec<u8> {
        let mut command = std::process::Command::new("git");
        command
            .args(args)
            .current_dir(repo)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR");
        for (key, value) in envs {
            command.env(key, value);
        }
        let output = command.output().expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    pub(super) fn git_object_exists(repo: &std::path::Path, object: &str) -> bool {
        std::process::Command::new("git")
            .args(["cat-file", "-e", object])
            .current_dir(repo)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .status()
            .expect("spawn git cat-file")
            .success()
    }

    fn deterministic_bytes(size: usize) -> Vec<u8> {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut data = Vec::with_capacity(size);
        for _ in 0..size {
            state ^= state << 7;
            state ^= state >> 9;
            state = state.wrapping_mul(0xbf58_476d_1ce4_e5b9);
            data.push((state >> 32) as u8);
        }
        data
    }

    async fn stage_content(
        staging_root: std::path::PathBuf,
        tracked_path: &std::path::Path,
        content: &[u8],
        prepare_xorb: bool,
        existing_candidates: Option<
            &std::collections::HashMap<
                crab_xet::hash::MerkleHash,
                crab_staging::push_plan::ExistingChunkCandidate,
            >,
        >,
    ) -> crab_types::pointer::Pointer {
        use crab_staging::StagingArea;
        use crab_types::pointer::Pointer;
        use crab_xet::chunker::GearChunker;
        use crab_xet::hash::{MerkleHash, compute_data_hash};

        let raw_file_hash = *blake3::hash(content).as_bytes();
        let file_hash = MerkleHash::from(raw_file_hash);
        let mut chunker = GearChunker::new();
        let mut chunks = chunker.feed(content);
        if let Some(last) = chunker.finalize() {
            chunks.push(last);
        }

        let staging = StagingArea::open(staging_root).await.expect("open staging");
        staging
            .pre_register_file(&file_hash, content.len() as u64)
            .expect("pre-register file");

        let batch: Vec<(MerkleHash, &[u8])> = chunks
            .iter()
            .map(|chunk| (compute_data_hash(&chunk.data), chunk.data.as_ref()))
            .collect();
        let refs: Vec<(&MerkleHash, &[u8])> =
            batch.iter().map(|(hash, data)| (hash, *data)).collect();
        staging
            .stage_chunks_batch(&refs, &file_hash, 0)
            .await
            .expect("stage chunks");
        staging.flush_pending().await.expect("flush staging");
        let recipe_chunks = batch
            .iter()
            .map(|(hash, data)| (*hash, data.len() as u64))
            .collect::<Vec<_>>();
        let recipe = crab_staging::recipe::FileRecipe::from_staged_chunks(
            crab_staging::recipe::ChunkingPolicyId::XetGearV1_64KiB,
            file_hash,
            content.len() as u64,
            &recipe_chunks,
        )
        .expect("build staged recipe");
        staging
            .publish_verified_recipe_lease(tracked_path, &recipe)
            .expect("publish staged recipe");
        if prepare_xorb || existing_candidates.is_some() {
            let mut plan = crab_staging::push_plan::FilePushPlan::new_verified_recipe(&recipe);
            if let Some(existing_candidates) = existing_candidates {
                for (chunk_hash, _) in &recipe_chunks {
                    let candidate = existing_candidates
                        .get(chunk_hash)
                        .expect("remote candidate for staged chunk");
                    plan.existing.push(
                        crab_staging::push_plan::PlannedExistingChunk::from_candidate(
                            *chunk_hash,
                            *candidate,
                        ),
                    );
                }
            }
            if prepare_xorb {
                let mut builder = crab_xet::xorb::builder::XorbBuilder::new();
                for (hash, data) in &batch {
                    builder
                        .push(
                            &crab_xet::xorb::format::Chunk {
                                hash: *hash,
                                data: bytes::Bytes::copy_from_slice(data),
                            },
                            crab_xet::xorb::builder::RunId(0),
                        )
                        .expect("build prepared xorb");
                }
                let results = builder.finalize().expect("finalize prepared xorb");
                for result in results {
                    let path =
                        crab_staging::push_plan::prepared_xorb_path(staging.root(), &result.hash);
                    std::fs::create_dir_all(path.parent().expect("prepared xorb parent"))
                        .expect("create prepared xorb directory");
                    std::fs::write(&path, &result.bytes).expect("write prepared xorb");
                    plan.prepared_xorbs
                        .push(crab_staging::push_plan::PlannedXorb {
                            hash: result.hash.hex(),
                            payload_hash: blake3::hash(&result.bytes).to_hex().to_string(),
                            bytes: result.bytes.len() as u64,
                            upload: true,
                            placements: result
                                .placements
                                .iter()
                                .map(crab_staging::push_plan::PlannedPlacement::from_placement)
                                .collect(),
                        });
                }
            }
            staging
                .write_file_push_plan_for_recipe(&plan, &recipe)
                .await
                .expect("publish prepared xorb plan");
        }
        staging.close().await.expect("close staging");

        Pointer {
            file_hash: raw_file_hash,
            size: content.len() as u64,
            shard_hint: None,
        }
    }

    fn fetch_test_cache_with_replica() -> SessionCache {
        let mut config = config_with_read_replica();
        config.uploadpack_allow_any_sha_in_want = false;
        config.uploadpack_allow_tip_sha_in_want = true;
        config.uploadpack_allow_reachable_sha_in_want = false;
        SessionCache::new(config)
    }

    fn config_with_read_replica() -> crate::core::config::Config {
        let mut config = crate::core::config::Config::default();
        config.replication = Some(crab_types::replication::ReplicationConfig {
            replicas: vec![crab_types::replication::ReplicaConfig {
                name: "test-replica".to_owned(),
                provider: crab_types::replication::ReplicationProviderKind::S3,
                url: "s3://test-replica".to_owned(),
                region: "us-west-2".to_owned(),
                backfill: false,
                read: true,
                rpo: crab_types::replication::ReplicationRpo::Standard,
            }],
            ..Default::default()
        });
        config
    }

    #[tokio::test]
    async fn fetch_batch_collected_until_blank_line() {
        let input = "fetch abc123 refs/heads/main\nfetch def456 refs/heads/dev\n\n";
        let mut reader = BufReader::new(Cursor::new(input.as_bytes()));
        let mut writer = Vec::new();
        let mut options = HelperOptions::default();
        let mut line_buf = String::new();

        let batch = read_batch(
            &mut reader,
            &mut line_buf,
            &mut options,
            &mut writer,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect("read fetch batch")
        .expect("fetch batch");

        let Batch::Fetch(entries) = batch else {
            panic!("expected fetch batch");
        };
        assert_eq!(
            entries,
            vec![
                FetchEntry {
                    sha: "abc123".to_owned(),
                    ref_name: "refs/heads/main".to_owned(),
                },
                FetchEntry {
                    sha: "def456".to_owned(),
                    ref_name: "refs/heads/dev".to_owned(),
                },
            ]
        );
        assert!(writer.is_empty());
    }

    #[tokio::test]
    async fn cancelled_batch_read_stops_before_waiting_for_input() {
        let mut reader = BufReader::new(tokio::io::empty());
        let mut writer = Vec::new();
        let mut options = HelperOptions::default();
        let mut line_buf = String::new();
        let cancellation = tokio_util::sync::CancellationToken::new();
        cancellation.cancel();

        let error = read_batch(
            &mut reader,
            &mut line_buf,
            &mut options,
            &mut writer,
            &cancellation,
        )
        .await
        .expect_err("cancelled batch read should fail");

        assert!(matches!(error, CrabError::Cancelled));
    }

    #[tokio::test]
    async fn stateless_connect_dispatches_before_protocol_payload() {
        let input = "stateless-connect git-upload-pack\n0014command=ls-refs\n00010000";
        let mut reader = BufReader::new(Cursor::new(input.as_bytes()));
        let mut writer = Vec::new();
        let mut options = HelperOptions::default();
        let mut line_buf = String::new();

        let batch = read_batch(
            &mut reader,
            &mut line_buf,
            &mut options,
            &mut writer,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect("read stateless-connect command")
        .expect("stateless-connect batch");
        assert!(matches!(
            batch,
            Batch::StatelessConnect { service } if service == "git-upload-pack"
        ));

        let mut payload = Vec::new();
        reader
            .read_to_end(&mut payload)
            .await
            .expect("protocol payload should remain unread");
        assert_eq!(payload, b"0014command=ls-refs\n00010000");
        assert!(writer.is_empty());
    }

    #[tokio::test]
    async fn unsupported_stateless_connect_returns_protocol_fallback() {
        let output = run("stateless-connect git-receive-pack\n").await;
        assert_eq!(output, "fallback\n");
    }

    #[tokio::test]
    async fn promisor_sidecar_install_is_atomic_and_idempotent() {
        let tempdir = tempfile::tempdir().expect("promisor sidecar tempdir");
        let pack_dir = tempdir.path().join("pack");
        tokio::fs::create_dir(&pack_dir)
            .await
            .expect("create pack directory");

        install_promisor_sidecar(&pack_dir, "promisor-test")
            .await
            .expect("install promisor sidecar");
        install_promisor_sidecar(&pack_dir, "promisor-test")
            .await
            .expect("reinstall promisor sidecar");

        let sidecar = pack_dir.join("pack-promisor-test.promisor");
        assert!(sidecar.is_file());
        assert_eq!(tokio::fs::read(&sidecar).await.expect("read sidecar"), b"");
        let mut entries = tokio::fs::read_dir(&pack_dir)
            .await
            .expect("read pack directory");
        let entry = entries
            .next_entry()
            .await
            .expect("read sidecar entry")
            .expect("sidecar should remain installed");
        assert_eq!(entry.file_name(), "pack-promisor-test.promisor");
        assert!(
            entries
                .next_entry()
                .await
                .expect("read remaining entries")
                .is_none()
        );
    }

    async fn capsule_promisor_fixture() -> (crate::storage::store::Store, StoreLayout, String) {
        let source = TEST_GIT_REPO
            .git_dir
            .parent()
            .expect("test repository worktree");
        let blob = String::from_utf8(run_git(source, &["rev-parse", "HEAD:file.txt"]))
            .expect("blob oid is utf8")
            .trim()
            .to_owned();
        let store = crate::storage::store::Store::new(std::sync::Arc::new(
            object_store::memory::InMemory::new(),
        ));
        let router = StoreLayout::new(store.clone(), "org/promisor".to_owned());
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        crab_write::capsule_protocol::initialize(&layout, &"9".repeat(64), "refs/heads/main")
            .await
            .expect("initialize capsule repository");
        {
            let _guard = GitWorktreeGuard::new();
            let config = PushConfig {
                git_dir: Some(TEST_GIT_REPO.git_dir.clone()),
                ..PushConfig::default()
            };
            let spec = PushSpec {
                force: false,
                src: "refs/heads/main".to_owned(),
                dst: "refs/heads/main".to_owned(),
            };
            let (result, _) = crate::git::capsule_push::run(
                &config,
                &[spec],
                &store,
                &router,
                None,
                &[],
                None,
                None,
                None,
                &tokio_util::sync::CancellationToken::new(),
            )
            .await
            .expect("publish capsule fixture");
            assert!(result.all_ok());
        }
        (store, router, blob)
    }

    pub(super) async fn capsule_history_fixture() -> (
        tempfile::TempDir,
        crate::storage::store::Store,
        StoreLayout,
        Vec<String>,
        String,
    ) {
        let source = tempfile::tempdir().expect("source repository");
        run_git(source.path(), &["init", "-q", "-b", "main"]);
        run_git(source.path(), &["config", "user.name", "Crab Tests"]);
        run_git(
            source.path(),
            &["config", "user.email", "tests@crab.invalid"],
        );
        let mut commits = Vec::new();
        for generation in 1..=3 {
            std::fs::write(
                source.path().join("history.txt"),
                format!("generation {generation}\n"),
            )
            .expect("write history");
            run_git(source.path(), &["add", "history.txt"]);
            run_git_with_env(
                source.path(),
                &["commit", "-q", "-m", &format!("generation {generation}")],
                &[
                    (
                        "GIT_AUTHOR_DATE",
                        format!("{} +0000", 1_700_000_000 + generation * 86_400),
                    ),
                    (
                        "GIT_COMMITTER_DATE",
                        format!("{} +0000", 1_700_000_000 + generation * 86_400),
                    ),
                ],
            );
            commits.push(
                String::from_utf8(run_git(source.path(), &["rev-parse", "HEAD"]))
                    .expect("commit oid is utf8")
                    .trim()
                    .to_owned(),
            );
        }
        run_git(source.path(), &["tag", "-a", "v1", "-m", "v1", &commits[1]]);
        let tag = String::from_utf8(run_git(source.path(), &["rev-parse", "refs/tags/v1"]))
            .expect("tag oid is utf8")
            .trim()
            .to_owned();
        let store =
            crate::storage::store::Store::new(Arc::new(object_store::memory::InMemory::new()));
        let router = StoreLayout::new(store.clone(), "org/shallow".to_owned());
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        crab_write::capsule_protocol::initialize(&layout, &"9".repeat(64), "refs/heads/main")
            .await
            .expect("initialize capsule repository");
        {
            let git_dir = source.path().join(".git");
            let _guard = GitEnvCwdGuard::set(source.path(), &git_dir, source.path());
            let config = PushConfig {
                git_dir: Some(git_dir),
                ..PushConfig::default()
            };
            let specs = [
                PushSpec {
                    force: false,
                    src: "refs/heads/main".to_owned(),
                    dst: "refs/heads/main".to_owned(),
                },
                PushSpec {
                    force: false,
                    src: "refs/tags/v1".to_owned(),
                    dst: "refs/tags/v1".to_owned(),
                },
            ];
            let (result, _) = crate::git::capsule_push::run(
                &config,
                &specs,
                &store,
                &router,
                None,
                &[],
                None,
                None,
                None,
                &tokio_util::sync::CancellationToken::new(),
            )
            .await
            .expect("publish capsule history fixture");
            assert!(result.all_ok());
        }
        (source, store, router, commits, tag)
    }

    #[tokio::test]
    async fn capsule_shallow_planning_does_not_inflate_proven_blob_leaves() {
        let (source, store, router, _, _) = capsule_history_fixture().await;
        let content = vec![b'x'; 2 * 1024 * 1024];
        std::fs::write(source.path().join("large.txt"), &content).expect("write large blob");
        run_git(source.path(), &["add", "large.txt"]);
        run_git(source.path(), &["commit", "-q", "-m", "large blob"]);
        let tip = gix_hash::ObjectId::from_hex(
            run_git(source.path(), &["rev-parse", "HEAD"]).trim_ascii(),
        )
        .expect("tip oid");
        let blob = gix_hash::ObjectId::from_hex(
            run_git(source.path(), &["rev-parse", "HEAD:large.txt"]).trim_ascii(),
        )
        .expect("blob oid");
        let cancellation = tokio_util::sync::CancellationToken::new();
        {
            let git_dir = source.path().join(".git");
            let _guard = GitEnvCwdGuard::set(source.path(), &git_dir, source.path());
            let (result, _) = crate::git::capsule_push::run(
                &PushConfig {
                    git_dir: Some(git_dir),
                    ..Default::default()
                },
                &[PushSpec {
                    force: false,
                    src: "refs/heads/main".to_owned(),
                    dst: "refs/heads/main".to_owned(),
                }],
                &store,
                &router,
                None,
                &[],
                None,
                None,
                None,
                &cancellation,
            )
            .await
            .expect("publish large blob");
            assert!(result.all_ok());
        }
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let view = crab_read::capsule_protocol::open_view(
            &layout,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: 32 * 1024 * 1024,
                max_frontier_bytes: 64 * 1024 * 1024,
            },
        )
        .await
        .expect("open capsule view");
        let options = crab_remote_git::RepositoryOptions::new(
            crab_remote_git::ObjectLimits::default(),
            crab_remote_git::OperationLimits {
                max_inflated_bytes: 64 * 1024,
                ..Default::default()
            },
        )
        .expect("bounded options");
        let repository = view
            .git_repository_from_store(
                layout,
                crab_remote_git::RepositoryIdentity::new("memory", router.repo_prefix(), 1)
                    .expect("repository identity"),
                Arc::new(crab_remote_git::RemoteGitRuntime::default()),
                options,
                64 * 1024 * 1024,
                &cancellation,
                None,
            )
            .await
            .expect("open bounded capsule reader");
        let visibility = view.git_visibility_index().await.expect("visibility proof");
        let refs = ["refs/heads/main".to_owned()];
        let plan = crab_read::plan_upload_pack(
            &repository,
            &visibility,
            &refs,
            &crab_read::UploadPackRequest {
                wants: vec![tip],
                deepen: Some(1),
                ..Default::default()
            },
            &cancellation,
        )
        .await
        .expect("shallow planning must fit without reconstructing blob leaves");
        assert!(plan.object_ids.contains(&blob));
        assert_eq!(plan.shallow, vec![tip]);
        let pack = repository
            .generate_pack(&plan.object_ids, &cancellation)
            .await
            .expect("generate bounded compressed response");
        let target = tempfile::tempdir().expect("target repository");
        run_git(target.path(), &["init", "-q"]);
        let pack_dir = target.path().join(".git/objects/pack");
        std::fs::copy(pack.path(), pack_dir.join("pack-response.pack"))
            .expect("retain response pack");
        run_git(
            target.path(),
            &["index-pack", ".git/objects/pack/pack-response.pack"],
        );
        assert_eq!(
            run_git(target.path(), &["cat-file", "blob", &blob.to_string()]),
            content
        );
        let error = crab_read::plan_upload_pack(
            &repository,
            &visibility,
            &refs,
            &crab_read::UploadPackRequest {
                wants: vec![blob],
                deepen: Some(1),
                ..Default::default()
            },
            &cancellation,
        )
        .await
        .expect_err("explicit blob roots must still enforce the inflation budget");
        assert!(matches!(
            error,
            crab_read::ReadError::RemoteGit(crab_remote_git::Error::LimitExceeded {
                limit: "inflated bytes",
                ..
            })
        ));
    }

    #[tokio::test]
    async fn classic_capsule_fetch_releases_one_reader_slot_on_success_and_failure() {
        for rejected in [false, true] {
            let (store, router, _) = capsule_promisor_fixture().await;
            let target = tempfile::tempdir().unwrap();
            run_git(target.path(), &["init", "-q"]);
            let git_dir = target.path().join(".git");
            let _guard = GitEnvCwdGuard::set(target.path(), &git_dir, target.path());
            let tip = if rejected {
                "0".repeat(40)
            } else {
                TEST_GIT_REPO.commit_sha.clone()
            };
            let context = test_context(store.clone(), router.repo_prefix());
            let input = format!("fetch {tip} refs/heads/main\n\n");
            let (_, result) =
                run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
            assert_eq!(result.is_err(), rejected);
            let mut slots = Vec::new();
            for slot in 0..crab_coordination::DEFAULT_READ_ADMISSION_CAPACITY {
                let path = crab_coordination::push_lock::internal_lock_path(
                    router.repo_prefix(),
                    &format!("git-read-admission-{slot}"),
                )
                .unwrap();
                match store
                    .as_storage()
                    .get_with_etag(&object_store::path::Path::from(path))
                    .await
                {
                    Ok((bytes, _)) => slots.push(
                        serde_json::from_slice::<crab_coordination::push_lock::PushLockPayload>(
                            &bytes,
                        )
                        .unwrap(),
                    ),
                    Err(crab_storage::StorageError::NotFound { .. }) => {}
                    Err(error) => panic!("read admission inspection failed: {error}"),
                }
            }
            assert_eq!(
                slots.len(),
                1,
                "one ticket covers the complete classic fetch"
            );
            assert!(
                slots[0].is_released(),
                "failed and successful fetches release admission"
            );
        }
    }

    #[tokio::test]
    async fn classic_capsule_warm_fetch_leaves_unrequested_tags_uninstalled() {
        let (source, store, router, commits, tag) = capsule_history_fixture().await;
        let target = tempfile::tempdir().expect("target repository");
        run_git(target.path(), &["init", "-q"]);
        run_git(
            target.path(),
            &[
                "fetch",
                "--no-tags",
                source.path().to_str().expect("source path"),
                &commits[0],
            ],
        );
        run_git(
            target.path(),
            &["update-ref", "refs/remotes/origin/main", &commits[0]],
        );
        let git_dir = target.path().join(".git");
        let _guard = GitEnvCwdGuard::set(target.path(), &git_dir, target.path());
        let context = test_context(store, router.repo_prefix());
        let input = format!("fetch {} refs/heads/main\n\n", commits[2]);
        let (_, result) =
            run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
        result.expect("fetch main without a checkpoint");
        assert!(git_object_exists(target.path(), &commits[2]));
        assert!(!git_object_exists(target.path(), &tag));
        assert_eq!(
            run_git(
                target.path(),
                &["show", &format!("{}:history.txt", commits[2])]
            ),
            b"generation 3\n"
        );
        run_git(
            target.path(),
            &["fsck", "--strict", "--full", "--no-dangling"],
        );
    }

    #[tokio::test]
    async fn classic_capsule_full_fetch_does_not_install_hidden_tag_objects() {
        let (_source, store, router, commits, tag) = capsule_history_fixture().await;
        let target = tempfile::tempdir().expect("target repository");
        run_git(target.path(), &["init", "-q"]);
        let git_dir = target.path().join(".git");
        let _guard = GitEnvCwdGuard::set(target.path(), &git_dir, target.path());
        let tip = commits.last().expect("history tip");
        let mut context = test_context(store, router.repo_prefix());
        context.cache = SessionCache::new(crate::core::config::Config {
            transfer_hide_refs: vec!["refs/tags/v1".to_owned()],
            ..Default::default()
        });
        let input = format!("capabilities\nlist\nfetch {tip} refs/heads/main\n\n");
        let (_, result) =
            run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
        result.expect("fetch visible main history");
        assert!(git_object_exists(target.path(), tip));
        assert!(
            !git_object_exists(target.path(), &tag),
            "hidden tag must not leak through complete-pack installation"
        );
    }

    #[tokio::test]
    async fn classic_capsule_filtered_fetch_preserves_promises_and_shallow_boundary() {
        let (source, store, router, commits, _) = capsule_history_fixture().await;
        let tip = commits.last().expect("history tip");
        let blob = String::from_utf8(run_git(source.path(), &["rev-parse", "HEAD:history.txt"]))
            .expect("blob oid is utf8")
            .trim()
            .to_owned();
        for depth_option in ["", "option depth 1\n"] {
            let target = tempfile::tempdir().expect("target repository");
            run_git(target.path(), &["init", "-q"]);
            let git_dir = target.path().join(".git");
            let _guard = GitEnvCwdGuard::set(target.path(), &git_dir, target.path());
            let input = format!(
                "capabilities\nlist\noption filter blob:none\n{depth_option}fetch {tip} refs/heads/main\n\n"
            );
            let context = test_context(store.clone(), router.repo_prefix());
            let (_, result) =
                run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
            result.expect("classic filtered fetch uses the canonical planner");
            assert!(git_object_exists(target.path(), tip));
            assert!(!git_object_exists(target.path(), &blob));
            assert_eq!(
                git_object_exists(target.path(), &commits[0]),
                depth_option.is_empty()
            );
            let boundary = crate::git::shallow::read_shallow_file(&git_dir)
                .await
                .expect("read shallow boundary");
            assert_eq!(
                boundary,
                if depth_option.is_empty() {
                    vec![]
                } else {
                    vec![tip.clone()]
                }
            );
            assert!(
                std::fs::read_dir(git_dir.join("objects/pack"))
                    .expect("installed packs")
                    .any(|entry| entry
                        .expect("pack entry")
                        .path()
                        .extension()
                        .is_some_and(|ext| ext == "promisor"))
            );

            // A later helper process must recover the promised bytes without
            // widening ref visibility or changing the shallow boundary.
            let input = format!("option filter blob:none\nfetch {blob} {blob}\n\n");
            let context = test_context(store.clone(), router.repo_prefix());
            let (_, result) =
                run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
            result.expect("recover promised blob");
            assert_eq!(
                run_git(target.path(), &["cat-file", "blob", &blob]),
                b"generation 3\n"
            );
            assert_eq!(
                crate::git::shallow::read_shallow_file(&git_dir)
                    .await
                    .expect("boundary after recovery"),
                boundary
            );
        }
    }

    #[tokio::test]
    async fn small_constrained_fetch_skips_the_generated_pack_cache() {
        let (_source, store, router, commits, _) = capsule_history_fixture().await;
        let target = tempfile::tempdir().expect("target repository");
        run_git(target.path(), &["init", "-q"]);
        let git_dir = target.path().join(".git");
        let _guard = GitEnvCwdGuard::set(target.path(), &git_dir, target.path());
        let tip = commits.last().expect("history tip");
        let input = format!("option depth 1\nfetch {tip} refs/heads/main\n\n");
        let context = test_context(store.clone(), router.repo_prefix());

        let (_, result) =
            run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;

        result.expect("fetch depth-one capsule history");
        let published = store
            .as_storage()
            .list_prefix(&router.repo_path("generated-packs/"))
            .await
            .expect("list the generated-pack cache");
        assert!(
            published.is_empty(),
            "three-object fetch published {published:?}"
        );
    }

    #[tokio::test]
    async fn classic_capsule_shallow_fetch_deepens_and_unshallows() {
        let (_source, store, router, commits, tag) = capsule_history_fixture().await;
        let target = tempfile::tempdir().expect("target repository");
        run_git(target.path(), &["init", "-q"]);
        let git_dir = target.path().join(".git");
        let target_guard = GitEnvCwdGuard::set(target.path(), &git_dir, target.path());
        let tip = commits.last().expect("history tip");

        let input = format!("option depth 1\nfetch {tip} refs/heads/main\n\n");
        let context = test_context(store.clone(), router.repo_prefix());
        let (output, result) =
            run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
        result.expect("fetch depth-one capsule history");
        assert_eq!(output, "ok\n\n");
        assert_eq!(
            crate::git::shallow::read_shallow_file(&git_dir)
                .await
                .expect("read depth-one boundary"),
            vec![tip.clone()]
        );
        assert!(!git_object_exists(target.path(), &commits[1]));

        let input = format!(
            "option depth 1\noption deepen-relative true\noption followtags true\nfetch {tip} refs/heads/main\n\n"
        );
        let context = test_context(store.clone(), router.repo_prefix());
        let (output, result) =
            run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
        result.expect("deepen capsule history");
        assert_eq!(output, "ok\nok\nok\n\n");
        assert_eq!(
            crate::git::shallow::read_shallow_file(&git_dir)
                .await
                .expect("read deepened boundary"),
            vec![commits[1].clone()]
        );
        assert!(git_object_exists(target.path(), &commits[1]));
        assert!(!git_object_exists(target.path(), &commits[0]));
        assert!(git_object_exists(target.path(), &tag));

        let input = format!("option depth 0\nfetch {tip} refs/heads/main\n\n");
        let context = test_context(store.clone(), router.repo_prefix());
        let (output, result) =
            run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
        result.expect("unshallow capsule history");
        assert_eq!(output, "ok\n\n");
        assert!(!git_dir.join("shallow").exists());
        assert!(git_object_exists(target.path(), &commits[0]));

        drop(target_guard);
        let full_target = tempfile::tempdir().expect("full target repository");
        run_git(full_target.path(), &["init", "-q"]);
        let full_git_dir = full_target.path().join(".git");
        let _full_guard =
            GitEnvCwdGuard::set(full_target.path(), &full_git_dir, full_target.path());
        let input = format!("option depth 0\nfetch {tip} refs/heads/main\n\n");
        let context = test_context(store, router.repo_prefix());
        let (output, result) =
            run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
        result.expect("fetch depth-zero capsule history into a full repository");
        assert_eq!(output, "ok\n\n");
        assert!(!full_git_dir.join("shallow").exists());
        assert!(git_object_exists(full_target.path(), &commits[0]));
    }

    /// Identical fresh depth clones share one published response per protocol,
    /// and its descriptor carries the boundary that every clone records.
    #[tokio::test]
    async fn fresh_depth_clones_share_one_response_and_its_boundary() {
        let (source, store, router, commits, _tag) = capsule_history_fixture().await;
        // Clear the sharing threshold so the request cache coordinates the clones.
        for index in 0..64 {
            std::fs::write(
                source.path().join(format!("wide-{index}.txt")),
                format!("{index}\n"),
            )
            .expect("write wide tree");
        }
        run_git(source.path(), &["add", "."]);
        run_git(source.path(), &["commit", "-q", "-m", "wide tree"]);
        let tip = String::from_utf8(run_git(source.path(), &["rev-parse", "HEAD"]))
            .expect("oid is utf8")
            .trim()
            .to_owned();
        {
            let git_dir = source.path().join(".git");
            let _guard = GitEnvCwdGuard::set(source.path(), &git_dir, source.path());
            let (result, _) = crate::git::capsule_push::run(
                &PushConfig {
                    git_dir: Some(git_dir),
                    ..PushConfig::default()
                },
                &[PushSpec {
                    force: false,
                    src: "refs/heads/main".to_owned(),
                    dst: "refs/heads/main".to_owned(),
                }],
                &store,
                &router,
                None,
                &[],
                None,
                None,
                None,
                &tokio_util::sync::CancellationToken::new(),
            )
            .await
            .expect("publish the wide tree");
            assert!(result.all_ok());
        }

        let input = format!("option depth 1\nfetch {tip} refs/heads/main\n\n");
        for _ in 0..2 {
            let target = tempfile::tempdir().expect("target repository");
            run_git(target.path(), &["init", "-q"]);
            let git_dir = target.path().join(".git");
            let _guard = GitEnvCwdGuard::set(target.path(), &git_dir, target.path());
            let context = test_context(store.clone(), router.repo_prefix());
            let (output, result) =
                run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
            result.expect("fresh depth-one clone");
            assert_eq!(output, "ok\n\n");
            assert_eq!(
                crate::git::shallow::read_shallow_file(&git_dir)
                    .await
                    .expect("read the clone boundary"),
                vec![tip.clone()]
            );
            assert!(!git_object_exists(target.path(), &commits[2]));
        }

        // Protocol v2 shares its own response and sends the boundary as shallow-info.
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let packet = |line: String| format!("{:04x}{line}", line.len() + 4);
        let request = [
            packet("command=fetch\n".to_owned()),
            "0001".to_owned(),
            packet(format!("want {tip}\n")),
            packet("deepen 1\n".to_owned()),
            packet("done\n".to_owned()),
            "0000".to_owned(),
        ]
        .concat();
        let boundary = [
            packet("shallow-info\n".to_owned()),
            packet(format!("shallow {tip}\n")),
        ]
        .concat();
        for _ in 0..2 {
            let root = crab_write::capsule_protocol::open_root(&layout)
                .await
                .expect("pinned root");
            let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
            let mut output = Vec::new();
            let result = crate::git::upload_pack_wire::serve(
                &mut BufReader::new(Cursor::new(request.clone().into_bytes())),
                &mut output,
                store.as_storage(),
                router.repo_prefix(),
                &[],
                &crab_read::FetchAdmissionPolicy::default(),
                false,
                root,
                &runtime,
                &tokio_util::sync::CancellationToken::new(),
            )
            .await;
            runtime.shutdown().await;
            result.expect("protocol-v2 depth clone");
            assert!(
                output
                    .windows(boundary.len())
                    .any(|bytes| bytes == boundary.as_bytes()),
                "protocol-v2 response declares the depth-one boundary"
            );
        }

        let published = store
            .as_storage()
            .list_prefix(&router.repo_path("generated-packs/"))
            .await
            .expect("list the generated-pack cache");
        let mut boundaries = Vec::new();
        for object in &published {
            if !object.location.as_ref().ends_with(".json") {
                continue;
            }
            let (bytes, _) = store
                .as_storage()
                .get_with_etag(&object.location)
                .await
                .expect("read a shared descriptor");
            let descriptor: serde_json::Value =
                serde_json::from_slice(&bytes).expect("descriptor is JSON");
            boundaries.push(descriptor["shallow"].clone());
        }
        // One shared response per protocol, each carrying the boundary.
        assert_eq!(
            boundaries,
            [serde_json::json!([tip]), serde_json::json!([tip])],
            "{published:?}"
        );
    }

    /// Git cuts a shallow client's walk only at its own boundaries, so a merge
    /// of a branch that forked behind the boundary carries that branch's
    /// history. Only such escaping walks use the native producer, and both
    /// fetch protocols must send exactly Git's history.
    #[tokio::test]
    async fn shallow_client_fetch_follows_merges_past_its_boundary() {
        let (source, store, router, commits, _tag) = capsule_history_fixture().await;
        let boundary = commits.last().expect("history tip").clone();
        let source_url = format!("file://{}", source.path().display());
        let clients = (0..2)
            .map(|_| tempfile::tempdir().expect("shallow client"))
            .collect::<Vec<_>>();
        for client in &clients {
            run_git(
                client.path(),
                &[
                    "clone",
                    "-q",
                    "--depth=1",
                    "--branch=main",
                    &source_url,
                    ".",
                ],
            );
        }

        std::fs::write(source.path().join("linear.txt"), "linear\n").expect("write linear");
        run_git(source.path(), &["add", "linear.txt"]);
        run_git(source.path(), &["commit", "-q", "-m", "linear"]);
        // Fork a side history behind the boundary.
        import_long_side_history(source.path(), &commits[0]);
        run_git(
            source.path(),
            &["merge", "-q", "--no-ff", "-m", "merge side", "side"],
        );
        let revision = |name: &str| {
            String::from_utf8(run_git(source.path(), &["rev-parse", name]))
                .expect("oid is utf8")
                .trim()
                .to_owned()
        };
        let (linear, side, merge) = (revision("main^1"), revision("side"), revision("main"));
        publish_main(source.path(), &store, &router).await;

        let object_id = |hex: &str| gix_hash::ObjectId::from_hex(hex.as_bytes()).expect("oid");
        let requests = [&linear, &merge].map(|want| crab_read::UploadPackRequest {
            wants: vec![object_id(want)],
            haves: vec![object_id(&boundary)],
            shallow: vec![object_id(&boundary)],
            ..Default::default()
        });
        assert_eq!(
            native_selections(&store, &router, &requests).await,
            [false, true],
            "only the merge leaves the boundary"
        );

        // Protocol v2, as Git negotiates it over stateless-connect.
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let cancellation = tokio_util::sync::CancellationToken::new();
        let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
        let root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .expect("pinned root");
        let packet = |line: String| format!("{:04x}{line}", line.len() + 4);
        let request = [
            packet("command=fetch\n".to_owned()),
            "0001".to_owned(),
            packet(format!("want {merge}\n")),
            packet(format!("have {boundary}\n")),
            packet(format!("shallow {boundary}\n")),
            packet("done\n".to_owned()),
            "0000".to_owned(),
        ]
        .concat();
        let mut output = Vec::new();
        let result = crate::git::upload_pack_wire::serve(
            &mut BufReader::new(Cursor::new(request.into_bytes())),
            &mut output,
            store.as_storage(),
            router.repo_prefix(),
            &[],
            &crab_read::FetchAdmissionPolicy::default(),
            false,
            root,
            &runtime,
            &cancellation,
        )
        .await;
        runtime.shutdown().await;
        result.expect("protocol-v2 shallow fetch");
        let (sections, pack) = fetch_response_sections(&output);
        assert!(
            !sections.iter().any(|section| section == b"shallow-info\n"),
            "a non-deepening fetch keeps the client's boundary"
        );
        index_pack(clients[0].path(), &pack);

        // Classic `fetch`, as Git drives it with protocol v0.
        {
            let git_dir = clients[1].path().join(".git");
            let _guard = GitEnvCwdGuard::set(clients[1].path(), &git_dir, clients[1].path());
            let input = format!("option followtags true\nfetch {merge} refs/heads/main\n\n");
            let context = test_context(store.clone(), router.repo_prefix());
            let (_, result) =
                run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
            result.expect("classic shallow fetch");
        }

        for client in &clients {
            let client = client.path();
            for (object, expected) in [
                (&merge, true),
                (&linear, true),
                (&side, true),
                (&commits[0], true),
                (&commits[1], false),
            ] {
                assert_eq!(git_object_exists(client, object), expected, "{object}");
            }
            assert_eq!(
                std::fs::read_to_string(client.join(".git/shallow")).expect("shallow file"),
                format!("{boundary}\n")
            );
            run_git(client, &["update-ref", "HEAD", &merge]);
            run_git(client, &["fsck", "--connectivity-only"]);
        }
    }

    /// Depth and filtered clones whose walk outruns the native producer's
    /// budget get exactly the boundary and objects of Git's own clone, over
    /// both fetch protocols.
    #[tokio::test]
    async fn native_depth_and_filter_clones_match_git() {
        let (source, store, router, commits, _tag) = capsule_history_fixture().await;
        run_git(source.path(), &["config", "uploadpack.allowFilter", "true"]);
        import_long_side_history(source.path(), &commits[0]);
        run_git(
            source.path(),
            &["merge", "-q", "--no-ff", "-m", "merge side", "side"],
        );
        let tip = String::from_utf8(run_git(source.path(), &["rev-parse", "main"]))
            .expect("oid is utf8")
            .trim()
            .to_owned();
        publish_main(source.path(), &store, &router).await;
        let cases = [
            (Some(1_050), None),
            (None, Some("blob:none")),
            (Some(1_050), Some("blob:none")),
        ];
        // The side history puts these walks past the budget; a shallower
        // depth stays with the object planner.
        let requests = cases
            .iter()
            .chain(&[(Some(3), None)])
            .map(|(depth, filter)| crab_read::UploadPackRequest {
                wants: vec![gix_hash::ObjectId::from_hex(tip.as_bytes()).expect("oid")],
                deepen: *depth,
                filter: filter
                    .map(|filter| crab_read::parse_upload_pack_filter(filter).expect("filter"))
                    .unwrap_or_default(),
                include_tags: true,
                ..Default::default()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            native_selections(&store, &router, &requests).await,
            [true, true, true, false]
        );

        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let source_url = format!("file://{}", source.path().display());
        let packet = |line: String| format!("{:04x}{line}", line.len() + 4);
        // Differences name only the objects one side lacks.
        let differences =
            |actual: &(BTreeSet<String>, BTreeSet<String>),
             expected: &(BTreeSet<String>, BTreeSet<String>)| {
                (
                    actual
                        .0
                        .symmetric_difference(&expected.0)
                        .cloned()
                        .collect::<Vec<_>>(),
                    actual
                        .1
                        .difference(&expected.1)
                        .cloned()
                        .collect::<Vec<_>>(),
                    expected
                        .1
                        .difference(&actual.1)
                        .cloned()
                        .collect::<Vec<_>>(),
                )
            };
        let contents = |repository: &std::path::Path, shallow: Vec<String>| {
            let objects = String::from_utf8(run_git(
                repository,
                &[
                    "cat-file",
                    "--batch-all-objects",
                    "--batch-check=%(objectname)",
                ],
            ))
            .expect("object IDs are utf8")
            .lines()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
            (shallow.into_iter().collect::<BTreeSet<_>>(), objects)
        };
        for (depth, filter) in cases {
            let case = format!("depth {depth:?}, filter {filter:?}");
            // A single-branch clone follows tags into its history even with
            // --no-tags, so both protocols ask for them too.
            let expected = tempfile::tempdir().expect("Git clone");
            let mut options = vec![
                "clone".to_owned(),
                "-q".to_owned(),
                "--bare".to_owned(),
                "--no-tags".to_owned(),
                "--single-branch".to_owned(),
                "--branch=main".to_owned(),
            ];
            options.extend(depth.map(|depth| format!("--depth={depth}")));
            options.extend(filter.map(|filter| format!("--filter={filter}")));
            options.extend([source_url.clone(), ".".to_owned()]);
            run_git(
                expected.path(),
                &options.iter().map(String::as_str).collect::<Vec<_>>(),
            );
            let shallow = std::fs::read_to_string(expected.path().join("shallow"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect();
            let expected = contents(expected.path(), shallow);

            let mut request = vec![
                packet("command=fetch\n".to_owned()),
                "0001".to_owned(),
                packet(format!("want {tip}\n")),
                packet("include-tag\n".to_owned()),
            ];
            request.extend(depth.map(|depth| packet(format!("deepen {depth}\n"))));
            request.extend(filter.map(|filter| packet(format!("filter {filter}\n"))));
            request.extend([packet("done\n".to_owned()), "0000".to_owned()]);
            let root = crab_write::capsule_protocol::open_root(&layout)
                .await
                .expect("pinned root");
            let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
            let mut output = Vec::new();
            let result = crate::git::upload_pack_wire::serve(
                &mut BufReader::new(Cursor::new(request.concat().into_bytes())),
                &mut output,
                store.as_storage(),
                router.repo_prefix(),
                &[],
                &crab_read::FetchAdmissionPolicy::default(),
                false,
                root,
                &runtime,
                &tokio_util::sync::CancellationToken::new(),
            )
            .await;
            runtime.shutdown().await;
            result.expect("protocol-v2 clone");
            let (sections, pack) = fetch_response_sections(&output);
            let shallow = sections
                .iter()
                .filter_map(|section| section.strip_prefix(b"shallow "))
                .map(|oid| {
                    String::from_utf8(oid.to_vec())
                        .expect("oid is utf8")
                        .trim_end()
                        .to_owned()
                })
                .collect();
            let fetched = tempfile::tempdir().expect("protocol-v2 clone");
            run_git(fetched.path(), &["init", "-q", "--bare"]);
            index_pack(fetched.path(), &pack);
            assert_eq!(
                differences(&contents(fetched.path(), shallow), &expected),
                Default::default(),
                "protocol v2, {case}: boundary, extra and missing objects"
            );

            let target = tempfile::tempdir().expect("classic clone");
            run_git(target.path(), &["init", "-q"]);
            let git_dir = target.path().join(".git");
            let _guard = GitEnvCwdGuard::set(target.path(), &git_dir, target.path());
            let mut input = "option followtags true\n".to_owned();
            for (option, value) in [
                ("filter", filter.map(str::to_owned)),
                ("depth", depth.map(|depth| depth.to_string())),
            ] {
                if let Some(value) = value {
                    input.push_str(&format!("option {option} {value}\n"));
                }
            }
            input.push_str(&format!("fetch {tip} refs/heads/main\n\n"));
            let context = test_context(store.clone(), router.repo_prefix());
            let (_, result) =
                run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
            result.expect("classic clone");
            let shallow = crate::git::shallow::read_shallow_file(&git_dir)
                .await
                .expect("classic boundary");
            assert_eq!(
                differences(&contents(target.path(), shallow), &expected),
                Default::default(),
                "classic, {case}: boundary, extra and missing objects"
            );
        }
    }

    /// Fork `side` at `from` with 1,101 commits, more than the native
    /// producer's 1,024-commit walk budget.
    fn import_long_side_history(source: &std::path::Path, from: &str) {
        use std::io::Write as _;

        let commit = "commit refs/heads/side\ncommitter Crab Test <crab@example.invalid> 1 +0000\ndata 4\nside\n";
        let mut side_history =
            format!("{commit}from {from}\nM 100644 inline side.txt\ndata 5\nside\n\n");
        side_history.push_str(&format!("{commit}\n").repeat(1_100));
        let mut import = std::process::Command::new("git")
            .args(["fast-import", "--quiet"])
            .current_dir(source)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("spawn fast-import");
        import
            .stdin
            .take()
            .expect("fast-import stdin")
            .write_all(side_history.as_bytes())
            .expect("write side history");
        assert!(import.wait().expect("fast-import").success());
    }

    /// Whether the native producer serves each request against the published
    /// `main`.
    async fn native_selections(
        store: &crate::storage::store::Store,
        router: &StoreLayout,
        requests: &[crab_read::UploadPackRequest],
    ) -> Vec<bool> {
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let cancellation = tokio_util::sync::CancellationToken::new();
        let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
        let view = crab_read::capsule_protocol::open_view(
            &layout,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: 32 * 1024 * 1024,
                max_frontier_bytes: 64 * 1024 * 1024,
            },
        )
        .await
        .expect("open capsule view");
        let repository = view
            .git_repository_from_store(
                layout.clone(),
                crab_remote_git::RepositoryIdentity::new("memory", router.repo_prefix(), 1)
                    .expect("repository identity"),
                Arc::clone(&runtime),
                crab_read::upload_pack_repository_options().expect("upload-pack options"),
                64 * 1024 * 1024,
                &cancellation,
                None,
            )
            .await
            .expect("open capsule reader");
        let visibility = view.git_visibility_index().await.expect("visibility proof");
        let mut selections = Vec::new();
        for request in requests {
            let native = crab_read::native_fetch(
                &repository,
                &visibility,
                &["refs/heads/main".to_owned()],
                request,
                &cancellation,
            )
            .await
            .expect("classify the walk");
            selections.push(native.is_some());
        }
        runtime.shutdown().await;
        selections
    }

    async fn publish_main(
        source: &std::path::Path,
        store: &crate::storage::store::Store,
        router: &StoreLayout,
    ) {
        let git_dir = source.join(".git");
        let _guard = GitEnvCwdGuard::set(source, &git_dir, source);
        let (result, _) = crate::git::capsule_push::run(
            &PushConfig {
                git_dir: Some(git_dir),
                ..PushConfig::default()
            },
            &[PushSpec {
                force: false,
                src: "refs/heads/main".to_owned(),
                dst: "refs/heads/main".to_owned(),
            }],
            store,
            router,
            None,
            &[],
            None,
            None,
            None,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect("publish main");
        assert!(result.all_ok());
    }

    /// Split a protocol-v2 fetch response into its packet lines and its pack.
    fn fetch_response_sections(output: &[u8]) -> (Vec<Vec<u8>>, Vec<u8>) {
        // The first byte answers the stateless-connect request.
        let (mut sections, mut pack, mut cursor) =
            (Vec::<Vec<u8>>::new(), Vec::new(), &output[1..]);
        while cursor.len() >= 4 {
            let length = usize::from_str_radix(
                std::str::from_utf8(&cursor[..4]).expect("packet header"),
                16,
            )
            .expect("packet length");
            if length < 4 {
                cursor = &cursor[4..];
                continue;
            }
            let payload = &cursor[4..length];
            match sections.last() {
                Some(section) if section == b"packfile\n" => {
                    assert_eq!(payload[0], 1, "pack data travels on sideband 1");
                    pack.extend_from_slice(&payload[1..]);
                }
                _ => sections.push(payload.to_vec()),
            }
            cursor = &cursor[length..];
        }
        (sections, pack)
    }

    fn index_pack(repository: &std::path::Path, pack: &[u8]) {
        use std::io::Write as _;

        let mut index = std::process::Command::new("git")
            .args(["index-pack", "--stdin"])
            .current_dir(repository)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn git index-pack");
        index
            .stdin
            .take()
            .expect("index-pack stdin")
            .write_all(pack)
            .expect("write the fetched pack");
        assert!(index.wait().expect("git index-pack").success());
    }

    #[tokio::test]
    async fn classic_capsule_shallow_excludes_visible_ref_ancestry() {
        let (_source, store, router, commits, _tag) = capsule_history_fixture().await;
        let target = tempfile::tempdir().expect("target repository");
        run_git(target.path(), &["init", "-q"]);
        let git_dir = target.path().join(".git");
        let _target_guard = GitEnvCwdGuard::set(target.path(), &git_dir, target.path());
        let tip = commits.last().expect("history tip");

        let input = format!("option deepen-not refs/tags/v1\nfetch {tip} refs/heads/main\n\n");
        let context = test_context(store, router.repo_prefix());
        let (output, result) =
            run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
        result.expect("excluded-ref shallow fetch");
        assert_eq!(output, "ok\n\n");
        assert_eq!(
            crate::git::shallow::read_shallow_file(&git_dir)
                .await
                .expect("read excluded-ref boundary"),
            vec![tip.clone()]
        );
        assert!(git_object_exists(target.path(), tip));
        assert!(!git_object_exists(target.path(), &commits[1]));
        assert!(!git_object_exists(target.path(), &commits[0]));
    }

    #[tokio::test]
    async fn classic_capsule_shallow_since_keeps_newer_commits() {
        let (source, store, router, commits, _tag) = capsule_history_fixture().await;
        let cutoff = String::from_utf8(run_git(
            source.path(),
            &["show", "-s", "--format=%cI", &commits[1]],
        ))
        .expect("commit timestamp is utf8")
        .trim()
        .to_owned();
        let target = tempfile::tempdir().expect("target repository");
        run_git(target.path(), &["init", "-q"]);
        let git_dir = target.path().join(".git");
        let _target_guard = GitEnvCwdGuard::set(target.path(), &git_dir, target.path());
        let tip = commits.last().expect("history tip");

        let input = format!("option deepen-since {cutoff}\nfetch {tip} refs/heads/main\n\n");
        let context = test_context(store, router.repo_prefix());
        let (output, result) =
            run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
        result.expect("timestamp-bounded shallow fetch");
        assert_eq!(output, "ok\n\n");
        assert_eq!(
            crate::git::shallow::read_shallow_file(&git_dir)
                .await
                .expect("read timestamp boundary"),
            vec![commits[1].clone()]
        );
        assert!(git_object_exists(target.path(), tip));
        assert!(git_object_exists(target.path(), &commits[1]));
        assert!(!git_object_exists(target.path(), &commits[0]));
    }

    #[tokio::test]
    async fn classic_capsule_empty_shallow_selectors_install_nothing() {
        let (_source, store, router, commits, _tag) = capsule_history_fixture().await;
        for selector in ["deepen-since 1893456000", "deepen-not main"] {
            let target = tempfile::tempdir().expect("target repository");
            run_git(target.path(), &["init", "-q"]);
            let git_dir = target.path().join(".git");
            let _guard = GitEnvCwdGuard::set(target.path(), &git_dir, target.path());
            let tip = commits.last().expect("history tip");
            let input = format!("option {selector}\nfetch {tip} refs/heads/main\n\n");
            let context = test_context(store.clone(), router.repo_prefix());
            let (_, result) =
                run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
            let error = result.expect_err("empty shallow selection must fail");
            assert!(
                error
                    .to_string()
                    .contains("no commits selected for shallow requests")
            );
            assert_eq!(
                (
                    git_object_exists(target.path(), tip),
                    git_dir.join("shallow").exists()
                ),
                (false, false),
                "{selector} must fail before pack installation or shallow publication"
            );
        }
    }

    #[tokio::test]
    async fn linked_worktree_fetches_install_shared_state() {
        let (source, store, router, commits, _) = capsule_history_fixture().await;
        let tip = commits.last().unwrap();
        let blob = String::from_utf8(run_git(source.path(), &["rev-parse", "HEAD:history.txt"]))
            .unwrap()
            .trim()
            .to_owned();
        for mode in ["promisor", "full", "filtered", "shallow", "incremental"] {
            let target = tempfile::tempdir().unwrap();
            run_git(target.path(), &["init", "-q", "-b", "main"]);
            run_git(
                target.path(),
                &[
                    "-c",
                    "user.name=Crab Tests",
                    "-c",
                    "user.email=tests@crab.invalid",
                    "commit",
                    "-q",
                    "--allow-empty",
                    "-m",
                    "local base",
                ],
            );
            if mode == "incremental" {
                let refspec = format!("{}:refs/remotes/origin/main", commits[0]);
                run_git(
                    target.path(),
                    &["fetch", source.path().to_str().unwrap(), &refspec],
                );
            }
            run_git(target.path(), &["checkout", "--detach"]);
            run_git(target.path(), &["branch", "-D", "main"]);
            let linked = target.path().join("linked");
            run_git(
                target.path(),
                &["worktree", "add", "--detach", linked.to_str().unwrap()],
            );
            let private = std::path::PathBuf::from(
                String::from_utf8(run_git(&linked, &["rev-parse", "--absolute-git-dir"]))
                    .unwrap()
                    .trim(),
            );
            let _guard = GitEnvCwdGuard::set(&linked, &private, &linked);
            let context = test_context(store.clone(), router.repo_prefix());
            let input = match mode {
                "promisor" => format!("option filter blob:none\nfetch {blob} {blob}\n\n"),
                "filtered" => format!("option filter blob:none\nfetch {tip} refs/heads/main\n\n"),
                "shallow" => format!("option depth 1\nfetch {tip} refs/heads/main\n\n"),
                _ => format!("fetch {tip} refs/heads/main\n\n"),
            };
            let (_, result) =
                run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
            result.unwrap_or_else(|error| panic!("{mode} fetch failed: {error}"));
            let wanted = if mode == "promisor" { &blob } else { tip };
            let expected = run_git(source.path(), &["cat-file", "-p", wanted]);
            let boundary = crate::git::shallow::read_shallow_file(&target.path().join(".git"))
                .await
                .unwrap();
            assert_eq!(
                (
                    run_git(&linked, &["cat-file", "-p", wanted]),
                    run_git(target.path(), &["cat-file", "-p", wanted]),
                    private.join("objects").exists(),
                    private.join("shallow").exists(),
                    boundary,
                ),
                (
                    expected.clone(),
                    expected,
                    false,
                    false,
                    if mode == "shallow" {
                        vec![tip.clone()]
                    } else {
                        vec![]
                    },
                ),
                "{mode} must publish shared state visible to both worktrees",
            );
        }
    }

    #[tokio::test]
    async fn capsule_promisor_fetch_installs_the_authorized_object() {
        let (store, router, blob) = capsule_promisor_fixture().await;
        let target = tempfile::tempdir().expect("target repository");
        run_git(target.path(), &["init", "-q"]);
        let git_dir = target.path().join(".git");
        let _guard = GitEnvCwdGuard::set(target.path(), &git_dir, target.path());
        let context = test_context(store, router.repo_prefix());
        let input = format!("option filter blob:none\nfetch {blob} {blob}\n\n");

        let (output, result) =
            run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;

        result.expect("fetch promised object through the helper protocol");
        assert_eq!(output, "ok\n\n");
        assert_eq!(
            run_git(target.path(), &["cat-file", "-p", &blob]),
            b"test content\n"
        );
        let promisor_count = std::fs::read_dir(git_dir.join("objects/pack"))
            .expect("read installed pack directory")
            .filter_map(std::result::Result::ok)
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|ext| ext == "promisor")
            })
            .count();
        assert_eq!(promisor_count, 1);
    }

    #[tokio::test]
    async fn capsule_promisor_fetch_rejects_hidden_ref_objects_before_installation() {
        let (store, router, blob) = capsule_promisor_fixture().await;
        let target = tempfile::tempdir().expect("target repository");
        run_git(target.path(), &["init", "-q"]);
        let git_dir = target.path().join(".git");
        let _guard = GitEnvCwdGuard::set(target.path(), &git_dir, target.path());
        let mut config = crate::core::config::Config::default();
        config.transfer_hide_refs = vec!["refs/heads/main".to_owned()];
        let mut cache = SessionCache::new(config.clone());
        let entries = vec![FetchEntry {
            sha: blob.clone(),
            ref_name: blob,
        }];

        let layout = crab_storage::StoreLayout::new(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
        );
        let root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        let error = fetch_packs(
            &router,
            &root,
            &entries,
            &HelperOptions {
                filter_requested: true,
                ..HelperOptions::default()
            },
            &config,
            &mut cache,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .expect_err("hidden-ref object must not be installed");

        assert!(
            matches!(error, CrabError::Protocol(message) if message == "requested object is outside the visible generation")
        );
        assert_eq!(
            std::fs::read_dir(git_dir.join("objects/pack"))
                .expect("read target pack directory")
                .filter_map(std::result::Result::ok)
                .count(),
            0
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn push_batch_emits_ok_per_ref() {
        let _guard = GitWorktreeGuard::new();
        let input = "push refs/heads/main:refs/heads/main\n\n";
        let output = Box::pin(run(input)).await;
        assert_eq!(output, "ok refs/heads/main\n\n");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn push_force_parsed_correctly() {
        let _guard = GitWorktreeGuard::new();
        let input = "push +refs/heads/main:refs/heads/main\n\n";
        let output = Box::pin(run(input)).await;
        assert_eq!(output, "ok refs/heads/main\n\n");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn multi_push_batch() {
        let _guard = GitWorktreeGuard::new();
        let input = "push refs/heads/main:refs/heads/main\npush refs/heads/dev:refs/heads/dev\n\n";
        let output = Box::pin(run(input)).await;
        assert_eq!(output, "ok refs/heads/main\nok refs/heads/dev\n\n");
    }

    #[tokio::test]
    async fn push_batch_honors_dispatch_cancellation_token() {
        let _guard = GitWorktreeGuard::new();
        let mut cache = SessionCache::new(crate::core::config::Config::default());
        let repo_root = TEST_GIT_REPO.git_dir.parent().unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        let batch = Batch::Push(vec![PushItem::Spec(PushSpec {
            force: false,
            src: "refs/heads/main".to_owned(),
            dst: "refs/heads/main".to_owned(),
        })]);
        let mut writer = Vec::new();
        let store = crate::storage::store::Store::new(std::sync::Arc::new(
            object_store::memory::InMemory::new(),
        ));

        dispatch_batch(
            &batch,
            &HelperOptions::default(),
            &mut writer,
            Some(&store),
            &PushStaging::Missing,
            "remote-helper-cancel",
            &mut cache,
            "origin",
            Some(repo_root),
            OutputMode::Text,
            None,
            Some("crab://bucket/remote-helper-cancel"),
            None,
            None,
            &cancel,
        )
        .await
        .expect("dispatch push batch");

        let output = String::from_utf8(writer).expect("utf8 helper output");
        assert!(
            output.contains("error refs/heads/main internal"),
            "cancelled push must be rejected, got {output:?}"
        );
        assert!(
            output.contains("CRAB-E0090"),
            "cancelled push should preserve cancellation code, got {output:?}"
        );
    }

    #[tokio::test]
    async fn cancelled_store_setup_fails_session_without_protocol_success() {
        use std::io::Cursor;
        use tokio::io::{AsyncReadExt, duplex};

        struct DuplexIo {
            reader: BufReader<Cursor<Vec<u8>>>,
            writer: tokio::io::DuplexStream,
        }

        impl StdIo for DuplexIo {
            type Reader = BufReader<Cursor<Vec<u8>>>;
            type Writer = tokio::io::DuplexStream;

            fn split(self) -> (Self::Reader, Self::Writer) {
                (self.reader, self.writer)
            }
        }

        let _guard = GitWorktreeGuard::new();
        let input = b"push refs/heads/main:refs/heads/main\n\n".to_vec();
        let (writer_tx, mut writer_rx) = duplex(64 * 1024);
        let io = DuplexIo {
            reader: BufReader::new(Cursor::new(input)),
            writer: writer_tx,
        };
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        let mut output = Vec::new();
        let url = test_url();

        let helper = run_remote_helper("origin", &url, io, cancel);
        let reader = writer_rx.read_to_end(&mut output);
        let (helper_result, read_result) =
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                tokio::join!(helper, reader)
            })
            .await
            .expect("remote helper should exit after cancelled push");

        let error = helper_result.expect_err("cancelled setup must fail the helper session");
        assert!(matches!(error, CrabError::Cancelled));
        read_result.expect("read helper output");
        let output = String::from_utf8(output).expect("utf8 helper output");
        assert!(
            !output.contains("ok refs/heads/main"),
            "cancelled setup must not emit protocol success, got {output:?}"
        );
    }

    #[tokio::test]
    async fn push_dispatch_publishes_and_hydrates_staged_pointer_through_v2() {
        use crate::storage::store::Store;
        use crab_staging::StagingAreaReadOnly;
        use object_store::memory::InMemory;

        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("create repo");
        let cache_dir = tmp.path().join("cache");
        let _cache_guard = CacheDirGuard::new(&cache_dir);

        run_git(&repo, &["init", "-q"]);
        run_git(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        run_git(&repo, &["config", "user.email", "helper-push@crab.local"]);
        run_git(&repo, &["config", "user.name", "Crab Helper Push"]);

        let content = deterministic_bytes(1_048_576);
        let pointer = stage_content(
            repo.join(".crab/staging"),
            std::path::Path::new("large.bin"),
            &content,
            true,
            None,
        )
        .await;
        let pointer_bytes = pointer.serialize();
        std::fs::write(repo.join("large.bin"), &pointer_bytes).expect("write pointer");
        let mut sibling_content = deterministic_bytes(786_432);
        sibling_content.iter_mut().for_each(|byte| *byte ^= 0xa5);
        let sibling_pointer = stage_content(
            repo.join(".crab/staging"),
            std::path::Path::new("sibling.bin"),
            &sibling_content,
            true,
            None,
        )
        .await;
        let sibling_pointer_bytes = sibling_pointer.serialize();
        std::fs::write(repo.join("sibling.bin"), &sibling_pointer_bytes)
            .expect("write sibling pointer");
        // Published prepared xorbs are complete push authority. Losing redundant
        // raw segments must not force a second whole-file reconstruction.
        for entry in
            std::fs::read_dir(repo.join(".crab/staging/segments")).expect("read staging segments")
        {
            let path = entry.expect("staging segment entry").path();
            if path.is_file() {
                std::fs::remove_file(path).expect("remove redundant raw segment authority");
            }
        }
        run_git(&repo, &["add", "large.bin", "sibling.bin"]);
        run_git(&repo, &["commit", "-qm", "store pointer"]);

        let git_dir = repo.join(".git");
        let _git_guard = GitEnvCwdGuard::set(&repo, &git_dir, &repo);
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store.clone(), "remote-helper-dispatch".to_owned());
        initialize_test_remote(&store, "remote-helper-dispatch").await;
        let staging = Arc::new(
            StagingAreaReadOnly::open(repo.join(".crab/staging"))
                .await
                .expect("open staging readonly"),
        );
        let mut config = crate::core::config::Config::default();
        config.metadb.chunk_index.local_path =
            Some(tmp.path().join("metadb-cache/chunk-index.sqlite"));
        let mut cache = SessionCache::new(config);
        let cancel = tokio_util::sync::CancellationToken::new();
        let mut writer = Vec::new();
        let batch = Batch::Push(vec![PushItem::Spec(PushSpec {
            force: false,
            src: "refs/heads/main".to_owned(),
            dst: "refs/heads/main".to_owned(),
        })]);

        Box::pin(dispatch_batch(
            &batch,
            &HelperOptions::default(),
            &mut writer,
            Some(&store),
            &PushStaging::Ready(staging),
            "remote-helper-dispatch",
            &mut cache,
            "origin",
            Some(&repo),
            OutputMode::Text,
            None,
            Some("crab://bucket/remote-helper-dispatch"),
            None,
            None,
            &cancel,
        ))
        .await
        .expect("dispatch push batch");

        let output = String::from_utf8(writer).expect("utf8 helper output");
        assert_eq!(output, "ok refs/heads/main\n\n");
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let view = crab_read::capsule_protocol::open_view(
            &layout,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: 32 * 1024 * 1024,
                max_frontier_bytes: 64 * 1024 * 1024,
            },
        )
        .await
        .expect("capsule-protocol repository is readable");
        assert_eq!(view.refs().len(), 1);
        let catalog = crab_metadata::capsule_protocol::load_pointer_catalog(&layout)
            .await
            .expect("load pointer catalog");
        let expected_file_hash = crab_xet::hash::MerkleHash::from(pointer.file_hash).hex();
        assert!(
            catalog.files().contains_key(&expected_file_hash),
            "catalog keys {:?}, expected {expected_file_hash}",
            catalog.files().keys().collect::<Vec<_>>()
        );

        let caching = crab_cache_store::CachingStore::new(
            store.as_storage().clone(),
            &crate::core::config::CacheConfig::default(),
        )
        .expect("build read cache");
        let hydrator = crab_read::ReadRuntimeBuilder::new(caching, layout.clone(), 2)
            .build()
            .expect("build hydrator");
        let reconstructed = hydrator
            .reconstruct_from_pointer(&pointer_bytes)
            .await
            .expect("hydrate v2 pointer");
        assert_eq!(reconstructed, content);
        let reconstructed = hydrator
            .reconstruct_from_pointer(&sibling_pointer_bytes)
            .await
            .expect("hydrate sibling v2 pointer from shared shard");
        assert_eq!(reconstructed, sibling_content);

        let mut updated_content = content.clone();
        let last = updated_content.len() - 1;
        updated_content[last] ^= 0x5a;
        let updated_pointer = stage_content(
            repo.join(".crab/staging"),
            std::path::Path::new("large.bin"),
            &updated_content,
            false,
            None,
        )
        .await;
        let updated_pointer_bytes = updated_pointer.serialize();
        std::fs::write(repo.join("large.bin"), &updated_pointer_bytes).expect("update pointer");
        run_git(&repo, &["add", "large.bin"]);
        run_git(&repo, &["commit", "-qm", "update pointer"]);
        let staging = Arc::new(
            StagingAreaReadOnly::open(repo.join(".crab/staging"))
                .await
                .expect("reopen staging readonly"),
        );
        let mut writer = Vec::new();
        Box::pin(dispatch_batch(
            &batch,
            &HelperOptions::default(),
            &mut writer,
            Some(&store),
            &PushStaging::Ready(staging),
            "remote-helper-dispatch",
            &mut cache,
            "origin",
            Some(&repo),
            OutputMode::Text,
            None,
            Some("crab://bucket/remote-helper-dispatch"),
            None,
            None,
            &cancel,
        ))
        .await
        .expect("dispatch incremental pointer push");
        assert_eq!(
            String::from_utf8(writer).expect("utf8 output"),
            "ok refs/heads/main\n\n"
        );

        let updated_catalog = crab_metadata::capsule_protocol::load_pointer_catalog(&layout)
            .await
            .expect("load updated pointer catalog");
        let updated_hash = crab_xet::hash::MerkleHash::from(updated_pointer.file_hash).hex();
        let updated_file = &updated_catalog.files()[&updated_hash];
        let closure = updated_catalog.shards()[updated_file.shard_hash()].xorb_hashes();
        assert!(
            closure
                .iter()
                .any(|hash| catalog.xorbs().contains_key(hash)),
            "incremental file must reuse a base xorb"
        );
        assert!(
            closure
                .iter()
                .any(|hash| !catalog.xorbs().contains_key(hash)),
            "changed chunks must publish a new xorb"
        );
        let fetched = tempfile::tempdir().expect("fresh fetch target");
        run_git(fetched.path(), &["init", "--bare", "-q"]);
        let view = crab_read::capsule_protocol::open_view(
            &layout,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: 32 * 1024 * 1024,
                max_frontier_bytes: 64 * 1024 * 1024,
            },
        )
        .await
        .expect("open v2 clone view");
        crab_read::capsule_protocol::install_git_packs(&view, fetched.path(), 64 * 1024 * 1024)
            .await
            .expect("install clone packs");
        let tip = &view.refs()["refs/heads/main"];
        let fetched_pointer = run_git(fetched.path(), &["show", &format!("{tip}:large.bin")]);
        assert_eq!(fetched_pointer, updated_pointer_bytes);
        run_git(fetched.path(), &["fsck", "--strict", "--no-dangling"]);
        let reconstructed = hydrator
            .reconstruct_from_pointer(&fetched_pointer)
            .await
            .expect("hydrate incrementally deduplicated v2 pointer");
        assert_eq!(reconstructed, updated_content);

        crate::cmd::repack::run_repack_from_root(
            &store,
            "remote-helper-dispatch",
            view.root_snapshot().clone(),
            false,
            &cancel,
        )
        .await
        .expect("repack pointer repository");
        let checkpoint_root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .expect("checkpoint root");
        let checkpoint_digest = checkpoint_root.record().digest().to_owned();
        assert_eq!(
            checkpoint_root
                .record()
                .root()
                .checkpoint()
                .unwrap()
                .format(),
            1
        );
        let repeated = crate::cmd::repack::run_repack_from_root(
            &store,
            "remote-helper-dispatch",
            checkpoint_root,
            false,
            &cancel,
        )
        .await
        .expect("repeat repack must preserve compacted capsule history");
        assert_eq!((repeated.bytes_read, repeated.bytes_written), (0, 0));
        let checkpointed = crab_read::capsule_protocol::open_view(
            &layout,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: 32 * 1024 * 1024,
                max_frontier_bytes: 64 * 1024 * 1024,
            },
        )
        .await
        .expect("open layered pointer checkpoint");
        assert_eq!(checkpointed.root().digest(), checkpoint_digest);
        assert_eq!(checkpointed.refs(), view.refs());
        let checkpoint_clone = tempfile::tempdir().expect("checkpoint clone target");
        run_git(checkpoint_clone.path(), &["init", "--bare", "-q"]);
        crab_read::capsule_protocol::install_git_packs_from_store(
            &checkpointed,
            &layout,
            checkpoint_clone.path(),
            64 * 1024 * 1024,
            None,
            &cancel,
        )
        .await
        .expect("clone layered pointer checkpoint");
        assert_eq!(
            run_git(
                checkpoint_clone.path(),
                &["show", &format!("{tip}:large.bin")]
            ),
            updated_pointer_bytes
        );
        assert_eq!(
            run_git(
                checkpoint_clone.path(),
                &["show", &format!("{tip}:sibling.bin")]
            ),
            sibling_pointer_bytes
        );
        run_git(
            checkpoint_clone.path(),
            &["fsck", "--strict", "--no-dangling"],
        );
        let compacted_catalog = crab_metadata::capsule_protocol::load_pointer_catalog(&layout)
            .await
            .expect("load checkpointed pointer catalog");
        assert_eq!(compacted_catalog, updated_catalog);
        let reconstructed = hydrator
            .reconstruct_from_pointer(&fetched_pointer)
            .await
            .expect("hydrate pointer after checkpoint");
        assert_eq!(reconstructed, updated_content);

        // Use published proof identities, as add does. Invented IDs are stale
        // authority and cannot justify deleting the local payload copy.
        let chunk_hashes = updated_catalog
            .xorbs()
            .values()
            .flat_map(|entry| entry.chunks())
            .map(|chunk| {
                crab_xet::hash::MerkleHash::from_hex(chunk.hash()).expect("catalog chunk hash")
            })
            .collect::<Vec<_>>();
        let candidates = crab_metadata::capsule_protocol::CapsuleChunkIndex::new(&layout)
            .candidates(
                store.as_storage(),
                &chunk_hashes,
                crab_metadata::capsule_protocol::MAX_CATALOG_BYTES,
            )
            .await
            .expect("load published remote candidates");
        let remote_candidates = candidates
            .placements
            .into_iter()
            .map(|(hash, placement)| {
                (
                    crab_xet::hash::MerkleHash::from(hash),
                    crab_staging::push_plan::ExistingChunkCandidate {
                        xorb_ref: crab_xet::xorb::format::XorbRef {
                            xorb_hash: crab_xet::hash::MerkleHash::from(placement.xorb_hash),
                            chunk_index: placement.chunk_index,
                            uncompressed_size: placement.uncompressed_size,
                        },
                        placement_id: placement.placement_id(),
                        origin_proof_id: placement.origin_proof_id,
                    },
                )
            })
            .collect::<std::collections::HashMap<_, _>>();
        assert!(
            chunk_hashes
                .iter()
                .all(|hash| remote_candidates.contains_key(hash))
        );

        drop(_git_guard);
        let consumer = tmp.path().join("consumer");
        std::fs::create_dir_all(&consumer).expect("create consumer repo");
        run_git(&consumer, &["init", "-q", "--initial-branch=main"]);
        run_git(
            &consumer,
            &["config", "user.email", "consumer-push@crab.local"],
        );
        run_git(&consumer, &["config", "user.name", "Crab Consumer Push"]);
        let consumer_pointer = stage_content(
            consumer.join(".crab/staging"),
            std::path::Path::new("shared.bin"),
            &updated_content,
            false,
            Some(&remote_candidates),
        )
        .await;
        let consumer_pointer_bytes = consumer_pointer.serialize();
        std::fs::write(consumer.join("shared.bin"), &consumer_pointer_bytes)
            .expect("write consumer pointer");
        for entry in std::fs::read_dir(consumer.join(".crab/staging/segments"))
            .expect("read consumer staging segments")
        {
            let path = entry.expect("consumer staging segment entry").path();
            if path.is_file() {
                std::fs::remove_file(path).expect("remove consumer raw segment authority");
            }
        }
        run_git(&consumer, &["add", "shared.bin"]);
        run_git(&consumer, &["commit", "-qm", "reuse remote xorb"]);

        let consumer_git_dir = consumer.join(".git");
        let _consumer_git_guard = GitEnvCwdGuard::set(&consumer, &consumer_git_dir, &consumer);
        initialize_test_remote(&store, "remote-helper-cold-consumer").await;
        let consumer_staging = Arc::new(
            StagingAreaReadOnly::open(consumer.join(".crab/staging"))
                .await
                .expect("open consumer staging readonly"),
        );
        let mut consumer_config = crate::core::config::Config::default();
        consumer_config.metadb.chunk_index.local_path =
            Some(tmp.path().join("consumer-metadb/chunk-index.sqlite"));
        let mut consumer_cache = SessionCache::new(consumer_config);
        let mut consumer_writer = Vec::new();
        Box::pin(dispatch_batch(
            &batch,
            &HelperOptions::default(),
            &mut consumer_writer,
            Some(&store),
            &PushStaging::Ready(consumer_staging),
            "remote-helper-cold-consumer",
            &mut consumer_cache,
            "origin",
            Some(&consumer),
            OutputMode::Text,
            None,
            Some("crab://bucket/remote-helper-cold-consumer"),
            None,
            None,
            &cancel,
        ))
        .await
        .expect("dispatch cross-repository pointer push");
        assert_eq!(
            String::from_utf8(consumer_writer).expect("consumer output"),
            "ok refs/heads/main\n\n"
        );

        let consumer_layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            "remote-helper-cold-consumer".to_owned(),
            router.global_prefix().to_owned(),
        );
        let consumer_hydrator = crab_read::ReadRuntimeBuilder::new(
            crab_cache_store::CachingStore::new(
                store.as_storage().clone(),
                &crate::core::config::CacheConfig::default(),
            )
            .expect("build consumer read cache"),
            consumer_layout,
            2,
        )
        .build()
        .expect("build consumer hydrator");
        let consumer_reconstructed = consumer_hydrator
            .reconstruct_from_pointer(&consumer_pointer_bytes)
            .await
            .expect("hydrate cross-repository pointer");
        assert_eq!(consumer_reconstructed, updated_content);
    }

    #[tokio::test]
    async fn multi_command_session() {
        let input = "capabilities\noption progress false\nlist\n";
        let output = run(input).await;
        let expected = format!(
            "fetch\npush\noption\ncheck-connectivity\nshallow\nstateless-connect\nagent=crab/{}\n\nok\n\n",
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(output, expected);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resolved_protocol_session_pushes_lists_and_fetches_real_refs() {
        let tmp = tempfile::tempdir().expect("session tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("create repo");
        run_git(&repo, &["init", "-q", "--initial-branch=main"]);
        run_git(
            &repo,
            &["config", "user.email", "helper-session@crab.local"],
        );
        run_git(&repo, &["config", "user.name", "Crab Helper Session"]);
        std::fs::write(repo.join("tracked.txt"), b"resolved helper session\n")
            .expect("write tracked file");
        run_git(&repo, &["add", "tracked.txt"]);
        run_git(&repo, &["commit", "-qm", "session fixture"]);
        run_git(&repo, &["branch", "dev"]);
        run_git(&repo, &["tag", "-a", "v1", "-m", "version one"]);
        let commit = String::from_utf8(run_git(&repo, &["rev-parse", "HEAD"]))
            .expect("commit utf8")
            .trim()
            .to_owned();
        let tag_oid = String::from_utf8(run_git(&repo, &["rev-parse", "refs/tags/v1"]))
            .expect("tag utf8")
            .trim()
            .to_owned();
        let git_dir = repo.join(".git");
        let _git_guard = GitEnvCwdGuard::set(&repo, &git_dir, &repo);
        let store = crate::storage::store::Store::new(std::sync::Arc::new(
            object_store::memory::InMemory::new(),
        ));
        let prefix = "resolved-protocol-session";
        initialize_test_remote(&store, prefix).await;

        let push_context = test_context(store.clone(), prefix);
        let push_input = concat!(
            "capabilities\n",
            "list for-push\n",
            "push refs/heads/main:refs/heads/main\n",
            "push refs/heads/dev:refs/heads/dev\n",
            "push refs/tags/v1:refs/tags/v1\n",
            "\n"
        );
        let (push_output, push_result) = Box::pin(run_with_context(
            push_input,
            push_context,
            tokio_util::sync::CancellationToken::new(),
        ))
        .await;
        push_result.expect("push protocol session");
        assert!(push_output.contains("ok refs/heads/main\n"));
        assert!(push_output.contains("ok refs/heads/dev\n"));
        assert!(push_output.contains("ok refs/tags/v1\n"));

        let router = StoreLayout::new(store.clone(), prefix.to_owned());
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let view = crab_read::capsule_protocol::open_view(
            &layout,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: 32 * 1024 * 1024,
                max_frontier_bytes: 64 * 1024 * 1024,
            },
        )
        .await
        .expect("pushed capsule-protocol view");
        assert_eq!(view.refs().get("refs/heads/main"), Some(&commit));
        assert_eq!(view.refs().get("refs/heads/dev"), Some(&commit));
        assert_eq!(view.refs().get("refs/tags/v1"), Some(&tag_oid));

        run_git(&repo, &["update-ref", "-d", "refs/tags/v1"]);
        let loose_tag = git_dir
            .join("objects")
            .join(&tag_oid[..2])
            .join(&tag_oid[2..]);
        std::fs::remove_file(&loose_tag).expect("remove source tag object before fetch");

        let fetch_context = test_context(store, prefix);
        let fetch_input = format!(
            "option followtags true\nlist\nfetch {commit} refs/heads/main\nfetch {commit} refs/heads/dev\n\n"
        );
        let (fetch_output, fetch_result) = Box::pin(run_with_context(
            &fetch_input,
            fetch_context,
            tokio_util::sync::CancellationToken::new(),
        ))
        .await;
        fetch_result.expect("fetch protocol session");
        assert!(fetch_output.contains(&format!("{commit} refs/heads/main\n")));
        assert!(fetch_output.contains(&format!("{commit} refs/heads/dev\n")));
        assert!(fetch_output.contains(&format!("{tag_oid} refs/tags/v1\n")));
        assert!(
            std::fs::read_dir(git_dir.join("objects/pack"))
                .expect("read installed pack directory")
                .filter_map(std::result::Result::ok)
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "pack")),
            "fetch batch must install the pushed pack"
        );
        assert_eq!(
            String::from_utf8(run_git(&repo, &["cat-file", "-t", &tag_oid]))
                .expect("tag type utf8")
                .trim(),
            "tag",
            "followtags fetch must install the annotated tag object from the complete pack"
        );
        assert!(
            !git_dir.join("refs/tags/v1").exists(),
            "the helper installs objects; the invoking Git client owns local ref updates"
        );
    }

    #[tokio::test]
    async fn protocol_session_store_failure_returns_error_without_success() {
        let store = crate::storage::store::Store::new(std::sync::Arc::new(ReadFailingStore {
            inner: object_store::memory::InMemory::new(),
        }));
        let context = test_context(store, "read-failure");

        let (output, result) = run_with_context(
            "list\n",
            context,
            tokio_util::sync::CancellationToken::new(),
        )
        .await;

        assert!(matches!(
            result,
            Err(CrabError::Storage(object_store::Error::NotSupported { .. }))
        ));
        assert!(
            output.is_empty(),
            "failed list must not emit empty-repo success"
        );
    }

    #[tokio::test]
    async fn eof_with_no_commands_returns_ok() {
        let output = run("").await;
        assert_eq!(output, "");
    }

    #[test]
    fn parse_fetch_command() {
        let cmd = parse_command("fetch abc123 refs/heads/main").unwrap();
        assert_eq!(
            cmd,
            HelperCommand::Fetch(FetchEntry {
                sha: "abc123".into(),
                ref_name: "refs/heads/main".into(),
            })
        );
    }

    #[test]
    fn parse_push_command_no_force() {
        let cmd = parse_command("push refs/heads/main:refs/heads/main").unwrap();
        assert_eq!(
            cmd,
            HelperCommand::Push(PushSpec {
                force: false,
                src: "refs/heads/main".into(),
                dst: "refs/heads/main".into(),
            })
        );
    }

    #[test]
    fn parse_push_command_force() {
        let cmd = parse_command("push +refs/heads/main:refs/heads/main").unwrap();
        assert_eq!(
            cmd,
            HelperCommand::Push(PushSpec {
                force: true,
                src: "refs/heads/main".into(),
                dst: "refs/heads/main".into(),
            })
        );
    }

    #[test]
    fn parse_option_command() {
        let cmd = parse_command("option progress true").unwrap();
        assert_eq!(
            cmd,
            HelperCommand::Option {
                key: "progress".into(),
                value: "true".into(),
            }
        );
    }

    #[test]
    fn parse_unknown_command_errors() {
        assert!(parse_command("bogus").is_err());
    }

    #[test]
    fn parse_malformed_fetch_errors() {
        assert!(parse_command("fetch onlyonearg").is_err());
    }

    #[test]
    fn parse_malformed_push_errors() {
        assert!(parse_command("push nocolon").is_err());
    }

    #[test]
    fn helper_options_defaults() {
        let opts = HelperOptions::default();
        assert!(opts.progress);
        assert_eq!(opts.verbosity, 1);
        assert!(!opts.check_connectivity);
        assert_eq!(opts.fetch_options, FetchOptions::default());
        assert!(!opts.fetch_options.has_constraints());
    }

    #[test]
    fn ref_lease_parses_absence_existing_and_git_quoted_names() {
        for (value, name, oid) in [
            (
                format!("refs/heads/main:{}", "0".repeat(40)),
                "refs/heads/main",
                None,
            ),
            (
                format!("refs/heads/main:{}", "A".repeat(40)),
                "refs/heads/main",
                Some("a".repeat(40)),
            ),
            (
                format!(r#""refs/heads/\303\251:{}""#, "b".repeat(40)),
                "refs/heads/é",
                Some("b".repeat(40)),
            ),
        ] {
            assert_eq!(parse_ref_lease(&value).unwrap(), (name.to_owned(), oid));
        }
    }

    #[test]
    fn ref_lease_rejects_malformed_values() {
        for value in [
            "refs/heads/main",
            "refs/heads/main:bad",
            "HEAD:0000000000000000000000000000000000000000",
            "\"refs/heads/main:0000000000000000000000000000000000000000",
            "\"refs/heads/main:0000000000000000000000000000000000000000\" trailing",
        ] {
            assert!(parse_ref_lease(value).is_err(), "{value}");
        }
    }

    #[tokio::test]
    async fn ref_lease_option_reaches_capsule_push_and_rejects_conflicting_repeat() {
        let mut options = HelperOptions::default();
        let mut writer = Vec::new();
        let value = format!("refs/heads/main:{}", "a".repeat(40));
        handle_option("cas", &value, &mut options, &mut writer)
            .await
            .unwrap();
        let config = push_config_for_helper(PushConfig::default(), &options);
        assert_eq!(
            config.expected_refs.get("refs/heads/main"),
            Some(&Some("a".repeat(40)))
        );
        let conflicting = format!("refs/heads/main:{}", "b".repeat(40));
        assert!(
            handle_option("cas", &conflicting, &mut options, &mut writer)
                .await
                .is_err()
        );
    }

    #[test]
    fn helper_push_config_applies_atomic_option() {
        let options = HelperOptions {
            atomic: true,
            ..HelperOptions::default()
        };

        let config = push_config_for_helper(PushConfig::default(), &options);

        assert!(config.atomic);
    }

    #[test]
    fn push_spec_display() {
        let cmd = HelperCommand::Push(PushSpec {
            force: true,
            src: "refs/heads/main".into(),
            dst: "refs/heads/main".into(),
        });
        assert_eq!(cmd.to_string(), "push +refs/heads/main:refs/heads/main");
    }

    #[test]
    fn fetch_entry_display() {
        let cmd = HelperCommand::Fetch(FetchEntry {
            sha: "abc123".into(),
            ref_name: "refs/heads/main".into(),
        });
        assert_eq!(cmd.to_string(), "fetch abc123 refs/heads/main");
    }

    #[test]
    fn push_delete_refspec() {
        // Empty src means delete the remote ref
        let cmd = parse_command("push :refs/heads/old").unwrap();
        assert_eq!(
            cmd,
            HelperCommand::Push(PushSpec {
                force: false,
                src: String::new(),
                dst: "refs/heads/old".into(),
            })
        );
    }

    // --- HEAD symref parsing ---

    #[test]
    fn parse_head_symref_main() {
        let body = b"ref: refs/heads/main\n";
        let target = parse_head_symref(body).unwrap();
        assert_eq!(target, "refs/heads/main");
    }

    #[test]
    fn parse_head_symref_feature_branch() {
        let body = b"ref: refs/heads/feature/my-branch\n";
        let target = parse_head_symref(body).unwrap();
        assert_eq!(target, "refs/heads/feature/my-branch");
    }

    #[test]
    fn parse_head_symref_develop() {
        let body = b"ref: refs/heads/develop\n";
        let target = parse_head_symref(body).unwrap();
        assert_eq!(target, "refs/heads/develop");
    }

    #[test]
    fn parse_head_symref_without_trailing_newline() {
        // Tolerate missing trailing newline
        let body = b"ref: refs/heads/main";
        let target = parse_head_symref(body).unwrap();
        assert_eq!(target, "refs/heads/main");
    }

    #[test]
    fn parse_head_symref_rejects_missing_prefix() {
        let body = b"refs/heads/main\n";
        assert!(parse_head_symref(body).is_err());
    }

    #[test]
    fn parse_head_symref_rejects_bare_sha() {
        let body = b"abc123def456\n";
        assert!(parse_head_symref(body).is_err());
    }

    #[test]
    fn parse_head_symref_rejects_empty() {
        assert!(parse_head_symref(b"").is_err());
    }

    #[test]
    fn parse_head_symref_rejects_non_refs_target() {
        let body = b"ref: HEAD\n";
        assert!(parse_head_symref(body).is_err());
    }

    #[test]
    fn parse_head_symref_rejects_invalid_utf8() {
        let body: &[u8] = &[0xff, 0xfe, 0x00];
        assert!(parse_head_symref(body).is_err());
    }

    // --- ListOutput formatting ---

    #[test]
    fn format_list_output_with_head_and_refs() {
        let output = ListOutput {
            refs: vec![
                RefEntry {
                    sha: "abc123".into(),
                    ref_name: "refs/heads/main".into(),
                    peeled: None,
                },
                RefEntry {
                    sha: "def456".into(),
                    ref_name: "refs/heads/dev".into(),
                    peeled: None,
                },
            ],
            head_symref: Some("refs/heads/main".into()),
        };
        let formatted = format_list_output(&output);
        assert_eq!(
            formatted,
            "@refs/heads/main HEAD\nabc123 refs/heads/main\ndef456 refs/heads/dev\n\n"
        );
    }

    #[test]
    fn format_list_output_empty() {
        let output = ListOutput {
            refs: Vec::new(),
            head_symref: None,
        };
        assert_eq!(format_list_output(&output), "\n");
    }

    #[test]
    fn format_list_output_refs_only_no_head() {
        let output = ListOutput {
            refs: vec![RefEntry {
                sha: "aaa111".into(),
                ref_name: "refs/tags/v1.0".into(),
                peeled: None,
            }],
            head_symref: None,
        };
        assert_eq!(format_list_output(&output), "aaa111 refs/tags/v1.0\n\n");
    }

    // --- list for-push filtering ---

    #[test]
    fn filter_list_for_push_omits_head_symref() {
        let output = ListOutput {
            refs: vec![
                RefEntry {
                    sha: "abc123".into(),
                    ref_name: "refs/heads/main".into(),
                    peeled: None,
                },
                RefEntry {
                    sha: "def456".into(),
                    ref_name: "refs/heads/dev".into(),
                    peeled: None,
                },
            ],
            head_symref: Some("refs/heads/main".into()),
        };
        let filtered = filter_list_for_push(output, true);
        assert!(filtered.head_symref.is_none());
        assert_eq!(filtered.refs.len(), 2);

        let formatted = format_list_output(&filtered);
        assert!(!formatted.contains("HEAD"));
        assert!(formatted.contains("abc123 refs/heads/main"));
        assert!(formatted.contains("def456 refs/heads/dev"));
    }

    #[test]
    fn filter_list_for_push_false_preserves_head_symref() {
        let output = ListOutput {
            refs: vec![RefEntry {
                sha: "abc123".into(),
                ref_name: "refs/heads/main".into(),
                peeled: None,
            }],
            head_symref: Some("refs/heads/main".into()),
        };
        let filtered = filter_list_for_push(output, false);
        assert_eq!(filtered.head_symref.as_deref(), Some("refs/heads/main"));
        assert_eq!(filtered.refs.len(), 1);

        let formatted = format_list_output(&filtered);
        assert!(formatted.contains("@refs/heads/main HEAD"));
        assert!(formatted.contains("abc123 refs/heads/main"));
    }

    #[test]
    fn filter_list_for_push_no_head_is_noop() {
        // When there's no HEAD symref, for_push filtering is a no-op
        let output = ListOutput {
            refs: vec![RefEntry {
                sha: "abc123".into(),
                ref_name: "refs/heads/main".into(),
                peeled: None,
            }],
            head_symref: None,
        };
        let filtered = filter_list_for_push(output, true);
        assert!(filtered.head_symref.is_none());
        assert_eq!(filtered.refs.len(), 1);
    }

    #[test]
    fn filter_list_for_push_omits_peeled_tag_pseudo_refs() {
        let output = ListOutput {
            refs: vec![RefEntry {
                sha: "a".repeat(40),
                ref_name: "refs/tags/v1".into(),
                peeled: Some("b".repeat(40)),
            }],
            head_symref: None,
        };

        let filtered = filter_list_for_push(output, true);
        let formatted = format_list_output(&filtered);

        assert_eq!(formatted, format!("{} refs/tags/v1\n\n", "a".repeat(40)));
    }

    #[tokio::test]
    async fn atomic_batch_aborts_valid_refs_for_parse_time_rejection() {
        let output = run("option atomic true\n\
             push refs/heads/main:refs/heads/main\n\
             push refs/tags/v1^{}:refs/tags/v1^{}\n\n")
        .await;

        assert!(output.contains("error refs/heads/main atomic-abort"));
        assert!(output.contains("error refs/tags/v1^{} bad-refname"));
        assert!(!output.contains("ok refs/heads/main"));
    }

    #[tokio::test]
    async fn dry_run_previews_without_remote_state_or_auth_preparation() {
        let store =
            crate::storage::store::Store::new(Arc::new(object_store::memory::InMemory::new()));
        let mut context = test_context(store.clone(), "preview");
        context.cache.config.auth.provider = crate::core::config::AuthProvider::CrabAuth;
        let (output, result) = run_with_context(
            "option dry-run true\npush refs/heads/main:refs/heads/main\npush :refs/heads/retired\n\n",
            context,
            tokio_util::sync::CancellationToken::new(),
        )
        .await;
        result.expect("preview must not prepare auth or open a remote repository");
        assert_eq!(output, "ok\nok refs/heads/main\nok refs/heads/retired\n\n");
        assert!(
            store
                .list_prefix(&object_store::path::Path::from(""))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn dry_run_preserves_atomic_parse_rejection() {
        let output = run("option dry-run true\noption atomic true\n\
            push refs/heads/main:refs/heads/main\n\
            push refs/tags/v1^{}:refs/tags/v1^{}\n\n")
        .await;
        assert!(output.contains("error refs/heads/main atomic-abort"));
        assert!(output.contains("error refs/tags/v1^{} bad-refname"));
        assert!(!output.contains("ok refs/heads/main"));
    }

    #[tokio::test]
    async fn dry_run_option_is_reversible_and_rejects_invalid_values() {
        let mut options = HelperOptions::default();
        let mut output = Vec::new();
        handle_option("dry-run", "true", &mut options, &mut output)
            .await
            .unwrap();
        assert!(options.dry_run);
        handle_option("dry-run", "false", &mut options, &mut output)
            .await
            .unwrap();
        assert!(!options.dry_run);
        assert!(
            handle_option("dry-run", "maybe", &mut options, &mut output)
                .await
                .is_err()
        );
    }

    // --- format_push_response ---

    #[test]
    fn format_push_response_all_ok() {
        use crate::git::push::{PushResult, RefPushOutcome};
        use std::collections::HashMap;

        let specs = vec![
            PushSpec {
                force: false,
                src: "refs/heads/main".into(),
                dst: "refs/heads/main".into(),
            },
            PushSpec {
                force: false,
                src: "refs/heads/dev".into(),
                dst: "refs/heads/dev".into(),
            },
        ];
        let mut outcomes = HashMap::new();
        outcomes.insert("refs/heads/main".to_owned(), RefPushOutcome::Ok);
        outcomes.insert("refs/heads/dev".to_owned(), RefPushOutcome::Ok);
        let result = PushResult::new(outcomes);

        let response = format_push_response(&result, &specs);
        assert_eq!(response, "ok refs/heads/main\nok refs/heads/dev\n\n");
    }

    #[test]
    fn format_push_response_mixed_ok_and_error() {
        use crate::git::push::{PushResult, RefPushOutcome};
        use std::collections::HashMap;

        let specs = vec![
            PushSpec {
                force: false,
                src: "refs/heads/main".into(),
                dst: "refs/heads/main".into(),
            },
            PushSpec {
                force: false,
                src: "refs/heads/dev".into(),
                dst: "refs/heads/dev".into(),
            },
        ];
        let mut outcomes = HashMap::new();
        outcomes.insert("refs/heads/main".to_owned(), RefPushOutcome::Ok);
        outcomes.insert(
            "refs/heads/dev".to_owned(),
            RefPushOutcome::Rejected(crate::git::push::PushRejectReason::Internal(
                "non-fast-forward".to_owned(),
            )),
        );
        let result = PushResult::new(outcomes);

        let response = format_push_response(&result, &specs);
        assert_eq!(
            response,
            "ok refs/heads/main\nerror refs/heads/dev internal (internal error: non-fast-forward)\n\n"
        );
    }

    #[test]
    fn format_push_response_error_reason_included() {
        use crate::git::push::{PushResult, RefPushOutcome};
        use std::collections::HashMap;

        let specs = vec![PushSpec {
            force: false,
            src: "refs/heads/main".into(),
            dst: "refs/heads/main".into(),
        }];
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "refs/heads/main".to_owned(),
            RefPushOutcome::Rejected(crate::git::push::PushRejectReason::Internal(
                "CAS conflict on ref".to_owned(),
            )),
        );
        let result = PushResult::new(outcomes);

        let response = format_push_response(&result, &specs);
        assert_eq!(
            response,
            "error refs/heads/main internal (internal error: CAS conflict on ref)\n\n"
        );
    }

    #[test]
    fn format_push_response_keeps_failure_detail_on_one_protocol_line() {
        use crate::git::push::{PushRejectReason, PushResult, RefPushOutcome};
        use std::collections::HashMap;

        let specs = vec![PushSpec {
            force: false,
            src: "refs/heads/main".into(),
            dst: "refs/heads/main".into(),
        }];
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "refs/heads/main".to_owned(),
            RefPushOutcome::Rejected(PushRejectReason::Internal(
                "git rev-list failed:\nfatal: missing blob\r\n".to_owned(),
            )),
        );

        let response = format_push_response(&PushResult::new(outcomes), &specs);

        assert_eq!(
            response,
            "error refs/heads/main internal (internal error: git rev-list failed: fatal: missing blob)\n\n"
        );
    }

    #[test]
    fn format_push_response_preserves_transient_tag() {
        use crate::git::push::{PushRejectReason, PushResult, RefPushOutcome};
        use std::collections::HashMap;

        let specs = vec![PushSpec {
            force: false,
            src: "refs/heads/main".into(),
            dst: "refs/heads/main".into(),
        }];
        let outcomes = HashMap::from([(
            "refs/heads/main".to_owned(),
            RefPushOutcome::Rejected(PushRejectReason::Throttled {
                retry_after_secs: Some(3),
            }),
        )]);

        let response = format_push_response(&PushResult::new(outcomes), &specs);

        assert_eq!(
            response,
            "error refs/heads/main transient (storage throttled; retry after 3s)\n\n"
        );
    }

    #[test]
    fn format_push_response_preserves_spec_order() {
        use crate::git::push::{PushResult, RefPushOutcome};
        use std::collections::HashMap;

        let specs = vec![
            PushSpec {
                force: false,
                src: "refs/tags/v2.0".into(),
                dst: "refs/tags/v2.0".into(),
            },
            PushSpec {
                force: false,
                src: "refs/heads/main".into(),
                dst: "refs/heads/main".into(),
            },
            PushSpec {
                force: true,
                src: "refs/heads/dev".into(),
                dst: "refs/heads/dev".into(),
            },
        ];
        let mut outcomes = HashMap::new();
        outcomes.insert("refs/tags/v2.0".to_owned(), RefPushOutcome::Ok);
        outcomes.insert("refs/heads/main".to_owned(), RefPushOutcome::Ok);
        outcomes.insert(
            "refs/heads/dev".to_owned(),
            RefPushOutcome::Rejected(crate::git::push::PushRejectReason::Internal(
                "rejected".to_owned(),
            )),
        );
        let result = PushResult::new(outcomes);

        let response = format_push_response(&result, &specs);
        let lines: Vec<&str> = response.lines().collect();
        assert_eq!(lines[0], "ok refs/tags/v2.0");
        assert_eq!(lines[1], "ok refs/heads/main");
        assert_eq!(
            lines[2],
            "error refs/heads/dev internal (internal error: rejected)"
        );
    }

    #[test]
    fn format_push_response_missing_outcome_treated_as_error() {
        use crate::git::push::{PushResult, RefPushOutcome};
        use std::collections::HashMap;

        let specs = vec![
            PushSpec {
                force: false,
                src: "refs/heads/main".into(),
                dst: "refs/heads/main".into(),
            },
            PushSpec {
                force: false,
                src: "refs/heads/orphan".into(),
                dst: "refs/heads/orphan".into(),
            },
        ];
        let mut outcomes = HashMap::new();
        outcomes.insert("refs/heads/main".to_owned(), RefPushOutcome::Ok);
        // refs/heads/orphan intentionally missing from outcomes
        let result = PushResult::new(outcomes);

        let response = format_push_response(&result, &specs);
        assert!(response.contains("ok refs/heads/main"));
        assert!(response.contains("error refs/heads/orphan missing outcome"));
    }

    #[test]
    fn format_push_response_empty_batch() {
        use crate::git::push::PushResult;

        let specs: Vec<PushSpec> = Vec::new();
        let result = PushResult::empty();

        let response = format_push_response(&result, &specs);
        assert_eq!(response, "\n");
    }

    #[test]
    fn push_result_event_includes_active_active_commit_metadata() {
        use crate::git::push::{PushCommitMetadata, PushResult, RefPushOutcome};
        use crab_coordination::write_coordinator::PushTransactionState;
        use std::collections::HashMap;

        let spec = PushSpec {
            force: false,
            src: "refs/heads/main".into(),
            dst: "refs/heads/main".into(),
        };
        let mut outcomes = HashMap::new();
        outcomes.insert(spec.dst.clone(), RefPushOutcome::Ok);
        let result = PushResult::new(outcomes).with_active_active_commit(PushCommitMetadata {
            operation_id: "op-456".into(),
            coordinator_epoch: 9,
            writer: "west".into(),
            writer_region: "us-west-2".into(),
            commit_sequence: Some(3),
            commit_state: PushTransactionState::Materialized,
        });

        let payload = build_push_result_event(&result, &[spec]);

        assert_eq!(payload.operation_id.as_deref(), Some("op-456"));
        assert_eq!(payload.coordinator_epoch, Some(9));
        assert_eq!(payload.writer_region.as_deref(), Some("us-west-2"));
        assert_eq!(payload.commit_state.as_deref(), Some("materialized"));
        assert_eq!(payload.refs[0].status, "ok");
    }

    // --- FetchOptions and FilterSpec ---

    #[test]
    fn fetch_options_default_has_no_constraints() {
        let opts = FetchOptions::default();
        assert!(opts.depth.is_none());
        assert!(opts.filter.is_none());
        assert!(!opts.has_constraints());
    }

    #[test]
    fn fetch_options_depth_only_has_constraints() {
        let opts = FetchOptions {
            depth: Some(3),
            deepen_since: None,
            deepen_not: Vec::new(),
            deepen_relative: false,
            filter: None,
        };
        assert!(opts.has_constraints());
    }

    #[test]
    fn fetch_options_filter_only_has_constraints() {
        let opts = FetchOptions {
            depth: None,
            deepen_since: None,
            deepen_not: Vec::new(),
            deepen_relative: false,
            filter: Some(FilterSpec::BlobNone),
        };
        assert!(opts.has_constraints());
    }

    #[test]
    fn fetch_options_combined_depth_and_filter() {
        let opts = FetchOptions {
            depth: Some(5),
            deepen_since: None,
            deepen_not: Vec::new(),
            deepen_relative: false,
            filter: Some(FilterSpec::BlobNone),
        };
        assert!(opts.has_constraints());
    }

    #[test]
    fn filter_spec_display() {
        assert_eq!(FilterSpec::BlobNone.to_string(), "blob:none");
    }

    // --- option depth / filter parsing ---

    #[tokio::test]
    async fn option_depth_accepted() {
        let output = run("option depth 3\n").await;
        assert_eq!(output, "ok\n");
    }

    #[tokio::test]
    async fn option_filter_blob_none_is_supported() {
        let output = run("option filter blob:none\n").await;
        assert_eq!(output, "ok\n");
    }

    #[tokio::test]
    async fn option_filter_unsupported_spec() {
        let output = run("option filter blob:depth=1\n").await;
        assert_eq!(output, "unsupported\n");
    }

    #[tokio::test]
    async fn unsupported_filter_cannot_reuse_an_earlier_supported_filter() {
        let tip = "a".repeat(40);
        let input = format!(
            "option filter blob:none\noption filter blob:depth=1\nfetch {tip} refs/heads/main\n\n"
        );
        let store =
            crate::storage::store::Store::new(Arc::new(object_store::memory::InMemory::new()));
        let context = test_context(store, "org/unsupported-filter");
        let (output, result) =
            run_with_context(&input, context, tokio_util::sync::CancellationToken::new()).await;
        assert_eq!(output, "ok\nunsupported\n");
        assert!(
            matches!(result, Err(CrabError::Protocol(message)) if message == "unsupported fetch filter")
        );
    }

    #[tokio::test]
    async fn option_check_connectivity_controls_acknowledgement() {
        let mut options = HelperOptions::default();
        let mut writer = Vec::new();

        handle_option("check-connectivity", "true", &mut options, &mut writer)
            .await
            .unwrap();
        assert!(options.check_connectivity);
        assert_eq!(String::from_utf8(writer).unwrap(), "ok\n");
    }

    #[tokio::test]
    async fn option_check_connectivity_rejects_invalid_boolean() {
        let output = run("option check-connectivity maybe\n").await;
        assert!(output.starts_with("error invalid check-connectivity value:"));
    }

    #[tokio::test]
    async fn option_depth_sets_fetch_options() {
        let mut options = HelperOptions::default();
        let mut writer: Vec<u8> = Vec::new();
        handle_option("depth", "5", &mut options, &mut writer)
            .await
            .unwrap();
        assert_eq!(options.fetch_options.depth, Some(5));
        assert_eq!(String::from_utf8(writer).unwrap(), "ok\n");
    }

    #[tokio::test]
    async fn option_deepen_relative_sets_fetch_options() {
        let mut options = HelperOptions::default();
        let mut writer = Vec::new();

        handle_option("deepen-relative", "true", &mut options, &mut writer)
            .await
            .unwrap();

        assert!(options.fetch_options.deepen_relative);
        assert_eq!(String::from_utf8(writer).unwrap(), "ok\n");
    }

    #[tokio::test]
    async fn option_deepen_relative_rejects_invalid_boolean() {
        let output = run("option deepen-relative maybe\n").await;
        assert!(output.starts_with("error invalid deepen-relative value:"));
    }

    #[tokio::test]
    async fn shallow_selectors_are_accepted_without_degrading_to_full_fetch() {
        let target = tempfile::tempdir().expect("target repository");
        run_git(target.path(), &["init", "-q"]);
        let _guard = GitEnvCwdGuard::set(target.path(), &target.path().join(".git"), target.path());
        let mut options = HelperOptions::default();
        let mut output = Vec::new();
        handle_option("deepen-since", "1700000000", &mut options, &mut output)
            .await
            .unwrap();
        handle_option(
            "deepen-not",
            "refs/heads/archive",
            &mut options,
            &mut output,
        )
        .await
        .unwrap();
        assert_eq!(options.fetch_options.deepen_since, Some(1_700_000_000));
        assert_eq!(options.fetch_options.deepen_not, ["refs/heads/archive"]);
        assert_eq!(String::from_utf8(output).unwrap(), "ok\nok\n");
    }

    #[tokio::test]
    async fn option_shallow_since_normalizes_git_dates_and_quoting() {
        let target = tempfile::tempdir().expect("target repository");
        run_git(target.path(), &["init", "-q"]);
        let _guard = GitEnvCwdGuard::set(target.path(), &target.path().join(".git"), target.path());
        for date in [
            "1700000000",
            "2023-11-14T22:13:20Z",
            "2023-11-14T23:13:20+01:00",
            "\"2023-11-14 22:13:20 +0000\"",
        ] {
            let mut options = HelperOptions::default();
            let mut output = Vec::new();
            handle_option("deepen-since", date, &mut options, &mut output)
                .await
                .unwrap();
            assert_eq!(
                (options.fetch_options.deepen_since, output),
                (Some(1_700_000_000), b"ok\n".to_vec()),
                "{date}"
            );
        }
    }

    #[tokio::test]
    async fn option_update_shallow_accepts_booleans_and_rejects_other_values() {
        assert_eq!(run("option update-shallow true\n").await, "ok\n");
        assert_eq!(run("option update-shallow false\n").await, "ok\n");
        assert!(
            run("option update-shallow maybe\n")
                .await
                .starts_with("error invalid update-shallow value:")
        );
    }

    #[tokio::test]
    async fn option_depth_invalid_value_errors() {
        let mut options = HelperOptions::default();
        let mut writer: Vec<u8> = Vec::new();
        let result = handle_option("depth", "abc", &mut options, &mut writer).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn option_filter_retains_canonical_filter_without_changing_legacy_options() {
        let mut options = HelperOptions::default();
        let mut writer: Vec<u8> = Vec::new();
        handle_option("filter", "blob:none", &mut options, &mut writer)
            .await
            .unwrap();
        assert_eq!(options.fetch_options.filter, None);
        assert_eq!(options.filter, Some(crab_read::UploadPackFilter::BlobNone));
        assert!(options.filter_requested);
        assert_eq!(String::from_utf8(writer).unwrap(), "ok\n");
    }

    #[tokio::test]
    async fn supported_filter_does_not_change_depth_constraint() {
        let mut options = HelperOptions::default();
        let mut writer: Vec<u8> = Vec::new();
        handle_option("depth", "2", &mut options, &mut writer)
            .await
            .unwrap();
        handle_option("filter", "blob:none", &mut options, &mut writer)
            .await
            .unwrap();
        assert_eq!(options.fetch_options.depth, Some(2));
        assert_eq!(options.fetch_options.filter, None);
        assert_eq!(options.filter, Some(crab_read::UploadPackFilter::BlobNone));
        assert!(options.filter_requested);
        assert!(options.fetch_options.has_constraints());
    }

    #[tokio::test]
    async fn legacy_filtered_fetch_fails_before_store_selection() {
        let options = HelperOptions {
            fetch_options: FetchOptions {
                filter: Some(FilterSpec::BlobNone),
                ..FetchOptions::default()
            },
            ..HelperOptions::default()
        };
        let mut cache = SessionCache::new(crate::core::config::Config::default());
        let mut writer = Vec::new();
        let cancel = tokio_util::sync::CancellationToken::new();
        let entries = vec![FetchEntry {
            sha: "a".repeat(40),
            ref_name: "refs/heads/main".into(),
        }];

        let result = dispatch_fetch_batch_with_selector(
            &entries,
            &options,
            &mut writer,
            None,
            "org/repo",
            &mut cache,
            Some("crab://bucket/org/repo"),
            &cancel,
            |_, _, _| async { Err(CrabError::Internal("selector must not run".into())) },
        )
        .await;

        assert!(
            matches!(result, Err(CrabError::Protocol(message)) if message == "filtered fetch requires protocol v2")
        );
        assert!(writer.is_empty());
    }

    #[tokio::test]
    async fn legacy_filtered_promisor_fetch_reaches_store_boundary() {
        let options = HelperOptions {
            filter_requested: true,
            ..HelperOptions::default()
        };
        let mut cache = SessionCache::new(crate::core::config::Config::default());
        let mut writer = Vec::new();
        let cancel = tokio_util::sync::CancellationToken::new();
        let oid = "a".repeat(40);
        let entries = vec![FetchEntry {
            sha: oid.clone(),
            ref_name: oid,
        }];

        dispatch_fetch_batch_with_selector(
            &entries,
            &options,
            &mut writer,
            None,
            "org/repo",
            &mut cache,
            Some("crab://bucket/org/repo"),
            &cancel,
            |_, _, _| async { Err(CrabError::Internal("selector must not run".into())) },
        )
        .await
        .expect("promisor fetch reaches the store boundary");

        assert_eq!(writer, b"\n");
    }

    #[test]
    fn raw_object_fetches_cannot_be_mixed_with_ref_fetches() {
        let oid = "a".repeat(40);
        let entries = vec![
            FetchEntry {
                sha: oid.clone(),
                ref_name: oid,
            },
            FetchEntry {
                sha: "b".repeat(40),
                ref_name: "refs/heads/main".to_owned(),
            },
        ];

        let result = classify_raw_object_fetch(&entries);

        assert!(
            matches!(result, Err(CrabError::Protocol(message)) if message == "raw object fetches cannot be mixed with ref fetches")
        );
    }

    #[test]
    fn raw_object_policy_distinguishes_user_wants_from_promisor_recovery() {
        let tip = gix_hash::ObjectId::from_hex(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
            .expect("tip OID");
        let ancestor = gix_hash::ObjectId::from_hex(b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
            .expect("ancestor OID");
        let tips = std::collections::HashSet::from([tip]);

        assert!(validate_raw_object_policy(&[tip], &tips, false, true, false, false).is_ok());
        assert!(validate_raw_object_policy(&[ancestor], &tips, false, true, false, false).is_err());
        assert!(validate_raw_object_policy(&[ancestor], &tips, false, true, true, false).is_ok());
        assert!(validate_raw_object_policy(&[ancestor], &tips, false, true, false, true).is_ok());
    }

    // --- option atomic parsing ---

    #[tokio::test]
    async fn option_atomic_true_sets_flag_and_replies_ok() {
        let mut options = HelperOptions::default();
        let mut writer: Vec<u8> = Vec::new();
        handle_option("atomic", "true", &mut options, &mut writer)
            .await
            .unwrap();
        assert!(options.atomic);
        assert_eq!(String::from_utf8(writer).unwrap(), "ok\n");
    }

    #[tokio::test]
    async fn option_atomic_false_clears_flag_and_replies_ok() {
        let mut options = HelperOptions::default();
        options.atomic = true;
        let mut writer: Vec<u8> = Vec::new();
        handle_option("atomic", "false", &mut options, &mut writer)
            .await
            .unwrap();
        assert!(!options.atomic);
        assert_eq!(String::from_utf8(writer).unwrap(), "ok\n");
    }

    #[tokio::test]
    async fn option_atomic_invalid_value_replies_error() {
        let mut options = HelperOptions::default();
        let mut writer: Vec<u8> = Vec::new();
        // Invalid bool values must not silently answer `unsupported`
        // — git only ever sends true/false, so anything else is a
        // protocol violation the client deserves to see.
        handle_option("atomic", "maybe", &mut options, &mut writer)
            .await
            .unwrap();
        let reply = String::from_utf8(writer).unwrap();
        assert!(
            reply.starts_with("error "),
            "expected `error ...` reply for invalid atomic value; got {reply:?}"
        );
        assert!(!options.atomic, "atomic flag must stay at its default");
    }

    #[tokio::test]
    async fn helper_options_default_atomic_is_false() {
        let opts = HelperOptions::default();
        assert!(!opts.atomic);
    }

    // --- option followtags parsing ---

    #[tokio::test]
    async fn option_followtags_true_sets_flag_and_replies_ok() {
        let mut options = HelperOptions::default();
        let mut writer: Vec<u8> = Vec::new();
        handle_option("followtags", "true", &mut options, &mut writer)
            .await
            .unwrap();
        assert!(options.followtags);
        assert_eq!(String::from_utf8(writer).unwrap(), "ok\n");
    }

    #[tokio::test]
    async fn option_followtags_false_clears_flag_and_replies_ok() {
        let mut options = HelperOptions::default();
        options.followtags = true;
        let mut writer: Vec<u8> = Vec::new();
        handle_option("followtags", "false", &mut options, &mut writer)
            .await
            .unwrap();
        assert!(!options.followtags);
        assert_eq!(String::from_utf8(writer).unwrap(), "ok\n");
    }

    #[tokio::test]
    async fn option_followtags_invalid_value_replies_error() {
        let mut options = HelperOptions::default();
        let mut writer: Vec<u8> = Vec::new();
        // Invalid bool values are a protocol violation — git only ever
        // sends `true`/`false`, so the helper must surface `error`
        // rather than silently answering `unsupported`.
        handle_option("followtags", "sometimes", &mut options, &mut writer)
            .await
            .unwrap();
        let reply = String::from_utf8(writer).unwrap();
        assert!(
            reply.starts_with("error "),
            "expected `error ...` reply for invalid followtags value; got {reply:?}"
        );
        assert!(
            !options.followtags,
            "followtags flag must stay at its default"
        );
    }

    #[tokio::test]
    async fn option_include_tag_uses_the_same_tag_inclusion_contract() {
        let mut options = HelperOptions::default();
        let mut writer = Vec::new();

        handle_option("include-tag", "true", &mut options, &mut writer)
            .await
            .unwrap();
        handle_option("include-tag", "false", &mut options, &mut writer)
            .await
            .unwrap();

        assert!(!options.followtags);
        assert_eq!(String::from_utf8(writer).unwrap(), "ok\nok\n");
    }

    #[tokio::test]
    async fn helper_options_default_followtags_is_false() {
        let opts = HelperOptions::default();
        assert!(!opts.followtags);
    }

    // --- read_remote_refs from manifest ---

    #[derive(Debug)]
    struct ReadFailingStore {
        inner: object_store::memory::InMemory,
    }

    impl std::fmt::Display for ReadFailingStore {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("ReadFailingStore")
        }
    }

    #[async_trait::async_trait]
    impl object_store::ObjectStore for ReadFailingStore {
        async fn put_opts(
            &self,
            location: &object_store::path::Path,
            payload: object_store::PutPayload,
            options: object_store::PutOptions,
        ) -> object_store::Result<object_store::PutResult> {
            self.inner.put_opts(location, payload, options).await
        }

        async fn put_multipart_opts(
            &self,
            location: &object_store::path::Path,
            options: object_store::PutMultipartOptions,
        ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
            self.inner.put_multipart_opts(location, options).await
        }

        async fn get_opts(
            &self,
            _location: &object_store::path::Path,
            _options: object_store::GetOptions,
        ) -> object_store::Result<object_store::GetResult> {
            Err(object_store::Error::NotSupported {
                source: Box::<dyn std::error::Error + Send + Sync>::from(
                    "injected manifest read failure",
                ),
            })
        }

        fn delete_stream(
            &self,
            locations: futures_util::stream::BoxStream<
                'static,
                object_store::Result<object_store::path::Path>,
            >,
        ) -> futures_util::stream::BoxStream<'static, object_store::Result<object_store::path::Path>>
        {
            self.inner.delete_stream(locations)
        }

        fn list(
            &self,
            prefix: Option<&object_store::path::Path>,
        ) -> futures_util::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>>
        {
            self.inner.list(prefix)
        }

        async fn list_with_delimiter(
            &self,
            prefix: Option<&object_store::path::Path>,
        ) -> object_store::Result<object_store::ListResult> {
            self.inner.list_with_delimiter(prefix).await
        }

        async fn copy_opts(
            &self,
            from: &object_store::path::Path,
            to: &object_store::path::Path,
            options: object_store::CopyOptions,
        ) -> object_store::Result<()> {
            self.inner.copy_opts(from, to, options).await
        }
    }

    #[tokio::test]
    async fn list_advertisement_rejects_missing_manifest() {
        use crate::storage::store::Store;
        use object_store::memory::InMemory;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_string());

        let error = read_remote_refs_for_advertisement(&store, &router, &[])
            .await
            .expect_err("missing canonical manifest must fail closed");

        assert!(
            matches!(error, CrabError::CorruptObject { ref reason, .. } if reason.contains("crab init"))
        );
    }

    #[tokio::test]
    async fn list_advertisement_rejects_corrupt_manifest() {
        use crate::storage::store::Store;
        use bytes::Bytes;
        use object_store::memory::InMemory;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
        store
            .put_overwrite(&router.manifest_path(), Bytes::from_static(b"not-json"))
            .await
            .unwrap();

        let error = read_remote_refs_for_advertisement(&store, &router, &[])
            .await
            .unwrap_err();

        assert!(matches!(error, CrabError::CorruptObject { .. }));
    }

    #[tokio::test]
    async fn list_advertisement_preserves_non_not_found_store_error() {
        use crate::storage::store::Store;
        use std::sync::Arc;

        let store = Store::new(Arc::new(ReadFailingStore {
            inner: object_store::memory::InMemory::new(),
        }));
        let router = StoreLayout::new(store.clone(), "org/repo".to_owned());

        let error = read_remote_refs_for_advertisement(&store, &router, &[])
            .await
            .expect_err("non-not-found storage errors must fail advertisement");

        match error {
            CrabError::Storage(object_store::Error::NotSupported { source }) => {
                assert_eq!(source.to_string(), "injected manifest read failure");
            }
            other => panic!("expected original storage error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn list_returns_correct_refs_from_manifest() {
        use crate::metadata::manifest::{Manifest, create_manifest};
        use crate::storage::store::Store;
        use object_store::memory::InMemory;
        use std::collections::BTreeMap;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_string());

        let mut refs = BTreeMap::new();
        refs.insert(
            "refs/heads/main".to_owned(),
            "aaaa1111bbbb2222cccc3333dddd4444eeee5555".to_owned(),
        );
        refs.insert(
            "refs/heads/dev".to_owned(),
            "5555eeee4444dddd3333cccc2222bbbb1111aaaa".to_owned(),
        );
        refs.insert(
            "refs/tags/v1.0".to_owned(),
            "1234567890abcdef1234567890abcdef12345678".to_owned(),
        );
        publish_capsule_test_refs(&store, &router, &refs, "refs/heads/main").await;

        let mut manifest = Manifest {
            version: crate::metadata::manifest::MANIFEST_VERSION,
            generation: 3,
            created_at: "2025-07-01T00:00:00Z".to_owned(),
            pusher: Some("alice".to_owned()),
            session_id: "session-test".to_owned(),
            refs,
            peeled_refs: BTreeMap::new(),
            head: "refs/heads/main".to_owned(),
            shard_index_hash: String::new(),
            pack_index_hash: String::new(),
            git_validation_digest: String::new(),
            commit_graph_hash: None,
            path_state_hash: None,
            ref_registry_hash: None,
        };
        manifest.seal_git_validation();

        crate::core::remote_layout::initialize(&store, &router)
            .await
            .unwrap();
        create_manifest(&store, &router, &manifest).await.unwrap();

        let output = read_remote_refs_for_advertisement(&store, &router, &[])
            .await
            .unwrap();

        // HEAD symref should come from the manifest.
        assert_eq!(output.head_symref.as_deref(), Some("refs/heads/main"));

        // All three refs should be present.
        assert_eq!(output.refs.len(), 3);

        let ref_map: std::collections::HashMap<&str, &str> = output
            .refs
            .iter()
            .map(|r| (r.ref_name.as_str(), r.sha.as_str()))
            .collect();
        assert_eq!(
            ref_map["refs/heads/main"],
            "aaaa1111bbbb2222cccc3333dddd4444eeee5555"
        );
        assert_eq!(
            ref_map["refs/heads/dev"],
            "5555eeee4444dddd3333cccc2222bbbb1111aaaa"
        );
        assert_eq!(
            ref_map["refs/tags/v1.0"],
            "1234567890abcdef1234567890abcdef12345678"
        );
    }

    // --- format_capabilities ---

    #[test]
    fn capabilities_without_commit_graph() {
        let caps = format_capabilities(false);
        let expected = format!(
            "fetch\npush\noption\ncheck-connectivity\nagent=crab/{}\n\n",
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(caps, expected);
        assert!(!caps.contains("shallow"));
        assert!(!caps.contains("filter"));
    }

    #[test]
    fn capabilities_with_commit_graph() {
        let caps = format_capabilities(true);
        let expected = format!(
            "fetch\npush\noption\ncheck-connectivity\nshallow\nagent=crab/{}\n\n",
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(caps, expected);
        assert!(!caps.contains("filter"));
    }

    #[test]
    fn protocol_v2_capability_preserves_complete_pack_fetch() {
        let caps = format_capabilities_with_v2(false, true);

        assert!(caps.lines().any(|capability| capability == "fetch"));
        assert!(
            caps.lines()
                .any(|capability| capability == "stateless-connect")
        );
    }

    // --- validate_fetch_entries_with_manifest ---

    /// Build a minimal manifest carrying just the supplied refs. All
    /// other manifest fields are either empty strings or `None` —
    /// the upload-pack validator only reads `refs`.
    fn manifest_with_refs(pairs: &[(&str, &str)]) -> crate::metadata::manifest::Manifest {
        use std::collections::BTreeMap;
        let mut refs = BTreeMap::new();
        for (name, sha) in pairs {
            refs.insert((*name).to_owned(), (*sha).to_owned());
        }
        let mut manifest = crate::metadata::manifest::Manifest {
            version: crate::metadata::manifest::MANIFEST_VERSION,
            generation: 1,
            created_at: String::new(),
            pusher: None,
            session_id: String::new(),
            refs,
            peeled_refs: BTreeMap::new(),
            head: "refs/heads/main".to_owned(),
            shard_index_hash: String::new(),
            pack_index_hash: String::new(),
            git_validation_digest: String::new(),
            commit_graph_hash: None,
            path_state_hash: None,
            ref_registry_hash: None,
        };
        manifest.seal_git_validation();
        manifest
    }

    fn base_config() -> crate::core::config::Config {
        crate::core::config::Config::default()
    }

    #[test]
    fn fetch_tip_sha_accepted_when_tip_policy_in_effect() {
        let tip = "a".repeat(40);
        let manifest = manifest_with_refs(&[("refs/heads/main", &tip)]);
        let entries = vec![FetchEntry {
            sha: tip.clone(),
            ref_name: "refs/heads/main".into(),
        }];
        let cfg = base_config();

        let result = validate_fetch_entries_with_manifest(&entries, &manifest, None, &cfg);

        assert_eq!(result.len(), 1);
        assert!(
            result[0].1.is_ok(),
            "tip SHA must be accepted under default policy"
        );
    }

    #[test]
    fn fetch_non_tip_sha_rejected_not_at_tip_when_only_tip_allowed() {
        use crate::git::reject_reason::FetchRejectReason;

        let tip = "a".repeat(40);
        let non_tip = "b".repeat(40);
        let manifest = manifest_with_refs(&[("refs/heads/main", &tip)]);
        let entries = vec![FetchEntry {
            sha: non_tip.clone(),
            ref_name: "refs/heads/feature".into(),
        }];
        let mut cfg = base_config();
        cfg.uploadpack_allow_any_sha_in_want = false;
        cfg.uploadpack_allow_tip_sha_in_want = true;
        cfg.uploadpack_allow_reachable_sha_in_want = false;

        let result = validate_fetch_entries_with_manifest(&entries, &manifest, None, &cfg);

        assert_eq!(result.len(), 1);
        match &result[0].1 {
            Err(FetchRejectReason::NotAtTip { sha }) => assert_eq!(sha, &non_tip),
            other => panic!("expected NotAtTip rejection, got {other:?}"),
        }
    }

    #[test]
    fn fetch_allow_any_sha_in_want_bypasses_validation() {
        let tip = "a".repeat(40);
        let non_tip = "b".repeat(40);
        let manifest = manifest_with_refs(&[("refs/heads/main", &tip)]);
        let entries = vec![FetchEntry {
            sha: non_tip.clone(),
            ref_name: "refs/heads/hidden".into(),
        }];
        let mut cfg = base_config();
        cfg.uploadpack_allow_any_sha_in_want = true;
        // `allow_tip` / `allow_reachable` values are irrelevant under
        // `allow_any` — assert both plausible settings pass to lock
        // in the precedence ordering.
        cfg.uploadpack_allow_tip_sha_in_want = false;
        cfg.uploadpack_allow_reachable_sha_in_want = false;

        let result = validate_fetch_entries_with_manifest(&entries, &manifest, None, &cfg);

        assert_eq!(result.len(), 1);
        assert!(
            result[0].1.is_ok(),
            "allow_any_sha_in_want must accept non-tip SHA"
        );
    }

    #[test]
    fn fetch_reachable_sha_accepted_when_reachable_allowed() {
        use crab_metadata::commit_graph::{CommitEntry, CommitGraphSummary};

        // A → B (tip). `B` is the tip; `A` is reachable via summary.
        let sha_a = "a".repeat(40);
        let sha_b = "b".repeat(40);
        let summary = CommitGraphSummary {
            generation: 1,
            commits: vec![
                CommitEntry {
                    oid: sha_a.clone(),
                    gen_number: 0,
                    parents: vec![],
                },
                CommitEntry {
                    oid: sha_b.clone(),
                    gen_number: 1,
                    parents: vec![sha_a.clone()],
                },
            ],
        };
        let manifest = manifest_with_refs(&[("refs/heads/main", &sha_b)]);
        let entries = vec![FetchEntry {
            sha: sha_a.clone(),
            ref_name: "refs/heads/main".into(),
        }];
        let mut cfg = base_config();
        cfg.uploadpack_allow_any_sha_in_want = false;
        cfg.uploadpack_allow_tip_sha_in_want = true;
        cfg.uploadpack_allow_reachable_sha_in_want = true;

        let result =
            validate_fetch_entries_with_manifest(&entries, &manifest, Some(&summary), &cfg);

        assert_eq!(result.len(), 1);
        assert!(
            result[0].1.is_ok(),
            "reachable ancestor must be accepted under allow_reachable"
        );
    }

    #[test]
    fn fetch_unreachable_sha_rejected_when_reachable_allowed() {
        use crate::git::reject_reason::FetchRejectReason;
        use crab_metadata::commit_graph::{CommitEntry, CommitGraphSummary};

        let sha_tip = "a".repeat(40);
        let sha_unknown = "f".repeat(40);
        let summary = CommitGraphSummary {
            generation: 1,
            commits: vec![CommitEntry {
                oid: sha_tip.clone(),
                gen_number: 0,
                parents: vec![],
            }],
        };
        let manifest = manifest_with_refs(&[("refs/heads/main", &sha_tip)]);
        let entries = vec![FetchEntry {
            sha: sha_unknown.clone(),
            ref_name: "refs/heads/foo".into(),
        }];
        let mut cfg = base_config();
        cfg.uploadpack_allow_any_sha_in_want = false;
        cfg.uploadpack_allow_tip_sha_in_want = true;
        cfg.uploadpack_allow_reachable_sha_in_want = true;

        let result =
            validate_fetch_entries_with_manifest(&entries, &manifest, Some(&summary), &cfg);

        match &result[0].1 {
            Err(FetchRejectReason::NotReachable { sha }) => assert_eq!(sha, &sha_unknown),
            other => panic!("expected NotReachable rejection, got {other:?}"),
        }
    }

    #[test]
    fn fetch_mixed_batch_preserves_per_entry_outcomes() {
        let tip = "a".repeat(40);
        let non_tip = "b".repeat(40);
        let manifest = manifest_with_refs(&[("refs/heads/main", &tip)]);
        let entries = vec![
            FetchEntry {
                sha: tip.clone(),
                ref_name: "refs/heads/main".into(),
            },
            FetchEntry {
                sha: non_tip.clone(),
                ref_name: "refs/heads/hidden".into(),
            },
        ];
        let cfg = base_config();

        let result = validate_fetch_entries_with_manifest(&entries, &manifest, None, &cfg);

        assert_eq!(result.len(), 2);
        assert!(result[0].1.is_ok(), "first entry (tip) must be accepted");
        assert!(
            result[1].1.is_err(),
            "second entry (non-tip) must be rejected"
        );
    }

    #[test]
    fn repo_root_from_absolute_git_dir_returns_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let git_dir = tmp.path().join(".git");
        std::fs::create_dir_all(&git_dir).unwrap();

        let root = repo_root_from_git_dir(&git_dir);
        assert_eq!(
            root.canonicalize().unwrap(),
            tmp.path().canonicalize().unwrap()
        );
    }

    #[test]
    fn helper_fetch_seeds_lazy_checkout_when_config_missing() {
        let tmp = tempfile::tempdir().unwrap();

        ensure_lazy_checkout_config_for_new_helper_repo(tmp.path());

        let config = std::fs::read_to_string(tmp.path().join(".crab/local.toml")).unwrap();
        assert!(
            config.contains("[checkout]"),
            "config should contain checkout table: {config}"
        );
        assert!(
            config.contains("lazy = true"),
            "helper-created config should default plain clones to lazy checkout: {config}"
        );
    }

    #[test]
    fn helper_fetch_preserves_existing_checkout_config() {
        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join(".crab/local.toml");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        std::fs::write(&config_path, "[checkout]\nlazy = false\n").unwrap();

        ensure_lazy_checkout_config_for_new_helper_repo(tmp.path());

        let config = std::fs::read_to_string(config_path).unwrap();
        assert!(
            config.contains("lazy = false"),
            "helper must not overwrite explicit checkout policy: {config}"
        );
    }

    #[test]
    fn remote_helper_config_uses_git_dir_when_cwd_is_outside_worktree() {
        let _git_env = CleanGitEnvGuard::new();
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .expect("run git init");
        assert!(init.success());
        let config_path = repo.join(".crab/local.toml");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        std::fs::write(
            &config_path,
            "[uploadpack]\nallowReachableSHA1InWant = true\n",
        )
        .unwrap();

        let saved_cwd = std::env::current_dir().unwrap();
        std::env::set_current_dir(&outside).unwrap();
        // SAFETY: `CleanGitEnvGuard` serializes process-global Git env access.
        unsafe {
            std::env::set_var("GIT_DIR", repo.join(".git"));
            std::env::set_var("GIT_WORK_TREE", &repo);
        }
        let config = resolve_remote_helper_config().expect("resolve helper config");
        std::env::set_current_dir(saved_cwd).unwrap();

        assert!(config.uploadpack_allow_reachable_sha_in_want);
    }

    #[test]
    fn repo_root_from_relative_git_dir_does_not_return_empty() {
        // Simulate the remote-helper environment: cwd is the repo work
        // tree, and git passes `GIT_DIR=.git`. The old `git_dir.parent()`
        // path returned an empty `PathBuf`, which poisoned every
        // downstream `current_dir(...)` call with ENOENT.
        let _lock = GIT_DIR_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let git_dir = tmp.path().join(".git");
        std::fs::create_dir_all(&git_dir).unwrap();

        let saved_cwd = std::env::current_dir().ok();
        std::env::set_current_dir(tmp.path()).unwrap();

        let root = repo_root_from_git_dir(std::path::Path::new(".git"));

        // Restore cwd before any assertion can panic the test runner.
        if let Some(cwd) = saved_cwd {
            let _ = std::env::set_current_dir(cwd);
        }

        assert!(
            !root.as_os_str().is_empty(),
            "relative .git must not collapse to an empty path"
        );
        assert!(
            root.is_absolute() || root == std::path::PathBuf::from("."),
            "expected absolute path or `.`, got {root:?}"
        );
    }

    #[test]
    fn explicit_git_dir_selects_push_roots_over_unrelated_cwd() {
        let unrelated = tempfile::tempdir().unwrap();
        run_git(unrelated.path(), &["init", "-q"]);
        for kind in ["main", "bare", "linked"] {
            let target = tempfile::tempdir().unwrap();
            let mut git_dir = target.path().join(".git");
            if kind == "bare" {
                run_git(target.path(), &["init", "--bare", "-q", ".git"]);
            } else {
                run_git(target.path(), &["init", "-q"]);
            }
            if kind == "linked" {
                run_git(
                    target.path(),
                    &[
                        "-c",
                        "user.name=Crab Tests",
                        "-c",
                        "user.email=tests@crab.invalid",
                        "commit",
                        "-q",
                        "--allow-empty",
                        "-m",
                        "base",
                    ],
                );
                let linked = target.path().join("linked");
                run_git(
                    target.path(),
                    &["worktree", "add", "--detach", linked.to_str().unwrap()],
                );
                git_dir = std::path::PathBuf::from(
                    String::from_utf8(run_git(&linked, &["rev-parse", "--absolute-git-dir"]))
                        .unwrap()
                        .trim(),
                );
            }
            let expected = target.path().canonicalize().unwrap();
            let _guard = GitEnvCwdGuard::set(unrelated.path(), &git_dir, target.path());
            // SAFETY: the guard holds GIT_DIR_MUTEX and restores this variable.
            // Native Git can supply GIT_DIR alone when the publisher uses --git-dir.
            unsafe { std::env::remove_var("GIT_WORK_TREE") };
            assert_eq!(
                push_repo_root().unwrap(),
                expected,
                "{kind}: explicit Git metadata owns both push roots",
            );
        }
    }

    #[test]
    fn push_repo_root_uses_repo_root_from_nested_cwd() {
        let _git_env = CleanGitEnvGuard::new();
        let tmp = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(tmp.path())
            .status()
            .expect("run git init");
        assert!(status.success());

        let nested = tmp.path().join("src/deep");
        std::fs::create_dir_all(&nested).unwrap();

        let saved_cwd = std::env::current_dir().ok();
        std::env::set_current_dir(&nested).unwrap();
        let root = push_repo_root().unwrap().canonicalize().unwrap();
        let expected = tmp.path().canonicalize().unwrap();

        if let Some(cwd) = saved_cwd {
            let _ = std::env::set_current_dir(cwd);
        }

        assert_eq!(root, expected);
    }

    #[test]
    fn repo_root_from_nonexistent_relative_git_dir_falls_back_to_cwd() {
        let _lock = GIT_DIR_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let saved_cwd = std::env::current_dir().ok();
        std::env::set_current_dir(tmp.path()).unwrap();

        let root = repo_root_from_git_dir(std::path::Path::new(".git"));

        if let Some(cwd) = saved_cwd {
            let _ = std::env::set_current_dir(cwd);
        }

        assert!(
            !root.as_os_str().is_empty(),
            "fallback must produce a non-empty path"
        );
    }

    #[test]
    fn repo_root_from_linked_worktree_private_git_dir_returns_linked_root() {
        let git_env = CleanGitEnvGuard::new();
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let linked = tmp.path().join("linked");

        let init = std::process::Command::new("git")
            .args(["init"])
            .arg(&repo)
            .output();
        let Ok(init) = init else {
            eprintln!("SKIP: git unavailable");
            return;
        };
        if !init.status.success() {
            eprintln!("SKIP: git init failed");
            return;
        }
        for args in [
            ["config", "user.email", "test@example.com"].as_slice(),
            ["config", "user.name", "Test User"].as_slice(),
        ] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .expect("git config");
            assert!(status.success());
        }
        std::fs::write(repo.join("README.md"), b"init\n").expect("readme");
        let add = std::process::Command::new("git")
            .args(["add", "README.md"])
            .current_dir(&repo)
            .status()
            .expect("git add");
        assert!(add.success());
        let commit = std::process::Command::new("git")
            .args(["commit", "-qm", "init"])
            .current_dir(&repo)
            .status()
            .expect("git commit");
        if !commit.success() {
            eprintln!("SKIP: git commit failed");
            return;
        }
        let add_worktree = std::process::Command::new("git")
            .args(["worktree", "add", "--detach"])
            .arg(&linked)
            .arg("HEAD")
            .current_dir(&repo)
            .status()
            .expect("git worktree add");
        if !add_worktree.success() {
            eprintln!("SKIP: git worktree add failed");
            return;
        }

        let git_file = std::fs::read_to_string(linked.join(".git")).expect("linked .git");
        let gitdir = git_file
            .trim()
            .strip_prefix("gitdir: ")
            .expect("gitdir prefix");
        let admin_dir = {
            let path = std::path::PathBuf::from(gitdir);
            if path.is_absolute() {
                path
            } else {
                linked.join(path)
            }
        };
        let admin_dir = admin_dir.canonicalize().expect("admin dir");
        let linked = linked.canonicalize().expect("linked root");

        drop(git_env);
        let _env = GitEnvCwdGuard::set(&linked, &admin_dir, &linked);
        let root = repo_root_from_git_dir(&admin_dir);

        assert_eq!(root.canonicalize().unwrap(), linked);
    }
}
