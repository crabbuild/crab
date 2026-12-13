use super::*;
use std::process::Stdio;
use tempfile::TempDir;

fn sh(dir: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("git command spawn")
}

/// Create a git repo with one commit so worktrees can be created.
fn git_init_with_commit() -> (TempDir, std::path::PathBuf) {
    let td = tempfile::tempdir().expect("tempdir");
    let root = td.path().to_path_buf();
    sh(&root, &["init", "--initial-branch=main"]);
    sh(&root, &["config", "user.email", "test@example.com"]);
    sh(&root, &["config", "user.name", "Test User"]);
    std::fs::write(root.join("README.md"), "# test\n").expect("write");
    sh(&root, &["add", "."]);
    sh(&root, &["commit", "-m", "initial"]);
    (td, root)
}

#[test]
fn parse_porcelain_single_worktree() {
    let input = concat!(
        "worktree /home/user/project\n",
        "HEAD abc1234567890abcdef1234567890abcdef123456\n",
        "branch refs/heads/main\n",
        "\n",
    );
    let entries = parse_porcelain_list(input);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, "/home/user/project");
    assert_eq!(entries[0].head, "abc1234567890abcdef1234567890abcdef123456");
    assert_eq!(entries[0].branch, "refs/heads/main");
    assert!(entries[0].is_main);
    assert!(!entries[0].is_detached);
    assert!(!entries[0].is_locked);
}

#[test]
fn parse_porcelain_multiple_worktrees() {
    let input = concat!(
        "worktree /home/user/project\n",
        "HEAD aaaa\n",
        "branch refs/heads/main\n",
        "\n",
        "worktree /home/user/project-feature\n",
        "HEAD bbbb\n",
        "branch refs/heads/feature\n",
        "\n",
        "worktree /home/user/project-detached\n",
        "HEAD cccc\n",
        "detached\n",
        "\n",
    );
    let entries = parse_porcelain_list(input);
    assert_eq!(entries.len(), 3);
    assert!(entries[0].is_main);
    assert!(!entries[1].is_main);
    assert!(!entries[2].is_main);
    assert!(entries[2].is_detached);
    assert_eq!(entries[1].branch, "refs/heads/feature");
}

#[test]
fn parse_porcelain_locked_with_reason() {
    let input = concat!(
        "worktree /home/user/project\n",
        "HEAD aaaa\n",
        "branch refs/heads/main\n",
        "\n",
        "worktree /tmp/wt-locked\n",
        "HEAD bbbb\n",
        "branch refs/heads/locked-branch\n",
        "locked on external drive\n",
        "\n",
    );
    let entries = parse_porcelain_list(input);
    assert_eq!(entries.len(), 2);
    assert!(entries[1].is_locked);
    assert_eq!(entries[1].lock_reason.as_deref(), Some("on external drive"));
}

#[test]
fn parse_porcelain_prunable() {
    let input = concat!(
        "worktree /home/user/project\n",
        "HEAD aaaa\n",
        "branch refs/heads/main\n",
        "\n",
        "worktree /tmp/gone\n",
        "HEAD bbbb\n",
        "branch refs/heads/gone-branch\n",
        "prunable\n",
        "\n",
    );
    let entries = parse_porcelain_list(input);
    assert_eq!(entries.len(), 2);
    assert!(entries[1].is_prunable);
}

#[tokio::test]
async fn worktree_list_on_fresh_repo() {
    let (_td, root) = git_init_with_commit();
    let result = git_worktree_list(&root).await.unwrap();
    let worktrees = result["worktrees"].as_array().unwrap();
    assert_eq!(worktrees.len(), 1);
    assert!(worktrees[0]["is_main"].as_bool().unwrap());
}

