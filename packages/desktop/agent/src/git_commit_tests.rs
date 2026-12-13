use super::*;
use std::path::PathBuf;
use std::process::Stdio;
use tempfile::TempDir;

fn sh(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("git command spawn")
}

fn git_init_repo() -> (TempDir, PathBuf) {
    let td = tempfile::tempdir().expect("tempdir");
    let root = td.path().to_path_buf();
    let out = sh(&root, &["init", "--initial-branch=main"]);
    assert!(out.status.success(), "git init: {:?}", out);
    let _ = sh(&root, &["config", "user.email", "test@example.com"]);
    let _ = sh(&root, &["config", "user.name", "Test User"]);
    let _ = sh(&root, &["config", "core.autocrlf", "false"]);
    (td, root)
}

fn write_file(dir: &std::path::Path, rel: &str, contents: &str) {
    let abs = dir.join(rel);
    if let Some(parent) = abs.parent() {
        std::fs::create_dir_all(parent).expect("mkdirs");
    }
    std::fs::write(&abs, contents).expect("write file");
}

fn stage_file(root: &std::path::Path, rel: &str) {
    let out = sh(root, &["add", rel]);
    assert!(out.status.success(), "git add: {:?}", out);
}

fn get_head_sha(root: &std::path::Path) -> String {
    let out = sh(root, &["rev-parse", "HEAD"]);
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn get_head_message(root: &std::path::Path) -> String {
    let out = sh(root, &["log", "-1", "--format=%B"]);
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn build_message_without_coauthors() {
    let msg = build_message("fix: something", None);
    assert_eq!(msg, "fix: something");
}

#[test]
fn build_message_with_empty_coauthors() {
    let msg = build_message("fix: something", Some(&[]));
    assert_eq!(msg, "fix: something");
}

#[test]
fn build_message_with_coauthors() {
    let authors = vec![
        "Alice <alice@example.com>".to_owned(),
        "Bob <bob@example.com>".to_owned(),
    ];
    let msg = build_message("feat: add feature", Some(&authors));
    assert!(msg.contains("Co-authored-by: Alice <alice@example.com>"));
    assert!(msg.contains("Co-authored-by: Bob <bob@example.com>"));
    // Ensure blank line separates subject from trailers.
    assert!(msg.contains("\n\nCo-authored-by:"));
}

#[test]
fn parse_commit_output_normal() {
    let output = "[main abc1234] fix: something\n";
    let (sha, subject) = parse_commit_output(output);
    assert_eq!(sha, "abc1234");
    assert_eq!(subject, "fix: something");
}

#[test]
fn parse_commit_output_root_commit() {
    let output = "[main (root-commit) def5678] initial commit\n";
    let (sha, subject) = parse_commit_output(output);
    assert_eq!(sha, "def5678");
    assert_eq!(subject, "initial commit");
}

#[tokio::test]
async fn selected_commit_uses_literal_working_paths_and_keeps_other_staged_changes() {
    let (_td, root) = git_init_repo();
    for path in ["a[1].txt", "a1.txt", "other.txt"] {
        write_file(&root, path, "original\n");
        stage_file(&root, path);
    }
    assert!(sh(&root, &["commit", "-m", "initial"]).status.success());
    for path in ["a[1].txt", "a1.txt", "other.txt"] {
        write_file(&root, path, "staged\n");
        stage_file(&root, path);
    }
    let siblings = sh(&root, &["ls-files", "--stage", "--", "a1.txt", "other.txt"]).stdout;
    write_file(&root, "a[1].txt", "current working bytes\n");
    let params = GitCommitParams {
        repo_id: "test".into(),
        message: "selected change".into(),
        paths: Some(vec!["a[1].txt".into()]),
        amend: None,
        sign_off: None,
        sign: None,
        author_date: None,
        co_authored_by: None,
    };
    git_commit(&root, &params).await.expect("selected commit");
    assert_eq!(
        (
            sh(
                &root,
                &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]
            )
            .stdout,
            sh(&root, &["show", "HEAD:a[1].txt"]).stdout,
            sh(&root, &["ls-files", "--stage", "--", "a1.txt", "other.txt"]).stdout,
        ),
        (
            b"a[1].txt\n".to_vec(),
            b"current working bytes\n".to_vec(),
            siblings
        ),
    );
}

#[tokio::test]
async fn empty_selection_cannot_commit_the_index() {
    let (_td, root) = git_init_repo();
    write_file(&root, "other.txt", "staged\n");
    stage_file(&root, "other.txt");
    let index = std::fs::read(root.join(".git/index")).expect("index");
    let params = GitCommitParams {
        repo_id: "test".into(),
        message: "empty selection".into(),
        paths: Some(Vec::new()),
        amend: None,
        sign_off: None,
        sign: None,
        author_date: None,
        co_authored_by: None,
    };
    let error = git_commit(&root, &params)
        .await
        .expect_err("empty selection");
    assert!(matches!(error, AgentError::Other(_)));
    assert_eq!(
        std::fs::read(root.join(".git/index")).expect("index"),
        index
    );
}

#[tokio::test]
async fn commit_with_staged_file_succeeds() {
    let (_td, root) = git_init_repo();
    write_file(&root, "hello.txt", "hello world\n");
    stage_file(&root, "hello.txt");

    let params = GitCommitParams {
        repo_id: "test".into(),
        paths: None,
        message: "feat: add hello".into(),
        amend: None,
        sign_off: None,
        sign: None,
        author_date: None,
        co_authored_by: None,
    };

    let result = git_commit(&root, &params).await.expect("commit succeeds");
    let sha = result["sha"].as_str().unwrap_or("");
    assert!(!sha.is_empty(), "SHA should be non-empty");

    // Verify HEAD matches the returned SHA prefix.
    let head = get_head_sha(&root);
    assert!(
        head.starts_with(sha),
        "HEAD {head} should start with returned sha {sha}"
    );
}

#[tokio::test]
async fn commit_amend_changes_head() {
    let (_td, root) = git_init_repo();
    write_file(&root, "a.txt", "first\n");
    stage_file(&root, "a.txt");
    let _ = sh(&root, &["commit", "-m", "initial"]);
    let original_head = get_head_sha(&root);

    // Amend with a new message.
    let params = GitCommitParams {
        repo_id: "test".into(),
        paths: None,
        message: "amended message".into(),
        amend: Some(true),
        sign_off: None,
        sign: None,
        author_date: None,
        co_authored_by: None,
    };

    let result = git_commit(&root, &params).await.expect("amend succeeds");
    let new_head = get_head_sha(&root);

    assert_ne!(original_head, new_head, "HEAD should change after amend");
    assert_eq!(result["amend"].as_bool(), Some(true));
}

#[tokio::test]
async fn commit_with_coauthors_appends_trailers() {
    let (_td, root) = git_init_repo();
    write_file(&root, "b.txt", "content\n");
    stage_file(&root, "b.txt");

    let params = GitCommitParams {
        repo_id: "test".into(),
        paths: None,
        message: "feat: collaborative work".into(),
        amend: None,
        sign_off: None,
        sign: None,
        author_date: None,
        co_authored_by: Some(vec![
            "Alice <alice@example.com>".into(),
            "Bob <bob@example.com>".into(),
        ]),
    };

    let _result = git_commit(&root, &params).await.expect("commit succeeds");
    let msg = get_head_message(&root);
    assert!(
        msg.contains("Co-authored-by: Alice <alice@example.com>"),
        "message should contain Alice trailer: {msg}"
    );
    assert!(
        msg.contains("Co-authored-by: Bob <bob@example.com>"),
        "message should contain Bob trailer: {msg}"
    );
}

#[tokio::test]
async fn commit_empty_message_fails() {
    let (_td, root) = git_init_repo();
    write_file(&root, "c.txt", "data\n");
    stage_file(&root, "c.txt");

    let params = GitCommitParams {
        repo_id: "test".into(),
        paths: None,
        message: "   ".into(), // whitespace-only
        amend: None,
        sign_off: None,
        sign: None,
        author_date: None,
        co_authored_by: None,
    };

    let err = git_commit(&root, &params).await.unwrap_err();
    assert!(
        matches!(err, AgentError::Other(ref msg) if msg.contains("empty")),
        "expected empty-message error, got: {err}"
    );
}

#[tokio::test]
async fn commit_nothing_staged_fails() {
    let (_td, root) = git_init_repo();
    // Create a file but don't stage it.
    write_file(&root, "d.txt", "unstaged\n");

    let params = GitCommitParams {
        repo_id: "test".into(),
        paths: None,
        message: "should fail".into(),
        amend: None,
        sign_off: None,
        sign: None,
        author_date: None,
        co_authored_by: None,
    };

    let err = git_commit(&root, &params).await.unwrap_err();
    assert!(
        matches!(err, AgentError::Cli { .. }),
        "expected CLI error for nothing staged, got: {err}"
    );
}
