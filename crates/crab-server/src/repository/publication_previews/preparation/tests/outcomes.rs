use super::*;
use crab_metadata::capsule_protocol::{
    self, CapsuleRefEdit, CapsuleTransaction, CapsuleTransactionRecord,
};

#[tokio::test]
async fn recovery_artifacts_are_inventoried_and_unknown_suffixes_refuse_certification() {
    let f = Fixture::new();
    let plan = "a".repeat(64);
    for suffix in [
        "recovery/pack".to_owned(),
        format!("recovery/xorbs/{}", "b".repeat(64)),
        format!("recovery/shards/{}", "c".repeat(64)),
        format!("recovery/lfs/{}", "d".repeat(64)),
    ] {
        f.store
            .create_strict(
                &f.layout.repo_path(&format!("v2/plans/{plan}/{suffix}")),
                Bytes::from_static(b"retained immutable recovery input"),
            )
            .await
            .unwrap();
    }
    let page = inspect(&f.store, &f.layout, f.repository, None, &f.cancel)
        .await
        .unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].outcome, Outcome::Unattempted);
    let invalid = f
        .layout
        .repo_path(&format!("v2/plans/{plan}/recovery/lfs/invalid"));
    f.store
        .create_strict(&invalid, Bytes::from_static(b"unrecognized retained input"))
        .await
        .unwrap();
    let original = f.store.get_with_etag(&invalid).await.unwrap();
    assert!(
        initialize_unpublished(&f.store, &f.layout, f.repository, &f.cancel)
            .await
            .is_err()
    );
    assert!(
        status(&f.store, &f.layout, f.repository)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(f.store.get_with_etag(&invalid).await.unwrap(), original);
}

#[tokio::test]
async fn a_changed_second_pass_cannot_certify_the_captured_source() {
    let f = Fixture::new();
    let captured = f.advance(f.request(0, Action::Advance)).await.unwrap();
    let checkpoint = f.store.get_with_etag(&path(&f.layout)).await.unwrap();
    f.store
        .create_strict(
            &f.layout
                .repo_path(&format!("v2/plans/{}/recovery/pack", "a".repeat(64))),
            Bytes::from_static(b"a writer changed the captured plan namespace"),
        )
        .await
        .unwrap();
    assert!(matches!(
        f.advance(f.request(captured.revision, Action::Advance))
            .await,
        Err(Error::Changed)
    ));
    assert!(
        require_ready(&f.store, &f.layout, f.repository)
            .await
            .is_err()
    );
    assert_eq!(
        f.store.get_with_etag(&path(&f.layout)).await.unwrap(),
        checkpoint
    );
}

#[tokio::test]
async fn inspecting_committed_intents_does_not_repair_markers_or_terminal_receipts() {
    let f = Fixture::new();
    let plan = "a".repeat(64);
    let activation = "b".repeat(64);
    let transaction = CapsuleTransaction::for_plan(
        &"c".repeat(64),
        &plan,
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("d".repeat(40)),
            None,
        )],
    )
    .unwrap();
    capsule_protocol::prepare_capsule_plan(&f.store, &f.layout, &transaction, &activation)
        .await
        .unwrap();
    let coordinator =
        CapsuleTransactionRecord::preparing(activation.clone(), transaction.id().unwrap())
            .unwrap()
            .commit()
            .unwrap();
    let coordinator_path = f.layout.capsule_transaction_path(&activation);
    f.store
        .create_strict(&coordinator_path, coordinator.encode().unwrap())
        .await
        .unwrap();
    let intent_path = f.layout.capsule_plan_intent_path(&plan);
    let intent = f.store.get_with_etag(&intent_path).await.unwrap();
    let original = f.store.get_with_etag(&coordinator_path).await.unwrap();
    let frame = inspect(&f.store, &f.layout, f.repository, None, &f.cancel)
        .await
        .unwrap();
    assert_eq!(frame.entries.len(), 1);
    assert_eq!(frame.entries[0].outcome, Outcome::Committed);
    assert!(matches!(
        f.store
            .get_with_etag(&f.layout.capsule_plan_receipt_path(&plan))
            .await,
        Err(StorageError::NotFound { .. })
    ));
    assert!(matches!(
        f.store
            .get_with_etag(&f.layout.capsule_committed_transaction_path(&activation))
            .await,
        Err(StorageError::NotFound { .. })
    ));
    assert_eq!(f.store.get_with_etag(&intent_path).await.unwrap(), intent);
    assert_eq!(
        f.store.get_with_etag(&coordinator_path).await.unwrap(),
        original
    );
}

