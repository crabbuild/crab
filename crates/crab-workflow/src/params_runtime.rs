//! Params and metrics: read, diff, render.
//!
//! Parsing and flattened scalar contracts live in `crab-workflow`; this Module
//! keeps the CLI/runtime Adapters that read params from the working tree or Git,
//! resolve stage parameter references, and render command output.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
#[cfg(not(feature = "gix-facade"))]
use std::process::Command;

use gix_hash::ObjectId;
use gix_object::{Find, FindExt};
use serde::Serialize;

use crate::params::{Scalar, ScalarMap, parse as parse_contract};
use crate::stage::ParamRef;
use crate::{Result, WorkflowError as CrabError};

const DEFAULT_PARAMS_FILE: &str = "params.yaml";

fn parse(bytes: &[u8], path: &Path) -> Result<ScalarMap> {
    parse_contract(bytes, path).map_err(runtime_params_error)
}

#[cfg(test)]
fn parse_yaml(text: &str) -> Result<ScalarMap> {
    crate::params::parse_yaml(text).map_err(runtime_params_error)
}

#[cfg(test)]
fn parse_json(text: &str) -> Result<ScalarMap> {
    crate::params::parse_json(text).map_err(runtime_params_error)
}

#[cfg(test)]
fn parse_toml(text: &str) -> Result<ScalarMap> {
    crate::params::parse_toml(text).map_err(runtime_params_error)
}

#[cfg(test)]
fn parse_python(text: &str) -> Result<ScalarMap> {
    crate::params::parse_python(text).map_err(runtime_params_error)
}

fn runtime_params_error(error: crate::WorkflowError) -> CrabError {
    match error {
        crate::WorkflowError::ParamsInvalid { key, origin } => {
            CrabError::Configuration { key, origin }
        }
        other => other,
    }
}

/// Resolve a stage's declared param refs against working-tree params files.
///
/// When the workflow does not declare top-level params files, stage refs
/// default to `params.yaml`, matching DVC's common `params: [model.lr]`
/// form. File-scoped refs read only their declared file. Returned keys
/// are stable lockfile keys and values are scalar display strings that
/// participate in stage hashing and lockfiles.
pub fn resolve_stage_param_values(
    repo_root: &Path,
    declared_files: &[PathBuf],
    refs: &[ParamRef],
    stage_name: &str,
) -> Result<BTreeMap<String, String>> {
    resolve_stage_param_values_with_wdir(repo_root, declared_files, refs, stage_name, None)
}

/// Resolve a stage's declared param refs with DVC-compatible `wdir` semantics.
///
/// Bare refs use workflow-level params files when explicitly declared; otherwise
/// they default to `params.yaml` under `wdir` when set. File-scoped stage refs
/// are relative to `wdir`.
pub fn resolve_stage_param_values_with_wdir(
    repo_root: &Path,
    declared_files: &[PathBuf],
    refs: &[ParamRef],
    stage_name: &str,
    wdir: Option<&Path>,
) -> Result<BTreeMap<String, String>> {
    if refs.is_empty() {
        return Ok(BTreeMap::new());
    }

    let effective_files = if declared_files.is_empty() {
        vec![stage_param_file_path(Path::new(DEFAULT_PARAMS_FILE), wdir)]
    } else {
        declared_files.to_vec()
    };
    let mut merged_values: Option<ScalarMap> = None;

    let mut resolved = BTreeMap::new();
    for param_ref in refs {
        match (param_ref.file(), param_ref.key()) {
            (None, Some(key)) => {
                if merged_values.is_none() {
                    merged_values = Some(read_working_tree_files(repo_root, &effective_files)?);
                }
                let Some(values) = merged_values.as_ref() else {
                    return Err(CrabError::Configuration {
                        key: format!("stage '{stage_name}' params"),
                        origin: "params files were not loaded".to_owned(),
                    });
                };
                let mut found = false;
                for (matched_key, value) in values
                    .iter()
                    .filter(|(candidate, _)| param_key_matches(key, candidate))
                {
                    resolved.insert(param_ref.lock_key_for(matched_key), value.display());
                    found = true;
                }
                if !found {
                    return Err(CrabError::Configuration {
                        key: format!("stage '{stage_name}' param '{key}'"),
                        origin: format!("not found in {}", format_path_list(&effective_files)),
                    });
                }
            }
            (Some(file), Some(key)) => {
                let file_path = stage_param_file_path(file, wdir);
                let values = read_working_tree_files(repo_root, std::slice::from_ref(&file_path))?;
                let mut found = false;
                for (matched_key, value) in values
                    .iter()
                    .filter(|(candidate, _)| param_key_matches(key, candidate))
                {
                    resolved.insert(
                        param_lock_key(param_ref, matched_key, wdir),
                        value.display(),
                    );
                    found = true;
                }
                if !found {
                    return Err(CrabError::Configuration {
                        key: format!("stage '{stage_name}' param '{}:{key}'", file_path.display()),
                        origin: format!("not found in {}", file_path.display()),
                    });
                }
            }
            (Some(file), None) => {
                let file_path = stage_param_file_path(file, wdir);
                let values = read_working_tree_files(repo_root, std::slice::from_ref(&file_path))?;
                for (key, value) in values {
                    resolved.insert(param_lock_key(param_ref, &key, wdir), value.display());
                }
            }
            (None, None) => {}
        }
    }
    Ok(resolved)
}

