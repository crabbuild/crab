use super::*;

pub(super) fn idle_server() -> (CancellationToken, tokio::task::JoinHandle<Result<()>>) {
    let cancel = CancellationToken::new();
    let shutdown = cancel.clone();
    let server = tokio::spawn(async move {
        shutdown.cancelled().await;
        Ok(())
    });
    (cancel, server)
}

pub(super) fn synthetic_session(
    root: &Path,
    server_handle: tokio::task::JoinHandle<Result<()>>,
    server_cancel: CancellationToken,
    mount_rx: mpsc::Receiver<bool>,
) -> NfsMountedSession {
    let snapshot = Arc::new(
        crate::snapshot::SnapshotStore::open_or_create(&root.join("snapshot.db")).unwrap(),
    );
    let resolver = Arc::new(
        crate::resolver::FuseResolver::new(Arc::clone(&snapshot), None, 0, 0, None, None).unwrap(),
    );
    let cache = Arc::new(crate::ChunkCache::open(root.join("chunks"), None).unwrap());
    let hydration = crate::pipeline::create_hydration(
        cache,
        Arc::new(crate::verified_set::VerifiedSet::default()),
        CancellationToken::new(),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let engine = Arc::new(VfsEngine::new(
        Arc::clone(&resolver),
        None,
        Arc::clone(&hydration),
        None,
        Some(Arc::clone(&snapshot)),
    ));
    let adapter = CrabNfsFs::new(
        Arc::clone(&resolver),
        Arc::clone(&engine),
        root.to_str().unwrap(),
        true,
        None,
    );
    NfsMountedSession {
        server_handle,
        server_cancel,
        mount_rx,
        mountpoint: root.join("not-mounted"),
        engine: Arc::clone(&engine),
        read_leases: adapter.read_lease_pool(),
        directory_pages: adapter.directory_page_cache(),
        write_journal: adapter.write_journal(),
        protocol_stats: adapter.protocol_stats(),
        control_endpoint: None,
        control_listener: None,
        read_only: true,
        auto_refresh_interval: None,
        runtime: Some(Arc::new(Mutex::new(NfsMountRuntime {
            output: crate::pipeline::PipelineOutput {
                resolver,
                engine: Arc::clone(&engine),
                hydration,
                snapshot,
                overlay: None,
                head_oid: String::new(),
                head_ref: "refs/heads/main".into(),
                generation: 0,
                read_context: None,
            },
            config: crate::pipeline::PipelineConfig {
                source: root.display().to_string(),
                git_dir: root.join("missing.git"),
                git_metadata: crate::pipeline::GitMetadataOwnership::Borrowed,
                ref_name: None,
                read_only: true,
                cache_dir: root.to_owned(),
                cancel_token: CancellationToken::new(),
            },
        }))),
        lifecycle: NfsMountLifecycleStatus::default(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancellation_waits_for_admitted_auto_refresh() {
    let root = tempfile::tempdir().unwrap();
    let (server_cancel, server) = idle_server();
    let (_sender, receiver) = mpsc::channel(1);
    let mut session = synthetic_session(root.path(), server, server_cancel, receiver);
    session.auto_refresh_interval = Some(Duration::from_millis(1));
    let runtime = Arc::clone(session.runtime.as_ref().unwrap());
    let locked_runtime = Arc::clone(&runtime);
    let (locked, lock_ready) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _guard = locked_runtime.lock().unwrap();
        locked.send(()).unwrap();
        let _ = released.recv();
    });
    lock_ready.await.unwrap();
    let cancel = CancellationToken::new();
    let shutdown = run_until_cancelled(session, cancel.clone());
    tokio::pin!(shutdown);
    // Finish synchronous startup before counting retained references; its
    // temporary control-state clone must not masquerade as admitted work.
    std::future::poll_fn(|context| {
        use std::future::Future;
        assert!(shutdown.as_mut().poll(context).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    // Session, auto-refresh state, observer, and lock holder own four refs.
    // The fifth is the admitted blocking refresh waiting for the mutex.
    let admitted = tokio::time::timeout(Duration::from_secs(1), async {
        while Arc::strong_count(&runtime) < 5 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    cancel.cancel();
    let waiting = tokio::time::timeout(Duration::from_millis(20), &mut shutdown)
        .await
        .is_err();
    release.send(()).unwrap();
    holder.join().unwrap();
    assert!(admitted.is_ok(), "auto-refresh was not admitted");
    assert!(waiting, "NFS teardown detached blocking refresh work");
    shutdown.await.unwrap();
}

#[tokio::test]
async fn cancellation_joins_listener_task() {
    let root = tempfile::tempdir().unwrap();
    let ownership = Arc::new(());
    let guard = Arc::clone(&ownership);
    let server_cancel = CancellationToken::new();
    let shutdown = server_cancel.clone();
    let server = tokio::spawn(async move {
        shutdown.cancelled().await;
        drop(guard);
        Ok(())
    });
    let (_sender, receiver) = mpsc::channel(1);
    let session = synthetic_session(root.path(), server, server_cancel, receiver);
    let cancel = CancellationToken::new();
    cancel.cancel();
    run_until_cancelled(session, cancel).await.unwrap();
    assert_eq!(Arc::strong_count(&ownership), 1);
}

#[tokio::test]
async fn completed_listener_is_not_joined_twice() {
    let root = tempfile::tempdir().unwrap();
    let server_cancel = CancellationToken::new();
    let server = tokio::spawn(async { Ok(()) });
    let (_sender, receiver) = mpsc::channel(1);
    let session = synthetic_session(root.path(), server, server_cancel, receiver);
    assert!(
        run_until_cancelled(session, CancellationToken::new())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn listener_error_survives_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let server_cancel = CancellationToken::new();
    let server = tokio::spawn(async {
        Err(CrabError::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "synthetic listener failure",
        )))
    });
    let (_sender, receiver) = mpsc::channel(1);
    let session = synthetic_session(root.path(), server, server_cancel, receiver);
    let result = run_until_cancelled(session, CancellationToken::new()).await;
    assert!(
        matches!(result, Err(CrabError::Io(error)) if error.kind() == std::io::ErrorKind::ConnectionReset)
    );
}

#[tokio::test]
async fn aborted_listener_is_not_joined_twice() {
    let root = tempfile::tempdir().unwrap();
    let (server_cancel, server) = idle_server();
    server.abort();
    let (_sender, receiver) = mpsc::channel(1);
    let session = synthetic_session(root.path(), server, server_cancel, receiver);
    assert!(
        run_until_cancelled(session, CancellationToken::new())
            .await
            .is_ok()
    );
}

#[test]
fn windows_drive_target_parser_requires_explicit_drive() {
    assert_eq!(parse_windows_drive_target("z:"), Some("Z:".to_owned()));
    assert_eq!(parse_windows_drive_target("Z:\\"), Some("Z:".to_owned()));
    assert_eq!(parse_windows_drive_target("*"), None);
    assert_eq!(parse_windows_drive_target("C:\\mount"), None);
}

#[test]
fn listen_addr_matches_os_client_port_contract() {
    if cfg!(windows) {
        assert_eq!(nfs_listen_addr(), "auto:111");
    } else {
        assert_eq!(nfs_listen_addr(), "127.0.0.1:0");
    }
    assert_eq!(windows_nfs_listen_addr(), "auto:111");
}

#[test]
fn windows_port_validation_requires_portmapper_port() {
    let ip = IpAddr::from([127, 88, 0, 1]);

    assert!(validate_windows_nfs_port(ip, WINDOWS_PORTMAP_PORT).is_ok());
    assert!(validate_windows_nfs_port(ip, 2049).is_err());
}

#[test]
fn windows_mount_options_match_client_for_nfs_contract() {
    let opts = windows_mount_options();

    assert!(opts.contains("anon"));
    assert!(opts.contains("nolock"));
    assert!(opts.contains("mtype=hard"));
    assert!(opts.contains("rsize=32"));
    assert!(opts.contains("wsize=32"));
    assert!(opts.contains("fileaccess=766"));
    assert!(opts.contains("casesensitive"));
    assert!(!opts.split(',').any(|opt| opt == "ro"));
}

#[test]
fn nfs_preflight_summary_lists_actionable_blockers() {
    let mut report = NfsPreflightReport::ready();

    report.block(
        "mount.nfs not found",
        "Linux NFS mounts require mount.nfs",
        "Install nfs-common.",
    );
    report.block(
        "NFS mountpoint is already mounted",
        "/mnt/crab",
        "Unmount the existing filesystem.",
    );

    let error = report.ensure_ready().unwrap_err().to_string();

    assert!(error.contains("NFS preflight failed with 2 blocker(s)"));
    assert!(error.contains("mount.nfs not found"));
    assert!(error.contains("next: Install nfs-common."));
    assert!(error.contains("NFS mountpoint is already mounted"));
}

#[test]
fn nfs_preflight_blocks_non_loopback_endpoint() {
    let tmp = tempfile::tempdir().unwrap();
    let config = NfsMountConfig {
        mountpoint: tmp.path().to_path_buf(),
        git_dir: ".git".to_owned(),
        exclusive_verifiers_path: tmp.path().join("verifiers.json"),
        read_only: false,
        auto_refresh_interval: None,
        control_endpoint_override: None,
    };

    let report = preflight(&config, IpAddr::from([192, 0, 2, 1]), 2049);

    assert!(!report.loopback_bind_ready);
    assert!(
        report
            .blockers
            .iter()
            .any(|blocker| blocker.key == "NFS server is not bound to loopback")
    );
}

#[test]
#[cfg(not(windows))]
fn nfs_preflight_requires_existing_directory_mountpoint() {
    let tmp = tempfile::tempdir().unwrap();
    let mountpoint = tmp.path().join("missing");
    let config = NfsMountConfig {
        mountpoint: mountpoint.clone(),
        git_dir: ".git".to_owned(),
        exclusive_verifiers_path: tmp.path().join("verifiers.json"),
        read_only: false,
        auto_refresh_interval: None,
        control_endpoint_override: None,
    };

    let report = preflight(&config, IpAddr::from([127, 0, 0, 1]), 2049);

    assert!(!report.mountpoint_ready);
    assert!(report.blockers.iter().any(|blocker| {
        blocker.key == "NFS mountpoint does not exist"
            && blocker.detail == mountpoint.display().to_string()
    }));
}

#[test]
fn windows_mount_output_parser_matches_nfs_drive_entry() {
    let output = "\
Local    Remote                                Properties
-------------------------------------------------------------------------------
Z:       \\\\127.88.0.1\\crab                  UID=-2, GID=-2
                                           rsize=32768, wsize=32768
                                           mount=hard, timeout=0.8
Y:       \\\\127.88.0.2\\crab                  UID=-2, GID=-2
";

    assert!(windows_mount_output_contains(output, "Z:"));
    assert!(windows_mount_output_contains(output, "z:\\"));
    assert!(!windows_mount_output_contains(output, "X:"));
    assert!(!windows_mount_output_contains(output, "Z:\\other"));
}

#[test]
fn linux_mount_error_hint_explains_permission_denial() {
    let hint = nfs_mount_failure_hint("mount.nfs: Operation not permitted");

    if cfg!(target_os = "linux") {
        assert!(hint.contains("CAP_SYS_ADMIN"));
    } else {
        assert_eq!(hint, "");
    }
}
