//! Conflict resolution verbs.
//!
//! Implements `conflict_list`, `conflict_read_sides`, and
//! `git_apply_resolution`. Used by the renderer's ConflictsView
//! and MergeEditor to display and resolve merge conflicts.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{AgentError, Result};

// ---- Params structs --------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ConflictListParams {
    pub repo_id: String,
}

#[derive(Debug, Deserialize)]
pub struct ConflictReadSidesParams {
    pub repo_id: String,
    pub path: String,
}

#[derive(Debug, Deserialize)]
pub struct ApplyResolutionParams {
    pub repo_id: String,
    pub path: String,
    pub content: String,
}

// ---- Handler functions -----------------------------------------------

/// List all conflicting files in the working tree.
///
/// Runs `git status --porcelain` and filters to conflict codes:
/// UU, AA, DD, DU, UD, AU, UA.
pub async fn conflict_list(work_dir: &Path) -> Result<Value> {
    let out = crate::shellout::git_command()?
        .args(["status", "--porcelain=v1", "-z"])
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

    let mut files: Vec<Value> = Vec::new();

    // Parse NUL-separated porcelain output. Each entry starts with
    // a two-character XY code, a space, then the path terminated by NUL.
    let mut i = 0usize;
    while i < out.stdout.len() {
        if out.stdout.len() - i < 3 {
            break;
        }
        let xy = &out.stdout[i..i + 2];
        let path_start = i + 3;
        let path_end = out.stdout[path_start..]
            .iter()
            .position(|&b| b == 0)
            .map_or(out.stdout.len(), |p| path_start + p);
        let path = String::from_utf8_lossy(&out.stdout[path_start..path_end]).into_owned();
        let code = std::str::from_utf8(xy).unwrap_or("??").to_owned();

        if is_conflict_code(&code) {
            files.push(json!({ "path": path, "status": code }));
        }

        i = path_end + 1;

        // Skip the rename companion path if present.
        let is_rename = xy[0] == b'R' || xy[0] == b'C' || xy[1] == b'R' || xy[1] == b'C';
        if is_rename {
            let old_end = out.stdout[i..]
                .iter()
                .position(|&b| b == 0)
                .map_or(out.stdout.len(), |p| i + p);
            i = old_end + 1;
        }
    }

    Ok(json!({ "files": files }))
}

/// Read the three sides of a conflicting file from the index stages.
///
/// - Stage 1 (`:1:<path>`) = base (common ancestor)
/// - Stage 2 (`:2:<path>`) = current (ours / HEAD)
/// - Stage 3 (`:3:<path>`) = incoming (theirs / merge head)
///
/// Any side may be absent (e.g., file added on one side only) — returns
/// null for missing sides.
pub async fn conflict_read_sides(
    work_dir: &Path,
    params: &ConflictReadSidesParams,
) -> Result<Value> {
    let base = read_stage(work_dir, 1, &params.path).await?;
    let current = read_stage(work_dir, 2, &params.path).await?;
    let incoming = read_stage(work_dir, 3, &params.path).await?;

    Ok(json!({
        "base": base,
        "current": current,
        "incoming": incoming,
    }))
}

/// Write resolved content to disk and mark the file as resolved via
/// `git add`.
pub async fn git_apply_resolution(
    work_dir: &Path,
    params: &ApplyResolutionParams,
) -> Result<Value> {
    let file_path = work_dir.join(&params.path);

    // Ensure parent directories exist (file may be in a subdirectory).
    if let Some(parent) = file_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(AgentError::Io)?;
    }

    tokio::fs::write(&file_path, &params.content)
        .await
        .map_err(AgentError::Io)?;

    // Stage the resolved file.
    let out = crate::shellout::git_command()?
        .args(["add", "--", &params.path])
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

    Ok(json!({ "resolved": params.path }))
}

// ---- Helpers ---------------------------------------------------------

/// Whether a two-letter porcelain code represents a merge conflict.
fn is_conflict_code(code: &str) -> bool {
    matches!(code, "UU" | "AA" | "DD" | "DU" | "UD" | "AU" | "UA")
}

/// Read a file from a specific index stage via `git show :<stage>:<path>`.
/// Returns `None` if the stage doesn't exist (command fails).
async fn read_stage(work_dir: &Path, stage: u8, path: &str) -> Result<Option<String>> {
    let spec = format!(":{stage}:{path}");
    let out = crate::shellout::git_command()?
        .args(["show", &spec])
        .current_dir(work_dir)
        .output()
        .await?;

    if !out.status.success() {
        return Ok(None);
    }

    Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
}

// ---- Tests -----------------------------------------------------------

#[cfg(test)]
#[path = "conflicts_tests.rs"]
mod tests;
