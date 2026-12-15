//! `crab import` — build a Crab-backed git repo from a raw
//! object-storage prefix.
//!
//! Entry point for the import command. The full pipeline
//! (detect → enumerate → ingest → assemble → publish) lives under
//! [`crate::import`]; this file owns CLI argument parsing and the
//! thin renderer that translates the pipeline's [`ImportSummary`]
//! into text / JSON / JSONL.

use std::io::Stdout;
use std::path::PathBuf;
use std::sync::Mutex;

use clap::{Parser, ValueEnum};
use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::core::error::{CrabError, Result};
use crate::core::output::{JsonlStream, OutputMode, emit_json};
use crate::git::url::{Cloud, ObjectUrl, UrlForm};
use crate::import::coordinator::run_import_inner;
use crate::import::summary::ImportSummary;

/// How import should treat source-bucket object versioning.
///
/// `Auto` probes the source bucket and branches to versioned history
/// generation when any key has > 1 version or a delete-marker. `On`
/// requires versioning to be enabled; `Off` imports only each key's
/// latest live object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum VersionsMode {
    /// Probe the bucket and pick flat or versioned mode automatically.
    #[default]
    Auto,
    /// Require versioning; error if the bucket is flat.
    On,
    /// Ignore versions; import only the current live state.
    Off,
}

/// How import should handle Git LFS pointer sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LfsSourceMode {
    /// Refuse sources whose `.gitattributes` declares `filter=lfs`.
    Fail,
    /// Resolve LFS pointers from the companion object root before chunking.
    Resolve,
    /// Import non-LFS files and skip unresolved LFS pointer files.
    Skip,
}

/// Arguments for `crab import`.
///
/// URLs are named flags (`--from` / `--to`) rather than positional to
/// avoid the classic wrong-way-round mistake two URLs at the same
/// position on a command line invite.
#[derive(Debug, Clone, Parser)]
pub struct ImportArgs {
    /// Source URL or local path. Equivalent to --from for quick imports.
    #[arg(value_name = "SOURCE", conflicts_with = "from")]
    pub source: Option<String>,

    /// Source URL: raw cloud prefix (s3://, gs://, az://, file://).
    #[arg(long, value_name = "URL")]
    pub from: Option<String>,

    /// Target URL: crab:// or the same raw scheme as --from.
    #[arg(long, value_name = "URL")]
    pub to: Option<String>,

    /// Target Crab bucket, used with --name to build crab://<bucket>/<name>.
    #[arg(long, value_name = "BUCKET", requires = "name", conflicts_with = "to")]
    pub bucket: Option<String>,

    /// Target Crab repo name/path, used with --bucket.
    #[arg(long, value_name = "REPO", requires = "bucket", conflicts_with = "to")]
    pub name: Option<String>,

    /// Local directory for the new git repo (default: leaf of --to path).
    #[arg(long, value_name = "DIR")]
    pub into: Option<PathBuf>,

    /// Directory prefix to place imported files under inside the Git repo.
    #[arg(long, value_name = "PATH")]
    pub dest_prefix: Option<String>,

    /// Include glob (keys relative to the source prefix); repeatable.
    #[arg(long = "include", value_name = "GLOB")]
    pub include: Vec<String>,

    /// Exclude glob (keys relative to the source prefix); repeatable.
    #[arg(long = "exclude", value_name = "GLOB")]
    pub exclude: Vec<String>,

    /// Initial branch name.
    #[arg(long, default_value = "main")]
    pub branch: String,

    /// Commit message (or template when in versioned mode).
    #[arg(long, value_name = "TEXT")]
    pub message: Option<String>,

    /// Extra globs to mark `filter=crab` in `.gitattributes`; repeatable.
    #[arg(long = "track", value_name = "GLOB")]
    pub track: Vec<String>,

    /// Versioning behavior: auto (default), on, or off.
    #[arg(long, value_enum, default_value_t = VersionsMode::Auto)]
    pub versions: VersionsMode,

    /// Time-bucket width for versioned mode (e.g. `1h`, `30m`, `0s`).
    #[arg(long, value_name = "DURATION")]
    pub window: Option<String>,

    /// Single-snapshot mode: RFC3339 timestamp to import bucket state at.
    #[arg(long, value_name = "RFC3339")]
    pub at: Option<String>,

    /// Lower bound (RFC3339) for version history in versioned mode.
    #[arg(long, value_name = "RFC3339")]
    pub since: Option<String>,

    /// Upper bound (RFC3339) for version history in versioned mode.
    #[arg(long, value_name = "RFC3339")]
    pub until: Option<String>,

