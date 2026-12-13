use super::*;

fn hash_from_seed(seed: u64) -> MerkleHash {
    MerkleHash::from([
        seed,
        seed.wrapping_mul(31),
        seed.wrapping_mul(97),
        seed.wrapping_mul(127),
    ])
}

#[test]
fn bloom_no_false_negatives() {
    let file_hashes: Vec<MerkleHash> = (1..=100).map(hash_from_seed).collect();
    let chunk_hashes: Vec<MerkleHash> = (200..=500).map(hash_from_seed).collect();

    let bloom = ShardBloom::build(&file_hashes, &chunk_hashes);

    for h in &file_hashes {
        assert!(bloom.maybe_contains_file(h), "false negative on file hash");
    }
    for h in &chunk_hashes {
        assert!(
            bloom.maybe_contains_chunk(h),
            "false negative on chunk hash"
        );
    }
}

#[test]
fn bloom_encode_decode_round_trip() {
    let file_hashes: Vec<MerkleHash> = (1..=50).map(hash_from_seed).collect();
    let chunk_hashes: Vec<MerkleHash> = (100..=200).map(hash_from_seed).collect();

    let bloom = ShardBloom::build(&file_hashes, &chunk_hashes);
    let encoded = bloom.encode();
    let decoded = ShardBloom::decode(&encoded).expect("decode should succeed");

    // Verify no false negatives after round-trip.
    for h in &file_hashes {
        assert!(decoded.maybe_contains_file(h));
    }
    for h in &chunk_hashes {
        assert!(decoded.maybe_contains_chunk(h));
    }
}

#[test]
fn bloom_empty_inputs() {
    let bloom = ShardBloom::build(&[], &[]);
    let encoded = bloom.encode();
    let decoded = ShardBloom::decode(&encoded).expect("decode should succeed");

    // Non-existent hash should (almost certainly) return false on empty bloom.
    let absent = hash_from_seed(999);
    assert!(!decoded.maybe_contains_file(&absent));
    assert!(!decoded.maybe_contains_chunk(&absent));
}

#[test]
fn bloom_decode_rejects_bad_magic() {
    let mut data = ShardBloom::build(&[], &[]).encode();
    data[0] = b'X';
    assert!(ShardBloom::decode(&data).is_err());
}

#[test]
fn bloom_decode_rejects_truncated_data() {
    assert!(ShardBloom::decode(&[]).is_err());
    assert!(ShardBloom::decode(&[0u8; 10]).is_err());
}

#[test]
fn bloom_file_and_chunk_are_independent() {
    let file_hashes: Vec<MerkleHash> = (1..=10).map(hash_from_seed).collect();
    let chunk_hashes: Vec<MerkleHash> = (1000..=1010).map(hash_from_seed).collect();

    let bloom = ShardBloom::build(&file_hashes, &chunk_hashes);

    // File hashes should not necessarily appear in chunk bloom and vice versa.
    // We can't guarantee false negatives on the *other* bloom, but we can
    // verify the inserted set is correct.
    for h in &file_hashes {
        assert!(bloom.maybe_contains_file(h));
    }
    for h in &chunk_hashes {
        assert!(bloom.maybe_contains_chunk(h));
    }
}
