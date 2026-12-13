use super::*;
use std::sync::Arc;

use crab_xet::shard::ShardWriter;
use crab_xet::shard::{MDBXorbInfo, XorbChunkSequenceEntry, XorbChunkSequenceHeader};

/// Create a deterministic 32-byte hash from a seed byte.
fn hash_from_seed(seed: u8) -> [u8; 32] {
    [seed; 32]
}

fn test_index() -> ChunkIndex {
    ChunkIndex::stub().unwrap()
}

fn make_production_shard_with_xorb(xorb_hash: [u8; 32], chunks: &[([u8; 32], u32)]) -> Vec<u8> {
    let xorb_hash = MerkleHash::from(xorb_hash);
    let mut byte_offset = 0u32;
    let entries: Vec<XorbChunkSequenceEntry> = chunks
        .iter()
        .map(|(chunk_hash, length)| {
            let entry =
                XorbChunkSequenceEntry::new(MerkleHash::from(*chunk_hash), *length, byte_offset);
            byte_offset = byte_offset.checked_add(*length).unwrap();
            entry
        })
        .collect();

    let xorb = Arc::new(MDBXorbInfo {
        metadata: XorbChunkSequenceHeader::new(xorb_hash, chunks.len(), byte_offset),
        chunks: entries,
    });

    let mut writer = ShardWriter::new();
    writer.add_xorb(xorb).unwrap();
    let (bytes, _) = writer.finalize().unwrap();
    bytes
}

fn make_production_shard() -> (Vec<u8>, [u8; 32], [u8; 32], [u8; 32]) {
    let xorb = hash_from_seed(9);
    let chunk_a = hash_from_seed(1);
    let chunk_b = hash_from_seed(2);
    let bytes = make_production_shard_with_xorb(xorb, &[(chunk_a, 100), (chunk_b, 200)]);

    (bytes, chunk_a, chunk_b, xorb)
}

#[test]
fn insert_and_query_round_trip() {
    let idx = test_index();
    let chunk = hash_from_seed(1);
    let xorb = hash_from_seed(0xAA);

    let shard_data = make_production_shard_with_xorb(xorb, &[(chunk, 65536)]);
    let ingested = idx.ingest_shard(&shard_data).unwrap();
    assert_eq!(ingested, 1);

    let result = idx.query_batch(&[chunk]).unwrap();
    assert_eq!(result.known.len(), 1);
    assert!(result.unknown.is_empty());

    let (i, loc) = &result.known[0];
    assert_eq!(*i, 0);
    assert_eq!(loc.xorb_hash, xorb);
    assert_eq!(loc.chunk_index, 0);
    assert_eq!(loc.length, 65536);
}

#[test]
fn ingest_production_shard_round_trip() {
    let idx = test_index();
    let (shard_data, chunk_a, chunk_b, xorb) = make_production_shard();

    let ingested = idx.ingest_shard(&shard_data).unwrap();
    assert_eq!(ingested, 2);

    let result = idx.query_batch(&[chunk_a, chunk_b]).unwrap();
    assert_eq!(result.known.len(), 2);
    assert!(result.unknown.is_empty());
    assert_eq!(result.known[0].1.xorb_hash, xorb);
    assert_eq!(result.known[0].1.chunk_index, 0);
    assert_eq!(result.known[0].1.length, 100);
    assert_eq!(result.known[1].1.xorb_hash, xorb);
    assert_eq!(result.known[1].1.chunk_index, 1);
    assert_eq!(result.known[1].1.length, 200);
}

#[test]
fn query_unknown_hashes() {
    let idx = test_index();
    let unknown1 = hash_from_seed(0xFF);
    let unknown2 = hash_from_seed(0xFE);

    let result = idx.query_batch(&[unknown1, unknown2]).unwrap();
    assert!(result.known.is_empty());
    assert_eq!(result.unknown, vec![0, 1]);
}

#[test]
fn batch_query_mixed_known_unknown() {
    let idx = test_index();
    let chunk_a = hash_from_seed(1);
    let chunk_b = hash_from_seed(2);
    let chunk_unknown = hash_from_seed(99);
    let xorb = hash_from_seed(0xBB);

    let shard_data = make_production_shard_with_xorb(xorb, &[(chunk_a, 100), (chunk_b, 200)]);
    idx.ingest_shard(&shard_data).unwrap();

    let result = idx.query_batch(&[chunk_a, chunk_unknown, chunk_b]).unwrap();

    // Known: indices 0 and 2.
    assert_eq!(result.known.len(), 2);
    assert_eq!(result.known[0].0, 0);
    assert_eq!(result.known[0].1.chunk_index, 0);
    assert_eq!(result.known[0].1.length, 100);
    assert_eq!(result.known[1].0, 2);
    assert_eq!(result.known[1].1.chunk_index, 1);
    assert_eq!(result.known[1].1.length, 200);

    // Unknown: index 1.
    assert_eq!(result.unknown, vec![1]);
}

