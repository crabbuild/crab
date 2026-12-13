use std::sync::Arc;

use bytes::Bytes;
use xet_core_structures::metadata_shard::file_structs::{
    FileDataSequenceEntry, FileDataSequenceHeader, FileMetadataExt, MDBFileInfo,
};
use xet_core_structures::metadata_shard::shard_format::MDBShardInfo;
use xet_core_structures::metadata_shard::xorb_structs::{
    MDBXorbInfo, XorbChunkSequenceEntry, XorbChunkSequenceHeader,
};

use super::*;
use crate::shard::ShardWriter;

fn make_xorb(seed: u64, num_chunks: usize) -> Arc<MDBXorbInfo> {
    let xorb_hash = MerkleHash::from([seed, seed, seed, seed]);
    let chunks: Vec<XorbChunkSequenceEntry> = (0..num_chunks)
        .map(|i| {
            let h = seed.wrapping_add(i as u64 + 1);
            XorbChunkSequenceEntry::new(MerkleHash::from([h, h, h, h]), 1024u32, (i as u32) * 1024)
        })
        .collect();
    Arc::new(MDBXorbInfo {
        metadata: XorbChunkSequenceHeader::new(xorb_hash, num_chunks, num_chunks * 1024),
        chunks,
    })
}

fn make_file(seed: u64, xorb_seed: u64) -> MDBFileInfo {
    let file_hash = MerkleHash::from([seed, seed, seed, seed]);
    MDBFileInfo {
        metadata: FileDataSequenceHeader::new(file_hash, 1u32, false, false),
        segments: vec![FileDataSequenceEntry::new(
            MerkleHash::from([xorb_seed, xorb_seed, xorb_seed, xorb_seed]),
            1024u32,
            0u32,
            1u32,
        )],
        verification: vec![],
        metadata_ext: None,
    }
}

#[test]
fn materialized_recipes_bound_repeated_chunk_occurrences() {
    let mut writer = ShardWriter::new();
    writer.add_xorb(make_xorb(1, 2)).unwrap();
    let mut file = make_file(100, 1);
    file.metadata = FileDataSequenceHeader::new(file.metadata.file_hash, 3u32, false, false);
    file.segments =
        vec![FileDataSequenceEntry::new(MerkleHash::from([1u64; 4]), 2048u32, 0u32, 2u32); 3];
    let selected = HashSet::from([file.metadata.file_hash]);
    writer.add_file(file).unwrap();
    let (bytes, _) = writer.finalize().unwrap();
    let bytes = Bytes::from(bytes);
    for limit in [4, 6] {
        let combined = extract_file_and_chunk_entries_from_reader_with_limits(
            &mut std::io::Cursor::new(&bytes),
            1,
            limit,
        )
        .map(|(recipes, _)| recipes);
        let full = extract_file_recipes_from_reader_with_limits(
            &mut std::io::Cursor::new(&bytes),
            1,
            limit,
        );
        let selected = extract_file_recipes_for_hashes_with_limit(&bytes, &selected, limit);
        for result in [combined, full, selected] {
            if limit == 4 {
                assert!(
                    matches!(result, Err(XetError::CorruptObject { reason, .. }) if reason.contains("chunk occurrences"))
                );
            } else {
                assert_eq!(result.unwrap()[0].chunks.len(), 6);
            }
        }
    }
}

