use super::*;

fn hash(seed: u8) -> MerkleHash {
    [seed; 32].into()
}

fn sequence(source: ChunkSequenceSourceKind, chunks: &[(u8, u64)]) -> ChunkSequence {
    let mut offset = 0u64;
    let spans = chunks
        .iter()
        .enumerate()
        .map(|(idx, &(seed, len))| {
            let span = ChunkSpan {
                chunk_hash: hash(seed),
                offset,
                len,
                origin: ChunkOrigin {
                    xorb_hash: Some(hash(seed.wrapping_add(100))),
                    xorb_chunk_index: Some(idx as u32),
                },
            };
            offset += len;
            span
        })
        .collect();
    ChunkSequence {
        source,
        file_hash: hash(42),
        file_size: offset,
        spans,
    }
}

#[test]
fn same_chunk_hashes_are_unchanged_across_different_xorb_origins() {
    let mut old = sequence(ChunkSequenceSourceKind::Committed, &[(1, 10), (2, 20)]);
    let mut new = sequence(ChunkSequenceSourceKind::Committed, &[(1, 10), (2, 20)]);
    old.spans[0].origin.xorb_hash = Some(hash(10));
    new.spans[0].origin.xorb_hash = Some(hash(20));

    let report = compare_sequences("model.bin", &old, &new);

    assert_eq!(report.unchanged_segments, 2);
    assert_eq!(report.added_segments, 0);
    assert_eq!(report.removed_segments, 0);
    assert_eq!(report.unchanged_bytes, 30);
    assert_eq!(report.chunk_metrics.unwrap().reuse_ratio, 1.0);
}

#[test]
fn inserted_chunk_reports_new_byte_range() {
    let old = sequence(ChunkSequenceSourceKind::Committed, &[(1, 10), (3, 30)]);
    let new = sequence(
        ChunkSequenceSourceKind::Committed,
        &[(1, 10), (2, 20), (3, 30)],
    );

    let report = compare_sequences("model.bin", &old, &new);

    assert_eq!(report.unchanged_segments, 2);
    assert_eq!(report.added_segments, 1);
    assert_eq!(report.added_bytes, 20);
    assert_eq!(report.changed_byte_ranges, vec![(10, 20)]);
    let metrics = report.chunk_metrics.unwrap();
    assert_eq!(metrics.changed_byte_ranges_new, vec![(10, 20)]);
    assert_eq!(metrics.changed_byte_ranges_old, Vec::<(u64, u64)>::new());
}

#[test]
fn deleted_chunk_reports_old_byte_range() {
    let old = sequence(
        ChunkSequenceSourceKind::Committed,
        &[(1, 10), (2, 20), (3, 30)],
    );
    let new = sequence(ChunkSequenceSourceKind::Committed, &[(1, 10), (3, 30)]);

    let report = compare_sequences("model.bin", &old, &new);

    assert_eq!(report.unchanged_segments, 2);
    assert_eq!(report.removed_segments, 1);
    assert_eq!(report.removed_bytes, 20);
    let metrics = report.chunk_metrics.unwrap();
    assert_eq!(metrics.changed_byte_ranges_old, vec![(10, 20)]);
    assert_eq!(metrics.changed_byte_ranges_new, Vec::<(u64, u64)>::new());
}

#[test]
fn replacement_reports_old_and_new_byte_ranges() {
    let old = sequence(
        ChunkSequenceSourceKind::Committed,
        &[(1, 10), (2, 20), (3, 30)],
    );
    let new = sequence(
        ChunkSequenceSourceKind::Committed,
        &[(1, 10), (4, 25), (3, 30)],
    );

    let report = compare_sequences("model.bin", &old, &new);
    let metrics = report.chunk_metrics.unwrap();

    assert_eq!(metrics.unchanged_chunks, 2);
    assert_eq!(metrics.removed_chunks, 1);
    assert_eq!(metrics.added_chunks, 1);
    assert_eq!(metrics.signed_delta_bytes, 5);
    assert_eq!(metrics.changed_byte_ranges_old, vec![(10, 20)]);
    assert_eq!(metrics.changed_byte_ranges_new, vec![(10, 25)]);
}

#[test]
fn repeated_chunks_preserve_sequence_order() {
    let old = sequence(
        ChunkSequenceSourceKind::Committed,
        &[(1, 10), (2, 10), (1, 10), (3, 10)],
    );
    let new = sequence(
        ChunkSequenceSourceKind::Committed,
        &[(1, 10), (1, 10), (3, 10)],
    );

    let report = compare_sequences("model.bin", &old, &new);

    assert_eq!(report.unchanged_segments, 3);
    assert_eq!(report.removed_segments, 1);
    assert_eq!(report.removed_bytes, 10);
}

