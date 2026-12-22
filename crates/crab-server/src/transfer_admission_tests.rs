use super::*;
use futures_util::stream::BoxStream;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, memory::InMemory, path::Path,
};

#[derive(Debug)]
struct WriteDeniedStore {
    inner: InMemory,
}

impl std::fmt::Display for WriteDeniedStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("write-denied-store")
    }
}

#[async_trait::async_trait]
impl ObjectStore for WriteDeniedStore {
    async fn put_opts(
        &self,
        _location: &Path,
        _payload: PutPayload,
        _options: PutOptions,
    ) -> object_store::Result<PutResult> {
        Err(object_store::Error::Generic {
            store: "write-denied",
            source: Box::new(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "conditional writes are denied",
            )),
        })
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, options).await
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

fn fixture(capacity: usize) -> TransferAdmission {
    TransferAdmission::new(
        Store::new(Arc::new(InMemory::new())),
        "root/.crab/http-server/v1/admission".into(),
        capacity,
    )
}

#[tokio::test]
async fn independent_instances_share_capacity_and_release() {
    let store = Store::new(Arc::new(InMemory::new()));
    let first = TransferAdmission::new(
        store.clone(),
        "root/.crab/http-server/v1/admission".into(),
        2,
    );
    let second = TransferAdmission::new(store, "root/.crab/http-server/v1/admission".into(), 2);
    let cancellation = CancellationToken::new();
    let first_permit = first.try_acquire(&cancellation).await.unwrap();
    let second_permit = second.try_acquire(&cancellation).await.unwrap();

    assert!(matches!(
        first.try_acquire(&cancellation).await,
        Err(Error::Busy)
    ));

    first_permit.release().await;
    let replacement = first.try_acquire(&cancellation).await.unwrap();
    replacement.release().await;
    second_permit.release().await;
    first.close();
    second.close();
    first.wait().await;
    second.wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_nonqueued_transfers_share_capacity_but_cannot_bypass_a_waiter() {
    let admission = fixture(2);
    let cancel = CancellationToken::new();
    // Pause one immediate request as it selects a ticket. A second
    // immediate request still has capacity without joining the Git queue.
    let selecting = admission.handoff.turn.read().await;
    let permit = admission.try_acquire(&cancel).await.unwrap();
    let queued = admission.wait_for_capacity(&cancel);
    tokio::pin!(queued);
    assert!(futures_util::poll!(&mut queued).is_pending());
    assert!(matches!(
        admission.try_acquire(&cancel).await,
        Err(Error::Busy)
    ));
    drop(selecting);
    let second = queued.await.unwrap();
    assert_eq!(admission.available_permits(), 0);
    permit.release().await;
    second.release().await;
    admission.close();
    admission.wait().await;
}

#[tokio::test]
async fn interactive_capacity_wait_shares_the_existing_transfer_slot() {
    let admission = fixture(1);
    let cancellation = CancellationToken::new();
    let held = admission.try_acquire(&cancellation).await.unwrap();
    let waiting = admission.wait_for_capacity(&cancellation);
    tokio::pin!(waiting);
    assert!(futures_util::poll!(&mut waiting).is_pending());
    held.release().await;
    let next = waiting.await.unwrap();
    next.release().await;
    assert_eq!(admission.available_permits(), 1);
    admission.close();
    admission.wait().await;
}

#[tokio::test]
async fn projections_share_fixed_deployment_capacity_across_replica_limits() {
    let ordinary = fixture(1);
    let small = ordinary.dataset_projections(1);
    let large = ordinary.dataset_projections(DATASET_PROJECTION_CAPACITY);
    let cancel = CancellationToken::new();
    let first = small.try_acquire(&cancel).await.unwrap();
    assert!(matches!(small.try_acquire(&cancel).await, Err(Error::Busy)));
    let mut remaining = Vec::new();
    for _ in 1..DATASET_PROJECTION_CAPACITY {
        remaining.push(large.try_acquire(&cancel).await.unwrap());
    }
    assert!(matches!(large.try_acquire(&cancel).await, Err(Error::Busy)));
    ordinary.try_acquire(&cancel).await.unwrap().release().await;
    let pool = &small.handoff;
    let ready = pool.ready.notified();
    drop(first);
    ready.await;
    assert_eq!(small.local.available_permits(), 0);
    assert_eq!(small.available_permits(), 1);
    assert!(matches!(large.try_acquire(&cancel).await, Err(Error::Busy)));
    small.close();
    small.wait().await;
    large.try_acquire(&cancel).await.unwrap().release().await;
    for permit in remaining {
        permit.release().await;
    }
}

#[tokio::test]
async fn git_negotiation_reuses_the_slot_without_lending_it_to_another_replica() {
    use crab_storage::test_support::CountingObjectStore;
    let counter = Arc::new(CountingObjectStore::new(Arc::new(InMemory::new())));
    let replica = || TransferAdmission::new(Store::new(counter.clone()), "shared".into(), 1);
    let first = replica();
    let second = replica();
    let cancel = CancellationToken::new();
    let discovery = first.wait_for_capacity(&cancel).await.unwrap();
    let ready = first.handoff.ready.notified();
    drop(discovery);
    ready.await;
    let writes = counter.put_requests();
    let pack = first.wait_for_capacity(&cancel).await.unwrap();
    assert_eq!(counter.put_requests(), writes);
    assert!(matches!(
        second.try_acquire(&cancel).await,
        Err(Error::Busy)
    ));
    pack.release().await;
    second.try_acquire(&cancel).await.unwrap().release().await;
    first.close();
    second.close();
    first.wait().await;
    second.wait().await;
}

#[tokio::test]
async fn projection_handoff_reuses_one_acknowledged_ticket() {
    use crab_storage::test_support::CountingObjectStore;

    let counter = Arc::new(CountingObjectStore::new(Arc::new(InMemory::new())));
    let admission = TransferAdmission::new(
        Store::new(counter.clone()),
        "root/.crab/http-server/v1/admission".into(),
        1,
    )
    .dataset_projections(1);
    let first = CancellationToken::new();
    let permit = admission.wait_for_capacity(&first).await.unwrap();
    let acquired = counter.put_requests();
    assert_eq!(acquired, 1);
    let second = CancellationToken::new();
    let waiting = admission.wait_for_capacity(&second);
    tokio::pin!(waiting);
    assert!(futures_util::poll!(&mut waiting).is_pending());
    let ready = admission.handoff.ready.notified();
    first.cancel();
    drop(permit);
    ready.await;
    assert!(matches!(
        admission.try_acquire(&CancellationToken::new()).await,
        Err(Error::Busy)
    ));

    let permit = waiting.await.unwrap();
    assert!(!second.is_cancelled());
    assert_eq!(counter.put_requests(), acquired);
    permit.release().await;
    assert_eq!(counter.put_requests(), acquired + 1);
    admission.close();
    admission.wait().await;
}

#[tokio::test]
async fn startup_probe_is_separate_from_live_capacity_and_releases_its_slot() {
    let admission = fixture(1);
    let cancellation = CancellationToken::new();
    let permit = admission.try_acquire(&cancellation).await.unwrap();

    admission.probe().await.unwrap();

    permit.release().await;
    admission.close();
    admission.wait().await;
}

#[tokio::test]
async fn startup_probe_rejects_read_only_storage() {
    let admission = TransferAdmission::new(
        Store::new(Arc::new(WriteDeniedStore {
            inner: InMemory::new(),
        })),
        "root/.crab/http-server/v1/admission".into(),
        1,
    );

    let error = admission.probe().await.unwrap_err();

    assert!(matches!(error, CoordinationError::ObjectStore { .. }));
}

#[tokio::test]
async fn cancellation_does_not_claim_a_slot() {
    let admission = fixture(1);
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    assert!(matches!(
        admission.try_acquire(&cancellation).await,
        Err(Error::Cancelled)
    ));
    assert_eq!(admission.available_permits(), 1);
    admission.close();
    admission.wait().await;
}

#[tokio::test]
async fn lost_lease_cancels_the_owned_transfer() {
    let store = Store::new(Arc::new(InMemory::new()));
    let admission = TransferAdmission::with_ttl(
        store.clone(),
        "root/.crab/http-server/v1/admission".into(),
        1,
        Duration::from_secs(3),
    );
    let cancellation = CancellationToken::new();
    let permit = admission.try_acquire(&cancellation).await.unwrap();
    let path = object_store::path::Path::from(
        "root/.crab/http-server/v1/admission/locks/internal/http-transfer-admission-0/lock",
    );

    store
        .inner()
        .put_opts(
            &path,
            bytes::Bytes::from_static(b"replaced").into(),
            object_store::PutOptions::from(object_store::PutMode::Overwrite),
        )
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), cancellation.cancelled())
        .await
        .unwrap();
    permit.release().await;
    admission.close();
    admission.wait().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_transfers_claim_each_local_slot_with_one_conditional_put() {
    use crab_storage::test_support::CountingObjectStore;

    let counter = Arc::new(CountingObjectStore::new(Arc::new(InMemory::new())));
    let admission = TransferAdmission::new(Store::new(counter.clone()), "shared".into(), 4);
    let cancel = CancellationToken::new();
    for _ in 0..3 {
        counter.reset();
        let permits = futures_util::future::try_join_all(
            (0..4).map(|_| admission.wait_for_capacity(&cancel)),
        )
        .await
        .unwrap();
        assert_eq!((counter.request_count(), counter.put_requests()), (4, 4));
        for permit in permits {
            permit.release().await;
        }
        assert_eq!((counter.request_count(), counter.put_requests()), (8, 8));
    }
    admission.close();
    admission.wait().await;
}

