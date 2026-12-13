//! RPC verb handlers for resumable merge / rebase / cherry-pick operations.
//!
//! Each handler creates or loads an [`OpRecord`], executes the
//! appropriate git command, transitions state, persists the record,
//! and returns a structured JSON response.

use std::path::Path;

use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::driver::{
    MergeStrategy, Op, OpRecord, OpState, TodoAction, TodoItem, load_all, ops_dir_for_repo,
};
use crate::{AgentError, Result};

// ---------------------------------------------------------------------------
// Params
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct OpStartParams {
    pub repo_id: String,
    pub op: Op,
}

#[derive(Debug, Deserialize)]
pub struct OpContinueParams {
    pub repo_id: String,
    pub op_id: Uuid,
}

#[derive(Debug, Deserialize)]
pub struct OpAbortParams {
    pub repo_id: String,
    pub op_id: Uuid,
}

#[derive(Debug, Deserialize)]
pub struct OpStatusParams {
    pub repo_id: String,
    pub op_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct OpEditTodoParams {
    pub repo_id: String,
    pub op_id: Uuid,
    pub todo: Vec<TodoItem>,
}

#[derive(Debug, Deserialize)]
pub struct WorktreeCherryPickParams {
    pub repo_id: String,
    pub sha: String,
    pub target_worktree_path: String,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// Begin a merge, rebase, or cherry-pick. Creates an `OpRecord`,
/// executes the git command, and transitions state based on the
/// outcome.
pub async fn op_start(work_dir: &Path, p: OpStartParams) -> Result<Value> {
    let ops_dir = ops_dir_for_repo(work_dir);
    let id = Uuid::new_v4();

    let mut record = OpRecord {
        id,
        op: p.op.clone(),
        state: OpState::InProgress,
        created_at: Utc::now(),
        paused_reason: None,
    };
    record.save(&ops_dir)?;

    let result = execute_op_command(work_dir, &record.op).await;
    finish_op_execution(&mut record, &ops_dir, result)
}

/// Continue a paused operation after conflicts have been resolved.
pub async fn op_continue(work_dir: &Path, p: OpContinueParams) -> Result<Value> {
    let ops_dir = ops_dir_for_repo(work_dir);
    let path = ops_dir.join(format!("{}.json", p.op_id));
    let mut record = OpRecord::load(&path)?;

    if record.state != OpState::Paused {
        return Err(AgentError::Other(format!(
            "cannot continue op {}: state is {:?}, expected Paused",
            p.op_id, record.state
        )));
    }

    record.transition(OpState::InProgress, None)?;
    record.save(&ops_dir)?;

    let result = execute_continue_command(work_dir, &record.op).await;
    finish_op_execution(&mut record, &ops_dir, result)
}

/// Abort an in-progress or paused operation.
pub async fn op_abort(work_dir: &Path, p: OpAbortParams) -> Result<Value> {
    let ops_dir = ops_dir_for_repo(work_dir);
    let path = ops_dir.join(format!("{}.json", p.op_id));
    let mut record = OpRecord::load(&path)?;

    let abort_args = abort_args_for_op(&record.op);
    run_git(work_dir, &abort_args).await?;

    record.transition(OpState::Aborted, None)?;
    record.save(&ops_dir)?;

    Ok(json!({
        "op_id": record.id.to_string(),
        "state": "aborted",
    }))
}

/// Return the current status of an operation (or the active one).
pub async fn op_status(work_dir: &Path, p: OpStatusParams) -> Result<Value> {
    let ops_dir = ops_dir_for_repo(work_dir);

    let record = if let Some(op_id) = p.op_id {
        let path = ops_dir.join(format!("{op_id}.json"));
        if path.exists() {
            Some(OpRecord::load(&path)?)
        } else {
            None
        }
    } else {
        // Find the active (InProgress or Paused) operation.
        let all = load_all(&ops_dir)?;
        all.into_iter()
            .find(|r| r.state == OpState::InProgress || r.state == OpState::Paused)
    };

    let conflicts = detect_conflicts(work_dir).await?;

    match record {
        Some(r) => Ok(json!({
            "op_id": r.id.to_string(),
            "state": format!("{:?}", r.state),
            "op": r.op,
            "conflicts": conflicts,
            "paused_reason": r.paused_reason,
        })),
        None => Ok(json!({
            "op_id": null,
            "state": null,
            "op": null,
            "conflicts": conflicts,
            "paused_reason": null,
        })),
    }
}

/// Rewrite the interactive rebase todo list for a paused rebase.
pub async fn op_edit_todo(work_dir: &Path, p: OpEditTodoParams) -> Result<Value> {
    let ops_dir = ops_dir_for_repo(work_dir);
    let path = ops_dir.join(format!("{}.json", p.op_id));
    let mut record = OpRecord::load(&path)?;

    if record.state != OpState::Paused {
        return Err(AgentError::Other(format!(
            "cannot edit todo for op {}: state is {:?}, expected Paused",
            p.op_id, record.state
        )));
    }

    // Verify this is a rebase operation.
    match &record.op {
        Op::Rebase { .. } => {}
        _ => {
            return Err(AgentError::Other(format!(
                "op {} is not a rebase, cannot edit todo",
                p.op_id
            )));
        }
    }

    // Write the todo file in the format git expects.
    let todo_path = work_dir.join(".git/rebase-merge/git-rebase-todo");
    let content = format_todo_list(&p.todo);
    std::fs::write(&todo_path, &content).map_err(|e| {
        AgentError::Other(format!(
            "failed to write rebase-todo at {}: {e}",
            todo_path.display()
        ))
    })?;

    // Update the record's op with the new todo.
    if let Op::Rebase { ref mut todo, .. } = record.op {
        *todo = Some(p.todo);
    }
    record.save(&ops_dir)?;

    Ok(json!({
        "op_id": record.id.to_string(),
        "updated": true,
    }))
}

// ---------------------------------------------------------------------------
// Worktree cherry-pick
// ---------------------------------------------------------------------------

/// Cherry-pick a commit from one worktree's branch into another.
///
/// Runs `git cherry-pick <sha>` in the target worktree's directory.
/// Reuses the Pillar A.4 driver's conflict detection and state
/// management pattern but scoped to a specific worktree path.
pub async fn worktree_cherry_pick(work_dir: &Path, p: WorktreeCherryPickParams) -> Result<Value> {
    use crate::worktree::WorktreeManager;

    let mgr = WorktreeManager::new(work_dir.to_path_buf());
    let target_path = std::path::PathBuf::from(&p.target_worktree_path);

    let (code, stdout, stderr) = mgr.worktree_cherry_pick(&p.sha, &target_path).await?;

    if code == 0 {
        return Ok(json!({
            "state": "done",
            "sha": p.sha,
            "target_worktree_path": p.target_worktree_path,
        }));
    }

    // Check for conflicts — same heuristic as finish_op_execution.
    let combined = format!("{stdout}\n{stderr}").to_lowercase();
    let is_conflict = combined.contains("conflict")
        || combined.contains("fix conflicts")
        || combined.contains("merge conflict");

    if is_conflict {
        let resolved_target = if target_path.is_absolute() {
            target_path
        } else {
            work_dir.join(&target_path)
        };
        let conflicts = detect_conflicts(&resolved_target).await.unwrap_or_default();

        return Ok(json!({
            "state": "paused",
            "sha": p.sha,
            "target_worktree_path": p.target_worktree_path,
            "conflicts": conflicts,
        }));
    }

    // Non-conflict failure.
    let error_detail = if stderr.is_empty() { stdout } else { stderr };
    Err(AgentError::Cli {
        status: code,
        stderr: error_detail,
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Run a git command and return (exit_code, stdout, stderr).
async fn run_git(work_dir: &Path, args: &[&str]) -> Result<(i32, String, String)> {
    let output = crate::shellout::git_command()?
        .args(args)
        .current_dir(work_dir)
        .output()
        .await
        .map_err(AgentError::Io)?;

    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    Ok((code, stdout, stderr))
}

/// Execute the initial git command for an operation.
async fn execute_op_command(work_dir: &Path, op: &Op) -> Result<(i32, String, String)> {
    if let Op::Merge {
        from,
        into,
        strategy,
        message,
    } = op
    {
        return execute_merge_command(work_dir, from, into, strategy, message.as_deref()).await;
    }

    let args = start_args_for_op(op);
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    run_git(work_dir, &refs).await
}

async fn execute_merge_command(
    work_dir: &Path,
    from: &str,
    into: &str,
    strategy: &MergeStrategy,
    message: Option<&str>,
) -> Result<(i32, String, String)> {
    let target_ref = crate::git_ref_merge::local_branch_ref(into);
    if crate::git_ref_merge::current_branch_ref(work_dir)
        .await?
        .as_deref()
        == Some(target_ref.as_str())
    {
        let args = merge_args(from, strategy, message);
        let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        return run_git(work_dir, &refs).await;
    }

    if *strategy != MergeStrategy::MergeCommit {
        return Err(AgentError::Other(format!(
            "Target branch '{into}' is not checked out; switch to it before starting a {:?} merge.",
            strategy
        )));
    }

    let commit_message = message
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Merge branch '{from}' into {into}"));

    match crate::git_ref_merge::merge_commit_without_checkout(work_dir, from, into, &commit_message)
        .await?
    {
        crate::git_ref_merge::RefMergeOutcome::Applied { merge_commit, .. } => Ok((
            0,
            format!("Created merge commit {merge_commit}\n"),
            String::new(),
        )),
        crate::git_ref_merge::RefMergeOutcome::AlreadyUpToDate { commit, .. } => Ok((
            0,
            format!("Already up to date at {commit}\n"),
            String::new(),
        )),
        crate::git_ref_merge::RefMergeOutcome::TargetCheckedOut { target_branch, .. } => {
            Err(AgentError::Other(format!(
                "Target branch '{target_branch}' is checked out in another worktree; switch to that worktree to merge."
            )))
        }
    }
}

/// Execute the continue command for an operation.
async fn execute_continue_command(work_dir: &Path, op: &Op) -> Result<(i32, String, String)> {
    let args = continue_args_for_op(op);
    run_git(work_dir, &args).await
}

/// Build the git arguments for starting an operation.
fn start_args_for_op(op: &Op) -> Vec<String> {
    match op {
        Op::Merge {
            from,
            strategy,
            message,
            ..
        } => merge_args(from, strategy, message.as_deref()),
        Op::Rebase { onto, branch, .. } => {
            vec!["rebase".to_owned(), onto.clone(), branch.clone()]
        }
        Op::CherryPick { shas, .. } => {
            let mut args = vec!["cherry-pick".to_owned()];
            args.extend(shas.iter().cloned());
            args
        }
    }
}

fn merge_args(from: &str, strategy: &MergeStrategy, message: Option<&str>) -> Vec<String> {
    let mut args = vec!["merge".to_owned()];
    match strategy {
        MergeStrategy::Squash => args.push("--squash".to_owned()),
        MergeStrategy::FastForwardOnly => args.push("--ff-only".to_owned()),
        MergeStrategy::MergeCommit => {}
    }
    if let Some(msg) = message {
        args.push("-m".to_owned());
        args.push(msg.to_owned());
    }
    args.push(from.to_owned());
    args
}

/// Build the git arguments for continuing an operation.
fn continue_args_for_op(op: &Op) -> Vec<&str> {
    match op {
        Op::Merge { .. } => vec!["commit", "--no-edit"],
        Op::Rebase { .. } => vec!["rebase", "--continue"],
        Op::CherryPick { .. } => vec!["cherry-pick", "--continue"],
    }
}

/// Build the git arguments for aborting an operation.
fn abort_args_for_op(op: &Op) -> Vec<&str> {
    match op {
        Op::Merge { .. } => vec!["merge", "--abort"],
        Op::Rebase { .. } => vec!["rebase", "--abort"],
        Op::CherryPick { .. } => vec!["cherry-pick", "--abort"],
    }
}

/// After executing a git command, transition the record based on the
/// outcome and return the appropriate JSON response.
fn finish_op_execution(
    record: &mut OpRecord,
    ops_dir: &Path,
    result: Result<(i32, String, String)>,
) -> Result<Value> {
    let (code, stdout, stderr) = match result {
        Ok(output) => output,
        Err(e) => {
            let detail = e.to_string();
            record.transition(OpState::Aborted, Some(detail))?;
            record.save(ops_dir)?;
            return Err(e);
        }
    };

    if code == 0 {
        // For squash merges, git exits 0 but doesn't auto-commit.
        // We still mark as Done since the merge itself succeeded.
        record.transition(OpState::Done, None)?;
        record.save(ops_dir)?;
        return Ok(json!({
            "op_id": record.id.to_string(),
            "state": "done",
        }));
    }

    // Check if the failure is due to conflicts. Git writes conflict
    // messages to stdout (not stderr), so we check both streams.
    let combined = format!("{stdout}\n{stderr}").to_lowercase();
    let is_conflict = combined.contains("conflict")
        || combined.contains("fix conflicts")
        || combined.contains("merge conflict");

    if is_conflict {
        let reason = stdout
            .lines()
            .find(|l| l.to_lowercase().contains("conflict"))
            .unwrap_or("conflicts detected")
            .to_owned();
        record.transition(OpState::Paused, Some(reason))?;
        record.save(ops_dir)?;

        // Detect which files are in conflict.
        let conflicts = detect_conflicts_sync(record.id, ops_dir)?;

        return Ok(json!({
            "op_id": record.id.to_string(),
            "state": "paused",
            "conflicts": conflicts,
        }));
    }

    // Non-conflict failure — abort the operation.
    let error_detail = if stderr.is_empty() { stdout } else { stderr };
    record.transition(OpState::Aborted, Some(error_detail.clone()))?;
    record.save(ops_dir)?;
    Err(AgentError::Cli {
        status: code,
        stderr: error_detail,
    })
}

/// Detect conflicted files by running `git status --porcelain` and
/// filtering for conflict markers (UU, AA, DD, DU, UD, AU, UA).
pub async fn detect_conflicts(work_dir: &Path) -> Result<Vec<String>> {
    let (code, stdout, _stderr) = run_git(work_dir, &["status", "--porcelain"]).await?;
    if code != 0 {
        return Ok(Vec::new());
    }
    Ok(parse_conflict_paths(&stdout))
}

/// Synchronous conflict detection for use inside `finish_op_execution`.
/// Reads the work_dir from the ops_dir path (parent of ops/).
fn detect_conflicts_sync(_op_id: Uuid, ops_dir: &Path) -> Result<Vec<String>> {
    // ops_dir is <work_dir>/.crab/desktop/ops — walk up 3 levels.
    let work_dir = ops_dir
        .parent() // desktop
        .and_then(|p| p.parent()) // .crab
        .and_then(|p| p.parent()) // work_dir
        .ok_or_else(|| AgentError::Other("cannot resolve work_dir from ops_dir".to_owned()))?;

    let output = crate::shellout::git_command()?
        .into_std()
        .args(["status", "--porcelain"])
        .current_dir(work_dir)
        .output()
        .map_err(AgentError::Io)?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_conflict_paths(&stdout))
}

/// Parse `git status --porcelain` output for conflict entries.
fn parse_conflict_paths(porcelain: &str) -> Vec<String> {
    let conflict_codes = ["UU", "AA", "DD", "DU", "UD", "AU", "UA"];
    porcelain
        .lines()
        .filter_map(|line| {
            if line.len() < 4 {
                return None;
            }
            let code = &line[..2];
            if conflict_codes.contains(&code) {
                Some(line[3..].to_owned())
            } else {
                None
            }
        })
        .collect()
}

/// Format a list of `TodoItem`s into the text format git expects in
/// `.git/rebase-merge/git-rebase-todo`.
fn format_todo_list(items: &[TodoItem]) -> String {
    let mut out = String::new();
    for item in items {
        let action = match &item.action {
            TodoAction::Pick => "pick",
            TodoAction::Reword => "reword",
            TodoAction::Squash => "squash",
            TodoAction::Fixup => "fixup",
            TodoAction::Drop => "drop",
            TodoAction::Exec(cmd) => {
                out.push_str(&format!("exec {cmd}\n"));
                continue;
            }
        };
        out.push_str(&format!("{} {} {}\n", action, item.sha, item.subject));
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "handlers_tests.rs"]
mod tests;
