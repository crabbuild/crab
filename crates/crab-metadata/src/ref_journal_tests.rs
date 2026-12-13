use std::sync::Arc;

use object_store::memory::InMemory;

use super::*;

fn fixture() -> (Store, StoreLayout<Store>) {
    let store = Store::new(Arc::new(InMemory::new()));
    let layout = StoreLayout::new(store.clone(), "org/repo".to_owned());
    (store, layout)
}

fn edit(ref_name: &str, byte: char) -> RefJournalEdit {
    RefJournalEdit {
        ref_name: ref_name.to_owned(),
        old_oid: None,
        new_oid: Some(byte.to_string().repeat(40)),
        peeled_oid: None,
        lock_holder: None,
        visibility_evidence_hash: None,
    }
}

async fn transaction_for(
    store: &Store,
    layout: &StoreLayout<Store>,
    edits: Vec<RefJournalEdit>,
) -> (RefJournalTransaction, Vec<RefJournalHeadSnapshot>) {
    let mut heads = Vec::new();
    let mut parents = BTreeMap::new();
    for edit in &edits {
        let head = read_ref_head(store, layout, &edit.ref_name).await.unwrap();
        parents.insert(edit.ref_name.clone(), head.visible_transaction.clone());
        heads.push(head);
    }
    (
        RefJournalTransaction::new(parents, edits, None, Vec::new(), Vec::new()).unwrap(),
        heads,
    )
}

