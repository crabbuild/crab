#[test]
fn timestamp_serialization_rejects_unrepresentable_dates() {
    let epoch = std::time::SystemTime::UNIX_EPOCH;
    for time in [
        epoch - std::time::Duration::from_millis(1),
        epoch + std::time::Duration::from_hours(70_389_528),
    ] {
        assert!(
            super::serialize_system_time_opt(&Some(time), serde_json::value::Serializer,).is_err()
        );
    }
}

use super::*;

fn temp_registry() -> (tempfile::TempDir, Registry) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("config/repos.sqlite");
    let registry = Registry::open(&db_path).unwrap();
    (dir, registry)
}

fn sample_config(name: &str) -> RepoConfig {
    RepoConfig {
        name: name.to_owned(),
        remote: format!("https://example.com/{name}.git"),
        remote_redacted: format!("https://example.com/{name}.git"),
        branch: "main".to_owned(),
        mount_root: "/tmp/mounts".to_owned(),
        refresh_interval_secs: 30,
        enabled: true,
        read_only: false,
        backend: DaemonMountBackend::Fuse,
    }
}

#[tokio::test]
async fn teardown_joins_owned_background_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let service = DaemonService::new(dir.path().to_owned(), CancellationToken::new()).unwrap();
    let ownership = Arc::new(());
    let spawn = || {
        let guard = Arc::clone(&ownership);
        tokio::spawn(async move {
            std::future::pending::<()>().await;
            drop(guard);
        })
    };
    let hydration = crate::pipeline::create_hydration(
        Arc::clone(&service.cache),
        Arc::new(VerifiedSet::default()),
        CancellationToken::new(),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    hydration.spawn_workers();
    let hydration_observer = Arc::downgrade(&hydration);
    let snapshot =
        Arc::new(SnapshotStore::open_or_create(&dir.path().join("snapshot.sqlite")).unwrap());
    let resolver = Arc::new(FuseResolver::new(snapshot, None, 0, 0, None, None).unwrap());
    let engine = Arc::new(VfsEngine::new(resolver, None, hydration, None, None));
    let repo_cancel = CancellationToken::new();
    let refresh_cancel = repo_cancel.clone();
    let refresh_guard = Arc::clone(&ownership);
    let refresh = tokio::spawn(async move {
        refresh_cancel.cancelled().await;
        drop(refresh_guard);
    });
    let mut runtime = RepoRuntime {
        config: sample_config("teardown"),
        state: RepoRuntimeState::Initializing,
        head_oid: None,
        snapshot: None,
        overlay: None,
        engine: Some(engine),
        resolver: None,
        mount_session: None,
        watcher_handle: Some(spawn()),
        refresh_handle: Some(refresh),
        repo_cancel,
        paths: None,
        cache_lock: None,
    };
    service.teardown_runtime(&mut runtime).await.unwrap();
    assert_eq!(Arc::strong_count(&ownership), 1);
    assert!(hydration_observer.upgrade().is_none());
}

#[test]
fn tracked_branch_ref_accepts_branch_names_and_full_refs() {
    assert_eq!(tracked_branch_ref("main"), "refs/heads/main");
    assert_eq!(tracked_branch_ref("refs/heads/main"), "refs/heads/main");
}

#[test]
fn registry_add_and_get() {
    let (_dir, registry) = temp_registry();
    let config = sample_config("model-repo");

    registry.add_repo(&config).unwrap();

    let got = registry.get_repo("model-repo").unwrap().unwrap();
    assert_eq!(got.name, "model-repo");
    assert_eq!(got.branch, "main");
    assert_eq!(got.refresh_interval_secs, 30);
    assert_eq!(got.backend, DaemonMountBackend::Fuse);
}

#[test]
fn registry_round_trips_nfs_backend() {
    let (_dir, registry) = temp_registry();
    let mut config = sample_config("nfs-repo");
    config.backend = DaemonMountBackend::Nfs;

    registry.add_repo(&config).unwrap();

    let got = registry.get_repo("nfs-repo").unwrap().unwrap();
    assert_eq!(got.backend, DaemonMountBackend::Nfs);
}

