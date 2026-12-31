use super::*;

fn sample_hash(seed: u8) -> [u8; 32] {
    let mut h = [0u8; 32];
    for (i, byte) in h.iter_mut().enumerate() {
        *byte = seed.wrapping_add(i as u8);
    }
    h
}

fn sample_pointer(seed: u8, size: u64) -> Pointer {
    Pointer {
        file_hash: sample_hash(seed),
        size,
        shard_hint: None,
    }
}

fn _sample_pointer_with_hint(seed: u8, size: u64, hint_seed: u8) -> Pointer {
    Pointer {
        file_hash: sample_hash(seed),
        size,
        shard_hint: Some(sample_hash(hint_seed)),
    }
}

// --- is_already_hydrated tests ---

#[test]
fn not_hydrated_when_file_missing() {
    let ptr = sample_pointer(1, 4096);
    assert!(!is_already_hydrated(
        Path::new("/nonexistent/file.bin"),
        &ptr
    ));
}

#[test]
fn not_hydrated_when_size_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.bin");
    std::fs::write(&path, vec![0xAB; 9999]).unwrap();
    let ptr = sample_pointer(1, 4096);
    assert!(!is_already_hydrated(&path, &ptr));
}

#[test]
fn not_hydrated_when_file_is_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let ptr = sample_pointer(1, 4096);
    let path = dir.path().join("ptr.bin");
    std::fs::write(&path, ptr.serialize()).unwrap();
    assert!(!is_already_hydrated(&path, &ptr));
}

#[test]
fn hydrated_when_size_matches_and_not_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let ptr = sample_pointer(1, 512);
    let path = dir.path().join("data.bin");
    std::fs::write(&path, vec![0xCD; 512]).unwrap();
    assert!(is_already_hydrated(&path, &ptr));
}

// --- collect_xorb_hashes tests ---

#[test]
fn collect_xorb_hashes_empty_for_no_resolved() {
    let results: Vec<Option<HydrateResult>> = vec![
        Some(HydrateResult {
            path: PathBuf::from("a.bin"),
            outcome: HydrateOutcome::Skipped,
        }),
        Some(HydrateResult {
            path: PathBuf::from("b.bin"),
            outcome: HydrateOutcome::Failed {
                reason: "test".to_string(),
            },
        }),
    ];
    let xorbs = collect_xorb_hashes(&results);
    assert!(xorbs.is_empty());
}

#[test]
fn collect_xorb_hashes_deduplicates() {
    use crab_xet::shard::FileDataSequenceEntry;

    let xorb_hash = MerkleHash::from([1u64, 2, 3, 4]);
    let file_info_a = MDBFileInfo {
        metadata: Default::default(),
        segments: vec![FileDataSequenceEntry {
            xorb_hash,
            chunk_index_start: 0,
            chunk_index_end: 5,
            ..Default::default()
        }],
        verification: vec![],
        metadata_ext: None,
    };
    let file_info_b = MDBFileInfo {
        metadata: Default::default(),
        segments: vec![FileDataSequenceEntry {
            xorb_hash, // same xorb
            chunk_index_start: 5,
            chunk_index_end: 10,
            ..Default::default()
        }],
        verification: vec![],
        metadata_ext: None,
    };

    let results: Vec<Option<HydrateResult>> = vec![
        Some(HydrateResult {
            path: PathBuf::from("a.bin"),
            outcome: HydrateOutcome::Resolved {
                shard_hash: MerkleHash::default(),
                file_info: file_info_a,
            },
        }),
        Some(HydrateResult {
            path: PathBuf::from("b.bin"),
            outcome: HydrateOutcome::Resolved {
                shard_hash: MerkleHash::default(),
                file_info: file_info_b,
            },
        }),
    ];

    let xorbs = collect_xorb_hashes(&results);
    // Both files reference the same xorb — should be deduplicated.
    assert_eq!(xorbs.len(), 1);
    assert_eq!(xorbs[0], xorb_hash);
}
