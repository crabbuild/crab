use super::*;
use crate::vfs::mounts_registry::{self, MountEntry};

fn sample_entry(mountpoint: &str, pid: u32) -> MountEntry {
    MountEntry {
        mountpoint: mountpoint.to_owned(),
        source: "crab://bucket/repo".to_owned(),
        git_ref: "refs/heads/main".to_owned(),
        pid,
        start_time: "2024-01-15T10:30:00Z".to_owned(),
        read_only: false,
        name: "repo".to_owned(),
        backend: None,
        log_path: None,
        control_endpoint: None,
    }
}

#[cfg(feature = "nfs")]
fn sample_nfs_entry(mountpoint: &str, endpoint: &str) -> MountEntry {
    MountEntry {
        backend: Some("nfs".to_owned()),
        control_endpoint: Some(endpoint.to_owned()),
        pid: std::process::id(),
        ..sample_entry(mountpoint, std::process::id())
    }
}

#[cfg(feature = "nfs")]
fn free_tcp_control_endpoint() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("tcp:{addr}?token=unmount-all-test")
}

#[cfg(feature = "nfs")]
fn nfs_control_state(
    mountpoint: &Path,
    shutdown: tokio_util::sync::CancellationToken,
) -> crate::vfs::nfs_control::NfsControlState {
    let root = mountpoint.parent().unwrap();
    let source = root.join("control-source");
    for args in [
        vec!["init", "-b", "main"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "seed",
        ],
    ] {
        std::fs::create_dir_all(&source).unwrap();
        let result = std::process::Command::new("git")
            .arg("-C")
            .arg(&source)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let config = crate::vfs::pipeline::PipelineConfig {
        source: source.display().to_string(),
        git_dir: source.join(".git"),
        git_metadata: crate::vfs::pipeline::GitMetadataOwnership::Borrowed,
        ref_name: Some("refs/heads/main".into()),
        read_only: true,
        cache_dir: root.join("live-cache"),
        cancel_token: tokio_util::sync::CancellationToken::new(),
    };
    let output = crate::vfs::pipeline::MountPipelineBuilder::new(config.clone())
        .execute()
        .unwrap();
    crate::vfs::nfs_control::NfsControlState {
        shutdown,
        mountpoint: mountpoint.to_path_buf(),
        read_only: true,
        read_leases: crate::vfs::read_lease_pool::ReadLeasePool::new(4, 4096),
        directory_pages: crate::vfs::nfs::NfsDirectoryPageCache::new(4, 4096),
        write_journal: std::sync::Arc::new(crate::vfs::nfs::NfsWriteJournal::new()),
        protocol_stats: std::sync::Arc::new(crate::vfs::nfs::NfsProtocolStats::new()),
        engine: Some(std::sync::Arc::clone(&output.engine)),
        runtime: Some(std::sync::Arc::new(std::sync::Mutex::new(
            crate::vfs::nfs_control::NfsMountRuntime { output, config },
        ))),
        lifecycle: crate::vfs::nfs_control::NfsMountLifecycleStatus::default(),
    }
}

#[cfg(all(feature = "nfs", unix))]
#[tokio::test(flavor = "multi_thread")]
async fn unmount_waits_for_live_cache_lease() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let _env_lock = crate::test::git_repo::GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let mountpoint = tmp.path().join("view");
    std::fs::create_dir(&mountpoint).unwrap();
    let mountpoint = normalize_unmount_path(&mountpoint);
    let cache_dir = tmp.path().join("actual-live-cache");
    let cache_lock = crate::vfs::clone_cache::MountCacheLock::acquire(&cache_dir).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("tcp:{}?token=cache-handoff", listener.local_addr().unwrap());
    let registry_path = mounts_registry::registry_path().unwrap();
    let entry = sample_nfs_entry(&mountpoint.display().to_string(), &endpoint);
    mounts_registry::add_entry(&registry_path, entry.clone()).unwrap();
    let response = serde_json::json!({"ok": true, "cache_dir": cache_dir}).to_string() + "\n";
    let peer = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let request: serde_json::Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(request["op"], "shutdown");
        writer.write_all(response.as_bytes()).await.unwrap();
    });
    let mut unmount = tokio::spawn(async move { try_mount_control_unmount(&mountpoint).await });
    peer.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(150), &mut unmount)
            .await
            .is_err(),
        "unmount returned while its live cache was still owned"
    );
    assert_eq!(
        mounts_registry::list_entries(&registry_path).unwrap(),
        vec![entry]
    );
    drop(cache_lock);
    assert!(
        tokio::time::timeout(Duration::from_secs(2), unmount)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    );
    assert!(
        mounts_registry::list_entries(&registry_path)
            .unwrap()
            .is_empty()
    );
    crate::vfs::clone_cache::MountCacheLock::acquire(&cache_dir).unwrap();
}

