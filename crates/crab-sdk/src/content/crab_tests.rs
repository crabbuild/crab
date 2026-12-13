use super::*;

#[cfg(unix)]
#[test]
fn explicit_cache_creates_private_roots_without_repairing_unsafe_existing_directories() {
    use std::os::unix::fs::PermissionsExt;
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("cache");
    ContentCache::new(&root, None).unwrap();
    assert_eq!(
        std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    ContentCache::new(&root, 0).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(ContentCache::new(&root, None).is_err());
    assert_eq!(
        std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cancellation_releases_blocked_writer_without_dropping_receiver() {
    let (send, mut receive) = mpsc::channel(1);
    send.send(Bytes::from_static(b"queued")).await.unwrap();
    let cancellation = CancellationToken::new();
    let mut writer = ChannelWriter {
        send,
        cancellation: cancellation.clone(),
        runtime: tokio::runtime::Handle::current(),
        store: None,
        #[cfg(feature = "service")]
        pin: None,
    };
    let (started, entered) = oneshot::channel();
    let job = tokio::task::spawn_blocking(move || {
        started.send(()).unwrap();
        writer.write(b"blocked")
    });
    entered.await.unwrap();
    cancellation.cancel();
    let error = tokio::time::timeout(std::time::Duration::from_secs(2), job)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(
        read_error(crab_read::ReadError::Io(error)).kind(),
        ErrorKind::Cancelled
    );
    assert_eq!(receive.recv().await.unwrap().as_ref(), b"queued");
    assert!(receive.recv().await.is_none());
}

#[cfg(feature = "service")]
#[tokio::test(flavor = "multi_thread")]
async fn projected_view_shutdown_drains_a_backpressured_sdk_writer() {
    use crab_coordination::{
        read_retention::{ReadRetentionLease, RetainedReadRoot},
        read_retention_runtime::ReadRetentionSession,
    };

    let session = ReadRetentionSession::default();
    let root = RetainedReadRoot::new("a".repeat(64), 1).unwrap();
    let lease = ReadRetentionLease::create(
        Arc::new(object_store::memory::InMemory::new()),
        "repo/v2/readers/fixture/claim".into(),
        root,
    )
    .await
    .unwrap();
    let retained = session.capture().unwrap().retain(lease).unwrap();
    let (send, mut receive) = mpsc::channel(1);
    send.send(Bytes::from_static(b"queued")).await.unwrap();
    let (started, entered) = oneshot::channel();
    let pin = retained.pin().unwrap();
    let handle = tokio::runtime::Handle::current();
    let job = tokio::task::spawn_blocking(move || {
        let mut writer = ChannelWriter {
            send,
            cancellation: CancellationToken::new(),
            runtime: handle,
            store: None,
            pin: Some(pin),
        };
        started.send(()).unwrap();
        writer.write(b"blocked")
    });
    entered.await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), session.shutdown())
        .await
        .unwrap()
        .unwrap();
    let error = job.await.unwrap().unwrap_err();
    assert!(matches!(
        error.get_ref().and_then(|error| error.downcast_ref()),
        Some(crab_read::ReadError::Retention(_))
    ));
    assert_eq!(receive.recv().await.unwrap().as_ref(), b"queued");
    assert!(receive.recv().await.is_none());
}
