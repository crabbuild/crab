use super::*;
use crate::snapshot::NodeType;
use std::path::Path;
use std::process::Command;

// --- LocalHeadWatcher tests ---

#[test]
fn watcher_detects_head_change() {
    let dir = tempfile::tempdir().unwrap();
    let git_dir = dir.path().join(".git");
    std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();

    // Initial HEAD pointing to main.
    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(
        git_dir.join("refs/heads/main"),
        "1111111111111111111111111111111111111111\n",
    )
    .unwrap();

    let mut watcher = LocalHeadWatcher::new(git_dir.clone(), None);

    // First poll primes state, no change reported.
    assert!(!watcher.poll());
    assert_eq!(
        watcher.current_ref_name().as_deref(),
        Some("refs/heads/main")
    );
    assert_eq!(
        watcher.current_ref_oid().as_deref(),
        Some("1111111111111111111111111111111111111111")
    );

    // No change on second poll.
    assert!(!watcher.poll());

    // Switch to a different branch.
    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/feature\n").unwrap();
    std::fs::write(
        git_dir.join("refs/heads/feature"),
        "2222222222222222222222222222222222222222\n",
    )
    .unwrap();

    assert!(watcher.poll());
    assert_eq!(
        watcher.current_ref_name().as_deref(),
        Some("refs/heads/feature")
    );
    assert_eq!(
        watcher.current_ref_oid().as_deref(),
        Some("2222222222222222222222222222222222222222")
    );
}

#[test]
fn watcher_detects_branch_advance() {
    let dir = tempfile::tempdir().unwrap();
    let git_dir = dir.path().join(".git");
    std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();

    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(
        git_dir.join("refs/heads/main"),
        "1111111111111111111111111111111111111111\n",
    )
    .unwrap();

    let mut watcher = LocalHeadWatcher::new(git_dir.clone(), None);
    assert!(!watcher.poll()); // prime

    // Advance the branch.
    std::fs::write(
        git_dir.join("refs/heads/main"),
        "3333333333333333333333333333333333333333\n",
    )
    .unwrap();
    assert!(watcher.poll());
    assert_eq!(
        watcher.current_ref_oid().as_deref(),
        Some("3333333333333333333333333333333333333333")
    );
}

#[test]
fn watcher_handles_detached_head() {
    let dir = tempfile::tempdir().unwrap();
    let git_dir = dir.path().join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();

    // Detached HEAD (raw OID, no "ref:" prefix).
    std::fs::write(
        git_dir.join("HEAD"),
        "4444444444444444444444444444444444444444\n",
    )
    .unwrap();

    let mut watcher = LocalHeadWatcher::new(git_dir, None);
    assert!(!watcher.poll());
    assert!(watcher.current_ref_name().is_none());
}

#[test]
fn watcher_tracks_selected_branch_through_packing() {
    let dir = tempfile::tempdir().unwrap();
    let git_dir = dir.path();
    std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(git_dir.join("refs/heads/main"), "1".repeat(40)).unwrap();
    std::fs::write(git_dir.join("refs/heads/other"), "2".repeat(40)).unwrap();
    let mut watcher = LocalHeadWatcher::new(git_dir.to_owned(), Some("other".into()));
    assert!(!watcher.poll());
    std::fs::write(git_dir.join("refs/heads/main"), "3".repeat(40)).unwrap();
    assert!(
        !watcher.poll(),
        "unselected source HEAD must not change the mounted branch"
    );
    std::fs::write(
        git_dir.join("packed-refs"),
        format!("{} refs/heads/other\n", "4".repeat(40)),
    )
    .unwrap();
    std::fs::remove_file(git_dir.join("refs/heads/other")).unwrap();
    assert!(watcher.poll());
    assert_eq!(watcher.current_ref_oid(), Some("4".repeat(40)));
}

#[test]
fn watcher_tracks_linked_worktree_and_detached_head() {
    let dir = tempfile::tempdir().unwrap();
    let common = dir.path();
    let git_dir = common.join("worktrees/linked");
    std::fs::create_dir_all(&git_dir).unwrap();
    std::fs::create_dir_all(common.join("refs/heads")).unwrap();
    std::fs::write(git_dir.join("commondir"), "../..\n").unwrap();
    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/linked\n").unwrap();
    std::fs::write(common.join("refs/heads/linked"), "1".repeat(40)).unwrap();
    let mut watcher = LocalHeadWatcher::new(git_dir.clone(), None);
    assert!(!watcher.poll());
    std::fs::write(common.join("refs/heads/linked"), "2".repeat(40)).unwrap();
    assert!(watcher.poll());
    std::fs::write(git_dir.join("HEAD"), "3".repeat(40)).unwrap();
    assert!(watcher.poll());
    assert_eq!(watcher.current_ref_oid(), Some("3".repeat(40)));
}

