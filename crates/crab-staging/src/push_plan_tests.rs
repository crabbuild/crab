use super::*;
use bytes::Bytes;
use crab_xet::hash::compute_data_hash;
use crab_xet::xorb::builder::{RunId, XorbBuilder};
use crab_xet::xorb::format::Chunk;

fn hash(byte: u8) -> MerkleHash {
    MerkleHash::from([byte; 32])
}

fn xorb_with_chunks(chunks: &[(MerkleHash, Vec<u8>)]) -> (Bytes, MerkleHash, Vec<ChunkPlacement>) {
    let mut builder = XorbBuilder::new();
    for (chunk_hash, data) in chunks {
        builder
            .push(
                &Chunk {
                    hash: *chunk_hash,
                    data: Bytes::from(data.clone()),
                },
                RunId(0),
            )
            .expect("push chunk");
    }
    let mut results = builder.finalize().expect("finalize xorb");
    assert_eq!(results.len(), 1);
    let result = results.pop().expect("one xorb");
    (result.bytes, result.hash, result.placements)
}

#[test]
fn proof_identifiers_round_trip_as_raw_bytes() {
    let placement_id = std::array::from_fn(|index| index as u8);
    let origin_proof_id = std::array::from_fn(|index| (31 - index) as u8);
    let candidate = ExistingChunkCandidate {
        xorb_ref: XorbRef {
            xorb_hash: hash(9),
            chunk_index: 7,
            uncompressed_size: 4096,
        },
        placement_id,
        origin_proof_id,
    };
    let planned = PlannedExistingChunk::from_candidate(hash(8), candidate);

    assert_eq!(planned.candidate().expect("decode candidate"), candidate);
}

#[test]
fn prepared_xorb_cache_rejects_placements_for_another_xorb() {
    let xorb_hash = hash(2);
    let wrong_xorb_hash = hash(3);
    let placement = ChunkPlacement {
        chunk_hash: hash(10),
        xorb_hash: wrong_xorb_hash,
        chunk_index: 0,
        uncompressed_size: 42,
    };
    let planned = PlannedXorb {
        hash: xorb_hash.hex(),
        payload_hash: hash(30).hex(),
        bytes: 128,
        upload: true,
        placements: vec![PlannedPlacement::from_placement(&placement)],
    };
    let mut cache = PreparedXorbCache::default();

    let err = cache
        .insert_prepared_xorb(&planned)
        .expect_err("mismatched placement xorb must not be indexed");

    assert!(matches!(err, StagingError::StagingCorrupt(_)));
    assert_eq!(cache.candidates_for_chunk(&hash(10)).count(), 0);
}

#[test]
fn prepared_xorb_cache_preserves_alternate_sources_for_same_xorb() {
    let xorb_hash = hash(2);
    let placement = ChunkPlacement {
        chunk_hash: hash(10),
        xorb_hash,
        chunk_index: 0,
        uncompressed_size: 42,
    };
    let planned = PlannedXorb {
        hash: xorb_hash.hex(),
        payload_hash: hash(30).hex(),
        bytes: 128,
        upload: true,
        placements: vec![PlannedPlacement::from_placement(&placement)],
    };
    let mut cache = PreparedXorbCache::default();

    cache
        .insert_prepared_xorb(&planned)
        .expect("insert staging source");
    cache
        .insert_prepared_xorb(&planned)
        .expect("same source should be ignored");
    assert_eq!(cache.candidates_for_chunk(&hash(10)).count(), 1);

    cache
        .insert_cached_xorb("cached.xorb".into(), &planned)
        .expect("local cache source should be retained");

    let candidates: Vec<_> = cache.candidates_for_chunk(&hash(10)).collect();
    assert_eq!(candidates.len(), 2);
    assert!(matches!(candidates[0].source, PreparedXorbSource::Staging));
    assert!(matches!(
        candidates[1].source,
        PreparedXorbSource::LocalCache(ref path) if path == Path::new("cached.xorb")
    ));
}