    /// Author template applied to per-version commits.
    #[arg(long, value_name = "TEMPLATE")]
    pub author_template: Option<String>,

    /// Plan only: enumerate + classify without mutating anything.
    #[arg(long)]
    pub dry_run: bool,

    /// In dry-run, sample files and estimate xorb/shard bytes.
    #[arg(long)]
    pub estimate: bool,

    /// Resume a previous interrupted run from the journal.
    #[arg(long)]
    pub resume: bool,

    /// Concurrency for ingest workers (default: CPU count).
    #[arg(long, short = 'j', value_name = "N")]
    pub jobs: Option<usize>,

    /// Abort on first per-object error.
    #[arg(long)]
    pub fail_fast: bool,

    /// Bypass non-empty target and remote-already-exists safety rails.
    #[arg(long)]
    pub force: bool,

    /// LFS source handling mode: fail, resolve, or skip (default: fail).
    #[arg(long = "lfs-source", value_enum, value_name = "MODE")]
    pub lfs_source: Option<LfsSourceMode>,

    /// Companion LFS object root for --lfs-source resolve.
    #[arg(long = "lfs-objects", value_name = "URL")]
    pub lfs_objects: Option<String>,

    /// Deprecated alias for --lfs-source resolve.
    #[arg(long, hide = true)]
    pub allow_lfs_import: bool,

    /// Deprecated alias for --lfs-objects.
    #[arg(long, value_name = "URL", hide = true)]
    pub lfs_store: Option<String>,

    /// Skip interactive confirmation for large imports.
    #[arg(long)]
    pub yes: bool,

    /// Credential profile hint for the source bucket.
    #[arg(long, value_name = "NAME")]
    pub source_profile: Option<String>,

    /// Credential profile hint for the target bucket.
    #[arg(long, value_name = "NAME")]
    pub target_profile: Option<String>,

    /// Structured JSON output (single envelope with terminal result).
    #[arg(long, conflicts_with = "jsonl")]
    pub json: bool,

    /// Streaming JSONL output (one event per line).
    #[arg(long, conflicts_with = "json")]
    pub jsonl: bool,
}

impl ImportArgs {
    /// Resolved output rendering mode for this invocation.
    pub fn output_mode(&self) -> OutputMode {
        OutputMode::from_flags(self.json, self.jsonl)
    }

    /// Source URL after resume normalization.
    pub fn from_url(&self) -> Result<&str> {
        required_url(self.from.as_deref(), "SOURCE or --from")
    }

    /// Target URL after resume normalization.
    pub fn to_url(&self) -> Result<&str> {
        required_url(self.to.as_deref(), "--to or --bucket/--name")
    }

    /// Effective LFS mode after applying the tagged legacy CLI aliases.
    pub fn effective_lfs_source(&self) -> LfsSourceMode {
        if let Some(mode) = self.lfs_source {
            mode
        } else if self.allow_lfs_import {
            LfsSourceMode::Resolve
        } else {
            LfsSourceMode::Fail
        }
    }

    /// Effective LFS object root after applying the tagged legacy CLI alias.
    pub fn effective_lfs_objects(&self) -> Option<&str> {
        self.lfs_objects
            .as_deref()
            .or(self.lfs_store.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }
}

fn required_url<'a>(value: Option<&'a str>, flag: &str) -> Result<&'a str> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Err(CrabError::Configuration {
            key: format!("{flag} is required unless --resume is set"),
            origin: "crab import".into(),
        });
    };
    Ok(value)
}

/// Entry point for `crab import`.
///
/// Validates the CLI URL rules, delegates to the coordinator, and
/// renders the resulting [`ImportSummary`] according to the
/// resolved [`OutputMode`]. The coordinator owns URL→Store
/// resolution so CLI parsing stays separate from storage setup.
///
/// URL validation that lands here rather than later: `--from` must
/// be raw, and a raw `--to` must share the same cloud as `--from`.
/// Both rules catch whole-command misconfigurations (wrong-way-round
/// URLs, silent cross-cloud imports) before any storage or git work
/// kicks off. Crab-form `--to` URLs bypass the cloud-match rule
/// because `crab://` carries its provider via config, not the URL.
pub async fn run_import(args: &ImportArgs, cancel: &CancellationToken) -> Result<()> {
    let effective_args = crate::import::coordinator::resolve_import_args(args)?;
    let args = &effective_args;
    let from_raw = args.from_url()?;
    let to_raw = args.to_url()?;
    let from = ObjectUrl::parse(from_raw)?;
    let to = ObjectUrl::parse(to_raw)?;

    from.require_raw()?;

    if to.form == UrlForm::Raw && from.cloud != to.cloud {
        return Err(CrabError::ImportSchemeMismatch {
            from_scheme: scheme_label(from.cloud),
            to_scheme: scheme_label(to.cloud),
        });
    }

    let mode = args.output_mode();

    info!(
        from = %from_raw,
        to = %to_raw,
        versions = ?args.versions,
        dry_run = args.dry_run,
        mode = ?mode,
        "crab import invoked"
    );

    // JSONL streams open up front so per-stage events can land
    // before the pipeline finishes. Per-stage events are still
    // no-ops in the coordinator today; JSONL emits the terminal
    // `import.summary` event.
    let jsonl: Option<Mutex<JsonlStream<Stdout>>> = match mode {
        OutputMode::Jsonl => Some(Mutex::new(JsonlStream::new(
            "import.event",
            "1.0",
            std::io::stdout(),
        ))),
        _ => None,
    };

    let summary = run_import_inner(args, cancel).await?;

    render_summary(mode, &summary, jsonl.as_ref())?;

    Ok(())
}

