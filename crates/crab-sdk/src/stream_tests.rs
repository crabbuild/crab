use super::*;
use crate::{Cancellation, OperationOptions};

#[tokio::test]
async fn caller_cancellation_prevents_completed_stream_eof() {
    let operations = crate::runtime::Operations::default();
    let caller = Cancellation::default();
    let worker_caller = caller.clone();
    let (send, entries) = mpsc::channel(1);
    let task = operations
        .start(
            OperationOptions::default().with_cancellation(caller),
            move |_| async move {
                worker_caller.cancel();
                drop(send);
                Ok(End::Complete)
            },
        )
        .unwrap();
    let id = task.id();
    let mut stream = StreamReceiver::<()>::new(
        entries,
        task,
        None,
        #[cfg(all(feature = "files", feature = "service"))]
        None,
    );

    let error = stream.next().await.unwrap_err();
    assert_eq!(
        (error.kind(), error.operation_id()),
        (ErrorKind::Cancelled, Some(id))
    );
    stream.close().await.unwrap();
    operations.drain().await;
    operations.take_failure().unwrap();
}

#[cfg(all(feature = "files", feature = "service"))]
#[tokio::test(start_paused = true)]
async fn failed_renewal_discards_queued_projected_data_and_drains_producer() {
    use std::sync::Arc;

    use crab_coordination::{
        CoordinationError,
        read_retention::{
            READ_RETENTION_TTL, ReadRetentionLease, RetainedReadRoot, retained_read_root,
        },
        read_retention_runtime::ReadRetentionSession,
    };
    use object_store::{ObjectStoreExt as _, path::Path};
    use tokio::sync::oneshot;

    let session = ReadRetentionSession::default();
    let store: Arc<dyn object_store::ObjectStore> = Arc::new(object_store::memory::InMemory::new());
    let path = Path::from("repo/v2/readers/fixture/claim");
    let root = RetainedReadRoot::new("a".repeat(64), 1).unwrap();
    let lease = ReadRetentionLease::create(store.clone(), path.clone(), root)
        .await
        .unwrap();
    let retention = session.capture().unwrap().retain(lease).unwrap();
    let pin = retention.pin().unwrap();

    let (send, entries) = mpsc::channel(1);
    send.send("queued while authorized").await.unwrap();
    let operations = crate::runtime::Operations::default();
    let (finished, mut drained) = oneshot::channel();
    let task = operations
        .start(OperationOptions::default(), move |cancel| async move {
            cancel.cancelled().await;
            drop(send);
            finished.send(()).unwrap();
            Ok(End::Cancelled)
        })
        .unwrap();
    let id = task.id();
    let mut stream = StreamReceiver::new(entries, task, None, Some(retention));

    // Retire the native claim and let renewal race its last acknowledged version.
    let expired = store.head(&path).await.unwrap().last_modified.timestamp()
        + READ_RETENTION_TTL.as_secs() as i64;
    retained_read_root(&store, &path, expired).await.unwrap();
    pin.cancellation().cancelled().await;
    drop(pin);

    let error = stream.next().await.unwrap_err();
    assert_eq!(error.operation_id(), Some(id));
    assert!(matches!(
        std::error::Error::source(&error)
            .and_then(std::error::Error::source)
            .and_then(|source| source.downcast_ref::<CoordinationError>()),
        Some(CoordinationError::ReadRetentionFailed(_))
    ));
    assert_eq!(drained.try_recv(), Ok(()));
    assert_eq!(stream.next().await.unwrap(), None);
    assert!(stream.entries.is_empty());
    assert!(session.shutdown().await.is_err());
}

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::Notify;

struct DeliveryGrant {
    allowed: AtomicBool,
    pending: AtomicBool,
    checking: Notify,
}

#[async_trait::async_trait]
impl crab_storage::ReadAuthorization for DeliveryGrant {
    async fn check(&self) -> crab_storage::Result<()> {
        if self.pending.load(Ordering::Relaxed) {
            self.checking.notify_one();
            std::future::pending::<()>().await;
        }
        if !self.allowed.load(Ordering::Relaxed) {
            return Err(crab_storage::StorageError::Forbidden {
                path: "fixture".into(),
            });
        }
        Ok(())
    }
}

async fn buffered_read(
    operations: &crate::runtime::Operations,
    grant: Arc<DeliveryGrant>,
    options: OperationOptions,
) -> StreamReceiver<&'static str> {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_target_identity([1; 32])
        .with_read_authorization(grant, "repo")
        .unwrap();
    let worker_store = store.clone();
    let (send, entries) = mpsc::channel(1);
    let (queued, ready) = tokio::sync::oneshot::channel();
    let task = operations
        .start(options, move |cancel| async move {
            worker_store
                .check_read_authority()
                .await
                .map_err(|source| crate::remote_error::read_error(source.into()))?;
            send.send("queued while authorized").await.unwrap();
            queued.send(()).unwrap();
            cancel.cancelled().await;
            Ok(End::Cancelled)
        })
        .unwrap();
    ready.await.unwrap();
    StreamReceiver::new(
        entries,
        task,
        Some(store),
        #[cfg(all(feature = "files", feature = "service"))]
        None,
    )
}

impl Default for DeliveryGrant {
    fn default() -> Self {
        Self {
            allowed: AtomicBool::new(true),
            pending: AtomicBool::new(false),
            checking: Notify::new(),
        }
    }
}

#[tokio::test]
async fn rejected_grant_discards_buffered_data() {
    let operations = crate::runtime::Operations::default();
    let grant = Arc::new(DeliveryGrant::default());
    let mut stream = buffered_read(&operations, grant.clone(), OperationOptions::default()).await;
    grant.allowed.store(false, Ordering::Relaxed);

    assert_eq!(
        stream.next().await.unwrap_err().kind(),
        ErrorKind::Authorization
    );
    assert_eq!(stream.next().await.unwrap(), None);
    assert!(stream.pending.is_none());
    assert!(stream.entries.is_empty());
    operations.drain().await;
    operations.take_failure().unwrap();
}

#[tokio::test]
async fn dropping_a_pending_grant_check_preserves_the_frame() {
    let operations = crate::runtime::Operations::default();
    let grant = Arc::new(DeliveryGrant::default());
    let mut stream = buffered_read(&operations, grant.clone(), OperationOptions::default()).await;
    grant.pending.store(true, Ordering::Relaxed);
    let mut next = Box::pin(stream.next());
    tokio::select! {
        () = grant.checking.notified() => {}
        result = &mut next => panic!("unexpected delivery result: {result:?}"),
    }
    drop(next);
    grant.pending.store(false, Ordering::Relaxed);

    assert_eq!(
        stream.next().await.unwrap(),
        Some("queued while authorized")
    );
    stream.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_stalled_grant_check_respects_the_stream_deadline() {
    let operations = crate::runtime::Operations::default();
    let grant = Arc::new(DeliveryGrant::default());
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    let options = OperationOptions::default().with_deadline(deadline.into_std());
    let mut stream = buffered_read(&operations, grant.clone(), options).await;
    grant.pending.store(true, Ordering::Relaxed);

    assert_eq!(stream.next().await.unwrap_err().kind(), ErrorKind::Timeout);
    assert_eq!(stream.next().await.unwrap(), None);
}
