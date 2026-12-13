use super::*;
use xet_core_structures::metadata_shard::file_structs::{
    FileDataSequenceEntry, FileDataSequenceHeader,
};
use xet_core_structures::metadata_shard::xorb_structs::{
    XorbChunkSequenceEntry, XorbChunkSequenceHeader,
};

fn make_xorb(hash_seed: u64, num_chunks: usize) -> Arc<MDBXorbInfo> {
    let xorb_hash = MerkleHash::from([hash_seed, hash_seed, hash_seed, hash_seed]);
    let chunks: Vec<XorbChunkSequenceEntry> = (0..num_chunks)
        .map(|i| {
            let h = hash_seed.wrapping_add(i as u64 + 1);
            XorbChunkSequenceEntry::new(MerkleHash::from([h, h, h, h]), 1024u32, (i as u32) * 1024)
        })
        .collect();
    Arc::new(MDBXorbInfo {
        metadata: XorbChunkSequenceHeader::new(xorb_hash, num_chunks, num_chunks * 1024),
        chunks,
    })
}

fn make_file(hash_seed: u64, xorb_hash_seed: u64) -> MDBFileInfo {
    let file_hash = MerkleHash::from([hash_seed, hash_seed, hash_seed, hash_seed]);
    MDBFileInfo {
        metadata: FileDataSequenceHeader::new(file_hash, 1u32, false, false),
        segments: vec![FileDataSequenceEntry::new(
            MerkleHash::from([
                xorb_hash_seed,
                xorb_hash_seed,
                xorb_hash_seed,
                xorb_hash_seed,
            ]),
            1024u32,
            0u32,
            1u32,
        )],
        verification: vec![],
        metadata_ext: None,
    }
}

#[test]
fn bundle_validator_keeps_dependencies_after_a_failed_file() {
    let dependency = make_xorb(7, 2);
    let dependencies = vec![dependency.as_ref().clone()];
    let validator = FileBundleValidator::new(&dependencies);
    let mut invalid = make_file(1, 7);
    invalid.segments[0].unpacked_segment_bytes += 1;
    assert!(validator.validate(&invalid).is_err());
    assert!(validator.validate(&make_file(2, 7)).is_ok());
    assert!(validator.validate(&make_file(3, 8)).is_err());
    assert!(validator.validate(&make_file(4, 7)).is_ok());
}

#[test]
fn writer_empty_by_default() {
    let w = ShardWriter::new();
    assert!(w.is_empty());
    assert!(!w.should_split());
}

#[test]
fn placement_builders_preserve_order_and_repeated_file_occurrences() {
    let xorb_hash = MerkleHash::from([7u8; 32]);
    let first = MerkleHash::from([1u8; 32]);
    let second = MerkleHash::from([2u8; 32]);
    let placements = vec![
        ChunkPlacement {
            chunk_hash: second,
            xorb_hash,
            chunk_index: 1,
            uncompressed_size: 5,
        },
        ChunkPlacement {
            chunk_hash: first,
            xorb_hash,
            chunk_index: 0,
            uncompressed_size: 3,
        },
    ];
    let xorb = xorb_info_from_placements(xorb_hash, &placements).unwrap();
    let placement_map = placements
        .into_iter()
        .map(|placement| (placement.chunk_hash, placement))
        .collect();

    let file = file_info_from_placements(
        MerkleHash::from([9u8; 32]),
        &[first, second, first],
        &placement_map,
    )
    .unwrap();

    assert_eq!(xorb.chunks[0].chunk_hash, first);
    assert_eq!(xorb.chunks[1].chunk_hash, second);
    assert_eq!(file.segments.len(), 2);
    validate_file_bundle(&file, &[xorb]).unwrap();
}

