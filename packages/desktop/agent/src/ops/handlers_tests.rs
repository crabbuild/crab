use super::*;
use std::process::Command;
use tempfile::TempDir;

/// Create a git repo with an initial commit on `main`.
fn init_repo() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();

    Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(dir)
        .output()
        .unwrap();

    // These fixtures assert exact LF bytes after Git checkout/cherry-pick,
    // independently of the developer or runner's core.autocrlf setting.
    std::fs::write(dir.join(".gitattributes"), "*.txt text eol=lf\n").unwrap();
    std::fs::write(dir.join("file.txt"), "initial\n").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(dir)
        .output()
        .unwrap();

    tmp
}

/// Create a branch with a non-conflicting change.
fn create_clean_branch(dir: &Path, branch: &str, file: &str, content: &str) {
    Command::new("git")
        .args(["checkout", "-b", branch])
        .current_dir(dir)
        .output()
        .unwrap();
    std::fs::write(dir.join(file), content).unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", &format!("commit on {branch}")])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["checkout", "main"])
        .current_dir(dir)
        .output()
        .unwrap();
}

/// Create a branch with a conflicting change to file.txt.
fn create_conflicting_branch(dir: &Path, branch: &str, content: &str) {
    Command::new("git")
        .args(["checkout", "-b", branch])
        .current_dir(dir)
        .output()
        .unwrap();
    std::fs::write(dir.join("file.txt"), content).unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", &format!("commit on {branch}")])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["checkout", "main"])
        .current_dir(dir)
        .output()
        .unwrap();
}

#[tokio::test]
async fn op_start_merge_succeeds_on_clean_merge() {
    let tmp = init_repo();
    let dir = tmp.path();

    create_clean_branch(dir, "feature", "new_file.txt", "feature content\n");

    let params = OpStartParams {
        repo_id: "test".to_owned(),
        op: Op::Merge {
            from: "feature".to_owned(),
            into: "main".to_owned(),
            strategy: super::super::driver::MergeStrategy::MergeCommit,
            message: Some("merge feature".to_owned()),
        },
    };

    let result = op_start(dir, params).await.unwrap();
    assert_eq!(result["state"], "done");
    assert!(result["op_id"].as_str().is_some());
}

#[tokio::test]
async fn op_start_merge_updates_inactive_target_without_checkout() {
    let tmp = init_repo();
    let dir = tmp.path();

    Command::new("git")
        .args(["branch", "integration", "main"])
        .current_dir(dir)
        .output()
        .unwrap();
    create_clean_branch(dir, "feature", "new_file.txt", "feature content\n");
    Command::new("git")
        .args(["checkout", "-b", "other", "main"])
        .current_dir(dir)
        .output()
        .unwrap();

    let params = OpStartParams {
        repo_id: "test".to_owned(),
        op: Op::Merge {
            from: "feature".to_owned(),
            into: "integration".to_owned(),
            strategy: super::super::driver::MergeStrategy::MergeCommit,
            message: Some("merge feature".to_owned()),
        },
    };

    let result = op_start(dir, params).await.unwrap();
    assert_eq!(result["state"], "done");

    let current = Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(dir)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&current.stdout).trim(), "other");

    let ancestry = Command::new("git")
        .args(["merge-base", "--is-ancestor", "feature", "integration"])
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(ancestry.success());

    let show = Command::new("git")
        .args(["show", "integration:new_file.txt"])
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(show.status.success());
    assert!(
        !dir.join("new_file.txt").exists(),
        "inactive target merge must not materialize files in the current checkout"
    );
}

#[tokio::test]
async fn op_start_merge_pauses_on_conflict() {
    let tmp = init_repo();
    let dir = tmp.path();

    // Create conflicting changes on two branches.
    create_conflicting_branch(dir, "conflict-branch", "conflict content\n");

    // Also modify file.txt on main so there's a real conflict.
    std::fs::write(dir.join("file.txt"), "main content\n").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "main diverge"])
        .current_dir(dir)
        .output()
        .unwrap();

    let params = OpStartParams {
        repo_id: "test".to_owned(),
        op: Op::Merge {
            from: "conflict-branch".to_owned(),
            into: "main".to_owned(),
            strategy: super::super::driver::MergeStrategy::MergeCommit,
            message: None,
        },
    };

    let result = op_start(dir, params).await.unwrap();
    assert_eq!(result["state"], "paused");
    assert!(result["conflicts"].as_array().is_some());
    let conflicts = result["conflicts"].as_array().unwrap();
    assert!(!conflicts.is_empty());
}