#[tokio::test(start_paused = true)]
async fn successive_receives_share_one_claim_then_return_it_to_the_deployment() {
    use crab_storage::test_support::CountingObjectStore;

    let counter = Arc::new(CountingObjectStore::new(Arc::new(InMemory::new())));
    let admission = TransferAdmission::new(Store::new(counter.clone()), "shared".into(), 1);
    let cancel = CancellationToken::new();
    let first = admission.wait_for_capacity(&cancel).await.unwrap();
    tokio::time::advance(HANDOFF_WINDOW + Duration::from_secs(1)).await;
    let ready = admission.handoff.ready.notified();
    first.finish_receive();
    ready.await;
    assert_eq!(admission.local.available_permits(), 0);
    let next = admission.wait_for_capacity(&cancel).await.unwrap();
    assert_eq!(counter.request_count(), 1);
    let finished = Instant::now();
    next.finish_receive();
    admission.workers.close();
    admission.wait().await;
    assert_eq!(finished.elapsed(), Duration::ZERO);
    assert_eq!(counter.request_count(), 2);
    assert_eq!(admission.local.available_permits(), 1);
}

#[tokio::test(start_paused = true)]
async fn receive_handoff_expires_without_a_waiter_before_the_first_renewal() {
    let admission = fixture(1);
    let cancel = CancellationToken::new();
    let permit = admission.wait_for_capacity(&cancel).await.unwrap();
    let ready = admission.handoff.ready.notified();
    permit.finish_receive();
    ready.await;
    let start = Instant::now();
    admission.workers.close();
    admission.wait().await;
    assert_eq!(start.elapsed(), INTERACTIVE_WAIT / 4);
    assert_eq!(admission.local.available_permits(), 1);
}