#[test]
fn len_accuracy() {
    let idx = test_index();
    assert_eq!(idx.len().unwrap(), 0);

    let chunks: Vec<([u8; 32], u32)> = (0..5u8).map(|seed| (hash_from_seed(seed), 64)).collect();
    let shard_data = make_production_shard_with_xorb(hash_from_seed(0xCC), &chunks);
    idx.ingest_shard(&shard_data).unwrap();
    assert_eq!(idx.len().unwrap(), 5);
}

#[test]
fn ingest_empty_shard() {
    let idx = test_index();
    let ingested = idx.ingest_shard(&[]).unwrap();
    assert_eq!(ingested, 0);
    assert_eq!(idx.len().unwrap(), 0);
}

#[test]
fn ingest_rejects_non_production_shard_bytes() {
    let idx = test_index();
    let mut invalid_legacy_fixture = vec![0u8; 72];
    invalid_legacy_fixture[..32].copy_from_slice(&hash_from_seed(1));
    invalid_legacy_fixture[32..64].copy_from_slice(&hash_from_seed(0xAA));

    let err = idx
        .ingest_shard(&invalid_legacy_fixture)
        .expect_err("legacy fixture bytes must not ingest");

    assert!(err.to_string().contains("failed to parse production shard"));
    assert_eq!(idx.len().unwrap(), 0);
}

#[test]
fn rebuild_from_shards_directory() {
    let dir = tempfile::tempdir().unwrap();
    let shard_dir = dir.path();

    // Write two shard files using the service cache layout: shards/{prefix}/{hash}.
    let shard1 = make_production_shard_with_xorb(hash_from_seed(0xAA), &[(hash_from_seed(1), 100)]);
    std::fs::create_dir_all(shard_dir.join("aa")).unwrap();
    std::fs::write(shard_dir.join("aa").join("shard1"), &shard1).unwrap();

    let shard2 = make_production_shard_with_xorb(
        hash_from_seed(0xBB),
        &[(hash_from_seed(2), 200), (hash_from_seed(3), 300)],
    );
    std::fs::create_dir_all(shard_dir.join("bb")).unwrap();
    std::fs::write(shard_dir.join("bb").join("shard2"), &shard2).unwrap();

    let idx = test_index();
    let total = idx.rebuild_from_shards(shard_dir).unwrap();
    assert_eq!(total, 3);
    assert_eq!(idx.len().unwrap(), 3);

    // Verify all three chunks are queryable.
    let result = idx
        .query_batch(&[hash_from_seed(1), hash_from_seed(2), hash_from_seed(3)])
        .unwrap();
    assert_eq!(result.known.len(), 3);
    assert!(result.unknown.is_empty());
}

#[test]
fn rebuild_from_nonexistent_directory() {
    let idx = test_index();
    let total = idx
        .rebuild_from_shards(Path::new("/tmp/nonexistent_shard_dir_12345"))
        .unwrap();
    assert_eq!(total, 0);
}

#[test]
fn ingest_overwrites_existing_entry() {
    let idx = test_index();
    let chunk = hash_from_seed(1);
    let xorb_a = hash_from_seed(0xAA);
    let xorb_b = hash_from_seed(0xBB);

    idx.ingest_shard(&make_production_shard_with_xorb(xorb_a, &[(chunk, 100)]))
        .unwrap();
    idx.ingest_shard(&make_production_shard_with_xorb(xorb_b, &[(chunk, 300)]))
        .unwrap();

    // Should reflect the latest write.
    let result = idx.query_batch(&[chunk]).unwrap();
    assert_eq!(result.known.len(), 1);
    assert_eq!(result.known[0].1.xorb_hash, xorb_b);
    assert_eq!(result.known[0].1.chunk_index, 0);
    assert_eq!(result.known[0].1.length, 300);

    // Still only one entry.
    assert_eq!(idx.len().unwrap(), 1);
}
