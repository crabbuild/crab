use super::*;

#[test]
fn lock_acquisition_succeeds() {
    let tmp = tempfile::tempdir().unwrap();
    let lock_path = tmp.path().join("daemon.lock");

    let file = acquire_daemon_lock(&lock_path).unwrap();
    assert!(lock_path.exists());
    drop(file);
}

#[cfg(unix)]
#[test]
fn lock_acquisition_fails_when_held() {
    let tmp = tempfile::tempdir().unwrap();
    let lock_path = tmp.path().join("daemon.lock");

    // Acquire the lock.
    let _file = acquire_daemon_lock(&lock_path).unwrap();

    // Second acquisition should fail.
    let result = acquire_daemon_lock(&lock_path);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(err_msg.contains("another coordinator is already running"));
}

#[cfg(unix)]
#[test]
fn lock_release_does_not_wait_for_inherited_descriptors() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("daemon.lock");
    let owner = acquire_daemon_lock(&path).unwrap();
    let inherited = owner.0.try_clone().unwrap();
    assert!(acquire_daemon_lock(&path).is_err());
    drop(owner);

    let successor = acquire_daemon_lock(&path).unwrap();
    drop(inherited);
    assert!(acquire_daemon_lock(&path).is_err());
    drop(successor);
    assert!(acquire_daemon_lock(&path).is_ok());
}

#[test]
fn pid_file_write_and_read() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_path = tmp.path().join("daemon.pid");

    write_pid_file(&pid_path).unwrap();

    let pid = read_daemon_pid(tmp.path());
    assert_eq!(pid, Some(std::process::id()));
}

#[cfg(unix)]
#[test]
fn coordinator_cleans_stale_socket_only_after_lock() {
    let directory = tempfile::tempdir().unwrap();
    let config = CoordinatorConfig::with_base_dir(directory.path().to_path_buf());
    let path = config.socket_path();
    let lock = acquire_daemon_lock(&config.lock_path()).unwrap();
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap());

    assert!(Coordinator::start(config.clone(), None).is_err());
    assert!(
        path.exists(),
        "a losing coordinator must leave the socket alone"
    );
    drop(lock);

    let _coordinator = Coordinator::start(config, None).unwrap();
    assert!(!path.exists(), "the lock holder owns stale socket cleanup");
}

#[test]
fn coordinator_config_paths() {
    let config = CoordinatorConfig::with_base_dir(PathBuf::from("/tmp/test-mounts"));

    assert_eq!(
        config.lock_path(),
        PathBuf::from("/tmp/test-mounts/daemon.lock")
    );
    assert_eq!(
        config.socket_path(),
        PathBuf::from("/tmp/test-mounts/daemon.sock")
    );
    assert_eq!(
        config.pid_path(),
        PathBuf::from("/tmp/test-mounts/daemon.pid")
    );
    assert_eq!(
        config.cache_dir(),
        PathBuf::from("/tmp/test-mounts/cache/chunks")
    );
}

#[test]
fn coordinator_start_and_shutdown() {
    let tmp = tempfile::tempdir().unwrap();
    let config = CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());

    let mut coordinator = Coordinator::start(config, None).unwrap();

    // Verify files were created.
    assert!(tmp.path().join("daemon.lock").exists());
    assert!(tmp.path().join("daemon.pid").exists());
    assert!(tmp.path().join("cache/chunks").exists());

    // Verify initial state.
    assert_eq!(coordinator.mount_count(), 0);
    assert!(!coordinator.has_mount(Path::new("/mnt/test")));

    // Shutdown should clean up files.
    coordinator.shutdown();

    assert!(!tmp.path().join("daemon.pid").exists());
    assert!(!tmp.path().join("daemon.lock").exists());
}

