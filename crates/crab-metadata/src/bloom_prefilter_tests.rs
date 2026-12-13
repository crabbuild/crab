use std::sync::Arc;

use bytes::Bytes;
use object_store::memory::InMemory;

use super::*;
use crab_xet::shard_bloom::ShardBloom;

fn hash_from_seed(seed: u64) -> MerkleHash {
    MerkleHash::from([
        seed,
        seed.wrapping_mul(31),
        seed.wrapping_mul(97),
        seed.wrapping_mul(127),
    ])
}

fn memory_store() -> Store {
    Store::new(Arc::new(InMemory::new()))
}

/// Build a synthetic shard body: a deterministic payload followed by a
/// canonical v1 bloom trailer constructed from the provided hashes.
fn make_bloom_shard(file_hashes: &[MerkleHash], chunk_hashes: &[MerkleHash]) -> Bytes {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"synthetic-shard-body-v1");
    let bloom_offset = buf.len() as u64;
    let bloom = ShardBloom::build(file_hashes, chunk_hashes);
    buf.extend_from_slice(&bloom.encode());
    buf.extend_from_slice(&bloom_offset.to_le_bytes());
    buf.extend_from_slice(SHARD_V1_MAGIC);
    Bytes::from(buf)
}

/// Build a synthetic v1 shard (no bloom trailer).
fn make_v1_shard() -> Bytes {
    Bytes::from_static(b"synthetic-v1-shard-no-bloom-here")
}

#[tokio::test]
async fn file_bloom_detects_absent_hash() {
    let store = memory_store();
    let path = Path::from("shards/test-absent");
    let present: Vec<MerkleHash> = (1..=20).map(hash_from_seed).collect();
    let shard = make_bloom_shard(&present, &[]);
    store.put(&path, shard).await.unwrap();

    // A hash that was never inserted — bloom should report absent.
    let absent = hash_from_seed(9999);
    let result = check_shard_file_bloom(&store, &path, &absent)
        .await
        .unwrap();
    assert_eq!(result, BloomCheck::DefinitelyAbsent);
}

#[tokio::test]
async fn file_bloom_set_downloads_only_when_any_hash_may_match() {
    let store = memory_store();
    let path = Path::from("shards/test-file-set");
    let present = hash_from_seed(7);
    store
        .put(&path, make_bloom_shard(&[present], &[]))
        .await
        .unwrap();

    let absent = std::collections::HashSet::from([hash_from_seed(8), hash_from_seed(9)]);
    assert_eq!(
        check_shard_file_bloom_any(&store, &path, &absent)
            .await
            .unwrap(),
        BloomCheck::DefinitelyAbsent
    );
    let mixed = std::collections::HashSet::from([hash_from_seed(8), present]);
    assert_eq!(
        check_shard_file_bloom_any(&store, &path, &mixed)
            .await
            .unwrap(),
        BloomCheck::PossiblyPresent
    );
}

#[tokio::test]
async fn file_bloom_reports_present_for_inserted_hash() {
    let store = memory_store();
    let path = Path::from("shards/test-present");
    let present: Vec<MerkleHash> = (1..=20).map(hash_from_seed).collect();
    let shard = make_bloom_shard(&present, &[]);
    store.put(&path, shard).await.unwrap();

    let result = check_shard_file_bloom(&store, &path, &present[7])
        .await
        .unwrap();
    // No false negatives: must be PossiblyPresent.
    assert_eq!(result, BloomCheck::PossiblyPresent);
}

#[tokio::test]
async fn v1_shard_returns_no_bloom() {
    let store = memory_store();
    let path = Path::from("shards/test-v1");
    store.put(&path, make_v1_shard()).await.unwrap();

    let result = check_shard_file_bloom(&store, &path, &hash_from_seed(1))
        .await
        .unwrap();
    assert_eq!(result, BloomCheck::NoBloom);
}

#[tokio::test]
async fn chunk_bloom_detects_absent_set() {
    let store = memory_store();
    let path = Path::from("shards/chunks-absent");
    let chunk_hashes: Vec<MerkleHash> = (100..=200).map(hash_from_seed).collect();
    let shard = make_bloom_shard(&[], &chunk_hashes);
    store.put(&path, shard).await.unwrap();

    let query: std::collections::HashSet<MerkleHash> = (9000..=9010).map(hash_from_seed).collect();
    let result = check_shard_chunk_bloom(&store, &path, &query)
        .await
        .unwrap();
    assert_eq!(result, BloomCheck::DefinitelyAbsent);
}

#[tokio::test]
async fn chunk_bloom_reports_present_when_any_match() {
    let store = memory_store();
    let path = Path::from("shards/chunks-present");
    let chunk_hashes: Vec<MerkleHash> = (100..=200).map(hash_from_seed).collect();
    let shard = make_bloom_shard(&[], &chunk_hashes);
    store.put(&path, shard).await.unwrap();

    let mut query: std::collections::HashSet<MerkleHash> =
        (9000..=9010).map(hash_from_seed).collect();
    query.insert(chunk_hashes[50]);

    let result = check_shard_chunk_bloom(&store, &path, &query)
        .await
        .unwrap();
    assert_eq!(result, BloomCheck::PossiblyPresent);
}

#[tokio::test]
async fn oversized_bloom_falls_back_to_no_bloom() {
    // Build a bloom with more than MAX_BLOOM_RANGE_BYTES of data.
    // At 10 bits per element, we need > 4096 bytes = 32768 bits =>
    // > ~3277 elements. Use 5000 to be safely over the threshold.
    let store = memory_store();
    let path = Path::from("shards/test-oversized");
    let many: Vec<MerkleHash> = (0..5000).map(hash_from_seed).collect();
    let shard = make_bloom_shard(&many, &[]);
    store.put(&path, shard).await.unwrap();

    let result = check_shard_file_bloom(&store, &path, &hash_from_seed(999_999))
        .await
        .unwrap();
    // Bloom section is too large — we bail out and let the caller
    // download the full shard.
    assert_eq!(result, BloomCheck::NoBloom);
}

#[tokio::test]
async fn shard_smaller_than_trailer_returns_no_bloom() {
    let store = memory_store();
    let path = Path::from("shards/tiny");
    store.put(&path, Bytes::from_static(b"xx")).await.unwrap();

    let result = check_shard_file_bloom(&store, &path, &hash_from_seed(1))
        .await
        .unwrap();
    assert_eq!(result, BloomCheck::NoBloom);
}
