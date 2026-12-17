//! Workflow status computation - classifies each stage as
//! `up-to-date`, `outdated`, `not-run`, or `frozen` by comparing
//! current dep/param hashes against the lockfile.
//!
//! This module is the domain logic layer. It does not perform I/O
//! itself (no filesystem reads, no YAML parsing): callers supply
//! the resolved stage map, [`Lockfile`], and a dep-hash resolver
//! callback. Runtime adapters wire these together with real filesystem
//! access.
//!
//! Designed to support both human-readable text output and structured
//! JSON (via serde on the result types).

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::Serialize;

use crate::{Dep, ExplainMissDiff, Lockfile, Stage, StageName};

/// All stages are up-to-date.
pub const EXIT_UP_TO_DATE: i32 = 0;

/// At least one stage is outdated or not-run.
pub const EXIT_OUTDATED: i32 = 1;

/// Parse or configuration error prevented status computation.
pub const EXIT_CONFIG_ERROR: i32 = 2;

/// The computed status of a single stage in the workflow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum StageStatus {
    /// Current dep/param hashes match the lockfile entry exactly.
    UpToDate,
    /// At least one dep or param differs from the lockfile.
    Outdated {
        /// What changed: deps, params, env, or cmd.
        changes: Vec<StatusChange>,
        /// If the stage is outdated because an upstream stage is
        /// outdated, name the upstream stage here.
        #[serde(skip_serializing_if = "Option::is_none")]
        upstream: Option<String>,
    },
    /// No lockfile entry exists for this stage (never been run).
    NotRun,
    /// Stage is marked `frozen: true`; skipped regardless of input
    /// state.
    Frozen,
}

impl StageStatus {
    /// Short human-readable label for display.
    pub fn label(&self) -> &'static str {
        match self {
            Self::UpToDate => "up-to-date",
            Self::Outdated { .. } => "outdated",
            Self::NotRun => "not-run",
            Self::Frozen => "frozen",
        }
    }

    /// Whether this status counts as "needs work" for exit-code
    /// purposes.
    pub fn is_outdated(&self) -> bool {
        matches!(self, Self::Outdated { .. } | Self::NotRun)
    }
}

/// A single change that makes a stage outdated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusChange {
    /// Category: `dep`, `param`, `env`, or `cmd`.
    pub category: String,
    /// The specific key that changed (e.g. file path for deps,
    /// dotted param name for params).
    pub key: String,
    /// Human-readable description of the change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The full status report for a workflow pipeline.
#[derive(Debug, Clone, Serialize)]
pub struct PipelineStatus {
    /// Per-stage status, ordered by stage name.
    pub stages: Vec<StageStatusEntry>,
    /// Overall pipeline state summary.
    pub summary: PipelineSummary,
}

/// One stage's status entry in the pipeline report.
#[derive(Debug, Clone, Serialize)]
pub struct StageStatusEntry {
    /// Stage name.
    pub name: String,
    /// Computed status.
    pub status: StageStatus,
}

/// Aggregate summary of the pipeline status.
#[derive(Debug, Clone, Serialize)]
pub struct PipelineSummary {
    pub total: usize,
    pub up_to_date: usize,
    pub outdated: usize,
    pub not_run: usize,
    pub frozen: usize,
}

impl PipelineSummary {
    /// The exit code this pipeline status should produce.
    pub fn exit_code(&self) -> i32 {
        if self.outdated > 0 || self.not_run > 0 {
            EXIT_OUTDATED
        } else {
            EXIT_UP_TO_DATE
        }
    }
}

/// Input required to compute status for a single stage.
///
/// Callers build this by resolving deps against the filesystem and
/// loading params from the params files. This decouples the status
/// logic from filesystem I/O.
pub struct StageInputs {
    /// Current Blake3 hashes of all path deps, keyed by repo-relative
    /// path string.
    pub dep_hashes: BTreeMap<String, [u8; 32]>,
    /// Current resolved param values, keyed by dotted param name.
    pub params: BTreeMap<String, String>,
    /// Current resolved env values (for allowlist stages).
    pub env: BTreeMap<String, String>,
    /// Whether the stage is frozen.
    pub frozen: bool,
    /// Whether the stage is always considered changed.
    pub always_changed: bool,
}

