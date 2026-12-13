use super::*;

fn sh(root: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn git_init_repo() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    assert!(
        sh(&root, &["init", "--initial-branch=main"])
            .status
            .success()
    );
    assert!(
        sh(&root, &["config", "user.email", "fixture@example.invalid"])
            .status
            .success()
    );
    assert!(
        sh(&root, &["config", "user.name", "Fixture"])
            .status
            .success()
    );
    (directory, root)
}

#[tokio::test]
async fn task_diff_includes_mixed_changes_and_preserves_the_index() {
    let (_td, root) = git_init_repo();
    std::fs::write(root.join("tracked.txt"), "before\n").unwrap();
    assert!(sh(&root, &["add", "."]).status.success());
    assert!(sh(&root, &["commit", "-m", "Baseline"]).status.success());
    let base_ref = String::from_utf8(sh(&root, &["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_owned();
    let index = std::fs::read(root.join(".git/index")).unwrap();
    std::fs::write(root.join("tracked.txt"), "after\n").unwrap();
    std::fs::write(root.join("new.txt"), "new\n").unwrap();
    let result = compare(Params {
        worktree_path: root.clone(),
        base_ref,
    })
    .await
    .unwrap();
    assert_eq!(
        (
            result["name_status"].as_str().unwrap(),
            std::fs::read(root.join(".git/index")).unwrap()
        ),
        ("A\tnew.txt\nM\ttracked.txt\n", index)
    );
}

#[tokio::test]
async fn task_diff_rejects_a_missing_baseline() {
    let (_td, root) = git_init_repo();
    assert!(
        sh(&root, &["commit", "--allow-empty", "-m", "Baseline"])
            .status
            .success()
    );
    std::fs::write(root.join("new.txt"), "new\n").unwrap();
    let result = compare(Params {
        worktree_path: root.clone(),
        base_ref: "missing-baseline".into(),
    })
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn unborn_preview_leaves_the_real_index_absent() {
    let (_td, root) = git_init_repo();
    let tree = String::from_utf8(sh(&root, &["mktree"]).stdout).unwrap();
    std::fs::write(root.join("new.txt"), "new\n").unwrap();
    let result = compare(Params {
        worktree_path: root.clone(),
        base_ref: tree.trim().into(),
    })
    .await
    .unwrap();
    assert_eq!(
        (
            result["name_status"].as_str(),
            result["head_ref"].as_str(),
            root.join(".git/index").exists()
        ),
        (Some("A\tnew.txt\n"), Some("unknown"), false)
    );
}

#[tokio::test]
async fn untracked_baseline_bytes_are_not_reported_as_deleted() {
    let (_td, root) = git_init_repo();
    std::fs::write(root.join("saved.txt"), "user bytes\n").unwrap();
    assert!(sh(&root, &["add", "."]).status.success());
    assert!(sh(&root, &["commit", "-m", "Baseline"]).status.success());
    assert!(sh(&root, &["rm", "--cached", "saved.txt"]).status.success());
    let result = compare(Params {
        worktree_path: root,
        base_ref: "HEAD".into(),
    })
    .await
    .unwrap();
    assert_eq!(
        (&result["diff"], &result["name_status"]),
        (&json!(""), &json!(""))
    );
}

#[tokio::test]
async fn split_index_and_staged_ignored_additions_survive_preview() {
    let (_td, root) = git_init_repo();
    assert!(
        sh(&root, &["commit", "--allow-empty", "-m", "Baseline"])
            .status
            .success()
    );
    std::fs::write(root.join("staged.txt"), "staged bytes\n").unwrap();
    assert!(sh(&root, &["add", "staged.txt"]).status.success());
    assert!(
        sh(&root, &["update-index", "--split-index"])
            .status
            .success()
    );
    std::fs::write(root.join(".gitignore"), "staged.txt\n").unwrap();
    let index = std::fs::read(root.join(".git/index")).unwrap();
    let staged = sh(&root, &["diff", "--cached"]).stdout;
    let result = compare(Params {
        worktree_path: root.clone(),
        base_ref: "HEAD".into(),
    })
    .await
    .unwrap();
    assert_eq!(
        (
            result["name_status"].as_str(),
            std::fs::read(root.join(".git/index")).unwrap(),
            sh(&root, &["diff", "--cached"]).stdout
        ),
        (Some("A\t.gitignore\nA\tstaged.txt\n"), index, staged)
    );
}

#[tokio::test]
async fn required_filter_errors_do_not_become_partial_comparisons() {
    let (_td, root) = git_init_repo();
    assert!(
        sh(&root, &["commit", "--allow-empty", "-m", "Baseline"])
            .status
            .success()
    );
    std::fs::write(root.join(".gitattributes"), "*.bin filter=fixture\n").unwrap();
    std::fs::write(root.join("payload.bin"), "bytes\n").unwrap();
    assert!(
        sh(&root, &["config", "filter.fixture.clean", "exit 17"])
            .status
            .success()
    );
    assert!(
        sh(&root, &["config", "filter.fixture.required", "true"])
            .status
            .success()
    );
    let index = std::fs::read(root.join(".git/index")).ok();
    let result = compare(Params {
        worktree_path: root.clone(),
        base_ref: "HEAD".into(),
    })
    .await;
    assert!(result.is_err());
    assert_eq!(std::fs::read(root.join(".git/index")).ok(), index);
}

#[tokio::test]
async fn replaced_folders_cannot_read_the_parent_repository() {
    let (_td, root) = git_init_repo();
    assert!(
        sh(&root, &["commit", "--allow-empty", "-m", "Baseline"])
            .status
            .success()
    );
    let replacement = root.join("replaced");
    std::fs::create_dir(&replacement).unwrap();
    assert!(
        compare(Params {
            worktree_path: replacement,
            base_ref: "HEAD".into()
        })
        .await
        .is_err()
    );
}

#[tokio::test]
async fn quoted_wire_paths_keep_utf8_identity() {
    let (_td, root) = git_init_repo();
    assert!(
        sh(&root, &["commit", "--allow-empty", "-m", "Baseline"])
            .status
            .success()
    );
    std::fs::write(root.join("雪.txt"), "content\n").unwrap();
    let result = compare(Params {
        worktree_path: root,
        base_ref: "HEAD".into(),
    })
    .await
    .unwrap();
    assert_eq!(result["name_status"], "A\t\"\\351\\233\\252.txt\"\n");
}
