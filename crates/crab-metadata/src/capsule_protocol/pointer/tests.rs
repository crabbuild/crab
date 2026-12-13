use super::*;

fn catalog() -> PointerCatalog {
    let xorb = "1".repeat(64);
    let shard = "2".repeat(64);
    let file = "3".repeat(64);
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_xorb(
            xorb.clone(),
            XorbCatalogEntry::new(
                100,
                "4".repeat(64),
                vec![XorbChunkEntry::new("5".repeat(64), 9)],
            ),
        )
        .unwrap();
    catalog
        .insert_shard(shard.clone(), ShardCatalogEntry::new(50, vec![xorb]))
        .unwrap();
    catalog
        .insert_file(file, FileCatalogEntry::new(9, shard))
        .unwrap();
    catalog
}

fn delta_with_base_xorb() -> PointerCatalog {
    let xorb = "1".repeat(64);
    let shard = "6".repeat(64);
    let file = "7".repeat(64);
    let mut delta = PointerCatalog::new();
    delta
        .insert_shard(shard.clone(), ShardCatalogEntry::new(60, vec![xorb]))
        .unwrap();
    delta
        .insert_file(file, FileCatalogEntry::new(10, shard))
        .unwrap();
    delta
}

#[test]
fn catalog_round_trip_preserves_dependency_closure() {
    let expected = catalog();
    let encoded = expected.encode().unwrap();
    assert_eq!(PointerCatalog::decode(&encoded).unwrap(), expected);
}

#[test]
fn catalog_rejects_missing_xorb_dependency() {
    let mut catalog = catalog();
    catalog.xorbs.clear();
    assert!(catalog.encode().is_err());
}

#[test]
fn delta_round_trip_allows_base_owned_dependencies() {
    let expected = delta_with_base_xorb();
    let encoded = expected.encode_delta().unwrap();
    assert_eq!(PointerCatalog::decode_delta(&encoded).unwrap(), expected);
}

#[test]
fn apply_resolves_dependencies_from_the_base_catalog() {
    let mut current = catalog();
    current.apply(&delta_with_base_xorb()).unwrap();
    assert!(current.files.contains_key(&"7".repeat(64)));
}

#[test]
fn apply_rejects_dependency_absent_from_delta_and_base() {
    let mut current = PointerCatalog::new();
    assert!(current.apply(&delta_with_base_xorb()).is_err());
}

#[test]
fn visible_assembly_rejects_unresolved_dependencies_at_finish() {
    let mut assembly = PointerCatalogAssembly::new(PointerCatalog::new());
    assembly.apply(&delta_with_base_xorb()).unwrap();
    assert!(assembly.finish().is_err());
}

#[test]
fn apply_allows_new_file_mapping_but_not_new_size() {
    let mut current = catalog();
    let file = "3".repeat(64);
    let mut remap = catalog();
    remap
        .files
        .insert(file.clone(), FileCatalogEntry::new(9, "2".repeat(64)));
    current.apply(&remap).unwrap();
    remap
        .files
        .insert(file, FileCatalogEntry::new(10, "2".repeat(64)));
    assert!(current.apply(&remap).is_err());
}
