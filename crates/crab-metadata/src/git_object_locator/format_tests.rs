use super::*;

fn hash(seed: u64) -> MerkleHash {
    MerkleHash::from([seed, seed + 1, seed + 2, seed + 3])
}

#[test]
fn object_row_binds_one_dense_ordinal_to_one_exact_pack_range() {
    let oid = [0x11; 20];
    let location = StoredObjectLocation {
        ordinal: 0x0102_0304,
        pack_slot: 0x0102_0304_0506_0708,
        pack_offset: 0x1112_1314_1516_1718,
        entry_len: 0x2122_2324_2526_2728,
        crc32: 0x3132_3334,
        metadata: GitObjectMetadata {
            kind: Some(GitObjectKind::Blob),
            logical_size: Some(0x4142_4344_4546_4748),
            delta_base_oid: Some([0x51; 20]),
        },
    };

    let key = object_key(&oid);
    let value = encode_object_location(location);

    assert_eq!(key.len(), 21);
    assert_eq!(key[0], OBJECT_FAMILY);
    assert_eq!(&key[1..], &oid);
    assert_eq!(value.len(), 64);
    assert_eq!(&value[..4], &location.ordinal.to_be_bytes());
    assert_eq!(&value[4..12], &location.pack_slot.to_be_bytes());
    assert_eq!(&value[12..20], &location.pack_offset.to_be_bytes());
    assert_eq!(&value[20..28], &location.entry_len.to_be_bytes());
    assert_eq!(&value[28..32], &location.crc32.to_be_bytes());
    assert_eq!(value[32], 0b111);
    assert_eq!(value[33], 3);
    assert_eq!(
        &value[34..42],
        &location
            .metadata
            .logical_size
            .expect("logical size")
            .to_be_bytes()
    );
    assert_eq!(&value[42..62], &[0x51; 20]);
    assert_eq!(&value[62..], &[0, 0]);
    assert_eq!(decode_object_key(&key), Some(oid));
    assert_eq!(decode_object_location(&value), Some(location));
    assert_eq!(
        decode_ordinal_key(&ordinal_key(location.ordinal)),
        Some(location.ordinal)
    );
}

#[test]
fn ordinal_metadata_row_round_trips_without_reinterpreting_ordinal_rows() {
    let metadata = GitObjectMetadata {
        kind: Some(GitObjectKind::Tag),
        logical_size: Some(0x0102_0304_0506_0708),
        delta_base_oid: Some([0x51; 20]),
    };
    let key = ordinal_metadata_key(0x0102_0304);
    let value = encode_object_metadata(metadata);

    assert_eq!(key[0], ORDINAL_METADATA_FAMILY);
    assert_eq!(&key[1..], &0x0102_0304_u32.to_be_bytes());
    assert_eq!(value.len(), ORDINAL_METADATA_VALUE_LEN);
    assert_eq!(value[0], 0b111);
    assert_eq!(value[1], 4);
    assert_eq!(&value[2..10], &0x0102_0304_0506_0708_u64.to_be_bytes());
    assert_eq!(&value[10..30], &[0x51; 20]);
    assert_eq!(decode_ordinal_metadata_key(&key), Some(0x0102_0304));
    assert_eq!(decode_object_metadata(&value), Some(metadata));
    assert_eq!(
        decode_object_metadata(&[0; ORDINAL_METADATA_VALUE_LEN]),
        Some(Default::default())
    );
    assert_eq!(ordinal_key(0x0102_0304)[0], ORDINAL_FAMILY);
}

#[test]
fn pack_membership_key_binds_one_oid_to_one_pack_slot_and_ordinal() {
    let oid = [0x61; 20];
    let pack_slot = 0x0102_0304_0506_0708;
    let ordinal = 0x0102_0304;
    let key = pack_object_key(pack_slot, &oid).expect("valid pack slot");

    assert_eq!(key.len(), PACK_OBJECT_KEY_LEN);
    assert_eq!(key[0], PACK_OBJECT_FAMILY);
    assert_eq!(decode_pack_object_key(&key), Some((pack_slot, oid)));
    assert_eq!(
        decode_pack_object_ordinal(&encode_pack_object_ordinal(ordinal)),
        Some(ordinal)
    );
    assert_eq!(pack_object_key(0, &oid), None);
    assert_eq!(decode_pack_object_key(&PACK_OBJECT_INDEX_MARKER_KEY), None);
    assert_eq!(PACK_OBJECT_INDEX_REBUILDING_VALUE, [0]);
    assert_eq!(PACK_OBJECT_INDEX_MARKER_VALUE, [1]);
}

#[test]
fn metadata_rejects_unknown_fingerprint_slot_zero_and_invalid_coverage_flag() {
    let valid = LocatorMetadata::empty();
    let mut bytes = encode_metadata(valid);
    bytes[0] = b'X';
    assert_eq!(decode_metadata(&bytes), None);
    let mut bytes = encode_metadata(valid);
    bytes[8..16].fill(0);
    assert_eq!(decode_metadata(&bytes), None);
    let mut bytes = encode_metadata(valid);
    bytes[24] = 2;
    assert_eq!(decode_metadata(&bytes), None);
}

