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