/// Render the final summary according to the CLI output mode.
fn render_summary(
    mode: OutputMode,
    summary: &ImportSummary,
    jsonl: Option<&Mutex<JsonlStream<Stdout>>>,
) -> Result<()> {
    match mode {
        OutputMode::Text => render_text_summary(summary),
        OutputMode::Json => emit_json("import.summary", "v1", summary)?,
        OutputMode::Jsonl => {
            if let Some(stream) = jsonl
                && let Ok(mut guard) = stream.lock()
            {
                guard.emit_result(summary)?;
            }
        }
    }
    Ok(())
}

/// Text-mode summary rendering. Written to stderr so piping
/// stdout doesn't get polluted with human-readable output when
/// the user happens to be running without `--json`.
fn render_text_summary(s: &ImportSummary) {
    if s.dry_run {
        eprintln!(
            "import (dry run): would import {files} files ({bytes} bytes) from {source} → {target}",
            files = s.files_imported,
            bytes = s.bytes_source,
            source = s.source_url,
            target = s.target_url,
        );
        if let Some(plan) = &s.plan {
            eprintln!(
                "  planned commits: {}; versioning: {:?}; same-bucket: {}",
                plan.planned_commit_count, plan.versioning, plan.same_bucket
            );
            if plan.lfs_pointer_count > 0 {
                eprintln!("  LFS pointer blobs detected: {}", plan.lfs_pointer_count);
            }
            for warning in &plan.collision_warnings {
                eprintln!("  warning: {warning}");
            }
            if !plan.extension_histogram.is_empty() {
                eprintln!("  extension histogram:");
                for bucket in &plan.extension_histogram {
                    let label = if bucket.extension.is_empty() {
                        "(no extension)"
                    } else {
                        bucket.extension.as_str()
                    };
                    eprintln!(
                        "    {label}: {count} files, {bytes} bytes",
                        count = bucket.count,
                        bytes = bucket.total_bytes,
                    );
                }
            }
        }
        return;
    }

    eprintln!(
        "Imported {files} files ({bytes_source} bytes source) from {source} → {target}.",
        files = s.files_imported,
        bytes_source = s.bytes_source,
        source = s.source_url,
        target = s.target_url,
    );
    eprintln!(
        "  Commits: {commits} on {branch}; HEAD {head}; duration {ms} ms; same-bucket: {same}.",
        commits = s.commits_created,
        branch = s.branch,
        head = s.head_commit_oid.as_deref().unwrap_or("<none>"),
        ms = s.duration_ms,
        same = s.same_bucket,
    );
    if s.files_skipped > 0 || s.files_failed > 0 {
        eprintln!(
            "  Skipped: {skipped}; Failed: {failed}.",
            skipped = s.files_skipped,
            failed = s.files_failed,
        );
    }
    if s.lfs_resolved > 0 || s.lfs_skipped > 0 || s.lfs_failed > 0 {
        eprintln!(
            "  LFS: resolved {resolved}; skipped {skipped}; failed {failed}.",
            resolved = s.lfs_resolved,
            skipped = s.lfs_skipped,
            failed = s.lfs_failed,
        );
    }
}

/// Render a [`Cloud`] back to its raw URL scheme label for error
/// messages. Keeps [`CrabError::ImportSchemeMismatch`] self-
/// explanatory without leaking internal enum names.
fn scheme_label(cloud: Cloud) -> String {
    match cloud {
        Cloud::S3 => "s3".into(),
        Cloud::Gcs => "gs".into(),
        Cloud::Azure => "az".into(),
        Cloud::Local => "file".into(),
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]
#[path = "import_tests.rs"]
mod tests;
