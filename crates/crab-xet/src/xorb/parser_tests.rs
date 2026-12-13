use super::*;
use crate::xorb::builder::{
    AdaptiveCompression, CompressionPolicy, FixedCompression, RunId, XorbBuilder,
};

fn make_chunk(seed: u32, size: usize) -> Chunk {
    let data: Vec<u8> = (0..size as u32)
        .map(|i| (i.wrapping_mul(seed.wrapping_mul(2654435761))) as u8)
        .collect();
    Chunk::new(Bytes::from(data))
}

#[test]
fn round_trip_single_chunk() {
    let original = make_chunk(1, 4096);
    let mut builder = XorbBuilder::new();
    builder.push(&original, RunId(0)).unwrap();
    let xorbs = builder.finalize().unwrap();

    let parsed = XorbParser::parse(xorbs[0].bytes.clone()).unwrap();
    assert_eq!(parsed.num_chunks(), 1);
    assert_eq!(parsed.hash(), xorbs[0].hash);

    let recovered = parsed.get_chunk(0).unwrap();
    assert_eq!(recovered.hash, original.hash);
    assert_eq!(recovered.data, original.data);
}

#[test]
fn file_inspection_streams_and_verifies_the_exact_body() {
    let original = make_chunk(31, 2 * 1024 * 1024);
    let mut builder = XorbBuilder::new();
    builder.push(&original, RunId(0)).unwrap();
    let xorb = builder.finalize().unwrap().pop().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("content.xorb");
    std::fs::write(&path, &xorb.bytes).unwrap();

    let inspected = inspect_file(&path, xorb.bytes.len() as u64, || false).unwrap();

    assert_eq!(inspected.hash, xorb.hash);
    assert_eq!(inspected.body_digest, *blake3::hash(&xorb.bytes).as_bytes());
    assert_eq!(inspected.size, xorb.bytes.len() as u64);
    assert_eq!(inspected.chunks.len(), 1);
}

#[test]
fn file_inspection_rejects_bounds_corruption_and_cancellation() {
    let original = make_chunk(37, 4096);
    let mut builder = XorbBuilder::new();
    builder.push(&original, RunId(0)).unwrap();
    let xorb = builder.finalize().unwrap().pop().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("content.xorb");
    std::fs::write(&path, &xorb.bytes).unwrap();

    assert!(matches!(
        inspect_file(&path, xorb.bytes.len() as u64 - 1, || false),
        Err(XetError::CorruptObject { .. })
    ));
    assert!(matches!(
        inspect_file(&path, xorb.bytes.len() as u64, || true),
        Err(XetError::Internal(message)) if message.contains("cancelled")
    ));
    let mut changed = xorb.bytes.to_vec();
    changed[0] ^= 1;
    std::fs::write(&path, changed).unwrap();
    assert!(inspect_file(&path, xorb.bytes.len() as u64, || false).is_err());
}

#[test]
fn raw_chunk_shares_serialized_xorb_storage() {
    let original = make_chunk(17, 128 * 1024);
    let policy: std::sync::Arc<dyn CompressionPolicy> =
        std::sync::Arc::new(FixedCompression::new(CompressionScheme::None));
    let mut builder = XorbBuilder::with_policy(policy);
    builder.push(&original, RunId(0)).unwrap();
    let xorb = builder.finalize().unwrap().pop().unwrap();
    let xorb_start = xorb.bytes.as_ptr() as usize;
    let xorb_end = xorb_start + xorb.bytes.len();

    let parsed = XorbParser::parse(xorb.bytes).unwrap();
    let recovered = parsed.get_chunk(0).unwrap();
    let chunk_start = recovered.data.as_ptr() as usize;
    let chunk_end = chunk_start + recovered.data.len();

    assert!(chunk_start >= xorb_start);
    assert!(chunk_end <= xorb_end);
    assert_eq!(recovered.data, original.data);
}

