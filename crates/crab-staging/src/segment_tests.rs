use super::*;

#[test]
fn encode_decode_round_trip() {
    let data = b"hello, segment world!";
    let encoded = encode_record(data);
    let decoded =
        decode_record(&encoded, data.len() as u32, 1, 0).expect("round-trip decode should succeed");
    assert_eq!(&decoded[..], data);
}

#[test]
fn encode_decode_empty_data() {
    let data: &[u8] = b"";
    let encoded = encode_record(data);
    assert_eq!(encoded.len(), 8); // 4 + 0 + 4
    let decoded = decode_record(&encoded, 0, 1, 0).expect("empty data round-trip should succeed");
    assert!(decoded.is_empty());
}

#[test]
fn tampered_data_byte_returns_crc_mismatch() {
    let data = b"original data bytes";
    let mut encoded = encode_record(data);
    // Flip a bit in the data region.
    encoded[6] ^= 0x01;
    let err = decode_record(&encoded, data.len() as u32, 42, 100)
        .expect_err("tampered data should fail CRC");
    assert!(matches!(
        err,
        StagingError::CrcMismatch {
            segment_id: 42,
            offset: 100
        }
    ));
}

#[test]
fn tampered_len_returns_crc_mismatch_without_reading_past_boundary() {
    let data = b"some chunk data";
    let mut encoded = encode_record(data);
    // Corrupt the stored length to a larger value.
    let bad_len: u32 = data.len() as u32 + 999;
    encoded[0..4].copy_from_slice(&bad_len.to_le_bytes());
    // Decode with the *original* expected_len — stored_len != expected_len.
    let err =
        decode_record(&encoded, data.len() as u32, 7, 0).expect_err("mismatched len should fail");
    assert!(matches!(
        err,
        StagingError::CrcMismatch {
            segment_id: 7,
            offset: 0
        }
    ));
}

#[test]
fn tampered_crc32c_field_returns_crc_mismatch() {
    let data = b"crc tamper test";
    let mut encoded = encode_record(data);
    // Flip a bit in the trailing CRC field.
    let crc_offset = 4 + data.len();
    encoded[crc_offset] ^= 0xFF;
    let err =
        decode_record(&encoded, data.len() as u32, 1, 0).expect_err("tampered CRC should fail");
    assert!(matches!(err, StagingError::CrcMismatch { .. }));
}

#[test]
fn truncated_segment_missing_crc_returns_crc_mismatch() {
    let data = b"truncation test data";
    let encoded = encode_record(data);
    // Chop off the last 2 bytes of the CRC trailer.
    let truncated = &encoded[..encoded.len() - 2];
    let err = decode_record(truncated, data.len() as u32, 5, 0)
        .expect_err("truncated record should fail");
    assert!(matches!(
        err,
        StagingError::CrcMismatch {
            segment_id: 5,
            offset: 0
        }
    ));
}

#[test]
fn multiple_records_have_non_overlapping_well_ordered_offsets() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let segments_dir = tmp.path().join("segments");
    let mut writer = SegmentWriter::new(&segments_dir, 1, 1 << 30, 1 << 30).expect("writer");

    let chunks: Vec<Vec<u8>> = vec![
        vec![0xAA; 100],
        vec![0xBB; 200],
        vec![0xCC; 50],
        vec![0xDD; 300],
    ];

    let mut locators = Vec::new();
    for chunk in &chunks {
        locators.push(writer.append(chunk).expect("append"));
    }

    // Offsets must be strictly increasing.
    for pair in locators.windows(2) {
        assert!(
            pair[0].offset < pair[1].offset,
            "offsets must be strictly increasing"
        );
    }

    // Records must not overlap: each record occupies
    // [offset, offset + 4 + length + 4).
    for pair in locators.windows(2) {
        let end_of_first = pair[0].offset + 4 + u64::from(pair[0].length) + 4;
        assert!(end_of_first <= pair[1].offset, "records must not overlap");
    }

    // Verify each locator's length matches the original data.
    for (loc, chunk) in locators.iter().zip(&chunks) {
        assert_eq!(loc.length as usize, chunk.len());
    }
}

