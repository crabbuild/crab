use super::*;
use tempfile::TempDir;

#[test]
fn appends_when_gitignore_absent() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();

    let appended = ensure_workflow_ignored(repo).unwrap();
    assert!(appended);

    let contents = fs::read_to_string(repo.join(".gitignore")).unwrap();
    assert!(contents.contains(".crab/workflow/"));
}

#[test]
fn appends_when_gitignore_exists_without_entry() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    fs::write(repo.join(".gitignore"), "target/\n*.log\n").unwrap();

    let appended = ensure_workflow_ignored(repo).unwrap();
    assert!(appended);

    let contents = fs::read_to_string(repo.join(".gitignore")).unwrap();
    assert!(contents.contains("target/"));
    assert!(contents.contains(".crab/workflow/"));
}

#[test]
fn no_op_when_entry_already_present() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    fs::write(repo.join(".gitignore"), ".crab/workflow/\n").unwrap();

    let appended = ensure_workflow_ignored(repo).unwrap();
    assert!(!appended);

    // File should not grow on no-op.
    let contents = fs::read_to_string(repo.join(".gitignore")).unwrap();
    assert_eq!(contents, ".crab/workflow/\n");
}

#[test]
fn no_op_when_entry_covered_by_parent_glob() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    fs::write(repo.join(".gitignore"), ".crab/\n").unwrap();

    let appended = ensure_workflow_ignored(repo).unwrap();
    assert!(!appended);
}

#[test]
fn handles_file_without_trailing_newline() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    fs::write(repo.join(".gitignore"), "target/").unwrap();

    let appended = ensure_workflow_ignored(repo).unwrap();
    assert!(appended);

    let contents = fs::read_to_string(repo.join(".gitignore")).unwrap();
    // Existing line must be preserved; new entry must be on its
    // own line.
    assert!(contents.starts_with("target/"));
    assert!(contents.contains("\n.crab/workflow/\n"));
}

#[test]
fn ignores_comments_and_blank_lines_when_scanning() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    fs::write(
        repo.join(".gitignore"),
        "# pre-existing .crab/workflow/ in a comment\n\n\ntarget/\n",
    )
    .unwrap();

    let appended = ensure_workflow_ignored(repo).unwrap();
    assert!(appended, "commented-out entry should not count as coverage");
}
