use super::*;
use bytes::Bytes;
use object_store::memory::InMemory;

async fn create_v1_manifest(store: &Store, prefix: &str, oid: &str) {
    let router = StoreLayout::new(store.clone(), prefix.to_owned());
    crate::core::remote_layout::initialize(store, &router)
        .await
        .unwrap();
    let mut manifest = crate::metadata::manifest::Manifest::default_for_repo("refs/heads/main");
    manifest
        .refs
        .insert("refs/heads/main".to_owned(), oid.to_owned());
    manifest.seal_git_validation();
    crate::metadata::manifest::create_manifest(store, &router, &manifest)
        .await
        .unwrap();
}

async fn publish_v2_ref(
    storage: &crab_storage::Store,
    prefix: &str,
    oid: &str,
) -> object_store::path::Path {
    let layout = crab_storage::StoreLayout::new(storage.clone(), prefix.to_owned());
    let root =
        crab_write::capsule_protocol::initialize(&layout, &"a".repeat(64), "refs/heads/main")
            .await
            .unwrap();
    let transaction = crab_metadata::capsule_protocol::CapsuleTransaction::new(
        root.record().digest(),
        vec![crab_metadata::capsule_protocol::CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some(oid.to_owned()),
            None,
        )],
    )
    .unwrap();
    let capsule =
        crab_metadata::capsule_protocol::Capsule::build(&transaction, Vec::new(), Vec::new())
            .unwrap();
    let run = crab_metadata::capsule_protocol::CapsuleRun::leaf(capsule.clone()).unwrap();
    crab_write::capsule_protocol::publish(&layout, root, &transaction, capsule)
        .await
        .unwrap();
    layout.capsule_path(run.hash())
}

#[test]
fn protected_capsule_commit_metadata_preserves_coordinator_metadata() {
    let response = crab_auth::PushFinalizeResponse {
        status: "updated".to_owned(),
        ref_updates: Vec::new(),
        operation_id: Some("operation".to_owned()),
        coordinator_epoch: Some(7),
        writer_region: Some("us-west-2".to_owned()),
        manifest_generation: Some(0),
        commit_state: Some(
            crab_coordination::write_coordinator::PushTransactionState::Materialized,
        ),
    };

    let outcome = protected_capsule_commit_metadata(&response, Some("west"))
        .unwrap()
        .unwrap();

    assert_eq!(outcome.operation_id, "operation");
    assert_eq!(outcome.coordinator_epoch, 7);
    assert_eq!(outcome.writer, "west");
    assert_eq!(outcome.writer_region, "us-west-2");
    assert_eq!(outcome.commit_sequence, None);
    assert_eq!(
        outcome.commit_state,
        crab_coordination::write_coordinator::PushTransactionState::Materialized
    );
}

#[test]
fn protected_capsule_commit_metadata_rejects_partial_metadata() {
    let response = crab_auth::PushFinalizeResponse {
        status: "updated".to_owned(),
        ref_updates: Vec::new(),
        operation_id: Some("operation".to_owned()),
        coordinator_epoch: None,
        writer_region: None,
        manifest_generation: None,
        commit_state: None,
    };

    let error = protected_capsule_commit_metadata(&response, Some("west")).unwrap_err();

    assert!(matches!(error, CrabError::AuthFailed { .. }));
}

#[tokio::test]
async fn protected_remote_refs_reads_capsule_protocol_heads() {
    let storage = crab_storage::Store::new(Arc::new(InMemory::new()));
    publish_v2_ref(&storage, "org/repo", &"1".repeat(40)).await;
    let store = Store::from_storage(storage);

    let refs = protected_remote_refs(
        &store,
        "org/repo",
        &BTreeSet::from(["refs/heads/main".to_owned()]),
    )
    .await
    .unwrap();

    assert_eq!(refs.get("refs/heads/main"), Some(&"1".repeat(40)));
}

#[tokio::test]
async fn protected_remote_refs_falls_back_only_when_v2_root_is_absent() {
    let storage = crab_storage::Store::new(Arc::new(InMemory::new()));
    let store = Store::from_storage(storage);
    create_v1_manifest(&store, "org/repo", &"2".repeat(40)).await;

    let refs = protected_remote_refs(
        &store,
        "org/repo",
        &BTreeSet::from(["refs/heads/main".to_owned()]),
    )
    .await
    .unwrap();

    assert_eq!(refs.get("refs/heads/main"), Some(&"2".repeat(40)));
}

#[tokio::test]
async fn protected_remote_refs_prefers_v2_and_skips_capsule_payloads() {
    let counted = Arc::new(crab_storage::test_support::CountingObjectStore::new(
        Arc::new(InMemory::new()),
    ));
    let storage =
        crab_storage::Store::new(Arc::clone(&counted) as Arc<dyn object_store::ObjectStore>);
    let store = Store::from_storage(storage.clone());
    let capsule_path = publish_v2_ref(&storage, "org/repo", &"1".repeat(40)).await;
    create_v1_manifest(&store, "org/repo", &"2".repeat(40)).await;
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    counted.reset();

    let refs = protected_remote_refs(
        &store,
        "org/repo",
        &BTreeSet::from(["refs/heads/main".to_owned()]),
    )
    .await
    .unwrap();

    assert_eq!(refs.get("refs/heads/main"), Some(&"1".repeat(40)));
    let requests = counted.requests();
    assert!(
        requests
            .iter()
            .all(|request| request.location != router.manifest_path().as_ref())
    );
    assert!(
        requests
            .iter()
            .all(|request| request.location != capsule_path.as_ref())
    );
}

#[tokio::test]
async fn protected_remote_refs_does_not_fall_back_from_corrupt_v2() {
    let storage = crab_storage::Store::new(Arc::new(InMemory::new()));
    let store = Store::from_storage(storage.clone());
    create_v1_manifest(&store, "org/repo", &"2".repeat(40)).await;
    let layout = crab_storage::StoreLayout::new(storage.clone(), "org/repo".to_owned());
    storage
        .put(
            &layout.capsule_root_path(),
            Bytes::from_static(b"not a capsule root"),
        )
        .await
        .unwrap();

    assert!(matches!(
        protected_remote_refs(
            &store,
            "org/repo",
            &BTreeSet::from(["refs/heads/main".to_owned()]),
        )
        .await,
        Err(CrabError::CorruptObject { .. })
    ));
}