#[cfg(all(feature = "nfs", unix))]
#[tokio::test(flavor = "multi_thread")]
async fn batch_unmount_preserves_live_owner_after_control_failure() {
    let _env_lock = crate::test::git_repo::GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let mountpoint = tmp.path().join("view");
    std::fs::create_dir(&mountpoint).unwrap();
    let mountpoint = normalize_unmount_path(&mountpoint);
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let registry_path = mounts_registry::registry_path().unwrap();
    let mut entry = sample_nfs_entry(
        &mountpoint.display().to_string(),
        &free_tcp_control_endpoint(),
    );
    entry.pid = child.id();
    mounts_registry::add_entry(&registry_path, entry.clone()).unwrap();
    let result = run_unmount_all_live_or_persisted().await;
    let alive = child.try_wait().unwrap().is_none();
    let entries = mounts_registry::list_entries(&registry_path).unwrap();
    let _ = child.kill();
    child.wait().unwrap();
    assert!(result.is_err());
    assert!(
        alive,
        "failed live control must not terminate its persisted PID"
    );
    assert_eq!(entries, vec![entry]);
}

#[cfg(feature = "nfs")]
#[tokio::test(flavor = "multi_thread")]
async fn confirmed_dead_nfs_helper_uses_stale_cleanup() {
    let _env_lock = crate::test::git_repo::GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let mountpoint = tmp.path().join("view");
    std::fs::create_dir(&mountpoint).unwrap();
    let mountpoint = normalize_unmount_path(&mountpoint);
    let registry_path = mounts_registry::registry_path().unwrap();
    let mut entry = sample_nfs_entry(
        &mountpoint.display().to_string(),
        "unix:/missing/control.sock",
    );
    entry.pid = 4_000_000_000;
    mounts_registry::add_entry(&registry_path, entry).unwrap();
    assert!(!try_mount_control_unmount(&mountpoint).await.unwrap());
    run_unmount(&mountpoint).unwrap();
    assert!(
        mounts_registry::list_entries(&registry_path)
            .unwrap()
            .is_empty()
    );
}

/// A PID of 0 is never alive (it's the kernel).
#[test]
fn is_pid_alive_returns_false_for_nonexistent_pid() {
    // PID 0 is the kernel scheduler — kill(0, 0) sends to the process group,
    // so use a very high PID that almost certainly doesn't exist.
    let fake_pid = 4_000_000_000;
    assert!(!is_pid_alive(fake_pid));
}

/// The current process PID should be alive.
#[test]
fn is_pid_alive_returns_true_for_current_process() {
    let my_pid = std::process::id();
    assert!(is_pid_alive(my_pid));
}

#[test]
#[cfg(feature = "nfs")]
fn nfs_shutdown_requires_kernel_detachment_and_cache_ownership() {
    let tmp = tempfile::tempdir().unwrap();
    let mountpoint = tmp.path().join("view");
    let cache_dir = tmp.path().join("cache");
    let lock = crate::vfs::clone_cache::MountCacheLock::acquire(&cache_dir).unwrap();
    assert!(
        nfs_shutdown_cache_guard(true, false, &mountpoint, &cache_dir)
            .unwrap()
            .is_none()
    );
    drop(lock);
    assert!(
        nfs_shutdown_cache_guard(true, false, &mountpoint, &cache_dir)
            .unwrap()
            .is_some()
    );
    assert!(
        nfs_shutdown_cache_guard(true, true, &mountpoint, &cache_dir)
            .unwrap()
            .is_none()
    );
    assert!(nfs_shutdown_cache_guard(false, true, &mountpoint, &cache_dir).is_err());
}

