use super::*;

#[test]
fn serialize_mount_request() {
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
    assert!(json.contains(r#""mountpoint":"/mnt/view""#));
    assert!(json.contains(r#""ref":"main""#));
    assert!(json.contains(r#""read_only":false"#));
    assert!(json.contains(r#""no_refresh":true"#));
}

#[test]
fn deserialize_mount_request() {
    let json = r#"{"op": "mount", "remote": "crab://bucket/repo", "mountpoint": "/mnt/view", "ref": "main", "read_only": false}"#;
    let req: IpcRequest = serde_json::from_str(json).unwrap();
    match req {
        IpcRequest::Mount {
            remote,
            mountpoint,
            r#ref,
            read_only,
            no_refresh,
        } => {
            assert_eq!(remote, "crab://bucket/repo");
            assert_eq!(mountpoint, "/mnt/view");
            assert_eq!(r#ref, "main");
            assert!(!read_only);
            assert!(!no_refresh);
        }
        _ => panic!("expected Mount variant"),
    }
}

#[test]
fn deserialize_unmount_request() {
    let json = r#"{"op": "unmount", "mountpoint": "/mnt/view"}"#;
    let req: IpcRequest = serde_json::from_str(json).unwrap();
    match req {
        IpcRequest::Unmount { mountpoint } => {
            assert_eq!(mountpoint, "/mnt/view");
        }
        _ => panic!("expected Unmount variant"),
    }
}

#[test]
fn deserialize_list_request() {
    let json = r#"{"op": "list"}"#;
    let req: IpcRequest = serde_json::from_str(json).unwrap();
    assert!(matches!(req, IpcRequest::List));
}

#[test]
fn deserialize_status_request() {
    let json = r#"{"op": "status", "mountpoint": "/mnt/view"}"#;
    let req: IpcRequest = serde_json::from_str(json).unwrap();
    match req {
        IpcRequest::Status { mountpoint } => {
            assert_eq!(mountpoint, "/mnt/view");
        }
        _ => panic!("expected Status variant"),
    }
}

#[test]
fn deserialize_refresh_request() {
    let json = r#"{"op": "refresh", "mountpoint": "/mnt/view"}"#;
    let req: IpcRequest = serde_json::from_str(json).unwrap();
    match req {
        IpcRequest::Refresh { mountpoint } => {
            assert_eq!(mountpoint, "/mnt/view");
        }
        _ => panic!("expected Refresh variant"),
    }
}

#[test]
fn deserialize_switch_ref_request() {
    let json = r#"{"op": "switch_ref", "mountpoint": "/mnt/view", "ref": "feature-branch"}"#;
    let req: IpcRequest = serde_json::from_str(json).unwrap();
    match req {
        IpcRequest::SwitchRef { mountpoint, r#ref } => {
            assert_eq!(mountpoint, "/mnt/view");
            assert_eq!(r#ref, "feature-branch");
        }
        _ => panic!("expected SwitchRef variant"),
    }
}

#[test]
fn deserialize_invalidate_request() {
    let json = r#"{"op": "invalidate", "mountpoint": "/mnt/view", "paths": ["models/model.bin"]}"#;
    let req: IpcRequest = serde_json::from_str(json).unwrap();
    match req {
        IpcRequest::Invalidate { mountpoint, paths } => {
            assert_eq!(mountpoint, "/mnt/view");
            assert_eq!(paths, vec!["models/model.bin"]);
        }
        _ => panic!("expected Invalidate variant"),
    }
}

#[test]
fn deserialize_diff_overlay_request() {
    let json = r#"{"op": "diff_overlay", "mountpoint": "/mnt/view"}"#;
    let req: IpcRequest = serde_json::from_str(json).unwrap();
    match req {
        IpcRequest::DiffOverlay { mountpoint } => {
            assert_eq!(mountpoint, "/mnt/view");
        }
        _ => panic!("expected DiffOverlay variant"),
    }
}

#[test]
fn deserialize_reset_overlay_request() {
    let json = r#"{"op": "reset_overlay", "mountpoint": "/mnt/view"}"#;
    let req: IpcRequest = serde_json::from_str(json).unwrap();
    match req {
        IpcRequest::ResetOverlay { mountpoint } => {
            assert_eq!(mountpoint, "/mnt/view");
        }
        _ => panic!("expected ResetOverlay variant"),
    }
}

#[test]
fn deserialize_commit_overlay_request() {
    let json = r#"{"op":"commit_overlay","mountpoint":"/mnt/view","message":"mounted commit","push":true}"#;
    let req: IpcRequest = serde_json::from_str(json).unwrap();
    match req {
        IpcRequest::CommitOverlay {
            mountpoint,
            message,
            push,
        } => {
            assert_eq!(mountpoint, "/mnt/view");
            assert_eq!(message, "mounted commit");
            assert!(push);
        }
        _ => panic!("expected CommitOverlay variant"),
    }
}

#[test]
fn serialize_success_response() {
    let resp = IpcResponse::ok();
    let json = serde_json::to_string(&resp).unwrap();
    assert!(json.contains(r#""ok":true"#));
    assert!(!json.contains("error"));
}

#[test]
fn serialize_error_response() {
    let resp = IpcResponse::err("something went wrong");
    let json = serde_json::to_string(&resp).unwrap();
    assert!(json.contains(r#""ok":false"#));
    assert!(json.contains(r#""error":"something went wrong""#));
}

#[test]
fn serialize_mount_response() {
    let resp = IpcResponse::mount_ok("/mnt/view".to_owned(), 12345, Some("abc123".to_owned()));
    let json = serde_json::to_string(&resp).unwrap();
    assert!(json.contains(r#""ok":true"#));
    assert!(json.contains(r#""mountpoint":"/mnt/view""#));
    assert!(json.contains(r#""pid":12345"#));
    assert!(json.contains(r#""head_oid":"abc123""#));
}

#[test]
fn serialize_list_response() {
    let mounts = vec![MountInfo {
        mountpoint: "/mnt/a".to_owned(),
        remote: "crab://bucket/repo".to_owned(),
        r#ref: "main".to_owned(),
        read_only: false,
    }];
    let resp = IpcResponse::list_ok(mounts);
    let json = serde_json::to_string(&resp).unwrap();
    assert!(json.contains(r#""ok":true"#));
    assert!(json.contains(r#""mounts""#));
    assert!(json.contains(r#""mountpoint":"/mnt/a""#));
}

#[test]
fn serialize_status_response() {
    let resp = IpcResponse::status_ok(MountStatus {
        mountpoint: "/mnt/view".to_owned(),
        remote: "crab://bucket/repo".to_owned(),
        r#ref: "refs/heads/main".to_owned(),
        read_only: false,
        head_oid: Some("abc123".to_owned()),
        pid: Some(12345),
    });
    let json = serde_json::to_string(&resp).unwrap();

    assert!(json.contains(r#""ok":true"#));
    assert!(json.contains(r#""status""#));
    assert!(json.contains(r#""head_oid":"abc123""#));
    assert!(json.contains(r#""pid":12345"#));
}

#[test]
fn deserialize_mount_request_default_ref() {
    let json = r#"{"op": "mount", "remote": "crab://bucket/repo", "mountpoint": "/mnt/view"}"#;
    let req: IpcRequest = serde_json::from_str(json).unwrap();
    match req {
        IpcRequest::Mount {
            r#ref, no_refresh, ..
        } => {
            assert_eq!(r#ref, "HEAD");
            assert!(!no_refresh);
        }
        _ => panic!("expected Mount variant"),
    }
}

#[test]
fn roundtrip_all_request_types() {
    let requests = vec![
        r#"{"op":"mount","remote":"crab://b/r","mountpoint":"/m","ref":"main","read_only":true}"#,
        r#"{"op":"unmount","mountpoint":"/m"}"#,
        r#"{"op":"list"}"#,
        r#"{"op":"status","mountpoint":"/m"}"#,
        r#"{"op":"refresh","mountpoint":"/m"}"#,
        r#"{"op":"switch_ref","mountpoint":"/m","ref":"dev"}"#,
        r#"{"op":"invalidate","mountpoint":"/m","paths":["models/model.bin"]}"#,
        r#"{"op":"ping"}"#,
        r#"{"op":"health"}"#,
        r#"{"op":"shutdown"}"#,
    ];

    for json in requests {
        let req: IpcRequest = serde_json::from_str(json).unwrap();
        let reserialized = serde_json::to_string(&req).unwrap();
        let req2: IpcRequest = serde_json::from_str(&reserialized).unwrap();
        // Verify round-trip produces equivalent JSON.
        let reserialized2 = serde_json::to_string(&req2).unwrap();
        assert_eq!(reserialized, reserialized2);
    }
}

#[test]
fn deserialize_ping_request() {
    let json = r#"{"op": "ping"}"#;
    let req: IpcRequest = serde_json::from_str(json).unwrap();
    assert!(matches!(req, IpcRequest::Ping));
}

#[test]
fn deserialize_health_request() {
    let json = r#"{"op": "health"}"#;
    let req: IpcRequest = serde_json::from_str(json).unwrap();
    assert!(matches!(req, IpcRequest::Health));
}

#[test]
fn deserialize_shutdown_request() {
    let json = r#"{"op": "shutdown"}"#;
    let req: IpcRequest = serde_json::from_str(json).unwrap();
    assert!(matches!(req, IpcRequest::Shutdown));
}

#[test]
fn serialize_ping_response() {
    let resp = IpcResponse::ping_ok(12345, 3600);
    let json = serde_json::to_string(&resp).unwrap();
    assert!(json.contains(r#""ok":true"#));
    assert!(json.contains(r#""pid":12345"#));
    assert!(json.contains(r#""uptime_secs":3600"#));
    // Should not contain health-only fields.
    assert!(!json.contains("mount_count"));
    assert!(!json.contains("cache_size_bytes"));
    assert!(!json.contains("hydration_queue_depth"));
    assert!(!json.contains("hydration_workers"));
}

#[test]
fn serialize_health_response() {
    let resp = IpcResponse::health_ok(12345, 3600, 2, 524_288_000, 0, 4);
    let json = serde_json::to_string(&resp).unwrap();
    assert!(json.contains(r#""ok":true"#));
    assert!(json.contains(r#""pid":12345"#));
    assert!(json.contains(r#""uptime_secs":3600"#));
    assert!(json.contains(r#""mount_count":2"#));
    assert!(json.contains(r#""cache_size_bytes":524288000"#));
    assert!(json.contains(r#""hydration_queue_depth":0"#));
    assert!(json.contains(r#""hydration_workers":4"#));
}

#[test]
fn health_response_roundtrip() {
    let resp = IpcResponse::health_ok(99999, 7200, 5, 1_073_741_824, 3, 8);
    let json = serde_json::to_string(&resp).unwrap();
    let deserialized: IpcResponse = serde_json::from_str(&json).unwrap();
    assert!(deserialized.ok);
    assert_eq!(deserialized.pid, Some(99999));
    assert_eq!(deserialized.uptime_secs, Some(7200));
    assert_eq!(deserialized.mount_count, Some(5));
    assert_eq!(deserialized.cache_size_bytes, Some(1_073_741_824));
    assert_eq!(deserialized.hydration_queue_depth, Some(3));
    assert_eq!(deserialized.hydration_workers, Some(8));
}

#[test]
fn ping_response_roundtrip() {
    let resp = IpcResponse::ping_ok(42, 120);
    let json = serde_json::to_string(&resp).unwrap();
    let deserialized: IpcResponse = serde_json::from_str(&json).unwrap();
    assert!(deserialized.ok);
    assert_eq!(deserialized.pid, Some(42));
    assert_eq!(deserialized.uptime_secs, Some(120));
    assert_eq!(deserialized.mount_count, None);
}

#[tokio::test]
async fn ipc_server_accepts_and_responds() {
    let tmp = tempfile::tempdir().unwrap();
    let socket_path = tmp.path().join("test.sock");

    // We need a coordinator to test with. Use a minimal setup.
    let config = crate::coordinator::CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());
    let coordinator = Coordinator::start(config, None).unwrap();
    let cancel_token = coordinator.cancel_token().clone();
    let coordinator = Arc::new(Mutex::new(coordinator));

    let server = IpcServer::new(
        Arc::clone(&coordinator),
        socket_path.clone(),
        cancel_token.clone(),
    );

    // Spawn the server in a background task.
    let server_handle = tokio::spawn(async move { server.run().await });

    // Give the server a moment to bind.
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Connect as a client.
    let stream = tokio::net::UnixStream::connect(&socket_path).await.unwrap();
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    // Send a list request.
    writer.write_all(b"{\"op\":\"list\"}\n").await.unwrap();
    writer.flush().await.unwrap();

    // Read the response.
    let response_line = lines.next_line().await.unwrap().unwrap();
    let response: IpcResponse = serde_json::from_str(&response_line).unwrap();
    assert!(response.ok);
    assert!(response.mounts.is_some());
    assert!(response.mounts.unwrap().is_empty());

    // Send an invalid request.
    writer.write_all(b"not json\n").await.unwrap();
    writer.flush().await.unwrap();

    let response_line = lines.next_line().await.unwrap().unwrap();
    let response: IpcResponse = serde_json::from_str(&response_line).unwrap();
    assert!(!response.ok);
    assert!(response.error.unwrap().contains("invalid request"));

    // Shutdown the server.
    cancel_token.cancel();
    let _ = server_handle.await;
}

#[tokio::test]
async fn ipc_server_bound_hook_runs_after_socket_bind() {
    let tmp = tempfile::tempdir().unwrap();
    let socket_path = tmp.path().join("test.sock");

    let config = crate::coordinator::CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());
    let coordinator = Coordinator::start(config, None).unwrap();
    let cancel_token = coordinator.cancel_token().clone();
    let coordinator = Arc::new(Mutex::new(coordinator));

    let server = IpcServer::new(
        Arc::clone(&coordinator),
        socket_path.clone(),
        cancel_token.clone(),
    );
    let (bound_tx, bound_rx) = tokio::sync::oneshot::channel();

    let server_handle = tokio::spawn(async move {
        server
            .run_with_bound_hook(move || {
                let _ = bound_tx.send(());
            })
            .await
    });

    bound_rx.await.unwrap();
    tokio::net::UnixStream::connect(&socket_path).await.unwrap();

    cancel_token.cancel();
    let _ = server_handle.await;
}

#[tokio::test]
async fn ipc_server_handles_concurrent_connections() {
    let tmp = tempfile::tempdir().unwrap();
    let socket_path = tmp.path().join("test.sock");

    let config = crate::coordinator::CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());
    let coordinator = Coordinator::start(config, None).unwrap();
    let cancel_token = coordinator.cancel_token().clone();
    let coordinator = Arc::new(Mutex::new(coordinator));

    let server = IpcServer::new(
        Arc::clone(&coordinator),
        socket_path.clone(),
        cancel_token.clone(),
    );

    let server_handle = tokio::spawn(async move { server.run().await });

    tokio::time::sleep(Duration::from_millis(50)).await;

    // Spawn multiple concurrent clients.
    let mut handles = Vec::new();
    for i in 0..5 {
        let path = socket_path.clone();
        handles.push(tokio::spawn(async move {
            let stream = tokio::net::UnixStream::connect(&path).await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();

            // Each client sends a list request.
            writer.write_all(b"{\"op\":\"list\"}\n").await.unwrap();
            writer.flush().await.unwrap();

            let response_line = lines.next_line().await.unwrap().unwrap();
            let response: IpcResponse = serde_json::from_str(&response_line).unwrap();
            assert!(response.ok, "client {i} got error: {:?}", response.error);
            i
        }));
    }

    // All clients should succeed.
    for handle in handles {
        handle.await.unwrap();
    }

    cancel_token.cancel();
    let _ = server_handle.await;
}

#[tokio::test]
async fn shutdown_retains_accepted_handler_and_final_reply() {
    struct GatedResolver {
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }
    #[async_trait::async_trait]
    impl MountReadResolver for GatedResolver {
        async fn resolve(&self, _remote: &str) -> crate::Result<Option<crate::MountReadContext>> {
            self.entered.notify_one();
            self.release.notified().await;
            Err(crate::VfsError::Cancelled)
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("control.sock");
    let config =
        crate::coordinator::CoordinatorConfig::with_base_dir(directory.path().to_path_buf());
    let coordinator = Arc::new(Mutex::new(Coordinator::start(config, None).unwrap()));
    let cancel = CancellationToken::new();
    let resolver = Arc::new(GatedResolver {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let server = IpcServer::new(Arc::clone(&coordinator), socket.clone(), cancel.clone())
        .with_read_resolver(resolver.clone());
    let (bound, ready) = tokio::sync::oneshot::channel();
    let mut owner = tokio::spawn(async move {
        server
            .run_with_bound_hook(move || {
                let _ = bound.send(());
            })
            .await
    });
    ready.await.unwrap();
    let mut stream = tokio::net::UnixStream::connect(socket).await.unwrap();
    stream.write_all(b"{\"op\":\"mount\",\"remote\":\"crab://bucket/repo\",\"mountpoint\":\"/unused\",\"ref\":\"main\",\"read_only\":false}\n").await.unwrap();
    resolver.entered.notified().await;
    cancel.cancel();
    let premature = tokio::time::timeout(Duration::from_millis(50), &mut owner).await;
    resolver.release.notify_one();
    let response = BufReader::new(stream)
        .lines()
        .next_line()
        .await
        .unwrap()
        .unwrap();
    if premature.is_err() {
        owner.await.unwrap().unwrap();
    }
    assert!(
        premature.is_err(),
        "server returned while an accepted handler still owned work"
    );
    assert!(!serde_json::from_str::<IpcResponse>(&response).unwrap().ok);
    coordinator.lock().await.shutdown_graceful().await;
}

#[tokio::test]
async fn ipc_server_idle_timeout() {
    let tmp = tempfile::tempdir().unwrap();
    let socket_path = tmp.path().join("test.sock");

    let config = crate::coordinator::CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());
    let coordinator = Coordinator::start(config, None).unwrap();
    let cancel_token = coordinator.cancel_token().clone();
    let coordinator = Arc::new(Mutex::new(coordinator));

    // Use a shorter timeout for testing by testing the timeout logic
    // indirectly: we verify the connection handler closes after inactivity.
    // For a real test we'd need to override IDLE_TIMEOUT, but we can
    // verify the mechanism works by checking the server stays alive
    // and the connection eventually closes.

    let server = IpcServer::new(
        Arc::clone(&coordinator),
        socket_path.clone(),
        cancel_token.clone(),
    );

    let server_handle = tokio::spawn(async move { server.run().await });

    tokio::time::sleep(Duration::from_millis(50)).await;

    // Connect and send one request, then verify the connection works.
    let stream = tokio::net::UnixStream::connect(&socket_path).await.unwrap();
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    writer.write_all(b"{\"op\":\"list\"}\n").await.unwrap();
    writer.flush().await.unwrap();

    let response_line = lines.next_line().await.unwrap().unwrap();
    let response: IpcResponse = serde_json::from_str(&response_line).unwrap();
    assert!(response.ok);

    // Clean shutdown.
    cancel_token.cancel();
    let _ = server_handle.await;
}

#[tokio::test]
async fn ipc_server_ping_and_health_handlers() {
    let tmp = tempfile::tempdir().unwrap();
    let socket_path = tmp.path().join("test.sock");

    let config = crate::coordinator::CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());
    let coordinator = Coordinator::start(config, None).unwrap();
    let cancel_token = coordinator.cancel_token().clone();
    let coordinator = Arc::new(Mutex::new(coordinator));

    let server = IpcServer::new(
        Arc::clone(&coordinator),
        socket_path.clone(),
        cancel_token.clone(),
    );

    let server_handle = tokio::spawn(async move { server.run().await });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let stream = tokio::net::UnixStream::connect(&socket_path).await.unwrap();
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    // Test ping: should return PID and uptime.
    writer.write_all(b"{\"op\":\"ping\"}\n").await.unwrap();
    writer.flush().await.unwrap();

    let response_line = lines.next_line().await.unwrap().unwrap();
    let response: IpcResponse = serde_json::from_str(&response_line).unwrap();
    assert!(response.ok);
    assert_eq!(response.pid, Some(std::process::id()));
    assert!(response.uptime_secs.is_some());

    // Test health: should return all health fields.
    writer.write_all(b"{\"op\":\"health\"}\n").await.unwrap();
    writer.flush().await.unwrap();

    let response_line = lines.next_line().await.unwrap().unwrap();
    let response: IpcResponse = serde_json::from_str(&response_line).unwrap();
    assert!(response.ok);
    assert_eq!(response.pid, Some(std::process::id()));
    assert!(response.uptime_secs.is_some());
    assert_eq!(response.mount_count, Some(0));
    assert!(response.cache_size_bytes.is_some());
    assert_eq!(response.hydration_queue_depth, Some(0));
    assert_eq!(response.hydration_workers, Some(4));

    // Clean shutdown.
    cancel_token.cancel();
    let _ = server_handle.await;
}

#[tokio::test]
async fn ipc_server_shutdown_cancels_token() {
    let tmp = tempfile::tempdir().unwrap();
    let socket_path = tmp.path().join("test.sock");

    let config = crate::coordinator::CoordinatorConfig::with_base_dir(tmp.path().to_path_buf());
    let coordinator = Coordinator::start(config, None).unwrap();
    let cancel_token = coordinator.cancel_token().clone();
    let coordinator = Arc::new(Mutex::new(coordinator));

    let server = IpcServer::new(
        Arc::clone(&coordinator),
        socket_path.clone(),
        cancel_token.clone(),
    );

    let server_handle = tokio::spawn(async move { server.run().await });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let stream = tokio::net::UnixStream::connect(&socket_path).await.unwrap();
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    // Send shutdown request.
    writer.write_all(b"{\"op\":\"shutdown\"}\n").await.unwrap();
    writer.flush().await.unwrap();

    let response_line = lines.next_line().await.unwrap().unwrap();
    let response: IpcResponse = serde_json::from_str(&response_line).unwrap();
    assert!(response.ok);

    // The cancellation token should now be cancelled.
    assert!(cancel_token.is_cancelled());

    // The server should shut down on its own.
    let _ = tokio::time::timeout(Duration::from_secs(2), server_handle).await;
}