fn stage_param_file_path(file: &Path, wdir: Option<&Path>) -> PathBuf {
    if file.is_absolute() {
        return file.to_path_buf();
    }
    match wdir {
        Some(wdir) => wdir.join(file),
        None => file.to_path_buf(),
    }
}

fn param_lock_key(param_ref: &ParamRef, key: &str, wdir: Option<&Path>) -> String {
    match param_ref.file() {
        Some(file) => {
            let file = stage_param_file_path(file, wdir);
            format!("{}:{key}", file.display())
        }
        None => key.to_owned(),
    }
}

/// Returns whether `key` is the selected param or one of its dotted children.
#[must_use]
pub fn param_key_matches(selector: &str, key: &str) -> bool {
    key == selector
        || key
            .strip_prefix(selector)
            .is_some_and(|suffix| suffix.starts_with('.'))
}

/// Read and merge params files from the working tree.
///
/// Later files override earlier files on key conflicts, matching the
/// template context merge order used by `crab.yaml` parsing.
pub fn read_working_tree_files(repo_root: &Path, paths: &[PathBuf]) -> Result<ScalarMap> {
    let mut merged = ScalarMap::new();
    for path in paths {
        let full_path = repo_root.join(path);
        let bytes = std::fs::read(&full_path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CrabError::StageDepMissing {
                    stage: "params".into(),
                    path: path.clone(),
                }
            } else {
                CrabError::Io(e)
            }
        })?;
        let map = parse(&bytes, path)?;
        for (key, value) in map {
            merged.insert(key, value);
        }
    }
    Ok(merged)
}