#[test]
fn unavailable_cache_does_not_strand_coordinator_ownership() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_path = tmp.path().join("cache");
    fs::write(&cache_path, b"retain cache sentinel").unwrap();

    for _ in 0..2 {
        let config = CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());
        let coordinator = Coordinator::start(config, None).unwrap();
        assert!(tmp.path().join("daemon.pid").exists());
        drop(coordinator);
        assert!(!tmp.path().join("daemon.pid").exists());
        assert!(!tmp.path().join("daemon.lock").exists());
    }
    assert_eq!(fs::read(cache_path).unwrap(), b"retain cache sentinel");
}

#[test]
fn mount_reservation_blocks_same_mountpoint_and_starting_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let config = CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());
    let mut coordinator = Coordinator::start(config, None).unwrap();
    let cache_dir = tmp.path().join("repo-cache");
    let mountpoint = Path::new("/mnt/repo");

    let reservation = coordinator.reserve_mount(mountpoint, &cache_dir).unwrap();

    let duplicate_mountpoint = coordinator
        .reserve_mount(mountpoint, &tmp.path().join("other-cache"))
        .unwrap_err();
    assert!(
        duplicate_mountpoint
            .to_string()
            .contains("mount already exists")
    );

    let duplicate_cache = coordinator
        .reserve_mount(Path::new("/mnt/other"), &cache_dir)
        .unwrap_err();
    assert!(
        duplicate_cache
            .to_string()
            .contains("mount already starting")
    );

    coordinator.release_mount_reservation(reservation);
    assert!(coordinator.pending_mountpoints.is_empty());
    assert!(coordinator.pending_cache_dirs.is_empty());
}

#[test]
fn pending_mount_prevents_idle_shutdown_until_released() {
    let tmp = tempfile::tempdir().unwrap();
    let config = CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());
    let mut coordinator = Coordinator::start(config, None).unwrap();

    let reservation = coordinator
        .reserve_mount(Path::new("/mnt/repo"), &tmp.path().join("repo-cache"))
        .unwrap();

    coordinator.finish_mount_removal();
    assert!(!coordinator.cancel_token().is_cancelled());

    coordinator.release_mount_reservation(reservation);
    assert!(coordinator.cancel_token().is_cancelled());
}

#[test]
fn is_coordinator_running_false_when_no_pid() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(!is_coordinator_running(tmp.path()));
}

#[cfg(unix)]
#[test]
fn is_coordinator_running_true_for_current_process() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_path = tmp.path().join("daemon.pid");
    write_pid_file(&pid_path).unwrap();

    assert!(is_coordinator_running(tmp.path()));
}

#[cfg(unix)]
#[test]
fn is_coordinator_running_false_for_dead_pid() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_path = tmp.path().join("daemon.pid");
    // Use a very high PID that's unlikely to exist.
    fs::write(&pid_path, "999999999").unwrap();

    assert!(!is_coordinator_running(tmp.path()));
}

#[test]
fn coordinator_child_cancel_token_linked() {
    let tmp = tempfile::tempdir().unwrap();
    let config = CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());

    let mut coordinator = Coordinator::start(config, None).unwrap();
    let child = coordinator.child_cancel_token();

    assert!(!child.is_cancelled());

    coordinator.cancel_token.cancel();
    assert!(child.is_cancelled());

    coordinator.shutdown();
}

