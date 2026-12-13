use super::*;

fn oid(value: u8) -> [u8; 20] {
    [value; 20]
}

fn hash(value: u8) -> String {
    format!("{value:02x}").repeat(32)
}

#[test]
fn entry_round_trip_normalizes_object_order() {
    let entry = ShallowClosureEntry {
        tip: oid(3),
        depth: 10,
        object_ids: vec![oid(3), oid(1), oid(2), oid(2)],
        shallow: vec![oid(2), oid(2)],
    };
    let bytes = encode_shallow_closure_entry(&entry).expect("encode entry");
    let decoded = decode_shallow_closure_entry(&bytes, "entry").expect("decode entry");
    assert_eq!(decoded.object_ids, vec![oid(1), oid(2), oid(3)]);
    assert_eq!(decoded.shallow, vec![oid(2)]);
}

#[test]
fn descriptor_rejects_stale_entry_path() {
    let descriptor = ShallowClosureDescriptor {
        version: 1,
        generation: 1,
        pack_index_hash: hash(1),
        git_validation_digest: hash(2),
        entries: vec![ShallowClosureEntryRef {
            tip: format!("{:x}", 1).repeat(40),
            depth: 1,
            hash: hash(3),
            path: "metadata/shallow-closure/entries/not-the-hash.bin".to_owned(),
            bytes: ENTRY_HEADER_BYTES as u64,
            object_count: 1,
            boundary_count: 0,
        }],
    };
    assert!(descriptor.validate().is_err());
}

#[test]
fn write_contains_content_addressed_entries() {
    let write = build_shallow_closure_write(
        1,
        hash(1),
        hash(2),
        vec![ShallowClosureEntry {
            tip: oid(1),
            depth: 1,
            object_ids: vec![oid(1)],
            shallow: vec![],
        }],
    )
    .expect("build write");
    assert_eq!(write.entries.len(), 1);
    let reference = &write.entries[0].reference;
    assert!(reference.path.ends_with(&format!("{}.bin", reference.hash)));
    let decoded = serde_json::from_slice::<ShallowClosureDescriptor>(&write.descriptor_bytes)
        .expect("descriptor");
    assert!(decoded.validate().is_ok());
}

#[test]
fn rebind_preserves_content_addressed_entries() {
    let write = build_shallow_closure_write(
        1,
        hash(1),
        hash(2),
        vec![ShallowClosureEntry {
            tip: oid(1),
            depth: 1,
            object_ids: vec![oid(1)],
            shallow: vec![],
        }],
    )
    .expect("build write");
    let descriptor = decode_shallow_closure_descriptor(&write.descriptor_bytes, "descriptor")
        .expect("decode descriptor");

    let rebound =
        rebind_shallow_closure_write(&descriptor, 2, hash(3), hash(4)).expect("rebind write");
    assert!(rebound.entries.is_empty());
    let decoded = decode_shallow_closure_descriptor(&rebound.descriptor_bytes, "descriptor")
        .expect("decode rebound descriptor");
    assert_eq!(decoded.generation, 2);
    assert_eq!(decoded.pack_index_hash, hash(3));
    assert_eq!(decoded.git_validation_digest, hash(4));
    assert_eq!(decoded.entries, descriptor.entries);
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn storage_round_trip_rejects_a_stale_descriptor_and_corrupt_entry() {
    let store =
        crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let router = crab_storage::StoreLayout::new(store.clone(), "org/repo".to_owned());
    let write = build_shallow_closure_write(
        7,
        hash(1),
        hash(2),
        vec![ShallowClosureEntry {
            tip: oid(1),
            depth: 1,
            object_ids: vec![oid(1), oid(2)],
            shallow: vec![oid(1)],
        }],
    )
    .expect("build write");
    upload_shallow_closure(&store, &router, &hash(2), &write)
        .await
        .expect("upload closure");
    let rebound = rebind_shallow_closure_write(&descriptor(&write), 8, hash(3), hash(4))
        .expect("rebind closure");
    upload_shallow_closure(&store, &router, &hash(4), &rebound)
        .await
        .expect("upload rebound closure");
    let descriptor = load_shallow_closure_descriptor(
        &store,
        &router,
        &hash(2),
        7,
        &hash(1),
        DEFAULT_MAX_SHALLOW_CLOSURE_DESCRIPTOR_BYTES,
    )
    .await
    .expect("load descriptor")
    .expect("descriptor exists");
    assert!(
        load_shallow_closure_descriptor(
            &store,
            &router,
            &hash(2),
            8,
            &hash(1),
            DEFAULT_MAX_SHALLOW_CLOSURE_DESCRIPTOR_BYTES,
        )
        .await
        .is_err()
    );

    let reference = &descriptor.entries[0];
    store
        .put_overwrite(
            &router.repo_path(&reference.path),
            bytes::Bytes::from_static(b"corrupt"),
        )
        .await
        .expect("corrupt entry fixture");
    assert!(
        load_shallow_closure_entry(
            &store,
            &router,
            reference,
            DEFAULT_MAX_SHALLOW_CLOSURE_ENTRY_BYTES,
        )
        .await
        .is_err()
    );
}

#[cfg(feature = "storage")]
fn descriptor(write: &ShallowClosureWrite) -> ShallowClosureDescriptor {
    decode_shallow_closure_descriptor(&write.descriptor_bytes, "descriptor")
        .expect("decode descriptor")
}