#[tokio::test]
async fn op_abort_cleans_up() {
    let tmp = init_repo();
    let dir = tmp.path();

    create_conflicting_branch(dir, "conflict-branch", "conflict content\n");
    std::fs::write(dir.join("file.txt"), "main content\n").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "main diverge"])
        .current_dir(dir)
        .output()
        .unwrap();

    // Start a conflicting merge.
    let start_params = OpStartParams {
        repo_id: "test".to_owned(),
        op: Op::Merge {
            from: "conflict-branch".to_owned(),
            into: "main".to_owned(),
            strategy: super::super::driver::MergeStrategy::MergeCommit,
            message: None,
        },
    };
    let start_result = op_start(dir, start_params).await.unwrap();
    let op_id: Uuid = start_result["op_id"].as_str().unwrap().parse().unwrap();

    // Abort.
    let abort_params = OpAbortParams {
        repo_id: "test".to_owned(),
        op_id,
    };
    let abort_result = op_abort(dir, abort_params).await.unwrap();
    assert_eq!(abort_result["state"], "aborted");

    // Verify repo is clean (no conflicts).
    let conflicts = detect_conflicts(dir).await.unwrap();
    assert!(conflicts.is_empty());
}

#[tokio::test]
async fn op_continue_after_resolution() {
    let tmp = init_repo();
    let dir = tmp.path();

    create_conflicting_branch(dir, "conflict-branch", "conflict content\n");
    std::fs::write(dir.join("file.txt"), "main content\n").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "main diverge"])
        .current_dir(dir)
        .output()
        .unwrap();

    // Start a conflicting merge.
    let start_params = OpStartParams {
        repo_id: "test".to_owned(),
        op: Op::Merge {
            from: "conflict-branch".to_owned(),
            into: "main".to_owned(),
            strategy: super::super::driver::MergeStrategy::MergeCommit,
            message: None,
        },
    };
    let start_result = op_start(dir, start_params).await.unwrap();
    let op_id: Uuid = start_result["op_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(start_result["state"], "paused");

    // Resolve the conflict manually.
    std::fs::write(dir.join("file.txt"), "resolved content\n").unwrap();
    Command::new("git")
        .args(["add", "file.txt"])
        .current_dir(dir)
        .output()
        .unwrap();

    // Continue.
    let continue_params = OpContinueParams {
        repo_id: "test".to_owned(),
        op_id,
    };
    let continue_result = op_continue(dir, continue_params).await.unwrap();
    assert_eq!(continue_result["state"], "done");
}

#[tokio::test]
async fn op_status_returns_current_op() {
    let tmp = init_repo();
    let dir = tmp.path();

    create_conflicting_branch(dir, "conflict-branch", "conflict content\n");
    std::fs::write(dir.join("file.txt"), "main content\n").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "main diverge"])
        .current_dir(dir)
        .output()
        .unwrap();

    // Start a conflicting merge (will pause).
    let start_params = OpStartParams {
        repo_id: "test".to_owned(),
        op: Op::Merge {
            from: "conflict-branch".to_owned(),
            into: "main".to_owned(),
            strategy: super::super::driver::MergeStrategy::MergeCommit,
            message: None,
        },
    };
    let start_result = op_start(dir, start_params).await.unwrap();
    let op_id: Uuid = start_result["op_id"].as_str().unwrap().parse().unwrap();

    // Query status without specifying op_id — should find the paused op.
    let status_params = OpStatusParams {
        repo_id: "test".to_owned(),
        op_id: None,
    };
    let status_result = op_status(dir, status_params).await.unwrap();
    assert_eq!(status_result["op_id"].as_str().unwrap(), op_id.to_string());
    assert_eq!(status_result["state"], "Paused");
    assert!(status_result["conflicts"].as_array().is_some());
}

#[test]
fn format_todo_list_produces_expected_output() {
    let items = vec![
        TodoItem {
            sha: "abc1234".to_owned(),
            action: TodoAction::Pick,
            subject: "add feature".to_owned(),
        },
        TodoItem {
            sha: "def5678".to_owned(),
            action: TodoAction::Squash,
            subject: "fixup".to_owned(),
        },
        TodoItem {
            sha: "".to_owned(),
            action: TodoAction::Exec("make test".to_owned()),
            subject: "".to_owned(),
        },
    ];

    let output = format_todo_list(&items);
    assert_eq!(
        output,
        "pick abc1234 add feature\nsquash def5678 fixup\nexec make test\n"
    );
}

#[test]
fn parse_conflict_paths_filters_correctly() {
    let porcelain = "UU file.txt\nM  other.txt\nAA both_added.txt\n?? untracked.txt\n";
    let conflicts = parse_conflict_paths(porcelain);
    assert_eq!(conflicts, vec!["file.txt", "both_added.txt"]);
}

// -----------------------------------------------------------------------
// Crash-resume / mid-step drop tests
// -----------------------------------------------------------------------