/// Integration test verifying the shared resource model:
/// - Coordinator holds a single shared ChunkCache
/// - Multiple mounts share the same cache instance
/// - Per-mount isolation: each mount has its own Snapshot, Resolver, Engine
/// - Ref-counting: removing the last mount signals coordinator shutdown
#[tokio::test(flavor = "multi_thread")]
async fn shared_resources_and_ref_counting() {
    use crate::ChunkCache;
    use crate::engine::VfsEngine;
    use crate::hydration::HydrationService;
    use crate::pipeline::{PipelineConfig, PipelineOutput};
    use crate::resolver::FuseResolver;
    use crate::snapshot::SnapshotStore;
    use crate::verified_set::VerifiedSet;

    // Stub implementations for hydration dependencies.
    struct StubFileIndexResolver;
    impl crate::data_plane::FileIndexResolver for StubFileIndexResolver {
        fn resolve_file_index(
            &self,
            _file_hash: &[u8; 32],
            _shard_hint: Option<&[u8; 32]>,
        ) -> crate::core::error::Result<Option<[u8; 32]>> {
            Ok(None)
        }
        fn scan_shard_list_for_file(
            &self,
            _file_hash: &[u8; 32],
        ) -> crate::core::error::Result<Option<[u8; 32]>> {
            Ok(None)
        }
    }

    struct StubShardLoader;
    impl crate::data_plane::ShardLoader for StubShardLoader {
        fn load_reconstruction_terms(
            &self,
            _shard_hash: &[u8; 32],
            _file_hash: &[u8; 32],
        ) -> crate::core::error::Result<Vec<crate::data_plane::ReconstructionTerm>> {
            Ok(Vec::new())
        }
    }

    struct StubXorbFetcher;
    impl crate::data_plane::XorbFetcher for StubXorbFetcher {
        fn fetch_range(
            &self,
            _xorb_hash: &[u8; 32],
            _range: std::ops::Range<u64>,
        ) -> crate::core::error::Result<Vec<u8>> {
            Err(crate::core::error::CrabError::Internal(
                "stub xorb fetcher".into(),
            ))
        }
    }

    /// Build a minimal MountHandle sharing the given cache.
    fn make_mount_handle(
        cache: &Arc<ChunkCache>,
        snapshot_path: &Path,
        source: &str,
        read_only: bool,
        cancel: CancellationToken,
    ) -> MountHandle {
        let snapshot = Arc::new(SnapshotStore::open_or_create(snapshot_path).unwrap());
        let resolver =
            Arc::new(FuseResolver::new(Arc::clone(&snapshot), None, 0, 0, None, None).unwrap());
        let hydration = HydrationService::new(
            Arc::clone(cache),
            Arc::new(VerifiedSet::default()),
            Arc::new(StubFileIndexResolver),
            Arc::new(StubShardLoader),
            Arc::new(StubXorbFetcher),
            None,
            Some(2),
            cancel.clone(),
        );
        let engine = Arc::new(VfsEngine::new(
            Arc::clone(&resolver),
            None,
            Arc::clone(&hydration),
            None,
            Some(Arc::clone(&snapshot)),
        ));

        let config = PipelineConfig {
            source: source.into(),
            git_dir: snapshot_path.parent().unwrap().join(".git"),
            git_metadata: crate::pipeline::GitMetadataOwnership::Borrowed,
            ref_name: Some("refs/heads/main".into()),
            read_only,
            cache_dir: snapshot_path.parent().unwrap().to_path_buf(),
            cancel_token: cancel.clone(),
        };

        let pipeline_output = PipelineOutput {
            resolver: Arc::clone(&resolver),
            engine: Arc::clone(&engine),
            hydration: Arc::clone(&hydration),
            snapshot: Arc::clone(&snapshot),
            overlay: None,
            head_oid: "deadbeef".into(),
            head_ref: "refs/heads/main".into(),
            generation: 0,
            read_context: None,
        };

        MountHandle {
            resolver,
            engine,
            hydration,
            pipeline_output,
            config,
            fuse_session: None,
            refresh_handle: None,
            invalidation_index: None,
            cancel_token: cancel,
            _cache_lock: None,
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let config = CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());
    let mut coordinator = Coordinator::start(config, None).unwrap();

    let shared_cache = Arc::clone(coordinator.chunk_cache());

    // Create per-mount cancel tokens (children of coordinator's token).
    let cancel_a = coordinator.child_cancel_token();
    let cancel_b = coordinator.child_cancel_token();

    let mut handle_a = make_mount_handle(
        &shared_cache,
        &tmp.path().join("mount_a/snapshot.sqlite"),
        "crab://bucket/repo-a",
        false,
        cancel_a.clone(),
    );
    let handle_b = make_mount_handle(
        &shared_cache,
        &tmp.path().join("mount_b/snapshot.sqlite"),
        "crab://bucket/repo-b",
        true,
        cancel_b.clone(),
    );

    let (fetch_started, started) = tokio::sync::oneshot::channel();
    let (finish_fetch, fetch_finished) = std::sync::mpsc::channel();
    handle_a.refresh_handle = Some(tokio::spawn(async move {
        tokio::task::spawn_blocking(move || {
            fetch_started.send(()).unwrap();
            fetch_finished.recv().unwrap();
        })
        .await
        .unwrap();
    }));
    started.await.unwrap();

    // Register both mounts.
    let mp_a = PathBuf::from("/mnt/repo-a");
    let mp_b = PathBuf::from("/mnt/repo-b");

    coordinator.add_mount(mp_a.clone(), handle_a).unwrap();
    coordinator.add_mount(mp_b.clone(), handle_b).unwrap();

    assert_eq!(coordinator.mount_count(), 2);
    assert!(coordinator.has_mount(&mp_a));
    assert!(coordinator.has_mount(&mp_b));
    assert_eq!(
        coordinator.mountpoint_for_cache_dir(&tmp.path().join("mount_a")),
        Some(mp_a.clone())
    );
    assert_eq!(
        coordinator.mountpoint_for_cache_dir(&tmp.path().join("mount_b")),
        Some(mp_b.clone())
    );

    let active_cache_mount = coordinator
        .reserve_mount(
            Path::new("/mnt/repo-a-readonly"),
            &tmp.path().join("mount_a"),
        )
        .unwrap_err();
    assert!(
        active_cache_mount
            .to_string()
            .contains("mount already active")
    );

    let conflict_reservation = coordinator
        .reserve_mount(
            Path::new("/mnt/repo-a-conflict"),
            &tmp.path().join("reservation-cache"),
        )
        .unwrap();
    let conflict_cancel = coordinator.child_cancel_token();
    let conflict_handle = make_mount_handle(
        &shared_cache,
        &tmp.path().join("mount_a/conflict-snapshot.sqlite"),
        "crab://bucket/repo-a",
        false,
        conflict_cancel,
    );
    let registration_failure =
        match coordinator.add_reserved_mount(conflict_reservation, conflict_handle) {
            Ok(()) => panic!("conflicting writable mount registered"),
            Err(failure) => failure,
        };
    assert!(
        registration_failure
            .error
            .to_string()
            .contains("mount already active")
    );
    assert!(!registration_failure.handle.cancel_token.is_cancelled());
    assert!(coordinator.pending_mountpoints.is_empty());
    assert!(coordinator.pending_cache_dirs.is_empty());

    {
        use std::future::Future;
        use std::task::Poll;

        let removal = coordinator.remove_mount(&mp_a);
        tokio::pin!(removal);
        let waiting = std::future::poll_fn(|context| {
            Poll::Ready(removal.as_mut().poll(context).is_pending())
        })
        .await;
        // Release the simulated blocking Git fetch even if removal returned
        // early, so a failing assertion cannot strand the test runtime.
        finish_fetch.send(()).unwrap();
        assert!(waiting, "mount removal detached in-progress refresh work");
        removal.await.unwrap();
    }
    assert_eq!(coordinator.mount_count(), 1);
    assert!(!coordinator.cancel_token().is_cancelled());

    // Per-mount cancel token for mount A should be cancelled.
    assert!(cancel_a.is_cancelled());
    // Mount B's cancel token should still be active.
    assert!(!cancel_b.is_cancelled());

    coordinator.remove_mount(&mp_b).await.unwrap();
    assert_eq!(coordinator.mount_count(), 0);
    assert!(coordinator.cancel_token().is_cancelled());

    // Mount B's cancel token should now be cancelled (child of coordinator).
    assert!(cancel_b.is_cancelled());
}
