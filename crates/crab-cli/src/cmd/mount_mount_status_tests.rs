use super::*;
use crate::vfs::mounts_registry::{self, MountEntry};

fn sample_entry(mountpoint: &str, pid: u32) -> MountEntry {
    MountEntry {
        mountpoint: mountpoint.to_owned(),
        source: "crab://bucket/ml-models".to_owned(),
        git_ref: "refs/heads/main".to_owned(),
        pid,
        start_time: "2024-01-15T10:30:00Z".to_owned(),
        read_only: false,
        name: "ml-models".to_owned(),
        backend: None,
        log_path: None,
        control_endpoint: None,
    }
}

// --- format_relative_time tests ---

#[test]
fn relative_time_just_now() {
    assert_eq!(format_relative_time(0), "just now");
    assert_eq!(format_relative_time(30), "just now");
    assert_eq!(format_relative_time(59), "just now");
}

#[test]
fn relative_time_minutes() {
    assert_eq!(format_relative_time(60), "1 minute ago");
    assert_eq!(format_relative_time(120), "2 minutes ago");
    assert_eq!(format_relative_time(300), "5 minutes ago");
    assert_eq!(format_relative_time(3540), "59 minutes ago");
}

#[test]
fn relative_time_hours() {
    assert_eq!(format_relative_time(3600), "1 hour ago");
    assert_eq!(format_relative_time(7200), "2 hours ago");
    assert_eq!(format_relative_time(82800), "23 hours ago");
}

#[test]
fn relative_time_days() {
    assert_eq!(format_relative_time(86400), "1 day ago");
    assert_eq!(format_relative_time(172800), "2 days ago");
    assert_eq!(format_relative_time(604800), "7 days ago");
}

// --- format_cache_size tests ---

#[test]
fn cache_size_bytes() {
    assert_eq!(format_cache_size(0), "0 B");
    assert_eq!(format_cache_size(512), "512 B");
    assert_eq!(format_cache_size(1023), "1023 B");
}

#[test]
fn cache_size_kilobytes() {
    assert_eq!(format_cache_size(1024), "1.0 KB");
    assert_eq!(format_cache_size(1536), "1.5 KB");
    assert_eq!(format_cache_size(10240), "10.0 KB");
}

#[test]
fn cache_size_megabytes() {
    assert_eq!(format_cache_size(1024 * 1024), "1.0 MB");
    assert_eq!(format_cache_size(128 * 1024 * 1024), "128.0 MB");
}

#[test]
fn cache_size_gigabytes() {
    assert_eq!(format_cache_size(1024 * 1024 * 1024), "1.0 GB");
    assert_eq!(format_cache_size(2 * 1024 * 1024 * 1024), "2.0 GB");
}

// --- build_mount_status tests ---

#[test]
fn status_from_registry_entry_stale() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().to_path_buf();

    let entry = Some(sample_entry("/mnt/models", 4_000_000_000));
    let status = build_mount_status(entry.as_ref(), &cache_dir, "/mnt/models", false);

    assert_eq!(status.mountpoint, "/mnt/models");
    assert_eq!(status.source, Some("crab://bucket/ml-models".to_owned()));
    assert_eq!(status.git_ref, Some("main".to_owned()));
    assert!(status.state.contains("stale"));
    assert_eq!(status.pid, Some(4_000_000_000));
    assert_eq!(status.mode, "read-write");
    assert!(!status.read_only);
    assert_eq!(status.name, Some("ml-models".to_owned()));
}

#[test]
fn status_from_registry_entry_running() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().to_path_buf();

    // Use current process PID to simulate a running mount.
    let my_pid = std::process::id();
    let entry = Some(sample_entry("/mnt/models", my_pid));
    let status = build_mount_status(entry.as_ref(), &cache_dir, "/mnt/models", false);

    assert!(status.state.contains("running"));
    assert_eq!(status.pid, Some(my_pid));
}

#[test]
fn status_no_registry_entry_no_state() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let cache_dir = tmp.path().to_path_buf();

    let status = build_mount_status(None, &cache_dir, "/mnt/models", false);

    assert_eq!(status.mountpoint, "/mnt/models");
    assert_eq!(status.source, None);
    assert_eq!(status.head_oid, None);
    assert_eq!(status.state, "not mounted");
    assert_eq!(status.pid, None);
    assert_eq!(status.overlay_dirty_count, 0);
    assert_eq!(status.cache_size_bytes, 0);
}