/// Compute the status of a single stage given its current inputs and
/// the lockfile.
///
/// Returns the classification plus any change details for outdated
/// stages.
pub fn classify_stage(
    stage_name: &StageName,
    inputs: &StageInputs,
    lockfile: &Lockfile,
) -> StageStatus {
    // Frozen stages are always reported as frozen regardless of
    // lockfile state.
    if inputs.frozen {
        return StageStatus::Frozen;
    }

    if inputs.always_changed {
        return always_changed_status(stage_name);
    }

    // No lockfile entry means the stage has never run.
    let Some(locked) = lockfile.get(stage_name) else {
        return StageStatus::NotRun;
    };

    // Use the lockfile's diff_against_resolved to get field-level
    // differences.
    let cached_cmd = &locked.cmd;
    let diffs = lockfile.diff_against_resolved(
        stage_name,
        &inputs.dep_hashes,
        &inputs.params,
        &inputs.env,
        cached_cmd,
    );

    match diffs {
        // diff_against_resolved returns None when no lockfile entry
        // exists. This should not happen since we checked above, but
        // handle gracefully.
        None => StageStatus::NotRun,
        Some(diffs) if diffs.is_empty() => StageStatus::UpToDate,
        Some(diffs) => {
            let changes = diffs.into_iter().map(diff_to_change).collect();
            StageStatus::Outdated {
                changes,
                upstream: None,
            }
        }
    }
}

/// Compute the full pipeline status.
///
/// `resolve_inputs` is called for each non-frozen stage to obtain its
/// current dep hashes and params. If resolution fails (e.g. a dep
/// file is missing), the stage is classified as outdated with a dep
/// change noting the missing file.
pub fn compute_pipeline_status<F>(
    stages: &BTreeMap<StageName, Stage>,
    lockfile: &Lockfile,
    mut resolve_inputs: F,
) -> PipelineStatus
where
    F: FnMut(&StageName) -> Result<StageInputs, StageInputError>,
{
    let mut entries = Vec::with_capacity(stages.len());
    let mut outdated_stages: Vec<String> = Vec::new();

    for (name, stage) in stages {
        let status = match resolve_inputs(name) {
            Ok(inputs) => {
                let mut s = classify_stage(name, &inputs, lockfile);
                // Check if this stage depends on an outdated upstream.
                if matches!(s, StageStatus::UpToDate)
                    && let Some(upstream) = find_outdated_upstream(name, &outdated_stages, stages)
                {
                    s = StageStatus::Outdated {
                        changes: Vec::new(),
                        upstream: Some(upstream),
                    };
                }
                s
            }
            Err(err) => {
                if stage.always_changed() {
                    always_changed_status(name)
                } else {
                    StageStatus::Outdated {
                        changes: vec![StatusChange {
                            category: "dep".to_owned(),
                            key: err.path.unwrap_or_else(|| "<unknown>".to_owned()),
                            detail: Some(err.reason),
                        }],
                        upstream: None,
                    }
                }
            }
        };

        if status.is_outdated() {
            outdated_stages.push(name.as_str().to_owned());
        }

        entries.push(StageStatusEntry {
            name: name.as_str().to_owned(),
            status,
        });
    }

    let summary = compute_summary(&entries);
    PipelineStatus {
        stages: entries,
        summary,
    }
}

/// Error returned when stage input resolution fails.
pub struct StageInputError {
    /// The dep path that couldn't be resolved (if applicable).
    pub path: Option<String>,
    /// Human-readable reason for the failure.
    pub reason: String,
}

