#![cfg(feature = "publication")]

mod external_delta;

mod frontier_admission;

mod native_cache;

mod publication_catalog;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use crab_metadata::capsule_protocol::{
    Capsule, CapsuleGitPack, CapsulePointer, CapsuleRefEdit, CapsuleRefHead, CapsuleRun,
    CapsuleSection, CapsuleSectionKind, CapsuleTransaction, CapsuleVisibilityDelta,
    CapturedVisibility, RootRecord, VisibilityReconciliation, capsule_ref_name_key,
};
use crab_metadata::git_visibility::GitVisibilityEdit;
use crab_read::capsule_protocol::{CapsuleReadLimits, CapsuleRepositoryView};
use crab_storage::{
    ImmutableWriteVerification, StorageObservation, StorageObserver, StorageOperation, Store,
    StoreLayout, test_support::ObjectReadKind,
};
use tokio_util::sync::CancellationToken;

const LIMIT: u64 = 8 * 1024 * 1024;
const LIMITS: CapsuleReadLimits = CapsuleReadLimits {
    max_capsule_bytes: LIMIT,
    max_frontier_bytes: LIMIT,
};

struct Observations(
    Mutex<Vec<StorageObservation>>,
    Mutex<Option<CancellationToken>>,
    Arc<crab_storage::test_support::CountingObjectStore>,
);

impl Default for Observations {
    fn default() -> Self {
        Self(
            Mutex::default(),
            Mutex::default(),
            Arc::new(crab_storage::test_support::CountingObjectStore::new(
                Arc::new(object_store::memory::InMemory::new()),
            )),
        )
    }
}

impl StorageObserver for Observations {
    fn started(&self, _: StorageOperation) {}

    fn finished(&self, observation: StorageObservation) {
        self.0.lock().unwrap().push(observation);
        if observation.operation == StorageOperation::Range
            && let Some(cancel) = self.1.lock().unwrap().as_ref()
        {
            cancel.cancel();
        }
    }
}

async fn fixture() -> (StoreLayout<Store>, Arc<Observations>) {
    let (layout, observations) = empty_fixture().await;
    for name in ["first", "other"] {
        publish_blob(&layout, name).await;
    }
    (layout, observations)
}

#[tokio::test]
async fn maintenance_reuses_committed_checkpoint_without_reloading_authority() {
    let (layout, observations) = fixture().await;
    let before = view(&layout).await;
    observations.0.lock().unwrap().clear();
    let outcome = crab_remote::checkpoint::maintain_capsule_repository(
        &layout,
        1,
        LIMIT,
        u64::MAX,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let requests = observations.0.lock().unwrap().clone();
    assert!(outcome.published);
    let after = view(&layout).await;
    assert_eq!(after.refs(), before.refs());
    assert_eq!(
        after.git_visibility_index().await.unwrap().ref_closures(),
        before.git_visibility_index().await.unwrap().ref_closures()
    );
    assert_eq!(after.git_pack_count(), 1);
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.operation == StorageOperation::Get)
            .count(),
        3,
        "read the initial root and two ref heads, not our committed root/checkpoint"
    );
}

#[tokio::test]
async fn maintenance_folds_fewer_publications_once_they_take_enough_bytes() {
    let (layout, _) = fixture().await;
    let pending = view(&layout).await.frontier_bytes();
    let maintain = async |due_bytes| {
        let cancel = CancellationToken::new();
        crab_remote::checkpoint::maintain_capsule_repository_observed(
            &layout,
            32,
            due_bytes,
            LIMIT,
            &cancel,
            Default::default(),
        )
        .await
        .unwrap()
        .published
    };
    let published = [maintain(pending + 1).await, maintain(pending).await];
    assert_eq!(published, [false, true]);
}

#[tokio::test]
async fn maintenance_without_work_reads_only_the_checkpoint_footer() {
    let (layout, observations) = fixture().await;
    let maintain = async |threshold| {
        let cancel = CancellationToken::new();
        let maintained = crab_remote::checkpoint::maintain_capsule_repository(
            &layout,
            threshold,
            LIMIT,
            u64::MAX,
            &cancel,
        );
        maintained.await.unwrap().published
    };
    assert!(maintain(1).await);
    publish_blob(&layout, "later").await;
    let view = view(&layout).await;
    let checkpoint = view.root().root().checkpoint().unwrap().hash();
    observations.2.reset();
    assert!(!maintain(32).await);
    let requests = observations.2.requests().into_iter();
    let immutable = requests
        .filter(|request| request.kind == ObjectReadKind::Range)
        .map(|request| request.location)
        .collect::<Vec<_>>();
    let footer = layout.capsule_checkpoint_path(checkpoint).to_string();
    assert_eq!(immutable, [footer]);
}