fn format_path_list(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Read declared param files at a git ref and merge them into a
/// single [`ScalarMap`].
///
/// * `repo_root` is the working-tree root (the directory that
///   contains `.git`).
/// * `ref_name` is anything `git rev-parse` resolves — a branch, a
///   tag, a full SHA, or `HEAD`.
/// * `paths` are repo-relative paths to param files. An empty slice
///   defaults to `["params.yaml"]` if that path exists in the tree.
///
/// When `ref_name == "HEAD"` and a declared path is not tracked at
/// HEAD, we read from the working-tree file instead. This mirrors
/// the common case where a fresh params file hasn't been committed
/// yet — `crab params show` should still return it.
pub fn read_at_ref(repo_root: &Path, ref_name: &str, paths: &[PathBuf]) -> Result<ScalarMap> {
    if ref_name == "workspace" {
        let effective_paths = if paths.is_empty() {
            let candidate = PathBuf::from(DEFAULT_PARAMS_FILE);
            if repo_root.join(&candidate).is_file() {
                vec![candidate]
            } else {
                return Ok(ScalarMap::new());
            }
        } else {
            paths.to_vec()
        };
        return read_working_tree_files(repo_root, &effective_paths);
    }

    let git_dir = find_git_dir(repo_root)?;

    let effective_paths: Vec<PathBuf> = if paths.is_empty() {
        // Default: `params.yaml` at the root if any version exists
        // — either committed to the ref or present in the working
        // tree.
        let candidate = PathBuf::from("params.yaml");
        if path_exists_at_ref(&git_dir, ref_name, &candidate)?
            || repo_root.join(&candidate).is_file()
        {
            vec![candidate]
        } else {
            return Ok(ScalarMap::new());
        }
    } else {
        paths.to_vec()
    };

    let mut merged = ScalarMap::new();
    for path in &effective_paths {
        let bytes = read_blob_at_ref(&git_dir, ref_name, path)?;
        let bytes = match bytes {
            Some(b) => b,
            None => {
                // Fallback: HEAD + untracked working-tree file.
                if ref_name == "HEAD" {
                    let working = repo_root.join(path);
                    if working.is_file() {
                        std::fs::read(&working).map_err(CrabError::Io)?
                    } else {
                        return Err(CrabError::StageDepMissing {
                            stage: "params".into(),
                            path: path.clone(),
                        });
                    }
                } else {
                    return Err(CrabError::StageDepMissing {
                        stage: "params".into(),
                        path: path.clone(),
                    });
                }
            }
        };
        let map = parse(&bytes, path)?;
        for (k, v) in map {
            merged.insert(k, v);
        }
    }
    Ok(merged)
}

/// Resolve the Git directory by calling [`gix_discover::upwards()`] from `repo_root`.
pub fn find_git_dir(repo_root: &Path) -> Result<PathBuf> {
    match gix_discover::upwards(repo_root) {
        Ok((repo_path, _trust)) => {
            let (git_dir, _wt) = repo_path.into_repository_and_work_tree_directories();
            Ok(git_dir)
        }
        Err(e) => Err(CrabError::Internal(format!(
            "failed to discover .git directory under {}: {e}",
            repo_root.display()
        ))),
    }
}

/// Resolve a refspec to a commit OID. Returns `None` if the ref
/// does not exist (caller decides whether that's fatal).
///
/// On `--features gix-facade`, uses `gix::Repository::rev_parse_single()`.
/// Default builds shell out to `git rev-parse --verify`, scoping
/// the process to `git_dir` so tests that set `GIT_DIR` elsewhere
/// don't redirect us to the wrong repo.
fn rev_parse(git_dir: &Path, refspec: &str) -> Result<Option<String>> {
    #[cfg(feature = "gix-facade")]
    {
        let repo = gix::open(git_dir).map_err(|error| CrabError::Internal(error.to_string()))?;
        let sha = repo
            .rev_parse_single(refspec)
            .ok()
            .map(|id| id.to_hex().to_string());
        if let Some(ref s) = sha
            && s.len() != 40
        {
            return Err(CrabError::Internal(format!(
                "rev_parse returned unexpected output for '{refspec}': {s}"
            )));
        }
        Ok(sha)
    }

    #[cfg(not(feature = "gix-facade"))]
    {
        let work_dir = git_dir.parent().unwrap_or(Path::new("."));
        let output = Command::new("git")
            .args(["rev-parse", "--verify", refspec])
            .current_dir(work_dir)
            .env("GIT_DIR", git_dir)
            .env_remove("GIT_WORK_TREE")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .map_err(|e| CrabError::Internal(format!("failed to spawn git rev-parse: {e}")))?;
        if !output.status.success() {
            return Ok(None);
        }
        let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if sha.len() != 40 {
            return Err(CrabError::Internal(format!(
                "git rev-parse returned unexpected output for '{refspec}': {sha}"
            )));
        }
        Ok(Some(sha))
    }
}

/// Return the blob bytes for `path` at `ref_name`, or `None` if the
/// path is not tracked at that ref.
pub fn read_blob_at_ref(git_dir: &Path, ref_name: &str, path: &Path) -> Result<Option<Vec<u8>>> {
    let Some(commit_hex) = rev_parse(git_dir, ref_name)? else {
        return Err(CrabError::NotFound {
            path: ref_name.to_owned(),
        });
    };

    let objects_dir = git_dir.join("objects");
    if !objects_dir.is_dir() {
        return Err(CrabError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("git objects directory not found: {}", objects_dir.display()),
        )));
    }
    let odb = gix_odb::at(&objects_dir).map_err(|e| {
        CrabError::Internal(format!(
            "failed to open git ODB at {}: {e}",
            objects_dir.display()
        ))
    })?;

    let commit_oid = ObjectId::from_hex(commit_hex.as_bytes())
        .map_err(|e| CrabError::Internal(format!("invalid commit OID {commit_hex}: {e}")))?;

    // Resolve commit → root tree.
    let tree_id = {
        let mut buf = Vec::new();
        let mut iter = odb
            .find_commit_iter(&commit_oid, &mut buf)
            .map_err(|e| CrabError::Internal(format!("failed to read commit {commit_hex}: {e}")))?;
        iter.tree_id().map_err(|e| {
            CrabError::Internal(format!(
                "failed to parse tree from commit {commit_hex}: {e}"
            ))
        })?
    };

    // Walk the path components one tree at a time.
    let mut current_tree = tree_id;
    let components: Vec<&str> = path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(n) => n.to_str(),
            _ => None,
        })
        .collect();
    if components.is_empty() {
        return Err(CrabError::Configuration {
            key: format!("empty path for ref read: {}", path.display()),
            origin: "params".into(),
        });
    }

    for (i, component) in components.iter().enumerate() {
        let last = i == components.len() - 1;
        let mut buf = Vec::new();
        let tree_iter = match odb.find_tree_iter(&current_tree, &mut buf) {
            Ok(t) => t,
            Err(e) => {
                return Err(CrabError::Internal(format!(
                    "failed to read tree {current_tree}: {e}"
                )));
            }
        };
        let mut matched: Option<(ObjectId, gix_object::tree::EntryKind)> = None;
        for entry_result in tree_iter {
            let entry = entry_result
                .map_err(|e| CrabError::Internal(format!("corrupt tree {current_tree}: {e}")))?;
            let name_bytes: &[u8] = entry.filename.as_ref();
            if name_bytes == component.as_bytes() {
                matched = Some((entry.oid.to_owned(), entry.mode.kind()));
                break;
            }
        }

        let Some((oid, kind)) = matched else {
            return Ok(None);
        };

        if last {
            if !matches!(
                kind,
                gix_object::tree::EntryKind::Blob | gix_object::tree::EntryKind::BlobExecutable
            ) {
                return Err(CrabError::Configuration {
                    key: format!("{} at ref {ref_name} is not a regular file", path.display()),
                    origin: "params".into(),
                });
            }
            let mut blob_buf = Vec::new();
            let data = odb
                .try_find(&oid, &mut blob_buf)
                .map_err(|e| CrabError::Internal(format!("failed to read blob {oid}: {e}")))?
                .ok_or_else(|| CrabError::Internal(format!("blob {oid} missing from ODB")))?;
            if data.kind != gix_object::Kind::Blob {
                return Err(CrabError::Internal(format!("oid {oid} is not a blob")));
            }
            return Ok(Some(data.data.to_vec()));
        }

        if !matches!(kind, gix_object::tree::EntryKind::Tree) {
            return Ok(None);
        }
        current_tree = oid;
    }

    Ok(None)
}

