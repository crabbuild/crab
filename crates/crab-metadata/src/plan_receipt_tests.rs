use std::collections::BTreeMap;
use std::sync::Arc;

use object_store::memory::InMemory;

use super::*;
use crate::ref_journal::{RefJournalEdit, commit_ref_transaction, commit_ref_transaction_for_plan};

fn fixture(prefix: &str) -> (Store, StoreLayout<Store>) {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), prefix.to_owned());
    (store, router)
}

fn edit(ref_name: &str, old_oid: Option<String>, value: char) -> RefJournalEdit {
    RefJournalEdit {
        ref_name: ref_name.to_owned(),
        old_oid,
        new_oid: Some(value.to_string().repeat(40)),
        peeled_oid: None,
        lock_holder: None,
        visibility_evidence_hash: Some(value.to_string().repeat(64)),
    }
}

#[test]
fn version_one_plan_evidence_preserves_serialized_fields() {
    for commit in [
        serde_json::json!({
            "kind": "ref_journal",
            "transaction_id": "a".repeat(64),
            "dependency_digest": "b".repeat(64),
        }),
        serde_json::json!({
            "kind": "manifest",
            "base_generation": 1,
            "base_digest": "a".repeat(64),
            "generation": 2,
            "digest": "b".repeat(64),
        }),
    ] {
        let body = serde_json::json!({
            "version": 1,
            "repo_prefix": "repository",
            "plan_id": "c".repeat(64),
            "attempt": 1,
            "commit": commit,
        });
        let receipt: PlanReceipt = serde_json::from_value(body.clone()).unwrap();
        let intent: PlanIntent = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(
            (
                serde_json::to_value(receipt).unwrap(),
                serde_json::to_value(intent).unwrap()
            ),
            (body.clone(), body),
        );
    }
}

fn receipt_transaction(receipt: &PlanReceipt) -> &str {
    match &receipt.commit {
        PlanCommit::RefJournal { transaction_id, .. } => transaction_id,
        PlanCommit::Manifest { .. } => panic!("expected ref-journal receipt"),
    }
}

