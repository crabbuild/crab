use super::*;

#[test]
fn load_missing_file_returns_default() {
    let dir = tempfile::tempdir().unwrap();
    let state = PushState::load(dir.path());
    assert!(state.destinations.is_empty());
}

#[test]
fn load_corrupt_json_returns_default() {
    let dir = tempfile::tempdir().unwrap();
    let crab_dir = dir.path().join(".crab");
    std::fs::create_dir_all(&crab_dir).unwrap();
    std::fs::write(crab_dir.join("push-state"), b"not json{{{").unwrap();

    let state = PushState::load(dir.path());
    assert!(state.destinations.is_empty());
}

#[test]
fn save_load_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = PushState::default();
    state.set("crab://bucket/repo", "refs/heads/main", "abc123");
    state.set("crab://bucket/repo", "refs/heads/feature", "def456");
    state.set("crab://bucket/upstream", "refs/heads/main", "789012");

    state.save(dir.path()).unwrap();

    let loaded = PushState::load(dir.path());
    assert_eq!(
        loaded.last_pushed("crab://bucket/repo", "refs/heads/main"),
        Some("abc123")
    );
    assert_eq!(
        loaded.last_pushed("crab://bucket/repo", "refs/heads/feature"),
        Some("def456")
    );
    assert_eq!(
        loaded.last_pushed("crab://bucket/upstream", "refs/heads/main"),
        Some("789012")
    );
}

#[test]
fn last_pushed_unknown_remote_returns_none() {
    let state = PushState::default();
    assert_eq!(
        state.last_pushed("crab://bucket/repo", "refs/heads/main"),
        None
    );
}

#[test]
fn last_pushed_unknown_ref_returns_none() {
    let mut state = PushState::default();
    state.set("crab://bucket/repo", "refs/heads/main", "abc123");
    assert_eq!(
        state.last_pushed("crab://bucket/repo", "refs/heads/other"),
        None
    );
}

#[test]
fn set_overwrites_existing_entry() {
    let mut state = PushState::default();
    state.set("crab://bucket/repo", "refs/heads/main", "abc123");
    state.set("crab://bucket/repo", "refs/heads/main", "def456");
    assert_eq!(
        state.last_pushed("crab://bucket/repo", "refs/heads/main"),
        Some("def456")
    );
}

#[test]
fn retargeted_remote_url_has_independent_push_boundary() {
    let mut state = PushState::default();
    state.set("crab://bucket/old", "refs/heads/main", "abc123");

    assert_eq!(
        state.last_pushed("crab://bucket/new", "refs/heads/main"),
        None
    );
}

#[test]
fn legacy_alias_keyed_state_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let crab_dir = dir.path().join(".crab");
    std::fs::create_dir_all(&crab_dir).unwrap();
    std::fs::write(
        crab_dir.join("push-state"),
        br#"{"remotes":{"origin":{"refs/heads/main":"abc123"}}}"#,
    )
    .unwrap();

    let state = PushState::load(dir.path());
    assert!(state.destinations.is_empty());
}

#[test]
fn remove_deletes_entry_and_looks_unfetched() {
    let mut state = PushState::default();
    state.set("crab://bucket/repo", "refs/heads/main", "abc123");
    state.set("crab://bucket/repo", "refs/heads/feature", "def456");

    state.remove("crab://bucket/repo", "refs/heads/main");
    assert_eq!(
        state.last_pushed("crab://bucket/repo", "refs/heads/main"),
        None
    );
    assert_eq!(
        state.last_pushed("crab://bucket/repo", "refs/heads/feature"),
        Some("def456")
    );
}

#[test]
fn remove_missing_entry_is_noop() {
    let mut state = PushState::default();
    // Removing from an empty state must not panic or error.
    state.remove("crab://bucket/repo", "refs/heads/never-existed");
    assert!(state.destinations.is_empty());
}

#[test]
fn remove_last_ref_drops_empty_remote() {
    let mut state = PushState::default();
    state.set("crab://bucket/repo", "refs/heads/main", "abc123");
    state.remove("crab://bucket/repo", "refs/heads/main");
    // Removing the only ref for a remote cleans up the remote entry
    // too so the on-disk file doesn't accumulate stale keys.
    assert!(state.destinations.is_empty());
}

#[test]
fn save_creates_parent_directory() {
    let dir = tempfile::tempdir().unwrap();
    // .crab/ doesn't exist yet — save should create it.
    let state = PushState::default();
    state.save(dir.path()).unwrap();

    let loaded = PushState::load(dir.path());
    assert!(loaded.destinations.is_empty());
}

#[test]
fn atomic_save_no_temp_file_left_behind() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = PushState::default();
    state.set("crab://bucket/repo", "refs/heads/main", "abc123");
    state.save(dir.path()).unwrap();

    let crab_dir = dir.path().join(".crab");
    let entries: Vec<_> = std::fs::read_dir(&crab_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    // Only the push-state file should exist — no temp files.
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].file_name(), "push-state");
}
