use super::*;

fn catalog(xorb_count: usize, chunks_per_xorb: usize) -> PointerCatalog {
    let mut catalog = PointerCatalog::new();
    let mut xorbs = Vec::new();
    for index in 0..xorb_count {
        let xorb = format!("{index:064x}");
        let chunks = (0..chunks_per_xorb)
            .map(|chunk| XorbChunkEntry::new(format!("{chunk:064x}"), 7))
            .collect();
        catalog
            .insert_xorb(
                xorb.clone(),
                XorbCatalogEntry::new(100, "a".repeat(64), chunks),
            )
            .unwrap();
        xorbs.push(xorb);
    }
    let shard = "b".repeat(64);
    catalog
        .insert_shard(shard.clone(), ShardCatalogEntry::new(50, xorbs))
        .unwrap();
    catalog
        .insert_file("c".repeat(64), FileCatalogEntry::new(7, shard))
        .unwrap();
    catalog
}

#[test]
fn literal_column_splits_and_materializes_every_exact_row() {
    let mut catalog = PointerCatalog::new();
    for index in 0..2000 {
        catalog
            .insert_literal(format!("{index:040x}"), 100 + index % 156)
            .unwrap();
    }
    let bytes = catalog.encode_delta().unwrap();
    let descriptor = Descriptor::decode(&bytes).unwrap();
    assert!(descriptor.literals.as_ref().unwrap().height > 0);
    assert_eq!(PointerCatalog::decode_delta(&bytes).unwrap(), catalog);
}

#[test]
fn nested_chunk_and_shard_directories_round_trip_without_growing_the_descriptor() {
    for (xorbs, chunks) in [(1, 2000), (2000, 1)] {
        let catalog = catalog(xorbs, chunks);
        let bytes = catalog.encode().unwrap();
        let descriptor = Descriptor::decode(&bytes).unwrap();
        assert!(json(&descriptor).unwrap().len() < MAX_DESCRIPTOR_BYTES);
        assert_eq!(PointerCatalog::decode(&bytes).unwrap(), catalog);
    }
}

#[test]
fn chunk_index_selects_first_occurrence_in_lowest_xorb() {
    let mut catalog = catalog(2, 3);
    let xorb = catalog.xorbs.get_mut(&"0".repeat(64)).unwrap();
    xorb.chunks.push(xorb.chunks[0].clone());
    let bytes = catalog.encode().unwrap();
    let descriptor = Descriptor::decode(&bytes).unwrap();
    let body = &bytes[..descriptor.body_bytes as usize];
    let rows = crate::pages::scan(
        body,
        &descriptor.chunks.unwrap(),
        Kind::CatalogChunks,
        "chunks",
        &mut BTreeMap::new(),
    )
    .unwrap();
    assert!(rows.iter().all(|(_, value)| value[..32] == [0; 32]));
    assert_eq!(&rows[0].1[32..36], &0u32.to_be_bytes());
    assert_eq!(rows.len(), 3);
}

#[test]
fn catalogs_reject_tampering_and_truncated_descriptors() {
    let bytes = catalog(2, 3).encode().unwrap();
    let mut tampered = bytes.to_vec();
    tampered[14] ^= 1;
    assert!(PointerCatalog::decode(&tampered).is_err());
    for length in [0, 7, 11, bytes.len() - 1] {
        assert!(PointerCatalog::decode(&bytes[..length]).is_err());
    }
}

#[test]
fn resigned_chunk_index_cannot_disagree_with_xorb_order() {
    let bytes = catalog(2, 3).encode().unwrap();
    let mut descriptor = Descriptor::decode(&bytes).unwrap();
    let root = descriptor.chunks.as_mut().unwrap();
    assert_eq!(root.height, 0);
    let mut body = bytes[..descriptor.body_bytes as usize].to_vec();
    let start = root.offset as usize;
    // First row: page header, key, value length, then xorb identity.
    body[start + 14 + 32 + 4] ^= 1;
    root.hash = *blake3::hash(&body[start..start + root.bytes as usize]).as_bytes();
    descriptor.body_hash = *blake3::hash(&body).as_bytes();
    let header = json(&descriptor).unwrap();
    body.extend_from_slice(&header);
    crate::pages::put_u32(&mut body, header.len()).unwrap();
    body.extend_from_slice(MAGIC);
    assert!(PointerCatalog::decode(&body).is_err());
}

#[test]
fn empty_catalog_is_canonical_and_retired_json_is_rejected() {
    let catalog = PointerCatalog::new();
    assert_eq!(
        PointerCatalog::decode(&catalog.encode().unwrap()).unwrap(),
        catalog
    );
    assert!(PointerCatalog::decode(&serde_json::to_vec(&catalog).unwrap()).is_err());
}

#[test]
fn binary_catalog_keys_reject_case_aliases() {
    let mut catalog = catalog(1, 1);
    let file = catalog.files.remove(&"c".repeat(64)).unwrap();
    catalog.files.insert("C".repeat(64), file);
    assert!(catalog.encode().is_err());
}

#[test]
fn later_file_binding_preserves_immutable_descriptor_conflicts() {
    let mut base = catalog(1, 1);
    let file = "c".repeat(64);
    let shard = "d".repeat(64);
    let mut delta = PointerCatalog::new();
    delta
        .insert_shard(
            shard.clone(),
            ShardCatalogEntry::new(90, vec!["0".repeat(64)]),
        )
        .unwrap();
    delta
        .insert_file(file.clone(), FileCatalogEntry::new(7, shard.clone()))
        .unwrap();
    let delta = PointerCatalog::decode_delta(&delta.encode_delta().unwrap()).unwrap();
    base.apply(&delta).unwrap();
    let base = PointerCatalog::decode(&base.encode().unwrap()).unwrap();
    assert_eq!(base.files[&file].shard_hash(), shard);
    for replace_shard in [false, true] {
        let mut conflict = PointerCatalog::new();
        if replace_shard {
            conflict
                .insert_shard(
                    shard.clone(),
                    ShardCatalogEntry::new(91, vec!["0".repeat(64)]),
                )
                .unwrap();
        } else {
            conflict
                .insert_xorb(
                    "0".repeat(64),
                    XorbCatalogEntry::new(
                        101,
                        "a".repeat(64),
                        vec![XorbChunkEntry::new("0".repeat(64), 7)],
                    ),
                )
                .unwrap();
        }
        let conflict = PointerCatalog::decode_delta(&conflict.encode_delta().unwrap()).unwrap();
        assert!(base.clone().apply(&conflict).is_err());
    }
}
