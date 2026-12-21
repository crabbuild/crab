use std::fmt;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use bytes::Bytes;
use crab_metadata::capsule_protocol::{CapsuleGitPack, CapsuleRefEdit};
use crab_storage::{
    ImmutableWriteVerification, StorageObservation, StorageObserver, StorageOperation,
    StorageOutcome,
};
use futures_util::stream::BoxStream;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMode, PutMultipartOptions, PutOptions, PutPayload, PutResult, memory::InMemory, path::Path,
};

use super::*;

#[derive(Default)]
struct RecordingObserver {
    observations: Mutex<Vec<StorageObservation>>,
}

impl StorageObserver for RecordingObserver {
    fn started(&self, _operation: StorageOperation) {}

    fn finished(&self, observation: StorageObservation) {
        self.observations.lock().unwrap().push(observation);
    }
}

#[derive(Debug)]
struct LostHeadReplyStore {
    inner: Arc<dyn ObjectStore>,
    head_path: String,
    lost: AtomicBool,
    reject: AtomicBool,
    reject_once: AtomicBool,
}

impl fmt::Display for LostHeadReplyStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("LostHeadReplyStore")
    }
}

#[async_trait::async_trait]
impl ObjectStore for LostHeadReplyStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        if location.as_ref() == self.head_path
            && (self.reject.load(Ordering::Acquire)
                || self.reject_once.swap(false, Ordering::AcqRel))
            && !matches!(options.mode, PutMode::Overwrite)
        {
            return Err(object_store::Error::Generic {
                store: "capsule-protocol-root-test",
                source: Box::new(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "ref-head update rejected before upstream",
                )),
            });
        }
        let lose_reply = location.as_ref() == self.head_path
            && !matches!(options.mode, PutMode::Overwrite)
            && !self.lost.swap(true, Ordering::AcqRel);
        let result = self.inner.put_opts(location, payload, options).await?;
        if lose_reply {
            return Err(object_store::Error::Generic {
                store: "capsule-protocol-root-test",
                source: Box::new(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "lost ref-head update reply",
                )),
            });
        }
        Ok(result)
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        self.inner.get_opts(location, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, options).await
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

fn transaction(base: &RootSnapshot, old: Option<&str>, new: &str) -> CapsuleTransaction {
    CapsuleTransaction::new(
        base.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            old.map(str::to_owned),
            Some(new.to_owned()),
            None,
        )],
    )
    .unwrap()
}

fn multi_ref_transaction(base: &RootSnapshot) -> CapsuleTransaction {
    CapsuleTransaction::new(
        base.record().digest(),
        vec![
            CapsuleRefEdit::new("refs/heads/main", None, Some("2".repeat(40)), None),
            CapsuleRefEdit::new("refs/heads/feature", None, Some("3".repeat(40)), None),
        ],
    )
    .unwrap()
}

pub(super) fn capsule(transaction: &CapsuleTransaction) -> Capsule {
    Capsule::build(
        transaction,
        vec![
            CapsuleGitPack::new(
                Bytes::from_static(b"PACK capsule-protocol test"),
                Bytes::from_static(b"index"),
                Bytes::from_static(b"reverse"),
                Bytes::from_static(b"locator"),
                "4".repeat(40),
                1,
            )
            .unwrap(),
        ],
        Vec::new(),
    )
    .unwrap()
}

struct MemorySource(Bytes);

#[async_trait::async_trait]
impl crab_storage::MultipartUploadSource for MemorySource {
    async fn byte_len(&self) -> crab_storage::Result<u64> {
        Ok(self.0.len() as u64)
    }

    async fn read_exact(&self, offset: u64, length: usize) -> crab_storage::Result<Bytes> {
        Ok(self.0.slice(offset as usize..offset as usize + length))
    }
}

fn streamed_fixture(
    transaction: &CapsuleTransaction,
) -> (
    crab_metadata::capsule_protocol::StreamedLeafRun,
    Arc<MemorySource>,
    CapsuleRun,
) {
    use crab_metadata::capsule_protocol::{DetachedGitPack, DetachedPackCapsule, StreamedLeafRun};
    let pack = Bytes::from(vec![7; 3 * 1024 * 1024]);
    let members = vec![vec![[4; 20]]];
    let expected = CapsuleRun::leaf_with_member_oids(
        Capsule::build(
            transaction,
            vec![
                CapsuleGitPack::new(
                    pack.clone(),
                    Bytes::from_static(b"index"),
                    Bytes::from_static(b"reverse"),
                    Bytes::from_static(b"locator"),
                    "4".repeat(40),
                    1,
                )
                .unwrap(),
            ],
            Vec::new(),
        )
        .unwrap(),
        members.clone(),
    )
    .unwrap();
    let prefix = DetachedPackCapsule::prefix(transaction).unwrap();
    let mut hasher = blake3::Hasher::new();
    hasher.update(&prefix);
    hasher.update(&pack);
    let detached = DetachedPackCapsule::build(
        transaction,
        DetachedGitPack {
            length: pack.len() as u64,
            blake3: blake3::hash(&pack).to_hex().to_string(),
            index: Bytes::from_static(b"index"),
            reverse_index: Bytes::from_static(b"reverse"),
            locator: Bytes::from_static(b"locator"),
            git_checksum: "4".repeat(40),
            object_count: 1,
        },
        Vec::new(),
        hasher,
    )
    .unwrap();
    let run = StreamedLeafRun::build(detached, members).unwrap();
    let mut wire = prefix.to_vec();
    wire.extend_from_slice(&pack);
    wire.extend_from_slice(run.suffix());
    let body = Arc::new(MemorySource(Bytes::from(wire)));
    (run, body, expected)
}