#[test]
fn placement_builders_reject_sparse_and_incomplete_inputs() {
    let xorb_hash = MerkleHash::from([7u8; 32]);
    let chunk_hash = MerkleHash::from([1u8; 32]);
    let sparse = ChunkPlacement {
        chunk_hash,
        xorb_hash,
        chunk_index: 1,
        uncompressed_size: 3,
    };

    assert!(xorb_info_from_placements(xorb_hash, &[sparse]).is_err());
    assert!(
        file_info_from_placements(
            MerkleHash::from([9u8; 32]),
            &[chunk_hash],
            &ChunkPlacementMap::new(),
        )
        .is_err()
    );
}

#[test]
fn writer_add_xorb_and_file() {
    let mut w = ShardWriter::new();
    w.add_xorb(make_xorb(1, 4)).unwrap();
    w.add_file(make_file(10, 1)).unwrap();
    assert!(!w.is_empty());
    assert!(w.size() > 0);
}

#[test]
fn writer_rejects_file_without_dependency_before_mutation() {
    let mut writer = ShardWriter::new();
    let error = writer
        .add_file(make_file(10, 1))
        .expect_err("missing dependency must fail");

    assert!(error.to_string().contains("lacks xorb"));
    assert!(writer.is_empty());
}

#[test]
fn writer_rejects_conflicting_xorb_metadata() {
    let mut writer = ShardWriter::new();
    writer.add_xorb(make_xorb(1, 2)).unwrap();

    let error = writer
        .add_xorb(make_xorb(1, 3))
        .expect_err("same xorb hash with different metadata must fail");

    assert!(error.to_string().contains("conflicting metadata"));
}

#[test]
fn writer_finalize_produces_valid_shard() {
    let mut w = ShardWriter::new();
    w.add_xorb(make_xorb(1, 2)).unwrap();
    w.add_file(make_file(10, 1)).unwrap();

    let (bytes, hash) = w.finalize().unwrap();
    assert!(!bytes.is_empty());
    assert_ne!(hash, MerkleHash::default());

    // Verify the bytes can be loaded back as a shard.
    let reader = ShardReader::from_bytes(Bytes::from(bytes), hash);
    assert_eq!(reader.hash(), hash);
}

#[test]
fn reader_lazy_parse_and_file_lookup() {
    let file_hash = MerkleHash::from([10u64, 10, 10, 10]);
    let xorb = make_xorb(1, 2);

    let mut w = ShardWriter::new();
    w.add_xorb(xorb).unwrap();
    w.add_file(make_file(10, 1)).unwrap();

    let (bytes, hash) = w.finalize().unwrap();
    let reader = ShardReader::from_bytes(Bytes::from(bytes), hash);

    let info = reader.get_file_info(&file_hash).unwrap();
    assert!(info.is_some());
    let info = info.unwrap();
    assert_eq!(info.metadata.file_hash, file_hash);

    // Non-existent file returns None.
    let missing = MerkleHash::from([999u64, 999, 999, 999]);
    assert!(reader.get_file_info(&missing).unwrap().is_none());
}

#[test]
fn has_file_true_for_present_and_false_for_absent() {
    let file_hash = MerkleHash::from([10u64, 10, 10, 10]);
    let mut w = ShardWriter::new();
    w.add_xorb(make_xorb(1, 2)).unwrap();
    w.add_file(make_file(10, 1)).unwrap();

    let (bytes, hash) = w.finalize().unwrap();
    let reader = ShardReader::from_bytes(Bytes::from(bytes), hash);

    assert!(reader.has_file(&file_hash));

    let missing = MerkleHash::from([999u64, 999, 999, 999]);
    assert!(!reader.has_file(&missing));
}

#[test]
fn has_file_returns_false_on_corrupt_shard() {
    // A byte blob that cannot be parsed as a shard must be treated as
    // "file not present" so a stale shard-hint gracefully falls back to
    // the file-index lookup path.
    let garbage = Bytes::from_static(b"not a shard");
    let reader = ShardReader::from_bytes(garbage, MerkleHash::default());
    let any_hash = MerkleHash::from([1u64, 2, 3, 4]);
    assert!(!reader.has_file(&any_hash));
}

