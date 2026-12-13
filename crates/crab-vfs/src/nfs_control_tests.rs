use super::*;
use crate::engine::{ReadSourceKey, VfsReadLease};

#[test]
fn control_request_uses_snake_case_tag() {
    let json = serde_json::to_string(&NfsControlRequest::Shutdown).unwrap();
    assert_eq!(json, r#"{"op":"shutdown"}"#);

    let json = serde_json::to_string(&NfsControlRequest::Refresh).unwrap();
    assert_eq!(json, r#"{"op":"refresh"}"#);

    let json = serde_json::to_string(&NfsControlRequest::SwitchRef {
        r#ref: "main".to_owned(),
    })
    .unwrap();
    assert_eq!(json, r#"{"op":"switch_ref","ref":"main"}"#);

    let json = serde_json::to_string(&NfsControlRequest::ResetOverlay).unwrap();
    assert_eq!(json, r#"{"op":"reset_overlay"}"#);

    let json = serde_json::to_string(&NfsControlRequest::Commit {
        message: "mounted commit".to_owned(),
        push: true,
    })
    .unwrap();
    assert_eq!(
        json,
        r#"{"op":"commit","message":"mounted commit","push":true}"#
    );
}

#[test]
fn generation_cache_invalidation_clears_protocol_read_leases() {
    let read_leases = ReadLeasePool::new(4, usize::MAX);
    let lease = VfsReadLease::for_test(ReadSourceKey::BaseEmpty {
        generation: 1,
        overlay_version: 0,
        path: "models/weights.bin".to_owned(),
    });
    drop(read_leases.insert_and_pin(42, lease));
    let directory_pages = NfsDirectoryPageCache::new(4, 4096);

    invalidate_generation_caches(&read_leases, &directory_pages);

    let snapshot = read_leases.snapshot();
    assert_eq!(snapshot.entries, 0);
    assert_eq!(snapshot.evictions, 1);
}

#[test]
#[cfg(unix)]
fn endpoint_for_mountpoint_is_deterministic_unix_socket() {
    let first = endpoint_for_mountpoint(Path::new("/tmp/crab-view"))
        .unwrap()
        .unwrap();
    let second = endpoint_for_mountpoint(Path::new("/tmp/crab-view"))
        .unwrap()
        .unwrap();

    assert_eq!(first, second);
    assert!(first.starts_with("unix:"));
    assert!(first.contains("/tmp/crab-nfs-"));
    assert!(first.contains("/control/nfs-"));
}

#[test]
#[cfg(unix)]
fn endpoint_for_mountpoint_stays_short_for_deep_mountpoints() {
    let mountpoint = Path::new(
        "/private/tmp/crab-mount-nfs-macos-smoke/mount-nfs-macos-20260707-211506/Crab Mount",
    );

    let endpoint = endpoint_for_mountpoint(mountpoint).unwrap().unwrap();
    let path = unix_path_from_endpoint(&endpoint).unwrap();

    assert!(path.display().to_string().len() < 100);
    assert!(endpoint.contains("/tmp/crab-nfs-"));
}

#[test]
fn tcp_endpoint_for_mountpoint_uses_stable_loopback_port_and_random_token() {
    let first = tcp_endpoint_for_mountpoint(Path::new("Z:\\Crab View"));
    let second = tcp_endpoint_for_mountpoint(Path::new("Z:\\Crab View"));

    let first = tcp_endpoint_from_endpoint(&first).unwrap();
    let second = tcp_endpoint_from_endpoint(&second).unwrap();

    assert_eq!(first.addr, second.addr);
    assert!(first.addr.ip().is_loopback());
    assert!(first.addr.port() >= TCP_CONTROL_PORT_BASE);
    assert_ne!(first.token, second.token);
    assert_eq!(first.token.len(), 64);
    assert!(first.token.chars().all(|ch| ch.is_ascii_hexdigit()));
}

#[test]
fn endpoint_for_mountpoint_accepts_parent_control_endpoint_override() {
    let endpoint = std::ffi::OsString::from("tcp:127.0.0.1:50000?token=parent-secret");

    let result = endpoint_for_mountpoint_with_override(
        Path::new("Z:\\Crab View"),
        Some(endpoint.as_os_str()),
    )
    .unwrap();

    assert_eq!(
        result.as_deref(),
        Some("tcp:127.0.0.1:50000?token=parent-secret")
    );
}

#[test]
fn endpoint_for_mountpoint_rejects_invalid_control_endpoint_override() {
    let endpoint = std::ffi::OsString::from("tcp:192.0.2.10:50000?token=parent-secret");

    let error = endpoint_for_mountpoint_with_override(
        Path::new("Z:\\Crab View"),
        Some(endpoint.as_os_str()),
    )
    .unwrap_err()
    .to_string();

    assert!(error.contains("loopback"));
}

#[test]
fn tcp_endpoint_parser_rejects_missing_token_and_non_loopback() {
    assert!(tcp_endpoint_from_endpoint("tcp:127.0.0.1:50000").is_err());
    assert!(tcp_endpoint_from_endpoint("tcp:127.0.0.1:50000?token=").is_err());
    assert!(tcp_endpoint_from_endpoint("tcp:192.0.2.10:50000?token=secret").is_err());
}

#[test]
fn tcp_endpoint_errors_redact_control_token() {
    let malformed = tcp_endpoint_from_endpoint("tcp:not-an-addr?token=secret-token")
        .unwrap_err()
        .to_string();
    assert!(malformed.contains("tcp:not-an-addr?token=<redacted>"));
    assert!(!malformed.contains("secret-token"));

    let non_loopback = tcp_endpoint_from_endpoint("tcp:192.0.2.10:50000?token=secret-token")
        .unwrap_err()
        .to_string();
    assert!(non_loopback.contains("tcp:192.0.2.10:50000?token=<redacted>"));
    assert!(!non_loopback.contains("secret-token"));
}

#[test]
fn control_probe_rejects_occupied_tcp_endpoint() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("tcp:{}?token=test-token", listener.local_addr().unwrap());

    let error = probe_endpoint_available(Some(&endpoint))
        .unwrap_err()
        .to_string();

    assert!(error.contains("NFS control endpoint"));
    assert!(error.contains("not bindable"));
}

#[test]
#[cfg(unix)]
fn control_probe_replaces_stale_unix_socket_before_bind() {
    const CHILD_ROOT: &str = "CRAB_VFS_TEST_STALE_SOCKET_CHILD";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let listener =
            std::os::unix::net::UnixListener::bind(PathBuf::from(root).join("stale.sock")).unwrap();
        drop(listener);
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("stale.sock");
    // Concurrent Git fixtures may fork while a listener is open, retaining
    // its fd until exec. Create the stale socket in an isolated process so
    // successful exit proves every listening descriptor has closed.
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "nfs_control::tests::control_probe_replaces_stale_unix_socket_before_bind",
            "--nocapture",
        ])
        .env(CHILD_ROOT, tmp.path())
        .output()
        .unwrap();
    assert!(
        child.status.success() && path.exists(),
        "stale socket setup: {}",
        String::from_utf8_lossy(&child.stderr)
    );
    let endpoint = format!("unix:{}", path.display());

    probe_endpoint_available(Some(&endpoint)).unwrap();

    assert!(!path.exists());
}

#[test]
#[cfg(unix)]
fn control_probe_replaces_empty_unix_placeholder_before_bind() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("placeholder.sock");
    std::fs::File::create(&path).unwrap();
    let endpoint = format!("unix:{}", path.display());

    probe_endpoint_available(Some(&endpoint)).unwrap();

    assert!(!path.exists());
}

