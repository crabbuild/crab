//! Split-lockfile I/O — one `*.workflow.lock` per `*.workflow.yaml`.
//!
//! The in-memory [`Lockfile`] stays a single `BTreeMap<StageName, LockedStage>`.
//! This module only changes *where* those stages are read from and written
//! to on disk. Given a set of workflow YAML files and per-stage provenance
//! (which file declared the stage), the loader merges every
//! `*.workflow.lock` file into one in-memory view, and the saver partitions
//! that view back into per-file lockfiles.
//!
//! Mapping rule:
//!
//! - `crab.yaml` → `crab.lock` (unchanged, backward compatible).
//! - `<name>.workflow.yaml` → `<name>.workflow.lock` (sibling of the yaml).
//!
//! ## Mode selection
//!
//! [`LockfileMode::Single`] preserves today's behavior: one `crab.lock`
//! at the repo root containing every stage.
//!
//! [`LockfileMode::Split`] opts into per-workflow lockfiles. Large
//! multi-team repos benefit from reduced merge conflicts and smaller
//! diffs; small single-workflow repos should stay on `Single`.
//!
//! Users flip the mode via `[workflow] lockfile = "split"` in config,
//! then run `crab data workflow lockfile split` once to migrate an existing
//! monolithic `crab.lock` into per-workflow files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::Lockfile;
use crate::stage::StageName;
use crate::{Result, WorkflowError as CrabError};

/// Lockfile storage mode. Mirrors the `[workflow] lockfile` config
/// key so callers can thread it through from config or CLI flags
/// without a second enum.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum LockfileMode {
    /// Single monolithic `crab.lock` at the repo root. Default.
    #[default]
    Single,
    /// One lockfile per workflow YAML file, named `<stem>.workflow.lock`
    /// alongside the yaml.
    Split,
}

/// Which workflow file declared each stage, keyed by the merged
/// stage name (post-prefix-rewrite).
///
/// Produced by [`crate::discover::merge`] — this module
/// expects the caller to thread it through. The merge step already
/// tracks origins internally; expose it publicly and we get split
/// lockfiles "for free" from the I/O side.
pub type StageProvenance = BTreeMap<StageName, PathBuf>;

/// Map a workflow YAML path to its lockfile path.
///
/// - `crab.yaml` → `crab.lock`
/// - `train.workflow.yaml` → `train.workflow.lock`
/// - Any other yaml name → `<stem>.lock`
///
/// The lockfile lives next to its yaml, which is the natural place
/// reviewers look for it in a PR.
pub fn lockfile_path_for(workflow_yaml: &Path) -> PathBuf {
    let stem = workflow_yaml
        .file_stem()
        .map_or_else(|| "crab".to_owned(), |s| s.to_string_lossy().into_owned());

    let lock_name = if stem == "crab" {
        "crab.lock".to_owned()
    } else if let Some(base) = stem.strip_suffix(".workflow") {
        format!("{base}.workflow.lock")
    } else {
        // Fallback for unusual names (e.g. the user's own yaml that
        // doesn't follow the `.workflow.yaml` convention): just tack
        // on `.lock` so the mapping is still deterministic.
        format!("{stem}.lock")
    };

    workflow_yaml.with_file_name(lock_name)
}

/// Load lockfiles for a set of workflow files, merged into one
/// in-memory [`Lockfile`].
///
/// In [`LockfileMode::Single`] the `workflow_files` argument is
/// ignored and `crab.lock` at `repo_root` is read as today.
///
/// In [`LockfileMode::Split`] every `*.workflow.lock` sibling of a
/// discovered yaml contributes its stages to the merged view. A
/// missing per-file lockfile is not an error — it's the "fresh
/// workflow" case. A stage that appears in more than one per-file
/// lockfile is an error (a single stage can only belong to one
/// workflow file; duplicates mean stale state from a rename).
pub fn load_lockfiles(
    repo_root: &Path,
    workflow_files: &[PathBuf],
    mode: LockfileMode,
) -> Result<Lockfile> {
    match mode {
        LockfileMode::Single => Ok(Lockfile::load(&repo_root.join("crab.lock"))?),
        LockfileMode::Split => {
            let mut merged = Lockfile::new();
            let mut seen_in: BTreeMap<StageName, PathBuf> = BTreeMap::new();

            for wf_path in workflow_files {
                let lock_path = lockfile_path_for(wf_path);
                let partial = Lockfile::load(&lock_path)?;
                for (name, stage) in partial.stages {
                    if let Some(prior) = seen_in.get(&name) {
                        return Err(CrabError::WorkflowDiscoveryAmbiguous {
                            candidates: vec![prior.clone(), lock_path.clone()],
                        });
                    }
                    seen_in.insert(name.clone(), lock_path.clone());
                    merged.stages.insert(name, stage);
                }
            }

            Ok(merged)
        }
    }
}

