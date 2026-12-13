use super::*;

fn hash_from_seed(seed: u64) -> MerkleHash {
    MerkleHash::from([seed, seed.wrapping_mul(31), seed.wrapping_mul(97), seed])
}

#[test]
fn encode_content_key_starts_with_prefix_byte() {
    let hash = hash_from_seed(1);
    let encoded = encode_content_key(&hash);
    assert_eq!(encoded.len(), CONTENT_KEY_LEN);
    assert_eq!(encoded[0], PREFIX_CONTENT);
}

#[test]
fn encode_decode_content_key_round_trip() {
    for seed in [0u64, 1, 42, u64::MAX] {
        let hash = hash_from_seed(seed);
        let encoded = encode_content_key(&hash);
        let decoded = decode_content_key(&encoded).expect("round-trip decode");
        assert_eq!(decoded, hash, "round-trip mismatch at seed {seed}");
    }
}

#[test]
fn decode_content_key_rejects_wrong_length() {
    let err = decode_content_key(&[PREFIX_CONTENT; 10]).expect_err("short key should fail");
    let msg = format!("{err}");
    assert!(
        msg.contains("33-byte"),
        "reason should name the invariant: {msg}"
    );
}

#[test]
fn decode_content_key_rejects_wrong_prefix() {
    let mut bad = [0u8; CONTENT_KEY_LEN];
    bad[0] = PREFIX_SYSTEM;
    let err = decode_content_key(&bad).expect_err("system prefix must not decode as content");
    let msg = format!("{err}");
    assert!(
        msg.contains("content-key prefix"),
        "reason should identify prefix mismatch: {msg}"
    );
}

#[test]
fn committed_chunk_head_key_round_trips_without_colliding_with_history() {
    let hash = hash_from_seed(41);
    let head = encode_committed_chunk_head_key(&hash);
    let history = encode_committed_chunk_key(&hash, &[7; 32]);

    assert_eq!(decode_committed_chunk_head_key(&head).unwrap(), hash);
    assert_eq!(head[0], PREFIX_COMMITTED_HEAD);
    assert_eq!(history[0], PREFIX_COMMITTED);
    assert_ne!(head.as_slice(), history.as_slice());
}

#[test]
fn encode_system_key_starts_with_system_prefix_and_sys_literal() {
    let key = encode_system_key(SYS_GC_GENERATION);
    assert_eq!(key[0], PREFIX_SYSTEM);
    assert_eq!(&key[1..5], b"sys:");
    assert_eq!(&key[5..], SYS_GC_GENERATION.as_bytes());
}

#[test]
fn encode_system_key_never_collides_with_content_length() {
    // A content key is always exactly 33 bytes starting with 0x01.
    // A system key can be any length but starts with 0xFF; even if
    // a system name were chosen such that the total length hit 33,
    // the leading byte differs — no collision is possible.
    let sys_33 = encode_system_key(&"x".repeat(28)); // 1 + 4 + 28 = 33
    assert_eq!(sys_33.len(), CONTENT_KEY_LEN);
    assert_ne!(sys_33[0], PREFIX_CONTENT);
}

#[test]
fn encode_system_key_covers_all_named_constants() {
    // Smoke-test that every reserved `sys:*` name encodes cleanly.
    for name in [
        SYS_GC_GENERATION,
        SYS_EPOCH,
        SYS_CREATED_AT,
        SYS_FORMAT_VERSION,
    ] {
        let key = encode_system_key(name);
        assert!(key.len() > 5);
        assert_eq!(key[0], PREFIX_SYSTEM);
    }
}