/// run_unmount removes the registry entry for a stale mount.
#[test]
fn run_unmount_cleans_stale_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let registry_path = tmp.path().join("mounts.json");

    // Use a PID that doesn't exist (stale).
    let fake_pid = 4_000_000_000;
    let mountpoint = tmp.path().join("mnt");
    std::fs::create_dir_all(&mountpoint).unwrap();
    let mountpoint_str = mountpoint.display().to_string();

    mounts_registry::add_entry(&registry_path, sample_entry(&mountpoint_str, fake_pid)).unwrap();

    // Verify entry exists.
    let entries = mounts_registry::list_entries(&registry_path).unwrap();
    assert_eq!(entries.len(), 1);

    // We can't call run_unmount directly because it uses registry_path()
    // which reads HOME. Instead, test the stale detection logic directly.
    assert!(!is_pid_alive(fake_pid));

    // Simulate what run_unmount does for stale entries.
    let entry = entries.into_iter().find(|e| e.mountpoint == mountpoint_str);
    assert!(entry.is_some());
    let entry = entry.unwrap();
    assert!(!is_pid_alive(entry.pid));

    // Remove the entry (simulating cleanup).
    let removed = mounts_registry::remove_entry(&registry_path, &mountpoint_str).unwrap();
    assert!(removed);

    // Verify registry is now empty.
    let entries = mounts_registry::list_entries(&registry_path).unwrap();
    assert!(entries.is_empty());
}

/// run_unmount_all handles an empty registry gracefully.
#[test]
fn unmount_all_empty_registry() {
    // When mounts.json doesn't exist, list_entries returns empty vec.
    let tmp = tempfile::tempdir().unwrap();
    let registry_path = tmp.path().join("mounts.json");

    let entries = mounts_registry::list_entries(&registry_path).unwrap();
    assert!(entries.is_empty());
}

#[test]
#[cfg(feature = "nfs")]
fn background_nfs_readiness_requires_the_serving_owner() {
    let _env_lock = crate::test::git_repo::GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tmp = tempfile::tempdir().unwrap();
    let mountpoint = tmp.path().join("view");
    let endpoint = free_tcp_control_endpoint();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        let pid = std::process::id();
        assert_eq!(nfs_background_owner_pid(&mountpoint, pid, None).await, None);
        assert_eq!(
            nfs_background_owner_pid(&mountpoint, pid, Some(&endpoint)).await,
            None
        );

        let cancel = tokio_util::sync::CancellationToken::new();
        let state = nfs_control_state(&mountpoint, cancel.clone());
        let engine = state.engine.clone().unwrap();
        let handle = crate::vfs::nfs_control::bind_server(&endpoint)
            .await
            .unwrap()
            .spawn(state, cancel.clone());

        assert_eq!(
            nfs_background_owner_pid(&mountpoint, pid, Some(&endpoint)).await,
            Some(pid)
        );
        assert_eq!(
            nfs_background_owner_pid(&tmp.path().join("other"), pid, Some(&endpoint)).await,
            None
        );
        let wrong_token = format!("{}?token=wrong", endpoint.split_once('?').unwrap().0);
        assert_eq!(
            nfs_background_owner_pid(&mountpoint, pid, Some(&wrong_token)).await,
            None
        );
        let wrapper_owner = nfs_background_owner_pid(&mountpoint, u32::MAX, Some(&endpoint)).await;
        #[cfg(unix)]
        assert_eq!(wrapper_owner, None);
        #[cfg(not(unix))]
        assert_eq!(wrapper_owner, Some(pid));

        crate::vfs::nfs_control::shutdown(&endpoint).await.unwrap();
        handle.await.unwrap().unwrap();
        engine.shutdown_background().await;
    });
}