#[test]
fn reader_chunk_dedup_query() {
    let xorb = make_xorb(1, 3);
    let chunk_hashes: Vec<MerkleHash> = xorb.chunks.iter().map(|c| c.chunk_hash).collect();

    let mut w = ShardWriter::new();
    w.add_xorb(xorb).unwrap();
    let (bytes, hash) = w.finalize().unwrap();

    let reader = ShardReader::from_bytes(Bytes::from(bytes), hash);
    let result = reader.chunk_dedup_query(&chunk_hashes).unwrap();
    assert!(result.is_some());
    let (matched, _entry) = result.unwrap();
    assert_eq!(matched, 3);
}

#[test]
fn push_session_single_shard_when_small() {
    let mut session = PushShardSession::new();
    let xorb = make_xorb(1, 2);
    session.add_file_bundle(make_file(10, 1), &[xorb]).unwrap();

    let shards = session.finalize().unwrap();
    assert_eq!(shards.len(), 1);
    assert!(!shards[0].0.is_empty());
}

#[test]
fn push_session_empty_produces_no_shards() {
    let session = PushShardSession::new();
    let shards = session.finalize().unwrap();
    assert!(shards.is_empty());
}

#[test]
fn push_session_splits_at_size_cap() {
    let mut session = PushShardSession::with_bloom(false);
    // Override the cap on the current writer to force rotation.
    session.current.size_cap = 1; // 1 byte cap — any entry triggers split.

    session
        .add_file_bundle(make_file(10, 1), &[make_xorb(1, 2)])
        .unwrap();
    // After adding the complete first bundle, should_split is true → rotated.
    session
        .add_file_bundle(make_file(20, 2), &[make_xorb(2, 2)])
        .unwrap();

    let shards = session.finalize().unwrap();
    // At least 2 shards since each add triggers rotation.
    assert!(shards.len() >= 2);
}

#[test]
fn v1_shard_has_no_bloom() {
    let mut w = ShardWriter::new();
    w.add_xorb(make_xorb(1, 2)).unwrap();
    let (bytes, hash) = w.finalize().unwrap();

    let reader = ShardReader::from_bytes(Bytes::from(bytes), hash);
    assert!(reader.bloom().unwrap().is_none());
}

#[test]
fn canonical_v1_shard_has_bloom_with_no_false_negatives() {
    let xorb = make_xorb(1, 3);
    let chunk_hashes: Vec<MerkleHash> = xorb.chunks.iter().map(|c| c.chunk_hash).collect();
    let file_hash = MerkleHash::from([10u64, 10, 10, 10]);

    let mut w = ShardWriter::new();
    w.add_xorb(xorb).unwrap();
    w.add_file(make_file(10, 1)).unwrap();

    let (bytes, hash) = w.finalize_with_bloom(&[file_hash], &chunk_hashes).unwrap();

    let reader = ShardReader::from_bytes(Bytes::from(bytes), hash);
    let bloom = reader.bloom().unwrap().expect("v1 shard should have bloom");

    assert!(bloom.maybe_contains_file(&file_hash));
    for ch in &chunk_hashes {
        assert!(bloom.maybe_contains_chunk(ch));
    }
}

#[test]
fn push_session_with_bloom_produces_canonical_v1_shards() {
    let xorb = make_xorb(1, 3);
    let chunk_hashes: Vec<MerkleHash> = xorb.chunks.iter().map(|c| c.chunk_hash).collect();

    let mut session = PushShardSession::new(); // bloom enabled by default
    session.add_file_bundle(make_file(10, 1), &[xorb]).unwrap();

    let shards = session.finalize().unwrap();
    assert_eq!(shards.len(), 1);

    let reader = ShardReader::from_bytes(Bytes::from(shards[0].0.clone()), shards[0].1);
    let bloom = reader
        .bloom()
        .unwrap()
        .expect("canonical v1 shard should have bloom");

    // File hash should be present.
    let file_hash = MerkleHash::from([10u64, 10, 10, 10]);
    assert!(bloom.maybe_contains_file(&file_hash));

    // Chunk hashes should be present.
    for ch in &chunk_hashes {
        assert!(bloom.maybe_contains_chunk(ch));
    }
}

