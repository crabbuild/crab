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
async fn oversized_intent_is_rejected_before_it_becomes_durable() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = StoreLayout::new(store.clone(), "repository".to_owned());
    let transaction = CapsuleTransaction::for_plan(
        &"a".repeat(64),
        &"b".repeat(64),
        (0..600)
            .map(|index| {
                super::super::CapsuleRefEdit::new(
                    format!("refs/tags/{index}-{}", "x".repeat(128)),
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