#[test]
#[cfg(unix)]
fn control_probe_creates_private_unix_socket_directory() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let socket_dir = tmp.path().join("control");
    let socket_path = socket_dir.join("probe.sock");
    let endpoint = format!("unix:{}", socket_path.display());

    probe_endpoint_available(Some(&endpoint)).unwrap();

    let dir_mode = std::fs::metadata(&socket_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert!(!socket_path.exists());
}

#[test]
#[cfg(unix)]
fn control_probe_rejects_active_unix_socket() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("active.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let endpoint = format!("unix:{}", path.display());

    let error = probe_endpoint_available(Some(&endpoint))
        .unwrap_err()
        .to_string();

    assert!(error.contains("already has a listener"));
}

#[tokio::test]
#[cfg(unix)]
async fn control_server_reports_status_accepts_shutdown_and_removes_socket() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let mountpoint = tmp.path().join("view");
    let socket_dir = tmp.path().join("control");
    let socket_path = socket_dir.join("nfs-control.sock");
    let endpoint = format!("unix:{}", socket_path.display());
    let cancel = CancellationToken::new();
    let state = NfsControlState {
        shutdown: cancel.clone(),
        mountpoint: mountpoint.clone(),
        read_only: true,
        read_leases: ReadLeasePool::new(4, 4096),
        directory_pages: NfsDirectoryPageCache::new(4, 4096),
        write_journal: Arc::new(NfsWriteJournal::new()),
        protocol_stats: Arc::new(NfsProtocolStats::new()),
        engine: None,
        runtime: None,
        lifecycle: NfsMountLifecycleStatus {
            server_bind_ms: 3,
            native_mount_ms: 5,
            startup_ms: 8,
        },
    };
    let handle = bind_server(&endpoint)
        .await
        .unwrap()
        .spawn(state, cancel.clone());

    let status = status(&endpoint).await.unwrap();

    let dir_mode = std::fs::metadata(&socket_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert_eq!(status.mountpoint, mountpoint.display().to_string());
    assert!(status.read_only);
    assert_eq!(status.head_oid, None);
    assert_eq!(status.head_ref, None);
    assert_eq!(status.runtime.read_leases.entries, 0);
    assert_eq!(status.runtime.directory_pages.entries, 0);
    assert_eq!(status.runtime.directory_pages.hits, 0);
    assert_eq!(status.runtime.protocol.read_rpcs, 0);
    assert_eq!(status.runtime.vfs.read_at_calls, 0);
    assert_eq!(status.runtime.hydration.read_range_requests, 0);
    assert_eq!(status.runtime.write_journal.pending_paths, 0);
    assert_eq!(status.runtime.write_journal.sync_attempts, 0);
    assert_eq!(status.runtime.write_journal.last_sync_latency_ms, None);
    assert_eq!(status.runtime.lifecycle.server_bind_ms, 3);
    assert_eq!(status.runtime.lifecycle.native_mount_ms, 5);
    assert_eq!(status.runtime.lifecycle.startup_ms, 8);

    shutdown(&endpoint).await.unwrap();
    assert!(cancel.is_cancelled());
    handle.await.unwrap().unwrap();
    assert!(!socket_path.exists());
}

