use super::*;
use std::sync::Arc;

async fn fixture() -> (Store, StoreLayout<Store>, CapsulePlanReceipt) {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = StoreLayout::new(store.clone(), "repository".to_owned());
    let transaction = CapsuleTransaction::for_plan(
        &"a".repeat(64),
        &"b".repeat(64),
        vec![super::super::CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("1".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let intent = prepare_capsule_plan(&store, &layout, &transaction, &"c".repeat(64))
        .await
        .unwrap();
    (store, layout, intent)
}

#[tokio::test]
async fn a_plan_of_a_thousand_long_refs_can_be_read_again() {
    let (store, layout, _) = fixture().await;
    let plan = "d".repeat(64);
    let edits = (0..1_024).map(|index| {
        super::super::CapsuleRefEdit::new(
            format!("refs/heads/{index}-{}", "x".repeat(900)),
            Some("1".repeat(40)),
            Some("2".repeat(40)),
            None,
        )
    });
    let transaction =
        CapsuleTransaction::for_plan(&"a".repeat(64), &plan, edits.collect()).unwrap();
    let intent = prepare_capsule_plan(&store, &layout, &transaction, &"c".repeat(64))
        .await
        .unwrap();
    let read = read_capsule_plan_intent(&store, &layout, &plan).await;
    assert_eq!(read.unwrap(), Some(intent));
}

#[tokio::test]
async fn oversized_intent_is_rejected_before_it_becomes_durable() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = StoreLayout::new(store.clone(), "repository".to_owned());
    let transaction = CapsuleTransaction::for_plan(
        &"a".repeat(64),
        &"b".repeat(64),
        (0..9_000)
            .map(|index| {
                super::super::CapsuleRefEdit::new(
                    format!("refs/tags/{index}-{}", "x".repeat(1_000)),
                    None,
                    Some("1".repeat(40)),
                    None,
                )
            })
            .collect(),
    )
    .unwrap();
    let result = prepare_capsule_plan(&store, &layout, &transaction, &"c".repeat(64)).await;
    assert!(
        matches!(result, Err(MetadataError::CapsulePlanSize { .. }))
            && store
                .list_prefix(&object_store::path::Path::from("repository"))
                .await
                .unwrap()
                .is_empty()
    );
}

#[tokio::test]
async fn read_only_recovery_proves_commitment_without_repairing_objects() {
    for immutable in [false, true] {
        for terminal in [0, 1, 2] {
            let (store, layout, intent) = fixture().await;
            let mut expected = intent.clone();
            if terminal == 2 {
                expected.committed_activation_id = Some("d".repeat(64));
            }
            let record = CapsuleTransactionRecord::preparing(
                expected.committed_activation_id().to_owned(),
                intent.transaction().id().unwrap(),
            )
            .unwrap()
            .commit()
            .unwrap();
            let path = if immutable {
                layout.capsule_committed_transaction_path(record.activation_id())
            } else {
                layout.capsule_transaction_path(record.activation_id())
            };
            store
                .put_overwrite(&path, record.encode().unwrap())
                .await
                .unwrap();
            if terminal != 0 {
                write_exact(
                    &store,
                    &layout.capsule_plan_receipt_path(intent.plan_id()),
                    &expected,
                )
                .await
                .unwrap();
            }
            let before = store.list_prefix(&layout.repo_path("")).await.unwrap();
            let recovered = read_capsule_plan_receipt(&store, &layout, intent.plan_id())
                .await
                .unwrap();
            let after = store.list_prefix(&layout.repo_path("")).await.unwrap();
            assert_eq!(
                (recovered, after),
                (Some(expected), before),
                "immutable={immutable}, terminal={terminal}"
            );
        }
    }
}

#[tokio::test]
async fn uncommitted_plans_remain_indeterminate_without_writes() {
    for status in [
        None,
        Some(CapsuleTransactionStatus::Preparing),
        Some(CapsuleTransactionStatus::Aborted),
    ] {
        let (store, layout, intent) = fixture().await;
        if let Some(status) = status {
            let mut record = CapsuleTransactionRecord::preparing(
                intent.activation_id().to_owned(),
                intent.transaction().id().unwrap(),
            )
            .unwrap();
            if status == CapsuleTransactionStatus::Aborted {
                record = record.abort().unwrap();
            }
            store
                .put_overwrite(
                    &layout.capsule_transaction_path(record.activation_id()),
                    record.encode().unwrap(),
                )
                .await
                .unwrap();
        }
        let before = store.list_prefix(&layout.repo_path("")).await.unwrap();
        let recovered = read_capsule_plan_receipt(&store, &layout, intent.plan_id())
            .await
            .unwrap();
        let after = store.list_prefix(&layout.repo_path("")).await.unwrap();
        assert_eq!((recovered, after), (None, before), "{status:?}");
    }
}

#[tokio::test]
async fn receipt_resolution_writes_only_missing_commit_evidence() {
    for immutable in [true, false] {
        let (store, layout, intent) = fixture().await;
        let record = CapsuleTransactionRecord::preparing(
            intent.activation_id().to_owned(),
            intent.transaction().id().unwrap(),
        )
        .unwrap()
        .commit()
        .unwrap();
        let path = if immutable {
            layout.capsule_committed_transaction_path(record.activation_id())
        } else {
            layout.capsule_transaction_path(record.activation_id())
        };
        store
            .put_overwrite(&path, record.encode().unwrap())
            .await
            .unwrap();
        let counter = Arc::new(crab_storage::test_support::CountingObjectStore::new(
            store.inner().clone(),
        ));
        let metered = Store::new(counter.clone());
        for terminal in [false, true] {
            counter.reset();
            let receipt = resolve_capsule_plan_receipt(&metered, &layout, intent.plan_id())
                .await
                .unwrap();
            assert_eq!(receipt.as_ref(), Some(&intent));
            // A terminal hit reads just the receipt and marker. A missing
            // marker needs a verified repair before the terminal PUT.
            let expected = match (terminal, immutable) {
                (true, _) => (2, 0),
                (false, true) => (4, 1),
                (false, false) => (7, 2),
            };
            assert_eq!((counter.request_count(), counter.put_requests()), expected);
        }
    }
}

#[tokio::test]
async fn copied_evidence_requires_the_original_identity_and_a_local_commit_record() {
    let (store, source, intent) = fixture().await;
    let moved = StoreLayout::new(store.clone(), "moved".to_owned());
    let plan = intent.plan_id();
    let record = CapsuleTransactionRecord::preparing(
        intent.activation_id().to_owned(),
        intent.transaction().id().unwrap(),
    )
    .unwrap()
    .commit()
    .unwrap();
    let marker = source.capsule_committed_transaction_path(record.activation_id());
    store
        .put_overwrite(&marker, record.encode().unwrap())
        .await
        .unwrap();
    let counter = Arc::new(crab_storage::test_support::CountingObjectStore::new(
        store.inner().clone(),
    ));
    let metered = Store::new(counter.clone());
    let proof = || read_copied_capsule_plan_receipt(&metered, &moved, plan, source.repo_prefix());
    store
        .copy(
            &source.capsule_plan_intent_path(plan),
            &moved.capsule_plan_intent_path(plan),
        )
        .await
        .unwrap();
    assert_eq!(proof().await.unwrap(), None);
    store
        .copy(
            &marker,
            &moved.capsule_committed_transaction_path(record.activation_id()),
        )
        .await
        .unwrap();
    for terminal in [false, true] {
        if terminal {
            write_exact(&store, &moved.capsule_plan_receipt_path(plan), &intent)
                .await
                .unwrap();
        }
        assert!(
            read_capsule_plan_receipt(&store, &moved, plan)
                .await
                .is_err()
        );
        assert!(
            read_copied_capsule_plan_receipt(&store, &moved, plan, "other")
                .await
                .is_err()
        );
        counter.reset();
        assert_eq!(proof().await.unwrap().as_ref(), Some(&intent));
        assert_eq!(counter.request_count(), if terminal { 2 } else { 3 });
        assert_eq!(counter.put_requests(), 0);
    }
}
