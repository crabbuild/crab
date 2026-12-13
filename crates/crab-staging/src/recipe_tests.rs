use super::*;

fn hash(byte: u8) -> MerkleHash {
    MerkleHash::from([byte; 32])
}

#[test]
fn repeated_chunks_contribute_distinct_ordered_terms() {
    let chunks = [(hash(1), 3), (hash(2), 5), (hash(1), 3)];
    let recipe =
        FileRecipe::from_staged_chunks(ChunkingPolicyId::XetGearV1_64KiB, hash(9), 11, &chunks)
            .unwrap();
    let reordered = FileRecipe::from_staged_chunks(
        ChunkingPolicyId::XetGearV1_64KiB,
        hash(9),
        11,
        &[(hash(1), 3), (hash(1), 3), (hash(2), 5)],
    )
    .unwrap();

    assert_eq!(recipe.chunk_count(), 3);
    assert_ne!(recipe.sequence_hash(), reordered.sequence_hash());
}

#[test]
fn checked_construction_rejects_size_mismatch() {
    let error = FileRecipe::from_staged_chunks(
        ChunkingPolicyId::XetGearV1_64KiB,
        hash(9),
        9,
        &[(hash(1), 8)],
    )
    .unwrap_err();

    assert!(matches!(error, StagingError::StagingCorrupt(_)));
}

#[test]
fn recorder_is_constant_size_and_matches_reference_identity() {
    let chunks = (0u32..10_000)
        .map(|index| {
            (
                hash(u8::try_from(index % 3 + 1).unwrap()),
                u64::from(index % 11 + 1),
            )
        })
        .collect::<Vec<_>>();
    let mut recorder = RecipeRecorder::new(ChunkingPolicyId::XetGearV1_64KiB);
    for (chunk_hash, size) in &chunks {
        recorder.record(*chunk_hash, *size).unwrap();
        assert!(recorder.page_buffer.len() < RECIPE_PAGE_ENTRIES);
    }
    let file_size = chunks.iter().map(|(_, size)| *size).sum();

    let recipe = recorder.seal(hash(9), file_size).unwrap();
    let reference = FileRecipe::from_staged_chunks(
        ChunkingPolicyId::XetGearV1_64KiB,
        hash(9),
        file_size,
        &chunks,
    )
    .unwrap();

    assert_eq!(recipe, reference);
}

#[test]
fn recorder_rejects_byte_count_overflow() {
    let mut recorder = RecipeRecorder::new(ChunkingPolicyId::XetGearV1_64KiB);
    recorder.record(hash(1), u64::MAX).unwrap();

    let error = recorder.record(hash(2), 1).unwrap_err();

    assert!(matches!(error, StagingError::StagingCorrupt(_)));
}

#[test]
fn recorder_rejects_seal_size_mismatch() {
    let mut recorder = RecipeRecorder::new(ChunkingPolicyId::XetGearV1_64KiB);
    recorder.record(hash(1), 8).unwrap();

    let error = recorder.seal(hash(9), 9).unwrap_err();

    assert!(matches!(error, StagingError::StagingCorrupt(_)));
}