#[cfg(feature = "nfs")]
#[test]
fn daemon_nfs_control_endpoint_is_private_and_removable() {
    let dir = tempfile::tempdir().unwrap();
    let paths = sample_config("nfs-repo").computed_paths(dir.path());
    std::fs::create_dir_all(&paths.repo_dir).unwrap();

    persist_nfs_control_endpoint(&paths, Some("tcp:127.0.0.1:49152?token=private-token")).unwrap();

    assert_eq!(
        read_nfs_control_endpoint(&paths).unwrap().as_deref(),
        Some("tcp:127.0.0.1:49152?token=private-token")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&paths.control_endpoint_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    remove_nfs_control_endpoint(&paths);
    assert_eq!(read_nfs_control_endpoint(&paths).unwrap(), None);
}

#[test]
fn registry_add_is_upsert() {
    let (_dir, registry) = temp_registry();
    let mut config = sample_config("repo-a");
    registry.add_repo(&config).unwrap();

    config.branch = "develop".to_owned();
    registry.add_repo(&config).unwrap();

    let got = registry.get_repo("repo-a").unwrap().unwrap();
    assert_eq!(got.branch, "develop");

    // Should still be one entry.
    let all = registry.list_repos().unwrap();
    assert_eq!(all.len(), 1);
}

#[test]
fn registry_remove() {
    let (_dir, registry) = temp_registry();
    registry.add_repo(&sample_config("repo-a")).unwrap();
    registry.add_repo(&sample_config("repo-b")).unwrap();

    let removed = registry.remove_repo("repo-a").unwrap();
    assert!(removed);

    assert!(registry.get_repo("repo-a").unwrap().is_none());
    assert!(registry.get_repo("repo-b").unwrap().is_some());
}

#[test]
fn registry_remove_nonexistent() {
    let (_dir, registry) = temp_registry();
    let removed = registry.remove_repo("ghost").unwrap();
    assert!(!removed);
}

#[test]
fn registry_list_repos_sorted() {
    let (_dir, registry) = temp_registry();
    registry.add_repo(&sample_config("charlie")).unwrap();
    registry.add_repo(&sample_config("alpha")).unwrap();
    registry.add_repo(&sample_config("bravo")).unwrap();

    let repos = registry.list_repos().unwrap();
    let names: Vec<&str> = repos.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["alpha", "bravo", "charlie"]);
}

#[test]
fn registry_set_refresh_interval() {
    let (_dir, registry) = temp_registry();
    registry.add_repo(&sample_config("repo-a")).unwrap();

    let updated = registry.set_refresh_interval("repo-a", 60).unwrap();
    assert!(updated);

    let got = registry.get_repo("repo-a").unwrap().unwrap();
    assert_eq!(got.refresh_interval_secs, 60);
}

#[test]
fn registry_set_refresh_nonexistent() {
    let (_dir, registry) = temp_registry();
    let updated = registry.set_refresh_interval("ghost", 60).unwrap();
    assert!(!updated);
}

#[test]
fn registry_get_nonexistent() {
    let (_dir, registry) = temp_registry();
    assert!(registry.get_repo("nope").unwrap().is_none());
}

#[tokio::test]
async fn daemon_service_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let daemon = DaemonService::new(dir.path().to_path_buf(), cancel.clone()).unwrap();

    // Start with no repos — should succeed.
    daemon.start().await.unwrap();

    // Add a repo.
    daemon.add_repo(&sample_config("test-repo")).await.unwrap();

    // List should show the repo.
    let statuses = daemon.list_repos().await.unwrap();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].name, "test-repo");

    // Status for the repo.
    let status = daemon.repo_status("test-repo").await.unwrap();
    assert_eq!(status.name, "test-repo");

    // Remove the repo.
    daemon.remove_repo("test-repo").await.unwrap();
    let statuses = daemon.list_repos().await.unwrap();
    assert!(statuses.is_empty());

    // Stop.
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn daemon_startup_preserves_unavailable_cache_and_keeps_registry_usable() {
    let dir = tempfile::tempdir().unwrap();
    let cache_path = dir.path().join("cache");
    std::fs::write(&cache_path, b"retain cache sentinel").unwrap();

    for _ in 0..2 {
        let daemon =
            DaemonService::new(dir.path().to_path_buf(), CancellationToken::new()).unwrap();
        daemon.start().await.unwrap();
        assert!(daemon.list_repos().await.unwrap().is_empty());
        daemon.stop().await.unwrap();
    }
    assert_eq!(
        std::fs::read(&cache_path).unwrap(),
        b"retain cache sentinel"
    );
    assert!(dir.path().join("config/repos.sqlite").is_file());
}