#[tokio::test]
async fn crash_resume_merge_paused_record_survives_reload() {
    let tmp = init_repo();
    let dir = tmp.path();

    // Set up a conflicting branch.
    create_conflicting_branch(dir, "conflict-branch", "conflict content\n");
    std::fs::write(dir.join("file.txt"), "main content\n").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "main diverge"])
        .current_dir(dir)
        .output()
        .unwrap();

    // Start a conflicting merge — will pause.
    let start_params = OpStartParams {
        repo_id: "test".to_owned(),
        op: Op::Merge {
            from: "conflict-branch".to_owned(),
            into: "main".to_owned(),
            strategy: super::super::driver::MergeStrategy::MergeCommit,
            message: None,
        },
    };
    let start_result = op_start(dir, start_params).await.unwrap();
    let op_id: Uuid = start_result["op_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(start_result["state"], "paused");

    // Simulate crash: drop all in-memory state and reload from disk.
    let ops_dir = ops_dir_for_repo(dir);
    let records = load_all(&ops_dir).unwrap();
    assert_eq!(records.len(), 1);

    let loaded = &records[0];
    assert_eq!(loaded.id, op_id);
    assert_eq!(loaded.state, OpState::Paused);
    assert!(loaded.paused_reason.is_some());
    match &loaded.op {
        Op::Merge { from, .. } => assert_eq!(from, "conflict-branch"),
        _ => panic!("expected a Merge op after reload"),
    }

    // Resolve the conflict and continue from the reloaded state.
    std::fs::write(dir.join("file.txt"), "resolved content\n").unwrap();
    Command::new("git")
        .args(["add", "file.txt"])
        .current_dir(dir)
        .output()
        .unwrap();

    let continue_params = OpContinueParams {
        repo_id: "test".to_owned(),
        op_id: loaded.id,
    };
    let continue_result = op_continue(dir, continue_params).await.unwrap();
    assert_eq!(continue_result["state"], "done");
}

#[tokio::test]
async fn crash_resume_rebase_in_progress_can_abort() {
    let tmp = init_repo();
    let dir = tmp.path();

    // Create a conflicting branch for rebase.
    create_conflicting_branch(dir, "rebase-branch", "rebase conflict\n");
    std::fs::write(dir.join("file.txt"), "main diverged\n").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "main diverge for rebase"])
        .current_dir(dir)
        .output()
        .unwrap();

    // Start a rebase that will conflict (pauses).
    let start_params = OpStartParams {
        repo_id: "test".to_owned(),
        op: Op::Rebase {
            onto: "main".to_owned(),
            branch: "rebase-branch".to_owned(),
            todo: None,
        },
    };
    let start_result = op_start(dir, start_params).await.unwrap();
    let op_id: Uuid = start_result["op_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(start_result["state"], "paused");

    // Simulate crash: reload from disk.
    let ops_dir = ops_dir_for_repo(dir);
    let records = load_all(&ops_dir).unwrap();
    let loaded = records.iter().find(|r| r.id == op_id).unwrap();
    assert_eq!(loaded.state, OpState::Paused);

    // Abort using the reloaded op_id.
    let abort_params = OpAbortParams {
        repo_id: "test".to_owned(),
        op_id: loaded.id,
    };
    let abort_result = op_abort(dir, abort_params).await.unwrap();
    assert_eq!(abort_result["state"], "aborted");

    // Verify the repo is clean.
    let conflicts = detect_conflicts(dir).await.unwrap();
    assert!(conflicts.is_empty());

    // Verify the persisted record is Aborted.
    let records_after = load_all(&ops_dir).unwrap();
    let aborted = records_after.iter().find(|r| r.id == op_id).unwrap();
    assert_eq!(aborted.state, OpState::Aborted);
}

#[tokio::test]
async fn mid_step_drop_does_not_corrupt_record() {
    let tmp = init_repo();
    let dir = tmp.path();

    // Set up a conflicting merge.
    create_conflicting_branch(dir, "conflict-branch", "conflict content\n");
    std::fs::write(dir.join("file.txt"), "main content\n").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "main diverge"])
        .current_dir(dir)
        .output()
        .unwrap();

    // Start a merge that pauses on conflict.
    let start_params = OpStartParams {
        repo_id: "test".to_owned(),
        op: Op::Merge {
            from: "conflict-branch".to_owned(),
            into: "main".to_owned(),
            strategy: super::super::driver::MergeStrategy::MergeCommit,
            message: None,
        },
    };
    let start_result = op_start(dir, start_params).await.unwrap();
    let op_id: Uuid = start_result["op_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(start_result["state"], "paused");

    // Immediately load the record file and verify it's valid JSON
    // with the expected state — simulates reading after a "partial
    // write" scenario where the agent drops before any continue.
    let ops_dir = ops_dir_for_repo(dir);
    let record_path = ops_dir.join(format!("{op_id}.json"));
    assert!(record_path.exists());

    let raw = std::fs::read_to_string(&record_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed["state"], "Paused");
    assert_eq!(parsed["id"], op_id.to_string());
    assert!(parsed["paused_reason"].is_string());

    // Deserialize into the typed struct to confirm full validity.
    let record: super::super::driver::OpRecord = serde_json::from_str(&raw).unwrap();
    assert_eq!(record.state, OpState::Paused);
    assert_eq!(record.id, op_id);
}

