use super::*;
use crate::capsule_protocol::{FileCatalogEntry, PackLayer, ShardCatalogEntry};
use crab_storage::{Store, StoreLayout};
use std::sync::Arc;

fn fixture() -> (StoreLayout<Store>, LayeredCheckpoint, PointerCatalog) {
    let layout = StoreLayout::new(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "checkpoint-catalog".to_owned(),
    );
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
        .insert_shard("a".repeat(64), ShardCatalogEntry::new(1, Vec::new()))
        .unwrap();
    catalog
        .insert_file("b".repeat(64), FileCatalogEntry::new(1, "a".repeat(64)))
        .unwrap();
    let checkpoint =
        LayeredCheckpoint::build(1, &"c".repeat(64), vec![source], catalog.clone(), None).unwrap();
    (layout, checkpoint, catalog)
}

#[tokio::test]
async fn inspection_retains_authenticated_inventory_for_empty_and_nonempty_catalogs() {
    for catalog in [PointerCatalog::new(), fixture().2] {
        let (layout, _, _) = fixture();
        let (pages, objects) = Descriptor::build(&catalog).unwrap();
        let source = CheckpointCatalog::new(pages).unwrap();
        publish_objects(&layout, &objects).await.unwrap();
        let expected = (
            objects.len() as u64,
            objects.values().map(|body| body.len() as u64).sum(),
        );
        let mut inspection = crate::capsule_protocol::inspect_pointer_catalog(
            &layout,
            Some(&source),
            &[],
            &[],
            crate::capsule_protocol::MAX_CATALOG_BYTES,
        )
        .await
        .unwrap();
        while inspection.next_object().await.unwrap().is_some() {}
        let actual = inspection.checkpoint_catalog_footprint();
        inspection
            .finish::<_, crate::error::MetadataError>(Ok(()))
            .await
            .unwrap();
        assert_eq!(actual, expected);
    }
}

#[tokio::test]
async fn cold_checkpoint_load_admits_catalog_before_reading_and_verifies_its_body() {
    let (layout, checkpoint, catalog) = fixture();
    let pointer = checkpoint.pointer().unwrap();
    layout
        .store()
        .put_if_absent_verified(
            &layout.capsule_checkpoint_path(checkpoint.hash()),
            checkpoint.bytes().clone(),
        )
        .await
        .unwrap();
    // The asset is deliberately absent: a byte-budget error must precede
    // the otherwise observable missing dependency error.
    assert!(matches!(
        crate::capsule_protocol::load_layered_checkpoint(&layout, &pointer, pointer.size()).await,
        Err(MetadataError::CheckpointSize { .. })
    ));
    let cold = crate::capsule_protocol::load_layered_checkpoint(&layout, &pointer, u64::MAX)
        .await
        .unwrap();
    assert!(
        cold.pointer_catalog_from_store(&layout, u64::MAX)
            .await
            .is_err()
    );
    checkpoint.publish_catalog(&layout).await.unwrap();
    let loaded = crate::capsule_protocol::load_layered_checkpoint(&layout, &pointer, u64::MAX)
        .await
        .unwrap();
    assert_eq!(
        loaded
            .pointer_catalog_from_store(&layout, u64::MAX)
            .await
            .unwrap(),
        catalog
    );
    let path = layout.capsule_catalog_path(checkpoint.catalog().unwrap().hash());
    let mut bytes = catalog.encode().unwrap().to_vec();
    bytes[0] ^= 1;
    layout
        .store()
        .put_overwrite(&path, Bytes::from(bytes))
        .await
        .unwrap();
    assert!(
        loaded
            .pointer_catalog_from_store(&layout, u64::MAX)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn retained_catalog_survives_replacement_of_its_original_checkpoint() {
    let (layout, checkpoint, catalog) = fixture();
    checkpoint.publish_catalog(&layout).await.unwrap();
    let next = LayeredCheckpoint::build_with_catalog_root(
        2,
        &"d".repeat(64),
        checkpoint.sources().to_vec(),
        checkpoint.catalog().cloned(),
        None,
    )
    .unwrap();
    layout
        .store()
        .put_if_absent_verified(
            &layout.capsule_checkpoint_path(next.hash()),
            next.bytes().clone(),
        )
        .await
        .unwrap();
    let control =
        crate::capsule_protocol::load_layered_checkpoint_control(&layout, &next.pointer().unwrap())
            .await
            .unwrap();
    assert_eq!(control.pointer().unwrap(), next.pointer().unwrap());
    assert_eq!(
        control
            .pointer_catalog_from_store(&layout, u64::MAX)
            .await
            .unwrap(),
        catalog
    );
    // No original checkpoint was uploaded. The new commitment owns the
    // catalog directly, rather than borrowing that old object's lifetime.
    assert_eq!(control.catalog(), checkpoint.catalog());
}

#[tokio::test]
async fn catalog_inspection_reports_every_physical_object_once() {
    let (layout, checkpoint, _) = fixture();
    checkpoint.publish_catalog(&layout).await.unwrap();
    let inspected = checkpoint
        .catalog_objects(&layout, 1024 * 1024)
        .await
        .unwrap();
    let stored = layout
        .store()
        .list_prefix(&layout.capsule_catalog_prefix())
        .await
        .unwrap();
    assert_eq!(
        inspected.into_iter().collect::<BTreeMap<_, _>>(),
        stored
            .into_iter()
            .map(|meta| (meta.location, meta.size))
            .collect(),
    );
}