#[tokio::test]
async fn daemon_remove_nonexistent_repo() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let daemon = DaemonService::new(dir.path().to_path_buf(), cancel).unwrap();

    let err = daemon.remove_repo("ghost").await.unwrap_err();
    assert!(matches!(err, CrabError::NotFound { .. }));
}

#[tokio::test]
async fn daemon_set_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let daemon = DaemonService::new(dir.path().to_path_buf(), cancel).unwrap();

    daemon.add_repo(&sample_config("repo-a")).await.unwrap();
    daemon.set_refresh_interval("repo-a", 120).unwrap();

    let status = daemon.repo_status("repo-a").await.unwrap();
    assert_eq!(status.refresh_interval_secs, 120);
}

#[tokio::test(flavor = "multi_thread")]
async fn backend_setup_failure_does_not_start_daemon_hydration_workers() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = DaemonService::new(dir.path().join("daemon"), CancellationToken::new()).unwrap();
    let mut config = sample_config("setup-failure");
    config.remote = dir.path().join("source").to_string_lossy().into_owned();
    config.read_only = true;
    config.mount_root = dir.path().join("mounts").to_string_lossy().into_owned();
    let paths = config.computed_paths(&daemon.root);
    std::fs::create_dir_all(&paths.git_dir).unwrap();
    git(&paths.git_dir, ["init", "--bare", "-b", "main"]);
    let tree = git_stdout(&paths.git_dir, ["mktree"]);
    let commit = git_stdout(
        &paths.git_dir,
        [
            "-c",
            "user.name=VFS test",
            "-c",
            "user.email=vfs@example.invalid",
            "commit-tree",
            tree.trim(),
            "-m",
            "empty fixture",
        ],
    );
    git(
        &paths.git_dir,
        ["update-ref", "refs/heads/main", commit.trim()],
    );
    // Cached startup now fetches before hydration; provide the real origin
    // that a prepared daemon clone owns, rather than an unconfigured bare ODB.
    git_in(
        dir.path(),
        [
            "clone",
            "--bare",
            paths.git_dir.to_str().unwrap(),
            &config.remote,
        ],
    );
    git(&paths.git_dir, ["remote", "add", "origin", &config.remote]);
    // The removed blob-cache directory is no longer a setup dependency.
    // Fail backend preparation after engine creation but before mounting.
    std::fs::create_dir_all(paths.mount_path.parent().unwrap()).unwrap();
    std::fs::write(&paths.mount_path, b"not a directory").unwrap();
    let owners = Arc::strong_count(&daemon.cache);

    let result = daemon
        .execute_mount_pipeline(&config, &paths, &CancellationToken::new())
        .await;
    assert!(matches!(result, Err(CrabError::Io(_))));
    assert_eq!(
        Arc::strong_count(&daemon.cache),
        owners,
        "failed setup retained a worker-owned cache"
    );
}

