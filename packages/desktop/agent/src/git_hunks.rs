//! Hunk-level staging, unstaging, and discard.
//!
//! The renderer drives a two-pane Changes view that lets the user
//! stage, unstage, or discard individual hunks of a diff. This
//! module turns those intents into `git apply` invocations, gated by
//! a **patch anchor** — the `(old_start, old_lines, new_start,
//! new_lines)` of the originating hunk. Before we shell out we
//! re-read the file and compare the anchor's old-side line slice
//! against the live content; if the user has edited the region
//! since the diff was rendered we return [`StaleHunk`] and let the
//! UI re-fetch. This avoids silently applying a patch at the wrong
//! spot when concurrent edits shift line numbers around.
//!
//! All verbs shell out to `git` rather than using gitoxide because
//! the 3-way apply machinery (`git apply --cached`, `git apply
//! --reverse`, `git apply -3`) is battle-tested and matches what a
//! user would do on the CLI.
//!
//! [`StaleHunk`]: crate::AgentError::StaleHunk

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tracing::{debug, warn};

use crate::{AgentError, Result};

/// Anchor identifying a single hunk's position in both the old and
/// new file. Fields mirror the `@@ -old_start,old_lines +new_start,
/// new_lines @@` header of a unified diff. Line counts may be zero
/// for pure-add or pure-delete hunks, in which case the
/// corresponding start is the line *before* which content would be
/// inserted (standard diff convention).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HunkAnchor {
    pub path: String,
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    /// Raw hunk body — the lines between two `@@` headers, without
    /// the `@@` line itself. Each line must already carry its `
    /// `/`+`/`-` prefix. The caller (renderer) ships this verbatim
    /// from the patch it rendered; we don't regenerate it to avoid
    /// introducing a diff-algorithm dependency here.
    pub body: String,
}

#[derive(Debug, Deserialize)]
pub struct DiffIndexParams {
    pub repo_id: String,
    /// Optional path filter. `None` = all changes.
    #[serde(default)]
    pub path: Option<String>,
    /// Include untracked files by using `git diff --no-index` style?
    /// Defaults to `false`; untracked files surface via `git_status_porcelain`.
    #[serde(default)]
    pub include_untracked: bool,
}