fn path_exists_at_ref(git_dir: &Path, ref_name: &str, path: &Path) -> Result<bool> {
    Ok(read_blob_at_ref(git_dir, ref_name, path)?.is_some())
}

// ---------------------------------------------------------------------------
// Diff
// ---------------------------------------------------------------------------

/// Structured diff between two [`ScalarMap`]s.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScalarDiff {
    /// Keys present only in `b`.
    pub added: ScalarMap,
    /// Keys present only in `a`.
    pub removed: ScalarMap,
    /// Keys present in both with different values: `(old, new)`.
    pub changed: BTreeMap<String, (Scalar, Scalar)>,
    /// Keys present in both with identical values.
    pub unchanged: ScalarMap,
}

impl ScalarDiff {
    /// `true` iff `added`, `removed`, and `changed` are all empty.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

/// Compute the diff between two [`ScalarMap`]s.
pub fn diff(a: &ScalarMap, b: &ScalarMap) -> ScalarDiff {
    let mut added = ScalarMap::new();
    let mut removed = ScalarMap::new();
    let mut changed = BTreeMap::new();
    let mut unchanged = ScalarMap::new();

    for (k, va) in a {
        match b.get(k) {
            Some(vb) if va == vb => {
                unchanged.insert(k.clone(), va.clone());
            }
            Some(vb) => {
                changed.insert(k.clone(), (va.clone(), vb.clone()));
            }
            None => {
                removed.insert(k.clone(), va.clone());
            }
        }
    }
    for (k, vb) in b {
        if !a.contains_key(k) {
            added.insert(k.clone(), vb.clone());
        }
    }
    ScalarDiff {
        added,
        removed,
        changed,
        unchanged,
    }
}

// ---------------------------------------------------------------------------
// Renderers
// ---------------------------------------------------------------------------

/// Configuration for [`render_table`] / [`render_markdown`] /
/// [`render_pr_comment`]. `metrics_mode` enables numeric delta +
/// percent annotations on the `changed` section.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderOptions {
    /// When `true`, changed rows display `abs Δ` and `% Δ` columns
    /// for numeric scalars. Non-numeric changed rows leave the
    /// delta cells empty.
    pub metrics_mode: bool,
    /// When `true`, unchanged keys are included in rendered output.
    pub include_unchanged: bool,
}

