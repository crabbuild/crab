use super::*;

#[test]
fn track_creates_gitattributes_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let outcome = track("*.bin", dir.path()).unwrap();
    assert_eq!(outcome, TrackOutcome::Tracked);
    let content = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert!(content.contains("*.bin filter=lfs diff=lfs merge=lfs -text"));
}

#[test]
fn track_filename_escapes_glob_characters() {
    let dir = tempfile::tempdir().unwrap();
    let outcome = track_filename_with_opts("project [1]?.psd", dir.path(), false, false).unwrap();
    assert_eq!(outcome, TrackOutcome::Tracked);
    let content = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert!(content.contains("project[[:space:]]\\[1\\]\\?.psd filter=lfs"));
}

#[test]
fn track_lockable_adds_lockable_attribute() {
    let dir = tempfile::tempdir().unwrap();
    let outcome = track_with_options(
        "*.psd",
        dir.path(),
        TrackOptions {
            force: false,
            dry_run: false,
            lockable: LockableMode::Enable,
        },
    )
    .unwrap();

    assert_eq!(outcome, TrackOutcome::Tracked);
    let content = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert!(content.contains("*.psd filter=lfs diff=lfs merge=lfs -text lockable"));
}

#[test]
fn track_lockable_updates_existing_lfs_entry() {
    let dir = tempfile::tempdir().unwrap();
    track("*.psd", dir.path()).unwrap();

    let outcome = track_with_options(
        "*.psd",
        dir.path(),
        TrackOptions {
            force: false,
            dry_run: false,
            lockable: LockableMode::Enable,
        },
    )
    .unwrap();

    assert_eq!(outcome, TrackOutcome::Updated);
    let content = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert!(content.contains("*.psd filter=lfs diff=lfs merge=lfs -text lockable"));
}

#[test]
fn track_not_lockable_removes_lockable_attribute() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.psd filter=lfs diff=lfs merge=lfs -text lockable\n",
    )
    .unwrap();

    let outcome = track_with_options(
        "*.psd",
        dir.path(),
        TrackOptions {
            force: false,
            dry_run: false,
            lockable: LockableMode::Disable,
        },
    )
    .unwrap();

    assert_eq!(outcome, TrackOutcome::Updated);
    let content = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert!(content.contains("*.psd filter=lfs diff=lfs merge=lfs -text"));
    assert!(!content.contains("lockable"));
}

#[test]
fn append_untrack_override_preserves_lfs_rule() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();

    append_untrack_override("*.bin", dir.path()).unwrap();

    let content = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert!(content.contains("*.bin filter=lfs diff=lfs merge=lfs -text\n"));
    assert!(content.contains("*.bin !text !filter !merge !diff\n"));
}

#[test]
fn append_untrack_override_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();

    append_untrack_override("*.bin", dir.path()).unwrap();
    append_untrack_override("*.bin", dir.path()).unwrap();

    let content = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert_eq!(
        content
            .lines()
            .filter(|line| line.trim() == "*.bin !text !filter !merge !diff")
            .count(),
        1
    );
}

#[test]
fn track_preserve_leaves_lockable_entry_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.psd filter=lfs diff=lfs merge=lfs -text lockable\n",
    )
    .unwrap();

    let outcome = track_with_opts("*.psd", dir.path(), false, false).unwrap();

    assert_eq!(outcome, TrackOutcome::AlreadyTracked);
    let content = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert!(content.contains("*.psd filter=lfs diff=lfs merge=lfs -text lockable"));
}

#[test]
fn track_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    track("*.bin", dir.path()).unwrap();
    let outcome = track("*.bin", dir.path()).unwrap();
    assert_eq!(outcome, TrackOutcome::AlreadyTracked);
}

#[test]
fn check_conflict_detects_crab() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text
",
    )
    .unwrap();
    assert_eq!(
        check_conflict("*.bin", dir.path()),
        ConflictCheck::CrabConflict
    );
}

#[test]
fn check_conflict_detects_lfs() {
    let dir = tempfile::tempdir().unwrap();
    track("*.bin", dir.path()).unwrap();
    assert_eq!(
        check_conflict("*.bin", dir.path()),
        ConflictCheck::AlreadyLfs
    );
}

#[test]
fn check_conflict_detects_mixed_lfs_and_crab() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n\
             *.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();

    assert_eq!(
        check_conflict("*.bin", dir.path()),
        ConflictCheck::CrabConflict
    );
}

#[test]
fn force_overrides_crab() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text
",
    )
    .unwrap();
    let outcome = track_with_opts("*.bin", dir.path(), true, false).unwrap();
    assert_eq!(outcome, TrackOutcome::SwitchedFromCrab);
    let content = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert!(content.contains("filter=lfs"));
    assert!(!content.contains("filter=crab"));
}

#[test]
fn force_removes_crab_entry_when_lfs_entry_already_exists() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n\
             *.bin filter=crab diff=crab merge=crab -text\n\
             *.txt text\n",
    )
    .unwrap();

    let outcome = track_with_opts("*.bin", dir.path(), true, false).unwrap();
    assert_eq!(outcome, TrackOutcome::SwitchedFromCrab);

    let content = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert!(content.contains("*.bin filter=lfs"));
    assert!(!content.contains("*.bin filter=crab"));
    assert!(content.contains("*.txt text"));
}

#[test]
fn list_all_shows_filter_types() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text
*.safetensors filter=crab diff=crab merge=crab -text
",
    )
    .unwrap();
    let all = list_all(dir.path()).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].filter, FilterType::Lfs);
    assert_eq!(all[1].filter, FilterType::Crab);
}

#[test]
fn list_only_returns_lfs() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text
*.safetensors filter=crab diff=crab merge=crab -text
",
    )
    .unwrap();
    let lfs = list(dir.path()).unwrap();
    assert_eq!(lfs, vec!["*.bin"]);
}

#[test]
fn no_modify_attrs_marks_indexed_matches_without_attrs_file() {
    let dir = tempfile::tempdir().unwrap();
    git_command(dir.path())
        .arg("init")
        .arg("-q")
        .current_dir(dir.path())
        .status()
        .unwrap();
    let path = dir.path().join("data.bin");
    std::fs::write(&path, b"payload").unwrap();
    git_command(dir.path())
        .args(["add", "data.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    let old_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    filetime::set_file_mtime(&path, filetime::FileTime::from_system_time(old_time)).unwrap();

    let touched = mark_matches_stat_dirty_paths("*.bin", dir.path(), false).unwrap();

    assert_eq!(touched, vec!["data.bin"]);
    assert!(!dir.path().join(".gitattributes").exists());
    assert!(std::fs::metadata(&path).unwrap().modified().unwrap() > old_time);
}

#[test]
fn filename_match_is_literal_for_index_matches() {
    let dir = tempfile::tempdir().unwrap();
    git_command(dir.path())
        .arg("init")
        .arg("-q")
        .current_dir(dir.path())
        .status()
        .unwrap();
    std::fs::write(dir.path().join("project [1].psd"), b"payload").unwrap();
    std::fs::write(dir.path().join("project X.psd"), b"payload").unwrap();
    git_command(dir.path())
        .args(["add", "project [1].psd", "project X.psd"])
        .current_dir(dir.path())
        .status()
        .unwrap();

    let matches = matching_index_paths("project [1].psd", dir.path(), true).unwrap();

    assert_eq!(matches, vec!["project [1].psd"]);
}