async fn transaction(
    store: &Store,
    router: &StoreLayout<Store>,
    ref_name: &str,
    value: char,
) -> (
    RefJournalTransaction,
    Vec<crate::ref_journal::RefJournalHeadSnapshot>,
) {
    let head = read_ref_head(store, router, ref_name).await.unwrap();
    let old_oid = head.visible_transaction.as_ref().map(|_| {
        if value == 'b' {
            "a".repeat(40)
        } else {
            "b".repeat(40)
        }
    });
    let parents = BTreeMap::from([(ref_name.to_owned(), head.visible_transaction.clone())]);
    let transaction = RefJournalTransaction::new(
        parents,
        vec![edit(ref_name, old_oid, value)],
        None,
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    (transaction, vec![head])
}

#[tokio::test]
async fn unresolved_intent_blocks_execution_without_a_receipt() {
    let (store, router) = fixture("receipt/unresolved-admission");
    let plan_id = "e".repeat(64);
    ensure_plan_unattempted(&store, &router, &plan_id)
        .await
        .unwrap();
    let (transaction, _) = transaction(&store, &router, "refs/heads/main", 'a').await;
    prepare_ref_journal_plan_intent(&store, &router, &plan_id, &transaction)
        .await
        .unwrap();
    assert!(matches!(
        ensure_plan_unattempted(&store, &router, &plan_id).await,
        Err(MetadataError::PlanAlreadyAttempted { .. })
    ));
}

#[tokio::test]
async fn committed_plan_publishes_a_resolvable_terminal_receipt() {
    let (store, router) = fixture("receipt/commit");
    let plan_id = "1".repeat(64);
    let (transaction, heads) = transaction(&store, &router, "refs/heads/main", 'a').await;
    let committed =
        commit_ref_transaction_for_plan(&store, &router, &transaction, &heads, &plan_id, || false)
            .await
            .unwrap();

    let receipt = resolve_plan_receipt(&store, &router, &plan_id)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(receipt_transaction(&receipt), committed.transaction_id);
    assert_eq!(receipt.attempt, 1);
    assert!(matches!(
        ensure_plan_unattempted(&store, &router, &plan_id).await,
        Err(MetadataError::PlanAlreadyAttempted { .. })
    ));
}

#[tokio::test]
async fn missing_receipt_recovers_through_a_compacted_successor_chain() {
    let (store, router) = fixture("receipt/successor");
    let plan_id = "2".repeat(64);
    let ref_name = "refs/heads/main";
    let (first, heads) = transaction(&store, &router, ref_name, 'a').await;
    let committed =
        commit_ref_transaction_for_plan(&store, &router, &first, &heads, &plan_id, || false)
            .await
            .unwrap();
    store
        .delete(&router.ref_journal_plan_receipt_path(&plan_id))
        .await
        .unwrap();
    store
        .delete(&router.ref_journal_active_path(&committed.transaction_id))
        .await
        .unwrap();

    let (successor, heads) = transaction(&store, &router, ref_name, 'b').await;
    let successor = commit_ref_transaction(&store, &router, &successor, &heads, || false)
        .await
        .unwrap();
    store
        .delete(&router.ref_journal_active_path(&successor.transaction_id))
        .await
        .unwrap();

    let receipt = resolve_plan_receipt(&store, &router, &plan_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt_transaction(&receipt), committed.transaction_id);
}

#[tokio::test]
async fn uncommitted_intent_allows_one_ordered_retry() {
    let (store, router) = fixture("receipt/retry");
    let plan_id = "3".repeat(64);
    let (abandoned, _) = transaction(&store, &router, "refs/heads/main", 'a').await;
    let abandoned_id = abandoned.id().unwrap();
    store
        .put_exact(
            &router.ref_journal_transaction_path(&abandoned_id),
            Bytes::from(serde_json::to_vec(&abandoned).unwrap()),
        )
        .await
        .unwrap();
    let intent = prepare_ref_journal_plan_intent(&store, &router, &plan_id, &abandoned)
        .await
        .unwrap();
    assert_eq!(intent.attempt, 1);
    assert!(
        resolve_plan_receipt(&store, &router, &plan_id)
            .await
            .unwrap()
            .is_none()
    );

    let (mut retry, heads) = transaction(&store, &router, "refs/heads/main", 'a').await;
    retry.edits[0].visibility_evidence_hash = Some("b".repeat(64));
    commit_ref_transaction_for_plan(&store, &router, &retry, &heads, &plan_id, || false)
        .await
        .unwrap();
    let receipt = resolve_plan_receipt(&store, &router, &plan_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.attempt, 2);
}

#[tokio::test]
async fn identical_retry_reuses_the_uncommitted_intent() {
    let (store, router) = fixture("receipt/identical-retry");
    let plan_id = "e".repeat(64);
    let (transaction, heads) = transaction(&store, &router, "refs/heads/main", 'a').await;
    let transaction_id = transaction.id().unwrap();
    store
        .put_exact(
            &router.ref_journal_transaction_path(&transaction_id),
            Bytes::from(serde_json::to_vec(&transaction).unwrap()),
        )
        .await
        .unwrap();
    let first = prepare_ref_journal_plan_intent(&store, &router, &plan_id, &transaction)
        .await
        .unwrap();

    commit_ref_transaction_for_plan(&store, &router, &transaction, &heads, &plan_id, || false)
        .await
        .unwrap();
    store
        .delete(&router.ref_journal_plan_receipt_path(&plan_id))
        .await
        .unwrap();
    let receipt = resolve_plan_receipt(&store, &router, &plan_id)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(first.attempt, 1);
    assert_eq!(receipt.attempt, 1);
    assert_eq!(receipt_transaction(&receipt), transaction_id);
}

#[tokio::test]
async fn another_plan_with_the_same_ref_value_cannot_inherit_the_receipt() {
    let (store, router) = fixture("receipt/isolation");
    let committed_plan = "4".repeat(64);
    let other_plan = "5".repeat(64);
    let (transaction, heads) = transaction(&store, &router, "refs/heads/main", 'a').await;
    commit_ref_transaction_for_plan(
        &store,
        &router,
        &transaction,
        &heads,
        &committed_plan,
        || false,
    )
    .await
    .unwrap();

    for read_only in [true, false] {
        let result = if read_only {
            read_plan_receipt(&store, &router, &other_plan).await
        } else {
            resolve_plan_receipt(&store, &router, &other_plan).await
        };
        assert!(result.unwrap().is_none());
    }
}

#[tokio::test]
async fn copied_receipt_is_rejected_by_the_requested_plan_binding() {
    let (store, router) = fixture("receipt/plan-binding");
    let committed_plan = "4".repeat(64);
    let requested_plan = "5".repeat(64);
    let (transaction, heads) = transaction(&store, &router, "refs/heads/main", 'a').await;
    commit_ref_transaction_for_plan(
        &store,
        &router,
        &transaction,
        &heads,
        &committed_plan,
        || false,
    )
    .await
    .unwrap();
    let (body, _) = store
        .get_with_etag(&router.ref_journal_plan_receipt_path(&committed_plan))
        .await
        .unwrap();
    store
        .put_exact(&router.ref_journal_plan_receipt_path(&requested_plan), body)
        .await
        .unwrap();

    for read_only in [true, false] {
        let result = if read_only {
            read_plan_receipt(&store, &router, &requested_plan).await
        } else {
            resolve_plan_receipt(&store, &router, &requested_plan).await
        };
        assert!(matches!(result, Err(MetadataError::CorruptObject { .. })));
    }
}

#[tokio::test]
async fn copied_receipt_is_rejected_by_the_repository_binding() {
    let (store, source) = fixture("receipt/source");
    let target = StoreLayout::new(store.clone(), "receipt/target".to_owned());
    let plan_id = "6".repeat(64);
    let (transaction, heads) = transaction(&store, &source, "refs/heads/main", 'a').await;
    commit_ref_transaction_for_plan(&store, &source, &transaction, &heads, &plan_id, || false)
        .await
        .unwrap();

    for (source_path, target_path) in [
        (
            source.ref_journal_plan_intent_path(&plan_id, 1),
            target.ref_journal_plan_intent_path(&plan_id, 1),
        ),
        (
            source.ref_journal_plan_receipt_path(&plan_id),
            target.ref_journal_plan_receipt_path(&plan_id),
        ),
    ] {
        let (bytes, _) = store.get_with_etag(&source_path).await.unwrap();
        store.put_exact(&target_path, bytes).await.unwrap();
    }

    let error = resolve_plan_receipt(&store, &target, &plan_id)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("repository mismatch"));
}