#[tokio::test]
async fn force_fetch_updates_daemon_clone_and_preserves_unpublished_commits() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let remote = dir.path().join("remote.git");
    let daemon_root = dir.path().join("daemon");
    let mount_root = dir.path().join("mounts");

    std::fs::create_dir_all(&source).unwrap();
    git(&source, ["init", "-b", "main"]);
    git(&source, ["config", "user.email", "daemon-test@crab.local"]);
    git(&source, ["config", "user.name", "daemon test"]);
    std::fs::write(source.join("file.txt"), "base").unwrap();
    git(&source, ["add", "file.txt"]);
    git(&source, ["commit", "-m", "base"]);
    git_in(
        dir.path(),
        ["clone", "--bare", source.to_str().unwrap(), "remote.git"],
    );

    let cancel = CancellationToken::new();
    let daemon = DaemonService::new(daemon_root.clone(), cancel).unwrap();
    let mut config = sample_config("repo-a");
    config.remote = remote.to_string_lossy().to_string();
    config.remote_redacted = config.remote.clone();
    config.mount_root = mount_root.to_string_lossy().to_string();
    daemon.registry().add_repo(&config).unwrap();

    let paths = config.computed_paths(&daemon_root);
    std::fs::create_dir_all(&paths.repo_dir).unwrap();
    git_in(
        dir.path(),
        [
            "clone",
            "--bare",
            remote.to_str().unwrap(),
            paths.git_dir.to_str().unwrap(),
        ],
    );

    std::fs::write(source.join("file.txt"), "updated").unwrap();
    git(&source, ["add", "file.txt"]);
    git(&source, ["commit", "-m", "update"]);
    git(&source, ["push", remote.to_str().unwrap(), "main"]);

    daemon.force_fetch("repo-a").await.unwrap();

    assert_eq!(
        git_stdout(&paths.git_dir, ["rev-parse", "refs/heads/main"]),
        git_stdout(&source, ["rev-parse", "HEAD"])
    );
    git(
        &paths.git_dir,
        ["config", "user.email", "daemon-test@crab.local"],
    );
    git(&paths.git_dir, ["config", "user.name", "daemon test"]);
    let local_oid = git_stdout(
        &paths.git_dir,
        [
            "commit-tree",
            "main^{tree}",
            "-p",
            "main",
            "-m",
            "unpublished",
        ],
    );
    git(
        &paths.git_dir,
        ["update-ref", "refs/heads/main", &local_oid],
    );
    for diverged in [false, true] {
        if diverged {
            std::fs::write(source.join("file.txt"), "remote advanced again").unwrap();
            git(&source, ["commit", "-am", "remote advance"]);
            git(&source, ["push", remote.to_str().unwrap(), "main"]);
        }
        daemon.force_fetch("repo-a").await.unwrap();
        assert_eq!(git_stdout(&paths.git_dir, ["rev-parse", "main"]), local_oid);
    }
    assert!(paths.git_dir.join("FETCH_HEAD").exists());
    assert!(!mount_root.join("repo-a/.git").exists());
}

// --- Registry schema migration tests ---

#[test]
fn registry_migration_adds_new_columns() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("config/repos.sqlite");

    // Create a legacy registry without the new columns.
    {
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE repos (
                    name TEXT PRIMARY KEY,
                    remote TEXT NOT NULL,
                    branch TEXT NOT NULL,
                    mount_root TEXT NOT NULL,
                    refresh_interval_secs INTEGER NOT NULL DEFAULT 30
                )",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO repos(name, remote, branch, mount_root) VALUES('old-repo', 'https://example.com/old.git', 'main', '/mnt')",
            [],
        )
        .unwrap();
    }

    // Open with migration.
    let registry = Registry::open(&db_path).unwrap();
    let repo = registry.get_repo("old-repo").unwrap().unwrap();
    assert!(repo.enabled);
    assert!(!repo.read_only);
    assert_eq!(repo.remote_redacted, "");
    assert_eq!(repo.backend, DaemonMountBackend::Fuse);
}

#[test]
fn registry_enable_disable() {
    let (_dir, registry) = temp_registry();
    registry.add_repo(&sample_config("repo-a")).unwrap();

    // Starts enabled.
    let repo = registry.get_repo("repo-a").unwrap().unwrap();
    assert!(repo.enabled);

    // Disable.
    let ok = registry.disable_repo("repo-a").unwrap();
    assert!(ok);
    let repo = registry.get_repo("repo-a").unwrap().unwrap();
    assert!(!repo.enabled);

    // Enable.
    let ok = registry.enable_repo("repo-a").unwrap();
    assert!(ok);
    let repo = registry.get_repo("repo-a").unwrap().unwrap();
    assert!(repo.enabled);
}

#[test]
fn registry_enable_nonexistent() {
    let (_dir, registry) = temp_registry();
    let ok = registry.enable_repo("ghost").unwrap();
    assert!(!ok);
}