/// A freshly built shard round-trips through both extractors:
/// every xorb chunk appears in `extract_chunk_entries_streaming`
/// and every file appears in `extract_file_entries_streaming`
/// paired with the caller-supplied shard hash.
#[test]
fn round_trip_extracts_chunks_and_files() {
    let mut writer = ShardWriter::new();
    writer.add_xorb(make_xorb(1, 3)).expect("add xorb 1");
    writer.add_xorb(make_xorb(2, 2)).expect("add xorb 2");
    writer.add_file(make_file(100, 1)).expect("add file 1");
    writer.add_file(make_file(200, 2)).expect("add file 2");
    let (bytes, shard_hash) = writer.finalize().expect("finalize");
    let bytes = Bytes::from(bytes);

    let chunk_entries = extract_chunk_entries_streaming(&bytes);
    assert_eq!(
        chunk_entries.len(),
        5,
        "2 xorbs with 3 + 2 chunks must yield 5 chunk entries"
    );

    let file_entries = extract_file_entries_streaming(&bytes, shard_hash);
    assert_eq!(file_entries.len(), 2, "both file entries must surface");
    for (_, stored_shard) in &file_entries {
        assert_eq!(
            *stored_shard, shard_hash,
            "every entry must be tagged with the caller-supplied shard hash"
        );
    }

    let mut reader = std::io::Cursor::new(bytes.as_ref());
    let file_xorb_hashes = extract_file_xorb_hashes_from_reader(&mut reader).unwrap();
    assert_eq!(
        file_xorb_hashes,
        vec![
            MerkleHash::from([1, 1, 1, 1]),
            MerkleHash::from([2, 2, 2, 2])
        ]
    );

    let mut limited_reader = std::io::Cursor::new(bytes.as_ref());
    let limited = extract_file_xorb_hashes_from_reader_with_limit(&mut limited_reader, 1);
    assert!(
        limited.is_err(),
        "the per-shard xorb-reference cap must fail closed"
    );

    let recipes = extract_file_recipes(&bytes).expect("extract recipes");
    assert_eq!(recipes.len(), 2);
    assert_eq!(recipes[0].chunks.len(), 1);
    assert_eq!(recipes[0].chunks[0].1, 1024);

    let mut reader = std::io::Cursor::new(bytes.as_ref());
    let (streamed_recipes, streamed_chunks) =
        extract_file_and_chunk_entries_from_reader(&mut reader).unwrap();
    assert_eq!(streamed_recipes, recipes);
    assert_eq!(streamed_chunks, chunk_entries);

    let mut limited_reader = std::io::Cursor::new(bytes.as_ref());
    assert!(
        extract_file_and_chunk_entries_from_reader_with_limits(&mut limited_reader, 1, 5).is_err()
    );
    let mut limited_reader = std::io::Cursor::new(bytes.as_ref());
    assert!(
        extract_file_and_chunk_entries_from_reader_with_limits(&mut limited_reader, 2, 4).is_err()
    );
    let mut limited_reader = std::io::Cursor::new(bytes.as_ref());
    assert!(extract_file_recipes_from_reader_with_limits(&mut limited_reader, 2, 4).is_err());

    let selected = HashSet::from([MerkleHash::from([100, 100, 100, 100])]);
    let mut targeted_reader = std::io::Cursor::new(bytes.as_ref());
    let targeted = extract_file_recipes_for_hashes_from_reader_with_limits(
        &mut targeted_reader,
        &selected,
        2,
        3,
    )
    .expect("unselected recipe terms must not consume the lookup limit");
    assert_eq!(targeted.len(), 1);
    assert_eq!(
        targeted[0].file_hash,
        MerkleHash::from([100, 100, 100, 100])
    );

    let mut visited_files = Vec::new();
    let mut reader = std::io::Cursor::new(bytes.as_ref());
    let file_count = visit_file_entries_from_reader(&mut reader, |file_hash, terms| {
        visited_files.push((file_hash, terms.collect::<Vec<_>>()));
        Ok(())
    })
    .expect("visit files");
    assert_eq!(file_count, 2);
    assert_eq!(visited_files.len(), 2);
    assert_eq!(visited_files[0].1.len(), 1);
    assert_eq!(visited_files[0].1[0].chunk_index_start, 0);
    assert_eq!(visited_files[0].1[0].chunk_index_end, 1);

    let mut visited_chunks = Vec::new();
    let mut reader = std::io::Cursor::new(bytes.as_ref());
    let chunk_count =
        visit_xorb_chunks_from_reader(&mut reader, |xorb_hash, chunk_index, chunk_hash, size| {
            visited_chunks.push((xorb_hash, chunk_index, chunk_hash, size));
            Ok(())
        })
        .expect("visit chunks");
    assert_eq!(chunk_count, 5);
    assert_eq!(visited_chunks.len(), 5);
    assert_eq!(visited_chunks[0].1, 0);
    assert_eq!(visited_chunks[0].3, 1024);
}

/// Xet clients upload a shard cut before its lookup tables and footer.
#[test]
fn uploaded_shards_without_a_footer_keep_their_sha256() {
    let mut file = make_file(100, 1);
    file.metadata = FileDataSequenceHeader::new(file.metadata.file_hash, 1u32, false, true);
    file.metadata_ext = Some(FileMetadataExt::new(MerkleHash::from([7u64; 4])));
    let mut writer = ShardWriter::new();
    writer.add_xorb(make_xorb(1, 1)).unwrap();
    writer.add_file(file.clone()).unwrap();
    let (bytes, _) = writer.finalize().unwrap();
    let shard = MDBShardInfo::load_from_reader(&mut std::io::Cursor::new(&bytes)).unwrap();
    let uploaded = &bytes[..shard.metadata.file_lookup_offset as usize];
    assert_eq!(extract_file_infos(uploaded).unwrap(), vec![file]);
}

#[test]
fn strip_bloom_trailer_passes_plain_v1_unchanged() {
    let data = vec![0u8; 64];
    let stripped = strip_bloom_trailer(&data);
    assert_eq!(stripped.len(), data.len());
}

#[test]
fn extractors_return_empty_on_garbage_bytes() {
    let garbage = Bytes::from_static(b"not a shard");
    assert!(extract_chunk_entries_streaming(&garbage).is_empty());
    assert!(extract_file_entries_streaming(&garbage, MerkleHash::default()).is_empty());
}

#[test]
fn streaming_visitor_replays_more_than_legacy_materialization_limit() {
    let chunk_count = MAX_SHARD_CHUNK_ENTRIES + 1;
    let mut writer = ShardWriter::new();
    writer
        .add_xorb(make_xorb(900, chunk_count))
        .expect("add large xorb metadata");
    let (bytes, _) = writer.finalize().expect("finalize large shard");
    let mut reader = std::io::Cursor::new(bytes);
    let visited = visit_xorb_chunks_from_reader(
        &mut reader,
        |_xorb_hash, _chunk_index, _chunk_hash, _size| Ok(()),
    )
    .expect("streaming visitor must not impose the old materialization cap");

    assert_eq!(visited, chunk_count as u64);
}
