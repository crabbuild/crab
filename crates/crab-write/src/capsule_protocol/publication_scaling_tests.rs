//! Bound initial multi-ref admission without changing ordered ref/head binding.
#![expect(clippy::unwrap_used, reason = "test assertions")]
use super::*;
use crab_metadata::capsule_protocol::CapsuleRefEdit;
use crab_storage::{StorageObservation, StorageObserver, StorageOperation};
use object_store::{
    memory::InMemory,
    throttle::{ThrottleConfig, ThrottledStore},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[derive(Default)]
struct ConcurrentReads {
    active: AtomicUsize,
    maximum: AtomicUsize,
}

impl StorageObserver for ConcurrentReads {
    fn started(&self, operation: StorageOperation) {
        if operation == StorageOperation::Get {
            let active = self.active.fetch_add(1, Ordering::Relaxed) + 1;
            self.maximum.fetch_max(active, Ordering::Relaxed);
        }
    }

    fn finished(&self, observation: StorageObservation) {
        if observation.operation == StorageOperation::Get {
            self.active.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

#[derive(Default)]
struct ConcurrentWrites {
    active: AtomicUsize,
    maximum: AtomicUsize,
    total: AtomicUsize,
}

impl StorageObserver for ConcurrentWrites {
    fn started(&self, operation: StorageOperation) {
        if operation == StorageOperation::Put {
            self.total.fetch_add(1, Ordering::Relaxed);
            let active = self.active.fetch_add(1, Ordering::Relaxed) + 1;
            self.maximum.fetch_max(active, Ordering::Relaxed);
        }
    }

    fn finished(&self, observation: StorageObservation) {
        if observation.operation == StorageOperation::Put {
            self.active.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

async fn prepared_refs(router: &StoreLayout<Store>, count: usize) -> PreparedCapsulePublication {
    initialize(router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let base = open_root(router).await.unwrap();
    let edits = (0..count)
        .map(|index| {
            CapsuleRefEdit::new(
                format!("refs/heads/agent-{index:04}"),
                None,
                Some(format!("{:040x}", index + 2)),
                None,
            )
        })
        .collect();
    let transaction = CapsuleTransaction::new(base.record().digest(), edits).unwrap();
    let capsule = super::tests::capsule(&transaction);
    prepare_publication(router, base, &transaction, capsule)
        .await
        .unwrap()
}

#[tokio::test]
async fn failed_visibility_check_leaves_refs_unpublished_and_retryable() {
    for count in [1, 2] {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let router = StoreLayout::new(store, format!("repositories/guarded-{count}"));
        let prepared = prepared_refs(&router, count).await;
        let base = prepared.base.clone();
        let transaction = prepared.transaction.clone();
        let reject = || -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
            Box::pin(std::future::ready(Err(WriteError::Cancelled)))
        };
        assert!(matches!(
            publish_prepared_checked(&router, prepared, Some(&reject)).await,
            Err(WriteError::Cancelled)
        ));
        for edit in transaction.edits() {
            let head = read_ref_head(&router, base.record().root(), edit.ref_name())
                .await
                .unwrap();
            assert_eq!(head.visible.oid(), edit.expected_old());
        }
        let retry = prepare_publication(
            &router,
            base,
            &transaction,
            super::tests::capsule(&transaction),
        )
        .await
        .unwrap();
        publish_prepared(&router, retry).await.unwrap();
    }
}

#[tokio::test]
async fn preparation_reuses_owned_capsule_bytes_and_preserves_shared_snapshots() {
    for shared in [false, true] {
        let router = StoreLayout::new(
            Store::new(Arc::new(InMemory::new())),
            "repositories/owned-capsule".to_owned(),
        );
        let base = initialize(&router, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let transaction = CapsuleTransaction::new(
            base.record().digest(),
            vec![CapsuleRefEdit::new(
                "refs/heads/main",
                None,
                Some("2".repeat(40)),
                None,
            )],
        )
        .unwrap();
        let original = Capsule::build(
            &transaction,
            Vec::new(),
            vec![crab_metadata::capsule_protocol::CapsuleSection::new(
                crab_metadata::capsule_protocol::CapsuleSectionKind::FileData,
                Bytes::from(vec![17; 1024 * 1024]),
            )],
        )
        .unwrap();
        let expected = original.bytes().to_vec();
        let mut allocation = Vec::with_capacity(expected.len() + 1024 * 1024);
        allocation.extend_from_slice(&expected);
        let capsule = Capsule::decode(Bytes::from(allocation)).unwrap();
        let pointer = capsule.bytes().as_ptr() as usize;
        let snapshot = shared.then(|| capsule.clone());
        let prepared = prepare_publication(&router, base, &transaction, capsule)
            .await
            .unwrap();
        let run = &prepared.run;
        assert_eq!(&run.bytes()[..expected.len()], expected);
        assert_eq!(CapsuleRun::decode(run.bytes().clone()).unwrap(), *run);
        if let Some(snapshot) = snapshot {
            assert_ne!(run.bytes().as_ptr() as usize, pointer);
            assert_eq!(snapshot.bytes().as_ref(), expected);
        } else {
            assert_eq!(run.bytes().as_ptr() as usize, pointer);
        }
    }
}

#[tokio::test]
async fn multi_ref_commit_bounds_parallel_writes_and_preserves_every_ref() {
    let observer = Arc::new(ConcurrentWrites::default());
    let inner = ThrottledStore::new(
        InMemory::new(),
        ThrottleConfig {
            wait_put_per_call: Duration::from_millis(5),
            ..Default::default()
        },
    );
    let store = Store::new(Arc::new(inner)).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/multi-ref-commit-bound".to_owned());
    let prepared = prepared_refs(&router, 257).await;
    let transaction_id = prepared.transaction.id().unwrap();
    observer.maximum.store(0, Ordering::Relaxed);
    commit_multi_ref(
        &router,
        &transaction_id,
        &activation_id(&transaction_id),
        prepared.refs,
        None,
        None,
    )
    .await
    .unwrap();
    let maximum = observer.maximum.load(Ordering::Relaxed);
    assert!(
        maximum > 1,
        "multi-ref publication must overlap backend writes"
    );
    assert!(
        maximum <= 32,
        "publication exposed {maximum} simultaneous writes"
    );
    assert_eq!(observer.active.load(Ordering::Relaxed), 0);
    for edit in prepared.transaction.edits() {
        let head = read_ref_head(&router, prepared.base.record().root(), edit.ref_name())
            .await
            .unwrap();
        assert_eq!(head.visible.oid(), edit.new_oid());
    }
}

#[tokio::test]
async fn failed_multi_ref_commit_drains_writes_and_leaves_all_refs_old() {
    let observer = Arc::new(ConcurrentWrites::default());
    let inner = ThrottledStore::new(
        InMemory::new(),
        ThrottleConfig {
            wait_put_per_call: Duration::from_millis(5),
            ..Default::default()
        },
    );
    let store = Store::new(Arc::new(inner)).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/multi-ref-commit-failure".to_owned());
    let mut prepared = prepared_refs(&router, 257).await;
    let transaction_id = prepared.transaction.id().unwrap();
    let activation = activation_id(&transaction_id);
    // This conditional update cannot create the absent first ref. Other initial
    // writes remain in flight and must settle before rollback and return.
    prepared.refs[0].original.etag = Some(ETag {
        e_tag: Some("absent-original".to_owned()),
        version: None,
    });
    observer.maximum.store(0, Ordering::Relaxed);
    observer.total.store(0, Ordering::Relaxed);
    commit_multi_ref(
        &router,
        &transaction_id,
        &activation,
        prepared.refs,
        None,
        None,
    )
    .await
    .expect_err("a failed head must prevent atomic activation");
    assert_eq!(observer.active.load(Ordering::Relaxed), 0);
    assert!(observer.maximum.load(Ordering::Relaxed) > 1);
    assert!(observer.maximum.load(Ordering::Relaxed) <= 32);
    assert!(observer.total.load(Ordering::Relaxed) < 257);
    let (body, _) = router
        .store()
        .get_with_etag_bounded(
            &router.capsule_transaction_path(&activation),
            crab_metadata::capsule_protocol::MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
        )
        .await
        .unwrap();
    let record = crab_metadata::capsule_protocol::CapsuleTransactionRecord::decode(&body).unwrap();
    assert_eq!(
        record.status(),
        crab_metadata::capsule_protocol::CapsuleTransactionStatus::Aborted
    );
    assert!(matches!(
        router
            .store()
            .head(&router.capsule_committed_transaction_path(&activation))
            .await,
        Err(StorageError::NotFound { .. })
    ));
    for edit in prepared.transaction.edits() {
        let head = read_ref_head(&router, prepared.base.record().root(), edit.ref_name())
            .await
            .unwrap();
        assert_eq!(head.visible.oid(), None);
        assert_eq!(head.head.prepared_activation_id(), None);
    }
}

#[tokio::test]
async fn failed_activation_observation_leaves_all_refs_at_their_predecessors() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/activation-observer-failure".to_owned());
    let prepared = prepared_refs(&router, 2).await;
    let base = prepared.base.clone();
    let transaction = prepared.transaction.clone();
    let authority = PublicationAuthority {
        decide: Box::new(|_| Box::pin(std::future::ready(Ok(true)))),
        observe_activation: Some(Box::new(|frontier| {
            assert_eq!(frontier.heads().len(), 2);
            Box::pin(std::future::ready(Err(WriteError::Cancelled)))
        })),
    };
    assert!(matches!(
        publish_prepared_authorized(&router, prepared, Some(authority)).await,
        Err(WriteError::PublicationAuthority(error))
            if matches!(error.downcast_ref::<WriteError>(), Some(WriteError::Cancelled))
    ));
    for edit in transaction.edits() {
        let head = read_ref_head(&router, base.record().root(), edit.ref_name())
            .await
            .unwrap();
        assert_eq!(head.visible.oid(), edit.expected_old());
        assert_eq!(head.head.prepared_activation_id(), None);
    }
}

#[tokio::test]
async fn a_transaction_whose_plan_cannot_be_stored_is_never_decided() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/oversized-plan".to_owned());
    let mut prepared = prepared_refs(&router, 1).await;
    let edits = (0..9_000).map(|index| {
        let name = format!("refs/heads/{index}-{}", "x".repeat(1_000));
        CapsuleRefEdit::new(name, None, Some("2".repeat(40)), None)
    });
    let base = prepared.base.record().digest();
    prepared.transaction =
        CapsuleTransaction::for_plan(base, &"3".repeat(64), edits.collect()).unwrap();
    let decisions = Arc::new(AtomicUsize::new(0));
    let asked = Arc::clone(&decisions);
    let authority = PublicationAuthority {
        decide: Box::new(move |_| {
            asked.fetch_add(1, Ordering::Relaxed);
            Box::pin(std::future::ready(Ok(true)))
        }),
        observe_activation: None,
    };
    let refused = publish_prepared_authorized(&router, prepared, Some(authority)).await;
    assert!(matches!(
        refused,
        Err(WriteError::Metadata(
            crab_metadata::error::MetadataError::CapsulePlanSize { .. }
        ))
    ));
    assert_eq!(decisions.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn multi_ref_preparation_bounds_reads_and_preserves_exact_ref_order() {
    let observer = Arc::new(ConcurrentReads::default());
    let inner = ThrottledStore::new(
        InMemory::new(),
        ThrottleConfig {
            wait_get_per_call: Duration::from_millis(5),
            ..Default::default()
        },
    );
    let store = Store::new(Arc::new(inner)).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/multi-ref-bound".to_owned());
    initialize(&router, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let base = open_root(&router).await.unwrap();
    observer.maximum.store(0, Ordering::Relaxed);
    let edits = (0..257)
        .map(|index| {
            CapsuleRefEdit::new(
                format!("refs/heads/agent-{index:04}"),
                None,
                Some(format!("{:040x}", index + 2)),
                None,
            )
        })
        .collect::<Vec<_>>();
    let transaction = CapsuleTransaction::new(base.record().digest(), edits).unwrap();
    let capsule = super::tests::capsule(&transaction);
    let prepared = prepare_publication(&router, base, &transaction, capsule)
        .await
        .unwrap();
    let maximum = observer.maximum.load(Ordering::Relaxed);
    assert!(maximum > 1, "admission must retain parallel I/O");
    assert!(
        maximum <= 32,
        "admission exposed {maximum} simultaneous reads"
    );
    assert_eq!(prepared.refs.len(), 257);
    for (head, edit) in prepared.refs.iter().zip(transaction.edits()) {
        assert_eq!(head.original.head.ref_name(), edit.ref_name());
        assert_eq!(head.original.visible.oid(), None);
        assert_eq!(
            head.candidate.visible(&Default::default()).oid(),
            edit.new_oid()
        );
    }
}

async fn branch_moves(
    router: &StoreLayout<Store>,
    count: usize,
) -> Vec<PreparedCapsulePublication> {
    let initial = prepared_refs(router, count).await;
    let base = publish_prepared(router, initial).await.unwrap();
    let mut moves = Vec::new();
    for index in 0..count {
        let edit = CapsuleRefEdit::new(
            format!("refs/heads/agent-{index:04}"),
            Some(format!("{:040x}", index + 2)),
            Some(format!("{:040x}", index + 100)),
            None,
        );
        let transaction = CapsuleTransaction::for_plan_attempt(
            base.record().digest(),
            &format!("{:064x}", index + 1),
            vec![edit],
        )
        .unwrap();
        let capsule = super::tests::capsule(&transaction);
        moves.push(
            prepare_publication(router, base.clone(), &transaction, capsule)
                .await
                .unwrap(),
        );
    }
    moves
}

#[tokio::test]
async fn branch_group_writes_one_activation_and_marker_and_replays_after_commit() {
    let observer = Arc::new(ConcurrentWrites::default());
    let store = Store::new(Arc::new(InMemory::new())).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/group".to_owned());
    let moves = branch_moves(&router, 4).await;
    let descriptors = moves
        .iter()
        .map(|item| item.coordinated_publication().unwrap())
        .collect::<Vec<_>>();
    observer.total.store(0, Ordering::Relaxed);
    publish_authorized_group(&router, &Default::default(), moves)
        .await
        .unwrap();
    // One intent and one head per member, plus prepare, visibility CAS and marker.
    assert_eq!(
        observer.total.load(Ordering::Relaxed),
        2 * descriptors.len() + 3
    );
    repair_authorized_group(&router, &descriptors)
        .await
        .unwrap();
    let mut activations = std::collections::BTreeSet::new();
    for index in 1..=4 {
        let receipt = crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
            router.store(),
            &router,
            &format!("{index:064x}"),
        )
        .await
        .unwrap()
        .unwrap();
        activations.insert(receipt.committed_activation_id().to_owned());
    }
    assert_eq!(activations.len(), 1);
}

#[tokio::test]
async fn conflicting_group_head_aborts_every_member_and_repair_rebinds_the_plans() {
    let router = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "repositories/conflict".to_owned(),
    );
    let mut moves = branch_moves(&router, 3).await;
    let descriptors = moves
        .iter()
        .map(|item| item.coordinated_publication().unwrap())
        .collect::<Vec<_>>();
    let base = moves[0].base.clone();
    moves[0].refs[0].original.etag = Some(ETag {
        e_tag: Some("obsolete".to_owned()),
        version: None,
    });
    assert!(
        publish_authorized_group(&router, &Default::default(), moves)
            .await
            .is_err()
    );
    for index in 0..3 {
        let snapshot = read_ref_head(
            &router,
            base.record().root(),
            &format!("refs/heads/agent-{index:04}"),
        )
        .await
        .unwrap();
        assert_eq!(
            snapshot.visible.oid(),
            Some(format!("{:040x}", index + 2).as_str())
        );
    }
    repair_authorized_group(&router, &descriptors)
        .await
        .unwrap();
    repair_authorized_group(&router, &descriptors)
        .await
        .unwrap();
    let mut activations = std::collections::BTreeSet::new();
    for index in 1..=3 {
        let receipt = crab_metadata::capsule_protocol::read_capsule_plan_receipt(
            router.store(),
            &router,
            &format!("{index:064x}"),
        )
        .await
        .unwrap()
        .unwrap();
        assert_ne!(receipt.activation_id(), receipt.committed_activation_id());
        activations.insert(receipt.committed_activation_id().to_owned());
    }
    assert_eq!(activations.len(), 1);
}

#[tokio::test]
async fn single_branch_decision_preserves_replay_without_an_eager_terminal_receipt() {
    let observer = Arc::new(ConcurrentWrites::default());
    let store = Store::new(Arc::new(InMemory::new())).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/one".to_owned());
    let moves = branch_moves(&router, 1).await;
    let descriptor = moves[0].coordinated_publication().unwrap();
    let plan = format!("{:064x}", 1);
    observer.total.store(0, Ordering::Relaxed);
    publish_authorized_group(&router, &Default::default(), moves)
        .await
        .unwrap();
    assert_eq!(observer.total.load(Ordering::Relaxed), 5);
    assert!(matches!(
        router
            .store()
            .head(&router.capsule_plan_receipt_path(&plan))
            .await,
        Err(StorageError::NotFound { .. })
    ));
    let receipt =
        crab_metadata::capsule_protocol::read_capsule_plan_receipt(router.store(), &router, &plan)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(receipt.committed_activation_id(), descriptor.activation_id);
    let repaired = crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
        router.store(),
        &router,
        &plan,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        repaired.transaction().id().unwrap(),
        descriptor.transaction_id
    );
    router
        .store()
        .head(&router.capsule_plan_receipt_path(&plan))
        .await
        .unwrap();
}

#[tokio::test]
async fn managed_updates_preserve_linked_history_beyond_the_frontier_limit() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/background".to_owned());
    let initial = prepared_refs(&router, 1).await;
    let base = publish_prepared(&router, initial).await.unwrap();
    let limit = crab_metadata::capsule_protocol::MAX_CAPSULE_REF_FRONTIER;
    for i in 1..=limit {
        let edit = CapsuleRefEdit::new(
            "refs/heads/agent-0000",
            Some(format!("{:040x}", i + 1)),
            Some(format!("{:040x}", i + 2)),
            None,
        );
        let transaction = CapsuleTransaction::for_plan_attempt(
            base.record().digest(),
            &format!("{i:064x}"),
            vec![edit],
        )
        .unwrap();
        let prepared = prepare_group_member(
            &router,
            &Default::default(),
            base.clone(),
            &transaction,
            super::tests::capsule(&transaction),
        )
        .await
        .unwrap();
        let state = prepared.refs[0].candidate.visible(&Default::default());
        assert_eq!(state.linked_leaf_hint(), (i + 1) as u64);
        assert!(prepared.refs[0].candidate.encode().unwrap().len() <= 4096);
        publish_authorized_group(&router, &Default::default(), vec![prepared])
            .await
            .unwrap();
    }
    let head = read_ref_head(&router, base.record().root(), "refs/heads/agent-0000")
        .await
        .unwrap();
    let runs = head
        .visible
        .suffix(&router, "refs/heads/agent-0000", None)
        .await
        .unwrap();
    assert_eq!(runs.len(), limit + 1);
    assert_eq!(
        head.visible.oid(),
        Some(format!("{:040x}", limit + 2).as_str())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn decision_preparation_overlaps_intents_without_publishing_on_a_conflict() {
    let observer = Arc::new(ConcurrentWrites::default());
    let backend = ThrottledStore::new(
        InMemory::new(),
        ThrottleConfig {
            wait_put_per_call: Duration::from_millis(5),
            ..Default::default()
        },
    );
    let store = Store::new(Arc::new(backend)).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/intent-conflict".to_owned());
    let moves = branch_moves(&router, 2).await;
    let base = moves[0].base.clone();
    let path = router.capsule_plan_intent_path(moves[0].transaction.plan_id().unwrap());
    router
        .store()
        .put(&path, Bytes::from_static(b"conflict"))
        .await
        .unwrap();
    observer.maximum.store(0, Ordering::Relaxed);
    assert!(
        publish_authorized_group(&router, &Default::default(), moves)
            .await
            .is_err()
    );
    assert_eq!(observer.maximum.load(Ordering::Relaxed), 3);
    assert_eq!(observer.active.load(Ordering::Relaxed), 0);
    for index in 0..2 {
        let snapshot = read_ref_head(
            &router,
            base.record().root(),
            &format!("refs/heads/agent-{index:04}"),
        )
        .await
        .unwrap();
        assert_eq!(
            snapshot.visible.oid(),
            Some(format!("{:040x}", index + 2).as_str())
        );
    }
}

#[tokio::test]
async fn confirmed_group_reuses_only_terminal_evidence_and_rereads_the_branch() {
    let count = Arc::new(AtomicUsize::new(0));
    let reads = count.clone();
    let store =
        Store::new(Arc::new(InMemory::new())).with_read_request_observer(Arc::new(move |_| {
            reads.fetch_add(1, Ordering::Relaxed);
        }));
    let router = StoreLayout::new(store, "repositories/confirmed".to_owned());
    let moves = branch_moves(&router, 2).await;
    let recent = CommittedActivations::default();
    let base = publish_authorized_group(&router, &recent, moves)
        .await
        .unwrap();
    let edit = CapsuleRefEdit::new(
        "refs/heads/agent-0000",
        Some(format!("{:040x}", 100)),
        Some(format!("{:040x}", 200)),
        None,
    );
    let prepare = async |selection: &CommittedActivations| {
        let transaction = CapsuleTransaction::for_plan_attempt(
            base.record().digest(),
            &"f".repeat(64),
            vec![edit.clone()],
        )
        .unwrap();
        count.store(0, Ordering::Relaxed);
        let prepared = prepare_group_member(
            &router,
            selection,
            base.clone(),
            &transaction,
            super::tests::capsule(&transaction),
        )
        .await
        .unwrap();
        assert!(prepared.refs[0].original.etag.is_some());
        count.load(Ordering::Relaxed)
    };
    // InMemory lacks a provider checksum. Count the immutable leaf readback
    // as well as the branch GET and both cold transaction evidence reads.
    let leaf_readback = 1;
    assert_eq!(prepare(&recent).await, leaf_readback + 1);
    assert_eq!(
        prepare(&CommittedActivations::default()).await,
        leaf_readback + 3
    );
    recent.select(&router, vec![]);
    assert_eq!(prepare(&recent).await, leaf_readback + 3);
}
