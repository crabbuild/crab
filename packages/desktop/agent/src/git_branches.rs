//! Branch management verbs.
//!
//! Implements `git_branch_create`, `git_branch_delete`,
//! `git_branch_rename`, `git_checkout`, and `git_set_upstream`.
//! Each handler shells out to `git` and returns structured JSON.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{AgentError, Result};

// ---- Params structs --------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct BranchCreateParams {
    pub repo_id: String,
    pub name: String,
    /// Start point for the new branch. Defaults to HEAD when absent.
    #[serde(default)]
    pub start_point: Option<String>,
    /// Optional upstream ref to track. When provided, passes
    /// `--track <upstream>`; when absent, passes `--no-track`.
    #[serde(default)]
    pub track: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct BranchDeleteParams {
    pub repo_id: String,
    pub name: String,
    /// `true` → `-D` (force), `false` → `-d` (safe).
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize)]
pub struct BranchRenameParams {
    pub repo_id: String,
    pub old_name: String,
    pub new_name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutParams {
    pub repo_id: String,
    pub ref_name: String,
    /// `true` → `--detach`.
    #[serde(default)]
    pub detach: bool,
}

#[derive(Debug, Deserialize)]
pub struct SetUpstreamParams {
    pub repo_id: String,
    pub branch: String,
    pub upstream: String,
}

// ---- Handler functions -----------------------------------------------

/// Create a branch. Returns `{ name, sha }` where sha is the resolved
/// commit the new branch points at.
pub async fn git_branch_create(work_dir: &Path, params: &BranchCreateParams) -> Result<Value> {
    let mut args: Vec<String> = vec!["branch".into()];

    if let Some(upstream) = &params.track {
        args.push("--track".into());
        args.push(upstream.clone());
    } else {
        args.push("--no-track".into());
    }

    args.push(params.name.clone());

    if let Some(sp) = &params.start_point {
        args.push(sp.clone());
    }

    let args_ref: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    run_git(work_dir, &args_ref).await?;

    // Resolve the SHA the new branch points at.
    let sha = rev_parse(work_dir, &params.name).await?;

    Ok(json!({ "name": params.name, "sha": sha }))
}

/// Delete a branch. Returns `{ deleted: name }`.
pub async fn git_branch_delete(work_dir: &Path, params: &BranchDeleteParams) -> Result<Value> {
    let flag = if params.force { "-D" } else { "-d" };
    run_git(work_dir, &["branch", flag, &params.name]).await?;
    Ok(json!({ "deleted": params.name }))
}

/// Rename a branch. Returns `{ old_name, new_name }`.
pub async fn git_branch_rename(work_dir: &Path, params: &BranchRenameParams) -> Result<Value> {
    run_git(
        work_dir,
        &["branch", "-m", &params.old_name, &params.new_name],
    )
    .await?;
    Ok(json!({ "old_name": params.old_name, "new_name": params.new_name }))
}

/// Checkout a ref. Returns `{ ref_name, detached }`.
/// File restoration uses the separately verified publication owner.
pub async fn git_checkout(work_dir: &Path, params: &CheckoutParams) -> Result<Value> {
    if params.ref_name.starts_with('-') && params.ref_name != "-" {
        return Err(AgentError::Other(
            "Checkout requires a ref, not a Git option".into(),
        ));
    }
    let mut args: Vec<&str> = vec!["checkout"];
    if params.detach {
        args.push("--detach");
    }
    args.push(&params.ref_name);
    // A trailing separator prevents Git from interpreting a missing ref as a
    // working path and silently discarding its unstaged content.
    args.push("--");
    run_git(work_dir, &args).await?;
    Ok(json!({ "ref_name": params.ref_name, "detached": params.detach }))
}

/// Set the upstream tracking branch. Returns `{ branch, upstream }`.
pub async fn git_set_upstream(work_dir: &Path, params: &SetUpstreamParams) -> Result<Value> {
    let upstream_arg = format!("--set-upstream-to={}", params.upstream);
    run_git(work_dir, &["branch", &upstream_arg, &params.branch]).await?;
    Ok(json!({ "branch": params.branch, "upstream": params.upstream }))
}

// ---- Helpers ---------------------------------------------------------

/// Run a git command and return stdout on success, or an error on failure.
async fn run_git(work_dir: &Path, args: &[&str]) -> Result<String> {
    let out = crate::shellout::git_command()?
        .args(args)
        .current_dir(work_dir)
        .output()
        .await
        .map_err(AgentError::Io)?;

    if !out.status.success() {
        let status = out.status.code().unwrap_or(-1);
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        return Err(AgentError::Cli { status, stderr });
    }

    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Resolve a ref to its SHA via `git rev-parse`.
async fn rev_parse(work_dir: &Path, refspec: &str) -> Result<String> {
    run_git(work_dir, &["rev-parse", refspec]).await
}

// ---- Tests -----------------------------------------------------------

#[cfg(test)]
#[path = "git_branches_tests.rs"]
mod tests;