/// Render a [`ScalarDiff`] as an ASCII table. Three sections:
/// `added`, `removed`, `changed`. An empty section emits a single
/// `(none)` row so renderers never go silent on the user.
pub fn render_table(diff: &ScalarDiff, opts: RenderOptions) -> String {
    let mut out = String::new();

    out.push_str("=== Added ===\n");
    if diff.added.is_empty() {
        out.push_str("(none)\n");
    } else {
        let rows: Vec<[String; 2]> = diff
            .added
            .iter()
            .map(|(k, v)| [k.clone(), v.display()])
            .collect();
        render_ascii_rows(&["key", "value"], &rows, &mut out);
    }
    out.push('\n');

    out.push_str("=== Removed ===\n");
    if diff.removed.is_empty() {
        out.push_str("(none)\n");
    } else {
        let rows: Vec<[String; 2]> = diff
            .removed
            .iter()
            .map(|(k, v)| [k.clone(), v.display()])
            .collect();
        render_ascii_rows(&["key", "value"], &rows, &mut out);
    }
    out.push('\n');

    out.push_str("=== Changed ===\n");
    if diff.changed.is_empty() {
        out.push_str("(none)\n");
    } else if opts.metrics_mode {
        let rows: Vec<[String; 5]> = diff
            .changed
            .iter()
            .map(|(k, (old, new))| {
                let (abs_delta, pct_delta) = numeric_delta(old, new);
                [
                    k.clone(),
                    old.display(),
                    new.display(),
                    abs_delta,
                    pct_delta,
                ]
            })
            .collect();
        render_ascii_rows(&["key", "old", "new", "abs Δ", "% Δ"], &rows, &mut out);
    } else {
        let rows: Vec<[String; 3]> = diff
            .changed
            .iter()
            .map(|(k, (old, new))| [k.clone(), old.display(), new.display()])
            .collect();
        render_ascii_rows(&["key", "old", "new"], &rows, &mut out);
    }
    if opts.include_unchanged {
        out.push('\n');
        out.push_str("=== Unchanged ===\n");
        if diff.unchanged.is_empty() {
            out.push_str("(none)\n");
        } else {
            let rows: Vec<[String; 2]> = diff
                .unchanged
                .iter()
                .map(|(k, v)| [k.clone(), v.display()])
                .collect();
            render_ascii_rows(&["key", "value"], &rows, &mut out);
        }
    }
    if opts.include_unchanged && !diff.unchanged.is_empty() {
        out.push_str("**Unchanged**\n\n");
        for (k, v) in &diff.unchanged {
            let _ = writeln!(out, "- `{k}` = `{}`", v.display());
        }
        out.push('\n');
    }
    out
}

