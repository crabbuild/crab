use super::*;
use futures_util::TryStreamExt;
use object_store::{ObjectStoreExt, memory::InMemory, path::Path as ObjectPath};

#[test]
fn generation_owner_backoff_is_bounded() {
    assert_eq!(
        generation_owner_retry_delay(5, 0),
        std::time::Duration::from_secs(5)
    );
    assert_eq!(
        generation_owner_retry_delay(5, 1),
        std::time::Duration::from_secs(10)
    );
    assert_eq!(
        generation_owner_retry_delay(5, 6),
        std::time::Duration::from_secs(300)
    );
}

#[test]
fn generation_owner_quiescence_has_a_real_time_floor() {
    assert_eq!(
        generation_owner_quiescence(1),
        GENERATION_OWNER_MIN_QUIESCENCE
    );
    assert_eq!(
        generation_owner_quiescence(30),
        std::time::Duration::from_secs(30)
    );
}

#[test]
fn generation_owner_quiet_window_restarts_when_repository_activity_changes() {
    let started = std::time::Instant::now();
    let first = "first state digest".to_owned();
    let changed = "changed state digest".to_owned();
    let quiescence = std::time::Duration::from_secs(60);
    let mut observed = None;

    assert!(!generation_owner_activity_is_quiet(
        first.clone(),
        &mut observed,
        started,
        quiescence,
    ));
    assert!(generation_owner_activity_is_quiet(
        first,
        &mut observed,
        started + quiescence,
        quiescence,
    ));
    assert!(!generation_owner_activity_is_quiet(
        changed.clone(),
        &mut observed,
        started + quiescence,
        quiescence,
    ));
    assert!(generation_owner_activity_is_quiet(
        changed,
        &mut observed,
        started + quiescence + quiescence,
        quiescence,
    ));
}

#[tokio::test]
async fn capsule_owner_uses_v2_authority_without_creating_a_manifest() {
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let storage = crab_storage::Store::new(Arc::clone(&inner));
    let layout = crab_storage::StoreLayout::new(storage, "org/v2-owner".to_owned());
    crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
        .await
        .expect("initialize capsule root");
    let mut observed = None;
    let sample = capsule_generation_owner_sample(
        &layout,
        true,
        30,
        std::time::Duration::ZERO,
        &mut observed,
        None,
        &CancellationToken::new(),
    )
    .await
    .expect("sample capsule owner");

    assert_eq!(sample.protocol, "capsule-v2");
    assert!(sample.inventory_loaded);
    assert_eq!(sample.action, "none");
    assert_eq!(sample.visibility, "embedded");
    assert_eq!(sample.active_packs, 0);
    assert!(!sample.superseded);
    let legacy_manifest = layout.manifest_path();
    assert!(matches!(
        inner.head(&legacy_manifest).await,
        Err(object_store::Error::NotFound { .. })
    ));
}

#[test]
fn capsule_owner_one_shot_skips_an_already_checkpointed_empty_suffix() {
    assert!(capsule_checkpoint_due(true, false, 0));
    assert!(capsule_checkpoint_due(true, true, 1));
    assert!(!capsule_checkpoint_due(true, true, 0));
    assert!(!capsule_checkpoint_due(false, true, 31));
    assert!(capsule_checkpoint_due(false, true, 32));
}

#[tokio::test]
async fn capsule_owner_fails_closed_on_corrupt_v2_authority() {
    let inner = Arc::new(InMemory::new());
    let storage = crab_storage::Store::new(inner);
    let layout = crab_storage::StoreLayout::new(storage, "org/corrupt-owner".to_owned());
    layout
        .store()
        .put(
            &layout.capsule_root_path(),
            bytes::Bytes::from_static(b"not a capsule root"),
        )
        .await
        .expect("seed corrupt root");

    let mut observed = None;
    assert!(matches!(
        capsule_generation_owner_sample(
            &layout,
            true,
            30,
            std::time::Duration::ZERO,
            &mut observed,
            None,
            &CancellationToken::new()
        )
        .await,
        Err(CrabError::CorruptObject { .. })
    ));
}

#[tokio::test]
async fn capsule_diagnose_verifies_v2_without_legacy_metadata() {
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let storage = crab_storage::Store::new(Arc::clone(&inner));
    let layout = crab_storage::StoreLayout::new(storage, "org/v2-diagnose".to_owned());
    let root =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .expect("initialize capsule root");

    let diagnosis = diagnose_capsule(&layout, root, true, &CancellationToken::new())
        .await
        .expect("diagnose capsule repository");

    assert_eq!(diagnosis.generation, 0);
    assert_eq!(diagnosis.visible_refs, 0);
    assert_eq!(diagnosis.visible_capsules, 0);
    assert!(!diagnosis.checkpoint_present);
    let deep = diagnosis.deep_integrity.expect("deep diagnosis");
    assert_eq!(deep.git_packs, 0);
    assert_eq!(deep.git_pack_bytes, 0);
    assert!(deep.git_closure_verified);
    assert_eq!(deep.file_entries, 0);
    assert_eq!(deep.shard_entries, 0);
    assert_eq!(deep.xorb_entries, 0);
    assert_eq!(deep.pointer_objects_read, 0);
    let legacy_objects = inner
        .list(Some(&ObjectPath::from("org/v2-diagnose/file_index_db")))
        .try_collect::<Vec<_>>()
        .await
        .expect("list legacy metadata prefix");
    assert!(legacy_objects.is_empty());
}

#[tokio::test]
async fn capsule_rebuild_verifies_empty_repository_without_legacy_metadata() {
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let storage = crab_storage::Store::new(Arc::clone(&inner));
    let layout = crab_storage::StoreLayout::new(storage, "org/v2-rebuild".to_owned());
    let root =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .expect("initialize capsule root");
    let digest = root.record().digest().to_owned();

    run_capsule_rebuild_in(
        &layout,
        root,
        "org/v2-rebuild",
        OutputMode::Text,
        &CancellationToken::new(),
    )
    .await
    .expect("rebuild empty capsule repository");

    let current = crab_metadata::capsule_protocol::load_root(&layout)
        .await
        .expect("load capsule root");
    assert_eq!(current.record().digest(), digest);
    let legacy_objects = inner
        .list(Some(&ObjectPath::from("org/v2-rebuild/file_index_db")))
        .try_collect::<Vec<_>>()
        .await
        .expect("list legacy metadata prefix");
    assert!(legacy_objects.is_empty());
}