#[test]
fn prepared_xorb_cache_rejects_conflicting_duplicate_xorb_metadata() {
    let xorb_hash = hash(2);
    let placement = ChunkPlacement {
        chunk_hash: hash(10),
        xorb_hash,
        chunk_index: 0,
        uncompressed_size: 42,
    };
    let mut conflicting_placement = placement.clone();
    conflicting_placement.uncompressed_size = 43;
    let planned = PlannedXorb {
        hash: xorb_hash.hex(),
        payload_hash: hash(30).hex(),
        bytes: 128,
        upload: true,
        placements: vec![PlannedPlacement::from_placement(&placement)],
    };
    let conflicting = PlannedXorb {
        hash: xorb_hash.hex(),
        payload_hash: hash(30).hex(),
        bytes: 128,
        upload: true,
        placements: vec![PlannedPlacement::from_placement(&conflicting_placement)],
    };
    let mut cache = PreparedXorbCache::default();

    cache
        .insert_prepared_xorb(&planned)
        .expect("insert first source");
    let err = cache
        .insert_prepared_xorb(&conflicting)
        .expect_err("same xorb hash with conflicting metadata must be rejected");

    assert!(matches!(err, StagingError::StagingCorrupt(_)));
    assert_eq!(cache.candidates_for_chunk(&hash(10)).count(), 1);
}

#[tokio::test]
async fn copy_prepared_xorb_writes_valid_target() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks: Vec<(MerkleHash, Vec<u8>)> = (0..2u8)
        .map(|idx| {
            let data = format!("copy-prepared-xorb-chunk-{idx}").into_bytes();
            (compute_data_hash(&data), data)
        })
        .collect();
    let (xorb_bytes, xorb_hash, placements) = xorb_with_chunks(&chunks);
    let planned = PlannedXorb {
        hash: xorb_hash.hex(),
        payload_hash: blake3::hash(&xorb_bytes).to_hex().to_string(),
        bytes: xorb_bytes.len() as u64,
        upload: true,
        placements: placements
            .iter()
            .map(PlannedPlacement::from_placement)
            .collect(),
    };
    let source_path = tmp.path().join("cached-source.xorb");
    std::fs::write(&source_path, &xorb_bytes).expect("write cached source");
    let target_path = prepared_xorb_path(tmp.path(), &xorb_hash);

    let copied = copy_prepared_xorb(&source_path, &target_path, &xorb_hash, &planned)
        .await
        .expect("copy prepared xorb");

    assert!(copied);
    assert_eq!(
        std::fs::read(&target_path).expect("read copied target"),
        xorb_bytes.to_vec()
    );
    parse_prepared_xorb_metadata(&target_path, &xorb_hash, &xorb_hash, &planned)
        .expect("copied target validates");
}

#[tokio::test]
async fn copy_prepared_xorb_removes_temp_on_validation_failure() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks: Vec<(MerkleHash, Vec<u8>)> = (0..2u8)
        .map(|idx| {
            let data = format!("copy-prepared-xorb-invalid-chunk-{idx}").into_bytes();
            (compute_data_hash(&data), data)
        })
        .collect();
    let (xorb_bytes, xorb_hash, placements) = xorb_with_chunks(&chunks);
    let mut planned = PlannedXorb {
        hash: xorb_hash.hex(),
        payload_hash: blake3::hash(&xorb_bytes).to_hex().to_string(),
        bytes: xorb_bytes.len() as u64,
        upload: true,
        placements: placements
            .iter()
            .map(PlannedPlacement::from_placement)
            .collect(),
    };
    planned
        .placements
        .first_mut()
        .expect("planned placement")
        .uncompressed_size += 1;
    let source_path = tmp.path().join("invalid-cached-source.xorb");
    std::fs::write(&source_path, &xorb_bytes).expect("write cached source");
    let target_path = prepared_xorb_path(tmp.path(), &xorb_hash);

    let copied = copy_prepared_xorb(&source_path, &target_path, &xorb_hash, &planned)
        .await
        .expect("copy should report validation miss");

    assert!(!copied);
    assert!(!target_path.exists());
    let target_parent = target_path.parent().expect("target parent");
    assert_eq!(
        std::fs::read_dir(target_parent)
            .expect("read target parent")
            .count(),
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_identical_prepared_writes_create_one_immutable_body() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks = [(
        compute_data_hash(b"convergent payload"),
        b"convergent payload".to_vec(),
    )];
    let (bytes, xorb_hash, _) = xorb_with_chunks(&chunks);
    let root = tmp.path().to_path_buf();
    let first = tokio::spawn({
        let root = root.clone();
        let bytes = bytes.clone();
        async move { write_prepared_xorb(&root, &xorb_hash, bytes).await }
    });
    let second = tokio::spawn({
        let root = root.clone();
        let bytes = bytes.clone();
        async move { write_prepared_xorb(&root, &xorb_hash, bytes).await }
    });

    assert_eq!(
        first.await.expect("first task").expect("first write"),
        bytes.len() as u64
    );
    assert_eq!(
        second.await.expect("second task").expect("second write"),
        bytes.len() as u64
    );
    assert_eq!(
        std::fs::read(prepared_xorb_path(&root, &xorb_hash)).expect("read sealed body"),
        bytes
    );
}