#[test]
fn raw_chunk_range_shares_serialized_xorb_storage() {
    let chunks: Vec<Chunk> = (0..4u32)
        .map(|index| make_chunk(index + 21, 4096 + index as usize * 97))
        .collect();
    let policy: std::sync::Arc<dyn CompressionPolicy> =
        std::sync::Arc::new(FixedCompression::new(CompressionScheme::None));
    let mut builder = XorbBuilder::with_policy(policy);
    for chunk in &chunks {
        builder.push(chunk, RunId(0)).unwrap();
    }
    let xorb = builder.finalize().unwrap().pop().unwrap();
    let xorb_start = xorb.bytes.as_ptr() as usize;
    let xorb_end = xorb_start + xorb.bytes.len();

    let parsed = XorbParser::parse(xorb.bytes).unwrap();
    let (data, offsets) = parsed.get_chunk_range_bytes(1, 4).unwrap();
    let data_start = data.as_ptr() as usize;

    assert!(data_start >= xorb_start);
    assert!(data_start + data.len() <= xorb_end);
    assert_eq!(offsets.len(), 4);
    assert_eq!(offsets[0], 0);
    assert_eq!(offsets[3] as usize, data.len());
    assert_eq!(
        data,
        chunks[1..]
            .iter()
            .flat_map(|chunk| chunk.data.iter().copied())
            .collect::<Vec<_>>()
    );
}

#[test]
fn compressed_chunk_range_decodes_with_complete_offsets() {
    let chunks: Vec<Chunk> = (0..3u32)
        .map(|index| Chunk::new(Bytes::from(vec![index as u8; 16 * 1024])))
        .collect();
    let policy: std::sync::Arc<dyn CompressionPolicy> =
        std::sync::Arc::new(FixedCompression::new(CompressionScheme::ByteGrouping4LZ4));
    let mut builder = XorbBuilder::with_policy(policy);
    for chunk in &chunks {
        builder.push(chunk, RunId(0)).unwrap();
    }
    let xorb = builder.finalize().unwrap().pop().unwrap();

    let parsed = XorbParser::parse(xorb.bytes).unwrap();
    let (data, offsets) = parsed.get_chunk_range_bytes(0, 3).unwrap();

    assert_eq!(offsets, vec![0, 16 * 1024, 32 * 1024, 48 * 1024]);
    assert_eq!(
        data,
        chunks
            .iter()
            .flat_map(|chunk| chunk.data.iter().copied())
            .collect::<Vec<_>>()
    );
}

#[test]
fn round_trip_multiple_chunks() {
    let chunks: Vec<Chunk> = (0..10u32)
        .map(|i| make_chunk(i, 2048 + i as usize * 100))
        .collect();
    let mut builder = XorbBuilder::new();
    for c in &chunks {
        builder.push(c, RunId(0)).unwrap();
    }
    let xorbs = builder.finalize().unwrap();

    let parsed = XorbParser::parse(xorbs[0].bytes.clone()).unwrap();
    assert_eq!(parsed.num_chunks(), 10);
    assert_eq!(parsed.hash(), xorbs[0].hash);

    for (i, original) in chunks.iter().enumerate() {
        let recovered = parsed.get_chunk(i as u32).unwrap();
        assert_eq!(recovered.hash, original.hash);
        assert_eq!(recovered.data, original.data);
    }
}

#[test]
fn get_chunk_range_returns_correct_subset() {
    let chunks: Vec<Chunk> = (0..5u32).map(|i| make_chunk(i + 10, 1024)).collect();
    let mut builder = XorbBuilder::new();
    for c in &chunks {
        builder.push(c, RunId(0)).unwrap();
    }
    let xorbs = builder.finalize().unwrap();

    let parsed = XorbParser::parse(xorbs[0].bytes.clone()).unwrap();
    let range = parsed.get_chunk_range(1, 4).unwrap();
    assert_eq!(range.len(), 3);
    for (i, recovered) in range.iter().enumerate() {
        assert_eq!(recovered.hash, chunks[i + 1].hash);
        assert_eq!(recovered.data, chunks[i + 1].data);
    }
}

#[test]
fn chunk_meta_returns_correct_metadata() {
    let original = make_chunk(42, 8192);
    let mut builder = XorbBuilder::new();
    builder.push(&original, RunId(0)).unwrap();
    let xorbs = builder.finalize().unwrap();

    let parsed = XorbParser::parse(xorbs[0].bytes.clone()).unwrap();
    let meta = parsed.chunk_meta(0).unwrap();
    assert_eq!(meta.hash, original.hash);
    assert_eq!(meta.offset, 0);
    assert_eq!(meta.uncompressed_len, 8192);
    assert!(meta.compressed_len > 0);
}