#[tokio::test]
async fn corrupt_terminal_receipt_fails_closed() {
    let (store, router) = fixture("receipt/corrupt");
    let plan_id = "c".repeat(64);
    store
        .put_exact(
            &router.ref_journal_plan_receipt_path(&plan_id),
            Bytes::from_static(b"{}"),
        )
        .await
        .unwrap();
    let (transaction, heads) = transaction(&store, &router, "refs/heads/main", 'a').await;
    commit_ref_transaction_for_plan(&store, &router, &transaction, &heads, &plan_id, || false)
        .await
        .unwrap();

    let error = resolve_plan_receipt(&store, &router, &plan_id)
        .await
        .unwrap_err();

    assert!(matches!(error, MetadataError::CorruptObject { .. }));
}

#[tokio::test]
async fn committed_intent_without_a_receipt_blocks_a_second_transaction() {
    let (store, router) = fixture("receipt/committed-retry");
    let plan_id = "7".repeat(64);
    let (committed, heads) = transaction(&store, &router, "refs/heads/main", 'a').await;
    commit_ref_transaction_for_plan(&store, &router, &committed, &heads, &plan_id, || false)
        .await
        .unwrap();
    store
        .delete(&router.ref_journal_plan_receipt_path(&plan_id))
        .await
        .unwrap();
    let (duplicate, _) = transaction(&store, &router, "refs/heads/main", 'b').await;

    let error = prepare_ref_journal_plan_intent(&store, &router, &plan_id, &duplicate)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        MetadataError::Storage {
            source: StorageError::StateConflict { .. }
        }
    ));
}