#[test]
fn registry_read_only_flag() {
    let (_dir, registry) = temp_registry();
    let mut config = sample_config("repo-a");
    config.read_only = true;
    registry.add_repo(&config).unwrap();

    let repo = registry.get_repo("repo-a").unwrap().unwrap();
    assert!(repo.read_only);

    registry.set_read_only("repo-a", false).unwrap();
    let repo = registry.get_repo("repo-a").unwrap().unwrap();
    assert!(!repo.read_only);
}

#[test]
fn registry_stores_redacted_url() {
    let (_dir, registry) = temp_registry();
    let mut config = sample_config("repo-a");
    config.remote = "https://token@github.com/org/repo.git".to_owned();
    registry.add_repo(&config).unwrap();

    let repo = registry.get_repo("repo-a").unwrap().unwrap();
    assert!(!repo.remote_redacted.contains("token"));
    assert!(repo.remote_redacted.contains("***"));
    assert!(repo.remote_redacted.contains("github.com"));
}

// --- MountFailure tests ---

#[test]
fn mount_failure_backoff_doubles() {
    let mut failure = MountFailure::new();
    assert_eq!(failure.backoff, MountFailure::INITIAL_BACKOFF);

    failure.record_failure();
    assert_eq!(failure.backoff, Duration::from_mins(1));

    failure.record_failure();
    assert_eq!(failure.backoff, Duration::from_mins(2));
}

#[test]
fn mount_failure_backoff_caps_at_max() {
    let mut failure = MountFailure::new();
    for _ in 0..20 {
        failure.record_failure();
    }
    assert_eq!(failure.backoff, MountFailure::MAX_BACKOFF);
}

#[test]
fn mount_failure_can_retry_after_elapsed() {
    let mut failure = MountFailure::new();
    // Set backoff to zero for testing.
    failure.backoff = Duration::from_secs(0);
    failure.last_attempt = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
    assert!(failure.can_retry());
}

#[test]
fn mount_failure_cannot_retry_before_elapsed() {
    let failure = MountFailure::new();
    // Just created — backoff is 30s, last_attempt is now.
    assert!(!failure.can_retry());
}

// --- Status display tests ---

#[tokio::test]
async fn daemon_status_includes_backend_enabled_and_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let daemon = DaemonService::new(dir.path().to_path_buf(), cancel).unwrap();

    let mut config = sample_config("test-repo");
    config.read_only = true;
    config.backend = DaemonMountBackend::Nfs;
    daemon.add_repo(&config).await.unwrap();

    let status = daemon.repo_status("test-repo").await.unwrap();
    assert!(status.read_only);
    assert!(status.enabled);
    assert_eq!(status.backend, DaemonMountBackend::Nfs);
}

#[tokio::test]
async fn sync_repos_skips_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let daemon = DaemonService::new(dir.path().to_path_buf(), cancel).unwrap();

    let mut config = sample_config("disabled-repo");
    config.enabled = false;
    daemon.registry().add_repo(&config).unwrap();

    daemon.sync_repos().await.unwrap();

    // Disabled repo should not be in the running set.
    let running = daemon.running.read().await;
    assert!(!running.contains_key("disabled-repo"));
}

// --- ComputedPaths tests ---

#[test]
fn computed_paths_derives_all_paths() {
    let config = sample_config("my-repo");
    let daemon_root = Path::new("/tmp/daemon");
    let paths = config.computed_paths(daemon_root);

    assert_eq!(paths.repo_dir, PathBuf::from("/tmp/daemon/repos/my-repo"));
    assert_eq!(
        paths.git_dir,
        PathBuf::from("/tmp/daemon/repos/my-repo/.git")
    );
    assert_eq!(
        paths.overlay_dir,
        PathBuf::from("/tmp/daemon/repos/my-repo/overlay/upper")
    );
    assert_eq!(
        paths.meta_db_path,
        PathBuf::from("/tmp/daemon/repos/my-repo/snapshot.sqlite")
    );
    assert_eq!(
        paths.overlay_db_path,
        PathBuf::from("/tmp/daemon/repos/my-repo/overlay.db")
    );
    assert_eq!(paths.mount_path, PathBuf::from("/tmp/mounts/my-repo"));
}

// --- is_mounted tests ---