#[test]
fn out_of_range_index_returns_error() {
    let mut builder = XorbBuilder::new();
    builder.push(&make_chunk(1, 1024), RunId(0)).unwrap();
    let xorbs = builder.finalize().unwrap();

    let parsed = XorbParser::parse(xorbs[0].bytes.clone()).unwrap();
    assert!(parsed.get_chunk(1).is_err());
    assert!(parsed.chunk_meta(1).is_err());
}

#[test]
fn invalid_range_returns_error() {
    let mut builder = XorbBuilder::new();
    builder.push(&make_chunk(1, 1024), RunId(0)).unwrap();
    let xorbs = builder.finalize().unwrap();

    let parsed = XorbParser::parse(xorbs[0].bytes.clone()).unwrap();
    assert!(parsed.get_chunk_range(1, 0).is_err());
    assert!(parsed.get_chunk_range(0, 5).is_err());
}

#[test]
fn empty_range_returns_empty_vec() {
    let mut builder = XorbBuilder::new();
    builder.push(&make_chunk(1, 1024), RunId(0)).unwrap();
    let xorbs = builder.finalize().unwrap();

    let parsed = XorbParser::parse(xorbs[0].bytes.clone()).unwrap();
    let range = parsed.get_chunk_range(0, 0).unwrap();
    assert!(range.is_empty());
}

#[test]
fn parse_rejects_truncated_data() {
    assert!(XorbParser::parse(Bytes::from_static(b"short")).is_err());
}

#[test]
fn parse_rejects_bad_magic() {
    let mut bad = vec![0u8; FOOTER_SIZE];
    bad[FOOTER_SIZE - 4..].copy_from_slice(b"NOPE");
    assert!(XorbParser::parse(Bytes::from(bad)).is_err());
}

#[test]
fn parse_rejects_chunk_count_beyond_xet_limit_before_allocating_metadata() {
    let num_chunks = *MAX_XORB_CHUNKS + 1;
    let metadata_len = num_chunks * CHUNK_META_ENTRY_SIZE;
    let mut body = vec![0u8; metadata_len + FOOTER_SIZE];
    body[metadata_len..metadata_len + 4].copy_from_slice(&(num_chunks as u32).to_le_bytes());
    body[metadata_len + 4..metadata_len + 12].copy_from_slice(&0u64.to_le_bytes());
    let footer_start = body.len() - FOOTER_SIZE;
    body[footer_start + FOOTER_SIZE - 4..].copy_from_slice(XORB_MAGIC);

    let error = match XorbParser::parse(Bytes::from(body)) {
        Ok(_) => panic!("oversized chunk count must be rejected"),
        Err(error) => error,
    };

    assert!(error.to_string().contains("maximum is"));
}