/// Params for [`diff_cached_patch`]. Same shape as the worktree
/// variant minus `include_untracked` — untracked files by definition
/// can't be staged, so the cached diff never needs to consider them.
#[derive(Debug, Deserialize)]
pub struct DiffCachedParams {
    pub repo_id: String,
    /// Optional path filter. `None` = all staged changes.
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ApplyPatchParams {
    pub repo_id: String,
    /// Raw unified-diff string. Must begin with `diff --git` /
    /// `--- a/` / `+++ b/` headers so `git apply` can locate the
    /// target file.
    pub patch: String,
    /// `true` → `--cached` (apply to index only). Used for staging /
    /// unstaging. `false` → apply to working tree. Used for discard.
    #[serde(default)]
    pub cached: bool,
    /// `true` → `--reverse` (undo the patch). Used for unstage and
    /// discard flows; `false` for forward stage-apply.
    #[serde(default)]
    pub reverse: bool,
}

#[derive(Debug, Deserialize)]
pub struct HunkSetParams {
    pub repo_id: String,
    pub hunks: Vec<HunkAnchor>,
}

/// Working-tree diff vs index, as a unified patch string. If `path`
/// is provided we limit to that one file so the renderer can
/// re-fetch a single file's patch cheaply after staging a hunk.
pub async fn diff_index_patch(
    work_dir: &Path,
    path: Option<&str>,
    _include_untracked: bool,
) -> Result<Value> {
    let mut args: Vec<String> = vec![
        "diff".into(),
        "--no-color".into(),
        // These patches drive staging and apply; display drivers and one-way
        // converters can omit paths or produce content Git cannot apply.
        "--no-ext-diff".into(),
        "--no-textconv".into(),
        // Binary files: emit a literal-patch so `git apply --cached`
        // can round-trip them. Text hunks still render the usual way.
        "--binary".into(),
    ];
    if let Some(p) = path {
        args.push("--".into());
        args.push(p.to_owned());
    }
    let out = crate::shellout::git_command()?
        .args(&args)
        .current_dir(work_dir)
        .output()
        .await
        .map_err(AgentError::Io)?;
    if !out.status.success() {
        return Err(AgentError::Cli {
            status: out.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    let patch = String::from_utf8_lossy(&out.stdout).into_owned();
    Ok(json!({ "patch": patch }))
}

/// Index-vs-HEAD diff (the "cached" side of `git diff`), as a
/// unified patch string. Mirrors [`diff_index_patch`] but runs
/// `git diff --cached` instead. The tri-state file checkbox in the
/// Changes view derives `empty / partial / full` from the combined
/// presence of a worktree patch and a cached patch.
///
/// A file with no staged changes produces an empty patch here; a
/// file with everything staged produces an empty patch from
/// [`diff_index_patch`]. Both empty = clean; both non-empty =
/// partial; only this one non-empty = fully staged.
pub async fn diff_cached_patch(work_dir: &Path, path: Option<&str>) -> Result<Value> {
    let mut args: Vec<String> = vec![
        "diff".into(),
        "--cached".into(),
        "--no-color".into(),
        "--no-ext-diff".into(),
        "--no-textconv".into(),
        // Same rationale as `diff_index_patch` — keep binary files
        // round-trippable via `git apply`.
        "--binary".into(),
    ];
    if let Some(p) = path {
        args.push("--".into());
        args.push(p.to_owned());
    }
    let out = crate::shellout::git_command()?
        .args(&args)
        .current_dir(work_dir)
        .output()
        .await
        .map_err(AgentError::Io)?;
    if !out.status.success() {
        return Err(AgentError::Cli {
            status: out.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    let patch = String::from_utf8_lossy(&out.stdout).into_owned();
    Ok(json!({ "patch": patch }))
}

/// Apply a raw patch fragment. This is the low-level escape hatch
/// the renderer uses when it has already assembled a valid patch
/// (e.g. from `diff_index_patch`) and just wants it staged or
/// reverted.
pub async fn apply_patch(
    work_dir: &Path,
    patch: &str,
    cached: bool,
    reverse: bool,
) -> Result<Value> {
    run_git_apply(work_dir, patch, cached, reverse).await?;
    Ok(json!({ "applied": true, "cached": cached, "reverse": reverse }))
}

/// Stage a set of hunks by building a minimal unified patch from
/// the anchors, validating each anchor against the current working
/// tree, then `git apply --cached`-ing the patch.
pub async fn stage_hunks(work_dir: &Path, hunks: &[HunkAnchor]) -> Result<Value> {
    validate_anchors_against_worktree(work_dir, hunks).await?;
    let patch = build_patch(hunks)?;
    run_git_apply(
        work_dir, &patch, /*cached=*/ true, /*reverse=*/ false,
    )
    .await?;
    Ok(json!({ "staged": hunks.len() }))
}

/// Unstage a set of hunks. Same anchor shape as `stage_hunks`, but
/// the "old side" of the anchor refers to the *index* blob (because
/// the hunk came from an index-vs-HEAD diff). We validate against
/// the index by extracting the blob with `git show :path`, then
/// reverse-apply `--cached`.
pub async fn unstage_hunks(work_dir: &Path, hunks: &[HunkAnchor]) -> Result<Value> {
    validate_anchors_against_index(work_dir, hunks).await?;
    let patch = build_patch(hunks)?;
    run_git_apply(
        work_dir, &patch, /*cached=*/ true, /*reverse=*/ true,
    )
    .await?;
    Ok(json!({ "unstaged": hunks.len() }))
}

/// Discard a set of hunks from the working tree by reverse-applying
/// them without `--cached`. Anchors validate against the worktree
/// (same as stage).
pub async fn discard_hunks(work_dir: &Path, hunks: &[HunkAnchor]) -> Result<Value> {
    validate_anchors_against_worktree(work_dir, hunks).await?;
    let patch = build_patch(hunks)?;
    run_git_apply(
        work_dir, &patch, /*cached=*/ false, /*reverse=*/ true,
    )
    .await?;
    Ok(json!({ "discarded": hunks.len() }))
}

// --- internals ---------------------------------------------------------

async fn validate_anchors_against_worktree(work_dir: &Path, hunks: &[HunkAnchor]) -> Result<()> {
    for h in hunks {
        let abs = work_dir.join(&h.path);
        let content = match tokio::fs::read_to_string(&abs).await {
            Ok(c) => c,
            // File gone from the worktree. For any hunk with a
            // non-empty "new" side (i.e. the user expects to see
            // some content there) that's a stale anchor: the
            // renderer's snapshot of the worktree is no longer
            // current.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && h.new_lines > 0 => {
                return Err(AgentError::StaleHunk {
                    path: h.path.clone(),
                    expected_old_start: h.old_start,
                    expected_old_lines: h.old_lines,
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Pure-delete hunk against an already-missing file:
                // the operation is a no-op from the worktree's POV,
                // let `git apply` decide.
                continue;
            }
            Err(e) => return Err(AgentError::Io(e)),
        };
        verify_new_slice(&content, h)?;
    }
    Ok(())
}

async fn validate_anchors_against_index(work_dir: &Path, hunks: &[HunkAnchor]) -> Result<()> {
    for h in hunks {
        // `git show :<path>` prints the blob staged in the index.
        // Unstage patches come from `git diff --cached`, so the
        // "new side" of the hunk is the index content; that's what
        // we compare against for staleness detection.
        let out = crate::shellout::git_command()?
            .args(["show", &format!(":{}", h.path)])
            .current_dir(work_dir)
            .output()
            .await
            .map_err(AgentError::Io)?;
        if !out.status.success() {
            if h.new_lines == 0 {
                continue;
            }
            return Err(AgentError::StaleHunk {
                path: h.path.clone(),
                expected_old_start: h.old_start,
                expected_old_lines: h.old_lines,
            });
        }
        let content = String::from_utf8_lossy(&out.stdout).into_owned();
        verify_new_slice(&content, h)?;
    }
    Ok(())
}

/// Compare the anchor's `old_start..old_start+old_lines` range
/// against the old-side lines embedded in the hunk body. The body
/// carries `-` and ` ` (context) lines representing the old file;
/// they must match the live content byte-for-byte.
///
/// Retained as a low-level primitive. The main staleness-detection
/// path goes through [`verify_new_slice`] — we want to catch
/// concurrent edits to the *post-change* side (the worktree, for a
/// stage; the index, for an unstage) because that's what the user
/// was looking at when they clicked the button.
#[cfg(test)]
fn verify_old_slice(content: &str, h: &HunkAnchor) -> Result<()> {
    if h.old_lines == 0 {
        return Ok(());
    }
    let expected: Vec<&str> = h
        .body
        .split_inclusive('\n')
        .filter_map(|line| {
            // `\ No newline at end of file` is metadata, not content.
            if line.starts_with("\\ ") {
                return None;
            }
            // Keep context and deletions — those are the "old side".
            if let Some(rest) = line.strip_prefix('-') {
                Some(rest)
            } else if let Some(rest) = line.strip_prefix(' ') {
                Some(rest)
            } else {
                None
            }
        })
        .collect();
    if expected.len() as u32 != h.old_lines {
        // Renderer sent a body that doesn't match its own anchor.
        // That's a programming error, not a stale hunk, but the
        // nicest thing we can do for the user is fail loud with the
        // stale-hunk code so the UI re-fetches.
        warn!(
            path = %h.path,
            claimed = h.old_lines,
            actual = expected.len(),
            "hunk body line count disagrees with anchor"
        );
        return Err(AgentError::StaleHunk {
            path: h.path.clone(),
            expected_old_start: h.old_start,
            expected_old_lines: h.old_lines,
        });
    }
    // Now slice the live file. `lines()` drops trailing newlines;
    // `split_inclusive` keeps them, which matches what `git diff`
    // emits. We use `split_inclusive` on both sides so trailing-
    // newline handling is consistent.
    let live: Vec<&str> = content.split_inclusive('\n').collect();
    let start = h.old_start.saturating_sub(1) as usize;
    let end = start.saturating_add(h.old_lines as usize);
    if end > live.len() {
        return Err(AgentError::StaleHunk {
            path: h.path.clone(),
            expected_old_start: h.old_start,
            expected_old_lines: h.old_lines,
        });
    }
    let live_slice = &live[start..end];
    for (i, (want, got)) in expected.iter().zip(live_slice.iter()).enumerate() {
        // `want` may lack the trailing newline (if the hunk ended
        // at EOF without newline); compare trimmed-right in that
        // case so we don't false-positive on newline disagreement.
        fn normalize(s: &str) -> &str {
            s.strip_suffix('\n').unwrap_or(s)
        }
        if normalize(want) != normalize(got) {
            debug!(
                path = %h.path,
                line = h.old_start + i as u32,
                "anchor slice mismatch"
            );
            return Err(AgentError::StaleHunk {
                path: h.path.clone(),
                expected_old_start: h.old_start,
                expected_old_lines: h.old_lines,
            });
        }
    }
    Ok(())
}

/// Compare the anchor's `new_start..new_start+new_lines` range
/// against the new-side lines embedded in the hunk body.
///
/// This is the primary freshness check: the "new" side of a `git
/// diff` reflects the user's current-view content (the worktree for
/// a stage/discard, the index for an unstage). If the live bytes on
/// that side no longer match what the renderer shipped in the hunk
/// body, the user has concurrently edited the file and the patch
/// they're about to apply would land on the wrong lines. We fail
/// with [`AgentError::StaleHunk`] and let the UI re-fetch.
fn verify_new_slice(content: &str, h: &HunkAnchor) -> Result<()> {
    if h.new_lines == 0 {
        return Ok(());
    }
    // The "new" side is the concatenation of context (` `) and
    // addition (`+`) lines, in order.
    let expected: Vec<&str> = h
        .body
        .split_inclusive('\n')
        .filter_map(|line| {
            if line.starts_with("\\ ") {
                return None;
            }
            if let Some(rest) = line.strip_prefix('+') {
                Some(rest)
            } else if let Some(rest) = line.strip_prefix(' ') {
                Some(rest)
            } else {
                None
            }
        })
        .collect();
    if expected.len() as u32 != h.new_lines {
        warn!(
            path = %h.path,
            claimed = h.new_lines,
            actual = expected.len(),
            "hunk body new-side line count disagrees with anchor"
        );
        return Err(AgentError::StaleHunk {
            path: h.path.clone(),
            expected_old_start: h.old_start,
            expected_old_lines: h.old_lines,
        });
    }
    let live: Vec<&str> = content.split_inclusive('\n').collect();
    let start = h.new_start.saturating_sub(1) as usize;
    let end = start.saturating_add(h.new_lines as usize);
    if end > live.len() {
        return Err(AgentError::StaleHunk {
            path: h.path.clone(),
            expected_old_start: h.old_start,
            expected_old_lines: h.old_lines,
        });
    }
    let live_slice = &live[start..end];
    for (i, (want, got)) in expected.iter().zip(live_slice.iter()).enumerate() {
        fn normalize(s: &str) -> &str {
            s.strip_suffix('\n').unwrap_or(s)
        }
        if normalize(want) != normalize(got) {
            debug!(
                path = %h.path,
                line = h.new_start + i as u32,
                "new-side anchor slice mismatch"
            );
            return Err(AgentError::StaleHunk {
                path: h.path.clone(),
                expected_old_start: h.old_start,
                expected_old_lines: h.old_lines,
            });
        }
    }
    Ok(())
}

/// Build a unified-patch string from a list of anchors. Groups
/// hunks by path (stable order), emits one `diff --git` + `---`/
/// `+++` header per path, then every hunk's `@@` header and body.
fn build_patch(hunks: &[HunkAnchor]) -> Result<String> {
    if hunks.is_empty() {
        return Err(AgentError::Other("no hunks provided".into()));
    }
    let mut by_path: std::collections::BTreeMap<&str, Vec<&HunkAnchor>> =
        std::collections::BTreeMap::new();
    for h in hunks {
        by_path.entry(h.path.as_str()).or_default().push(h);
    }
    let mut out = String::new();
    for (path, group) in by_path {
        out.push_str(&format!("diff --git a/{path} b/{path}\n"));
        out.push_str(&format!("--- a/{path}\n"));
        out.push_str(&format!("+++ b/{path}\n"));
        for h in group {
            out.push_str(&format_hunk_header(h));
            // Ensure the body ends with a newline. `git apply` is
            // strict about this — a body ending mid-line makes it
            // reject the patch with "corrupt patch".
            if h.body.ends_with('\n') {
                out.push_str(&h.body);
            } else {
                out.push_str(&h.body);
                out.push('\n');
            }
        }
    }
    Ok(out)
}

fn format_hunk_header(h: &HunkAnchor) -> String {
    // Unified-diff convention: when a side has exactly one line,
    // the `,N` count is omitted. Matching git's own output here
    // keeps `git apply`'s parser happy on minimal hunks.
    let old_part = if h.old_lines == 1 {
        format!("{}", h.old_start)
    } else {
        format!("{},{}", h.old_start, h.old_lines)
    };
    let new_part = if h.new_lines == 1 {
        format!("{}", h.new_start)
    } else {
        format!("{},{}", h.new_start, h.new_lines)
    };
    format!("@@ -{old_part} +{new_part} @@\n")
}

/// Shell out to `git apply` with the given flags. Feeds the patch
/// to stdin (so large patches don't need a tempfile) and surfaces
/// `git`'s stderr via [`PatchApply`] on failure.
///
/// [`PatchApply`]: crate::AgentError::PatchApply
async fn run_git_apply(work_dir: &Path, patch: &str, cached: bool, reverse: bool) -> Result<()> {
    let mut args: Vec<&str> = vec!["apply"];
    if cached {
        args.push("--cached");
    }
    if reverse {
        args.push("--reverse");
    }
    // `--unidiff-zero` lets us pass hunks without surrounding
    // context if the renderer ever asks for line-level staging. For
    // the normal hunk case it's a no-op. Keeping it on keeps the
    // code-path uniform for both.
    args.push("--unidiff-zero");
    args.push("-");

    let mut child = crate::shellout::git_command()?
        .args(&args)
        .current_dir(work_dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(AgentError::Io)?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(patch.as_bytes())
            .await
            .map_err(AgentError::Io)?;
        // Dropping closes stdin; do it explicitly for clarity.
        drop(stdin);
    }
    let out = child.wait_with_output().await.map_err(AgentError::Io)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        return Err(AgentError::PatchApply { stderr });
    }
    Ok(())
}

#[cfg(test)]
#[path = "git_hunks_tests.rs"]
mod tests;