/// Render a [`ScalarDiff`] as pretty JSON; callers own any surrounding response envelope.
pub fn render_json(diff: &ScalarDiff) -> String {
    serde_json::to_string_pretty(diff).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
}

/// Render a [`ScalarDiff`] as GitHub-flavored markdown tables.
pub fn render_markdown(diff: &ScalarDiff, opts: RenderOptions) -> String {
    let mut out = String::new();

    out.push_str("### Added\n\n");
    if diff.added.is_empty() {
        out.push_str("_none_\n\n");
    } else {
        out.push_str("| key | value |\n| --- | --- |\n");
        for (k, v) in &diff.added {
            let _ = writeln!(out, "| `{k}` | `{}` |", v.display());
        }
        out.push('\n');
    }

    out.push_str("### Removed\n\n");
    if diff.removed.is_empty() {
        out.push_str("_none_\n\n");
    } else {
        out.push_str("| key | value |\n| --- | --- |\n");
        for (k, v) in &diff.removed {
            let _ = writeln!(out, "| `{k}` | `{}` |", v.display());
        }
        out.push('\n');
    }

    out.push_str("### Changed\n\n");
    if diff.changed.is_empty() {
        out.push_str("_none_\n");
    } else if opts.metrics_mode {
        out.push_str("| key | old | new | Δ | % |\n| --- | --- | --- | --- | --- |\n");
        for (k, (old, new)) in &diff.changed {
            let (abs_delta, pct_delta) = numeric_delta(old, new);
            let _ = writeln!(
                out,
                "| `{k}` | `{}` | `{}` | {abs_delta} | {pct_delta} |",
                old.display(),
                new.display(),
            );
        }
    } else {
        out.push_str("| key | old | new |\n| --- | --- | --- |\n");
        for (k, (old, new)) in &diff.changed {
            let _ = writeln!(out, "| `{k}` | `{}` | `{}` |", old.display(), new.display(),);
        }
    }
    if opts.include_unchanged {
        out.push_str("\n### Unchanged\n\n");
        if diff.unchanged.is_empty() {
            out.push_str("_none_\n");
        } else {
            out.push_str("| key | value |\n| --- | --- |\n");
            for (k, v) in &diff.unchanged {
                let _ = writeln!(out, "| `{k}` | `{}` |", v.display());
            }
        }
    }
    out
}