/// Format the pipeline status as a human-readable string matching the
/// status output format.
pub fn format_text(status: &PipelineStatus) -> String {
    let mut out = String::new();

    // Header line.
    let header = if status.summary.exit_code() == EXIT_UP_TO_DATE {
        "Pipeline is up-to-date."
    } else {
        "Pipeline is outdated."
    };
    out.push_str(header);
    out.push('\n');
    out.push('\n');

    // Per-stage lines.
    for entry in &status.stages {
        out.push_str("  ");
        let _ = write!(
            out,
            "{:<16} {}",
            format!("{}:", entry.name),
            entry.status.label()
        );

        // For outdated stages with an upstream reason, show it.
        if let StageStatus::Outdated {
            upstream: Some(up),
            changes,
        } = &entry.status
            && changes.is_empty()
        {
            let _ = write!(out, " (upstream: {up})");
        }

        // For frozen stages, add the skip note.
        if matches!(entry.status, StageStatus::Frozen) {
            out.push_str(" (skipped)");
        }

        out.push('\n');

        // For outdated stages with changes, list them.
        if let StageStatus::Outdated { changes, .. } = &entry.status {
            let dep_changes: Vec<&StatusChange> =
                changes.iter().filter(|c| c.category == "dep").collect();
            let param_changes: Vec<&StatusChange> =
                changes.iter().filter(|c| c.category == "param").collect();

            if !dep_changes.is_empty() {
                out.push_str("    changed deps:\n");
                for change in dep_changes {
                    out.push_str("      - ");
                    out.push_str(&change.key);
                    if let Some(ref detail) = change.detail {
                        let _ = write!(out, " ({detail})");
                    }
                    out.push('\n');
                }
            }

            if !param_changes.is_empty() {
                out.push_str("    changed params:\n");
                for change in param_changes {
                    out.push_str("      - ");
                    out.push_str(&change.key);
                    if let Some(ref detail) = change.detail {
                        let _ = write!(out, ": {detail}");
                    }
                    out.push('\n');
                }
            }
        }
    }

    out
}

/// Format the pipeline status as pretty-printed JSON.
///
/// Uses `serde_json::to_string_pretty` for human-readable structured
/// output when `--json` is passed to `crab data workflow status`.
pub fn format_json(status: &PipelineStatus) -> std::result::Result<String, serde_json::Error> {
    serde_json::to_string_pretty(status)
}

/// Convert an [`ExplainMissDiff`] into a [`StatusChange`].
fn diff_to_change(diff: ExplainMissDiff) -> StatusChange {
    let detail = match (diff.old.as_deref(), diff.new.as_deref()) {
        (Some(old), Some(new)) => {
            if diff.category == "param" || diff.category == "env" {
                Some(format!("{old} → {new}"))
            } else {
                Some("content modified".to_owned())
            }
        }
        (None, Some(_)) => Some("added".to_owned()),
        (Some(_), None) => Some("removed".to_owned()),
        (None, None) => None,
    };

    StatusChange {
        category: diff.category,
        key: diff.key,
        detail,
    }
}

fn always_changed_status(stage_name: &StageName) -> StageStatus {
    StageStatus::Outdated {
        changes: vec![StatusChange {
            category: "always_changed".to_owned(),
            key: stage_name.as_str().to_owned(),
            detail: Some("stage is configured to run every time".to_owned()),
        }],
        upstream: None,
    }
}

/// Check whether any of the stage's upstream dependencies are in the
/// outdated set. Returns the first outdated upstream stage name.
fn find_outdated_upstream(
    stage_name: &StageName,
    outdated_stages: &[String],
    stages: &BTreeMap<StageName, Stage>,
) -> Option<String> {
    let stage = stages.get(stage_name)?;
    for dep in &stage.deps {
        if let Dep::StageOut {
            stage: dep_stage, ..
        } = dep
        {
            let dep_name = dep_stage.as_str();
            if outdated_stages.contains(&dep_name.to_owned()) {
                return Some(dep_name.to_owned());
            }
        }
    }
    None
}

/// Compute the aggregate summary from the entries.
fn compute_summary(entries: &[StageStatusEntry]) -> PipelineSummary {
    let mut summary = PipelineSummary {
        total: entries.len(),
        up_to_date: 0,
        outdated: 0,
        not_run: 0,
        frozen: 0,
    };
    for entry in entries {
        match &entry.status {
            StageStatus::UpToDate => summary.up_to_date += 1,
            StageStatus::Outdated { .. } => summary.outdated += 1,
            StageStatus::NotRun => summary.not_run += 1,
            StageStatus::Frozen => summary.frozen += 1,
        }
    }
    summary
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "status_tests.rs"]
mod tests;
