use crab_metadata::capsule_protocol::{
    CapsuleRefEdit, CapsuleTransaction, FileCatalogEntry, PointerCatalog, ShardCatalogEntry,
    XorbCatalogEntry, XorbChunkEntry,
};
use crab_types::pointer::Pointer;
use crab_xet::hash::MerkleHash;
use std::sync::Arc;

use super::*;
use crate::git_pointer_scan::ReachablePointerScan;

fn oid(ch: char) -> String {
    std::iter::repeat_n(ch, 40).collect()
}

fn hash(ch: char) -> String {
    std::iter::repeat_n(ch, 64).collect()
}

struct CancelAfterWrite(tokio_util::sync::CancellationToken);

impl crab_storage::StorageObserver for CancelAfterWrite {
    fn started(&self, _: crab_storage::StorageOperation) {}

    fn finished(&self, observation: crab_storage::StorageObservation) {
        if observation.operation == crab_storage::StorageOperation::Put
            && observation.outcome == crab_storage::StorageOutcome::Success
        {
            self.0.cancel();
        }
    }
}

#[tokio::test]
async fn cancelled_immutable_preparation_cannot_publish_a_ref() -> Result<()> {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store, "repo".to_owned());
    let base =
        crab_write::capsule_protocol::initialize(&layout, &hash('a'), "refs/heads/main").await?;
    let transaction = CapsuleTransaction::new(
        base.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some(oid('1')),
            None,
        )],
    )?;
    let capsule = Capsule::build(&transaction, Vec::new(), Vec::new())?;
    let cancel = tokio_util::sync::CancellationToken::new();
    let observed = layout
        .store()
        .clone()
        .with_storage_observer(Arc::new(CancelAfterWrite(cancel.clone())));
    let observed_layout = crab_storage::StoreLayout::new(observed.clone(), "repo".to_owned());
    let result = publish_verified_candidate(
        &observed_layout,
        "repo",
        base,
        &transaction,
        capsule,
        None,
        &[],
        &cancel,
    )
    .await;
    assert!(
        matches!(result, Err(crate::error::AuthServerError::Write(error))
        if matches!(*error, crab_write::WriteError::Cancelled))
    );
    assert!(
        crab_read::capsule_protocol::read_visible_refs(&layout)
            .await?
            .is_empty()
    );
    Ok(())
}

#[test]
fn protected_plan_binds_exact_capsule_transaction() {
    let base = hash('a');
    let transaction = CapsuleTransaction::new(
        &base,
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            Some(oid('1')),
            Some(oid('2')),
            None,
        )],
    )
    .expect("transaction");
    let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).expect("capsule");
    let plan = ProtectedCapsulePushPlan {
        schema_version: crab_remote::protected::PROTECTED_CAPSULE_PUSH_PLAN_SCHEMA_VERSION,
        repo_prefix: "org/repo".to_owned(),
        push_id: "b".repeat(32),
        upload_prefix: format!("org/repo/staging/{}/", "b".repeat(32)),
        base_root_digest: base,
        transaction_id: transaction.id().expect("transaction id"),
        run_hash: hash('c'),
        run_size: 1,
        ref_updates: vec![PushRefUpdate {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: Some(oid('1')),
            new_oid: oid('2'),
        }],
        staged_objects: Vec::new(),
    };

    validate_capsule_transaction(&plan, &capsule).expect("matching transaction");
}

#[test]
fn scoped_source_delta_carries_external_xorb_and_shard_closure() {
    let file_hash = hash('f');
    let shard_hash = hash('d');
    let xorb_hash = hash('e');
    let mut candidate = PointerCatalog::new();
    candidate
        .insert_xorb(
            xorb_hash.clone(),
            XorbCatalogEntry::new(12, hash('b'), vec![XorbChunkEntry::new(hash('c'), 7)]),
        )
        .unwrap();
    candidate
        .insert_shard(
            shard_hash.clone(),
            ShardCatalogEntry::new(9, vec![xorb_hash.clone()]),
        )
        .unwrap();
    candidate
        .insert_file(
            file_hash.clone(),
            FileCatalogEntry::new(7, shard_hash.clone()),
        )
        .unwrap();
    let mut pointers = ReachablePointerScan::default();
    pointers.crab_pointers.push(Pointer {
        file_hash: MerkleHash::from_hex(&file_hash).unwrap().into(),
        size: 7,
        shard_hint: None,
    });
    let delta =
        source_pointer_delta(&PointerCatalog::new(), &candidate, &candidate, &pointers).unwrap();

    assert!(delta.files().contains_key(&file_hash));
    assert!(delta.shards().contains_key(&shard_hash));
    assert!(delta.xorbs().contains_key(&xorb_hash));
}

#[tokio::test]
async fn retry_after_page_rollover_uses_the_published_run_identity() -> Result<()> {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store, "repo".to_owned());
    let name = "refs/heads/main";
    let base = crab_write::capsule_protocol::initialize(&layout, &hash('a'), name).await?;
    let mut old = None;
    for ch in ['1', '2', '3', '4'] {
        let tx = CapsuleTransaction::new(
            base.record().digest(),
            vec![CapsuleRefEdit::new(name, old, Some(oid(ch)), None)],
        )?;
        let capsule = Capsule::build(&tx, Vec::new(), Vec::new())?;
        let staged = crab_write::capsule_protocol::capsule_leaf_run(capsule.clone())?;
        let prepared = crab_write::capsule_protocol::prepare_coordinated_publication(
            &layout,
            base.clone(),
            &tx,
            capsule,
        )
        .await?;
        let expected = prepared.descriptor().clone();
        crab_write::capsule_protocol::materialize_coordinated_publication(&layout, prepared)
            .await?;
        let heads = crab_metadata::capsule_protocol::RefHeadSnapshot::capture_for_advertisement(
            &layout,
            base.record().root(),
        )
        .await?;
        assert_eq!(visible_descriptor(&heads, &tx)?, expected);
        assert_eq!(staged.hash() != expected.run_hash, ch == '4');
        old = Some(oid(ch));
    }
    Ok(())
}