#[test]
fn is_mounted_returns_false_for_nonexistent_path() {
    assert!(!is_mounted(Path::new("/nonexistent/mount/point/xyz123")));
}

// --- read_persisted_status tests ---

#[test]
fn read_persisted_status_returns_stopped_for_empty_state() {
    let dir = tempfile::tempdir().unwrap();
    let config = sample_config("test-repo");
    let status = read_persisted_status(&config, dir.path());

    assert_eq!(status.name, "test-repo");
    assert_eq!(status.state, RepoRuntimeState::Stopped);
    assert!(status.head_oid.is_none());
    assert!(status.generation.is_none());
    assert_eq!(status.dirty_count, 0);
    assert!(!status.is_live);
}

#[test]
fn read_persisted_status_reads_snapshot_state() {
    let dir = tempfile::tempdir().unwrap();
    let config = sample_config("test-repo");
    let paths = config.computed_paths(dir.path());

    // Create a snapshot store with a generation.
    std::fs::create_dir_all(&paths.repo_dir).unwrap();
    let snap = SnapshotStore::open_or_create(&paths.meta_db_path).unwrap();
    snap.publish_generation("aabbccdd", "refs/heads/main", &[])
        .unwrap();
    drop(snap);

    let status = read_persisted_status(&config, dir.path());
    assert_eq!(status.head_oid.as_deref(), Some("aabbccdd"));
    assert_eq!(status.generation, Some(1));
}

fn git<const N: usize>(repo: &Path, args: [&str; N]) {
    let _git_env = crate::test_support::GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let output = std::process::Command::new("git")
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
    let output = std::process::Command::new("git")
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

fn git_stdout<const N: usize>(repo: &Path, args: [&str; N]) -> String {
    let _git_env = crate::test_support::GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let output = std::process::Command::new("git")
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
fn read_persisted_status_reads_overlay_dirty_count() {
    let dir = tempfile::tempdir().unwrap();
    let config = sample_config("test-repo");
    let paths = config.computed_paths(dir.path());

    // Create an overlay store with a dirty entry.
    std::fs::create_dir_all(&paths.repo_dir).unwrap();
    let ov = OverlayStore::open(&paths.overlay_db_path, &paths.overlay_dir).unwrap();
    use crate::engine::OverlayWriter;
    ov.create_file("dirty.txt", 0o100_644).unwrap();
    ov.create_file("._dirty.txt", 0o100_644).unwrap();
    drop(ov);

    let status = read_persisted_status(&config, dir.path());
    assert_eq!(status.dirty_count, 1);
    assert_eq!(status.dirty_paths, ["dirty.txt"]);
}

#[test]
fn read_persisted_status_counts_delete_only_overlay() {
    let dir = tempfile::tempdir().unwrap();
    let config = sample_config("test-repo");
    let paths = config.computed_paths(dir.path());

    std::fs::create_dir_all(&paths.repo_dir).unwrap();
    let ov = OverlayStore::open(&paths.overlay_db_path, &paths.overlay_dir).unwrap();
    use crate::engine::OverlayWriter;
    ov.remove("deleted.txt").unwrap();
    drop(ov);

    let status = read_persisted_status(&config, dir.path());
    assert_eq!(status.dirty_count, 1);
    assert_eq!(status.dirty_paths, ["deleted.txt"]);
}

// --- resolve_head tests ---

#[test]
fn resolve_head_reads_symbolic_ref() {
    let dir = tempfile::tempdir().unwrap();
    let git_dir = dir.path().join(".git");
    std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(git_dir.join("refs/heads/main"), "aabbccdd\n").unwrap();

    let (oid, ref_name) = resolve_head(&git_dir).unwrap();
    assert_eq!(oid, "aabbccdd");
    assert_eq!(ref_name, "refs/heads/main");
}

#[test]
fn resolve_head_reads_detached_head() {
    let dir = tempfile::tempdir().unwrap();
    let git_dir = dir.path().join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();
    std::fs::write(git_dir.join("HEAD"), "deadbeef1234\n").unwrap();

    let (oid, ref_name) = resolve_head(&git_dir).unwrap();
    assert_eq!(oid, "deadbeef1234");
    assert_eq!(ref_name, "HEAD");
}