async fn commit_main(
    store: &Store,
    layout: &StoreLayout<Store>,
    old: Option<char>,
    new: char,
) -> String {
    let head = read_ref_head(store, layout, "refs/heads/main")
        .await
        .unwrap();
    let transaction = RefJournalTransaction::new(
        BTreeMap::from([(
            "refs/heads/main".to_owned(),
            head.visible_transaction.clone(),
        )]),
        vec![RefJournalEdit {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: old.map(|byte| byte.to_string().repeat(40)),
            new_oid: Some(new.to_string().repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: None,
        }],
        None,
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    let transaction_id = transaction.id().unwrap();
    commit_ref_transaction(store, layout, &transaction, &[head], || false)
        .await
        .unwrap();
    transaction_id
}

async fn materialize(
    store: &Store,
    layout: &StoreLayout<Store>,
    base: &Manifest,
) -> RefJournalSnapshot {
    let active = list_active_transactions(store, layout).await.unwrap();
    materialize_ref_journal(store, layout, base, &[], &[], &active)
        .await
        .unwrap()
}

#[tokio::test]
async fn unrelated_refs_commit_through_distinct_mutable_heads() {
    let (store, layout) = fixture();
    let (left, left_heads) =
        transaction_for(&store, &layout, vec![edit("refs/heads/left", 'a')]).await;
    let (right, right_heads) =
        transaction_for(&store, &layout, vec![edit("refs/heads/right", 'b')]).await;

    let (left_result, right_result) = tokio::join!(
        commit_ref_transaction(&store, &layout, &left, &left_heads, || false),
        commit_ref_transaction(&store, &layout, &right, &right_heads, || false),
    );

    assert!(left_result.is_ok());
    assert!(right_result.is_ok());
    assert_ne!(
        layout.ref_journal_head_path(&ref_name_hash("refs/heads/left")),
        layout.ref_journal_head_path(&ref_name_hash("refs/heads/right"))
    );
    assert!(store.head(&layout.manifest_path()).await.is_err());
}

#[tokio::test]
async fn same_ref_rejects_a_stale_head_snapshot() {
    let (store, layout) = fixture();
    let (first, stale_heads) =
        transaction_for(&store, &layout, vec![edit("refs/heads/main", 'a')]).await;
    let (second, _) = transaction_for(&store, &layout, vec![edit("refs/heads/main", 'b')]).await;

    commit_ref_transaction(&store, &layout, &first, &stale_heads, || false)
        .await
        .unwrap();

    assert!(
        commit_ref_transaction(&store, &layout, &second, &stale_heads, || false)
            .await
            .is_err()
    );
}

async fn rollback_preserves_successor(store: &Store, layout: &StoreLayout<Store>, existing: bool) {
    let ref_name = "refs/heads/main";
    if existing {
        let (initial, heads) = transaction_for(store, layout, vec![edit(ref_name, 'a')]).await;
        commit_ref_transaction(store, layout, &initial, &heads, || false)
            .await
            .unwrap();
    }
    let mut abandoned_edit = edit(ref_name, 'b');
    abandoned_edit.old_oid = existing.then(|| "a".repeat(40));
    let (abandoned, original) = transaction_for(store, layout, vec![abandoned_edit]).await;
    let written = prepare_head(store, layout, &original[0], &abandoned.id().unwrap())
        .await
        .unwrap();

    // Schedule a successor after the original holder has lost ownership,
    // but before its delayed rollback. Both start from the same visible ref.
    let mut successor_edit = edit(ref_name, 'c');
    successor_edit.old_oid = existing.then(|| "a".repeat(40));
    let (successor, heads) = transaction_for(store, layout, vec![successor_edit]).await;
    commit_ref_transaction(store, layout, &successor, &heads, || false)
        .await
        .unwrap();
    let successor_head = read_ref_head(store, layout, ref_name).await.unwrap();
    rollback_prepared_heads(store, layout, &[(&original[0], written)]).await;
    let after = read_ref_head(store, layout, ref_name).await.unwrap();
    assert_eq!(after.head, successor_head.head);
    assert_eq!(after.etag, successor_head.etag);

    let mut next_edit = edit(ref_name, 'd');
    next_edit.old_oid = Some("c".repeat(40));
    let (next, heads) = transaction_for(store, layout, vec![next_edit]).await;
    commit_ref_transaction(store, layout, &next, &heads, || false)
        .await
        .unwrap();
    let visible = materialize(store, layout, &Manifest::default_for_repo(ref_name)).await;
    assert_eq!(visible.refs[ref_name], "d".repeat(40));
}

#[tokio::test(flavor = "multi_thread")]
async fn delayed_rollback_preserves_successor_for_new_and_existing_heads() {
    for existing in [false, true] {
        let (store, layout) = fixture();
        rollback_preserves_successor(&store, &layout, existing).await;
    }
}

#[tokio::test]
async fn failed_multi_ref_prepare_rolls_back_without_publishing() {
    let (store, layout) = fixture();
    let left = "refs/heads/left";
    let right = "refs/heads/right";
    let (transaction, stale_heads) =
        transaction_for(&store, &layout, vec![edit(left, 'a'), edit(right, 'b')]).await;
    let (winner, heads) = transaction_for(&store, &layout, vec![edit(right, 'c')]).await;
    commit_ref_transaction(&store, &layout, &winner, &heads, || false)
        .await
        .unwrap();

    assert!(
        commit_ref_transaction(&store, &layout, &transaction, &stale_heads, || false)
            .await
            .is_err()
    );
    assert!(
        !transaction_is_active(&store, &layout, &transaction.id().unwrap())
            .await
            .unwrap()
    );
    assert!(
        read_ref_head(&store, &layout, left)
            .await
            .unwrap()
            .visible_transaction
            .is_none()
    );
    let before = materialize(&store, &layout, &Manifest::default_for_repo(right)).await;
    assert_eq!(
        before.refs,
        BTreeMap::from([(right.to_owned(), "c".repeat(40))])
    );

    let (next, heads) = transaction_for(&store, &layout, vec![edit(left, 'd')]).await;
    commit_ref_transaction(&store, &layout, &next, &heads, || false)
        .await
        .unwrap();
    let after = materialize(&store, &layout, &Manifest::default_for_repo(right)).await;
    assert_eq!(after.refs[left], "d".repeat(40));
}

#[tokio::test]
async fn planned_multi_ref_retry_recovers_each_precommit_cut() {
    for (prepared_count, intent_written) in [(0, false), (1, false), (2, false), (2, true)] {
        let (store, layout) = fixture();
        let plan_id = "a".repeat(64);
        let edits = vec![edit("refs/heads/left", 'a'), edit("refs/heads/right", 'b')];
        let (transaction, heads) = transaction_for(&store, &layout, edits.clone()).await;
        let transaction_id = transaction.id().unwrap();
        store
            .put_exact(
                &layout.ref_journal_transaction_path(&transaction_id),
                Bytes::from(serialize(&transaction).unwrap()),
            )
            .await
            .unwrap();
        for head in heads.iter().take(prepared_count) {
            prepare_head(&store, &layout, head, &transaction_id)
                .await
                .unwrap();
        }
        if intent_written {
            crate::plan_receipt::prepare_ref_journal_plan_intent(
                &store,
                &layout,
                &plan_id,
                &transaction,
            )
            .await
            .unwrap();
        }
        let base = Manifest::default_for_repo("refs/heads/left");
        assert!(materialize(&store, &layout, &base).await.refs.is_empty());

        let (retry, heads) = transaction_for(&store, &layout, edits).await;
        commit_ref_transaction_for_plan(&store, &layout, &retry, &heads, &plan_id, || false)
            .await
            .unwrap();
        let snapshot = materialize(&store, &layout, &base).await;
        let receipt = crate::plan_receipt::resolve_plan_receipt(&store, &layout, &plan_id)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            (snapshot.refs, snapshot.transactions, receipt.attempt),
            (
                BTreeMap::from([
                    ("refs/heads/left".to_owned(), "a".repeat(40)),
                    ("refs/heads/right".to_owned(), "b".repeat(40)),
                ]),
                vec![transaction_id],
                1,
            ),
            "prepared={prepared_count}, intent={intent_written}",
        );
    }
}

#[tokio::test]
async fn planned_multi_ref_marker_recovers_before_promotion_and_terminal_write() {
    let (store, layout) = fixture();
    let plan_id = "b".repeat(64);
    let edits = vec![edit("refs/heads/left", 'a'), edit("refs/heads/right", 'b')];
    let (transaction, heads) = transaction_for(&store, &layout, edits).await;
    let transaction_id = transaction.id().unwrap();
    store
        .put_exact(
            &layout.ref_journal_transaction_path(&transaction_id),
            Bytes::from(serialize(&transaction).unwrap()),
        )
        .await
        .unwrap();
    for head in &heads {
        prepare_head(&store, &layout, head, &transaction_id)
            .await
            .unwrap();
    }
    crate::plan_receipt::prepare_ref_journal_plan_intent(&store, &layout, &plan_id, &transaction)
        .await
        .unwrap();
    let marker = RefJournalActiveMarker {
        version: REF_JOURNAL_VERSION,
        transaction_id: transaction_id.clone(),
    };
    store
        .put_exact(
            &layout.ref_journal_active_path(&transaction_id),
            Bytes::from(serialize(&marker).unwrap()),
        )
        .await
        .unwrap();

    let receipt = crate::plan_receipt::resolve_plan_receipt(&store, &layout, &plan_id)
        .await
        .unwrap()
        .unwrap();
    let snapshot = materialize(
        &store,
        &layout,
        &Manifest::default_for_repo("refs/heads/left"),
    )
    .await;

    assert!(matches!(
        receipt.commit,
        crate::plan_receipt::PlanCommit::RefJournal { transaction_id: committed, .. }
            if committed == transaction_id && snapshot.transactions == [transaction_id]
                && snapshot.refs == BTreeMap::from([
                    ("refs/heads/left".to_owned(), "a".repeat(40)),
                    ("refs/heads/right".to_owned(), "b".repeat(40)),
                ])
    ));
}

#[tokio::test]
async fn owned_rollback_restores_an_existing_visible_head() {
    let (store, layout) = fixture();
    let ref_name = "refs/heads/main";
    let (initial, heads) = transaction_for(&store, &layout, vec![edit(ref_name, 'a')]).await;
    commit_ref_transaction(&store, &layout, &initial, &heads, || false)
        .await
        .unwrap();
    let original = read_ref_head(&store, &layout, ref_name).await.unwrap();
    let written = prepare_head(&store, &layout, &original, &"b".repeat(64))
        .await
        .unwrap();
    rollback_prepared_heads(&store, &layout, &[(&original, written)]).await;
    assert_eq!(
        read_ref_head(&store, &layout, ref_name).await.unwrap().head,
        original.head
    );
}

#[tokio::test]
async fn multi_ref_transaction_becomes_visible_at_one_marker() {
    let (store, layout) = fixture();
    let edits = vec![edit("refs/heads/left", 'a'), edit("refs/heads/right", 'b')];
    let (transaction, heads) = transaction_for(&store, &layout, edits).await;
    let transaction_id = transaction.id().unwrap();
    store
        .put_exact(
            &layout.ref_journal_transaction_path(&transaction_id),
            Bytes::from(serialize(&transaction).unwrap()),
        )
        .await
        .unwrap();
    for head in &heads {
        prepare_head(&store, &layout, head, &transaction_id)
            .await
            .unwrap();
    }

    assert!(
        list_ref_heads(&store, &layout)
            .await
            .unwrap()
            .iter()
            .all(|head| head.visible_transaction.is_none())
    );

    let marker = RefJournalActiveMarker {
        version: REF_JOURNAL_VERSION,
        transaction_id: transaction_id.clone(),
    };
    store
        .put_exact(
            &layout.ref_journal_active_path(&transaction_id),
            Bytes::from(serialize(&marker).unwrap()),
        )
        .await
        .unwrap();

    assert!(
        list_ref_heads(&store, &layout)
            .await
            .unwrap()
            .iter()
            .all(|head| head.visible_transaction.as_deref() == Some(&transaction_id))
    );
}

#[tokio::test]
async fn abandoned_prepared_state_is_reclaimed_by_the_next_commit() {
    let (store, layout) = fixture();
    let (abandoned, heads) =
        transaction_for(&store, &layout, vec![edit("refs/heads/main", 'a')]).await;
    let abandoned_id = abandoned.id().unwrap();
    prepare_head(&store, &layout, &heads[0], &abandoned_id)
        .await
        .unwrap();
    let observed = read_ref_head(&store, &layout, "refs/heads/main")
        .await
        .unwrap();
    assert!(observed.visible_transaction.is_none());

    let mut parents = BTreeMap::new();
    parents.insert("refs/heads/main".to_owned(), None);
    let next = RefJournalTransaction::new(
        parents,
        vec![edit("refs/heads/main", 'b')],
        None,
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    commit_ref_transaction(&store, &layout, &next, &[observed], || false)
        .await
        .unwrap();

    assert_eq!(
        read_ref_head(&store, &layout, "refs/heads/main")
            .await
            .unwrap()
            .visible_transaction,
        Some(next.id().unwrap())
    );
}

#[tokio::test]
async fn compacted_transaction_repairs_prepared_head_before_marker_cleanup() {
    let (store, layout) = fixture();
    let (transaction, heads) =
        transaction_for(&store, &layout, vec![edit("refs/heads/main", 'a')]).await;
    let transaction_id = transaction.id().unwrap();
    store
        .put_exact(
            &layout.ref_journal_transaction_path(&transaction_id),
            Bytes::from(serialize(&transaction).unwrap()),
        )
        .await
        .unwrap();
    prepare_head(&store, &layout, &heads[0], &transaction_id)
        .await
        .unwrap();
    let marker = RefJournalActiveMarker {
        version: REF_JOURNAL_VERSION,
        transaction_id: transaction_id.clone(),
    };
    store
        .put_exact(
            &layout.ref_journal_active_path(&transaction_id),
            Bytes::from(serialize(&marker).unwrap()),
        )
        .await
        .unwrap();

    cleanup_compacted_transactions(&store, &layout, std::slice::from_ref(&transaction_id)).await;

    let head = read_ref_head(&store, &layout, "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(
        head.head.committed_transaction.as_deref(),
        Some(transaction_id.as_str())
    );
    assert!(head.head.prepared_transaction.is_none());
    assert!(
        !transaction_is_active(&store, &layout, &transaction_id)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn materialization_merges_unrelated_transactions_without_a_manifest_write() {
    let (store, layout) = fixture();
    let mut base = Manifest::default_for_repo("refs/heads/main");
    base.refs
        .insert("refs/heads/main".to_owned(), "c".repeat(40));
    base.seal_git_validation();
    let (left, left_heads) =
        transaction_for(&store, &layout, vec![edit("refs/heads/left", 'a')]).await;
    let (right, right_heads) =
        transaction_for(&store, &layout, vec![edit("refs/heads/right", 'b')]).await;
    commit_ref_transaction(&store, &layout, &left, &left_heads, || false)
        .await
        .unwrap();
    commit_ref_transaction(&store, &layout, &right, &right_heads, || false)
        .await
        .unwrap();

    let snapshot = materialize(&store, &layout, &base).await;

    assert_eq!(snapshot.refs["refs/heads/left"], "a".repeat(40));
    assert_eq!(snapshot.refs["refs/heads/right"], "b".repeat(40));
    assert_eq!(snapshot.transactions.len(), 2);
    assert!(store.head(&layout.manifest_path()).await.is_err());
}

#[tokio::test]
async fn materialization_does_not_read_dormant_ref_heads() {
    let (store, layout) = fixture();
    let mut base = Manifest::default_for_repo("refs/heads/main");
    base.refs
        .insert("refs/heads/main".to_owned(), "c".repeat(40));
    base.seal_git_validation();
    store
        .put_exact(
            &layout.ref_journal_head_path(&ref_name_hash("refs/heads/dormant")),
            Bytes::from_static(b"not-json"),
        )
        .await
        .unwrap();

    let snapshot = materialize(&store, &layout, &base).await;

    assert_eq!(snapshot.refs, base.refs);
}

#[tokio::test]
async fn materialization_applies_same_ref_parent_chain_in_order() {
    let (store, layout) = fixture();
    let base = Manifest::default_for_repo("refs/heads/main");
    let (first, first_heads) =
        transaction_for(&store, &layout, vec![edit("refs/heads/main", 'a')]).await;
    commit_ref_transaction(&store, &layout, &first, &first_heads, || false)
        .await
        .unwrap();
    let current = read_ref_head(&store, &layout, "refs/heads/main")
        .await
        .unwrap();
    let mut parents = BTreeMap::new();
    parents.insert(
        "refs/heads/main".to_owned(),
        current.visible_transaction.clone(),
    );
    let second = RefJournalTransaction::new(
        parents,
        vec![RefJournalEdit {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: Some("a".repeat(40)),
            new_oid: Some("b".repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: None,
        }],
        None,
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    commit_ref_transaction(&store, &layout, &second, &[current], || false)
        .await
        .unwrap();

    let snapshot = materialize(&store, &layout, &base).await;

    assert_eq!(snapshot.refs["refs/heads/main"], "b".repeat(40));
    assert_eq!(
        snapshot.transactions,
        vec![first.id().unwrap(), second.id().unwrap()]
    );
}

#[tokio::test]
async fn compaction_frontier_stops_replaying_folded_transactions() {
    let (store, layout) = fixture();
    let base = Manifest::default_for_repo("refs/heads/main");
    let (transaction, heads) =
        transaction_for(&store, &layout, vec![edit("refs/heads/main", 'a')]).await;
    let transaction_id = transaction.id().unwrap();
    commit_ref_transaction(&store, &layout, &transaction, &heads, || false)
        .await
        .unwrap();
    let snapshot = materialize(&store, &layout, &base).await;
    let mut compacted = base;
    compacted.generation = 1;
    compacted.refs = snapshot.refs;
    compacted.peeled_refs = snapshot.peeled_refs;
    compacted.head = snapshot.head;
    compacted.seal_git_validation();
    write_ref_journal_frontier(&store, &layout, &compacted, &snapshot.visible_heads)
        .await
        .unwrap();
    store
        .delete(&layout.ref_journal_transaction_path(&transaction_id))
        .await
        .unwrap();

    let after = materialize(&store, &layout, &compacted).await;

    assert!(after.transactions.is_empty());
    assert_eq!(after.refs["refs/heads/main"], "a".repeat(40));
}

#[tokio::test]
async fn compaction_frontier_stops_replaying_captured_ancestor_markers() {
    let (store, layout) = fixture();
    let base = Manifest::default_for_repo("refs/heads/main");
    commit_main(&store, &layout, None, 'a').await;
    let second_id = commit_main(&store, &layout, Some('a'), 'b').await;
    let captured_active = list_active_transactions(&store, &layout).await.unwrap();
    let snapshot = materialize(&store, &layout, &base).await;
    let mut compacted = base;
    compacted.generation = 1;
    compacted.refs = snapshot.refs;
    compacted.peeled_refs = snapshot.peeled_refs;
    compacted.head = snapshot.head;
    compacted.seal_git_validation();
    write_ref_journal_frontier(&store, &layout, &compacted, &snapshot.visible_heads)
        .await
        .unwrap();

    let after = materialize_ref_journal(&store, &layout, &compacted, &[], &[], &captured_active)
        .await
        .unwrap();

    assert!(after.transactions.is_empty());
    assert_eq!(after.refs["refs/heads/main"], "b".repeat(40));

    store
        .delete(&layout.ref_journal_active_path(&second_id))
        .await
        .unwrap();
    let retained_ancestor = list_active_transactions(&store, &layout).await.unwrap();
    let after_partial_cleanup =
        materialize_ref_journal(&store, &layout, &compacted, &[], &[], &retained_ancestor)
            .await
            .unwrap();

    assert!(after_partial_cleanup.transactions.is_empty());
    assert_eq!(
        after_partial_cleanup.refs["refs/heads/main"],
        "b".repeat(40)
    );

    let third_id = commit_main(&store, &layout, Some('b'), 'c').await;
    let active_with_descendant = list_active_transactions(&store, &layout).await.unwrap();

    let with_descendant = materialize_ref_journal(
        &store,
        &layout,
        &compacted,
        &[],
        &[],
        &active_with_descendant,
    )
    .await
    .unwrap();

    assert_eq!(with_descendant.transactions, [third_id]);
    assert_eq!(with_descendant.refs["refs/heads/main"], "c".repeat(40));
}

#[tokio::test]
async fn old_manifest_reader_survives_active_marker_cleanup() {
    let (store, layout) = fixture();
    let base = Manifest::default_for_repo("refs/heads/main");
    let (transaction, heads) =
        transaction_for(&store, &layout, vec![edit("refs/heads/main", 'a')]).await;
    let transaction_id = transaction.id().unwrap();
    commit_ref_transaction(&store, &layout, &transaction, &heads, || false)
        .await
        .unwrap();

    // Repository reads capture the active set before the manifest. A
    // compactor may remove its marker after publishing a newer manifest,
    // but this old-manifest reader must retain the captured transaction.
    let captured_active = list_active_transactions(&store, &layout).await.unwrap();
    store
        .delete(&layout.ref_journal_active_path(&transaction_id))
        .await
        .unwrap();

    let snapshot = materialize_ref_journal(&store, &layout, &base, &[], &[], &captured_active)
        .await
        .unwrap();

    assert_eq!(snapshot.refs["refs/heads/main"], "a".repeat(40));
}

#[test]
fn transaction_order_handles_five_thousand_commit_chain() {
    let mut transactions = BTreeMap::new();
    let mut parent = None;
    for index in 0..5_000_u64 {
        let transaction_id = format!("{index:064x}");
        let parents = BTreeMap::from([("refs/heads/main".to_owned(), parent.clone())]);
        let transaction = RefJournalTransaction::new(
            parents,
            vec![edit("refs/heads/main", 'a')],
            None,
            Vec::new(),
            Vec::new(),
        )
        .unwrap();
        transactions.insert(transaction_id.clone(), transaction);
        parent = Some(transaction_id);
    }

    let order = transaction_order(&transactions).unwrap();
    assert_eq!(order.len(), 5_000);
    assert_eq!(order.first().unwrap(), &format!("{:064x}", 0));
    assert_eq!(order.last().unwrap(), &format!("{:064x}", 4_999));
}
