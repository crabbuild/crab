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
#[path = "remote_helper_tests.rs"]
mod tests;
