use super::*;
use crate::core::output::OutputMode;

#[test]
fn track_creates_gitattributes_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    run_track_in("*.bin", dir.path()).unwrap();

    let content = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert_eq!(content, "*.bin filter=crab diff=crab merge=crab -text\n",);
    assert!(!dir.path().join(".gitattributes.lock").exists());
    assert!(dir.path().join(".crab/locks/gitattributes.lock").exists());
}

#[test]
fn track_appends_to_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let ga = dir.path().join(".gitattributes");
    std::fs::write(&ga, "*.txt text\n").unwrap();

    run_track_in("*.bin", dir.path()).unwrap();

    let content = std::fs::read_to_string(&ga).unwrap();
    assert!(content.contains("*.txt text\n"));
    assert!(content.contains("*.bin filter=crab diff=crab merge=crab -text\n"));
}

#[test]
fn track_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    run_track_in("*.bin", dir.path()).unwrap();
    run_track_in("*.bin", dir.path()).unwrap();

    let content = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    let count = content.lines().filter(|l| l.contains("*.bin")).count();
    assert_eq!(count, 1, "pattern should appear exactly once");
}

#[test]
fn untrack_removes_matching_line() {
    let dir = tempfile::tempdir().unwrap();
    run_track_in("*.bin", dir.path()).unwrap();
    run_track_in("*.dat", dir.path()).unwrap();

    run_untrack_in("*.bin", dir.path()).unwrap();

    let content = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert!(!content.contains("*.bin"));
    assert!(content.contains("*.dat filter=crab diff=crab merge=crab -text\n"));
}

#[test]
fn untrack_is_noop_when_pattern_absent() {
    let dir = tempfile::tempdir().unwrap();
    run_track_in("*.bin", dir.path()).unwrap();

    // Untrack a pattern that was never tracked.
    run_untrack_in("*.dat", dir.path()).unwrap();

    let content = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert!(content.contains("*.bin"));
}

#[test]
fn untrack_is_noop_when_no_file() {
    let dir = tempfile::tempdir().unwrap();
    // No .gitattributes exists — should not error.
    run_untrack_in("*.bin", dir.path()).unwrap();
}

#[test]
fn untrack_preserves_non_crab_lines() {
    let dir = tempfile::tempdir().unwrap();
    let ga = dir.path().join(".gitattributes");
    std::fs::write(
        &ga,
        "*.txt text\n*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();

    run_untrack_in("*.bin", dir.path()).unwrap();

    let content = std::fs::read_to_string(&ga).unwrap();
    assert_eq!(content, "*.txt text\n");
}

#[test]
fn attrs_line_format() {
    assert_eq!(
        attrs_line("*.bin"),
        "*.bin filter=crab diff=crab merge=crab -text",
    );
}

#[test]
fn list_returns_tracked_patterns() {
    let dir = tempfile::tempdir().unwrap();
    run_track_in("*.bin", dir.path()).unwrap();
    run_track_in("*.dat", dir.path()).unwrap();

    let patterns = collect_tracked_patterns(dir.path()).unwrap();
    assert_eq!(patterns.len(), 2);
    assert_eq!(patterns[0].glob, "*.bin");
    assert_eq!(patterns[0].source, ".gitattributes");
    assert_eq!(patterns[1].glob, "*.dat");
}

#[test]
fn list_ignores_non_crab_lines() {
    let dir = tempfile::tempdir().unwrap();
    let ga = dir.path().join(".gitattributes");
    std::fs::write(
        &ga,
        "*.txt text\n*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();

    let patterns = collect_tracked_patterns(dir.path()).unwrap();
    assert_eq!(patterns.len(), 1);
    assert_eq!(patterns[0].glob, "*.bin");
}

#[test]
fn list_empty_when_no_gitattributes() {
    let dir = tempfile::tempdir().unwrap();
    let patterns = collect_tracked_patterns(dir.path()).unwrap();
    assert!(patterns.is_empty());
}

#[test]
fn list_text_mode_does_not_error() {
    let dir = tempfile::tempdir().unwrap();
    run_track_in("*.bin", dir.path()).unwrap();
    run_track_list_in(dir.path(), OutputMode::Text).unwrap();
}
