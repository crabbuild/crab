use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

use super::*;
use crate::vfs::mounts_registry::{self, MountEntry};

#[cfg(feature = "nfs")]
#[tokio::test(flavor = "multi_thread")]
async fn inspection_refuses_offline_state_after_losing_known_owner() {
    use crate::vfs::engine::OverlayWriter;
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let mountpoint = tmp.path().join("view");
    std::fs::create_dir(&mountpoint).unwrap();
    let mountpoint = std::fs::canonicalize(mountpoint).unwrap();
    let registry_path = mounts_registry::registry_path().unwrap();
    mounts_registry::add_entry(
        &registry_path,
        MountEntry {
            mountpoint: mountpoint.display().to_string(),
            source: "crab://bucket/repo".into(),
            git_ref: "refs/heads/main".into(),
            pid: 123,
            start_time: "2026-01-01T00:00:00Z".into(),
            read_only: false,
            name: "repo".into(),
            backend: Some("nfs".into()),
            log_path: None,
            control_endpoint: Some("unix:/missing/control.sock".into()),
        },
    )
    .unwrap();
    let context = resolve_mount_overlay_context(&mountpoint).await.unwrap();
    let store = crate::vfs::overlay::OverlayStore::open(
        &context.overlay_paths.db_path,
        &context.overlay_paths.upper_dir,
    )
    .unwrap();
    store.create_file("private.txt", 0o100_644).unwrap();
    store.write_file("private.txt", 0, b"preserve").unwrap();
    mounts_registry::remove_entry(&registry_path, &context.mountpoint).unwrap();
    let result = overlay_diff_once(&context).await;
    assert!(matches!(result, Err(CrabError::Configuration { .. })));
    assert_eq!(store.records().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn registered_mount_context_skips_stale_fuse_ipc_status() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let mountpoint = tmp.path().join("nfs-view");
    std::fs::create_dir_all(&mountpoint).unwrap();
    let mountpoint = std::fs::canonicalize(&mountpoint).unwrap();
    let mountpoint_str = mountpoint.display().to_string();

    let registry_path = mounts_registry::registry_path().unwrap();
    let entry = MountEntry {
        mountpoint: mountpoint_str.clone(),
        source: "crab://bucket/nfs-repo".to_owned(),
        git_ref: "HEAD".to_owned(),
        pid: 12345,
        start_time: "2026-07-06T17:35:12Z".to_owned(),
        read_only: false,
        name: "nfs-repo".to_owned(),
        backend: None,
        log_path: None,
        control_endpoint: None,
    };
    mounts_registry::add_entry(&registry_path, entry).unwrap();

    let socket_path = crate::vfs::ipc_client::default_socket_path().unwrap();
    std::fs::create_dir_all(socket_path.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(&socket_path).unwrap();
    let contacted = Arc::new(AtomicBool::new(false));
    let contacted_for_task = Arc::clone(&contacted);
    let listener_task = tokio::spawn(async move {
        let Ok((stream, _addr)) = listener.accept().await else {
            return;
        };
        contacted_for_task.store(true, Ordering::SeqCst);
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let _ = lines.next_line().await;
        let response = crate::vfs::ipc_protocol::IpcResponse::status_ok(
            crate::vfs::ipc_protocol::MountStatus {
                mountpoint: mountpoint_str,
                remote: "crab://bucket/stale-fuse-repo".to_owned(),
                r#ref: "refs/heads/stale".to_owned(),
                read_only: false,
                head_oid: None,
                pid: Some(99999),
            },
        );
        let mut line = serde_json::to_string(&response).unwrap();
        line.push('\n');
        let _ = writer.write_all(line.as_bytes()).await;
    });

    let context = resolve_mount_overlay_context(&mountpoint).await.unwrap();
    listener_task.abort();

    assert_eq!(context.mountpoint, mountpoint.display().to_string());
    assert_eq!(context.ref_name, Some("HEAD".to_owned()));
    assert!(!context.live_owner);
    assert!(!contacted.load(Ordering::SeqCst));
}