#[test]
fn status_counts_delete_only_overlay() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().to_path_buf();
    let store = crate::vfs::overlay::OverlayStore::open(
        &cache_dir.join("overlay.db"),
        &cache_dir.join("overlay/upper"),
    )
    .unwrap();
    use crate::vfs::engine::OverlayWriter;
    store.remove("deleted.txt").unwrap();
    drop(store);

    let status = build_mount_status(None, &cache_dir, "/mnt/models", true);

    assert_eq!(status.overlay_dirty_count, 1);
    assert_eq!(
        status.overlay_dirty_paths,
        Some(vec!["deleted.txt".to_owned()])
    );
}

#[test]
fn status_from_live_control_reads_overlay_dirty_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let remote = "crab://bucket/ml-models";
    let cache_dir = tmp
        .path()
        .join(".crab/mounts/repos")
        .join(crate::vfs::clone_cache::compute_cache_hash(remote));
    let store = crate::vfs::overlay::OverlayStore::open(
        &cache_dir.join("overlay.db"),
        &cache_dir.join("overlay/upper"),
    )
    .unwrap();
    use crate::vfs::engine::OverlayWriter;
    store.remove("deleted.txt").unwrap();
    drop(store);

    let status = build_mount_status_from_control(
        crate::vfs::mount_control::MountControlStatus {
            backend: crate::vfs::mount_control::MountControlBackend::Fuse,
            mountpoint: PathBuf::from("/mnt/models"),
            source: Some(remote.to_owned()),
            head_ref: Some("refs/heads/main".to_owned()),
            read_only: false,
            head_oid: Some("abc123".to_owned()),
            pid: Some(12345),
            #[cfg(feature = "nfs")]
            nfs_runtime: None,
        },
        None,
        tmp.path(),
        true,
    )
    .unwrap();

    assert_eq!(status.source, Some(remote.to_owned()));
    assert_eq!(status.git_ref, Some("main".to_owned()));
    assert_eq!(status.head_oid, Some("abc123".to_owned()));
    assert_eq!(status.mode, "read-write");
    assert_eq!(status.state, "running (PID 12345)");
    assert_eq!(status.pid, Some(12345));
    assert_eq!(status.overlay_dirty_count, 1);
    assert_eq!(
        status.overlay_dirty_paths,
        Some(vec!["deleted.txt".to_owned()])
    );
}

#[test]
#[cfg(feature = "nfs")]
fn status_live_or_persisted_falls_back_when_nfs_control_unavailable() {
    let _env_lock = crate::test::git_repo::GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let raw_mountpoint = tmp.path().join("view");
    std::fs::create_dir_all(&raw_mountpoint).unwrap();
    let mountpoint = std::fs::canonicalize(&raw_mountpoint).unwrap();
    let registry_path = mounts_registry::registry_path().unwrap();
    let mut entry = sample_entry(&mountpoint.display().to_string(), 4_000_000_000);
    entry.backend = Some("nfs".to_owned());
    entry.control_endpoint = Some(closed_tcp_control_endpoint());
    mounts_registry::add_entry(&registry_path, entry).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime
        .block_on(run_mount_status_live_or_persisted(
            &mountpoint,
            false,
            true,
            false,
        ))
        .unwrap();
}

#[test]
#[cfg(feature = "nfs")]
fn status_live_only_reports_unavailable_nfs_control() {
    let _env_lock = crate::test::git_repo::GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let raw_mountpoint = tmp.path().join("view");
    std::fs::create_dir_all(&raw_mountpoint).unwrap();
    let mountpoint = std::fs::canonicalize(&raw_mountpoint).unwrap();
    let registry_path = mounts_registry::registry_path().unwrap();
    let mut entry = sample_entry(&mountpoint.display().to_string(), 4_000_000_000);
    entry.backend = Some("nfs".to_owned());
    entry.control_endpoint = Some(closed_tcp_control_endpoint());
    mounts_registry::add_entry(&registry_path, entry).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let error = runtime
        .block_on(run_mount_status_live_or_persisted(
            &mountpoint,
            false,
            true,
            true,
        ))
        .unwrap_err();

    assert!(matches!(
        error,
        CrabError::Configuration { ref key, ref origin }
            if origin == "crab mount status --live-only"
                && key.contains("live mount control is unavailable")
    ));
}

#[cfg(feature = "nfs")]
fn closed_tcp_control_endpoint() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("tcp:{addr}?token=mount-status-test")
}