/// Render a [`ScalarDiff`] as a PR-comment-ready markdown snippet.
///
/// Gains and regressions are visually distinguished with emoji and
/// directional arrows. When `metrics_mode` is on, `higher_is_better`
/// controls whether a positive delta is a ✓ (gain) or ✗ (regression).
/// For params-mode renders, changes are simply flagged `•` — callers
/// have no signal on what "better" means for a threshold or flag.
pub fn render_pr_comment(diff: &ScalarDiff, opts: RenderOptions, higher_is_better: bool) -> String {
    let mut out = String::new();

    if diff.is_empty() {
        out.push_str("_no changes_\n");
        return out;
    }

    if !diff.added.is_empty() {
        out.push_str("**Added**\n\n");
        for (k, v) in &diff.added {
            let _ = writeln!(out, "- ➕ `{k}` = `{}`", v.display());
        }
        out.push('\n');
    }

    if !diff.removed.is_empty() {
        out.push_str("**Removed**\n\n");
        for (k, v) in &diff.removed {
            let _ = writeln!(out, "- ➖ `{k}` (was `{}`)", v.display());
        }
        out.push('\n');
    }

    if !diff.changed.is_empty() {
        out.push_str("**Changed**\n\n");
        for (k, (old, new)) in &diff.changed {
            let marker = if opts.metrics_mode {
                match (old.as_f64(), new.as_f64()) {
                    (Some(a), Some(b)) => {
                        let improved = (b > a) == higher_is_better;
                        if (a - b).abs() < f64::EPSILON {
                            "•"
                        } else if improved {
                            "✓"
                        } else {
                            "✗"
                        }
                    }
                    _ => "•",
                }
            } else {
                "•"
            };
            if opts.metrics_mode {
                let (abs_delta, pct_delta) = numeric_delta(old, new);
                let _ = writeln!(
                    out,
                    "- {marker} `{k}`: `{}` → `{}` ({abs_delta} / {pct_delta})",
                    old.display(),
                    new.display(),
                );
            } else {
                let _ = writeln!(
                    out,
                    "- {marker} `{k}`: `{}` → `{}`",
                    old.display(),
                    new.display(),
                );
            }
        }
    }
    out
}

/// Compute `(abs_delta, pct_delta)` strings for a numeric change.
/// Returns `("", "")` for non-numeric scalars so renderers can
/// leave those columns blank.
fn numeric_delta(old: &Scalar, new: &Scalar) -> (String, String) {
    match (old.as_f64(), new.as_f64()) {
        (Some(a), Some(b)) => {
            let abs = b - a;
            let sign = if abs >= 0.0 { "+" } else { "" };
            let abs_str = format!("{sign}{}", format_delta_float(abs));
            let pct_str = if a.abs() < f64::EPSILON {
                // Avoid divide-by-zero while still conveying the
                // direction of the change.
                if abs.abs() < f64::EPSILON {
                    "+0.00%".to_owned()
                } else if abs > 0.0 {
                    "+∞%".to_owned()
                } else {
                    "-∞%".to_owned()
                }
            } else {
                let pct = (abs / a) * 100.0;
                let sign = if pct >= 0.0 { "+" } else { "" };
                format!("{sign}{pct:.2}%")
            };
            (abs_str, pct_str)
        }
        _ => (String::new(), String::new()),
    }
}

fn format_delta_float(f: f64) -> String {
    // Use a reasonable precision for metrics (4 decimal places) but
    // drop trailing zeros so small integer deltas render cleanly.
    let s = format!("{f:.4}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-" {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Render `rows` as a fixed-width ASCII table into `out`. The
/// columns are padded to the widest entry in each column.
fn render_ascii_rows<const N: usize>(headers: &[&str; N], rows: &[[String; N]], out: &mut String) {
    let mut widths = [0usize; N];
    for (i, h) in headers.iter().enumerate() {
        widths[i] = widths[i].max(h.len());
    }
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.len());
        }
    }

    // Header row.
    for (i, h) in headers.iter().enumerate() {
        if i > 0 {
            out.push_str("  ");
        }
        let pad = widths[i] - h.len();
        out.push_str(h);
        out.push_str(&" ".repeat(pad));
    }
    out.push('\n');

    // Separator.
    for (i, w) in widths.iter().enumerate() {
        if i > 0 {
            out.push_str("  ");
        }
        out.push_str(&"-".repeat(*w));
    }
    out.push('\n');

    // Data rows.
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                out.push_str("  ");
            }
            let pad = widths[i] - cell.len();
            out.push_str(cell);
            out.push_str(&" ".repeat(pad));
        }
        out.push('\n');
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]
#[path = "params_runtime_tests.rs"]
mod tests;
