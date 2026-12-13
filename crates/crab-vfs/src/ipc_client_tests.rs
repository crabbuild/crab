use super::*;
use crate::ipc_protocol::{IpcRequest, IpcResponse};

#[test]
fn serialize_mount_request_for_ipc() {
    let req = IpcRequest::Mount {
        remote: "crab://bucket/repo".to_owned(),
        mountpoint: "/mnt/view".to_owned(),
        r#ref: "main".to_owned(),
        read_only: false,
        no_refresh: true,
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains(r#""op":"mount""#));
    assert!(json.contains(r#""remote":"crab://bucket/repo""#));
    assert!(json.contains(r#""no_refresh":true"#));

    // Verify it can be deserialized back.
    let parsed: IpcRequest = serde_json::from_str(&json).unwrap();
    let reserialized = serde_json::to_string(&parsed).unwrap();
    assert_eq!(json, reserialized);
}

#[test]
fn serialize_unmount_request_for_ipc() {
    let req = IpcRequest::Unmount {
        mountpoint: "/mnt/view".to_owned(),
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains(r#""op":"unmount""#));
    assert!(json.contains(r#""mountpoint":"/mnt/view""#));
}

#[test]
fn serialize_list_request_for_ipc() {
    let req = IpcRequest::List;
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains(r#""op":"list""#));
}

#[test]
fn serialize_status_request_for_ipc() {
    let req = IpcRequest::Status {
        mountpoint: "/mnt/view".to_owned(),
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains(r#""op":"status""#));
}

#[test]
fn serialize_refresh_request_for_ipc() {
    let req = IpcRequest::Refresh {
        mountpoint: "/mnt/view".to_owned(),
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains(r#""op":"refresh""#));
}

#[test]
fn serialize_switch_ref_request_for_ipc() {
    let req = IpcRequest::SwitchRef {
        mountpoint: "/mnt/view".to_owned(),
        r#ref: "feature-branch".to_owned(),
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains(r#""op":"switch_ref""#));
    assert!(json.contains(r#""ref":"feature-branch""#));
}

#[test]
fn serialize_invalidate_request_for_ipc() {
    let req = IpcRequest::Invalidate {
        mountpoint: "/mnt/view".to_owned(),
        paths: vec!["models/model.bin".to_owned()],
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains(r#""op":"invalidate""#));
    assert!(json.contains(r#""paths":["models/model.bin"]"#));
}

#[test]
fn serialize_diff_overlay_request_for_ipc() {
    let req = IpcRequest::DiffOverlay {
        mountpoint: "/mnt/view".to_owned(),
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains(r#""op":"diff_overlay""#));
    assert!(json.contains(r#""mountpoint":"/mnt/view""#));
}

#[test]
fn serialize_reset_overlay_request_for_ipc() {
    let req = IpcRequest::ResetOverlay {
        mountpoint: "/mnt/view".to_owned(),
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains(r#""op":"reset_overlay""#));
    assert!(json.contains(r#""mountpoint":"/mnt/view""#));
}

#[test]
fn serialize_commit_overlay_request_for_ipc() {
    let req = IpcRequest::CommitOverlay {
        mountpoint: "/mnt/view".to_owned(),
        message: "mounted commit".to_owned(),
        push: true,
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains(r#""op":"commit_overlay""#));
    assert!(json.contains(r#""message":"mounted commit""#));
    assert!(json.contains(r#""push":true"#));
}

#[test]
fn parse_success_response() {
    let json = r#"{"ok":true}"#;
    let resp: IpcResponse = serde_json::from_str(json).unwrap();
    assert!(resp.ok);
    assert!(resp.error.is_none());
}

#[test]
fn parse_error_response() {
    let json = r#"{"ok":false,"error":"mount not found"}"#;
    let resp: IpcResponse = serde_json::from_str(json).unwrap();
    assert!(!resp.ok);
    assert_eq!(resp.error.as_deref(), Some("mount not found"));
}

#[test]
fn parse_mount_response() {
    let json = r#"{"ok":true,"mountpoint":"/mnt/view","pid":12345,"head_oid":"abc123"}"#;
    let resp: IpcResponse = serde_json::from_str(json).unwrap();
    assert!(resp.ok);
    assert_eq!(resp.mountpoint.as_deref(), Some("/mnt/view"));
    assert_eq!(resp.pid, Some(12345));
    assert_eq!(resp.head_oid.as_deref(), Some("abc123"));
}

#[test]
fn parse_list_response() {
    let json = r#"{"ok":true,"mounts":[{"mountpoint":"/mnt/a","remote":"crab://b/r","ref":"main","read_only":false}]}"#;
    let resp: IpcResponse = serde_json::from_str(json).unwrap();
    assert!(resp.ok);
    let mounts = resp.mounts.unwrap();
    assert_eq!(mounts.len(), 1);
    assert_eq!(mounts[0].mountpoint, "/mnt/a");
    assert_eq!(mounts[0].remote, "crab://b/r");
}

#[test]
fn parse_status_response() {
    let json = r#"{"ok":true,"status":{"mountpoint":"/mnt/a","remote":"crab://b/r","ref":"main","read_only":false,"head_oid":"def456","pid":12345}}"#;
    let resp: IpcResponse = serde_json::from_str(json).unwrap();
    assert!(resp.ok);
    let status = resp.status.unwrap();
    assert_eq!(status.mountpoint, "/mnt/a");
    assert_eq!(status.head_oid.as_deref(), Some("def456"));
    assert_eq!(status.pid, Some(12345));
}

#[test]
fn default_socket_path_contains_daemon_sock() {
    // This test may fail if HOME is not set, but that's fine for CI.
    if std::env::var("HOME").is_ok() {
        let path = default_socket_path().unwrap();
        assert!(path.ends_with("daemon.sock"));
        assert!(path.to_string_lossy().contains(".crab/mounts"));
    }
}

#[test]
fn ipc_client_error_display() {
    let err = IpcClientError::CoordinatorUnavailable {
        path: PathBuf::from("/tmp/daemon.sock"),
        elapsed: Duration::from_secs(5),
    };
    let msg = err.to_string();
    assert!(msg.contains("coordinator not available"));
    assert!(msg.contains("/tmp/daemon.sock"));
}

#[test]
fn ipc_client_error_converts_to_crab_error() {
    let err = IpcClientError::OperationFailed("test error".to_owned());
    let crab_err: CrabError = err.into();
    let msg = crab_err.to_string();
    assert!(msg.contains("test error"));
}

#[test]
fn ipc_error_conversion_retains_transport_source() {
    let error =
        IpcClientError::ReadFailed(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
    let CrabError::Io(error) = CrabError::from(error) else {
        panic!("IPC error must retain its source");
    };
    let client = error
        .get_ref()
        .and_then(|source| source.downcast_ref::<IpcClientError>())
        .unwrap();
    let source = std::error::Error::source(client)
        .and_then(|source| source.downcast_ref::<std::io::Error>())
        .unwrap();
    assert_eq!(source.kind(), std::io::ErrorKind::ConnectionReset);
}

#[tokio::test]
async fn client_connect_fails_on_missing_socket() {
    let tmp = tempfile::tempdir().unwrap();
    let socket_path = tmp.path().join("nonexistent.sock");

    let result = IpcClient::connect(&socket_path).await;
    assert!(result.is_err());

    match result.unwrap_err() {
        IpcClientError::ConnectionFailed { path, .. } => {
            assert_eq!(path, socket_path);
        }
        other => panic!("expected ConnectionFailed, got: {other:?}"),
    }
}

#[tokio::test]
#[cfg(feature = "fuse")]
async fn connect_or_spawn_preserves_connection_path_errors() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("file");
    std::fs::write(&file, "occupied").unwrap();
    for path in [PathBuf::from("invalid\0socket"), file.join("daemon.sock")] {
        let expected = match IpcClient::connect(&path).await.unwrap_err() {
            IpcClientError::ConnectionFailed { source, .. } => source.kind(),
            error => panic!("unexpected connect error: {error}"),
        };
        let result = IpcClient::connect_or_spawn(&path, &file).await;
        assert!(
            matches!(result, Err(IpcClientError::ConnectionFailed { source, .. })
            if source.kind() == expected)
        );
    }
}

#[tokio::test]
#[cfg(feature = "fuse")]
async fn connect_or_spawn_leaves_socket_cleanup_to_coordinator() {
    for socket in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("daemon.sock");
        if socket {
            drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        } else {
            std::fs::write(&path, "").unwrap();
        }
        let executable = directory.path().join("missing-coordinator");
        let result = IpcClient::connect_or_spawn(&path, &executable).await;
        assert!(matches!(result, Err(IpcClientError::SpawnFailed(_))));
        assert!(
            path.exists(),
            "a client without the daemon lock must not unlink the path"
        );
    }
}

#[tokio::test]
#[cfg(feature = "fuse")]
async fn client_send_and_receive() {
    use std::sync::Arc;
    use tokio::sync::Mutex;

    let tmp = tempfile::tempdir().unwrap();
    let socket_path = tmp.path().join("test.sock");

    // Set up a minimal coordinator for the IPC server.
    let config = crate::coordinator::CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());
    let coordinator = crate::coordinator::Coordinator::start(config, None).unwrap();
    let cancel_token = coordinator.cancel_token().clone();
    let coordinator = Arc::new(Mutex::new(coordinator));

    let server = crate::ipc_server::IpcServer::new(
        Arc::clone(&coordinator),
        socket_path.clone(),
        cancel_token.clone(),
    );

    // Spawn the server.
    let _server_handle = tokio::spawn(async move { server.run().await });

    // Give the server time to bind.
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Connect as a client.
    let mut client = IpcClient::connect(&socket_path).await.unwrap();

    // Send a list request.
    let response = client.send(&IpcRequest::List).await.unwrap();
    assert!(response.ok);
    assert!(response.mounts.is_some());
    assert!(response.mounts.unwrap().is_empty());

    // Send a status request for a non-existent mount.
    let response = client
        .send(&IpcRequest::Status {
            mountpoint: "/mnt/nonexistent".to_owned(),
        })
        .await
        .unwrap();
    assert!(!response.ok);
    assert!(response.error.unwrap().contains("mount not found"));

    // A complete application error preserves framing for the next request.
    assert!(client.send(&IpcRequest::List).await.unwrap().ok);

    // Clean up.
    cancel_token.cancel();
}

#[tokio::test]
async fn client_deadline_includes_stalled_write() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("control.sock");
    let _listener = tokio::net::UnixListener::bind(&path).unwrap();
    let mut client = IpcClient::connect(&path).await.unwrap();
    // Saturate socket buffers without letting the coordinator read.
    let request = IpcRequest::CommitOverlay {
        mountpoint: "/view".to_owned(),
        message: "x".repeat(8 * 1024 * 1024),
        push: false,
    };
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        client.send_with_timeout(&request, Duration::from_millis(100)),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(IpcClientError::RequestTimeout(_))));
}

#[tokio::test]
async fn client_interrupted_exchange_closes_connection() {
    for timed_out in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let mut client = IpcClient::connect(&path).await.unwrap();
        let (peer, _) = listener.accept().await.unwrap();
        let mut lines = BufReader::new(peer).lines();
        let mut exchange =
            Box::pin(client.send_with_timeout(&IpcRequest::Ping, Duration::from_millis(100)));
        tokio::select! {
            result = &mut exchange => panic!("exchange ended before the peer read: {result:?}"),
            request = lines.next_line() => {
                assert!(request.unwrap().is_some());
            }
        }
        if timed_out {
            assert!(matches!(
                exchange.await,
                Err(IpcClientError::RequestTimeout(_))
            ));
        } else {
            drop(exchange);
        }

        let eof = tokio::time::timeout(Duration::from_secs(1), lines.next_line())
            .await
            .unwrap()
            .unwrap();
        assert!(
            eof.is_none(),
            "interruption must close the uncertain exchange"
        );
        let retry = client.send(&IpcRequest::List).await;
        assert!(matches!(retry, Err(IpcClientError::SendFailed(error))
            if error.kind() == std::io::ErrorKind::NotConnected));
    }
}

#[tokio::test]
async fn client_invalid_response_closes_connection() {
    use tokio::io::AsyncReadExt;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("control.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let mut client = IpcClient::connect(&path).await.unwrap();
    let (mut peer, _) = listener.accept().await.unwrap();
    peer.write_all(b"{broken}\n").await.unwrap();

    let result = client.send(&IpcRequest::Ping).await;
    assert!(matches!(result, Err(IpcClientError::ParseFailed(_))));
    let mut received = Vec::new();
    tokio::time::timeout(Duration::from_secs(1), peer.read_to_end(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert!(!received.is_empty());
}

#[tokio::test]
#[cfg(feature = "fuse")]
async fn connect_or_spawn_refuses_to_remove_regular_file() {
    let tmp = tempfile::tempdir().unwrap();
    let socket_path = tmp.path().join("daemon.sock");

    // Create a regular file with content (not a stale socket artifact).
    std::fs::write(&socket_path, "important-data").unwrap();
    assert!(socket_path.exists());

    // connect_or_spawn should refuse to remove a regular file with content
    // and preserve it.
    let executable = tmp.path().join("missing-coordinator");
    let result = IpcClient::connect_or_spawn(&socket_path, &executable).await;
    assert!(result.is_err());

    // The regular file should still exist.
    assert!(
        socket_path.exists(),
        "regular file at socket path should not be removed"
    );
}