#[tokio::test]
async fn initial_streamed_publication_uses_one_metadata_write_and_supports_later_pushes() {
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(Arc::new(InMemory::new())).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/initial".to_owned());
    let base = initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let creation = multi_ref_transaction(&base);
    let (run, body, _) = streamed_fixture(&creation);
    let cancel = tokio_util::sync::CancellationToken::new();
    observer.observations.lock().unwrap().clear();
    let published = publish_initial_streamed(&router, base, &creation, &run, body, &cancel)
        .await
        .unwrap();
    let metadata = observer
        .observations
        .lock()
        .unwrap()
        .iter()
        .map(|item| item.operation)
        .filter(|op| {
            !matches!(
                op,
                StorageOperation::MultipartStart
                    | StorageOperation::MultipartPart
                    | StorageOperation::MultipartComplete
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(metadata, [StorageOperation::Head, StorageOperation::Put]);
    let root = published.record().root();
    assert_eq!(root.generation(), 1);
    assert_eq!(root.capsule_frontier()[0].hash(), run.hash());
    for edit in creation.edits() {
        assert_eq!(
            root.refs().get(edit.ref_name()).map(String::as_str),
            edit.new_oid()
        );
    }

    let update = transaction(&published, Some(&"2".repeat(40)), &"5".repeat(40));
    publish(&router, published, &update, capsule(&update))
        .await
        .unwrap();
    let current = open_root(&router).await.unwrap();
    for (name, digit) in [("refs/heads/main", "5"), ("refs/heads/feature", "3")] {
        let head = read_ref_head(&router, current.record().root(), name)
            .await
            .unwrap();
        assert_eq!(head.visible.oid(), Some(digit.repeat(40).as_str()));
    }
}

#[tokio::test]
async fn initial_publication_recovers_a_lost_root_reply_and_rejects_a_stale_writer() {
    let inner = Arc::new(InMemory::new());
    let seed = StoreLayout::new(Store::new(inner.clone()), "repositories/lost".to_owned());
    let base = initialize(&seed, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let fault = Arc::new(LostHeadReplyStore {
        inner,
        head_path: seed.capsule_root_path().to_string(),
        lost: AtomicBool::new(false),
        reject: AtomicBool::new(false),
        reject_once: AtomicBool::new(false),
    });
    let router = StoreLayout::new(Store::new(fault.clone()), seed.repo_prefix().to_owned());
    let creation = multi_ref_transaction(&base);
    let (run, body, _) = streamed_fixture(&creation);
    let cancel = tokio_util::sync::CancellationToken::new();
    let published = publish_initial_streamed(&router, base.clone(), &creation, &run, body, &cancel)
        .await
        .unwrap();
    assert!(fault.lost.load(Ordering::Acquire));
    let stale = transaction(&base, None, &"6".repeat(40));
    let (run, body, _) = streamed_fixture(&stale);
    let result = publish_initial_streamed(&router, base, &stale, &run, body, &cancel).await;
    assert!(matches!(result, Err(WriteError::CapsuleRootChanged { .. })));
    assert_eq!(
        open_root(&router).await.unwrap().record().digest(),
        published.record().digest()
    );
}

#[tokio::test]
async fn streamed_publication_stores_the_canonical_run_and_publishes_every_ref() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/streamed".to_owned());
    let base = initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let transaction = multi_ref_transaction(&base);
    let (run, body, expected) = streamed_fixture(&transaction);
    let cancel = tokio_util::sync::CancellationToken::new();
    publish_streamed(&router, base, &transaction, &run, body.clone(), &cancel)
        .await
        .unwrap();
    let (stored, _) = router
        .store()
        .get_with_etag_bounded(&router.capsule_path(run.hash()), run.size())
        .await
        .unwrap();
    assert_eq!(stored, *expected.bytes());
    let root = open_root(&router).await.unwrap();
    for edit in transaction.edits() {
        let head = read_ref_head(&router, root.record().root(), edit.ref_name())
            .await
            .unwrap();
        assert_eq!(head.visible.oid(), edit.new_oid());
    }
    // A retried attempt finds the immutable run and only races on ref heads.
    let retry = publish_streamed(&router, root, &transaction, &run, body, &cancel).await;
    assert!(matches!(
        retry,
        Err(WriteError::RefChanged { .. } | WriteError::CorruptObject { .. })
    ));
}

#[tokio::test]
async fn large_publication_keeps_the_async_runtime_available() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/responsive".to_owned());
    let base = initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let transaction = transaction(&base, None, &"2".repeat(40));
    let capsule = Capsule::build(
        &transaction,
        vec![
            CapsuleGitPack::new(
                Bytes::from(vec![0; 16 * 1024 * 1024]),
                Bytes::from_static(b"index"),
                Bytes::from_static(b"reverse"),
                Bytes::from_static(b"locator"),
                "4".repeat(40),
                1,
            )
            .unwrap(),
        ],
        Vec::new(),
    )
    .unwrap();
    let (started, ready) = tokio::sync::oneshot::channel();
    let publication = tokio::spawn(async move {
        started.send(()).unwrap();
        prepare_publication(&router, base, &transaction, capsule).await
    });
    ready.await.unwrap();
    // Lease-renewal tasks must run while a large leaf is encoded, even
    // when storage itself never suspends the publication future.
    assert!(!publication.is_finished());
    publication.await.unwrap().unwrap();
}

#[tokio::test]
async fn clean_publication_uses_five_requests_including_epoch_confirmation() {
    let inner = Arc::new(InMemory::new());
    let seed_store = Store::new(inner.clone());
    let seed_router = StoreLayout::new(seed_store.clone(), "repositories/test".to_owned());
    initialize(&seed_router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();

    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store.clone(), "repositories/test".to_owned());
    let base = open_root(&router).await.unwrap();
    let transaction = transaction(&base, None, &"2".repeat(40));
    let capsule = capsule(&transaction);

    let published = publish(&router, base, &transaction, capsule).await.unwrap();

    assert_eq!(published.record().root().generation(), 0);
    let operations = observer
        .observations
        .lock()
        .unwrap()
        .iter()
        .filter(|observation| observation.outcome == StorageOutcome::Success)
        .map(|observation| observation.operation)
        .collect::<Vec<_>>();
    assert_eq!(
        operations,
        vec![
            StorageOperation::Get,
            StorageOperation::Put,
            StorageOperation::Get,
            StorageOperation::Put,
            StorageOperation::Get,
        ]
    );
}

#[tokio::test]
async fn checksum_qualified_publication_uses_four_requests_including_epoch_confirmation() {
    let inner = Arc::new(InMemory::new());
    let seed_store = Store::new(inner.clone());
    let seed_router = StoreLayout::new(seed_store, "repositories/test".to_owned());
    initialize(&seed_router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();

    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner)
        .with_immutable_write_verification(ImmutableWriteVerification::Sha256Checksum)
        .with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let base = open_root(&router).await.unwrap();
    let transaction = transaction(&base, None, &"2".repeat(40));
    let capsule = capsule(&transaction);

    let published = publish(&router, base, &transaction, capsule).await.unwrap();

    assert_eq!(published.record().root().generation(), 0);
    let operations = observer
        .observations
        .lock()
        .unwrap()
        .iter()
        .filter(|observation| observation.outcome == StorageOutcome::Success)
        .map(|observation| observation.operation)
        .collect::<Vec<_>>();
    assert_eq!(
        operations,
        vec![
            StorageOperation::Get,
            StorageOperation::Put,
            StorageOperation::Put,
            StorageOperation::Get,
        ]
    );
}

#[tokio::test]
async fn multi_ref_publication_commits_one_transaction_record() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let base = open_root(&router).await.unwrap();
    let transaction = multi_ref_transaction(&base);

    let published = publish(&router, base, &transaction, capsule(&transaction))
        .await
        .unwrap();

    let records = router
        .store()
        .list_prefix_bounded(&router.capsule_transactions_prefix(), 2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(records.len(), 1);
    let (record, _) = router
        .store()
        .get_with_etag_bounded(
            &records[0].location,
            crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
        )
        .await
        .unwrap();
    let record =
        crab_metadata::capsule_protocol::CapsuleTransactionRecord::decode(&record).unwrap();
    assert_eq!(
        record.status(),
        crab_metadata::capsule_protocol::CapsuleTransactionStatus::Committed
    );
    for (ref_name, expected) in [
        ("refs/heads/main", "2".repeat(40)),
        ("refs/heads/feature", "3".repeat(40)),
    ] {
        let head = read_ref_head(&router, published.record().root(), ref_name)
            .await
            .unwrap();
        assert_eq!(head.visible.oid(), Some(expected.as_str()));
        assert_eq!(
            head.head.prepared_activation_id(),
            Some(record.activation_id())
        );
    }
}

#[tokio::test]
async fn head_retarget_preserves_visible_per_ref_capsules() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let base = initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let transaction = multi_ref_transaction(&base);
    publish(&router, base.clone(), &transaction, capsule(&transaction))
        .await
        .unwrap();

    let retargeted = retarget_head(&router, base, "refs/heads/main", "refs/heads/feature")
        .await
        .unwrap();
    assert_eq!(retargeted.record().root().head(), "refs/heads/feature");
    for (ref_name, expected) in [
        ("refs/heads/main", "2".repeat(40)),
        ("refs/heads/feature", "3".repeat(40)),
    ] {
        let head = read_ref_head(&router, retargeted.record().root(), ref_name)
            .await
            .unwrap();
        assert_eq!(head.visible.oid(), Some(expected.as_str()));
    }
}

#[tokio::test]
async fn planned_single_ref_uses_transaction_marker_and_repairs_its_receipt() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let base = open_root(&router).await.unwrap();
    let plan_id = "9".repeat(64);
    let transaction = CapsuleTransaction::for_plan(
        base.record().digest(),
        &plan_id,
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();

    publish(&router, base, &transaction, capsule(&transaction))
        .await
        .unwrap();
    let receipt = crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
        router.store(),
        &router,
        &plan_id,
    )
    .await
    .unwrap()
    .unwrap();
    router
        .store()
        .delete(&router.capsule_plan_receipt_path(&plan_id))
        .await
        .unwrap();
    router
        .store()
        .delete(&router.capsule_committed_transaction_path(receipt.activation_id()))
        .await
        .unwrap();

    let repaired = crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
        router.store(),
        &router,
        &plan_id,
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(receipt, repaired);
    assert_eq!(
        repaired.transaction().id().unwrap(),
        transaction.id().unwrap()
    );
    router
        .store()
        .get_with_etag_bounded(
            &router.capsule_committed_transaction_path(repaired.activation_id()),
            crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn coordinated_publication_separates_immutable_prepare_from_visibility() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let base = open_root(&router).await.unwrap();
    let transaction = transaction(&base, None, &"2".repeat(40));
    let prepared =
        prepare_coordinated_publication(&router, base.clone(), &transaction, capsule(&transaction))
            .await
            .unwrap();
    let descriptor = prepared.descriptor().clone();
    let rebuilt = coordinated_publication_descriptor(
        &descriptor.base_root_digest,
        &descriptor.transaction_id,
        &descriptor.run_hash,
        descriptor.run_size,
    );

    let before = read_ref_head(&router, base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(before.visible.oid(), None);
    assert_eq!(descriptor.transaction_id, transaction.id().unwrap());
    assert_eq!(descriptor.base_root_digest, base.record().digest());
    assert_eq!(rebuilt, descriptor);

    materialize_coordinated_publication(&router, prepared)
        .await
        .unwrap();

    let after = read_ref_head(&router, base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(
        after.visible.oid(),
        Some("2222222222222222222222222222222222222222")
    );
    let (record, _) = router
        .store()
        .get_with_etag_bounded(
            &router.capsule_transaction_path(&descriptor.activation_id),
            crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
        )
        .await
        .unwrap();
    assert_eq!(
        crab_metadata::capsule_protocol::CapsuleTransactionRecord::decode(&record)
            .unwrap()
            .status(),
        crab_metadata::capsule_protocol::CapsuleTransactionStatus::Committed
    );
}

#[tokio::test]
async fn coordinated_repair_replays_verified_run_and_is_idempotent() {
    let source = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/test".to_owned(),
    );
    let target = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/test".to_owned(),
    );
    let source_base = initialize(&source, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let target_base = initialize(&target, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let transaction = transaction(&source_base, None, &"2".repeat(40));
    let prepared =
        prepare_coordinated_publication(&source, source_base, &transaction, capsule(&transaction))
            .await
            .unwrap();
    let descriptor = prepared.descriptor().clone();
    let source_path = source.capsule_path(&descriptor.run_hash);
    let (run, _) = source
        .store()
        .get_with_etag_bounded(&source_path, descriptor.run_size)
        .await
        .unwrap();
    target
        .store()
        .put_if_absent_verified(&target.capsule_path(&descriptor.run_hash), run)
        .await
        .unwrap();

    materialize_coordinated_repair(&target, target_base.clone(), &descriptor, None)
        .await
        .unwrap();
    materialize_coordinated_repair(&target, target_base.clone(), &descriptor, None)
        .await
        .unwrap();

    let head = read_ref_head(&target, target_base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(
        head.visible.oid(),
        Some("2222222222222222222222222222222222222222")
    );
    assert_eq!(
        head.visible.transaction_id(),
        Some(descriptor.transaction_id.as_str())
    );
}

#[tokio::test]
async fn coordinated_repair_rebuilds_batched_ref_compaction() {
    let source = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/test".to_owned(),
    );
    let target = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/test".to_owned(),
    );
    let source_base = initialize(&source, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let target_base = initialize(&target, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let mut previous = None;

    for sequence in 1..=32_u64 {
        let next = format!("{sequence:040x}");
        let transaction = transaction(&source_base, previous.as_deref(), &next);
        let prepared = prepare_coordinated_publication(
            &source,
            source_base.clone(),
            &transaction,
            capsule(&transaction),
        )
        .await
        .unwrap();
        let descriptor = prepared.descriptor().clone();
        let (leaf, _) = source
            .store()
            .get_with_etag_bounded(
                &source.capsule_path(&descriptor.run_hash),
                descriptor.run_size,
            )
            .await
            .unwrap();
        target
            .store()
            .put_if_absent_verified(&target.capsule_path(&descriptor.run_hash), leaf)
            .await
            .unwrap();
        materialize_coordinated_publication(&source, prepared)
            .await
            .unwrap();
        materialize_coordinated_repair(&target, target_base.clone(), &descriptor, None)
            .await
            .unwrap();
        previous = Some(next);
    }

    let source_head = read_ref_head(&source, source_base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    let target_head = read_ref_head(&target, target_base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(source_head.visible, target_head.visible);
    assert_eq!(target_head.visible.frontier().len(), 1);
    assert_eq!(target_head.visible.frontier()[0].level(), 5);
}

#[tokio::test]
async fn coordinated_repair_publishes_plan_receipt_for_fresh_activation() {
    let source = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/test".to_owned(),
    );
    let target = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/test".to_owned(),
    );
    let source_base = initialize(&source, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let target_base = initialize(&target, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let plan_id = "9".repeat(64);
    let planned_transaction = CapsuleTransaction::for_plan(
        source_base.record().digest(),
        &plan_id,
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let prepared = prepare_coordinated_publication(
        &source,
        source_base,
        &planned_transaction,
        capsule(&planned_transaction),
    )
    .await
    .unwrap();
    let descriptor = prepared.descriptor().clone();
    for path in [
        source.capsule_path(&descriptor.run_hash),
        source.capsule_plan_intent_path(&plan_id),
    ] {
        let (body, _) = source.store().get_with_etag(&path).await.unwrap();
        target
            .store()
            .put_if_absent_verified(&path, body)
            .await
            .unwrap();
    }
    let aborted = crab_metadata::capsule_protocol::CapsuleTransactionRecord::preparing(
        descriptor.activation_id.clone(),
        descriptor.transaction_id.clone(),
    )
    .unwrap()
    .abort()
    .unwrap();
    target
        .store()
        .create_strict(
            &target.capsule_transaction_path(&descriptor.activation_id),
            aborted.encode().unwrap(),
        )
        .await
        .unwrap();

    let repaired = materialize_coordinated_repair(&target, target_base.clone(), &descriptor, None)
        .await
        .unwrap();
    assert_ne!(repaired.activation_id(), descriptor.activation_id);
    let later = transaction(&target_base, Some(&"2".repeat(40)), &"3".repeat(40));
    publish(&target, target_base.clone(), &later, capsule(&later))
        .await
        .unwrap();
    let recovered = materialize_coordinated_repair(&target, target_base, &descriptor, None)
        .await
        .unwrap();
    assert_eq!(recovered.activation_id(), repaired.activation_id());
    let intent = crab_metadata::capsule_protocol::read_capsule_plan_intent(
        target.store(),
        &target,
        &plan_id,
    )
    .await
    .unwrap()
    .unwrap();
    let receipt = crab_metadata::capsule_protocol::publish_capsule_plan_repair_receipt(
        target.store(),
        &target,
        &intent,
        recovered.activation_id(),
    )
    .await
    .unwrap();

    assert_eq!(receipt.activation_id(), descriptor.activation_id);
    assert_eq!(receipt.committed_activation_id(), recovered.activation_id());
    assert_eq!(
        crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
            target.store(),
            &target,
            &plan_id,
        )
        .await
        .unwrap(),
        Some(receipt)
    );
}

#[tokio::test]
async fn aborting_a_prepared_attempt_prevents_late_multi_ref_commit() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let base = open_root(&router).await.unwrap();
    let transaction = transaction(&base, None, &"2".repeat(40));
    let transaction_id = transaction.id().unwrap();
    let snapshot = read_ref_head(&router, base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    let leaf = CapsuleRun::leaf(capsule(&transaction)).unwrap();
    let (prepared, _) = prepare_ref_successor(
        &router,
        snapshot,
        &transaction.edits()[0],
        &transaction_id,
        &run_pointer(&leaf).unwrap(),
        Some(&leaf),
        base.record().root().generation(),
    )
    .await
    .unwrap();
    let activation_id = "5".repeat(64);
    let record = crab_metadata::capsule_protocol::CapsuleTransactionRecord::preparing(
        activation_id.clone(),
        transaction_id.clone(),
    )
    .unwrap();
    let record_path = router.capsule_transaction_path(&activation_id);
    let record_etag = router
        .store()
        .create_strict_with_etag(&record_path, record.encode().unwrap())
        .await
        .unwrap();
    let state = prepared
        .candidate
        .visible(&std::collections::BTreeSet::new())
        .clone();
    let candidate = prepared
        .original
        .head
        .prepare(prepared.original.visible.clone(), activation_id, state)
        .unwrap();
    write_ref_head(&router, &prepared.original, &candidate)
        .await
        .unwrap();

    let visible = read_ref_head(&router, base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(visible.visible.oid(), None);
    let late_commit = router
        .store()
        .update(
            &record_path,
            record.commit().unwrap().encode().unwrap(),
            record_etag,
        )
        .await;
    assert!(matches!(
        late_commit,
        Err(StorageError::StateConflict { .. })
    ));
    let (stored, _) = router
        .store()
        .get_with_etag_bounded(
            &record_path,
            crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
        )
        .await
        .unwrap();
    assert_eq!(
        crab_metadata::capsule_protocol::CapsuleTransactionRecord::decode(&stored)
            .unwrap()
            .status(),
        crab_metadata::capsule_protocol::CapsuleTransactionStatus::Aborted
    );

    publish(&router, base, &transaction, capsule(&transaction))
        .await
        .unwrap();
}

#[tokio::test]
async fn larger_runs_batch_at_thirty_two_and_retain_sources() {
    // Tiny inputs fold earlier; larger leaves exercise the normal batching tier.
    let capsule = |transaction: &CapsuleTransaction| {
        Capsule::build(
            transaction,
            Vec::new(),
            vec![crab_metadata::capsule_protocol::CapsuleSection::new(
                crab_metadata::capsule_protocol::CapsuleSectionKind::FileData,
                bytes::Bytes::from(vec![7; 512 * 1024]),
            )],
        )
        .unwrap()
    };
    let inner = Arc::new(InMemory::new());
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner)
        .with_immutable_write_verification(ImmutableWriteVerification::Sha256Checksum)
        .with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let mut previous = None;
    let mut published = None;
    for sequence in 1..=31_u64 {
        let base = open_root(&router).await.unwrap();
        let next = format!("{sequence:040x}");
        let transaction = transaction(&base, previous.as_deref(), &next);
        published = Some(
            publish(&router, base, &transaction, capsule(&transaction))
                .await
                .unwrap(),
        );
        previous = Some(next);
    }

    let published = published.unwrap();
    let before = read_ref_head(&router, published.record().root(), "refs/heads/main")
        .await
        .unwrap();
    let prior_frontier = before.visible.frontier().to_vec();
    assert_eq!(prior_frontier.len(), 31);
    assert!(prior_frontier.iter().all(|pointer| pointer.level() == 0));

    let base = open_root(&router).await.unwrap();
    let next = format!("{:040x}", 32);
    let transaction = transaction(&base, previous.as_deref(), &next);
    observer.observations.lock().unwrap().clear();
    let published = publish(&router, base, &transaction, capsule(&transaction))
        .await
        .unwrap();
    let publication_operations = observer
        .observations
        .lock()
        .unwrap()
        .iter()
        .filter(|observation| observation.outcome == StorageOutcome::Success)
        .map(|observation| observation.operation)
        .collect::<Vec<_>>();
    assert_eq!(
        publication_operations
            .iter()
            .filter(|operation| **operation == StorageOperation::Get)
            .count(),
        33
    );
    assert_eq!(
        publication_operations
            .iter()
            .filter(|operation| **operation == StorageOperation::Put)
            .count(),
        // Source lifetime adds one immutable segment and its per-ref CAS
        // before the ref can stop exposing the original bodies to GC.
        5
    );

    let source_heads = router
        .store()
        .list_prefix(&router.capsule_source_heads_prefix())
        .await
        .unwrap()
        .into_iter()
        .map(|object| object.location)
        .collect::<Vec<_>>();
    let retained =
        crab_metadata::capsule_protocol::load_retained_capsule_sources(&router, &source_heads)
            .await
            .unwrap();
    let mut expected_sources = prior_frontier.clone();
    expected_sources.sort_by(|left, right| left.hash().cmp(right.hash()));
    assert_eq!(retained.runs(), expected_sources);

    let head = read_ref_head(&router, published.record().root(), "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(head.visible.frontier().len(), 1);
    assert_eq!(head.visible.frontier()[0].level(), 5);
    let run =
        crab_metadata::capsule_protocol::load_capsule_run(&router, &head.visible.frontier()[0])
            .await
            .unwrap();
    assert_eq!(run.transaction_ids().len(), 32);
    for pointer in prior_frontier {
        let old_run = crab_metadata::capsule_protocol::load_capsule_run(&router, &pointer)
            .await
            .unwrap();
        assert_eq!(old_run.hash(), pointer.hash());
    }
}

#[tokio::test]
async fn batched_ref_compaction_stays_below_ten_requests_per_push() {
    let inner = Arc::new(InMemory::new());
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner)
        .with_immutable_write_verification(ImmutableWriteVerification::Sha256Checksum)
        .with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    observer.observations.lock().unwrap().clear();

    let mut previous = None;
    let mut published = None;
    for sequence in 1..=65_u64 {
        let base = open_root(&router).await.unwrap();
        let next = format!("{sequence:040x}");
        let transaction = transaction(&base, previous.as_deref(), &next);
        published = Some(
            publish(&router, base, &transaction, capsule(&transaction))
                .await
                .unwrap(),
        );
        previous = Some(next);
    }

    let published = published.unwrap();
    assert_eq!(published.record().root().generation(), 0);
    let head = read_ref_head(&router, published.record().root(), "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(
        head.visible
            .frontier()
            .iter()
            .map(CapsulePointer::level)
            .collect::<Vec<_>>(),
        vec![6, 0]
    );
    let request_count = observer
        .observations
        .lock()
        .unwrap()
        .iter()
        .filter(|observation| observation.outcome == StorageOutcome::Success)
        .count();
    assert!(request_count < 650, "request count was {request_count}");
    assert!((request_count as f64 / 65.0) < 10.0);
}

#[tokio::test]
async fn five_hundred_pushes_roll_up_to_one_bounded_ref_run() {
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(Arc::new(InMemory::new()))
        .with_immutable_write_verification(ImmutableWriteVerification::Sha256Checksum)
        .with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let mut base = initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let mut previous = None;
    let mut expected_transactions = Vec::with_capacity(1000);
    let mut total_requests = 0_usize;
    let mut first_run_hash = None;

    observer.observations.lock().unwrap().clear();
    for sequence in 1..=1000_u64 {
        let next = format!("{sequence:040x}");
        let transaction = transaction(&base, previous.as_deref(), &next);
        expected_transactions.push(transaction.id().unwrap().to_owned());
        observer.observations.lock().unwrap().clear();
        base = publish(&router, base, &transaction, capsule(&transaction))
            .await
            .unwrap();
        total_requests += observer
            .observations
            .lock()
            .unwrap()
            .iter()
            .filter(|observation| observation.outcome == StorageOutcome::Success)
            .count();
        previous = Some(next);
        if sequence == 500 {
            let head = read_ref_head(&router, base.record().root(), "refs/heads/main")
                .await
                .unwrap();
            assert_eq!(head.visible.oid(), previous.as_deref());
            assert_eq!(head.visible.frontier().len(), 1);
            let pointer = &head.visible.frontier()[0];
            assert_eq!(pointer.capsule_count(), 500);
            let run = crab_metadata::capsule_protocol::load_capsule_run(&router, pointer)
                .await
                .unwrap();
            assert_eq!(run.transaction_ids(), expected_transactions[..500]);
            first_run_hash = Some(pointer.hash().to_owned());
        }
    }

    let head = read_ref_head(&router, base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(head.visible.oid(), previous.as_deref());
    assert_eq!(head.visible.frontier().len(), 2);
    assert!(
        head.visible
            .frontier()
            .iter()
            .all(|pointer| pointer.capsule_count() == 500)
    );
    assert_eq!(
        head.visible.frontier()[0].hash(),
        first_run_hash.as_deref().unwrap()
    );
    for (pointer, expected) in head
        .visible
        .frontier()
        .iter()
        .zip(expected_transactions.chunks(500))
    {
        let run = crab_metadata::capsule_protocol::load_capsule_run(&router, pointer)
            .await
            .unwrap();
        assert_eq!(run.transaction_ids(), expected);
    }
    assert!((total_requests as f64 / 1000.0) < 10.0);
}

#[tokio::test]
async fn checkpoint_may_split_a_compacted_ref_run() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let mut base = initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let mut previous = None;
    let mut checkpoint_transaction = None;
    let mut checkpoint_runs = None;

    for sequence in 1..=64_u64 {
        let next = format!("{sequence:040x}");
        let transaction = transaction(&base, previous.as_deref(), &next);
        base = publish(&router, base, &transaction, capsule(&transaction))
            .await
            .unwrap();
        previous = Some(next);
        if sequence == 40 {
            checkpoint_transaction = Some(transaction.id().unwrap());
            checkpoint_runs = Some(
                read_ref_head(&router, base.record().root(), "refs/heads/main")
                    .await
                    .unwrap()
                    .visible
                    .frontier()
                    .to_vec(),
            );
        }
    }

    let checkpoint_transaction = checkpoint_transaction.unwrap();
    let checkpoint_runs = checkpoint_runs.unwrap();
    let mut sources = Vec::new();
    for pointer in &checkpoint_runs {
        let run = crab_metadata::capsule_protocol::load_capsule_run(&router, pointer)
            .await
            .unwrap();
        sources.push(
            crab_metadata::capsule_protocol::PackSourceDescriptor::from_capsule_run(&run).unwrap(),
        );
    }
    let checkpoint = LayeredCheckpoint::build(
        base.record().root().generation(),
        base.record().digest(),
        sources,
        crab_metadata::capsule_protocol::PointerCatalog::new(),
        None,
    )
    .unwrap();
    let checkpointed = publish_ref_layered_checkpoint(
        &router,
        base,
        &checkpoint,
        std::collections::BTreeMap::from([("refs/heads/main".to_owned(), format!("{:040x}", 40))]),
        std::collections::BTreeMap::new(),
        std::collections::BTreeMap::from([(
            "refs/heads/main".to_owned(),
            checkpoint_transaction.clone(),
        )]),
        checkpoint_runs,
    )
    .await
    .unwrap();
    let stored = crab_metadata::capsule_protocol::load_layered_checkpoint(
        &router,
        checkpointed.record().root().checkpoint().unwrap(),
        u64::MAX,
    )
    .await
    .unwrap();
    assert_eq!(stored.sources(), checkpoint.sources());

    let visible = read_ref_head(&router, checkpointed.record().root(), "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(visible.visible.oid(), Some(format!("{:040x}", 64).as_str()));
    assert_eq!(
        visible.visible.checkpoint_transaction_id(),
        Some(checkpoint_transaction.as_str())
    );
    assert_eq!(visible.visible.frontier().len(), 1);
    assert_eq!(visible.visible.frontier()[0].level(), 6);
    let catalog =
        crab_metadata::capsule_protocol::load_pointer_catalog_from_root(&router, &checkpointed)
            .await
            .unwrap();
    assert!(catalog.files().is_empty());
}

#[tokio::test]
async fn restore_epoch_makes_a_late_old_epoch_publication_invisible() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let base = initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let first = transaction(&base, None, &"2".repeat(40));
    let base = publish(&router, base, &first, capsule(&first))
        .await
        .unwrap();
    let visible = read_ref_head(&router, base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    let run =
        crab_metadata::capsule_protocol::load_capsule_run(&router, &visible.visible.frontier()[0])
            .await
            .unwrap();
    let source =
        crab_metadata::capsule_protocol::PackSourceDescriptor::from_capsule_run(&run).unwrap();
    let checkpoint = LayeredCheckpoint::build(
        base.record().root().generation(),
        base.record().digest(),
        vec![source],
        crab_metadata::capsule_protocol::PointerCatalog::new(),
        None,
    )
    .unwrap();
    let checkpointed = publish_ref_layered_checkpoint(
        &router,
        base,
        &checkpoint,
        std::collections::BTreeMap::from([("refs/heads/main".to_owned(), "2".repeat(40))]),
        std::collections::BTreeMap::new(),
        std::collections::BTreeMap::from([("refs/heads/main".to_owned(), first.id().unwrap())]),
        visible.visible.frontier().to_vec(),
    )
    .await
    .unwrap();
    // A push after a checkpoint carries a checkpoint-relative frontier;
    // retiring its epoch must hide both that frontier and its catalog delta.
    let late = transaction(&checkpointed, Some(&"2".repeat(40)), &"3".repeat(40));
    let prepared = prepare_publication(&router, checkpointed.clone(), &late, capsule(&late))
        .await
        .unwrap();
    let fenced = begin_restore(
        &router,
        checkpointed,
        crab_metadata::capsule_protocol::GcFence::new("f".repeat(64), 1).unwrap(),
        "e".repeat(64),
    )
    .await
    .unwrap();

    let error = publish_prepared(&router, prepared).await.unwrap_err();
    assert!(matches!(error, WriteError::CapsuleRefEpochChanged { .. }));
    let visible = read_ref_head(&router, fenced.record().root(), "refs/heads/main")
        .await
        .unwrap();
    let expected = "2".repeat(40);
    assert_eq!(visible.visible.oid(), Some(expected.as_str()));
    assert_eq!(visible.head.ref_epoch(), fenced.record().root().ref_epoch());

    let restored_oid = "4".repeat(40);
    let visibility_index = crab_metadata::git_visibility::GitVisibilityIndex::new(
        fenced.record().root().generation(),
        "6".repeat(64),
        "7".repeat(64),
        std::collections::BTreeMap::from([(
            "refs/heads/recovered".to_owned(),
            vec![restored_oid.clone()],
        )]),
    )
    .unwrap();
    let pack = CapsuleGitPack::new(
        Bytes::from_static(b"RESTORED PACK"),
        Bytes::from_static(b"restored index"),
        Bytes::from_static(b"restored reverse"),
        Bytes::from_static(b"restored locator"),
        "5".repeat(40),
        1,
    )
    .unwrap();
    let source = crab_metadata::capsule_protocol::PackLayer::build(&pack)
        .unwrap()
        .source_descriptor()
        .unwrap();
    let visibility = crab_metadata::capsule_protocol::LayeredVisibilitySnapshot::from_index(
        &visibility_index,
        &crab_metadata::capsule_protocol::source_catalog_digest(std::slice::from_ref(&source))
            .unwrap(),
    )
    .unwrap();
    let mut restored_catalog = crab_metadata::capsule_protocol::PointerCatalog::new();
    restored_catalog
        .insert_xorb(
            "8".repeat(64),
            crab_metadata::capsule_protocol::XorbCatalogEntry::new(
                100,
                "9".repeat(64),
                vec![crab_metadata::capsule_protocol::XorbChunkEntry::new(
                    "a".repeat(64),
                    9,
                )],
            ),
        )
        .unwrap();
    restored_catalog
        .insert_shard(
            "b".repeat(64),
            crab_metadata::capsule_protocol::ShardCatalogEntry::new(50, vec!["8".repeat(64)]),
        )
        .unwrap();
    restored_catalog
        .insert_file(
            "c".repeat(64),
            crab_metadata::capsule_protocol::FileCatalogEntry::new(9, "b".repeat(64)),
        )
        .unwrap();
    let restore_checkpoint_body = LayeredCheckpoint::build(
        fenced.record().root().generation(),
        fenced.record().digest(),
        vec![source],
        restored_catalog.clone(),
        Some(visibility),
    )
    .unwrap();
    let restored = restore_checkpoint(
        &router,
        fenced.clone(),
        &restore_checkpoint_body,
        std::collections::BTreeMap::from([("refs/heads/recovered".to_owned(), restored_oid)]),
        std::collections::BTreeMap::new(),
        "refs/heads/recovered".to_owned(),
    )
    .await
    .unwrap();
    assert_eq!(
        restored.record().root().checkpoint(),
        Some(&restore_checkpoint_body.pointer().unwrap())
    );
    assert_eq!(
        restored.record().root().generation(),
        fenced.record().root().generation() + 1
    );
    assert_eq!(
        restored.record().root().ref_epoch(),
        fenced.record().root().ref_epoch()
    );
    assert_eq!(restored.record().root().head(), "refs/heads/recovered");
    assert_eq!(
        restored.record().root().history(),
        fenced.record().root().history()
    );
    let released = end_gc(&router, restored, &"f".repeat(64)).await.unwrap();
    assert!(released.record().root().gc_fence().is_none());
    assert_eq!(
        crab_metadata::capsule_protocol::load_pointer_catalog_from_root(&router, &released)
            .await
            .unwrap(),
        restored_catalog
    );
    let next = transaction(&released, None, &"d".repeat(40));
    publish(&router, released, &next, capsule(&next))
        .await
        .unwrap();
    assert_eq!(
        crab_metadata::capsule_protocol::load_pointer_catalog(&router)
            .await
            .unwrap(),
        restored_catalog
    );
}

#[tokio::test]
async fn checkpoint_retains_compacted_capsules_in_one_history_put() {
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(Arc::new(InMemory::new()))
        .with_immutable_write_verification(ImmutableWriteVerification::Sha256Checksum)
        .with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let base = initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let first_transaction = transaction(&base, None, &"2".repeat(40));
    let transaction_id = first_transaction.id().unwrap();
    let base = publish(
        &router,
        base,
        &first_transaction,
        capsule(&first_transaction),
    )
    .await
    .unwrap();
    let head = read_ref_head(&router, base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    let runs = head.visible.frontier().to_vec();
    let refs = std::collections::BTreeMap::from([("refs/heads/main".to_owned(), "2".repeat(40))]);
    let positions =
        std::collections::BTreeMap::from([("refs/heads/main".to_owned(), transaction_id)]);
    let run = crab_metadata::capsule_protocol::load_capsule_run(&router, &runs[0])
        .await
        .unwrap();
    let source =
        crab_metadata::capsule_protocol::PackSourceDescriptor::from_capsule_run(&run).unwrap();
    let checkpoint = LayeredCheckpoint::build(
        base.record().root().generation(),
        base.record().digest(),
        vec![source],
        crab_metadata::capsule_protocol::PointerCatalog::new(),
        None,
    )
    .unwrap();
    observer.observations.lock().unwrap().clear();

    let published = publish_ref_layered_checkpoint(
        &router,
        base,
        &checkpoint,
        refs.clone(),
        std::collections::BTreeMap::new(),
        positions.clone(),
        runs.clone(),
    )
    .await
    .unwrap();

    let history = published.record().root().history().unwrap();
    let segments =
        crab_metadata::capsule_protocol::load_history_chain(&router, history, 8, 1024 * 1024)
            .await
            .unwrap();
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0].refs(), &refs);
    assert_eq!(segments[0].compacted_ref_transactions(), &positions);
    assert_eq!(segments[0].capsule_runs(), runs);
    let stored = crab_metadata::capsule_protocol::load_layered_checkpoint(
        &router,
        segments[0].checkpoint(),
        u64::MAX,
    )
    .await
    .unwrap();
    assert_eq!(stored.sources(), checkpoint.sources());
    let puts = observer
        .observations
        .lock()
        .unwrap()
        .iter()
        .filter(|observation| {
            observation.outcome == StorageOutcome::Success
                && observation.operation == StorageOperation::Put
        })
        .count();
    assert_eq!(puts, 3, "checkpoint, history, and root are the only writes");

    let second = transaction(&published, Some(&"2".repeat(40)), &"4".repeat(40));
    let second_id = second.id().unwrap();
    let base = publish(&router, published, &second, capsule(&second))
        .await
        .unwrap();
    let head = read_ref_head(&router, base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    let run =
        crab_metadata::capsule_protocol::load_capsule_run(&router, &head.visible.frontier()[0])
            .await
            .unwrap();
    let mut sources = checkpoint.sources().to_vec();
    sources.push(
        crab_metadata::capsule_protocol::PackSourceDescriptor::from_capsule_run(&run).unwrap(),
    );
    let checkpoint = LayeredCheckpoint::build(
        base.record().root().generation(),
        base.record().digest(),
        sources,
        crab_metadata::capsule_protocol::PointerCatalog::new(),
        None,
    )
    .unwrap();
    let published = publish_ref_layered_checkpoint(
        &router,
        base,
        &checkpoint,
        std::collections::BTreeMap::from([("refs/heads/main".to_owned(), "4".repeat(40))]),
        std::collections::BTreeMap::new(),
        std::collections::BTreeMap::from([("refs/heads/main".to_owned(), second_id)]),
        head.visible.frontier().to_vec(),
    )
    .await
    .unwrap();
    let history = published.record().root().history().unwrap();
    let segments =
        crab_metadata::capsule_protocol::load_history_chain(&router, history, 8, 1024 * 1024)
            .await
            .unwrap();

    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].checkpoint().covered_generation(), 1);
    assert_eq!(segments[1].checkpoint().covered_generation(), 0);
    assert_eq!(segments[0].previous().unwrap().hash(), segments[1].hash());
    let stored = crab_metadata::capsule_protocol::load_layered_checkpoint(
        &router,
        segments[0].checkpoint(),
        u64::MAX,
    )
    .await
    .unwrap();
    assert_eq!(stored.sources(), checkpoint.sources());

    let newest = &segments[0];
    let replacement = HistorySegment::build(
        newest.checkpoint().clone(),
        None,
        HistorySegmentState::new(
            newest.refs().clone(),
            newest.peeled_refs().clone(),
            newest.head().to_owned(),
            newest.compacted_ref_transactions().clone(),
            newest.capsule_runs().to_vec(),
        ),
    )
    .unwrap();
    let fence_id = "f".repeat(64);
    let fenced = begin_gc(
        &router,
        published,
        crab_metadata::capsule_protocol::GcFence::new(&fence_id, 1).unwrap(),
    )
    .await
    .unwrap();
    let replaced = replace_history(&router, fenced, &[replacement])
        .await
        .unwrap();
    let released = end_gc(&router, replaced, &fence_id).await.unwrap();
    let retained = crab_metadata::capsule_protocol::load_history_chain(
        &router,
        released.record().root().history().unwrap(),
        8,
        1024 * 1024,
    )
    .await
    .unwrap();

    assert_eq!(retained.len(), 1);
    assert_eq!(
        retained[0].checkpoint(),
        released.record().root().checkpoint().unwrap()
    );
    assert!(released.record().root().gc_fence().is_none());
}

#[tokio::test]
async fn stale_same_ref_cannot_publish_over_a_winner() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "repositories/test".to_owned());
    initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let first_base = open_root(&router).await.unwrap();
    let stale_base = open_root(&router).await.unwrap();
    let first_transaction = transaction(&first_base, None, &"2".repeat(40));
    publish(
        &router,
        first_base,
        &first_transaction,
        capsule(&first_transaction),
    )
    .await
    .unwrap();
    let stale_transaction = transaction(&stale_base, None, &"3".repeat(40));

    let error = publish(
        &router,
        stale_base.clone(),
        &stale_transaction,
        capsule(&stale_transaction),
    )
    .await
    .expect_err("stale ref-head CAS must fail");

    assert!(matches!(error, WriteError::RefChanged { .. }));
    let visible = read_ref_head(&router, stale_base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(
        visible.visible.oid(),
        Some("2222222222222222222222222222222222222222")
    );
}

async fn before_first_compaction() -> (StoreLayout<Store>, RootSnapshot, Arc<LostHeadReplyStore>) {
    let store = Arc::new(InMemory::new());
    let seed = StoreLayout::new(Store::new(store.clone()), "repositories/direct".to_owned());
    let base = initialize(&seed, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let mut previous = None;
    for sequence in 1..=3 {
        let next = format!("{sequence:040x}");
        let edit = transaction(&base, previous.as_deref(), &next);
        publish(&seed, base.clone(), &edit, capsule(&edit))
            .await
            .unwrap();
        previous = Some(next);
    }
    let source = seed.capsule_source_head_path(&blake3::hash(b"refs/heads/main").to_hex());
    let fault = Arc::new(LostHeadReplyStore {
        inner: store,
        head_path: source.to_string(),
        lost: AtomicBool::new(false),
        reject: AtomicBool::new(false),
        reject_once: AtomicBool::new(false),
    });
    let router = StoreLayout::new(
        Store::with_retry(
            fault.clone(),
            crab_storage::RetryPolicy {
                max_attempts: 2,
                base: std::time::Duration::ZERO,
                cap: std::time::Duration::ZERO,
            },
        ),
        seed.repo_prefix().to_owned(),
    );
    (router, base, fault)
}

#[tokio::test]
async fn pinned_compaction_requires_retention_and_publishes_only_the_folded_run() {
    use crab_coordination::PublicationHandoff;
    let (router, base, fault) = before_first_compaction().await;
    let previous = format!("{:040x}", 3);
    fault.lost.store(true, Ordering::Release);
    fault.reject.store(true, Ordering::Release);
    PublicationHandoff::acquire(router.store().inner(), router.repo_prefix())
        .await
        .unwrap()
        .abort()
        .await
        .unwrap();
    let edit = transaction(&base, Some(&previous), &format!("{:040x}", 4));
    let body = capsule(&edit);
    let leaf = capsule_leaf_run(body.clone()).unwrap();
    let publish_direct = || async {
        let pin = PinnedGitRoot::open(router.clone()).await.unwrap().unwrap();
        let result = pin
            .publish(
                &edit,
                body.clone(),
                &Default::default(),
                &tokio_util::sync::CancellationToken::new(),
            )
            .await;
        pin.release().await.unwrap();
        result
    };
    assert!(publish_direct().await.is_err());
    let current = read_ref_head(&router, base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(current.visible.oid(), Some(previous.as_str()));
    // Each publication has a fresh identity. Compare the stored inputs
    // byte for byte, including those identities, after the retry.
    let mut expected = Vec::new();
    for source in current.visible.frontier() {
        let run = crab_metadata::capsule_protocol::load_capsule_run(&router, source)
            .await
            .unwrap();
        expected.extend(run.capsules().iter().map(|item| item.bytes().clone()));
    }
    expected.push(body.bytes().clone());
    fault.reject.store(false, Ordering::Release);
    publish_direct().await.unwrap();
    let current = read_ref_head(&router, base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    let frontier = current.visible.frontier();
    assert_eq!(frontier.len(), 1);
    let folded = crab_metadata::capsule_protocol::load_capsule_run(&router, &frontier[0])
        .await
        .unwrap();
    assert_eq!(folded.capsules().len(), 4);
    assert!(
        folded
            .capsules()
            .iter()
            .map(|item| item.bytes())
            .eq(expected.iter())
    );
    assert!(matches!(
        router
            .store()
            .get_with_etag(&router.capsule_path(leaf.hash()))
            .await,
        Err(StorageError::NotFound { .. })
    ));
}

#[tokio::test]
async fn source_retention_conflict_retries_before_ref_visibility() {
    let (router, base, fault) = before_first_compaction().await;
    let previous = format!("{:040x}", 3);
    let edit = transaction(&base, Some(&previous), &format!("{:040x}", 4));
    let error = publish(&router, base.clone(), &edit, capsule(&edit))
        .await
        .expect_err("lost source-head creation reply must stop preparation");
    assert!(fault.lost.load(Ordering::Acquire));
    assert!(matches!(error, WriteError::RefChanged { .. }), "{error:?}");
    let visible = read_ref_head(&router, base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(visible.visible.oid(), Some(previous.as_str()));
    let published = publish(&router, base, &edit, capsule(&edit)).await.unwrap();
    let visible = read_ref_head(&router, published.record().root(), "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(visible.visible.oid(), Some(format!("{:040x}", 4).as_str()));
}

#[tokio::test]
async fn conflicting_immutable_retention_bytes_remain_terminal() {
    let store = Store::with_retry(
        Arc::new(InMemory::new()),
        crab_storage::RetryPolicy {
            max_attempts: 1,
            base: std::time::Duration::ZERO,
            cap: std::time::Duration::ZERO,
        },
    );
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let mut base = initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let mut previous = None;
    for sequence in 1..=3 {
        let next = format!("{sequence:040x}");
        let edit = transaction(&base, previous.as_deref(), &next);
        base = publish(&router, base, &edit, capsule(&edit)).await.unwrap();
        previous = Some(next);
    }
    let edit = transaction(&base, previous.as_deref(), &format!("{:040x}", 4));
    let body = capsule(&edit);
    let prepared = prepare_publication(&router, base.clone(), &edit, body.clone())
        .await
        .unwrap();
    drop(prepared);
    let head_path = router.capsule_source_head_path(&blake3::hash(b"refs/heads/main").to_hex());
    let retained = crab_metadata::capsule_protocol::load_retained_capsule_sources(
        &router,
        std::slice::from_ref(&head_path),
    )
    .await
    .unwrap();
    let segment_path = retained
        .paths()
        .iter()
        .find(|path| {
            path.filename()
                .is_some_and(|hash| router.capsule_source_segment_path(hash) == **path)
        })
        .unwrap()
        .clone();
    // Replay the same preparation against an occupied immutable key, while
    // leaving ref visibility and the independently stored segment identity intact.
    router.store().delete(&head_path).await.unwrap();
    router
        .store()
        .put_overwrite(&segment_path, Bytes::from_static(b"conflicting bytes"))
        .await
        .unwrap();
    let error = prepare_publication(&router, base, &edit, body)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        WriteError::Metadata(crab_metadata::error::MetadataError::Storage {
            source: StorageError::StateConflict { path },
        }) if path == segment_path.as_ref()
    ));
}

#[tokio::test]
async fn captured_ref_head_cas_rejects_a_same_ref_winner() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let mut base = initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let seed = transaction(&base, None, &"2".repeat(40));
    base = publish(&router, base, &seed, capsule(&seed)).await.unwrap();

    let stale_base = base.clone();
    let captured = read_ref_head(&router, base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    let ref_head_bases = std::collections::BTreeMap::from([(
        "refs/heads/main".to_owned(),
        Some((
            captured.head.encode().unwrap(),
            captured.etag.clone().unwrap(),
        )),
    )]);

    let winner = transaction(&base, Some(&"2".repeat(40)), &"3".repeat(40));
    base = publish(&router, base, &winner, capsule(&winner))
        .await
        .unwrap();
    let late = transaction(&stale_base, Some(&"2".repeat(40)), &"4".repeat(40));
    let error =
        publish_with_ref_head_bases(&router, stale_base, &late, capsule(&late), &ref_head_bases)
            .await
            .expect_err("stale captured ETag must fail its ref-head CAS");

    assert!(matches!(error, WriteError::RefChanged { .. }));
    let visible = read_ref_head(&router, base.record().root(), "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(visible.visible.oid(), Some("3".repeat(40).as_str()));
}

#[tokio::test]
async fn catalog_write_failure_cannot_publish_checkpoint_or_restore() {
    use crab_metadata::capsule_protocol::{
        FileCatalogEntry, GcFence, LayeredVisibilitySnapshot, PointerCatalog, ShardCatalogEntry,
        source_catalog_digest,
    };
    for restore in [false, true] {
        let inner = Arc::new(InMemory::new());
        let seed = StoreLayout::new(
            Store::new(inner.clone()),
            "repositories/catalog-barrier".to_owned(),
        );
        let mut base = initialize(&seed, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let transaction = transaction(&base, None, &"2".repeat(40));
        let run = CapsuleRun::leaf(capsule(&transaction)).unwrap();
        let source =
            crab_metadata::capsule_protocol::PackSourceDescriptor::from_capsule_run(&run).unwrap();
        seed.store()
            .put_if_absent_verified(&seed.capsule_path(run.hash()), run.bytes().clone())
            .await
            .unwrap();
        // Generation zero forbids checkpoint state. Establish a valid
        // generation before testing replacement and restore barriers.
        let initial = LayeredCheckpoint::build(
            0,
            base.record().digest(),
            vec![source.clone()],
            PointerCatalog::new(),
            None,
        )
        .unwrap();
        base = publish_ref_layered_checkpoint(
            &seed,
            base,
            &initial,
            Default::default(),
            Default::default(),
            Default::default(),
            Vec::new(),
        )
        .await
        .unwrap();
        if restore {
            base = begin_gc(&seed, base, GcFence::new("e".repeat(64), u64::MAX).unwrap())
                .await
                .unwrap();
        }
        let visibility = crab_metadata::git_visibility::GitVisibilityIndex::new(
            0,
            "a".repeat(64),
            "b".repeat(64),
            Default::default(),
        )
        .unwrap();
        let visibility = LayeredVisibilitySnapshot::from_index(
            &visibility,
            &source_catalog_digest(std::slice::from_ref(&source)).unwrap(),
        )
        .unwrap();
        let mut catalog = PointerCatalog::new();
        catalog
            .insert_shard("a".repeat(64), ShardCatalogEntry::new(1, Vec::new()))
            .unwrap();
        catalog
            .insert_file("b".repeat(64), FileCatalogEntry::new(1, "a".repeat(64)))
            .unwrap();
        let checkpoint = LayeredCheckpoint::build(
            base.record().root().generation(),
            base.record().digest(),
            vec![source],
            catalog.clone(),
            Some(visibility),
        )
        .unwrap();
        let fault = Arc::new(LostHeadReplyStore {
            inner,
            head_path: seed
                .capsule_catalog_path(checkpoint.catalog().unwrap().hash())
                .to_string(),
            lost: AtomicBool::new(true),
            reject: AtomicBool::new(true),
            reject_once: AtomicBool::new(false),
        });
        let router = StoreLayout::new(
            Store::with_retry(
                fault.clone(),
                crab_storage::RetryPolicy {
                    max_attempts: 1,
                    base: std::time::Duration::ZERO,
                    cap: std::time::Duration::ZERO,
                },
            ),
            seed.repo_prefix().to_owned(),
        );
        let publish = |base| async {
            if restore {
                restore_checkpoint(
                    &router,
                    base,
                    &checkpoint,
                    Default::default(),
                    Default::default(),
                    "refs/heads/main".to_owned(),
                )
                .await
            } else {
                publish_layered_checkpoint(&router, base, &checkpoint).await
            }
        };
        assert!(publish(base.clone()).await.is_err(), "restore={restore}");
        assert_eq!(
            open_root(&seed).await.unwrap().record().digest(),
            base.record().digest()
        );
        assert!(matches!(
            seed.store()
                .head(&seed.capsule_checkpoint_path(checkpoint.hash()))
                .await,
            Err(StorageError::NotFound { .. })
        ));
        fault.reject.store(false, Ordering::Release);
        let published = publish(base).await.unwrap();
        let loaded = crab_metadata::capsule_protocol::load_layered_checkpoint(
            &seed,
            published.record().root().checkpoint().unwrap(),
            u64::MAX,
        )
        .await
        .unwrap();
        assert_eq!(
            loaded
                .pointer_catalog_from_store(&seed, u64::MAX)
                .await
                .unwrap(),
            catalog
        );
    }
}

#[tokio::test]
async fn transient_head_failure_recovers_after_unchanged_readback() {
    for seed_count in [0, 1, 31] {
        for multiple in [false, true] {
            let inner = Arc::new(InMemory::new());
            let seed = StoreLayout::new(Store::new(inner.clone()), "repositories/test".to_owned());
            let mut base = initialize(&seed, &"1".repeat(64), "refs/heads/main")
                .await
                .unwrap();
            for sequence in 1..=seed_count {
                let old = (sequence > 1).then(|| format!("{:040x}", sequence - 1));
                let first = transaction(&base, old.as_deref(), &format!("{sequence:040x}"));
                base = publish(&seed, base, &first, capsule(&first)).await.unwrap();
            }
            let fault = Arc::new(LostHeadReplyStore {
                inner,
                head_path: seed
                    .capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(
                        "refs/heads/main",
                    ))
                    .to_string(),
                lost: AtomicBool::new(true),
                reject: AtomicBool::new(false),
                reject_once: AtomicBool::new(true),
            });
            let router = StoreLayout::new(
                Store::with_retry(
                    fault,
                    crab_storage::RetryPolicy {
                        max_attempts: 1,
                        base: std::time::Duration::ZERO,
                        cap: std::time::Duration::ZERO,
                    },
                ),
                "repositories/test".to_owned(),
            );
            let mut edits = vec![CapsuleRefEdit::new(
                "refs/heads/main",
                (seed_count > 0).then(|| format!("{seed_count:040x}")),
                Some(format!("{:040x}", seed_count + 1)),
                None,
            )];
            if multiple {
                edits.push(CapsuleRefEdit::new(
                    "refs/heads/feature",
                    None,
                    Some("4".repeat(40)),
                    None,
                ));
            }
            let transaction = CapsuleTransaction::new(base.record().digest(), edits).unwrap();
            let root = publish(&router, base, &transaction, capsule(&transaction))
                .await
                .unwrap();
            let head = read_ref_head(&router, root.record().root(), "refs/heads/main")
                .await
                .unwrap();
            assert_eq!(
                head.visible.transaction_id(),
                Some(transaction.id().unwrap().as_str())
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated real S3 bucket; retains metadata proof"]
async fn live_s3_ref_head_failure_recovers_after_unchanged_readback() {
    let bucket = std::env::var("CRAB_TEST_BUCKET").unwrap();
    let store =
        crab_storage::build_static_env_store(&bucket, crab_storage::StorageProviderKind::S3)
            .unwrap();
    for multiple in [false, true] {
        let prefix = format!("transport-probe/ref-cas-recovery-{}", uuid::Uuid::now_v7());
        let seed = StoreLayout::new(store.clone(), prefix.clone());
        let base = initialize(&seed, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let first = transaction(&base, None, &"2".repeat(40));
        let base = publish(&seed, base, &first, capsule(&first)).await.unwrap();
        let fault = Arc::new(LostHeadReplyStore {
            inner: Arc::clone(store.inner()),
            head_path: seed
                .capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(
                    "refs/heads/main",
                ))
                .to_string(),
            lost: AtomicBool::new(true),
            reject: AtomicBool::new(false),
            reject_once: AtomicBool::new(true),
        });
        let router = StoreLayout::new(Store::new(fault), prefix.clone());
        let mut edits = vec![CapsuleRefEdit::new(
            "refs/heads/main",
            Some("2".repeat(40)),
            Some("3".repeat(40)),
            None,
        )];
        if multiple {
            edits.push(CapsuleRefEdit::new(
                "refs/heads/feature",
                None,
                Some("4".repeat(40)),
                None,
            ));
        }
        let transaction = CapsuleTransaction::new(base.record().digest(), edits).unwrap();
        let started = Instant::now();
        let root = publish(&router, base, &transaction, capsule(&transaction))
            .await
            .unwrap();
        for edit in transaction.edits() {
            let head = read_ref_head(&router, root.record().root(), edit.ref_name())
                .await
                .unwrap();
            assert_eq!(
                head.visible.transaction_id(),
                Some(transaction.id().unwrap().as_str())
            );
        }
        println!(
            r#"{{"prefix":"{prefix}","multiple_refs":{multiple},"recovered":true,"elapsed_s":{}}}"#,
            started.elapsed().as_secs_f64()
        );
    }
}

async fn legacy_upgrade_root(store: Store) -> (StoreLayout<Store>, RootSnapshot) {
    let layout = StoreLayout::new(store, "repositories/format-upgrade".to_owned());
    layout
        .store()
        .put_overwrite(
            &layout.capsule_root_path(),
            Bytes::from_static(include_bytes!(
                "../../../crab-metadata/tests/fixtures/capsule-v1/root.bin"
            )),
        )
        .await
        .unwrap();
    let base = open_root(&layout).await.unwrap();
    (layout, base)
}

#[tokio::test]
async fn format_upgrade_unborn_rotates_epoch_without_changing_repository_identity() {
    let (layout, before) = legacy_upgrade_root(Store::new(Arc::new(InMemory::new()))).await;
    let after = upgrade_unborn(&layout, before.clone(), "a".repeat(64))
        .await
        .unwrap();
    assert_eq!(after.record().root().format(), 2);
    assert_eq!(
        after.record().root().repository_id(),
        before.record().root().repository_id()
    );
    assert_eq!(after.record().root().ref_epoch(), "a".repeat(64));
    assert_eq!(
        after.record().root().parent_root_digest(),
        Some(before.record().digest())
    );
}

#[tokio::test]
async fn format_upgrade_ordinary_and_coordinated_writes_refuse_legacy_before_storage_effects() {
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(Arc::new(InMemory::new())).with_storage_observer(observer.clone());
    let (layout, base) = legacy_upgrade_root(store).await;
    observer.observations.lock().unwrap().clear();
    let transaction = transaction(&base, None, &"2".repeat(40));
    let direct = prepare_publication_with_ref_head_bases(
        &layout,
        base.clone(),
        &transaction,
        capsule(&transaction),
        &std::collections::BTreeMap::new(),
    )
    .await;
    assert!(matches!(
        direct,
        Err(WriteError::Metadata(
            crab_metadata::error::MetadataError::RepositoryFormatUpgradeRequired {
                found: 1,
                supported: 2
            }
        ))
    ));
    let descriptor = coordinated_publication_descriptor(
        base.record().digest(),
        &"3".repeat(64),
        &"4".repeat(64),
        100,
    );
    let repair = materialize_coordinated_repair(&layout, base, &descriptor, None).await;
    assert!(matches!(
        repair,
        Err(WriteError::Metadata(
            crab_metadata::error::MetadataError::RepositoryFormatUpgradeRequired {
                found: 1,
                supported: 2
            }
        ))
    ));
    assert!(observer.observations.lock().unwrap().is_empty());
}

#[tokio::test]
async fn format_upgrade_recovers_lost_root_cas_reply() {
    let inner = Arc::new(InMemory::new());
    let (seed, _) = legacy_upgrade_root(Store::new(inner.clone())).await;
    let fault = Arc::new(LostHeadReplyStore {
        inner,
        head_path: seed.capsule_root_path().to_string(),
        lost: AtomicBool::new(false),
        reject: AtomicBool::new(false),
        reject_once: AtomicBool::new(false),
    });
    let store = Store::with_retry(
        fault.clone(),
        crab_storage::RetryPolicy {
            max_attempts: 1,
            base: std::time::Duration::ZERO,
            cap: std::time::Duration::ZERO,
        },
    );
    let layout = StoreLayout::new(store, seed.repo_prefix().to_owned());
    let before = open_root(&layout).await.unwrap();
    let after = upgrade_unborn(&layout, before, "a".repeat(64))
        .await
        .unwrap();
    assert!(fault.lost.load(Ordering::Acquire));
    assert_eq!(after.record().root().format(), 2);
    assert_eq!(
        open_root(&layout).await.unwrap().record().digest(),
        after.record().digest()
    );
}

#[tokio::test]
async fn format_upgrade_retries_an_interrupted_root_cas_without_replacing_source_state() {
    let inner = Arc::new(InMemory::new());
    let (seed, _) = legacy_upgrade_root(Store::new(inner.clone())).await;
    let fault = Arc::new(LostHeadReplyStore {
        inner,
        head_path: seed.capsule_root_path().to_string(),
        lost: AtomicBool::new(true),
        reject: AtomicBool::new(false),
        reject_once: AtomicBool::new(true),
    });
    let store = Store::with_retry(
        fault,
        crab_storage::RetryPolicy {
            max_attempts: 1,
            base: std::time::Duration::ZERO,
            cap: std::time::Duration::ZERO,
        },
    );
    let layout = StoreLayout::new(store, seed.repo_prefix().to_owned());
    let before = open_root(&layout).await.unwrap();
    assert!(
        upgrade_unborn(&layout, before.clone(), "a".repeat(64))
            .await
            .is_err()
    );
    assert_eq!(
        open_root(&layout).await.unwrap().record().digest(),
        before.record().digest()
    );
    let after = upgrade_unborn(&layout, before.clone(), "a".repeat(64))
        .await
        .unwrap();
    assert_eq!(after.record().root().format(), 2);
    let stale = transaction(&before, None, &"2".repeat(40));
    assert!(
        publish(&layout, before, &stale, capsule(&stale))
            .await
            .is_err()
    );
    assert_eq!(
        open_root(&layout).await.unwrap().record().digest(),
        after.record().digest()
    );
}

#[tokio::test]
async fn lost_ref_head_update_reply_reconciles_as_committed_success() {
    let inner = Arc::new(InMemory::new());
    let seed_store = Store::new(inner.clone());
    let seed_router = StoreLayout::new(seed_store.clone(), "repositories/test".to_owned());
    initialize(&seed_router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let fault_store = Store::with_retry(
        Arc::new(LostHeadReplyStore {
            inner,
            head_path: seed_router
                .capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(
                    "refs/heads/main",
                ))
                .to_string(),
            lost: AtomicBool::new(false),
            reject: AtomicBool::new(false),
            reject_once: AtomicBool::new(false),
        }),
        crab_storage::RetryPolicy {
            max_attempts: 1,
            base: std::time::Duration::ZERO,
            cap: std::time::Duration::ZERO,
        },
    );
    let router = StoreLayout::new(fault_store.clone(), "repositories/test".to_owned());
    let base = open_root(&router).await.unwrap();
    let transaction = transaction(&base, None, &"2".repeat(40));

    let published = publish(&router, base, &transaction, capsule(&transaction))
        .await
        .unwrap();

    let head = read_ref_head(&router, published.record().root(), "refs/heads/main")
        .await
        .unwrap();
    let transaction_id = transaction.id().unwrap();
    assert_eq!(head.visible.transaction_id(), Some(transaction_id.as_str()));
}

#[tokio::test]
async fn retried_lost_ref_creation_reply_reconciles_as_committed_success() {
    let inner = Arc::new(InMemory::new());
    let seed_store = Store::new(inner.clone());
    let seed_router = StoreLayout::new(seed_store, "repositories/test".to_owned());
    initialize(&seed_router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let fault_store = Store::with_retry(
        Arc::new(LostHeadReplyStore {
            inner,
            head_path: seed_router
                .capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(
                    "refs/heads/feature",
                ))
                .to_string(),
            lost: AtomicBool::new(false),
            reject: AtomicBool::new(false),
            reject_once: AtomicBool::new(false),
        }),
        crab_storage::RetryPolicy {
            max_attempts: 2,
            base: std::time::Duration::ZERO,
            cap: std::time::Duration::ZERO,
        },
    );
    let router = StoreLayout::new(fault_store, "repositories/test".to_owned());
    let base = open_root(&router).await.unwrap();
    let transaction = CapsuleTransaction::new(
        base.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/feature",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();

    let published = publish(&router, base, &transaction, capsule(&transaction))
        .await
        .unwrap();

    let head = read_ref_head(&router, published.record().root(), "refs/heads/feature")
        .await
        .unwrap();
    assert_eq!(
        head.visible.transaction_id(),
        Some(transaction.id().unwrap().as_str())
    );
}

async fn rejecting_ref_head_router() -> StoreLayout<Store> {
    let inner = Arc::new(InMemory::new());
    let seed_store = Store::new(inner.clone());
    let seed_router = StoreLayout::new(seed_store.clone(), "repositories/test".to_owned());
    initialize(&seed_router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let fault_store = Store::with_retry(
        Arc::new(LostHeadReplyStore {
            inner,
            head_path: seed_router
                .capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(
                    "refs/heads/main",
                ))
                .to_string(),
            lost: AtomicBool::new(false),
            reject: AtomicBool::new(true),
            reject_once: AtomicBool::new(false),
        }),
        crab_storage::RetryPolicy {
            max_attempts: 1,
            base: std::time::Duration::ZERO,
            cap: std::time::Duration::ZERO,
        },
    );
    StoreLayout::new(fault_store, "repositories/test".to_owned())
}

#[tokio::test(flavor = "multi_thread")]
async fn handoff_revokes_a_paused_branch_grant_before_exposing_the_new_authority() {
    use crab_coordination::PublicationHandoff;
    let name = "refs/heads/main";
    let router = StoreLayout::new(Store::new(Arc::new(InMemory::new())), "repos/grant".into());
    let gate = || PublicationHandoff::acquire(router.store().inner(), router.repo_prefix());
    initialize(&router, &"1".repeat(64), name).await.unwrap();
    gate().await.unwrap().abort().await.unwrap();
    let (installer, ()) =
        PinnedGitRoot::open_with(router.clone(), Some(name), std::future::ready(()))
            .await
            .unwrap()
            .unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let old = "2".repeat(40);
    let first = transaction(installer.root(), None, &old);
    installer
        .publish(&first, capsule(&first), &Default::default(), &cancel)
        .await
        .unwrap();
    installer.release().await.unwrap();
    let (paused, head, etag) = PinnedGitRoot::resume_branch(router.clone(), name)
        .await
        .unwrap()
        .unwrap();
    let captured =
        std::collections::BTreeMap::from([(name.to_owned(), Some((head.encode().unwrap(), etag)))]);
    let next = transaction(paused.root(), Some(&old), &"3".repeat(40));
    gate()
        .await
        .unwrap()
        .commit(None, "another/global")
        .await
        .unwrap();
    assert!(
        paused
            .publish(&next, capsule(&next), &captured, &cancel)
            .await
            .is_err()
    );
    let current = read_ref_head(&router, paused.root().record().root(), name)
        .await
        .unwrap();
    assert_eq!(current.visible.oid(), Some(old.as_str()));
    assert!(current.head.direct_grant().is_none());
    paused.release().await.unwrap();
    assert!(PinnedGitRoot::open(router).await.is_err());
}

#[tokio::test]
async fn uncertain_direct_ref_commit_keeps_the_publication_gate_closed() {
    use crab_coordination::{CoordinationError, PublicationHandoff};

    let router = rejecting_ref_head_router().await;
    let gate = || PublicationHandoff::acquire(router.store().inner(), router.repo_prefix());
    gate().await.unwrap().abort().await.unwrap();
    let pin = PinnedGitRoot::open(router.clone()).await.unwrap().unwrap();
    let change = transaction(pin.root(), None, &"2".repeat(40));
    assert!(matches!(
        pin.publish(
            &change,
            capsule(&change),
            &Default::default(),
            &tokio_util::sync::CancellationToken::new()
        )
        .await,
        Err(WriteError::CapsuleCommitUncertain { .. })
    ));
    pin.release().await.unwrap();
    assert!(matches!(
        gate().await,
        Err(CoordinationError::GcFenceHeld { sweep: false, .. })
    ));
}

#[tokio::test]
async fn rejected_ref_head_update_is_commit_uncertain() {
    let router = rejecting_ref_head_router().await;
    let base = open_root(&router).await.unwrap();
    let transaction = transaction(&base, None, &"2".repeat(40));

    let error = publish(&router, base, &transaction, capsule(&transaction))
        .await
        .expect_err("a visibility write that cannot be verified must fail closed");
    assert!(matches!(
        error,
        WriteError::CapsuleCommitUncertain { transaction_id, .. }
            if transaction_id == transaction.id().unwrap()
    ));
}

#[tokio::test]
async fn ref_mismatch_fails_before_capsule_upload() {
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(Arc::new(InMemory::new())).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store.clone(), "repositories/test".to_owned());
    let initial = initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let transaction = transaction(&initial, Some(&"9".repeat(40)), &"2".repeat(40));
    let capsule = capsule(&transaction);
    observer.observations.lock().unwrap().clear();

    let error = publish(&router, initial, &transaction, capsule)
        .await
        .expect_err("expected-old mismatch must fail");

    assert!(matches!(error, WriteError::RefChanged { .. }));
    assert!(
        observer
            .observations
            .lock()
            .unwrap()
            .iter()
            .all(|observation| observation.operation != StorageOperation::Put)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn linked_refs_keep_qualified_pushes_flat_and_recover_without_writer_state() {
    use crab_metadata::capsule_protocol::{capsule_ref_name_key, capture_ref_heads};
    let name = "refs/heads/main";
    let inner = Arc::new(InMemory::new());
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner.clone())
        .with_immutable_write_verification(ImmutableWriteVerification::Sha256Checksum)
        .with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/linked".into());
    let base = initialize(&router, &"1".repeat(64), name).await.unwrap();
    upgrade_unborn(&router, base, "2".repeat(64)).await.unwrap();
    crab_coordination::PublicationHandoff::acquire(router.store().inner(), router.repo_prefix())
        .await
        .unwrap()
        .abort()
        .await
        .unwrap();
    let (installer, ()) =
        PinnedGitRoot::open_with(router.clone(), Some(name), std::future::ready(()))
            .await
            .unwrap()
            .unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let mut old = format!("{:040x}", 1);
    let first = transaction(installer.root(), None, &old);
    installer
        .publish(&first, capsule(&first), &Default::default(), &cancel)
        .await
        .unwrap();
    assert_eq!(installer.linked_backlog(), 1);
    installer.release().await.unwrap();
    let mut ids = vec![first.id().unwrap()];
    for i in 2..=501 {
        observer.observations.lock().unwrap().clear();
        let (mut pin, head, etag) = PinnedGitRoot::resume_branch(router.clone(), name)
            .await
            .unwrap()
            .unwrap();
        let mut captured = std::collections::BTreeMap::from([(
            name.to_owned(),
            Some((head.encode().unwrap(), etag)),
        )]);
        for step in 0..2 {
            let next = format!("{:040x}", i * 2 + step);
            let change = transaction(pin.root(), Some(&old), &next);
            pin.publish(&change, capsule(&change), &captured, &cancel)
                .await
                .unwrap();
            assert_eq!(pin.linked_backlog(), ids.len() as u64 + 1);
            let (head, etag) = pin.take_receipt().unwrap();
            assert_eq!(pin.linked_backlog(), 0);
            let body = head.encode().unwrap();
            assert!(body.len() <= 4096);
            captured.insert(name.to_owned(), Some((body, etag)));
            let operations = observer
                .observations
                .lock()
                .unwrap()
                .drain(..)
                .map(|o| o.operation)
                .collect::<Vec<_>>();
            use StorageOperation::{Get, Put};
            assert_eq!(
                operations,
                if step == 0 {
                    vec![Get, Get, Put, Put]
                } else {
                    vec![Put, Put]
                }
            );
            ids.push(change.id().unwrap());
            old = next;
        }
        pin.release().await.unwrap();
    }
    let cold = StoreLayout::new(Store::new(inner), router.repo_prefix().to_owned());
    let root = open_root(&cold).await.unwrap();
    let (heads, active) = capture_ref_heads(&cold, root.record().root())
        .await
        .unwrap();
    let state = heads[0].visible(&active);
    assert_eq!(state.oid(), Some(old.as_str()));
    assert_eq!(
        state
            .frontier()
            .iter()
            .flat_map(CapsulePointer::transaction_ids)
            .collect::<Vec<_>>(),
        ids.iter().collect::<Vec<_>>()
    );
    let path = cold.capsule_ref_head_path(&capsule_ref_name_key(name));
    assert_eq!(
        heads[0].encode().unwrap(),
        cold.store().get_with_etag(&path).await.unwrap().0
    );
    let anchor = &state.frontier()[3];
    let path = cold.capsule_path(anchor.hash());
    cold.store()
        .put_overwrite(&path, Bytes::from(vec![0; anchor.size() as usize]))
        .await
        .unwrap();
    assert!(
        capture_ref_heads(&cold, root.record().root())
            .await
            .is_err()
    );
}