#[tokio::test]
async fn prepared_write_rejects_corrupt_existing_content_addressed_body() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks = [(
        compute_data_hash(b"immutable payload"),
        b"immutable payload".to_vec(),
    )];
    let (bytes, xorb_hash, _) = xorb_with_chunks(&chunks);
    let path = prepared_xorb_path(tmp.path(), &xorb_hash);
    std::fs::create_dir_all(path.parent().expect("payload parent")).expect("create parent");
    std::fs::write(&path, b"corrupt").expect("write corrupt collision");

    let error = write_prepared_xorb(tmp.path(), &xorb_hash, bytes)
        .await
        .expect_err("corrupt content-addressed body must fail closed");

    assert!(matches!(error, StagingError::StagingCorrupt(_)));
    assert_eq!(std::fs::read(path).expect("read collision"), b"corrupt");
}

#[tokio::test]
async fn move_prepared_xorb_rejects_stream_digest_mismatch() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks = [(
        compute_data_hash(b"stream payload"),
        b"stream payload".to_vec(),
    )];
    let (bytes, xorb_hash, _) = xorb_with_chunks(&chunks);
    let source = tmp.path().join("stream-prepared.xorb");
    std::fs::write(&source, &bytes).expect("write source");

    let error = move_prepared_xorb(tmp.path(), &xorb_hash, &source, &[0; 32])
        .await
        .expect_err("digest mismatch must fail closed");

    assert!(matches!(error, StagingError::StagingCorrupt(_)));
    assert!(!prepared_xorb_path(tmp.path(), &xorb_hash).exists());
    assert!(!source.exists());
}

#[tokio::test]
async fn move_prepared_xorb_installs_stream_payload() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let chunks = [(
        compute_data_hash(b"stream payload"),
        b"stream payload".to_vec(),
    )];
    let (bytes, xorb_hash, _) = xorb_with_chunks(&chunks);
    let source = tmp.path().join("stream-prepared.xorb");
    std::fs::write(&source, &bytes).expect("write source");
    let payload_hash = *blake3::hash(&bytes).as_bytes();

    let moved = move_prepared_xorb(tmp.path(), &xorb_hash, &source, &payload_hash)
        .await
        .expect("install streamed xorb");

    assert_eq!(moved, bytes.len() as u64);
    assert_eq!(
        std::fs::read(prepared_xorb_path(tmp.path(), &xorb_hash)).expect("read installed xorb"),
        bytes
    );
    assert!(!source.exists());
}

#[test]
fn temp_file_guard_removes_armed_temp_file_on_drop() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("prepared-copy.tmp");
    std::fs::write(&path, b"temporary prepared xorb").expect("write temp");

    drop(TempFileGuard::new(path.clone()));

    assert!(!path.exists());
}

#[test]
fn temp_file_guard_leaves_disarmed_temp_file_on_drop() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("prepared-copy.tmp");
    std::fs::write(&path, b"persisted prepared xorb").expect("write temp");
    let mut guard = TempFileGuard::new(path.clone());
    guard.disarm();

    drop(guard);

    assert!(path.exists());
}
