//! Remote-interaction verbs: fetch-all, pull (with mode), push (with options).
//!
//! Implements `git_fetch_all`, `git_pull` (mode-aware), and
//! `git_push` (force / force-with-lease / set-upstream). Each handler
//! shells out to `git` and returns structured JSON.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{AgentError, Result};

// ---- Params structs --------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct FetchAllParams {
    pub repo_id: String,
}

#[derive(Debug, Deserialize)]
pub struct PullParams {
    pub repo_id: String,
    /// Pull mode: `"merge"` (default), `"rebase"`, or `"ff-only"`.
    pub mode: String,
}

#[derive(Debug, Deserialize)]
pub struct PushParams {
    pub repo_id: String,
    /// Branch to push. When set, pushes `origin <branch>` explicitly.
    /// When absent, pushes the current HEAD.
    #[serde(default)]
    pub branch: Option<String>,
    /// `--force`
    #[serde(default)]
    pub force: bool,
    /// `--force-with-lease`
    #[serde(default)]
    pub force_with_lease: bool,
    /// `--set-upstream origin HEAD`
    #[serde(default)]
    pub set_upstream: bool,
}

// ---- Handler functions -----------------------------------------------

/// Fetch all remotes with pruning. Equivalent to `git fetch --all --prune`.
pub async fn git_fetch_all(work_dir: &Path, _params: &FetchAllParams) -> Result<Value> {
    run_git(work_dir, &["fetch", "--all", "--prune"]).await
}

/// Pull with a caller-specified mode.
///
/// - `"merge"` → `git pull`
/// - `"rebase"` → `git pull --rebase`
/// - `"ff-only"` → `git pull --ff-only`
pub async fn git_pull(work_dir: &Path, params: &PullParams) -> Result<Value> {
    let mut args: Vec<&str> = vec!["pull"];
    match params.mode.as_str() {
        "rebase" => args.push("--rebase"),
        "ff-only" => args.push("--ff-only"),
        "merge" | _ => { /* plain pull */ }
    }
    run_git(work_dir, &args).await
}

/// Push with optional force / force-with-lease / set-upstream flags.
///
/// Priority when multiple flags are set: `force` wins over
/// `force_with_lease` (they're mutually exclusive in git anyway).
/// `set_upstream` is additive.
pub async fn git_push(work_dir: &Path, params: &PushParams) -> Result<Value> {
    let mut args: Vec<&str> = vec!["push"];

    if params.force {
        args.push("--force");
    } else if params.force_with_lease {
        args.push("--force-with-lease");
    }

    if params.set_upstream {
        args.push("--set-upstream");
        args.push("origin");
        if let Some(ref branch) = params.branch {
            args.push(branch.as_str());
        } else {
            args.push("HEAD");
        }
    } else if let Some(ref branch) = params.branch {
        args.push("origin");
        args.push(branch.as_str());
    }

    run_git(work_dir, &args).await
}

// ---- Helpers ---------------------------------------------------------

/// Run a git command and return `{ status: 0, stdout, stderr }` on
/// success, or `AgentError::Cli` on non-zero exit.
pub(crate) async fn run_git(work_dir: &Path, args: &[&str]) -> Result<Value> {
    let mut command = match args.first().copied() {
        Some("fetch" | "pull" | "push") => crate::shellout::git_network_command(work_dir).await?,
        _ => crate::shellout::git_command()?,
    };
    let out = command
        .args(args)
        .current_dir(work_dir)
        .output()
        .await
        .map_err(AgentError::Io)?;

    let status = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();

    if !out.status.success() {
        return Err(AgentError::Cli { status, stderr });
    }

    Ok(json!({
        "status": status,
        "stdout": stdout,
        "stderr": stderr,
    }))
}

// ---- Remote management -----------------------------------------------

#[derive(Debug, Deserialize)]
pub struct RemoteAddParams {
    pub repo_id: String,
    pub name: String,
    pub url: String,
}

#[derive(Debug, Deserialize)]
pub struct RemoteRemoveParams {
    pub repo_id: String,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct RemoteSetUrlParams {
    pub repo_id: String,
    pub name: String,
    pub url: String,
}

/// Add a new remote. Equivalent to `git remote add <name> <url>`.
pub async fn git_remote_add(work_dir: &Path, params: &RemoteAddParams) -> Result<Value> {
    let url = crate::storage_auth::command_url(&params.url)?;
    run_git(work_dir, &["remote", "add", &params.name, &url]).await
}

/// Remove a remote. Equivalent to `git remote remove <name>`.
pub async fn git_remote_remove(work_dir: &Path, params: &RemoteRemoveParams) -> Result<Value> {
    run_git(work_dir, &["remote", "remove", &params.name]).await
}

/// Change the URL of an existing remote. Equivalent to `git remote set-url <name> <url>`.
pub async fn git_remote_set_url(work_dir: &Path, params: &RemoteSetUrlParams) -> Result<Value> {
    let url = crate::storage_auth::command_url(&params.url)?;
    run_git(work_dir, &["remote", "set-url", &params.name, &url]).await
}

// ---- Tests -----------------------------------------------------------

#[cfg(test)]
#[path = "git_remote_tests.rs"]
mod tests;