#[test]
fn display_control_endpoint_redacts_tcp_token() {
    assert_eq!(
        display_control_endpoint("tcp:127.0.0.1:50000?token=secret-token"),
        "tcp:127.0.0.1:50000?token=<redacted>"
    );
    assert_eq!(
        display_control_endpoint("unix:/tmp/crab-nfs.sock"),
        "unix:/tmp/crab-nfs.sock"
    );
}

#[test]
fn status_payloads_redact_tcp_control_token() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().to_path_buf();
    let mut entry = sample_entry("/mnt/models", 4_000_000_000);
    entry.backend = Some("nfs".to_owned());
    entry.control_endpoint = Some("tcp:127.0.0.1:50000?token=secret-token".to_owned());

    let persisted = build_mount_status(Some(&entry), &cache_dir, "/mnt/models", false);

    assert_eq!(
        persisted.control_endpoint.as_deref(),
        Some("tcp:127.0.0.1:50000?token=<redacted>")
    );

    let live = build_mount_status_from_control(
        crate::vfs::mount_control::MountControlStatus {
            backend: crate::vfs::mount_control::MountControlBackend::Nfs,
            mountpoint: PathBuf::from("/mnt/models"),
            source: None,
            head_ref: Some("refs/heads/main".to_owned()),
            read_only: false,
            head_oid: Some("abc123".to_owned()),
            pid: Some(12345),
            #[cfg(feature = "nfs")]
            nfs_runtime: None,
        },
        Some(&entry),
        &cache_dir,
        false,
    )
    .unwrap();

    assert_eq!(
        live.control_endpoint.as_deref(),
        Some("tcp:127.0.0.1:50000?token=<redacted>")
    );
}

#[test]
fn status_read_only_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().to_path_buf();

    let mut entry = sample_entry("/mnt/models", 4_000_000_000);
    entry.read_only = true;
    entry.backend = Some("nfs".to_owned());
    entry.log_path = Some("/tmp/crab-nfs.log".to_owned());
    let status = build_mount_status(Some(&entry), &cache_dir, "/mnt/models", false);

    assert_eq!(status.mode, "read-only");
    assert!(status.read_only);
    assert_eq!(status.backend.as_deref(), Some("nfs"));
    assert_eq!(status.log_path.as_deref(), Some("/tmp/crab-nfs.log"));
}

// --- JSON serialization tests ---

#[test]
fn status_json_serialization() {
    let status = MountStatusPayload {
        mountpoint: "/mnt/models".to_owned(),
        backend: Some("nfs".to_owned()),
        source: Some("crab://bucket/ml-models".to_owned()),
        git_ref: Some("main".to_owned()),
        head_oid: Some("abc123def456".to_owned()),
        mode: "read-write".to_owned(),
        state: "running (PID 12345)".to_owned(),
        pid: Some(12345),
        overlay_dirty_count: 3,
        overlay_dirty_paths: None,
        cache_size_bytes: 128 * 1024 * 1024,
        cache_size_human: "128.0 MB".to_owned(),
        last_refresh: Some("2024-01-15T10:30:00Z".to_owned()),
        last_refresh_relative: Some("2 minutes ago".to_owned()),
        uptime: Some("2h 15m".to_owned()),
        start_time: Some("2024-01-15T08:15:00Z".to_owned()),
        read_only: false,
        name: Some("ml-models".to_owned()),
        log_path: Some("/tmp/crab-nfs.log".to_owned()),
        control_endpoint: Some("unix:/tmp/crab-nfs.sock".to_owned()),
        #[cfg(feature = "nfs")]
        nfs_runtime: None,
    };

    let json = serde_json::to_string_pretty(&status).unwrap();

    // Verify key fields are present in the JSON output.
    assert!(json.contains("\"mountpoint\""));
    assert!(json.contains("\"backend\""));
    assert!(json.contains("\"source\""));
    assert!(json.contains("\"ref\""));
    assert!(json.contains("\"head_oid\""));
    assert!(json.contains("\"mode\""));
    assert!(json.contains("\"state\""));
    assert!(json.contains("\"pid\""));
    assert!(json.contains("\"overlay_dirty_count\""));
    assert!(json.contains("\"cache_size_bytes\""));
    assert!(json.contains("\"cache_size_human\""));
    assert!(json.contains("\"last_refresh\""));
    assert!(json.contains("\"last_refresh_relative\""));
    assert!(json.contains("\"uptime\""));
    assert!(json.contains("\"read_only\""));
    assert!(json.contains("\"name\""));
    assert!(json.contains("\"log_path\""));
    assert!(json.contains("\"control_endpoint\""));
    #[cfg(feature = "nfs")]
    assert!(!json.contains("\"nfs_runtime\""));

    // Verify "ref" is used instead of "git_ref".
    assert!(!json.contains("\"git_ref\""));
}

