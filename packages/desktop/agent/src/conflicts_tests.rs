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

/// Create a git repo with one commit on main, then create a
/// conflicting merge scenario:
/// - main: file.txt = "main content"
/// - branch: file.txt = "branch content"
/// - base: file.txt = "base content"
fn create_conflict_repo() -> (TempDir, std::path::PathBuf) {
    let td = tempfile::tempdir().expect("tempdir");
    let root = td.path().to_path_buf();

    sh(&root, &["init", "--initial-branch=main"]);
    sh(&root, &["config", "user.email", "test@example.com"]);
    sh(&root, &["config", "user.name", "Test User"]);

    // Base commit with shared content.
    std::fs::write(root.join("file.txt"), "base content\n").expect("write");
    sh(&root, &["add", "."]);
    sh(&root, &["commit", "-m", "base"]);

    // Create a branch with different content.
    sh(&root, &["checkout", "-b", "feature"]);
    std::fs::write(root.join("file.txt"), "branch content\n").expect("write");
    sh(&root, &["add", "."]);
    sh(&root, &["commit", "-m", "feature change"]);

    // Back to main with conflicting content.
    sh(&root, &["checkout", "main"]);
    std::fs::write(root.join("file.txt"), "main content\n").expect("write");
    sh(&root, &["add", "."]);
    sh(&root, &["commit", "-m", "main change"]);

    // Attempt merge — this will fail with conflicts.
    sh(&root, &["merge", "feature", "--no-commit"]);

    (td, root)
}

#[tokio::test]
async fn conflict_list_returns_conflicting_files() {
    let (_td, root) = create_conflict_repo();

    let result = conflict_list(&root).await.unwrap();
    let files = result["files"].as_array().unwrap();

    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["path"].as_str(), Some("file.txt"));
    assert_eq!(files[0]["status"].as_str(), Some("UU"));
}

#[tokio::test]
async fn conflict_read_sides_returns_three_versions() {
    let (_td, root) = create_conflict_repo();

    let params = ConflictReadSidesParams {
        repo_id: "test".into(),
        path: "file.txt".into(),
    };

    let result = conflict_read_sides(&root, &params).await.unwrap();

    let base = result["base"].as_str().unwrap();
    let current = result["current"].as_str().unwrap();
    let incoming = result["incoming"].as_str().unwrap();

    assert_eq!(base, "base content\n");
    assert_eq!(current, "main content\n");
    assert_eq!(incoming, "branch content\n");
}

#[tokio::test]
async fn apply_resolution_marks_file_resolved() {
    let (_td, root) = create_conflict_repo();

    // Verify conflict exists before resolution.
    let before = conflict_list(&root).await.unwrap();
    assert_eq!(before["files"].as_array().unwrap().len(), 1);

    let params = ApplyResolutionParams {
        repo_id: "test".into(),
        path: "file.txt".into(),
        content: "resolved content\n".into(),
    };

    let result = git_apply_resolution(&root, &params).await.unwrap();
    assert_eq!(result["resolved"].as_str(), Some("file.txt"));

    // Verify the file is no longer conflicted.
    let after = conflict_list(&root).await.unwrap();
    assert_eq!(after["files"].as_array().unwrap().len(), 0);

    // Verify file content on disk.
    let on_disk = std::fs::read_to_string(root.join("file.txt")).expect("read");
    assert_eq!(on_disk, "resolved content\n");
}
