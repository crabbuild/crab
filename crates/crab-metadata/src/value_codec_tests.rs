use super::*;

fn hash_from_seed(seed: u64) -> MerkleHash {
    MerkleHash::from([seed, seed.wrapping_mul(31), seed.wrapping_mul(97), seed])
}

fn xorb_ref_for(seed: u64, chunk_index: u32, uncompressed_size: u32) -> XorbRef {
    XorbRef {
        xorb_hash: hash_from_seed(seed),
        chunk_index,
        uncompressed_size,
    }
}

#[test]
fn file_index_value_round_trips_shard_hash() {
    let shard_hash = hash_from_seed(42);
    let encoded = encode_file_index_value(&shard_hash);

    assert_eq!(encoded.len(), FILE_INDEX_VALUE_LEN);
    assert_eq!(
        decode_file_index_value(&encoded).expect("decode file-index value"),
        shard_hash
    );
}

#[test]
fn file_index_value_rejects_wrong_length() {
    let err = decode_file_index_value(&[0u8; 10]).expect_err("short value must fail");
    let msg = format!("{err}");

    assert!(
        msg.contains("32-byte shard_hash"),
        "reason should name the invariant: {msg}"
    );
}

#[test]
fn committed_file_record_round_trips_generation_anchor() {
    let record = CommittedFileRecord {
        recipe_hash: [7; 32],
        shard_hash: hash_from_seed(42),
        committed_generation: 19,
        shard_index_hash: hash_from_seed(43),
    };

    let encoded = encode_committed_file_record(&record);

    assert_eq!(decode_committed_file_record(&encoded).unwrap(), record);
}

#[test]
fn committed_file_record_rejects_legacy_value() {
    let error = decode_committed_file_record(&[0; FILE_INDEX_VALUE_LEN]).unwrap_err();

    assert!(error.to_string().contains("105-byte"));
}

#[test]
fn chunk_index_value_round_trips_xorb_ref() {
    let xorb_ref = xorb_ref_for(99, 7, 4096);
    let encoded = encode_chunk_index_value(&xorb_ref);

    assert_eq!(encoded.len(), CHUNK_INDEX_VALUE_LEN);
    assert_eq!(
        decode_chunk_index_value(&encoded).expect("decode chunk-index value"),
        xorb_ref
    );
}

#[test]
fn chunk_index_value_uses_little_endian_u32_fields() {
    let xorb_ref = xorb_ref_for(11, 0x0102_0304, 0x0506_0708);
    let encoded = encode_chunk_index_value(&xorb_ref);

    assert_eq!(&encoded[32..36], &[0x04, 0x03, 0x02, 0x01]);
    assert_eq!(&encoded[36..40], &[0x08, 0x07, 0x06, 0x05]);
}

#[test]
fn chunk_index_value_rejects_wrong_length() {
    let err = decode_chunk_index_value(&[0u8; 10]).expect_err("short value must fail");
    let msg = format!("{err}");

    assert!(
        msg.contains("40-byte xorb_ref"),
        "reason should name the invariant: {msg}"
    );
}

#[test]
fn u32_system_value_round_trips_little_endian() {
    let encoded = encode_u32_system_value(0x0102_0304);

    assert_eq!(encoded, [0x04, 0x03, 0x02, 0x01]);
    assert_eq!(
        decode_u32_system_value(&encoded).expect("decode u32 sys value"),
        0x0102_0304
    );
}

#[test]
fn u32_system_value_rejects_wrong_length() {
    let err = decode_u32_system_value(&[0u8; 3]).expect_err("short value must fail");
    let msg = format!("{err}");

    assert!(
        msg.contains("expected 4-byte u32 LE"),
        "reason should name the invariant: {msg}"
    );
}

#[test]
fn u64_system_value_round_trips_little_endian() {
    let encoded = encode_u64_system_value(0x0102_0304_0506_0708);

    assert_eq!(encoded, [0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01]);
    assert_eq!(
        decode_u64_system_value(&encoded).expect("decode u64 sys value"),
        0x0102_0304_0506_0708
    );
}

#[test]
fn u64_system_value_rejects_wrong_length() {
    let err = decode_u64_system_value(&[0u8; 7]).expect_err("short value must fail");
    let msg = format!("{err}");

    assert!(
        msg.contains("expected 8-byte u64 LE"),
        "reason should name the invariant: {msg}"
    );
}

#[test]
fn gc_generation_value_preserves_error_wording() {
    let encoded = encode_gc_generation_value(42);

    assert_eq!(
        decode_gc_generation_value(&encoded).expect("decode gc generation"),
        42
    );

    let err = decode_gc_generation_value(&[0u8; 7]).expect_err("short value must fail");
    let msg = format!("{err}");
    assert!(
        msg.contains("expected 8-byte gc_generation"),
        "reason should name the invariant: {msg}"
    );
}