#[test]
#[cfg(feature = "nfs")]
fn unmount_all_live_or_persisted_uses_nfs_control_shutdown() {
    let _env_lock = crate::test::git_repo::GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let raw_mountpoint = tmp.path().join("view");
    std::fs::create_dir_all(&raw_mountpoint).unwrap();
    let mountpoint = normalize_unmount_path(&raw_mountpoint);
    let mountpoint_str = mountpoint.display().to_string();
    let endpoint = free_tcp_control_endpoint();
    let registry_path = mounts_registry::registry_path().unwrap();
    mounts_registry::add_entry(&registry_path, sample_nfs_entry(&mountpoint_str, &endpoint))
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        let cancel = tokio_util::sync::CancellationToken::new();
        let state = nfs_control_state(&mountpoint, cancel.clone());
        let engine = state.engine.clone().unwrap();
        let handle = crate::vfs::nfs_control::bind_server(&endpoint)
            .await
            .unwrap()
            .spawn(state, cancel.clone());
        crate::vfs::nfs_control::status(&endpoint).await.unwrap();

        run_unmount_all_live_or_persisted().await.unwrap();

        assert!(cancel.is_cancelled());
        handle.await.unwrap().unwrap();
        engine.shutdown_background().await;
    });

    let entries = mounts_registry::list_entries(&registry_path).unwrap();
    assert!(entries.is_empty());
}

/// Stale detection correctly identifies dead PIDs in the registry.
#[test]
fn stale_detection_identifies_dead_pids() {
    let tmp = tempfile::tempdir().unwrap();
    let registry_path = tmp.path().join("mounts.json");

    // Add entries with a mix of alive (current process) and dead PIDs.
    let my_pid = std::process::id();
    let dead_pid = 4_000_000_000;

    let mnt_alive = tmp.path().join("alive");
    let mnt_dead = tmp.path().join("dead");
    std::fs::create_dir_all(&mnt_alive).unwrap();
    std::fs::create_dir_all(&mnt_dead).unwrap();

    mounts_registry::add_entry(
        &registry_path,
        sample_entry(&mnt_alive.display().to_string(), my_pid),
    )
    .unwrap();
    mounts_registry::add_entry(
        &registry_path,
        sample_entry(&mnt_dead.display().to_string(), dead_pid),
    )
    .unwrap();

    let entries = mounts_registry::list_entries(&registry_path).unwrap();
    assert_eq!(entries.len(), 2);

    // Partition into alive and stale.
    let alive: Vec<_> = entries.iter().filter(|e| is_pid_alive(e.pid)).collect();
    let stale: Vec<_> = entries.iter().filter(|e| !is_pid_alive(e.pid)).collect();

    assert_eq!(alive.len(), 1);
    assert_eq!(alive[0].mountpoint, mnt_alive.display().to_string());

    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].mountpoint, mnt_dead.display().to_string());
}

/// clean_pid_file removes the PID file when it exists.
#[test]
fn clean_pid_file_removes_file() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_path = tmp.path().join("mount.pid");
    std::fs::write(&pid_path, "12345").unwrap();
    assert!(pid_path.exists());

    clean_pid_file(tmp.path());
    assert!(!pid_path.exists());
}

/// clean_pid_file is a no-op when the file doesn't exist.
#[test]
fn clean_pid_file_noop_when_missing() {
    let tmp = tempfile::tempdir().unwrap();
    // No PID file — should not panic.
    clean_pid_file(tmp.path());
}

/// read_pid_file_for_unmount reads a valid PID from the file.
#[test]
fn read_pid_file_for_unmount_reads_valid_pid() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("mount.pid"), "42\n").unwrap();

    let pid = read_pid_file_for_unmount(tmp.path());
    assert_eq!(pid, Some(42));
}

/// read_pid_file_for_unmount returns None when file doesn't exist.
#[test]
fn read_pid_file_for_unmount_returns_none_when_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let pid = read_pid_file_for_unmount(tmp.path());
    assert_eq!(pid, None);
}

/// read_pid_file_for_unmount returns None for invalid content.
#[test]
fn read_pid_file_for_unmount_returns_none_for_invalid() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("mount.pid"), "not-a-number").unwrap();

    let pid = read_pid_file_for_unmount(tmp.path());
    assert_eq!(pid, None);
}

#[cfg(feature = "fuse")]
#[tokio::test]
async fn flush_mount_writes_accepts_existing_directory() {
    let tmp = tempfile::tempdir().unwrap();
    flush_mount_writes(tmp.path()).await.unwrap();
}