#[tokio::test]
async fn multiple_ops_only_one_active() {
    let tmp = init_repo();
    let dir = tmp.path();

    // First: a clean merge that completes (Done).
    create_clean_branch(dir, "feature-a", "a.txt", "feature a\n");
    let start_params_a = OpStartParams {
        repo_id: "test".to_owned(),
        op: Op::Merge {
            from: "feature-a".to_owned(),
            into: "main".to_owned(),
            strategy: super::super::driver::MergeStrategy::MergeCommit,
            message: Some("merge feature-a".to_owned()),
        },
    };
    let result_a = op_start(dir, start_params_a).await.unwrap();
    assert_eq!(result_a["state"], "done");

    // Second: a conflicting merge that pauses.
    create_conflicting_branch(dir, "conflict-branch", "conflict content\n");
    std::fs::write(dir.join("file.txt"), "main diverged again\n").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "main diverge again"])
        .current_dir(dir)
        .output()
        .unwrap();

    let start_params_b = OpStartParams {
        repo_id: "test".to_owned(),
        op: Op::Merge {
            from: "conflict-branch".to_owned(),
            into: "main".to_owned(),
            strategy: super::super::driver::MergeStrategy::MergeCommit,
            message: None,
        },
    };
    let result_b = op_start(dir, start_params_b).await.unwrap();
    let op_id_b: Uuid = result_b["op_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(result_b["state"], "paused");

    // Load all records — verify exactly one Done, one Paused.
    let ops_dir = ops_dir_for_repo(dir);
    let records = load_all(&ops_dir).unwrap();
    assert_eq!(records.len(), 2);

    let done_count = records.iter().filter(|r| r.state == OpState::Done).count();
    let paused_count = records
        .iter()
        .filter(|r| r.state == OpState::Paused)
        .count();
    assert_eq!(done_count, 1);
    assert_eq!(paused_count, 1);

    // op_status without an op_id returns the Paused one.
    let status_params = OpStatusParams {
        repo_id: "test".to_owned(),
        op_id: None,
    };
    let status_result = op_status(dir, status_params).await.unwrap();
    assert_eq!(
        status_result["op_id"].as_str().unwrap(),
        op_id_b.to_string()
    );
    assert_eq!(status_result["state"], "Paused");
}

#[tokio::test]
async fn worktree_cherry_pick_applies_commit_to_target_worktree() {
    let tmp = init_repo();
    let dir = tmp.path();

    // Create two worktrees: wt-source and wt-target.
    let wt_source = dir.join("wt-source");
    let wt_target = dir.join("wt-target");

    Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            "source-branch",
            wt_source.to_str().unwrap(),
        ])
        .current_dir(dir)
        .output()
        .unwrap();

    Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            "target-branch",
            wt_target.to_str().unwrap(),
        ])
        .current_dir(dir)
        .output()
        .unwrap();

    // Make a commit in the source worktree.
    std::fs::write(wt_source.join("cherry.txt"), "cherry content\n").unwrap();
    Command::new("git")
        .args(["add", "cherry.txt"])
        .current_dir(&wt_source)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "add cherry.txt"])
        .current_dir(&wt_source)
        .output()
        .unwrap();

    // Get the SHA of the commit we just made.
    let sha_output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&wt_source)
        .output()
        .unwrap();
    let sha = String::from_utf8_lossy(&sha_output.stdout)
        .trim()
        .to_owned();

    // Cherry-pick that commit into the target worktree.
    let params = WorktreeCherryPickParams {
        repo_id: "test".to_owned(),
        sha: sha.clone(),
        target_worktree_path: wt_target.to_string_lossy().into_owned(),
    };

    let result = worktree_cherry_pick(dir, params).await.unwrap();
    assert_eq!(result["state"], "done");
    assert_eq!(result["sha"], sha);

    // Verify the file exists in the target worktree.
    let cherry_file = wt_target.join("cherry.txt");
    assert!(cherry_file.exists());
    let content = std::fs::read_to_string(&cherry_file).unwrap();
    assert_eq!(content, "cherry content\n");
}
