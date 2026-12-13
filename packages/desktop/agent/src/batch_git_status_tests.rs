use super::*;

#[test]
fn parse_simple_branch_no_tracking() {
    let output = "## main\n";
    let parsed = parse_git_status(output);
    assert_eq!(parsed.branch.as_deref(), Some("main"));
    assert_eq!(parsed.dirty_count, 0);
    assert_eq!(parsed.ahead, None);
    assert_eq!(parsed.behind, None);
}

#[test]
fn parse_branch_with_tracking_ahead_behind() {
    let output = "## main...origin/main [ahead 2, behind 1]\n M src/lib.rs\n?? new_file.txt\n";
    let parsed = parse_git_status(output);
    assert_eq!(parsed.branch.as_deref(), Some("main"));
    assert_eq!(parsed.dirty_count, 2);
    assert_eq!(parsed.ahead, Some(2));
    assert_eq!(parsed.behind, Some(1));
}

#[test]
fn parse_branch_ahead_only() {
    let output = "## feat/auth...origin/feat/auth [ahead 3]\n";
    let parsed = parse_git_status(output);
    assert_eq!(parsed.branch.as_deref(), Some("feat/auth"));
    assert_eq!(parsed.dirty_count, 0);
    assert_eq!(parsed.ahead, Some(3));
    assert_eq!(parsed.behind, None);
}

#[test]
fn parse_branch_behind_only() {
    let output = "## develop...origin/develop [behind 5]\n";
    let parsed = parse_git_status(output);
    assert_eq!(parsed.branch.as_deref(), Some("develop"));
    assert_eq!(parsed.dirty_count, 0);
    assert_eq!(parsed.ahead, None);
    assert_eq!(parsed.behind, Some(5));
}

#[test]
fn parse_detached_head() {
    let output = "## HEAD (no branch)\n M file.rs\n";
    let parsed = parse_git_status(output);
    assert_eq!(parsed.branch, None);
    assert_eq!(parsed.dirty_count, 1);
}

#[test]
fn parse_no_commits_yet() {
    let output = "## No commits yet on main\n?? README.md\n";
    let parsed = parse_git_status(output);
    assert_eq!(parsed.branch.as_deref(), Some("main"));
    assert_eq!(parsed.dirty_count, 1);
}

#[test]
fn parse_empty_output() {
    let parsed = parse_git_status("");
    assert_eq!(parsed.branch, None);
    assert_eq!(parsed.dirty_count, 0);
    assert_eq!(parsed.ahead, None);
    assert_eq!(parsed.behind, None);
}

#[test]
fn parse_clean_repo_with_tracking() {
    let output = "## main...origin/main\n";
    let parsed = parse_git_status(output);
    assert_eq!(parsed.branch.as_deref(), Some("main"));
    assert_eq!(parsed.dirty_count, 0);
    assert_eq!(parsed.ahead, None);
    assert_eq!(parsed.behind, None);
}
