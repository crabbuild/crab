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

fn sh_stdout(dir: &Path, args: &[&str]) -> String {
    let out = sh(dir, args);
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Create a git repo with one commit so branches can be created.
fn git_init_with_commit() -> (TempDir, std::path::PathBuf) {
    let td = tempfile::tempdir().expect("tempdir");
    let root = td.path().to_path_buf();
    sh(&root, &["init", "--initial-branch=main"]);
    sh(&root, &["config", "user.email", "test@example.com"]);
    sh(&root, &["config", "user.name", "Test User"]);
    // Create an initial commit so HEAD exists.
    std::fs::write(root.join("README.md"), "# test\n").expect("write");
    sh(&root, &["add", "."]);
    sh(&root, &["commit", "-m", "initial"]);
    (td, root)
}

#[tokio::test]
async fn branch_create_from_head() {
    let (_td, root) = git_init_with_commit();

    let params = BranchCreateParams {
        repo_id: "test".into(),
        name: "feature-x".into(),
        start_point: None,
        track: None,
    };

    let result = git_branch_create(&root, &params).await.unwrap();
    assert_eq!(result["name"].as_str(), Some("feature-x"));
    assert!(result["sha"].as_str().is_some_and(|s| s.len() >= 7));

    // Verify the branch exists.
    let branches = sh_stdout(&root, &["branch", "--list", "feature-x"]);
    assert!(branches.contains("feature-x"));
}

#[tokio::test]
async fn branch_create_from_start_point() {
    let (_td, root) = git_init_with_commit();

    // Create a second commit.
    std::fs::write(root.join("second.txt"), "two\n").expect("write");
    sh(&root, &["add", "."]);
    sh(&root, &["commit", "-m", "second"]);

    // Get the first commit SHA.
    let first_sha = sh_stdout(&root, &["rev-parse", "HEAD~1"]);

    let params = BranchCreateParams {
        repo_id: "test".into(),
        name: "from-first".into(),
        start_point: Some(first_sha.clone()),
        track: None,
    };

    let result = git_branch_create(&root, &params).await.unwrap();
    assert_eq!(result["sha"].as_str(), Some(first_sha.as_str()));
}

#[tokio::test]
async fn branch_delete_merged() {
    let (_td, root) = git_init_with_commit();

    // Create and merge a branch so it's safe to delete.
    sh(&root, &["branch", "to-delete"]);

    let params = BranchDeleteParams {
        repo_id: "test".into(),
        name: "to-delete".into(),
        force: false,
    };

    let result = git_branch_delete(&root, &params).await.unwrap();
    assert_eq!(result["deleted"].as_str(), Some("to-delete"));

    // Verify it's gone.
    let branches = sh_stdout(&root, &["branch", "--list", "to-delete"]);
    assert!(!branches.contains("to-delete"));
}

#[tokio::test]
async fn branch_delete_unmerged_without_force_fails() {
    let (_td, root) = git_init_with_commit();

    // Create a branch with a unique commit (unmerged).
    sh(&root, &["checkout", "-b", "unmerged-branch"]);
    std::fs::write(root.join("unmerged.txt"), "data\n").expect("write");
    sh(&root, &["add", "."]);
    sh(&root, &["commit", "-m", "unmerged work"]);
    sh(&root, &["checkout", "main"]);

    let params = BranchDeleteParams {
        repo_id: "test".into(),
        name: "unmerged-branch".into(),
        force: false,
    };

    let err = git_branch_delete(&root, &params).await.unwrap_err();
    assert!(matches!(err, AgentError::Cli { .. }));
}

#[tokio::test]
async fn branch_delete_unmerged_with_force_succeeds() {
    let (_td, root) = git_init_with_commit();

    // Create a branch with a unique commit (unmerged).
    sh(&root, &["checkout", "-b", "unmerged-branch"]);
    std::fs::write(root.join("unmerged.txt"), "data\n").expect("write");
    sh(&root, &["add", "."]);
    sh(&root, &["commit", "-m", "unmerged work"]);
    sh(&root, &["checkout", "main"]);

    let params = BranchDeleteParams {
        repo_id: "test".into(),
        name: "unmerged-branch".into(),
        force: true,
    };

    let result = git_branch_delete(&root, &params).await.unwrap();
    assert_eq!(result["deleted"].as_str(), Some("unmerged-branch"));
}

#[tokio::test]
async fn branch_rename() {
    let (_td, root) = git_init_with_commit();

    sh(&root, &["branch", "old-name"]);

    let params = BranchRenameParams {
        repo_id: "test".into(),
        old_name: "old-name".into(),
        new_name: "new-name".into(),
    };

    let result = git_branch_rename(&root, &params).await.unwrap();
    assert_eq!(result["old_name"].as_str(), Some("old-name"));
    assert_eq!(result["new_name"].as_str(), Some("new-name"));

    // Verify old name is gone and new name exists.
    let branches = sh_stdout(&root, &["branch"]);
    assert!(!branches.contains("old-name"));
    assert!(branches.contains("new-name"));
}

#[tokio::test]
async fn checkout_branch() {
    let (_td, root) = git_init_with_commit();

    sh(&root, &["branch", "other"]);

    let params = CheckoutParams {
        repo_id: "test".into(),
        ref_name: "other".into(),
        detach: false,
    };

    let result = git_checkout(&root, &params).await.unwrap();
    assert_eq!(result["ref_name"].as_str(), Some("other"));
    assert_eq!(result["detached"].as_bool(), Some(false));

    // Verify HEAD points to the branch.
    let head = sh_stdout(&root, &["symbolic-ref", "--short", "HEAD"]);
    assert_eq!(head, "other");
}

#[tokio::test]
async fn checkout_never_treats_a_missing_ref_as_a_file_discard() {
    let (_td, root) = git_init_with_commit();
    let path = root.join("file.txt");
    std::fs::write(&path, "indexed").unwrap();
    sh(&root, &["add", "file.txt"]);
    std::fs::write(&path, "unstaged work").unwrap();
    for target in ["file.txt", "--force"] {
        let params = CheckoutParams {
            repo_id: "test".into(),
            ref_name: target.into(),
            detach: false,
        };
        assert!(git_checkout(&root, &params).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"unstaged work");
    }
    assert!(
        serde_json::from_value::<CheckoutParams>(json!({
            "repo_id": "test", "ref_name": "file.txt", "pathspec": true
        }))
        .is_err()
    );
}

#[tokio::test]
async fn checkout_detach() {
    let (_td, root) = git_init_with_commit();

    let head_sha = sh_stdout(&root, &["rev-parse", "HEAD"]);

    let params = CheckoutParams {
        repo_id: "test".into(),
        ref_name: "main".into(),
        detach: true,
    };

    let result = git_checkout(&root, &params).await.unwrap();
    assert_eq!(result["detached"].as_bool(), Some(true));

    // Verify HEAD is detached (symbolic-ref fails on detached HEAD).
    let sym = sh(&root, &["symbolic-ref", "HEAD"]);
    assert!(!sym.status.success());

    // HEAD should resolve to the same SHA.
    let current = sh_stdout(&root, &["rev-parse", "HEAD"]);
    assert_eq!(current, head_sha);
}

#[tokio::test]
async fn set_upstream() {
    let (_td, root) = git_init_with_commit();

    // Create a fake remote tracking branch by adding a remote and
    // fetching (simulated via config).
    sh(
        &root,
        &["remote", "add", "origin", "https://example.com/repo.git"],
    );
    // Create a remote-tracking ref manually.
    sh(&root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);

    let params = SetUpstreamParams {
        repo_id: "test".into(),
        branch: "main".into(),
        upstream: "origin/main".into(),
    };

    let result = git_set_upstream(&root, &params).await.unwrap();
    assert_eq!(result["branch"].as_str(), Some("main"));
    assert_eq!(result["upstream"].as_str(), Some("origin/main"));

    // Verify via git config.
    let remote = sh_stdout(&root, &["config", "branch.main.remote"]);
    assert_eq!(remote, "origin");
    let merge = sh_stdout(&root, &["config", "branch.main.merge"]);
    assert_eq!(merge, "refs/heads/main");
}