/// Persist a merged lockfile, partitioning stages into per-file
/// lockfiles when `mode` is [`LockfileMode::Split`].
///
/// Every discovered workflow file receives its own lockfile written
/// atomically with only the stages whose provenance points at that
/// file. Stages in `lockfile.stages` without a provenance entry are
/// assumed to belong to the root `crab.yaml`; this covers the
/// mixed case where a repo has both a root yaml and `*.workflow.yaml`
/// files.
///
/// Per-file orphan pruning runs inside [`partition_stages`]: a
/// workflow file's lockfile never carries stages that no longer exist
/// in its yaml.
pub fn save_lockfiles(
    repo_root: &Path,
    workflow_files: &[PathBuf],
    provenance: &StageProvenance,
    lockfile: &Lockfile,
    mode: LockfileMode,
) -> Result<()> {
    match mode {
        LockfileMode::Single => {
            lockfile.save(&repo_root.join("crab.lock"))?;
            Ok(())
        }
        LockfileMode::Split => {
            let partitions = partition_stages(repo_root, workflow_files, provenance, lockfile);
            for (lock_path, partial) in partitions {
                // Skip writing an empty lockfile when no stages were
                // ever recorded for this file — reduces noise in
                // repos where some workflow files have never run.
                if partial.stages.is_empty() && !lock_path.exists() {
                    continue;
                }
                partial.save(&lock_path)?;
            }
            Ok(())
        }
    }
}

/// Partition a merged [`Lockfile`] into one per workflow file.
///
/// Public so tooling (e.g., `crab data workflow lockfile split`) can
/// reuse the exact same bucketing logic the runtime saver uses.
pub fn partition_stages(
    repo_root: &Path,
    workflow_files: &[PathBuf],
    provenance: &StageProvenance,
    lockfile: &Lockfile,
) -> Vec<(PathBuf, Lockfile)> {
    // Index workflow files by path for O(1) lookup during bucketing.
    let declared: BTreeSet<&PathBuf> = workflow_files.iter().collect();

    // Default bucket: the repo-root `crab.yaml`. Stages without
    // provenance land here, keeping the old monolithic behavior
    // continuous with new per-file lockfiles.
    let root_yaml = repo_root.join("crab.yaml");

    let mut buckets: BTreeMap<PathBuf, Lockfile> = BTreeMap::new();
    // Pre-seed every declared workflow file so callers get an entry
    // (possibly empty) for each — simplifies downstream orphan
    // pruning and "did we update this file?" diagnostics.
    for wf in workflow_files {
        buckets.insert(lockfile_path_for(wf), Lockfile::new());
    }
    // Ensure the root bucket exists even when the repo has no
    // `crab.yaml` (pure `*.workflow.yaml` layout).
    buckets.entry(lockfile_path_for(&root_yaml)).or_default();

    for (name, stage) in &lockfile.stages {
        let owner = provenance
            .get(name)
            .filter(|p| declared.contains(p))
            .cloned()
            .unwrap_or_else(|| root_yaml.clone());
        let lock_path = lockfile_path_for(&owner);
        let bucket = buckets.entry(lock_path).or_default();
        bucket.stages.insert(name.clone(), stage.clone());
    }

    buckets.into_iter().collect()
}

/// One-shot migration: read a single `crab.lock`, split it into
/// per-workflow lockfiles according to `provenance`, and optionally
/// remove the original monolithic file.
///
/// Used by the `crab data workflow lockfile split` CLI and also by the
/// runtime auto-migration path when it detects a legacy layout.
///
/// Returns the per-file lockfiles that were (or would have been)
/// written, so the caller can present a dry-run summary.
pub fn migrate_single_to_split(
    repo_root: &Path,
    workflow_files: &[PathBuf],
    provenance: &StageProvenance,
    remove_monolithic: bool,
) -> Result<Vec<(PathBuf, usize)>> {
    let monolithic_path = repo_root.join("crab.lock");
    let monolithic = Lockfile::load(&monolithic_path)?;

    let partitions = partition_stages(repo_root, workflow_files, provenance, &monolithic);

    let mut summary = Vec::with_capacity(partitions.len());
    for (lock_path, partial) in &partitions {
        // Don't write an empty lockfile for a workflow file that
        // has no stages yet — the next `crab data run` will create it.
        if partial.stages.is_empty() {
            continue;
        }
        partial.save(lock_path)?;
        summary.push((lock_path.clone(), partial.stages.len()));
    }

    // Only delete the monolithic file when the caller asked for it
    // and we actually wrote something to replace it. Deleting the
    // old file when every bucket was empty would lose state.
    if remove_monolithic && !summary.is_empty() && monolithic_path.exists() {
        std::fs::remove_file(&monolithic_path).map_err(CrabError::Io)?;
    }

    Ok(summary)
}

#[cfg(test)]
#[path = "lockfile_split_tests.rs"]
mod tests;