#[tokio::test]
async fn worktree_add_and_remove() {
    let (_td, root) = git_init_with_commit();

    // Create a branch to check out in the worktree.
    sh(&root, &["branch", "feature-wt"]);

    let wt_dir = tempfile::tempdir().expect("wt tempdir");
    let wt_path = wt_dir.path().join("wt-feature");
    let wt_path_str = wt_path.to_string_lossy().into_owned();

    let add_params = WorktreeAddParams {
        repo_id: "test".into(),
        path: wt_path_str.clone(),
        branch: Some("feature-wt".into()),
        create_branch: false,
        start_point: None,
        detach: false,
        hydration: None,
    };

    let result = git_worktree_add(&root, &add_params).await.unwrap();
    assert!(result["created"].as_bool().unwrap());

    // Verify it shows up in the list.
    let list = git_worktree_list(&root).await.unwrap();
    let worktrees = list["worktrees"].as_array().unwrap();
    assert_eq!(worktrees.len(), 2);

    // Remove it.
    let remove_params = WorktreeRemoveParams {
        repo_id: "test".into(),
        path: wt_path_str,
        force: false,
    };
    let removed = git_worktree_remove(&root, &remove_params).await.unwrap();
    assert!(removed["removed"].as_str().is_some());

    // Verify it's gone.
    let list2 = git_worktree_list(&root).await.unwrap();
    let worktrees2 = list2["worktrees"].as_array().unwrap();
    assert_eq!(worktrees2.len(), 1);
}

#[tokio::test]
async fn worktree_add_with_new_branch() {
    let (_td, root) = git_init_with_commit();

    let wt_dir = tempfile::tempdir().expect("wt tempdir");
    let wt_path = wt_dir.path().join("wt-new-branch");
    let wt_path_str = wt_path.to_string_lossy().into_owned();

    let add_params = WorktreeAddParams {
        repo_id: "test".into(),
        path: wt_path_str.clone(),
        branch: Some("new-feature".into()),
        create_branch: true,
        start_point: None,
        detach: false,
        hydration: None,
    };

    let result = git_worktree_add(&root, &add_params).await.unwrap();
    assert!(result["created"].as_bool().unwrap());

    // Clean up.
    let remove_params = WorktreeRemoveParams {
        repo_id: "test".into(),
        path: wt_path_str,
        force: false,
    };
    git_worktree_remove(&root, &remove_params).await.unwrap();
}

#[tokio::test]
async fn worktree_lock_and_unlock() {
    let (_td, root) = git_init_with_commit();
    sh(&root, &["branch", "lock-test"]);

    let wt_dir = tempfile::tempdir().expect("wt tempdir");
    let wt_path = wt_dir.path().join("wt-lock-test");
    let wt_path_str = wt_path.to_string_lossy().into_owned();

    let add_params = WorktreeAddParams {
        repo_id: "test".into(),
        path: wt_path_str.clone(),
        branch: Some("lock-test".into()),
        create_branch: false,
        start_point: None,
        detach: false,
        hydration: None,
    };
    git_worktree_add(&root, &add_params).await.unwrap();

    // Lock it.
    let lock_params = WorktreeLockParams {
        repo_id: "test".into(),
        path: wt_path_str.clone(),
        reason: Some("on external drive".into()),
    };
    let locked = git_worktree_lock(&root, &lock_params).await.unwrap();
    let canonical_wt_path = wt_path
        .canonicalize()
        .expect("canonical worktree path")
        .to_string_lossy()
        .into_owned();
    assert_eq!(locked["locked"].as_str().unwrap(), canonical_wt_path);

    // Verify locked state in list.
    let list = git_worktree_list(&root).await.unwrap();
    let worktrees = list["worktrees"].as_array().unwrap();
    let wt = worktrees
        .iter()
        .find(|w| !w["is_main"].as_bool().unwrap())
        .unwrap();
    assert!(wt["is_locked"].as_bool().unwrap());

    // Unlock it.
    let unlock_params = WorktreeUnlockParams {
        repo_id: "test".into(),
        path: wt_path_str.clone(),
    };
    git_worktree_unlock(&root, &unlock_params).await.unwrap();

    // Force remove (locked worktrees need force).
    let remove_params = WorktreeRemoveParams {
        repo_id: "test".into(),
        path: wt_path_str,
        force: true,
    };
    git_worktree_remove(&root, &remove_params).await.unwrap();
}