#[test]
fn push_session_without_bloom_produces_v1_shards() {
    let mut session = PushShardSession::with_bloom(false);
    session
        .add_file_bundle(make_file(10, 1), &[make_xorb(1, 2)])
        .unwrap();

    let shards = session.finalize().unwrap();
    assert_eq!(shards.len(), 1);

    let reader = ShardReader::from_bytes(Bytes::from(shards[0].0.clone()), shards[0].1);
    assert!(reader.bloom().unwrap().is_none());
}

#[test]
fn push_session_rejects_file_without_complete_dependency_set() {
    let mut session = PushShardSession::new();
    let error = session
        .add_file_bundle(make_file(10, 1), &[])
        .expect_err("missing dependency must fail");
    assert!(error.to_string().contains("dependency mismatch"));
}

#[test]
fn push_session_rejects_invalid_bundle_before_mutation() {
    let mut session = PushShardSession::new();
    let dependency = make_xorb(1, 2);
    let mut file = make_file(10, 1);
    file.segments[0] = FileDataSequenceEntry::new(dependency.metadata.xorb_hash, 1024, 1, 3);

    let error = session
        .add_file_bundle(file, &[dependency])
        .expect_err("out-of-bounds dependency range must fail");
    assert!(error.to_string().contains("exceeds xorb"));
    assert!(session.current.is_empty());
    assert!(session.writers.is_empty());
}

#[test]
fn push_session_rotation_keeps_each_file_with_its_dependencies() {
    let mut session = PushShardSession::with_bloom(false);
    session.current.size_cap = 1;
    session
        .add_file_bundle(make_file(10, 1), &[make_xorb(1, 2)])
        .unwrap();
    session
        .add_file_bundle(make_file(20, 2), &[make_xorb(2, 2)])
        .unwrap();

    let shards = session.finalize().unwrap();
    assert_eq!(shards.len(), 2);
    for (bytes, hash) in shards {
        let reader = ShardReader::from_bytes(Bytes::from(bytes), hash);
        let file_hashes = [
            MerkleHash::from([10u64, 10, 10, 10]),
            MerkleHash::from([20u64, 20, 20, 20]),
        ];
        let file = file_hashes
            .iter()
            .find_map(|file_hash| reader.get_file_info(file_hash).unwrap());
        let file = file.expect("one file per forced shard");
        for segment in file.segments {
            assert!(reader.get_xorb_info(&segment.xorb_hash).unwrap().is_some());
        }
    }
}

#[test]
fn push_session_repeats_shared_dependency_across_partitions() {
    let mut session = PushShardSession::with_bloom(false);
    session.current.size_cap = 1;
    let shared = make_xorb(1, 2);
    session
        .add_file_bundle(make_file(10, 1), &[Arc::clone(&shared)])
        .unwrap();
    session
        .add_file_bundle(make_file(20, 1), &[shared])
        .unwrap();

    let shards = session.finalize().unwrap();
    assert_eq!(shards.len(), 2);
    for (bytes, _) in shards {
        let recipes = crate::shard_parse::extract_file_recipes(&Bytes::from(bytes))
            .expect("each partition must be dependency closed");
        assert_eq!(recipes.len(), 1);
        assert_eq!(recipes[0].chunks.len(), 1);
    }
}

#[test]
fn push_session_accepts_zero_byte_file_without_dependencies() {
    let file_hash = MerkleHash::from([30u64, 30, 30, 30]);
    let file = MDBFileInfo {
        metadata: FileDataSequenceHeader::new(file_hash, 0, false, false),
        segments: Vec::new(),
        verification: Vec::new(),
        metadata_ext: None,
    };
    let mut session = PushShardSession::with_bloom(false);
    session.add_file_bundle(file, &[]).unwrap();

    let shards = session.finalize().unwrap();
    let recipes = crate::shard_parse::extract_file_recipes(&Bytes::from(shards[0].0.clone()))
        .expect("zero-byte recipe");
    assert_eq!(recipes[0].file_hash, file_hash);
    assert!(recipes[0].chunks.is_empty());
}