#[test]
fn parse_rejects_uncompressed_chunk_larger_than_xorb_limit() {
    let metadata_len = CHUNK_META_ENTRY_SIZE;
    let mut body = vec![0u8; metadata_len + FOOTER_SIZE];
    let oversized = (MAX_XORB_SIZE + 1) as u32;
    body[40..44].copy_from_slice(&oversized.to_le_bytes());
    body[metadata_len..metadata_len + 4].copy_from_slice(&1u32.to_le_bytes());
    body[metadata_len + 4..metadata_len + 12].copy_from_slice(&0u64.to_le_bytes());
    let footer_start = body.len() - FOOTER_SIZE;
    body[footer_start + FOOTER_SIZE - 4..].copy_from_slice(XORB_MAGIC);

    let error = match XorbParser::parse(Bytes::from(body)) {
        Ok(_) => panic!("oversized chunk must be rejected"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("chunk is"));
}

#[test]
fn chunk_readers_reject_inconsistent_decoded_length() {
    for scheme in [
        CompressionScheme::None,
        CompressionScheme::LZ4,
        CompressionScheme::ByteGrouping4LZ4,
    ] {
        let original = make_chunk(42, 4096);
        let policy: std::sync::Arc<dyn CompressionPolicy> =
            std::sync::Arc::new(FixedCompression::new(scheme));
        let mut builder = XorbBuilder::with_policy(policy);
        builder.push(&original, RunId(0)).unwrap();
        let xorb = builder.finalize().unwrap().pop().unwrap();
        let mut bytes = xorb.bytes.to_vec();
        let footer_start = bytes.len() - FOOTER_SIZE;
        let region = xorb_metadata_region(bytes.len(), &bytes[footer_start..]).unwrap();
        bytes[region.offset + 40..region.offset + 44].copy_from_slice(&4097u32.to_le_bytes());
        let parser = XorbParser::parse(Bytes::from(bytes)).unwrap();
        let meta = parser.chunk_meta(0).unwrap();
        let payload = parser.data.slice(0..region.offset);
        assert!(verify_compressed_chunk(meta, &payload).is_err(), "{scheme}");
        assert!(parser.get_chunk(0).is_err(), "{scheme}: single chunk");
        assert!(parser.verify_all_chunks().is_err(), "{scheme}: all chunks");
        assert!(
            parser.get_chunk_range(0, 1).is_err(),
            "{scheme}: chunk vector"
        );
        assert!(
            parser.get_chunk_range_bytes(0, 1).is_err(),
            "{scheme}: contiguous range"
        );
        assert!(
            decode_chunk_range_bytes(std::slice::from_ref(meta), payload).is_err(),
            "{scheme}: detached range"
        );
    }
}

#[test]
fn compressed_chunks_stop_when_output_exceeds_declared_length() {
    for scheme in [CompressionScheme::LZ4, CompressionScheme::ByteGrouping4LZ4] {
        let original = make_chunk(17, 1024 * 1024);
        let compressed = scheme.compress_from_slice(&original.data).unwrap();
        let meta = ChunkMeta {
            hash: original.hash,
            offset: 0,
            compressed_len: compressed.len() as u32,
            uncompressed_len: 128,
            scheme,
        };
        let valid = ChunkMeta {
            uncompressed_len: original.data.len() as u32,
            ..meta
        };
        verify_compressed_chunk(&valid, &compressed).unwrap();
        let error = verify_compressed_chunk(&meta, &compressed).unwrap_err();
        let XetError::Decompress { source, .. } = error else {
            panic!("{scheme}: expansion must stop in the streaming decoder: {error}");
        };
        assert!(
            matches!(source, xet_core_structures::CoreError::Io(ref error)
            if error.kind() == std::io::ErrorKind::InvalidData
                && error.to_string().contains("exceeds declared length")),
            "{source}"
        );
    }
}

#[test]
fn parser_rejects_decoded_total_outside_offset_layout() {
    let count = 16usize;
    let metadata_len = count * CHUNK_META_ENTRY_SIZE;
    let mut bytes = vec![0u8; metadata_len + FOOTER_SIZE];
    for index in 0..count {
        let start = index * CHUNK_META_ENTRY_SIZE;
        bytes[start + 40..start + 44].copy_from_slice(&(MAX_XORB_SIZE as u32).to_le_bytes());
    }
    bytes[metadata_len..metadata_len + 4].copy_from_slice(&(count as u32).to_le_bytes());
    bytes[metadata_len + FOOTER_SIZE - 4..].copy_from_slice(XORB_MAGIC);
    let parsed = XorbParser::parse(Bytes::copy_from_slice(&bytes));
    assert!(
        matches!(parsed, Err(XetError::CorruptObject { .. })),
        "decoded total cannot fit the builder's u32 offset layout"
    );
    let metas = vec![
        ChunkMeta {
            hash: MerkleHash::from([0u8; 32]),
            offset: 0,
            compressed_len: 0,
            uncompressed_len: MAX_XORB_SIZE as u32,
            scheme: CompressionScheme::None,
        };
        count
    ];
    let error = decode_chunk_range_bytes(&metas, Bytes::new()).unwrap_err();
    assert!(error.to_string().contains("decoded xorb size"));

    // The wire limit is u32::MAX decoded bytes, not the smaller serialized
    // xorb size limit. This structural boundary needs no payload allocation.
    let last_len = (count - 1) * CHUNK_META_ENTRY_SIZE + 40;
    bytes[last_len..last_len + 4].copy_from_slice(&((MAX_XORB_SIZE - 1) as u32).to_le_bytes());
    assert!(XorbParser::parse(Bytes::from(bytes)).is_ok());
}

#[test]
fn corrupt_chunk_data_detected() {
    let original = make_chunk(1, 4096);
    let mut builder = XorbBuilder::new();
    builder.push(&original, RunId(0)).unwrap();
    let xorbs = builder.finalize().unwrap();

    let mut corrupted = xorbs[0].bytes.to_vec();
    if !corrupted.is_empty() {
        corrupted[0] ^= 0xFF;
    }

    let parsed = XorbParser::parse(Bytes::from(corrupted));
    if let Ok(p) = parsed {
        assert!(p.get_chunk(0).is_err());
    }
}

#[test]
fn verify_all_chunks_rejects_corrupt_chunk_data() {
    let original = make_chunk(1, 4096);
    let mut builder = XorbBuilder::new();
    builder.push(&original, RunId(0)).unwrap();
    let xorbs = builder.finalize().unwrap();

    let mut corrupted = xorbs[0].bytes.to_vec();
    corrupted[0] ^= 0xFF;

    let parsed = XorbParser::parse(Bytes::from(corrupted)).unwrap();
    assert!(parsed.verify_all_chunks().is_err());
}

#[test]
fn payload_digest_rejects_mutated_serialized_payload() {
    let original = make_chunk(31, 4096);
    let mut builder = XorbBuilder::new();
    builder.push(&original, RunId(0)).unwrap();
    let xorb = builder.finalize().unwrap().pop().unwrap();
    let expected_digest = xorb.payload_digest;
    let mut corrupted = xorb.bytes.to_vec();
    corrupted[0] ^= 0xFF;

    let parsed = XorbParser::parse(Bytes::from(corrupted)).unwrap();

    assert_eq!(parsed.payload_digest(), expected_digest);
    assert!(parsed.verify_payload_digest().is_err());
}

#[test]
fn round_trip_bg4_structured_floats() {
    let float_data: Vec<u8> = (0..2048u32)
        .flat_map(|i| {
            let f = (i as f32) * 0.001;
            f.to_le_bytes()
        })
        .collect();
    let bg4_chunk = Chunk::new(Bytes::from(float_data));

    let policy = AdaptiveCompression::default();
    assert_eq!(
        policy.select(&bg4_chunk.data),
        CompressionScheme::ByteGrouping4LZ4,
        "test data should trigger BG4 selection"
    );

    let text_data: Vec<u8> = b"the quick brown fox jumps over the lazy dog "
        .iter()
        .cycle()
        .take(4096)
        .copied()
        .collect();
    let text_chunk = Chunk::new(Bytes::from(text_data));

    let random_chunk = make_chunk(0xDEAD, 4096);

    let policy: Box<dyn CompressionPolicy> = Box::new(AdaptiveCompression::default());
    let mut builder = XorbBuilder::with_policy(policy);
    builder.push(&bg4_chunk, RunId(0)).unwrap();
    builder.push(&text_chunk, RunId(0)).unwrap();
    builder.push(&random_chunk, RunId(0)).unwrap();
    let xorbs = builder.finalize().unwrap();
    assert_eq!(xorbs.len(), 1);

    let parsed = XorbParser::parse(xorbs[0].bytes.clone()).unwrap();
    assert_eq!(parsed.num_chunks(), 3);
    assert_eq!(parsed.hash(), xorbs[0].hash);

    let bg4_meta = parsed.chunk_meta(0).unwrap();
    assert_eq!(bg4_meta.scheme, CompressionScheme::ByteGrouping4LZ4);

    let originals = [&bg4_chunk, &text_chunk, &random_chunk];
    for (i, original) in originals.iter().enumerate() {
        let recovered = parsed.get_chunk(i as u32).unwrap();
        assert_eq!(
            recovered.data, original.data,
            "chunk {i} data mismatch after round-trip"
        );
        assert_eq!(
            recovered.hash, original.hash,
            "chunk {i} hash mismatch after round-trip"
        );
    }
}
