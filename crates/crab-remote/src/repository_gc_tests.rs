use super::*;

#[tokio::test]
async fn protected_catalog_descriptor_still_requires_verified_page_closure() {
    use bytes::Bytes;
    use crab_metadata::capsule_protocol::{
        CapsuleGitPack, FileCatalogEntry, LayeredCheckpoint, PackLayer, PointerCatalog,
        ShardCatalogEntry,
    };
    let store =
        crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store, "catalog-protection".to_owned());
    let pack = CapsuleGitPack::new(
        Bytes::from_static(b"pack"),
        Bytes::from_static(b"index"),
        Bytes::from_static(b"reverse"),
        Bytes::from_static(b"locator"),
        "1".repeat(40),
        1,
    )
    .unwrap();
    let source = PackLayer::build(&pack)
        .unwrap()
        .source_descriptor()
        .unwrap();
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_shard("a".repeat(64), ShardCatalogEntry::new(1, vec![]))
        .unwrap();
    catalog
        .insert_file("b".repeat(64), FileCatalogEntry::new(1, "a".repeat(64)))
        .unwrap();
    let checkpoint =
        LayeredCheckpoint::build(1, &"c".repeat(64), vec![source], catalog, None).unwrap();
    checkpoint.publish_catalog(&layout).await.unwrap();
    layout
        .store()
        .put_overwrite(
            &layout.capsule_checkpoint_path(checkpoint.hash()),
            checkpoint.bytes().clone(),
        )
        .await
        .unwrap();
    let root = layout
        .capsule_catalog_path(checkpoint.catalog().unwrap().hash())
        .to_string();
    let expected = checkpoint
        .catalog_objects(&layout, 1024 * 1024)
        .await
        .unwrap();
    let mut reachable = HashSet::from([root.clone()]);
    let mut verified = HashSet::new();
    mark_layered_checkpoint_sources(
        &layout,
        &checkpoint.pointer().unwrap(),
        &mut reachable,
        &mut verified,
    )
    .await
    .unwrap();
    assert!(
        expected
            .iter()
            .all(|(path, _)| reachable.contains(&path.to_string()))
    );

    let (child, _) = expected
        .iter()
        .find(|(path, _)| path.to_string() != root)
        .unwrap();
    layout.store().delete(child).await.unwrap();
    assert!(
        mark_layered_checkpoint_sources(
            &layout,
            &checkpoint.pointer().unwrap(),
            &mut reachable,
            &mut HashSet::new()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn mixed_sweep_counts_only_table_bytes_and_requires_current_admission() {
    let store = Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let table = Path::from("repo/tables/example");
    let other = Path::from("repo/checkpoint");
    for path in [&table, &other] {
        store
            .put(path, bytes::Bytes::from_static(b"body"))
            .await
            .unwrap();
    }
    let candidates = vec![
        (store.head(&table).await.unwrap(), Kind::Additional),
        (store.head(&other).await.unwrap(), Kind::Repository),
    ];
    let plan = || Plan {
        store: store.clone(),
        cutoff: SystemTime::now() + Duration::from_secs(1),
        candidates: candidates.clone(),
        live_readers: false,
        source_bytes: SourceBytes::default(),
        list_requests: 0,
    };
    assert_eq!(plan().additional_bytes(), 4);
    let cancel = CancellationToken::new();
    let acquire = || GcFenceLease::acquire_sweep(store.inner(), "repo", Duration::from_secs(90));
    let stale = acquire().await.unwrap();
    stale.release().await.unwrap();
    let current = acquire().await.unwrap();
    let rejected = plan().reclaim_under(1, &cancel, &stale).await;
    let preserved = store.head(&table).await;
    let reclaimed = plan().reclaim_under(1, &cancel, &current).await;
    current.release().await.unwrap();
    assert!(rejected.is_err());
    assert!(preserved.is_ok());
    assert_eq!(reclaimed.unwrap().bytes, 8);
    assert!(matches!(
        store.head(&table).await,
        Err(StorageError::NotFound { .. })
    ));
}