#[test]
fn writer_append_and_reader_round_trip() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let segments_dir = tmp.path().join("segments");
    let mut writer = SegmentWriter::new(&segments_dir, 1, 1 << 30, 1 << 30).expect("writer");

    let data = b"round-trip through writer and reader";
    let loc = writer.append(data).expect("append");

    // Read back via SegmentReader on the same current.seg.
    let reader = SegmentReader::open(&segments_dir.join("current.seg"), 1).expect("reader");
    let got = reader.read(loc.offset, loc.length).expect("read");
    assert_eq!(&got[..], data);
}

#[test]
fn writer_append_preserves_record_layout() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let segments_dir = tmp.path().join("segments");
    let mut writer = SegmentWriter::new(&segments_dir, 1, 1 << 30, 1 << 30).expect("writer");

    let data = b"record layout bytes";
    writer.append(data).expect("append");
    drop(writer);

    let raw = std::fs::read(segments_dir.join("current.seg")).expect("read segment");
    assert_eq!(raw, encode_record(data));
}

#[test]
fn writer_append_prepared_preserves_record_layout() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let segments_dir = tmp.path().join("segments");
    let mut writer = SegmentWriter::new(&segments_dir, 1, 1 << 30, 1 << 30).expect("writer");

    let chunks: Vec<&[u8]> = vec![b"first".as_slice(), b"second chunk".as_slice(), b""];
    let records: Vec<PreparedRecord<'_>> = chunks
        .iter()
        .map(|data| PreparedRecord::new(data).expect("prepare"))
        .collect();
    let locators = writer.append_prepared(&records).expect("append prepared");
    drop(writer);

    let mut expected = Vec::new();
    for chunk in &chunks {
        expected.extend_from_slice(&encode_record(chunk));
    }
    let raw = std::fs::read(segments_dir.join("current.seg")).expect("read segment");

    assert_eq!(locators.len(), chunks.len());
    assert_eq!(raw, expected);
}

#[test]
fn reader_pool_caches_and_evicts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let segments_dir = tmp.path().join("segments");
    std::fs::create_dir_all(&segments_dir).expect("mkdir");

    // Create two sealed segment files with one record each.
    for seg_id in 1..=3u64 {
        let mut w = SegmentWriter::new(&segments_dir, seg_id, 1 << 30, 1 << 30).expect("writer");
        w.append(&[seg_id as u8; 16]).expect("append");
        w.seal(&segments_dir).expect("seal");
    }

    // Pool with capacity 2 — third access should evict the oldest.
    let pool = ReaderPool::new(segments_dir, 2);

    let r1 = pool.get(1).expect("get seg 1");
    assert_eq!(r1.segment_id(), 1);

    let r2 = pool.get(2).expect("get seg 2");
    assert_eq!(r2.segment_id(), 2);

    // This should evict segment 1.
    let r3 = pool.get(3).expect("get seg 3");
    assert_eq!(r3.segment_id(), 3);

    // Segment 1 was evicted but can be re-opened.
    let r1_again = pool.get(1).expect("get seg 1 again");
    assert_eq!(r1_again.segment_id(), 1);
}

#[test]
fn seal_renames_current_to_id_based_name() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let segments_dir = tmp.path().join("segments");
    let mut writer = SegmentWriter::new(&segments_dir, 42, 1 << 30, 1 << 30).expect("writer");
    let locator = writer.append(b"seal test").expect("append");
    writer.seal(&segments_dir).expect("seal");

    assert!(!segments_dir.join("current.seg").exists());
    assert!(segments_dir.join("000000000000002a.seg").exists());
    let reader = SegmentReader::open(&segments_dir.join("000000000000002a.seg"), 42)
        .expect("reopen sealed segment");
    assert_eq!(
        reader
            .read(locator.offset, locator.length)
            .expect("verified sealed record"),
        Bytes::from_static(b"seal test")
    );
}

#[test]
fn append_exceeding_hard_cap_returns_configuration_error() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let segments_dir = tmp.path().join("segments");
    // Hard cap of 20 bytes — a 100-byte chunk + 8 framing = 108 > 20.
    let mut writer = SegmentWriter::new(&segments_dir, 1, 10, 20).expect("writer");
    let err = writer
        .append(&[0u8; 100])
        .expect_err("should exceed hard cap");
    assert!(matches!(err, StagingError::Configuration { .. }));
}