#[test]
fn metadata_requires_zero_absent_coverage_and_nonzero_present_generation() {
    let mut absent = encode_metadata(LocatorMetadata::empty());
    absent[69] = 1;
    assert_eq!(decode_metadata(&absent), None);

    let present = LocatorMetadata {
        next_pack_slot: 9,
        next_object_ordinal: 4,
        identity: Some(GitObjectCatalogIdentity {
            generation: 7,
            pack_index_hash: hash(3),
            object_count: 4,
            catalog_digest: hash(5),
        }),
    };
    assert_eq!(decode_metadata(&encode_metadata(present)), Some(present));

    let mut zero_generation = encode_metadata(present);
    zero_generation[25..33].fill(0);
    assert_eq!(decode_metadata(&zero_generation), None);

    let mut mismatched_count = encode_metadata(present);
    mismatched_count[65..69].copy_from_slice(&5_u32.to_be_bytes());
    assert_eq!(decode_metadata(&mismatched_count), None);
}

#[test]
fn compact_decoders_reject_wrong_lengths_zero_slots_and_invalid_ranges() {
    assert_eq!(decode_object_key(&[OBJECT_FAMILY; 20]), None);
    assert_eq!(decode_pack_key(&[PACK_FAMILY; 8]), None);
    assert_eq!(pack_key(0), None);

    let mut object = encode_object_location(StoredObjectLocation {
        ordinal: 0,
        pack_slot: 1,
        pack_offset: 12,
        entry_len: 20,
        crc32: 4,
        metadata: GitObjectMetadata::default(),
    });
    object[4..12].fill(0);
    assert_eq!(decode_object_location(&object), None);
    object[4..12].copy_from_slice(&1_u64.to_be_bytes());
    object[20..28].fill(0);
    assert_eq!(decode_object_location(&object), None);
    object[12..20].copy_from_slice(&u64::MAX.to_be_bytes());
    object[20..28].copy_from_slice(&1_u64.to_be_bytes());
    assert_eq!(decode_object_location(&object), None);
}

#[test]
fn pack_record_is_exact_and_rejects_invalid_generation_or_size() {
    let record = GitPackLocatorRecord {
        pack_id: hash(1),
        committed_generation: 0x0102_0304_0506_0708,
        pack_index_hash: hash(2),
        object_count: 0x1112_1314_1516_1718,
        pack_size: 0x2122_2324_2526_2728,
    };
    let value = encode_pack_record(record);
    assert_eq!(value.len(), PACK_VALUE_LEN);
    assert_eq!(&value[32..40], &record.committed_generation.to_be_bytes());
    assert_eq!(&value[72..80], &record.object_count.to_be_bytes());
    assert_eq!(&value[80..], &record.pack_size.to_be_bytes());
    assert_eq!(decode_pack_record(&value), Some(record));

    let mut invalid = value;
    invalid[32..40].fill(0);
    assert_eq!(decode_pack_record(&invalid), None);
    invalid[32..40].copy_from_slice(&1_u64.to_be_bytes());
    invalid[80..].copy_from_slice(&(MIN_PACK_SIZE - 1).to_be_bytes());
    assert_eq!(decode_pack_record(&invalid), None);
}

#[test]
fn published_pack_binding_snapshot_round_trips_in_slot_order() {
    let identity = GitObjectCatalogIdentity {
        generation: 7,
        pack_index_hash: hash(3),
        object_count: 4,
        catalog_digest: hash(5),
    };
    let bindings = vec![
        (
            9,
            GitPackLocatorRecord {
                pack_id: hash(1),
                committed_generation: 7,
                pack_index_hash: hash(2),
                object_count: 4,
                pack_size: 128,
            },
        ),
        (
            3,
            GitPackLocatorRecord {
                pack_id: hash(2),
                committed_generation: 7,
                pack_index_hash: hash(3),
                object_count: 4,
                pack_size: 128,
            },
        ),
    ];

    let encoded = encode_pack_bindings(identity, 10, &bindings);
    let mut expected = bindings;
    expected.sort_unstable_by_key(|(slot, _)| *slot);
    assert_eq!(decode_pack_bindings(&encoded, identity, 10), Some(expected));
    assert_eq!(decode_pack_bindings(&encoded, identity, 11), None);
}

#[test]
fn location_validation_excludes_pack_header_trailer_and_overflow() {
    assert!(validate_location_for_pack(
        GitObjectLocation {
            pack_offset: 12,
            entry_len: 96,
            crc32: 1,
        },
        128,
    ));
    assert!(!validate_location_for_pack(
        GitObjectLocation {
            pack_offset: 11,
            entry_len: 1,
            crc32: 1,
        },
        128,
    ));
    assert!(!validate_location_for_pack(
        GitObjectLocation {
            pack_offset: u64::MAX,
            entry_len: 1,
            crc32: 1,
        },
        128,
    ));
}