async fn attempted(
    f: &Fixture,
    plan: &str,
    activation: &str,
) -> capsule_protocol::CapsulePlanReceipt {
    let transaction = CapsuleTransaction::for_plan(
        &"c".repeat(64),
        plan,
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("d".repeat(40)),
            None,
        )],
    )
    .unwrap();
    capsule_protocol::prepare_capsule_plan(&f.store, &f.layout, &transaction, activation)
        .await
        .unwrap()
}

#[tokio::test]
async fn unpublished_import_initialization_covers_every_plan_across_both_passes() {
    let f = Fixture::new();
    let total = BATCH + 1;
    for index in 1..=total {
        let plan = format!("{index:064x}");
        let activation = format!("{:064x}", index + 100);
        let intent = attempted(&f, &plan, &activation).await;
        let record = CapsuleTransactionRecord::preparing(
            activation.clone(),
            intent.transaction().id().unwrap(),
        )
        .unwrap()
        .commit()
        .unwrap();
        f.store
            .create_strict(
                &f.layout.capsule_transaction_path(&activation),
                record.encode().unwrap(),
            )
            .await
            .unwrap();
    }
    let first = inspect(&f.store, &f.layout, f.repository, None, &f.cancel)
        .await
        .unwrap();
    assert_eq!(first.entries.len(), BATCH);
    let last = inspect(
        &f.store,
        &f.layout,
        f.repository,
        first.next.as_deref(),
        &f.cancel,
    )
    .await
    .unwrap();
    assert_eq!(last.entries.len(), 1);
    assert!(last.next.is_none());
    initialize_unpublished(&f.store, &f.layout, f.repository, &f.cancel)
        .await
        .unwrap();
    let complete = status(&f.store, &f.layout, f.repository)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(complete.phase,Phase::Complete { records,.. } if records==total as u64));
    assert_eq!(complete.revision, 4);
    assert!(matches!(
        f.store
            .get_with_etag(&f.layout.capsule_plan_receipt_path(&format!("{:064x}", 1)))
            .await,
        Err(StorageError::NotFound { .. })
    ));
}

#[tokio::test]
async fn missing_or_preparing_coordinators_block_initialization_until_exact_abort_is_proven() {
    let f = Fixture::new();
    let plan = "a".repeat(64);
    let activation = "b".repeat(64);
    let intent = attempted(&f, &plan, &activation).await;
    let original = f
        .store
        .get_with_etag(&f.layout.capsule_plan_intent_path(&plan))
        .await
        .unwrap();
    assert!(
        initialize_unpublished(&f.store, &f.layout, f.repository, &f.cancel)
            .await
            .is_err()
    );
    assert!(
        status(&f.store, &f.layout, f.repository)
            .await
            .unwrap()
            .is_none()
    );
    let preparing =
        CapsuleTransactionRecord::preparing(activation.clone(), intent.transaction().id().unwrap())
            .unwrap();
    let coordinator_path = f.layout.capsule_transaction_path(&activation);
    f.store
        .create_strict(&coordinator_path, preparing.encode().unwrap())
        .await
        .unwrap();
    assert!(
        initialize_unpublished(&f.store, &f.layout, f.repository, &f.cancel)
            .await
            .is_err()
    );
    assert!(
        status(&f.store, &f.layout, f.repository)
            .await
            .unwrap()
            .is_none()
    );
    let (_, etag) = f.store.get_with_etag(&coordinator_path).await.unwrap();
    f.store
        .update(
            &coordinator_path,
            preparing.abort().unwrap().encode().unwrap(),
            etag,
        )
        .await
        .unwrap();
    let frame = inspect(&f.store, &f.layout, f.repository, None, &f.cancel)
        .await
        .unwrap();
    assert_eq!(frame.entries[0].outcome, Outcome::Aborted);
    initialize_unpublished(&f.store, &f.layout, f.repository, &f.cancel)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .get_with_etag(&f.layout.capsule_plan_intent_path(&plan))
            .await
            .unwrap(),
        original
    );
}

