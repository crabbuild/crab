use super::*;

fn make_placement(xorb_hash: MerkleHash, chunk_index: u32, size: u32) -> ChunkPlacement {
    ChunkPlacement {
        chunk_hash: MerkleHash::default(),
        xorb_hash,
        chunk_index,
        uncompressed_size: size,
    }
}

#[test]
fn coverage_diagnostics_preserve_missing_and_excess_counts() {
    let file_hash = MerkleHash::from([9; 4]);
    for (file_chunks, term_chunks, missing, example) in
        [(5, 2, 3, 2), (5, 7, 0, 0), (5, 0, 5, 0), (0, 1, 0, 0)]
    {
        let hashes: Vec<_> = (0..file_chunks)
            .map(|i| MerkleHash::from([i as u64 + 1; 4]))
            .collect();
        let terms = [FileTerm {
            xorb_hash: MerkleHash::default(),
            chunk_start: 10,
            chunk_end: 10 + term_chunks,
            unpacked_bytes: 0,
        }];
        let error = validate_term_coverage(&file_hash, &hashes, &terms).unwrap_err();
        let XetError::IncompleteShardReconstruction {
            file_hash: got_file,
            uncovered_chunks,
            example_chunk_hash,
            example_chunk_index,
            ..
        } = error
        else {
            panic!("expected a coverage mismatch");
        };
        assert_eq!(
            (
                got_file,
                uncovered_chunks,
                example_chunk_index,
                example_chunk_hash
            ),
            (
                file_hash.hex(),
                missing,
                example,
                hashes
                    .get(example as usize)
                    .map(MerkleHash::hex)
                    .unwrap_or_default()
            )
        );
    }
}

#[test]
fn coverage_rejects_reversed_ranges_and_count_overflow() {
    let term = |start, end| FileTerm {
        xorb_hash: MerkleHash::default(),
        chunk_start: start,
        chunk_end: end,
        unpacked_bytes: 0,
    };
    let file_hash = MerkleHash::default();
    assert!(matches!(
        validate_term_coverage(&file_hash, &[], &[term(2, 1)]),
        Err(XetError::Internal(_))
    ));
    assert!(matches!(
        validate_term_coverage(&file_hash, &[], &[term(0, u32::MAX), term(0, 1)]),
        Err(XetError::ShardFormat { .. })
    ));
    validate_term_coverage(&file_hash, &[], &[]).unwrap();
}

#[test]
fn all_chunks_in_same_xorb_produce_single_term() {
    let xorb_hash = MerkleHash::from([1u64, 1, 1, 1]);
    let mut placement = ChunkPlacementMap::new();
    let mut chunk_hashes = Vec::new();

    for idx in 0..10u32 {
        let chunk_hash = MerkleHash::from([100 + idx as u64, 0, 0, 0]);
        placement.insert(chunk_hash, make_placement(xorb_hash, idx, 1024));
        chunk_hashes.push(chunk_hash);
    }

    let terms = build_file_terms(&MerkleHash::default(), &chunk_hashes, &placement).unwrap();
    assert_eq!(terms.len(), 1);
    assert_eq!(terms[0].xorb_hash, xorb_hash);
    assert_eq!(terms[0].chunk_start, 0);
    assert_eq!(terms[0].chunk_end, 10);
    assert_eq!(terms[0].unpacked_bytes, 10 * 1024);
}

#[test]
fn missing_chunk_reports_first_gap_and_total_uncovered_count() {
    let xorb_hash = MerkleHash::from([1u64, 1, 1, 1]);
    let file_hash = MerkleHash::from([9u64, 9, 9, 9]);
    let mut placement = ChunkPlacementMap::new();
    let mut chunk_hashes = Vec::new();

    for idx in 0..10u32 {
        let chunk_hash = MerkleHash::from([100 + idx as u64, 0, 0, 0]);
        chunk_hashes.push(chunk_hash);
        if idx != 5 {
            placement.insert(chunk_hash, make_placement(xorb_hash, idx, 1024));
        }
    }

    let err = build_file_terms(&file_hash, &chunk_hashes, &placement).unwrap_err();
    match err {
        XetError::IncompleteShardReconstruction {
            file_hash: got_file_hash,
            uncovered_chunks,
            example_chunk_hash,
            example_chunk_index,
            ..
        } => {
            assert_eq!(got_file_hash, file_hash.hex());
            assert_eq!(uncovered_chunks, 1);
            assert_eq!(example_chunk_index, 5);
            assert_eq!(example_chunk_hash, chunk_hashes[5].hex());
        }
        other => panic!("expected incomplete reconstruction, got {other:?}"),
    }
}

#[test]
fn duplicate_chunk_hashes_at_multiple_file_positions_are_valid() {
    let xorb_a = MerkleHash::from([1u64, 1, 1, 1]);
    let xorb_b = MerkleHash::from([2u64, 2, 2, 2]);
    let dup_hash = MerkleHash::from([7u64, 7, 7, 7]);
    let mut placement = ChunkPlacementMap::new();
    placement.insert(dup_hash, make_placement(xorb_a, 5, 1024));

    let fillers: Vec<MerkleHash> = (0..3u32)
        .map(|idx| MerkleHash::from([100 + idx as u64, 0, 0, 0]))
        .collect();
    for (idx, hash) in fillers.iter().enumerate() {
        placement.insert(*hash, make_placement(xorb_b, idx as u32, 1024));
    }

    let chunk_hashes = vec![dup_hash, fillers[0], fillers[1], fillers[2], dup_hash];
    let file_hash = MerkleHash::from([9u64, 9, 9, 9]);
    let terms = build_file_terms(&file_hash, &chunk_hashes, &placement).unwrap();

    let covered: u32 = terms
        .iter()
        .map(|term| term.chunk_end - term.chunk_start)
        .sum();
    assert_eq!(covered as usize, chunk_hashes.len());
    validate_term_coverage(&file_hash, &chunk_hashes, &terms).unwrap();
}