#[tokio::test]
async fn tcp_control_server_requires_token_and_accepts_shutdown() {
    let tmp = tempfile::tempdir().unwrap();
    let mountpoint = tmp.path().join("view");
    let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = format!("tcp:{addr}?token=test-token");
    let cancel = CancellationToken::new();
    let state = NfsControlState {
        shutdown: cancel.clone(),
        mountpoint: mountpoint.clone(),
        read_only: true,
        read_leases: ReadLeasePool::new(4, 4096),
        directory_pages: NfsDirectoryPageCache::new(4, 4096),
        write_journal: Arc::new(NfsWriteJournal::new()),
        protocol_stats: Arc::new(NfsProtocolStats::new()),
        engine: None,
        runtime: None,
        lifecycle: NfsMountLifecycleStatus::default(),
    };
    let handle = tokio::spawn(run_tcp_listener(
        listener,
        "test-token".to_owned(),
        state,
        cancel.clone(),
    ));

    let rejected = request(&format!("tcp:{addr}?token=wrong"), &NfsControlRequest::Ping)
        .await
        .unwrap();
    assert!(!rejected.ok);
    assert_eq!(
        rejected.error.as_deref(),
        Some("unauthorized NFS control request")
    );

    let status = status(&endpoint).await.unwrap();

    assert_eq!(status.mountpoint, mountpoint.display().to_string());
    assert!(status.read_only);
    assert_eq!(status.runtime.read_leases.entries, 0);
    assert_eq!(status.runtime.directory_pages.entries, 0);
    assert_eq!(status.runtime.lifecycle, NfsMountLifecycleStatus::default());

    shutdown(&endpoint).await.unwrap();
    assert!(cancel.is_cancelled());
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn tcp_control_deadline_includes_stalled_writes() {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("tcp:{}?token=test-token", listener.local_addr().unwrap());
    assert_stalled_write_times_out(&endpoint).await;
}

#[tokio::test]
async fn control_response_timeout_closes_connection() {
    use tokio::io::AsyncReadExt;

    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("tcp:{}?token=test-token", listener.local_addr().unwrap());
    let (response, received) = tokio::join!(
        request_with_timeout(
            &endpoint,
            &NfsControlRequest::Ping,
            Duration::from_millis(100),
        ),
        tokio::time::timeout(Duration::from_secs(3), async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).await.unwrap();
            serde_json::from_slice::<NfsTcpControlRequest>(&bytes).unwrap()
        }),
    );
    assert!(matches!(response, Err(CrabError::Internal(message)) if message.contains("timed out")));
    assert_eq!(received.unwrap().request, NfsControlRequest::Ping);
}

#[cfg(unix)]
#[tokio::test]
async fn unix_control_deadline_includes_stalled_writes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("control.sock");
    let _listener = tokio::net::UnixListener::bind(&path).unwrap();
    assert_stalled_write_times_out(&format!("unix:{}", path.display())).await;
}

async fn assert_stalled_write_times_out(endpoint: &str) {
    // Exceed the socket buffers while the listener deliberately never reads.
    // A response-only timeout cannot interrupt the pending request write.
    let request = NfsControlRequest::Commit {
        message: "x".repeat(8 * 1024 * 1024),
        push: false,
    };
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        request_with_timeout(endpoint, &request, Duration::from_millis(100)),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(CrabError::Internal(message)) if message.contains("timed out")));
}