// --- remote fetcher tests ---

#[test]
fn noop_remote_ref_fetcher_returns_no_ref() {
    let fetcher = NoopRemoteRefFetcher;

    let oid = fetcher.fetch_ref("refs/heads/main").unwrap();

    assert!(oid.is_none());
}

#[test]
fn git_remote_ref_fetcher_preserves_unpushed_local_branch() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let remote = dir.path().join("remote.git");
    let clone = dir.path().join("clone.git");

    std::fs::create_dir_all(&source).unwrap();
    git(&source, ["init", "-b", "main"]);
    git(&source, ["config", "user.email", "refresh-test@crab.local"]);
    git(&source, ["config", "user.name", "refresh test"]);
    std::fs::write(source.join("file.txt"), "base").unwrap();
    git(&source, ["add", "file.txt"]);
    git(&source, ["commit", "-m", "base"]);
    git_in(
        dir.path(),
        ["clone", "--bare", source.to_str().unwrap(), "remote.git"],
    );
    git_in(
        dir.path(),
        [
            "clone",
            "--bare",
            "--filter=blob:none",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git(&clone, ["config", "user.email", "refresh-test@crab.local"]);
    git(&clone, ["config", "user.name", "refresh test"]);

    let old_head = git_stdout(&clone, ["rev-parse", "refs/heads/main"]);
    let local_commit = git_stdout(
        &clone,
        [
            "commit-tree",
            "refs/heads/main^{tree}",
            "-p",
            &old_head,
            "-m",
            "local",
        ],
    );
    git(
        &clone,
        ["update-ref", "refs/heads/main", &local_commit, &old_head],
    );
    std::fs::write(source.join("file.txt"), "updated").unwrap();
    git(&source, ["add", "file.txt"]);
    git(&source, ["commit", "-m", "update"]);
    git(&source, ["push", remote.to_str().unwrap(), "main"]);
    let new_head = git_stdout(&source, ["rev-parse", "HEAD"]);
    assert_ne!(old_head, new_head);

    let fetcher = GitRemoteRefFetcher::with_remote(clone.clone(), "origin");
    let fetched = fetcher.fetch_ref("main").unwrap().unwrap();

    assert_eq!(
        (&fetched.object_oid, &fetched.commit_oid),
        (&new_head, &new_head)
    );
    assert_eq!(
        git_stdout(&clone, ["rev-parse", "refs/heads/main"]),
        local_commit
    );
    assert_eq!(
        git_stdout(&clone, ["rev-parse", "refs/remotes/origin/main"]),
        new_head
    );
}

#[test]
fn git_remote_ref_fetcher_returns_none_for_missing_ref() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let remote = dir.path().join("remote.git");
    let clone = dir.path().join("clone.git");

    std::fs::create_dir_all(&source).unwrap();
    git(&source, ["init", "-b", "main"]);
    git(&source, ["config", "user.email", "refresh-test@crab.local"]);
    git(&source, ["config", "user.name", "refresh test"]);
    std::fs::write(source.join("file.txt"), "base").unwrap();
    git(&source, ["add", "file.txt"]);
    git(&source, ["commit", "-m", "base"]);
    git_in(
        dir.path(),
        ["clone", "--bare", source.to_str().unwrap(), "remote.git"],
    );
    git_in(
        dir.path(),
        [
            "clone",
            "--bare",
            "--filter=blob:none",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );

    let fetcher = GitRemoteRefFetcher::with_remote(clone, "origin");
    let missing = fetcher.fetch_ref("missing").unwrap();

    assert!(missing.is_none());
}

#[test]
fn commit_time_from_oid_reads_commit_timestamp() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");

    std::fs::create_dir_all(&source).unwrap();
    git(&source, ["init", "-b", "main"]);
    git(&source, ["config", "user.email", "refresh-test@crab.local"]);
    git(&source, ["config", "user.name", "refresh test"]);
    std::fs::write(source.join("file.txt"), "base").unwrap();
    git(&source, ["add", "file.txt"]);
    git(&source, ["commit", "-m", "base"]);
    let head = git_stdout(&source, ["rev-parse", "HEAD"]);
    let expected = git_stdout(&source, ["log", "-1", "--format=%ct", "HEAD"])
        .parse::<i64>()
        .unwrap();

    assert_eq!(
        commit_time_from_oid(&source.join(".git"), &head),
        Some(expected)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn refresh_service_remote_poll_fetches_and_swaps_generation() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let remote = dir.path().join("remote.git");
    let clone = dir.path().join("clone.git");
    let snapshot_path = dir.path().join("snapshot.sqlite");
    let overlay_db = dir.path().join("overlay.sqlite");
    let overlay_upper = dir.path().join("upper");

    std::fs::create_dir_all(&source).unwrap();
    git(&source, ["init", "-b", "main"]);
    git(&source, ["config", "user.email", "refresh-test@crab.local"]);
    git(&source, ["config", "user.name", "refresh test"]);
    std::fs::write(source.join("file.txt"), "base").unwrap();
    git(&source, ["add", "file.txt"]);
    git(&source, ["commit", "-m", "base"]);
    git_in(
        dir.path(),
        ["clone", "--bare", source.to_str().unwrap(), "remote.git"],
    );
    git_in(
        dir.path(),
        [
            "clone",
            "--bare",
            "--filter=blob:none",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git(&clone, ["config", "user.email", "refresh-test@crab.local"]);
    git(&clone, ["config", "user.name", "refresh test"]);

    let old_head = git_stdout(&clone, ["rev-parse", "refs/heads/main"]);
    let snapshot = Arc::new(SnapshotStore::open_or_create(&snapshot_path).unwrap());
    let old_nodes = crate::snapshot::build_snapshot(&clone, &old_head).unwrap();
    snapshot
        .publish_generation(&old_head, "refs/heads/main", &old_nodes)
        .unwrap();
    let old_gen = snapshot.current_generation().unwrap().unwrap();
    let overlay = Arc::new(OverlayStore::open(&overlay_db, &overlay_upper).unwrap());
    let resolver = Arc::new(
        crate::resolver::FuseResolver::new(
            Arc::clone(&snapshot),
            Some(Arc::clone(&overlay) as Arc<dyn OverlayLookup>),
            old_gen,
            commit_time_from_oid(&clone, &old_head).unwrap_or(0),
            None,
            Some("refs/heads/main".into()),
        )
        .unwrap(),
    );

    std::fs::write(source.join("file.txt"), "updated").unwrap();
    git(&source, ["add", "file.txt"]);
    git(&source, ["commit", "-m", "update"]);
    git(&source, ["push", remote.to_str().unwrap(), "main"]);
    let new_head = git_stdout(&source, ["rev-parse", "HEAD"]);
    assert_ne!(old_head, new_head);

    let hydration = crate::pipeline::create_hydration(
        Arc::new(crate::ChunkCache::open(dir.path().join("chunks"), None).unwrap()),
        Arc::new(crate::verified_set::VerifiedSet::default()),
        CancellationToken::new(),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let engine = Arc::new(crate::engine::VfsEngine::new(
        Arc::clone(&resolver),
        None,
        Arc::clone(&hydration),
        None,
        Some(Arc::clone(&snapshot)),
    ));
    let output = PipelineOutput {
        resolver: Arc::clone(&resolver),
        engine,
        hydration,
        snapshot: Arc::clone(&snapshot),
        overlay: Some(Arc::clone(&overlay)),
        head_oid: old_head.clone(),
        head_ref: "refs/heads/main".into(),
        generation: old_gen,
        read_context: None,
    };
    let selection = PipelineConfig {
        source: remote.display().to_string(),
        git_dir: clone.clone(),
        git_metadata: crate::pipeline::GitMetadataOwnership::Mount,
        ref_name: Some("refs/heads/main".into()),
        read_only: false,
        cache_dir: dir.path().join("cache"),
        cancel_token: CancellationToken::new(),
    };
    let service = RefreshService::new(
        &output,
        &dir.path().join("mount"),
        Arc::clone(&overlay),
        Arc::new(GitRemoteRefFetcher::new(clone.clone())),
        RefreshConfig {
            git_dir: clone.clone(),
            ..RefreshConfig::default()
        },
        selection,
        CancellationToken::new(),
    );
    let watcher = LocalHeadWatcher::new(clone.clone(), None);

    let obsolete = resolver.capture_view();
    service.poll_remote(&watcher).await;
    service
        .refresh_to_oid(&old_head, "refs/heads/main", obsolete)
        .await
        .unwrap();

    assert_eq!(
        snapshot.head_oid().unwrap().as_deref(),
        Some(new_head.as_str())
    );
    assert_eq!(resolver.generation(), old_gen + 1);
    assert_eq!(
        resolver.commit_time(),
        commit_time_from_oid(&clone, &new_head).unwrap()
    );
    assert_eq!(
        git_stdout(&clone, ["rev-parse", "refs/heads/main"]),
        new_head
    );

    let local_commit = git_stdout(
        &clone,
        [
            "commit-tree",
            "refs/heads/main^{tree}",
            "-p",
            &new_head,
            "-m",
            "local daemon commit",
        ],
    );
    git(
        &clone,
        ["update-ref", "refs/heads/main", &local_commit, &new_head],
    );
    service
        .refresh_to_oid(&local_commit, "refs/heads/main", resolver.capture_view())
        .await
        .unwrap();

    service.poll_remote(&watcher).await;

    assert_eq!(
        snapshot.head_oid().unwrap().as_deref(),
        Some(local_commit.as_str())
    );
    assert_eq!(
        git_stdout(&clone, ["rev-parse", "refs/heads/main"]),
        local_commit
    );
}

// --- diff_generations tests ---

fn make_file_node(path: &str, size: u64) -> BaseNode {
    BaseNode {
        path: path.to_owned(),
        node_type: NodeType::File,
        mode: 0o100_644,
        object_oid: Some("abcd1234".to_owned()),
        pointer: None,
        size,
    }
}

fn temp_snapshot() -> (tempfile::TempDir, SnapshotStore) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("snapshot.sqlite");
    let store = SnapshotStore::open_or_create(&db_path).unwrap();
    (dir, store)
}

fn git<I, S>(repo: &Path, args: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let _git_env = crate::test_support::GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_in<I, S>(cwd: &Path, args: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let _git_env = crate::test_support::GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_stdout<I, S>(repo: &Path, args: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let _git_env = crate::test_support::GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn diff_detects_added_file() {
    let (_dir, store) = temp_snapshot();

    let gen1_nodes = vec![make_file_node("a.txt", 100)];
    store
        .publish_generation("oid1", "refs/heads/main", &gen1_nodes)
        .unwrap();

    let gen2_nodes = vec![make_file_node("a.txt", 100), make_file_node("b.txt", 200)];
    store
        .publish_generation("oid2", "refs/heads/main", &gen2_nodes)
        .unwrap();

    let changed = diff_generations(&store, 1, 2).unwrap();
    assert!(changed.contains("b.txt"));
    assert!(!changed.contains("a.txt"));
}

#[test]
fn diff_detects_removed_file() {
    let (_dir, store) = temp_snapshot();

    let gen1_nodes = vec![make_file_node("a.txt", 100), make_file_node("b.txt", 200)];
    store
        .publish_generation("oid1", "refs/heads/main", &gen1_nodes)
        .unwrap();

    let gen2_nodes = vec![make_file_node("a.txt", 100)];
    store
        .publish_generation("oid2", "refs/heads/main", &gen2_nodes)
        .unwrap();

    let changed = diff_generations(&store, 1, 2).unwrap();
    assert!(changed.contains("b.txt"));
    assert!(!changed.contains("a.txt"));
}

#[test]
fn diff_detects_modified_file() {
    let (_dir, store) = temp_snapshot();

    let gen1_nodes = vec![make_file_node("a.txt", 100)];
    store
        .publish_generation("oid1", "refs/heads/main", &gen1_nodes)
        .unwrap();

    let mut modified = make_file_node("a.txt", 200);
    modified.object_oid = Some("different_oid".to_owned());
    let gen2_nodes = vec![modified];
    store
        .publish_generation("oid2", "refs/heads/main", &gen2_nodes)
        .unwrap();

    let changed = diff_generations(&store, 1, 2).unwrap();
    assert!(changed.contains("a.txt"));
}

#[test]
fn diff_empty_when_identical() {
    let (_dir, store) = temp_snapshot();

    let nodes = vec![make_file_node("a.txt", 100)];
    store
        .publish_generation("oid1", "refs/heads/main", &nodes)
        .unwrap();
    store
        .publish_generation("oid2", "refs/heads/main", &nodes)
        .unwrap();

    let changed = diff_generations(&store, 1, 2).unwrap();
    assert!(changed.is_empty());
}

// --- conflict detection tests ---

#[test]
fn conflict_detection_finds_overlapping_changes() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("overlay.db");
    let upper_dir = dir.path().join("upper");
    let overlay = Arc::new(OverlayStore::open(&db_path, &upper_dir).unwrap());

    // Create an overlay entry for "a.txt".
    use crate::engine::OverlayWriter;
    overlay.create_file("a.txt", 0o100_644).unwrap();

    let mut changed = HashSet::new();
    changed.insert("a.txt".to_owned());
    changed.insert("b.txt".to_owned());

    let conflicts = detect_conflicts(&changed, &overlay);
    assert_eq!(conflicts.len(), 1);
    assert!(conflicts.contains(&"a.txt".to_owned()));
}

#[test]
fn conflict_detection_ignores_deleted_overlay() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("overlay.db");
    let upper_dir = dir.path().join("upper");
    let overlay = Arc::new(OverlayStore::open(&db_path, &upper_dir).unwrap());

    use crate::engine::OverlayWriter;
    overlay.create_file("a.txt", 0o100_644).unwrap();
    overlay.remove("a.txt").unwrap();

    let mut changed = HashSet::new();
    changed.insert("a.txt".to_owned());

    let conflicts = detect_conflicts(&changed, &overlay);
    assert!(conflicts.is_empty());
}

// --- BackoffState tests ---

#[test]
fn backoff_doubles_on_failure() {
    let base = Duration::from_secs(30);
    let max = Duration::from_mins(10);
    let mut backoff = BackoffState::new(base, max);

    assert_eq!(backoff.current_interval, base);

    backoff.on_failure("network error");
    assert_eq!(backoff.current_interval, Duration::from_mins(1));
    assert_eq!(backoff.last_fetch_result.as_deref(), Some("network error"));

    backoff.on_failure("timeout");
    assert_eq!(backoff.current_interval, Duration::from_mins(2));
}

#[test]
fn backoff_caps_at_max() {
    let base = Duration::from_secs(30);
    let max = Duration::from_mins(10);
    let mut backoff = BackoffState::new(base, max);

    // Drive past the cap.
    for _ in 0..20 {
        backoff.on_failure("err");
    }
    assert_eq!(backoff.current_interval, max);
}

#[test]
fn backoff_resets_on_success() {
    let base = Duration::from_secs(30);
    let max = Duration::from_mins(10);
    let mut backoff = BackoffState::new(base, max);

    backoff.on_failure("err");
    backoff.on_failure("err");
    assert!(backoff.current_interval > base);

    backoff.on_success();
    assert_eq!(backoff.current_interval, base);
    assert_eq!(backoff.last_fetch_result.as_deref(), Some("ok"));
}

#[test]
fn backoff_independent_per_instance() {
    let base = Duration::from_secs(30);
    let max = Duration::from_mins(10);
    let mut a = BackoffState::new(base, max);
    let mut b = BackoffState::new(base, max);

    a.on_failure("err");
    assert_eq!(a.current_interval, Duration::from_mins(1));
    assert_eq!(b.current_interval, base);

    b.on_success();
    assert_eq!(b.current_interval, base);
    assert_eq!(a.current_interval, Duration::from_mins(1));
}

// --- redact_url tests ---

#[test]
fn redact_url_strips_user_pass() {
    let url = "https://user:pass@github.com/org/repo.git";
    let redacted = redact_url(url);
    assert!(redacted.contains("***"));
    assert!(!redacted.contains("user"));
    assert!(!redacted.contains("pass"));
    assert!(redacted.contains("github.com"));
    assert!(redacted.contains("/org/repo.git"));
    assert!(redacted.starts_with("https://"));
}

#[test]
fn redact_url_strips_token() {
    let url = "https://ghp_secret_token@github.com/org/repo.git";
    let redacted = redact_url(url);
    assert!(!redacted.contains("ghp_secret_token"));
    assert!(redacted.contains("***"));
    assert!(redacted.contains("github.com"));
}

#[test]
fn redact_url_preserves_no_creds() {
    let url = "https://github.com/org/repo.git";
    let redacted = redact_url(url);
    assert_eq!(redacted, "https://github.com/org/repo.git");
}

#[test]
fn redact_url_handles_malformed() {
    let url = "not-a-url";
    let redacted = redact_url(url);
    assert_eq!(redacted, "not-a-url");
}

#[test]
fn redact_url_preserves_path_and_scheme() {
    let url = "https://token@host.example.com:8443/deep/path/repo.git";
    let redacted = redact_url(url);
    assert!(redacted.contains("host.example.com"));
    assert!(redacted.contains("/deep/path/repo.git"));
    assert!(redacted.starts_with("https://"));
}