#[test]
fn status_json_skips_none_fields() {
    let status = MountStatusPayload {
        mountpoint: "/mnt/models".to_owned(),
        backend: None,
        source: None,
        git_ref: None,
        head_oid: None,
        mode: "read-only".to_owned(),
        state: "not mounted".to_owned(),
        pid: None,
        overlay_dirty_count: 0,
        overlay_dirty_paths: None,
        cache_size_bytes: 0,
        cache_size_human: "0 B".to_owned(),
        last_refresh: None,
        last_refresh_relative: None,
        uptime: None,
        start_time: None,
        read_only: true,
        name: None,
        log_path: None,
        control_endpoint: None,
        #[cfg(feature = "nfs")]
        nfs_runtime: None,
    };

    let json = serde_json::to_string_pretty(&status).unwrap();

    // None fields should be omitted from JSON.
    assert!(!json.contains("\"source\""));
    assert!(!json.contains("\"backend\""));
    assert!(!json.contains("\"ref\""));
    assert!(!json.contains("\"head_oid\""));
    assert!(!json.contains("\"pid\""));
    assert!(!json.contains("\"uptime\""));
    assert!(!json.contains("\"name\""));
    assert!(!json.contains("\"log_path\""));
    assert!(!json.contains("\"control_endpoint\""));
    #[cfg(feature = "nfs")]
    assert!(!json.contains("\"nfs_runtime\""));
    assert!(!json.contains("\"last_refresh\""));

    // Required fields should still be present.
    assert!(json.contains("\"mountpoint\""));
    assert!(json.contains("\"mode\""));
    assert!(json.contains("\"state\""));
    assert!(json.contains("\"overlay_dirty_count\""));
    assert!(json.contains("\"cache_size_bytes\""));
}

// --- Integration test for run_mount_status ---

#[test]
fn run_mount_status_no_mounts_dot_path() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());

    // Create the mounts directory (empty registry).
    let mounts_dir = tmp.path().join(".crab").join("mounts");
    std::fs::create_dir_all(&mounts_dir).unwrap();
    std::fs::write(mounts_dir.join("mounts.json"), "[]").unwrap();

    // With "." and no mounts, should report "not mounted".
    let result = run_mount_status(Path::new("."), false, false);
    assert!(result.is_ok());

    // JSON mode should also work.
    let result = run_mount_status(Path::new("."), false, true);
    assert!(result.is_ok());
}

#[test]
fn run_mount_status_single_mount_dot_path() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());

    // Create the mounts directory with one entry.
    let mounts_dir = tmp.path().join(".crab").join("mounts");
    std::fs::create_dir_all(&mounts_dir).unwrap();

    let entry = sample_entry("/mnt/models", 4_000_000_000);
    mounts_registry::add_entry(&mounts_dir.join("mounts.json"), entry).unwrap();

    // With "." and one mount, should use that mount.
    let result = run_mount_status(Path::new("."), false, false);
    assert!(result.is_ok());
}

#[test]
fn run_mount_status_multiple_mounts_dot_path_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());

    // Create the mounts directory with two entries.
    let mounts_dir = tmp.path().join(".crab").join("mounts");
    std::fs::create_dir_all(&mounts_dir).unwrap();
    let registry_path = mounts_dir.join("mounts.json");

    mounts_registry::add_entry(&registry_path, sample_entry("/mnt/a", 4_000_000_000)).unwrap();
    mounts_registry::add_entry(&registry_path, sample_entry("/mnt/b", 4_000_000_001)).unwrap();

    // Verify entries were written.
    let entries = mounts_registry::read_entries(&registry_path).unwrap();
    assert_eq!(entries.len(), 2, "expected 2 entries in registry");

    // With "." and multiple mounts, should error asking user to specify.
    let result = run_mount_status(Path::new("."), false, false);
    assert!(
        result.is_err(),
        "expected error for ambiguous mountpoint with multiple mounts"
    );
}