#[test]
fn repeated_replacement_preserves_same_position_ranges() {
    let mut old_chunks = Vec::new();
    old_chunks.extend([(1, 10), (2, 10)]);
    old_chunks.extend([(1, 10), (2, 10)]);
    old_chunks.extend([(1, 10), (2, 10)]);

    let mut new_chunks = Vec::new();
    new_chunks.extend([(1, 10), (2, 10)]);
    new_chunks.extend([(9, 10), (10, 10)]);
    new_chunks.extend([(1, 10), (2, 10)]);

    let old = sequence(ChunkSequenceSourceKind::Committed, &old_chunks);
    let new = sequence(ChunkSequenceSourceKind::Committed, &new_chunks);

    let report = compare_sequences("model.bin", &old, &new);
    let metrics = report.chunk_metrics.unwrap();

    assert_eq!(metrics.unchanged_chunks, 4);
    assert_eq!(metrics.removed_chunks, 2);
    assert_eq!(metrics.added_chunks, 2);
    assert_eq!(metrics.changed_byte_ranges_old, vec![(20, 20)]);
    assert_eq!(metrics.changed_byte_ranges_new, vec![(20, 20)]);
}

#[test]
fn reordered_chunks_are_not_treated_as_plain_set_reuse() {
    let old = sequence(ChunkSequenceSourceKind::Committed, &[(1, 10), (2, 10)]);
    let new = sequence(ChunkSequenceSourceKind::Committed, &[(2, 10), (1, 10)]);

    let report = compare_sequences("model.bin", &old, &new);
    let metrics = report.chunk_metrics.unwrap();

    assert_eq!(metrics.unchanged_chunks, 1);
    assert_eq!(metrics.removed_chunks, 1);
    assert_eq!(metrics.added_chunks, 1);
    assert_eq!(metrics.changed_byte_ranges_old, vec![(0, 10)]);
    assert_eq!(metrics.changed_byte_ranges_new, vec![(10, 10)]);
}

#[test]
fn highly_repetitive_sequences_use_bounded_fallback() {
    let mut old_chunks = vec![(1, 1)];
    old_chunks.extend(vec![(7, 1); 1_500]);
    old_chunks.push((2, 1));

    let mut new_chunks = vec![(3, 1)];
    new_chunks.extend(vec![(7, 1); 1_500]);
    new_chunks.push((4, 1));

    let old = sequence(ChunkSequenceSourceKind::Committed, &old_chunks);
    let new = sequence(ChunkSequenceSourceKind::Committed, &new_chunks);
    assert!(potential_match_pairs(&old.spans, &new.spans) > EXACT_MATCH_PAIR_CEILING);

    let report = compare_sequences("model.bin", &old, &new);
    let metrics = report.chunk_metrics.unwrap();

    assert_eq!(metrics.unchanged_chunks, 1_500);
    assert_eq!(metrics.removed_chunks, 2);
    assert_eq!(metrics.added_chunks, 2);
    assert_eq!(metrics.changed_byte_ranges_old, vec![(0, 1), (1_501, 1)]);
    assert_eq!(metrics.changed_byte_ranges_new, vec![(0, 1), (1_501, 1)]);
}

#[test]
fn staged_sequence_records_source_in_metrics() {
    let old = sequence(ChunkSequenceSourceKind::Committed, &[(1, 10)]);
    let new = ChunkSequence::from_staged(hash(9), 20, &[(hash(1), 10), (hash(2), 10)]);

    let report = compare_sequences("model.bin", &old, &new);
    let metrics = report.chunk_metrics.unwrap();

    assert_eq!(metrics.old_source, ChunkSequenceSourceKind::Committed);
    assert_eq!(metrics.new_source, ChunkSequenceSourceKind::Staged);
    assert_eq!(metrics.added_chunks, 1);
}

#[test]
fn dense_matching_selects_the_same_occurrences_as_sparse_matching() {
    let chunks = |len, seed: u32| {
        let mut value = seed;
        (0..len)
            .map(|_| {
                value = value.wrapping_mul(1664525).wrapping_add(1013904223);
                ((value >> 30) as u8, 1)
            })
            .collect::<Vec<_>>()
    };
    for len in [1, 63, 64, 65, 127, 128, 129, 257] {
        for seed in 0..8 {
            let old = sequence(ChunkSequenceSourceKind::Committed, &chunks(len + 2, seed));
            let new = sequence(ChunkSequenceSourceKind::Committed, &chunks(len, seed + 1));
            assert_eq!(
                unanchored_lcs_matches(&old.spans, &new.spans),
                hunt_szymanski_lcs(&old.spans, &new.spans),
                "len={len} seed={seed}"
            );
        }
    }
}
