use super::*;
use futures_util::{StreamExt, stream::BoxStream};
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

const PREFIX: &str = "root/.crab/http-server/v1/admission";

fn projections(store: Store, local_capacity: usize) -> ProjectionAdmission {
    ProjectionAdmission::new(store, PREFIX.into(), local_capacity)
}

/// Claim a deployment slot without waiting for another holder.
async fn claim(
    admission: &ProjectionAdmission,
    cancellation: &CancellationToken,
) -> Result<TransferPermit, Error> {
    let local = Arc::clone(&admission.local)
        .try_acquire_owned()
        .map_err(|_| Error::Busy)?;
    admission.claim(local, cancellation).await
}

fn memory() -> Store {
    Store::new(Arc::new(InMemory::new()))
}

#[tokio::test]
async fn a_waiting_transfer_takes_the_next_free_slot() {
    let admission = TransferAdmission::new(1);
    let cancellation = CancellationToken::new();
    let held = admission.try_acquire(&cancellation).unwrap();
    let waiting = admission.wait_for_capacity(GIT_WAIT, &cancellation);
    tokio::pin!(waiting);
    assert!(futures_util::poll!(&mut waiting).is_pending());
    drop(held);
    // The slot already belongs to the waiter.
    assert!(matches!(
        admission.try_acquire(&cancellation),
        Err(Error::Busy)
    ));
    drop(waiting.await.unwrap());
    assert_eq!(admission.available_permits(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_waiting_transfer_gives_up_when_capacity_stays_busy() {
    let admission = TransferAdmission::new(1);
    let cancellation = CancellationToken::new();
    let _held = admission.try_acquire(&cancellation).unwrap();
    let started = Instant::now();
    assert!(matches!(
        admission.wait_for_capacity(GIT_WAIT, &cancellation).await,
        Err(Error::Busy)
    ));
    assert_eq!(started.elapsed(), GIT_WAIT);
}

#[tokio::test(start_paused = true)]
async fn a_line_of_transfers_lets_an_impatient_one_pass() {
    let admission = TransferAdmission::new(1);
    let cancellation = CancellationToken::new();
    let held = admission.try_acquire(&cancellation).unwrap();
    let mut first = Box::pin(admission.wait_in_line(&cancellation));
    let mut second = Box::pin(admission.wait_in_line(&cancellation));
    let mut impatient = Box::pin(admission.wait_for_capacity(INTERACTIVE_WAIT, &cancellation));
    assert!(futures_util::poll!(&mut first).is_pending());
    assert!(futures_util::poll!(&mut second).is_pending());
    assert!(futures_util::poll!(&mut impatient).is_pending());
    drop(held);
    drop(first.await.unwrap());
    drop(impatient.await.unwrap());
    drop(second.await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn a_transfer_in_line_waits_until_it_is_cancelled() {
    let admission = TransferAdmission::new(1);
    let cancellation = CancellationToken::new();
    let _held = admission.try_acquire(&cancellation).unwrap();
    let mut waiting = Box::pin(admission.wait_in_line(&cancellation));
    let early = tokio::time::timeout(10 * GIT_WAIT, &mut waiting).await;
    assert!(early.is_err());
    cancellation.cancel();
    assert!(matches!(waiting.await, Err(Error::Cancelled)));
}

#[tokio::test]
async fn a_drain_waits_for_transfers_and_then_refuses_new_ones() {
    let admission = TransferAdmission::new(2);
    let cancellation = CancellationToken::new();
    let held = admission.try_acquire(&cancellation).unwrap();
    {
        let drain = admission.drain();
        tokio::pin!(drain);
        assert!(futures_util::poll!(&mut drain).is_pending());
        drop(held);
        drain.await;
    }
    assert!(matches!(
        admission.wait_for_capacity(GIT_WAIT, &cancellation).await,
        Err(Error::Cancelled)
    ));
}

#[tokio::test]
async fn projections_share_fixed_deployment_capacity_across_replica_limits() {
    let store = memory();
    let small = projections(store.clone(), 1);
    let large = projections(store, DATASET_PROJECTION_CAPACITY);
    let cancel = CancellationToken::new();
    let first = claim(&small, &cancel).await.unwrap();
    assert!(matches!(claim(&small, &cancel).await, Err(Error::Busy)));
    let mut remaining = Vec::new();
    for _ in 1..DATASET_PROJECTION_CAPACITY {
        remaining.push(claim(&large, &cancel).await.unwrap());
    }
    assert!(matches!(claim(&large, &cancel).await, Err(Error::Busy)));
    let pool = &small.handoff;
    let ready = pool.ready.notified();
    drop(first);
    ready.await;
    assert_eq!(small.local.available_permits(), 0);
    assert_eq!(small.available_permits(), 1);
    assert!(matches!(claim(&large, &cancel).await, Err(Error::Busy)));
    small.close();
    small.wait().await;
    claim(&large, &cancel).await.unwrap().release().await;
    for permit in remaining {
        permit.release().await;
    }
}

#[tokio::test]
async fn projection_handoff_reuses_one_acknowledged_ticket() {
    use crab_storage::test_support::CountingObjectStore;

    let counter = Arc::new(CountingObjectStore::new(Arc::new(InMemory::new())));
    let admission = projections(Store::new(counter.clone()), 1);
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
    let admission = projections(memory(), 1);
    let cancellation = CancellationToken::new();
    let permit = admission.wait_for_capacity(&cancellation).await.unwrap();

    admission.probe().await.unwrap();

    permit.release().await;
    admission.close();
    admission.wait().await;
}

#[tokio::test]
async fn startup_probe_rejects_read_only_storage() {
    let store = Arc::new(WriteDeniedStore {
        inner: InMemory::new(),
    });
    let admission = projections(Store::new(store), 1);

    let error = admission.probe().await.unwrap_err();

    assert!(matches!(error, CoordinationError::ObjectStore { .. }));
}

#[tokio::test]
async fn cancellation_does_not_claim_a_slot() {
    let admission = projections(memory(), 1);
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    assert!(matches!(
        admission.wait_for_capacity(&cancellation).await,
        Err(Error::Cancelled)
    ));
    assert_eq!(admission.available_permits(), 1);
    admission.close();
    admission.wait().await;
}

#[tokio::test]
async fn lost_lease_cancels_the_owned_projection() {
    let store = memory();
    let admission =
        ProjectionAdmission::with_ttl(store.clone(), PREFIX.into(), 1, Duration::from_secs(3));
    let cancellation = CancellationToken::new();
    let permit = admission.wait_for_capacity(&cancellation).await.unwrap();
    let slots = Path::from(format!("{PREFIX}/locks/internal"));
    let mut claimed = store.inner().list(Some(&slots));
    let path = claimed.next().await.unwrap().unwrap().location;
    drop(claimed);
    store
        .put_overwrite(&path, bytes::Bytes::from_static(b"replaced"))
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
async fn concurrent_projections_claim_each_local_slot_with_one_conditional_put() {
    use crab_storage::test_support::CountingObjectStore;

    let counter = Arc::new(CountingObjectStore::new(Arc::new(InMemory::new())));
    let admission = projections(Store::new(counter.clone()), DATASET_PROJECTION_CAPACITY);
    let cancel = CancellationToken::new();
    for _ in 0..3 {
        counter.reset();
        let permits = futures_util::future::try_join_all(
            (0..DATASET_PROJECTION_CAPACITY).map(|_| admission.wait_for_capacity(&cancel)),
        )
        .await
        .unwrap();
        assert_eq!((counter.request_count(), counter.put_requests()), (8, 8));
        for permit in permits {
            permit.release().await;
        }
        assert_eq!((counter.request_count(), counter.put_requests()), (16, 16));
    }
    admission.close();
    admission.wait().await;
}