#[tokio::test]
async fn checkpoint_receipt_avoids_checkpoint_reload_under_the_same_scratch_limit() {
    let (layout, observations) = fixture().await;
    let receipt = crab_remote::checkpoint::publish_capsule_checkpoint_with_receipt(
        &layout,
        1,
        LIMIT,
        u64::MAX,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(receipt.work.published);
    let (root, checkpoint) = receipt.committed.unwrap();
    assert!(
        checkpoint
            .matches_pointer(root.record().root().checkpoint().unwrap())
            .unwrap()
    );
    assert!(checkpoint.retained_metadata_bytes().unwrap() >= checkpoint.bytes().len());
    // Enough to enter maintenance, but too little for two source members. Both
    // paths must defer identical physical work without changing the root.
    let scratch = 32 * 1024 * 1024 + 1;
    assert!(
        !crab_remote::checkpoint::maintenance_is_due(&checkpoint, LIMIT, scratch).unwrap(),
        "callers must not schedule work that cannot fit"
    );
    observations.0.lock().unwrap().clear();
    let warm = crab_remote::checkpoint::repack_capsule_checkpoint_from_receipt_with_scratch_limit(
        &layout,
        root.clone(),
        checkpoint,
        LIMIT,
        scratch,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(!warm.published);
    assert!(
        observations
            .0
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.operation != StorageOperation::Get)
    );
    observations.0.lock().unwrap().clear();
    let cold = crab_remote::checkpoint::repack_capsule_checkpoint_from_root_with_scratch_limit(
        &layout,
        root.clone(),
        LIMIT,
        scratch,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(warm, cold);
    assert_eq!(
        observations
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.operation == StorageOperation::Get)
            .count(),
        1
    );
    assert_eq!(
        crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap()
            .record(),
        root.record()
    );
}

#[tokio::test]
async fn checkpoint_receipt_rejects_another_root_before_storage_io() {
    let (layout, observations) = fixture().await;
    let first = crab_remote::checkpoint::publish_capsule_checkpoint_with_receipt(
        &layout,
        1,
        LIMIT,
        u64::MAX,
        &CancellationToken::new(),
    )
    .await
    .unwrap()
    .committed
    .unwrap()
    .1;
    publish_blob(&layout, "later-receipt").await;
    let (root, _) = crab_remote::checkpoint::publish_capsule_checkpoint_with_receipt(
        &layout,
        1,
        LIMIT,
        u64::MAX,
        &CancellationToken::new(),
    )
    .await
    .unwrap()
    .committed
    .unwrap();
    observations.0.lock().unwrap().clear();
    let result =
        crab_remote::checkpoint::repack_capsule_checkpoint_from_receipt_with_scratch_limit(
            &layout,
            root,
            first,
            LIMIT,
            64 * 1024 * 1024,
            &CancellationToken::new(),
        )
        .await;
    assert!(result.is_err());
    assert!(observations.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn retained_checkpoint_physical_publication_preserves_exact_refs_and_visibility() {
    let (layout, observations) = fixture().await;
    let before = view(&layout).await;
    let (root, checkpoint) = crab_remote::checkpoint::publish_capsule_checkpoint_with_receipt(
        &layout,
        1,
        LIMIT,
        u64::MAX,
        &CancellationToken::new(),
    )
    .await
    .unwrap()
    .committed
    .unwrap();
    let scratch = 64 * 1024 * 1024;
    assert!(crab_remote::checkpoint::maintenance_is_due(&checkpoint, LIMIT, scratch).unwrap());
    observations.0.lock().unwrap().clear();
    let work = crab_remote::checkpoint::repack_capsule_checkpoint_from_receipt_with_scratch_limit(
        &layout,
        root,
        checkpoint,
        LIMIT,
        scratch,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(work.published);
    assert!(
        observations
            .0
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.operation != StorageOperation::Get)
    );
    let after = view(&layout).await;
    assert_eq!(after.refs(), before.refs());
    assert_eq!(after.git_pack_count(), 1);
    assert_eq!(
        after.git_visibility_index().await.unwrap().ref_closures(),
        before.git_visibility_index().await.unwrap().ref_closures()
    );
}

#[tokio::test]
async fn query_view_cannot_publish_checkpoint_without_member_admission() {
    let (layout, _) = fixture().await;
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    let query = crab_read::capsule_protocol::open_git_view_from_root(&layout, root, LIMITS)
        .await
        .unwrap();
    let result = crab_remote::checkpoint::publish_capsule_checkpoint_with_catalog_from_view(
        &layout,
        &query,
        crab_metadata::capsule_protocol::PointerCatalog::new(),
        LIMIT,
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(
        result,
        Err(crab_remote::checkpoint::CheckpointError::Repack(
            crab_git::repack::RepackError::SourceIntegrity { .. }
        ))
    ));
}

#[tokio::test]
async fn retained_checkpoint_view_requires_complete_metadata_and_exact_root_binding() {
    let (layout, _) = fixture().await;
    let checkpointed = checkpoint(&layout).await;
    let layered = checkpointed.layered_checkpoint().unwrap();
    publish_blob(&layout, "later").await;
    let retained = crab_read::capsule_protocol::compacted_view_from_checkpoint(
        &layout,
        checkpointed.root_snapshot().clone(),
        layered.clone(),
        LIMITS,
    )
    .unwrap();
    let loaded = crab_read::capsule_protocol::open_compacted_view_from_root(
        &layout,
        checkpointed.root_snapshot().clone(),
        LIMITS,
    )
    .await
    .unwrap();
    assert_eq!(retained.refs(), loaded.refs());
    assert_eq!(retained.layered_checkpoint(), loaded.layered_checkpoint());
    assert!(retained.visible_ref_transactions().is_empty());
    assert!(!retained.refs().contains_key("refs/tags/later"));
    verify_git_blobs(
        &layout,
        &retained,
        &[("first", b"first"), ("other", b"other")],
    )
    .await;

    let footer = crab_metadata::capsule_protocol::LayeredCheckpoint::decode_control(
        layered.bytes().slice(layered.control_offset() as usize..),
        layered.bytes().len() as u64,
        layered.control_offset(),
        layered.hash(),
        layered.footer_hash(),
    )
    .unwrap();
    assert!(
        crab_read::capsule_protocol::compacted_view_from_checkpoint(
            &layout,
            checkpointed.root_snapshot().clone(),
            footer,
            LIMITS,
        )
        .is_err()
    );
    assert!(matches!(
        crab_read::capsule_protocol::compacted_view_from_checkpoint(
            &layout,
            checkpointed.root_snapshot().clone(),
            layered.clone(),
            CapsuleReadLimits {
                max_capsule_bytes: layered.bytes().len() as u64 - 1,
                ..LIMITS
            },
        ),
        Err(crab_read::ReadError::CapsuleReadLimit { .. })
    ));
    let newer = checkpoint(&layout).await;
    assert!(
        crab_read::capsule_protocol::compacted_view_from_checkpoint(
            &layout,
            newer.root_snapshot().clone(),
            layered.clone(),
            LIMITS,
        )
        .is_err()
    );
}

#[tokio::test]
async fn pinned_maintenance_preserves_later_heads_and_reports_its_own_inventory() {
    let (layout, observations) = fixture().await;
    let before = view(&layout).await;
    let later = publish_blob(&layout, "later").await;
    observations.0.lock().unwrap().clear();
    let outcome = crab_remote::checkpoint::maintain_capsule_repository_from_view(
        &layout,
        &before,
        1,
        LIMIT,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let requests = observations.0.lock().unwrap().clone();
    assert!(outcome.checkpointed.published);
    assert!(outcome.repacked.published);
    assert_eq!(outcome.packs_after, 1);
    assert_eq!(outcome.checkpointed.pack_bytes_read, 0);
    assert_eq!(
        outcome.repacked.pack_bytes_read,
        before.git_pack_bytes().unwrap()
    );
    assert!(requests.iter().all(|request| !matches!(
        request.operation,
        StorageOperation::Get | StorageOperation::List
    )));
    let after = view(&layout).await;
    assert_eq!(after.git_pack_count(), 2);
    assert_eq!(after.refs().get("refs/tags/later"), Some(&later));
    assert_eq!(after.root().root().refs(), before.refs());
    assert_eq!(
        after.root().root().compacted_ref_transactions(),
        before.visible_ref_transactions()
    );
    assert_eq!(
        outcome.bytes_after,
        after.layered_checkpoint().unwrap().sources()[0]
            .compressed_bytes()
            .unwrap()
    );
    verify_git_blobs(
        &layout,
        &after,
        &[
            ("first", b"first"),
            ("other", b"other"),
            ("later", b"later"),
        ],
    )
    .await;
}

#[tokio::test]
async fn pinned_maintenance_stops_after_losing_logical_publication() {
    let (layout, observations) = fixture().await;
    checkpoint(&layout).await;
    publish_blob(&layout, "later").await;
    let before = view(&layout).await;
    let winner = crab_write::capsule_protocol::retarget_head(
        &layout,
        before.root_snapshot().clone(),
        "refs/heads/main",
        "refs/heads/changed",
    )
    .await
    .unwrap();
    observations.0.lock().unwrap().clear();
    let outcome = crab_remote::checkpoint::maintain_capsule_repository_from_view(
        &layout,
        &before,
        1,
        LIMIT,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(!outcome.checkpointed.published);
    assert_eq!(
        outcome.repacked,
        crab_remote::checkpoint::CheckpointOutcome::default()
    );
    assert!(
        observations
            .0
            .lock()
            .unwrap()
            .iter()
            .all(|request| request.operation != StorageOperation::Range)
    );
    assert_eq!(outcome.packs_after, before.git_pack_count());
    assert_eq!(outcome.bytes_after, before.git_pack_bytes().unwrap());
    let after = view(&layout).await;
    assert_eq!(after.root().digest(), winner.record().digest());
    assert_eq!(after.refs(), before.refs());
    verify_git_blobs(
        &layout,
        &after,
        &[
            ("first", b"first"),
            ("other", b"other"),
            ("later", b"later"),
        ],
    )
    .await;
}

#[tokio::test]
async fn maintenance_repacks_checkpoint_debt_without_folding_a_below_threshold_frontier() {
    let (layout, _) = fixture().await;
    let checkpointed = checkpoint(&layout).await;
    publish_blob(&layout, "later").await;
    let before = view(&layout).await;
    let outcome = crab_remote::checkpoint::maintain_capsule_repository_from_view(
        &layout,
        &before,
        32,
        LIMIT,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        outcome.checkpointed,
        crab_remote::checkpoint::CheckpointOutcome::default()
    );
    assert!(outcome.repacked.published);
    assert_eq!(
        outcome.repacked.pack_bytes_read,
        checkpointed.git_pack_bytes().unwrap()
    );
    let after = view(&layout).await;
    assert_eq!(
        after.root().root().refs(),
        checkpointed.root().root().refs()
    );
    assert_eq!(
        after.root().root().compacted_ref_transactions(),
        checkpointed.root().root().compacted_ref_transactions()
    );
    assert_eq!(
        after.root().root().history(),
        checkpointed.root().root().history()
    );
    assert_eq!(after.refs(), before.refs());
    assert_eq!(after.git_pack_count(), 2);
    verify_git_blobs(
        &layout,
        &after,
        &[
            ("first", b"first"),
            ("other", b"other"),
            ("later", b"later"),
        ],
    )
    .await;
}

#[tokio::test]
async fn cancelled_physical_maintenance_keeps_its_completed_logical_publication() {
    let (layout, observations) = fixture().await;
    let before = view(&layout).await;
    let cancel = CancellationToken::new();
    *observations.1.lock().unwrap() = Some(cancel.clone());
    let outcome = crab_remote::checkpoint::maintain_capsule_repository_from_view(
        &layout, &before, 1, LIMIT, &cancel,
    )
    .await;
    assert!(matches!(
        outcome,
        Err(crab_remote::checkpoint::CheckpointError::Cancelled)
    ));
    *observations.1.lock().unwrap() = None;
    let after = view(&layout).await;
    assert_eq!(after.refs(), before.refs());
    assert_eq!(after.layered_checkpoint().unwrap().sources().len(), 2);
    assert_eq!(
        after.root().root().compacted_ref_transactions(),
        before.visible_ref_transactions()
    );
    assert!(after.root().root().history().is_some());
    verify_git_blobs(&layout, &after, &[("first", b"first"), ("other", b"other")]).await;
}

#[tokio::test]
async fn frontier_uses_resident_indexes_and_verifies_payloads() {
    use object_store::ObjectStoreExt;
    let (layout, observations) = empty_fixture().await;
    publish_blob(&layout, "seed").await;
    checkpoint(&layout).await;
    let mut old_oid = None;
    let mut expected = Vec::new();
    for ordinal in 0..32_u32 {
        let body = (0..4096_u32)
            .flat_map(|chunk| {
                *blake3::hash(&[ordinal.to_le_bytes(), chunk.to_le_bytes()].concat()).as_bytes()
            })
            .collect::<Vec<_>>();
        let (oid, pack) = blob_pack(&body);
        assert!(pack.pack_bytes().len() > 64 * 1024);
        let root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        let name = "refs/tags/frontier";
        let transaction = CapsuleTransaction::new(
            root.record().digest(),
            vec![CapsuleRefEdit::new(
                name,
                old_oid.clone(),
                Some(oid.clone()),
                None,
            )],
        )
        .unwrap();
        let visibility = CapsuleVisibilityDelta::new(BTreeMap::from([(
            name.to_owned(),
            GitVisibilityEdit::from_replacement_objects(
                old_oid.clone(),
                oid.clone(),
                vec![oid.clone()],
            ),
        )]))
        .unwrap();
        let capsule = Capsule::build(
            &transaction,
            vec![pack],
            vec![CapsuleSection::new(
                CapsuleSectionKind::VisibilityDelta,
                visibility.encode().unwrap(),
            )],
        )
        .unwrap();
        crab_write::capsule_protocol::publish(&layout, root, &transaction, capsule)
            .await
            .unwrap();
        old_oid = Some(oid.clone());
        expected.push((gix_hash::ObjectId::from_hex(oid.as_bytes()).unwrap(), body));
    }
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    // A lazy source exercises the bounded origin-read and corruption contract;
    // small resident frontiers correctly need no post-open storage request.
    let view = crab_read::capsule_protocol::open_view_from_root_with_control(&layout, root, LIMITS)
        .await
        .unwrap();
    assert_eq!(view.capsule_run_sources().len(), 32);
    let source = &view.capsule_run_sources()[0];
    let oids = expected.iter().map(|(oid, _)| *oid).collect::<Vec<_>>();
    let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    let cancel = CancellationToken::new();
    let repository = view
        .git_repository_from_store(
            layout.clone(),
            crab_remote_git::RepositoryIdentity::new("fixture", "pooled-indexes", 1).unwrap(),
            runtime.clone(),
            crab_remote_git::RepositoryOptions::default(),
            LIMIT,
            &cancel,
            None,
        )
        .await
        .unwrap();
    let operation = repository
        .operation(crab_remote_git::OperationKind::UploadPack, &cancel)
        .await
        .unwrap();
    observations.0.lock().unwrap().clear();
    let result = operation.pinned_object_metadata(&oids).await;
    operation.finish(result).await.unwrap();
    let reads = observations.0.lock().unwrap().clone();
    assert!(
        reads.is_empty(),
        "authenticated resident indexes need no origin read"
    );
    let operation = repository
        .operation(crab_remote_git::OperationKind::UploadPack, &cancel)
        .await
        .unwrap();
    let result = operation.read_objects(&oids).await;
    let objects = operation.finish(result).await.unwrap();
    assert_eq!(objects.len(), expected.len());
    for (object, (oid, bytes)) in objects.iter().zip(&expected) {
        assert_eq!(object.oid, *oid);
        assert_eq!(object.data.as_ref(), bytes);
    }
    runtime.shutdown().await;

    let path = layout.capsule_path(source.object_hash());
    let (original, _) = layout.store().get_with_etag(&path).await.unwrap();
    for scenario in ["byte-budget", "corrupt-index"] {
        if scenario == "corrupt-index" {
            let mut corrupt = original.to_vec();
            corrupt[source.members().last().unwrap().index().offset() as usize] ^= 1;
            layout
                .store()
                .inner()
                .put(&path, Bytes::from(corrupt).into())
                .await
                .unwrap();
        }
        let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
        let repository = view
            .git_repository_from_store(
                layout.clone(),
                crab_remote_git::RepositoryIdentity::new("fixture", "pooled-indexes", 1).unwrap(),
                runtime.clone(),
                crab_remote_git::RepositoryOptions::default(),
                LIMIT,
                &cancel,
                None,
            )
            .await;
        if scenario == "corrupt-index" {
            assert!(repository.is_err(), "corrupt pooled index must fail intake");
            assert_eq!(runtime.snapshot().await.pack_index_entries, 0);
            runtime.shutdown().await;
            continue;
        }
        let repository = repository.unwrap();
        let operation = repository
            .operation_with_limits(
                crab_remote_git::OperationKind::UploadPack,
                &cancel,
                crab_remote_git::OperationLimits {
                    max_storage_requests: 1,
                    max_fetched_bytes: 1,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let result = operation.read_objects(&oids[..1]).await;
        let result = operation.finish(result).await;
        let mut error = result.as_ref().unwrap_err();
        while let crab_remote_git::Error::SharedRead { source } = error {
            error = source.as_ref();
        }
        assert!(matches!(
            error,
            crab_remote_git::Error::LimitExceeded {
                limit: "fetched bytes",
                ..
            }
        ));
        assert_eq!(runtime.snapshot().await.pack_index_entries, 0, "{scenario}");
        runtime.shutdown().await;
    }
}

async fn empty_fixture() -> (StoreLayout<Store>, Arc<Observations>) {
    let observations = Arc::new(Observations::default());
    let store = Store::new(observations.2.clone())
        .with_immutable_write_verification(ImmutableWriteVerification::Sha256Checksum)
        .with_storage_observer(observations.clone());
    let layout = StoreLayout::new(store, "repositories/checkpoint".to_owned());
    crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    (layout, observations)
}

/// A tagged format-1 repository whose 32 pushes alternate two packs inside one run.
/// Current writers keep one run per push, so only an old repository has this shape.
async fn tagged_repository() -> StoreLayout<Store> {
    let layout = StoreLayout::new(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "repositories/tagged".to_owned(),
    );
    let root = RootRecord::decode(Bytes::from_static(include_bytes!(
        "../../../crab-metadata/tests/fixtures/capsule-v1/root.bin"
    )))
    .unwrap();
    layout
        .store()
        .create_strict(&layout.capsule_root_path(), root.bytes().clone())
        .await
        .unwrap();
    let name = "refs/tags/repeated";
    let packs = [blob_pack(b"first"), blob_pack(b"second")];
    let mut previous = None;
    let mut leaves = Vec::new();
    for sequence in 0..32 {
        let (oid, pack) = &packs[sequence % packs.len()];
        let transaction = CapsuleTransaction::new(
            root.digest(),
            vec![CapsuleRefEdit::new(
                name,
                previous.clone(),
                Some(oid.clone()),
                None,
            )],
        )
        .unwrap();
        let added = vec![oid.clone()];
        let evidence = match previous {
            None => GitVisibilityEdit::from_replacement_objects(None, oid.clone(), added),
            // From the third edit on, this repeats an object that the ref has.
            old => GitVisibilityEdit::from_delta_objects(old, oid.clone(), added, Vec::new()),
        };
        let visibility =
            CapsuleVisibilityDelta::new(BTreeMap::from([(name.to_owned(), evidence)])).unwrap();
        let capsule = Capsule::build(
            &transaction,
            vec![pack.clone()],
            vec![CapsuleSection::new(
                CapsuleSectionKind::VisibilityDelta,
                visibility.encode().unwrap(),
            )],
        )
        .unwrap();
        leaves.push(CapsuleRun::leaf(capsule).unwrap());
        previous = Some(oid.clone());
    }
    let run = CapsuleRun::compact(leaves).unwrap();
    layout
        .store()
        .put(&layout.capsule_path(run.hash()), run.bytes().clone())
        .await
        .unwrap();
    let pointer = CapsulePointer::new(
        run.hash(),
        run.bytes().len() as u64,
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        run.transaction_ids(),
        run.newest_base_root_digest(),
    )
    .unwrap();
    let head =
        CapsuleRefHead::from_root(name, root.root().ref_epoch().to_owned(), None, None).unwrap();
    let state = head
        .visible(&Default::default())
        .successor(
            previous,
            None,
            run.transaction_ids().last().unwrap().clone(),
            vec![pointer],
        )
        .unwrap();
    layout
        .store()
        .create_strict(
            &layout.capsule_ref_head_path(&capsule_ref_name_key(name)),
            head.commit(state).unwrap().encode().unwrap(),
        )
        .await
        .unwrap();
    layout
}

/// Incompressible bytes that differ for every seed.
fn noise(seed: u32, bytes: usize) -> Vec<u8> {
    (0..bytes.div_ceil(32) as u32)
        .flat_map(|ordinal| {
            let mut input = seed.to_le_bytes().to_vec();
            input.extend(ordinal.to_le_bytes());
            *blake3::hash(&input).as_bytes()
        })
        .take(bytes)
        .collect()
}

async fn publish_blob(layout: &StoreLayout<Store>, name: &str) -> String {
    publish_blobs(layout, &[(name, name.as_bytes())]).await[0].clone()
}

fn blob_pack(bytes: &[u8]) -> (String, CapsuleGitPack) {
    let oid = crab_remote::objects::object_id(gix_object::Kind::Blob, bytes).unwrap();
    (oid.to_string(), blob_group_pack(&[bytes]))
}

fn blob_group_pack(blobs: &[&[u8]]) -> CapsuleGitPack {
    let mut pack = Vec::new();
    crab_git::pack_writer::write_pack(
        &mut pack,
        blobs
            .iter()
            .map(|bytes| Ok((gix_object::Kind::Blob, bytes.len() as u64, *bytes))),
        LIMIT,
        || false,
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let pack_path = directory.path().join("source.pack");
    std::fs::write(&pack_path, &pack).unwrap();
    let installed = crab_git::pack::install_pack_file_from_path(
        &directory.path().join("indexed"),
        &pack_path,
        blake3::hash(&pack).to_hex().as_ref(),
        LIMIT,
    )
    .unwrap();
    let checksum = gix_hash::ObjectId::from_hex(installed.git_sha1.as_bytes()).unwrap();
    let kinds = crab_git::pack_locator::encode_pack_kind_metadata(
        checksum,
        &vec![gix_object::Kind::Blob; blobs.len()],
    )
    .unwrap();
    CapsuleGitPack::new(
        Bytes::from(pack),
        Bytes::from(std::fs::read(installed.idx_path).unwrap()),
        Bytes::from(std::fs::read(installed.rev_path).unwrap()),
        Bytes::from(kinds),
        installed.git_sha1,
        blobs.len() as u64,
    )
    .unwrap()
}

async fn publish_blobs(layout: &StoreLayout<Store>, blobs: &[(&str, &[u8])]) -> Vec<String> {
    publish_blobs_in_packs(layout, blobs, false).await
}

async fn publish_blobs_in_packs(
    layout: &StoreLayout<Store>,
    blobs: &[(&str, &[u8])],
    combined: bool,
) -> Vec<String> {
    let root = crab_write::capsule_protocol::open_root(layout)
        .await
        .unwrap();
    let mut packs = Vec::new();
    let mut edits = Vec::new();
    let mut visibility = BTreeMap::new();
    let mut oids = Vec::new();
    for (name, bytes) in blobs {
        let (oid, pack) = blob_pack(bytes);
        let ref_name = format!("refs/tags/{name}");
        edits.push(CapsuleRefEdit::new(
            &ref_name,
            None,
            Some(oid.clone()),
            None,
        ));
        visibility.insert(
            ref_name,
            GitVisibilityEdit::from_replacement_objects(None, oid.clone(), vec![oid.clone()]),
        );
        if !combined {
            packs.push(pack);
        }
        oids.push(oid);
    }
    if combined {
        packs.push(blob_group_pack(
            &blobs.iter().map(|(_, bytes)| *bytes).collect::<Vec<_>>(),
        ));
    }
    let transaction = CapsuleTransaction::new(root.record().digest(), edits).unwrap();
    let visibility = CapsuleVisibilityDelta::new(visibility).unwrap();
    let capsule = Capsule::build(
        &transaction,
        packs,
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            visibility.encode().unwrap(),
        )],
    )
    .unwrap();
    crab_write::capsule_protocol::publish(layout, root, &transaction, capsule)
        .await
        .unwrap();
    oids
}

/// Build one pack as the next value of a tag without publishing it.
async fn tag_capsule(
    layout: &StoreLayout<Store>,
    name: &str,
    previous: Option<String>,
    (oid, pack): (String, CapsuleGitPack),
) -> (crab_metadata::capsule_protocol::RootSnapshot, Capsule) {
    let evidence = GitVisibilityEdit::from_replacement_objects(previous, oid.clone(), vec![oid]);
    tag_capsule_with(layout, name, evidence, vec![pack]).await
}

async fn tag_capsule_with(
    layout: &StoreLayout<Store>,
    name: &str,
    evidence: GitVisibilityEdit,
    packs: Vec<CapsuleGitPack>,
) -> (crab_metadata::capsule_protocol::RootSnapshot, Capsule) {
    let root = crab_write::capsule_protocol::open_root(layout)
        .await
        .unwrap();
    let ref_name = format!("refs/tags/{name}");
    let transaction = CapsuleTransaction::new(
        root.record().digest(),
        vec![CapsuleRefEdit::new(
            &ref_name,
            evidence.old_oid.clone(),
            Some(evidence.new_oid.clone()),
            None,
        )],
    )
    .unwrap();
    let visibility = CapsuleVisibilityDelta::new(BTreeMap::from([(ref_name, evidence)])).unwrap();
    let capsule = Capsule::build(
        &transaction,
        packs,
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            visibility.encode().unwrap(),
        )],
    )
    .unwrap();
    (root, capsule)
}

/// Publish one pack as the next value of a tag and return that value.
async fn advance_tag(
    layout: &StoreLayout<Store>,
    name: &str,
    previous: Option<String>,
    pack: (String, CapsuleGitPack),
) -> Option<String> {
    let value = Some(pack.0.clone());
    publish_prepared(layout, tag_capsule(layout, name, previous, pack).await).await;
    value
}

async fn publish_prepared(
    layout: &StoreLayout<Store>,
    (root, capsule): (crab_metadata::capsule_protocol::RootSnapshot, Capsule),
) {
    let transaction = capsule.transaction().unwrap();
    crab_write::capsule_protocol::publish(layout, root, &transaction, capsule)
        .await
        .unwrap();
}

async fn view(layout: &StoreLayout<Store>) -> CapsuleRepositoryView {
    let root = crab_write::capsule_protocol::open_root(layout)
        .await
        .unwrap();
    crab_read::capsule_protocol::open_view_from_root_with_control(layout, root, LIMITS)
        .await
        .unwrap()
}

async fn checkpoint(layout: &StoreLayout<Store>) -> CapsuleRepositoryView {
    let before = view(layout).await;
    assert!(
        crab_remote::checkpoint::publish_capsule_checkpoint_from_view(
            layout,
            &before,
            0,
            LIMIT,
            &CancellationToken::new(),
        )
        .await
        .unwrap()
        .published
    );
    view(layout).await
}

async fn verify_git_blobs(
    layout: &StoreLayout<Store>,
    view: &CapsuleRepositoryView,
    blobs: &[(&str, &[u8])],
) -> bool {
    let directory = tempfile::tempdir().unwrap();
    crab_git::initialize_bare_git_dir(directory.path()).unwrap();
    let installed = {
        let view = view.clone();
        let layout = layout.clone();
        let git_dir = directory.path().to_owned();
        tokio::spawn(async move {
            crab_read::capsule_protocol::install_git_packs_from_store(
                &view,
                &layout,
                &git_dir,
                LIMIT,
                None,
                &CancellationToken::new(),
            )
            .await
        })
        .await
        .unwrap()
        .unwrap()
    };
    verify_installed_git_blobs(view, directory.path(), &installed, blobs);
    installed.complete_visibility
}

fn verify_installed_git_blobs(
    view: &CapsuleRepositoryView,
    git_dir: &std::path::Path,
    installed: &crab_read::capsule_protocol::InstalledGitPacks,
    blobs: &[(&str, &[u8])],
) {
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(git_dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };
    if installed.complete_visibility {
        let checkpoint = view.layered_checkpoint().unwrap();
        let members = checkpoint
            .sources()
            .iter()
            .flat_map(|source| source.members())
            .map(|member| (format!("pack-{}", member.pack().blake3()), member))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(installed.paths.len(), members.len());
        for path in &installed.paths {
            let member = members[path.file_stem().unwrap().to_str().unwrap()];
            for (extension, expected) in [
                ("pack", member.pack()),
                ("idx", member.index()),
                ("rev", member.reverse_index()),
            ] {
                let bytes = std::fs::read(path.with_extension(extension)).unwrap();
                assert_eq!(blake3::hash(&bytes).to_hex().as_str(), expected.blake3());
            }
        }
    }
    for (name, oid) in view.refs() {
        git(&["update-ref", name, oid]);
    }
    for (name, bytes) in blobs {
        assert_eq!(
            git(&["cat-file", "blob", &format!("refs/tags/{name}")]),
            *bytes
        );
    }
    git(&["fsck", "--strict", "--full"]);
}

#[tokio::test]
async fn cold_clone_admission_does_not_omit_a_newer_ref_frontier() {
    let (layout, _) = fixture().await;
    checkpoint(&layout).await;
    publish_blob(&layout, "newer").await;
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    let view = crab_read::capsule_protocol::open_view_from_root_with_layered_control(
        &layout, root, LIMITS,
    )
    .await
    .unwrap();

    assert!(
        view.layered_cold_clone_packs(&layout, LIMIT)
            .unwrap()
            .is_none()
    );
    verify_git_blobs(
        &layout,
        &view,
        &[
            ("first", b"first"),
            ("other", b"other"),
            ("newer", b"newer"),
        ],
    )
    .await;
}

#[tokio::test]
async fn cold_clone_admits_body_and_sidecars_against_one_budget_before_io() {
    let (layout, observations) = fixture().await;
    let checkpointed = checkpoint(&layout).await;
    let view = crab_read::capsule_protocol::open_view_from_root_with_layered_control(
        &layout,
        checkpointed.root_snapshot().clone(),
        LIMITS,
    )
    .await
    .unwrap();
    let body_bytes = view
        .layered_cold_clone_packs(&layout, LIMIT)
        .unwrap()
        .unwrap()
        .iter()
        .map(|pack| pack.pack_range.end - pack.pack_range.start)
        .sum::<u64>();
    observations.0.lock().unwrap().clear();
    let directory = tempfile::tempdir().unwrap();
    let error = crab_read::capsule_protocol::install_git_packs_from_store(
        &view,
        &layout,
        directory.path(),
        body_bytes,
        None,
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error,
        crab_read::ReadError::CapsuleReadLimit { .. }
    ));
    assert!(observations.0.lock().unwrap().is_empty());
    assert!(!directory.path().join("objects/pack").exists());
    assert!(verify_git_blobs(&layout, &view, &[("first", b"first"), ("other", b"other")]).await);
}

#[tokio::test]
async fn cold_clone_reuses_all_pack_indexes_with_overlapping_object_sets() {
    let (layout, _) = fixture().await;
    publish_blobs(&layout, &[("duplicate", b"first")]).await;
    let checkpointed = checkpoint(&layout).await;
    let view = crab_read::capsule_protocol::open_view_from_root_with_layered_control(
        &layout,
        checkpointed.root_snapshot().clone(),
        LIMITS,
    )
    .await
    .unwrap();
    assert!(
        verify_git_blobs(
            &layout,
            &view,
            &[
                ("first", b"first"),
                ("other", b"other"),
                ("duplicate", b"first")
            ]
        )
        .await
    );
}

#[tokio::test]
async fn cold_clone_rejects_corrupt_late_source_before_installing_any_pack() {
    let (layout, _) = fixture().await;
    let checkpointed = checkpoint(&layout).await;
    let view = crab_read::capsule_protocol::open_view_from_root_with_layered_control(
        &layout,
        checkpointed.root_snapshot().clone(),
        LIMITS,
    )
    .await
    .unwrap();
    let candidates = view
        .layered_cold_clone_packs(&layout, LIMIT)
        .unwrap()
        .unwrap();
    assert!(candidates.len() > 1);
    let last = candidates.last().unwrap();
    let (body, etag) = layout
        .store()
        .get_with_etag(&last.source_path)
        .await
        .unwrap();
    let mut corrupt = body.to_vec();
    corrupt[last.pack_range.start as usize] ^= 1;
    layout
        .store()
        .update(&last.source_path, Bytes::from(corrupt), etag)
        .await
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let error = crab_read::capsule_protocol::install_git_packs_from_store(
        &view,
        &layout,
        directory.path(),
        LIMIT,
        None,
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("pack content hash"), "{error}");
    assert!(
        std::fs::read_dir(directory.path().join("objects/pack"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[tokio::test]
async fn logical_checkpoint_does_not_read_or_replace_pack_sources() {
    let (layout, observations) = fixture().await;
    let before = view(&layout).await;
    let expected_sources = before.capsule_run_sources().to_vec();
    observations.0.lock().unwrap().clear();
    let outcome = crab_remote::checkpoint::publish_capsule_checkpoint_from_view(
        &layout,
        &before,
        0,
        LIMIT,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(outcome.published);
    assert_eq!(
        (outcome.pack_bytes_read, outcome.pack_bytes_written),
        (0, 0)
    );
    let reads = observations
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|observation| {
            matches!(
                observation.operation,
                StorageOperation::Get | StorageOperation::Range
            )
        })
        .count();
    assert_eq!(
        reads, 0,
        "logical publication must not download its pack suffix"
    );
    let after = view(&layout).await;
    assert_eq!(
        after.layered_checkpoint().unwrap().sources(),
        expected_sources
    );
    assert_eq!(after.refs(), before.refs());
    assert_eq!(
        after.git_visibility_index().await.unwrap().ref_closures(),
        before.git_visibility_index().await.unwrap().ref_closures()
    );
}

#[tokio::test]
async fn first_checkpoint_opens_its_frontier_from_authenticated_controls() {
    let (layout, _) = fixture().await;
    assert!(
        crab_remote::checkpoint::publish_capsule_checkpoint(
            &layout,
            0,
            LIMIT,
            &CancellationToken::new(),
        )
        .await
        .unwrap()
        .published
    );
    let after = view(&layout).await;
    assert_eq!(after.layered_checkpoint().unwrap().sources().len(), 2);
    assert_eq!(
        after
            .git_visibility_index()
            .await
            .unwrap()
            .ref_closures()
            .len(),
        2
    );
}

#[tokio::test]
async fn corrupt_repack_source_cannot_replace_the_logical_checkpoint() {
    use object_store::ObjectStoreExt;
    let (layout, _) = fixture().await;
    let before = checkpoint(&layout).await;
    let source = &before.layered_checkpoint().unwrap().sources()[0];
    let path = layout.capsule_path(source.object_hash());
    let (bytes, _) = layout.store().get_with_etag(&path).await.unwrap();
    let mut corrupt = bytes.to_vec();
    corrupt[source.members()[0].pack().offset() as usize] ^= 1;
    layout
        .store()
        .inner()
        .put(&path, Bytes::from(corrupt).into())
        .await
        .unwrap();
    assert!(
        crab_remote::checkpoint::repack_capsule_checkpoint_from_root(
            &layout,
            before.root_snapshot().clone(),
            LIMIT,
            &CancellationToken::new(),
        )
        .await
        .is_err()
    );
    let current = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    assert_eq!(current.record().digest(), before.root().digest());
}

#[tokio::test]
async fn physical_repack_preserves_newer_ref_heads_and_checkpoint_history() {
    let (layout, observations) = fixture().await;
    let before = checkpoint(&layout).await;
    let late = publish_blob(&layout, "later").await;
    assert!(
        crab_remote::checkpoint::repack_capsule_checkpoint_from_root(
            &layout,
            before.root_snapshot().clone(),
            LIMIT,
            &CancellationToken::new(),
        )
        .await
        .unwrap()
        .published
    );
    let after = view(&layout).await;
    assert_eq!(after.layered_checkpoint().unwrap().sources().len(), 1);
    assert_eq!(after.root().root().refs(), before.root().root().refs());
    assert_eq!(
        after.root().root().compacted_ref_transactions(),
        before.root().root().compacted_ref_transactions()
    );
    assert_eq!(
        after.root().root().history(),
        before.root().root().history()
    );
    assert_eq!(
        after.root().root().generation(),
        before.root().root().generation()
    );
    assert_eq!(after.refs().get("refs/tags/later"), Some(&late));

    verify_git_blobs(
        &layout,
        &after,
        &[
            ("first", b"first"),
            ("other", b"other"),
            ("later", b"later"),
        ],
    )
    .await;

    observations.0.lock().unwrap().clear();
    let noop = crab_remote::checkpoint::repack_capsule_checkpoint_from_root(
        &layout,
        after.root_snapshot().clone(),
        LIMIT,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(noop, crab_remote::checkpoint::CheckpointOutcome::default());
    let operations = observations.0.lock().unwrap();
    assert_eq!(
        operations.len(),
        1,
        "already-geometric maintenance reads only checkpoint metadata"
    );
    assert_eq!(
        operations[0].bytes_read,
        after.root().root().checkpoint().unwrap().size()
    );
}

#[tokio::test]
async fn stale_repack_cannot_replace_a_newer_root() {
    let (layout, _) = fixture().await;
    let before = checkpoint(&layout).await;
    let changed = crab_write::capsule_protocol::retarget_head(
        &layout,
        before.root_snapshot().clone(),
        "refs/heads/main",
        "refs/heads/changed",
    )
    .await
    .unwrap();
    for _ in 0..2 {
        let outcome = crab_remote::checkpoint::repack_capsule_checkpoint_from_root(
            &layout,
            before.root_snapshot().clone(),
            LIMIT,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(!outcome.published);
        assert_eq!(outcome.pack_bytes_read, before.git_pack_bytes().unwrap());
        let layers = layout
            .store()
            .list_prefix(&layout.repo_path("v2/pack-layers"))
            .await
            .unwrap();
        assert_eq!(layers.len(), 1);
        let (bytes, _) = layout
            .store()
            .get_with_etag(&layers[0].location)
            .await
            .unwrap();
        let layer = crab_metadata::capsule_protocol::PackLayer::decode(bytes).unwrap();
        assert_eq!(
            outcome.pack_bytes_written,
            layer
                .source_descriptor()
                .unwrap()
                .compressed_bytes()
                .unwrap()
        );
        let current = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        assert_eq!(current.record().digest(), changed.record().digest());
    }
}

#[tokio::test]
async fn cancelled_repack_leaves_the_logical_checkpoint_visible() {
    let (layout, observations) = fixture().await;
    let before = checkpoint(&layout).await;
    let cancel = CancellationToken::new();
    *observations.1.lock().unwrap() = Some(cancel.clone());
    let result = crab_remote::checkpoint::repack_capsule_checkpoint_from_root(
        &layout,
        before.root_snapshot().clone(),
        LIMIT,
        &cancel,
    )
    .await;
    assert!(matches!(
        result,
        Err(crab_remote::checkpoint::CheckpointError::Cancelled)
    ));
    let current = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    assert_eq!(current.record().digest(), before.root().digest());
}

#[tokio::test]
async fn source_limit_merges_new_commits_and_keeps_checkpointed_packs() {
    let (layout, _) = fixture().await;
    let checkpointed = checkpoint(&layout).await;
    let existing = checkpointed.layered_checkpoint().unwrap().sources();
    assert_eq!(existing.len(), 2);
    for ordinal in 2..65 {
        publish_blob(&layout, &format!("blob-{ordinal:02}")).await;
    }
    let before = view(&layout).await;
    assert_eq!(before.capsule_run_sources().len(), 63);
    let outcome = crab_remote::checkpoint::publish_capsule_checkpoint_from_view(
        &layout,
        &before,
        0,
        LIMIT,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(outcome.published);
    let after = view(&layout).await;
    let sources = after.layered_checkpoint().unwrap().sources();
    assert_eq!(sources.len(), 3);
    assert_eq!(&sources[..2], existing);
    assert_eq!(
        outcome.pack_bytes_read,
        before
            .capsule_run_sources()
            .iter()
            .map(|source| source.compressed_bytes().unwrap())
            .sum::<u64>()
    );
    assert_eq!(
        outcome.pack_bytes_written,
        sources[2].compressed_bytes().unwrap()
    );
    assert_eq!(after.refs(), before.refs());
    assert_eq!(
        after.git_visibility_index().await.unwrap().ref_closures(),
        before.git_visibility_index().await.unwrap().ref_closures()
    );
}

#[tokio::test]
async fn source_limit_without_merge_capacity_changes_nothing_and_can_be_retried() {
    let (layout, _) = fixture().await;
    for ordinal in 2..65 {
        publish_blob(&layout, &format!("blob-{ordinal:02}")).await;
    }
    let before = view(&layout).await;
    let mib = 1024 * 1024;
    for (scratch, fits) in [(32 * mib, false), (64 * mib, true)] {
        let result = crab_remote::checkpoint::publish_capsule_checkpoint_with_receipt(
            &layout,
            1,
            LIMIT,
            scratch,
            &CancellationToken::new(),
        )
        .await;
        if fits {
            assert!(result.unwrap().work.published);
            continue;
        }
        let error = result.unwrap_err();
        assert!(matches!(
            error,
            crab_remote::checkpoint::CheckpointError::Capacity { sources: 65, .. }
        ));
        assert!(error.is_out_of_capacity());
        assert_eq!(view(&layout).await.root().digest(), before.root().digest());
    }
}

#[tokio::test]
async fn source_limit_merge_between_older_packs_keeps_newer_copies() {
    let (layout, _) = empty_fixture().await;
    // Only two small neighbours are cheap to join. The blob they share is also
    // in an older pack and in a newer one.
    for ordinal in 0..64_u32 {
        let name = format!("{ordinal:02}");
        if [10, 30, 31, 50].contains(&ordinal) {
            let shared = format!("{name}-shared");
            let blobs: [(&str, &[u8]); 2] = [(&name, name.as_bytes()), (&shared, b"shared")];
            publish_blobs_in_packs(&layout, &blobs, true).await;
        } else {
            publish_blobs(&layout, &[(&name, &noise(ordinal, 2048))]).await;
        }
    }
    let before = checkpoint(&layout).await;
    let older = before.layered_checkpoint().unwrap().sources();
    assert_eq!(older.len(), 64);
    publish_blob(&layout, "newest").await;
    let after = checkpoint(&layout).await;
    let merged = after.layered_checkpoint().unwrap();
    let sources = merged.sources();
    assert_eq!(sources.len(), 64);
    assert_eq!(sources[..30], older[..30]);
    assert_eq!(sources[30].object_count().unwrap(), 3);
    assert_eq!(sources[31..63], older[32..]);
    let oid = crab_remote::objects::object_id(gix_object::Kind::Blob, b"shared").unwrap();
    let snapshot = merged.visibility_ordinal_snapshot().unwrap().unwrap();
    let position = snapshot
        .objects()
        .binary_search(oid.as_bytes().try_into().unwrap())
        .unwrap();
    let admitted = &snapshot.member_admission().unwrap()[position];
    assert_eq!(sources[usize::from(admitted.source_index())], older[50]);
    assert_eq!(after.refs()["refs/tags/31-shared"], oid.to_string());
    verify_git_blobs(
        &layout,
        &after,
        &[("30", b"30"), ("31", b"31"), ("50-shared", b"shared")],
    )
    .await;
}

#[tokio::test]
async fn a_push_can_reuse_objects_that_the_last_checkpoint_saw_in_no_ref() {
    let (layout, _) = empty_fixture().await;
    let shared = advance_tag(&layout, "topic", None, blob_pack(b"shared")).await;
    checkpoint(&layout).await;
    // This push brings no pack, because another tag shows its object when it starts.
    let oid = shared.clone().unwrap();
    let evidence = GitVisibilityEdit::from_replacement_objects(None, oid.clone(), vec![oid]);
    let prepared = tag_capsule_with(&layout, "production", evidence, Vec::new()).await;
    advance_tag(&layout, "topic", shared, blob_pack(b"newer")).await;
    checkpoint(&layout).await;
    publish_prepared(&layout, prepared).await;

    let blobs: [(&str, &[u8]); 2] = [("topic", b"newer"), ("production", b"shared")];
    let before = view(&layout).await;
    verify_git_blobs(&layout, &before, &blobs).await;
    let after = checkpoint(&layout).await;
    assert!(verify_git_blobs(&layout, &after, &blobs).await);
}

#[tokio::test]
async fn maintenance_checkpoints_without_merging_packs_that_exceed_scratch() {
    let (layout, _) = fixture().await;
    for (scratch, packs) in [(32 * 1024 * 1024, 2), (u64::MAX, 1)] {
        let outcome = crab_remote::checkpoint::maintain_capsule_repository(
            &layout,
            1,
            LIMIT,
            scratch,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(outcome.published);
        assert_eq!(view(&layout).await.git_pack_count(), packs);
    }
}

#[tokio::test]
async fn format_upgrade_preserves_repeated_pack_positions_and_ref_state() {
    let layout = tagged_repository().await;
    let before = view(&layout).await;
    assert_eq!(before.capsule_run_sources().len(), 1);
    let members = before.capsule_run_sources()[0].members();
    assert_eq!(members.len(), 32);
    assert_eq!(members[0].pack().blake3(), members[2].pack().blake3());
    assert_ne!(members[0].pack().offset(), members[2].pack().offset());
    crab_remote::checkpoint::upgrade_repository_format(&layout, LIMIT, &CancellationToken::new())
        .await
        .unwrap();
    let after = view(&layout).await;
    assert_eq!(
        after.layered_checkpoint().unwrap().sources(),
        before.capsule_run_sources()
    );
    assert_eq!(after.refs(), before.refs());
    assert_eq!(
        after.root().root().compacted_ref_transactions(),
        before.visible_ref_transactions()
    );
    crab_read::capsule_protocol::verify_layered_source(
        &layout,
        &after.layered_checkpoint().unwrap().sources()[0],
        Some(&before.capsule_run_pointers()[0]),
        LIMIT,
    )
    .await
    .unwrap();
    let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    let cancel = CancellationToken::new();
    let remote = after
        .git_repository_from_store(
            layout.clone(),
            crab_remote_git::RepositoryIdentity::new("fixture", "repeated-packs", 1).unwrap(),
            runtime.clone(),
            crab_remote_git::RepositoryOptions::default(),
            LIMIT,
            &cancel,
            None,
        )
        .await
        .unwrap();
    let operation = remote
        .operation(crab_remote_git::OperationKind::UploadPack, &cancel)
        .await
        .unwrap();
    let oids = [blob_pack(b"first").0, blob_pack(b"second").0]
        .map(|oid| gix_hash::ObjectId::from_hex(oid.as_bytes()).unwrap());
    let result = operation.read_objects(&oids).await;
    let objects = operation.finish(result).await.unwrap();
    assert_eq!(objects[0].data.as_ref(), b"first");
    assert_eq!(objects[1].data.as_ref(), b"second");
    runtime.shutdown().await;
    verify_git_blobs(&layout, &after, &[("repeated", b"second")]).await;
}

#[tokio::test]
async fn format_upgrade_forgets_the_steps_between_older_tips() {
    let layout = tagged_repository().await;
    let names = ["refs/tags/repeated".to_owned()];
    let steps = async || {
        let steps = view(&layout).await.tip_bound_transitions(&names).await;
        let steps = steps.unwrap().into_values().flatten();
        steps.filter(|step| step.old_oid.is_some()).count()
    };
    assert_eq!(steps().await, 31);
    crab_remote::checkpoint::upgrade_repository_format(&layout, LIMIT, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(steps().await, 0);
}

/// The tagged format recorded what a push had listed, even what the ref had before.
#[tokio::test]
async fn a_checkpoint_of_the_tagged_format_names_no_older_tips() {
    let (layout, _) = empty_fixture().await;
    let first = advance_tag(&layout, "topic", None, blob_pack(b"first")).await;
    let (second, pack) = blob_pack(b"second");
    let added = vec![second.clone()];
    let growth = GitVisibilityEdit::from_delta_objects(first, second, added, Vec::new());
    let prepared = tag_capsule_with(&layout, "topic", growth, vec![pack]).await;
    publish_prepared(&layout, prepared).await;
    checkpoint(&layout).await;
    let finds_older_tips = async || {
        let root = crab_write::capsule_protocol::open_root(&layout);
        let root = root.await.unwrap();
        let view = crab_read::capsule_protocol::open_git_view_from_root(&layout, root, LIMITS);
        let VisibilityReconciliation::Paged(closures) =
            view.await.unwrap().git_visibility().await.unwrap()
        else {
            panic!("a Git view pages its closures");
        };
        let mut closures = CapturedVisibility::clone(&closures);
        closures.recall("refs/tags/topic").await.unwrap()
    };
    assert!(finds_older_tips().await);

    let root = crab_write::capsule_protocol::open_root(&layout);
    let mut tagged = serde_json::to_value(root.await.unwrap().record().root()).unwrap();
    tagged["version"] = 1.into();
    let tagged = RootRecord::encode(serde_json::from_value(tagged).unwrap()).unwrap();
    let path = layout.capsule_root_path();
    let written = layout.store().put_overwrite(&path, tagged.bytes().clone());
    written.await.unwrap();
    // The checkpoint has every ref. Heads of the current format cannot stay beside it.
    let heads = layout.capsule_ref_heads_prefix();
    assert_eq!(layout.store().delete_prefix(&heads).await.unwrap(), 1);
    assert!(!finds_older_tips().await);
}

#[tokio::test]
async fn duplicate_suffix_pack_does_not_change_stable_member_positions() {
    let (layout, _) = empty_fixture().await;
    publish_blobs(
        &layout,
        &[("a-first", b"shared"), ("a-second", b"retained")],
    )
    .await;
    publish_blobs(&layout, &[("b-duplicate", b"shared")]).await;
    publish_blobs(&layout, &[("c-new", b"new")]).await;
    let before = checkpoint(&layout).await;
    let prefix = before.layered_checkpoint().unwrap().sources()[0].clone();
    assert_eq!(prefix.members().len(), 2);
    assert!(
        crab_remote::checkpoint::repack_capsule_checkpoint_from_root(
            &layout,
            before.root_snapshot().clone(),
            LIMIT,
            &CancellationToken::new(),
        )
        .await
        .unwrap()
        .published
    );
    let after = view(&layout).await;
    assert_eq!(after.layered_checkpoint().unwrap().sources()[0], prefix);
    assert_eq!(
        after.git_visibility_index().await.unwrap().ref_closures(),
        before.git_visibility_index().await.unwrap().ref_closures()
    );
    verify_git_blobs(
        &layout,
        &after,
        &[
            ("a-first", b"shared"),
            ("a-second", b"retained"),
            ("b-duplicate", b"shared"),
            ("c-new", b"new"),
        ],
    )
    .await;
}

#[tokio::test]
async fn duplicate_only_suffix_can_be_consolidated() {
    let (layout, _) = empty_fixture().await;
    for name in ["first", "second"] {
        publish_blobs(&layout, &[(name, b"same content")]).await;
    }
    let before = checkpoint(&layout).await;
    assert_eq!(before.layered_checkpoint().unwrap().sources().len(), 2);
    assert!(
        crab_remote::checkpoint::repack_capsule_checkpoint_from_root(
            &layout,
            before.root_snapshot().clone(),
            LIMIT,
            &CancellationToken::new(),
        )
        .await
        .unwrap()
        .published
    );
    let after = view(&layout).await;
    assert_eq!(after.layered_checkpoint().unwrap().sources().len(), 1);
    assert_eq!(after.refs(), before.refs());
    assert_eq!(
        after.git_visibility_index().await.unwrap().ref_closures(),
        before.git_visibility_index().await.unwrap().ref_closures()
    );
    verify_git_blobs(
        &layout,
        &after,
        &[("first", b"same content"), ("second", b"same content")],
    )
    .await;
}

#[tokio::test]
async fn merges_that_recreate_a_listed_pack_keep_one_entry() {
    let (layout, _) = empty_fixture().await;
    // Pushing the same commit again under another name stores the same pack.
    let publish = async |names: std::ops::Range<u32>| {
        for name in names {
            publish_blobs(&layout, &[(&format!("{name:02}"), b"same content")]).await;
        }
    };
    let maintain = async || {
        crab_remote::checkpoint::maintain_capsule_repository(
            &layout,
            1,
            LIMIT,
            u64::MAX,
            &CancellationToken::new(),
        )
        .await
        .unwrap()
    };
    publish(0..2).await;
    maintain().await;
    assert_eq!(view(&layout).await.git_pack_count(), 1);
    // More copies than one checkpoint may list make it merge them again.
    publish(2..66).await;
    let after = checkpoint(&layout).await;
    assert_eq!(after.layered_checkpoint().unwrap().sources().len(), 1);
    verify_git_blobs(
        &layout,
        &after,
        &[("00", b"same content"), ("65", b"same content")],
    )
    .await;
}

#[tokio::test]
async fn bounded_overlap_consolidation_preserves_cold_bytes_without_reading_stable_sources() {
    let (layout, observations) = empty_fixture().await;
    let stable = (0..8192_u32)
        .flat_map(|ordinal| *blake3::hash(&ordinal.to_le_bytes()).as_bytes())
        .collect::<Vec<_>>();
    publish_blobs(&layout, &[("stable", &stable)]).await;
    publish_blobs_in_packs(
        &layout,
        &[("b-shared", b"shared"), ("b-new", b"new b")],
        true,
    )
    .await;
    publish_blobs_in_packs(
        &layout,
        &[("c-shared", b"shared"), ("c-new", b"new c")],
        true,
    )
    .await;
    let before = checkpoint(&layout).await;
    let checkpoint = before.layered_checkpoint().unwrap();
    assert_eq!(checkpoint.sources().len(), 3);
    let stable_source = checkpoint.sources()[0].clone();
    let previous_reads = observations.2.requests().len();
    let work = crab_remote::checkpoint::repack_capsule_checkpoint_from_receipt_with_scratch_limit(
        &layout,
        before.root_snapshot().clone(),
        checkpoint.clone(),
        LIMIT,
        64 * 1024 * 1024,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(
        work.published,
        "overlapping OIDs must not defer bounded maintenance"
    );
    assert!(
        observations.2.requests()[previous_reads..]
            .iter()
            .all(|request| {
                request.location != layout.capsule_path(stable_source.object_hash()).as_ref()
            }),
        "compressed overlap must not reconstruct unrelated stable history"
    );
    let after = view(&layout).await;
    assert_eq!(after.layered_checkpoint().unwrap().sources().len(), 2);
    assert_eq!(after.refs(), before.refs());
    assert_eq!(
        after.git_visibility_index().await.unwrap().ref_closures(),
        before.git_visibility_index().await.unwrap().ref_closures()
    );
    verify_git_blobs(
        &layout,
        &after,
        &[
            ("stable", &stable),
            ("b-shared", b"shared"),
            ("b-new", b"new b"),
            ("c-shared", b"shared"),
            ("c-new", b"new c"),
        ],
    )
    .await;
}

#[tokio::test]
async fn suffix_repack_does_not_read_an_identical_stable_pack() {
    use object_store::ObjectStoreExt;
    let (layout, _) = empty_fixture().await;
    publish_blobs(
        &layout,
        &[("a-first", b"shared"), ("a-second", b"retained")],
    )
    .await;
    publish_blobs(&layout, &[("b-duplicate", b"shared")]).await;
    publish_blobs(&layout, &[("c-new", b"new")]).await;
    let before = checkpoint(&layout).await;
    let prefix = &before.layered_checkpoint().unwrap().sources()[0];
    let path = layout.capsule_path(prefix.object_hash());
    let (original, _) = layout.store().get_with_etag(&path).await.unwrap();
    let mut corrupt = original.to_vec();
    corrupt[prefix.members()[0].pack().offset() as usize] ^= 1;
    layout
        .store()
        .inner()
        .put(&path, Bytes::from(corrupt).into())
        .await
        .unwrap();
    let result = crab_remote::checkpoint::repack_capsule_checkpoint_from_root(
        &layout,
        before.root_snapshot().clone(),
        LIMIT,
        &CancellationToken::new(),
    )
    .await;
    layout
        .store()
        .inner()
        .put(&path, original.into())
        .await
        .unwrap();
    assert!(
        result.unwrap().published,
        "only selected suffix sources may be read"
    );
}

#[tokio::test]
async fn layered_inventory_includes_new_frontier_in_complete_and_control_views() {
    let (layout, _) = fixture().await;
    let checkpointed = checkpoint(&layout).await;
    let old_packs = checkpointed.git_pack_count();
    let old_bytes = checkpointed.git_pack_bytes().unwrap();
    let old_objects = checkpointed.git_object_count().unwrap();
    let old_visibility = checkpointed.git_visibility_index().await.unwrap();
    let (_, new_pack) = blob_pack(b"late");
    publish_blob(&layout, "late").await;
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    let complete = crab_read::capsule_protocol::open_view_from_root(&layout, root, LIMITS)
        .await
        .unwrap();
    let control = view(&layout).await;

    for current in [&complete, &control] {
        assert_eq!(current.git_pack_count(), old_packs + 1);
        assert_eq!(
            current.git_pack_bytes().unwrap(),
            old_bytes + new_pack.pack_size()
        );
        assert_eq!(current.git_object_count().unwrap(), old_objects + 1);
        assert_ne!(
            current
                .git_visibility_index()
                .await
                .unwrap()
                .pack_index_hash,
            old_visibility.pack_index_hash
        );
    }
}

#[tokio::test]
async fn incremental_install_revalidates_local_packs_without_remote_reads() {
    let (layout, observations) = fixture().await;
    let current = checkpoint(&layout).await;
    let wanted = current
        .refs()
        .values()
        .map(|oid| gix_hash::ObjectId::from_hex(oid.as_bytes()).unwrap())
        .collect::<Vec<_>>();
    let directory = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("git")
            .arg("--git-dir")
            .arg(directory.path())
            .args(["init", "--bare", "--quiet"])
            .status()
            .unwrap()
            .success()
    );
    let first = crab_read::capsule_protocol::install_layered_git_packs_for_fetch(
        &current,
        &layout,
        directory.path(),
        LIMIT,
        &wanted,
        &[],
        &CancellationToken::new(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(first.len(), 2);
    observations.0.lock().unwrap().clear();

    let repeated = crab_read::capsule_protocol::install_layered_git_packs_for_fetch(
        &current,
        &layout,
        directory.path(),
        LIMIT,
        &wanted,
        &[],
        &CancellationToken::new(),
    )
    .await
    .expect("a fully installed selection remains admissible")
    .unwrap();
    assert!(repeated.is_empty());
    assert!(observations.0.lock().unwrap().is_empty());
    for name in ["first", "other"] {
        let oid = &current.refs()[&format!("refs/tags/{name}")];
        let actual = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(directory.path())
            .args(["cat-file", "blob", oid])
            .output()
            .unwrap();
        assert!(actual.status.success());
        assert_eq!(actual.stdout, name.as_bytes());
    }

    // Existing files are not an integrity proof: even a same-size mutation
    // must fail before the retry can claim connectivity or read origin data.
    for extension in ["pack", "idx", "rev"] {
        let path = first[0].with_extension(extension);
        let original = std::fs::read(&path).unwrap();
        let mut corrupt = original.clone();
        corrupt[0] ^= 1;
        std::fs::write(&path, corrupt).unwrap();
        let result = crab_read::capsule_protocol::install_layered_git_packs_for_fetch(
            &current,
            &layout,
            directory.path(),
            LIMIT,
            &wanted,
            &[],
            &CancellationToken::new(),
        )
        .await;
        assert!(result.is_err(), "corrupt local {extension} was admitted");
        assert!(observations.0.lock().unwrap().is_empty());
        std::fs::write(path, original).unwrap();
    }
}

#[tokio::test]
async fn uncheckpointed_reader_retains_origin_placement_and_exact_blob_bytes() {
    let (layout, observations) = fixture().await;
    let captured = view(&layout).await;
    observations.0.lock().unwrap().clear();
    let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    let cancel = CancellationToken::new();
    let repository = captured
        .git_repository_from_store(
            layout.clone(),
            crab_remote_git::RepositoryIdentity::new("memory", "test", 1).unwrap(),
            Arc::clone(&runtime),
            crab_remote_git::RepositoryOptions::default(),
            LIMIT,
            &cancel,
            None,
        )
        .await
        .unwrap();
    assert!(repository.matches_store_layout(&layout));
    assert!(repository.matches_snapshot(&captured.git_snapshot().unwrap()));
    let operation = repository
        .operation(crab_remote_git::OperationKind::Repository, &cancel)
        .await
        .unwrap();
    for name in ["first", "other"] {
        let oid =
            gix_hash::ObjectId::from_hex(captured.refs()[&format!("refs/tags/{name}")].as_bytes())
                .unwrap();
        let objects = operation.read_objects(&[oid]).await.unwrap();
        assert_eq!(objects[0].data.as_ref(), name.as_bytes());
    }
    operation.finish(Ok(())).await.unwrap();
    assert!(observations.0.lock().unwrap().is_empty());
    runtime.shutdown().await;
}

#[tokio::test]
async fn uncheckpointed_reader_preserves_pack_byte_admission_before_origin_reads() {
    let (layout, observations) = fixture().await;
    let captured = view(&layout).await;
    let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    let maximum = captured.git_pack_bytes().unwrap() - 1;
    observations.0.lock().unwrap().clear();
    let result = captured
        .git_repository_from_store(
            layout,
            crab_remote_git::RepositoryIdentity::new("memory", "test", 1).unwrap(),
            Arc::clone(&runtime),
            crab_remote_git::RepositoryOptions::default(),
            maximum,
            &CancellationToken::new(),
            None,
        )
        .await;
    runtime.shutdown().await;
    assert!(matches!(
        result,
        Err(crab_read::ReadError::CapsuleReadLimit { maximum: actual, .. }) if actual == maximum
    ));
    assert!(observations.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn capsule_git_snapshot_invalidates_a_reader_when_only_ref_positions_change() {
    let (layout, _) = fixture().await;
    let before = view(&layout).await;
    let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    let repository = before
        .git_repository_from_store(
            layout.clone(),
            crab_remote_git::RepositoryIdentity::new("memory", "test", 1).unwrap(),
            Arc::clone(&runtime),
            crab_remote_git::RepositoryOptions::default(),
            LIMIT,
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();

    publish_blob(&layout, "new-ref").await;
    let after = view(&layout).await;
    let captured = before.git_snapshot().unwrap();
    let current = after.git_snapshot().unwrap();
    assert_eq!(before.root().digest(), after.root().digest());
    assert_eq!(captured.manifest.generation, current.manifest.generation);
    assert_ne!(captured.manifest_etag, current.manifest_etag);
    assert_eq!(current.manifest_etag, after.state_digest());
    assert!(repository.matches_snapshot(&captured));
    assert!(!repository.matches_snapshot(&current));
    assert_eq!(current.manifest.refs, *after.refs());
    assert_eq!(current.journal.refs, *after.refs());
    runtime.shutdown().await;
}

#[tokio::test]
async fn browse_index_attachment_rejects_ref_only_staleness_without_io() {
    use crab_metadata::capsule_protocol::BrowseIndexes;
    let (layout, observations) = fixture().await;
    let before = view(&layout).await;
    let indexes =
        BrowseIndexes::new(before.state_digest(), "a".repeat(64), Some("b".repeat(64))).unwrap();
    observations.0.lock().unwrap().clear();
    let attached = before
        .clone()
        .with_browse_indexes(Some(indexes.clone()))
        .git_snapshot()
        .unwrap();
    assert_eq!(
        attached.manifest.path_state_hash.as_deref(),
        indexes.path_state_hash()
    );
    assert!(observations.0.lock().unwrap().is_empty());
    publish_blob(&layout, "later").await;
    let after = view(&layout).await;
    assert_eq!(before.root().digest(), after.root().digest());
    observations.0.lock().unwrap().clear();
    let stale = after
        .with_browse_indexes(Some(indexes))
        .git_snapshot()
        .unwrap();
    assert!(stale.manifest.commit_graph_hash.is_none() && stale.manifest.path_state_hash.is_none());
    assert!(observations.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn browse_indexes_are_optional_repairable_and_support_non_commit_tags() {
    use crab_metadata::capsule_protocol::load_browse_indexes;
    let (layout, _) = fixture().await;
    let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    let identity = crab_remote_git::RepositoryIdentity::new("memory", "browse", 1).unwrap();
    let cancel = CancellationToken::new();
    let build = || {
        crab_remote::browse_indexes::ensure(
            &layout,
            &identity,
            Arc::clone(&runtime),
            crab_remote_git::RepositoryOptions::default(),
            LIMIT,
            None,
            &cancel,
        )
    };
    assert!(load_browse_indexes(&layout).await.unwrap().is_none());
    build().await.unwrap();
    let captured = view(&layout).await;
    let record = load_browse_indexes(&layout).await.unwrap().unwrap();
    assert_eq!(record.state_digest(), captured.state_digest());
    let path = layout.capsule_browse_indexes_path();
    let original = layout
        .store()
        .get_with_etag_bounded(&path, 4096)
        .await
        .unwrap();
    build().await.unwrap();
    assert_eq!(
        layout
            .store()
            .get_with_etag_bounded(&path, 4096)
            .await
            .unwrap(),
        original
    );
    assert_eq!(
        crab_cache::path_class::classify_path(path.as_ref()),
        crab_cache::path_class::PathClass::Mutable
    );
    for bytes in [
        Bytes::from_static(b"invalid"),
        Bytes::from(vec![b'!'; 8192]),
    ] {
        layout.store().put_overwrite(&path, bytes).await.unwrap();
        assert!(load_browse_indexes(&layout).await.is_err());
        build().await.unwrap();
        assert_eq!(
            load_browse_indexes(&layout).await.unwrap(),
            Some(record.clone())
        );
    }
    let snapshot = captured
        .with_browse_indexes(Some(record))
        .git_snapshot()
        .unwrap();
    assert_eq!(snapshot.manifest.refs.len(), 2);
    assert!(matches!(
        layout.store().head(&layout.manifest_path()).await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
    runtime.shutdown().await;
}

#[tokio::test]
async fn capsule_git_snapshot_deduplicates_shared_packs_across_full_and_control_views() {
    let (layout, _) = empty_fixture().await;
    publish_blobs(&layout, &[("one", b"same bytes")]).await;
    publish_blobs(&layout, &[("two", b"same bytes")]).await;
    let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    for checkpointed in [false, true] {
        if checkpointed {
            checkpoint(&layout).await;
        }
        let full = crab_read::capsule_protocol::open_view(&layout, LIMITS)
            .await
            .unwrap();
        let control = view(&layout).await;
        let expected = full.git_snapshot().unwrap();
        for captured in [full, control] {
            let snapshot = captured.git_snapshot().unwrap();
            assert_eq!(snapshot.manifest_etag, expected.manifest_etag);
            assert_eq!(
                snapshot.manifest.pack_index_hash,
                expected.manifest.pack_index_hash
            );
            assert_eq!(
                snapshot.manifest.git_validation_digest,
                expected.manifest.git_validation_digest
            );
            assert_eq!(snapshot.journal.packs.len(), 1);
            let repository = captured
                .git_repository_from_store(
                    layout.clone(),
                    crab_remote_git::RepositoryIdentity::new("memory", "test", 1).unwrap(),
                    Arc::clone(&runtime),
                    crab_remote_git::RepositoryOptions::default(),
                    LIMIT,
                    &CancellationToken::new(),
                    None,
                )
                .await
                .unwrap();
            assert!(repository.matches_store_layout(&layout));
            assert!(repository.matches_snapshot(&snapshot));
            assert!(
                repository
                    .matches_pack_inventory(&snapshot.journal.packs)
                    .unwrap()
            );
            let operation = repository
                .operation(
                    crab_remote_git::OperationKind::Repository,
                    &CancellationToken::new(),
                )
                .await
                .unwrap();
            let oid =
                gix_hash::ObjectId::from_hex(snapshot.manifest.refs["refs/tags/two"].as_bytes())
                    .unwrap();
            let objects = operation.read_objects(&[oid]).await.unwrap();
            assert_eq!(objects[0].data.as_ref(), b"same bytes");
            operation.finish(Ok(())).await.unwrap();
        }
    }
    assert!(matches!(
        layout.store().head(&layout.manifest_path()).await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
    runtime.shutdown().await;
}

#[tokio::test]
async fn incremental_install_enforces_byte_budget_before_pack_payload_reads() {
    let (layout, observations) = empty_fixture().await;
    let large = (0..4096_u32)
        .flat_map(|ordinal| *blake3::hash(&ordinal.to_le_bytes()).as_bytes())
        .collect::<Vec<_>>();
    publish_blobs(&layout, &[("large", &large)]).await;
    publish_blob(&layout, "small").await;
    let before = checkpoint(&layout).await;
    let wanted = before
        .refs()
        .values()
        .map(|oid| gix_hash::ObjectId::from_hex(oid.as_bytes()).unwrap())
        .collect::<Vec<_>>();
    let sidecar_bytes = before
        .layered_checkpoint()
        .unwrap()
        .sources()
        .iter()
        .flat_map(|source| source.members())
        .map(|member| {
            member.locator().offset() + member.locator().length() - member.index().offset()
        })
        .sum::<u64>();
    let limit = 64 * 1024;
    assert!(sidecar_bytes < limit);
    assert!(before.git_pack_bytes().unwrap() > limit);
    let directory = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("git")
            .arg("--git-dir")
            .arg(directory.path())
            .args(["init", "--bare", "--quiet"])
            .status()
            .unwrap()
            .success()
    );
    observations.0.lock().unwrap().clear();
    let result = crab_read::capsule_protocol::install_layered_git_packs_for_fetch(
        &before,
        &layout,
        directory.path(),
        limit,
        &wanted,
        &[],
        &CancellationToken::new(),
    )
    .await;
    assert!(
        matches!(result, Err(crab_read::ReadError::CapsuleReadLimit { maximum, .. }) if maximum == limit)
    );
    assert_eq!(
        observations
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|read| read.bytes_read)
            .sum::<u64>(),
        sidecar_bytes
    );
    assert!(
        std::fs::read_dir(directory.path().join("objects/pack"))
            .unwrap()
            .next()
            .is_none()
    );
    let installed = crab_read::capsule_protocol::install_layered_git_packs_for_fetch(
        &before,
        &layout,
        directory.path(),
        LIMIT,
        &wanted,
        &[],
        &CancellationToken::new(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(installed.len(), 2);
    for oid in wanted {
        let actual = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(directory.path())
            .args(["cat-file", "blob", &oid.to_string()])
            .output()
            .unwrap();
        assert!(actual.status.success());
        let expected = if oid.to_string() == before.refs()["refs/tags/large"] {
            large.as_slice()
        } else {
            b"small"
        };
        assert_eq!(actual.stdout, expected);
    }
}

#[tokio::test]
async fn maintenance_rebuilds_retired_advertised_indexes_before_opening_derived_reads() {
    use crab_metadata::capsule_protocol::load_browse_indexes;
    let (layout, _) = fixture().await;
    let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    let identity = crab_remote_git::RepositoryIdentity::new("memory", "retirement", 1).unwrap();
    let cancel = CancellationToken::new();
    let build = || {
        crab_remote::browse_indexes::ensure(
            &layout,
            &identity,
            runtime.clone(),
            crab_remote_git::RepositoryOptions::default(),
            LIMIT,
            None,
            &cancel,
        )
    };
    let original = build().await.unwrap().unwrap();
    for (field, family, hash, version) in [
        (
            "commit_graph_hash",
            "commit-graph",
            original.commit_graph_hash(),
            2,
        ),
        (
            "object_index_hash",
            "git-object-index",
            original.object_index_hash().unwrap(),
            1,
        ),
    ] {
        let (bytes, _) = layout
            .store()
            .get_with_etag_bounded(&layout.bulk_manifest_path(family, hash), LIMIT)
            .await
            .unwrap();
        let mut descriptor: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        descriptor["version"] = serde_json::json!(version);
        let bytes = serde_json::to_vec(&descriptor).unwrap();
        let retired_hash = blake3::hash(&bytes).to_hex().to_string();
        layout
            .store()
            .put_overwrite(
                &layout.bulk_manifest_path(family, &retired_hash),
                bytes.into(),
            )
            .await
            .unwrap();
        let mut advertised: serde_json::Value =
            serde_json::from_slice(&original.encode().unwrap()).unwrap();
        advertised[field] = serde_json::json!(retired_hash);
        layout
            .store()
            .put_overwrite(
                &layout.capsule_browse_indexes_path(),
                serde_json::to_vec(&advertised).unwrap().into(),
            )
            .await
            .unwrap();
        let captured = view(&layout)
            .await
            .with_browse_indexes(load_browse_indexes(&layout).await.unwrap());
        assert!(
            captured
                .git_repository_from_store(
                    layout.clone(),
                    identity.clone(),
                    runtime.clone(),
                    crab_remote_git::RepositoryOptions::default(),
                    LIMIT,
                    &cancel,
                    None,
                )
                .await
                .is_err()
        );
        assert_eq!(build().await.unwrap().unwrap(), original);
        assert_eq!(
            load_browse_indexes(&layout).await.unwrap(),
            Some(original.clone())
        );
    }
    runtime.shutdown().await;
}