#[tokio::test]
async fn repaired_commit_diagnostics_name_the_actual_committed_activation() {
    let f = Fixture::new();
    let plan = "a".repeat(64);
    let intent = attempted(&f, &plan, &"b".repeat(64)).await;
    let repaired = "e".repeat(64);
    let record =
        CapsuleTransactionRecord::preparing(repaired.clone(), intent.transaction().id().unwrap())
            .unwrap()
            .commit()
            .unwrap();
    f.store
        .create_strict(
            &f.layout.capsule_transaction_path(&repaired),
            record.encode().unwrap(),
        )
        .await
        .unwrap();
    capsule_protocol::publish_capsule_plan_repair_receipt(&f.store, &f.layout, &intent, &repaired)
        .await
        .unwrap();
    let terminal = f
        .store
        .get_with_etag(&f.layout.capsule_plan_receipt_path(&plan))
        .await
        .unwrap();
    let frame = inspect(&f.store, &f.layout, f.repository, None, &f.cancel)
        .await
        .unwrap();
    assert_eq!(
        frame.entries[0].activation.as_deref(),
        Some(repaired.as_str())
    );
    assert_eq!(frame.entries[0].outcome, Outcome::Committed);
    assert_eq!(
        f.store
            .get_with_etag(&f.layout.capsule_plan_receipt_path(&plan))
            .await
            .unwrap(),
        terminal
    );
}

#[tokio::test]
async fn terminal_evidence_must_match_both_original_activation_and_transaction() {
    for change_activation in [false, true] {
        let f = Fixture::new();
        let plan = "a".repeat(64);
        let activation = "b".repeat(64);
        let intent = attempted(&f, &plan, &activation).await;
        let mut value = serde_json::to_value(&intent).unwrap();
        if change_activation {
            value["activation_id"] = serde_json::json!("e".repeat(64));
        } else {
            let other = CapsuleTransaction::for_plan(
                &"c".repeat(64),
                &plan,
                vec![CapsuleRefEdit::new(
                    "refs/heads/another",
                    None,
                    Some("d".repeat(40)),
                    None,
                )],
            )
            .unwrap();
            value["transaction"] = serde_json::to_value(other).unwrap();
        }
        let conflicting: capsule_protocol::CapsulePlanReceipt =
            serde_json::from_value(value).unwrap();
        let committed = CapsuleTransactionRecord::preparing(
            conflicting.activation_id().to_owned(),
            conflicting.transaction().id().unwrap(),
        )
        .unwrap()
        .commit()
        .unwrap();
        f.store
            .create_strict(
                &f.layout.capsule_transaction_path(committed.activation_id()),
                committed.encode().unwrap(),
            )
            .await
            .unwrap();
        capsule_protocol::publish_capsule_plan_receipt(&f.store, &f.layout, &conflicting)
            .await
            .unwrap();
        let before = f
            .store
            .get_with_etag(&f.layout.capsule_plan_receipt_path(&plan))
            .await
            .unwrap();
        assert!(
            inspect(&f.store, &f.layout, f.repository, None, &f.cancel)
                .await
                .is_err()
        );
        assert!(
            initialize_unpublished(&f.store, &f.layout, f.repository, &f.cancel)
                .await
                .is_err()
        );
        assert!(
            status(&f.store, &f.layout, f.repository)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            f.store
                .get_with_etag(&f.layout.capsule_plan_receipt_path(&plan))
                .await
                .unwrap(),
            before
        );
    }
}
