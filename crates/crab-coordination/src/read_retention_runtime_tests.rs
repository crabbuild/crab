use super::*;
use crate::read_retention::{RetainedReadRoot, load_read_retention_root, retained_read_root};
use object_store::{ObjectStore, ObjectStoreExt, memory::InMemory, path::Path};
use std::time::Duration;

async fn fixture() -> (Arc<dyn ObjectStore>, Path, ReadRetentionLease) {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let path = Path::from("repo/v2/readers/owner/claim");
    let root = RetainedReadRoot::new(blake3::hash(b"capture").to_hex().to_string(), 7).unwrap();
    let lease = ReadRetentionLease::create(store.clone(), path.clone(), root)
        .await
        .unwrap();
    (store, path, lease)
}

#[tokio::test]
async fn last_view_drop_drains_pins_before_release() {
    let (store, path, lease) = fixture().await;
    let session = ReadRetentionSession::default();
    let view = session.capture().unwrap().retain(lease).unwrap();
    let second_view = view.clone();
    let pin = view.pin().unwrap();
    drop(view);
    pin.ensure_valid().unwrap();
    drop(second_view);
    pin.cancellation().cancelled().await;
    assert!(
        load_read_retention_root(&store, &path)
            .await
            .unwrap()
            .is_some()
    );
    drop(pin);
    session.0.tasks.wait().await;
    assert!(
        load_read_retention_root(&store, &path)
            .await
            .unwrap()
            .is_none()
    );
    session.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_revokes_views_and_waits_for_existing_pins() {
    let (store, path, lease) = fixture().await;
    let session = ReadRetentionSession::default();
    let view = session.capture().unwrap().retain(lease).unwrap();
    let pin = view.pin().unwrap();
    let shutdown = session.shutdown();
    tokio::pin!(shutdown);
    assert!(futures_util::poll!(&mut shutdown).is_pending());
    assert!(view.pin().is_err());
    assert!(session.capture().is_err());
    assert!(pin.ensure_valid().is_err());
    assert!(
        load_read_retention_root(&store, &path)
            .await
            .unwrap()
            .is_some()
    );
    drop(pin);
    shutdown.await.unwrap();
    assert!(
        load_read_retention_root(&store, &path)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn shutdown_waits_for_a_late_capture_to_register_and_release() {
    let (store, path, lease) = fixture().await;
    let session = ReadRetentionSession::default();
    let capture = session.capture().unwrap();
    let shutdown = session.shutdown();
    tokio::pin!(shutdown);
    assert!(futures_util::poll!(&mut shutdown).is_pending());
    assert!(capture.retain(lease).is_err());
    shutdown.await.unwrap();
    assert!(
        load_read_retention_root(&store, &path)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn abandoning_shutdown_wait_does_not_abandon_release() {
    let (store, path, lease) = fixture().await;
    let session = ReadRetentionSession::default();
    let view = session.capture().unwrap().retain(lease).unwrap();
    let pin = view.pin().unwrap();
    {
        let shutdown = session.shutdown();
        tokio::pin!(shutdown);
        assert!(futures_util::poll!(&mut shutdown).is_pending());
    }
    drop(session);
    pin.cancellation().cancelled().await;
    let health = Arc::clone(&pin.health);
    drop(pin);
    // The view can outlive the closed backend; it cannot keep its claim alive.
    assert!(view.pin().is_err());
    tokio::time::timeout(Duration::from_secs(2), async {
        while load_read_retention_root(&store, &path)
            .await
            .unwrap()
            .is_some()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(health.stop.is_cancelled());
}

#[tokio::test(start_paused = true)]
async fn renewals_continue_while_cancelled_reads_drain() {
    let (store, path, lease) = fixture().await;
    let session = ReadRetentionSession::default();
    let view = session.capture().unwrap().retain(lease).unwrap();
    let pin = view.pin().unwrap();
    let before = store.get(&path).await.unwrap().bytes().await.unwrap();
    drop(view);
    pin.cancellation().cancelled().await;
    tokio::time::advance(READ_RETENTION_TTL / 6).await;
    tokio::task::yield_now().await;
    let after = store.get(&path).await.unwrap().bytes().await.unwrap();
    assert_ne!(before, after);
    drop(pin);
    session.shutdown().await.unwrap();
    assert!(
        load_read_retention_root(&store, &path)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test(start_paused = true)]
async fn failed_renewal_revokes_reads_and_preserves_the_provider_error() {
    let (store, path, lease) = fixture().await;
    let session = ReadRetentionSession::default();
    let view = session.capture().unwrap().retain(lease).unwrap();
    let pin = view.pin().unwrap();
    let expired = store.head(&path).await.unwrap().last_modified.timestamp()
        + READ_RETENTION_TTL.as_secs() as i64;
    retained_read_root(&store, &path, expired).await.unwrap();
    pin.cancellation().cancelled().await;
    let error = pin.ensure_valid().unwrap_err();
    assert!(matches!(error, CoordinationError::ReadRetentionFailed(_)));
    drop(pin);
    let error = session.shutdown().await.unwrap_err();
    session.shutdown().await.unwrap();
    let mut source: &dyn std::error::Error = &error;
    let mut provider_error = false;
    loop {
        provider_error |= source.downcast_ref::<object_store::Error>().is_some();
        let Some(next) = source.source() else { break };
        source = next;
    }
    assert!(provider_error);
    // A stale release must never overwrite GC's retirement.
    assert!(
        load_read_retention_root(&store, &path)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn expired_local_deadline_rejects_reads_before_the_worker_runs() {
    let (_, _, lease) = fixture().await;
    let session = ReadRetentionSession::default();
    let view = session.capture().unwrap().retain(lease).unwrap();
    view.0.health.state.lock().unwrap().deadline = Instant::now();
    assert!(matches!(
        view.pin(),
        Err(CoordinationError::ReadRetentionLost { .. })
    ));
    session.shutdown().await.unwrap();
}