#[tokio::test]
async fn exhausted_uncommitted_attempts_fail_as_a_state_conflict() {
    let (store, router) = fixture("receipt/exhausted");
    let plan_id = "8".repeat(64);
    for value in ['a', 'b', 'c'] {
        let (candidate, _) = transaction(&store, &router, "refs/heads/main", value).await;
        let candidate_id = candidate.id().unwrap();
        store
            .put_exact(
                &router.ref_journal_transaction_path(&candidate_id),
                Bytes::from(serde_json::to_vec(&candidate).unwrap()),
            )
            .await
            .unwrap();
        prepare_ref_journal_plan_intent(&store, &router, &plan_id, &candidate)
            .await
            .unwrap();
    }
    let (candidate, _) = transaction(&store, &router, "refs/heads/main", 'd').await;
    let candidate_id = candidate.id().unwrap();
    store
        .put_exact(
            &router.ref_journal_transaction_path(&candidate_id),
            Bytes::from(serde_json::to_vec(&candidate).unwrap()),
        )
        .await
        .unwrap();

    let error = prepare_ref_journal_plan_intent(&store, &router, &plan_id, &candidate)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        MetadataError::Storage {
            source: StorageError::StateConflict { .. }
        }
    ));
}

#[tokio::test]
async fn managed_manifest_retry_reuses_intent_and_recovers_receipt() {
    let (store, router) = fixture("receipt/managed");
    let plan_id = "9".repeat(64);
    let base = Manifest::default_for_repo("refs/heads/main");
    crate::manifest_store::create_manifest(&store, &router, &base)
        .await
        .unwrap();
    let (_, etag) = read_manifest(&store, &router).await.unwrap();
    let mut candidate = base.clone();
    candidate.generation += 1;
    candidate
        .refs
        .insert("refs/heads/main".to_owned(), "a".repeat(40));
    candidate.seal_git_validation();
    prepare_plan_intent(
        &store,
        &router,
        &plan_id,
        PlanCommit::Manifest {
            base_generation: base.generation,
            base_digest: manifest_digest(&base).unwrap(),
            generation: candidate.generation,
            digest: manifest_digest(&candidate).unwrap(),
        },
    )
    .await
    .unwrap();

    commit_manifest_for_plan(&store, &router, &candidate, &etag, &plan_id)
        .await
        .unwrap();
    store
        .delete(&router.ref_journal_plan_receipt_path(&plan_id))
        .await
        .unwrap();
    let receipt = resolve_plan_receipt(&store, &router, &plan_id)
        .await
        .unwrap()
        .unwrap();

    assert!(
        receipt.attempt == 1
            && matches!(receipt.commit, PlanCommit::Manifest { generation: 1, .. })
    );
}

#[tokio::test]
async fn missing_managed_receipt_recovers_after_a_successor_manifest() {
    let (store, router) = fixture("receipt/managed-history");
    let plan_id = "a".repeat(64);
    let base = Manifest::default_for_repo("refs/heads/main");
    crate::manifest_store::create_manifest(&store, &router, &base)
        .await
        .unwrap();
    let (_, etag) = read_manifest(&store, &router).await.unwrap();
    let mut candidate = base.clone();
    candidate.generation += 1;
    candidate
        .refs
        .insert("refs/heads/main".to_owned(), "a".repeat(40));
    candidate.seal_git_validation();
    commit_manifest_for_plan(&store, &router, &candidate, &etag, &plan_id)
        .await
        .unwrap();
    store
        .delete(&router.ref_journal_plan_receipt_path(&plan_id))
        .await
        .unwrap();
    let (_, etag) = read_manifest(&store, &router).await.unwrap();
    let mut successor = candidate;
    successor.generation += 1;
    successor.session_id = "successor".to_owned();
    successor
        .refs
        .insert("refs/heads/main".to_owned(), "b".repeat(40));
    successor.seal_git_validation();
    write_manifest_cas(&store, &router, &successor, &etag)
        .await
        .unwrap();

    let observed = read_plan_receipt(&store, &router, &plan_id)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        store
            .get_with_etag(&router.ref_journal_plan_receipt_path(&plan_id))
            .await,
        Err(StorageError::NotFound { .. })
    ));
    let receipt = resolve_plan_receipt(&store, &router, &plan_id)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(observed, receipt);
    assert!(matches!(
        receipt.commit,
        PlanCommit::Manifest { generation: 1, .. }
    ));
}
