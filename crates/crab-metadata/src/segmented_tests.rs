use super::*;

fn valid_hash(ch: char) -> String {
    std::iter::repeat_n(ch, 64).collect()
}

fn segment_ref(kind: SegmentKind, ch: char) -> SegmentRef {
    let hash = valid_hash(ch);
    SegmentRef {
        path: segment_relative_path(kind, &hash),
        hash,
        generation: 4,
        records: 2,
        bytes: 99,
        snapshot: false,
    }
}

#[test]
fn pack_segment_round_trips_jsonl() {
    let entries = vec![PackSegmentEntry {
        pack_id: "pack-a".to_owned(),
        size: 42,
        content_hash: "abc".to_owned(),
        ref_tips: vec!["tip".to_owned()],
        object_count: 7,
    }];
    let bytes = to_jsonl(&entries).unwrap();
    let parsed: Vec<PackSegmentEntry> = from_jsonl(&bytes, "pack-segment").unwrap();
    assert_eq!(parsed, entries);
}

#[test]
fn append_updates_generation_counts_and_bytes() {
    let segment = SegmentRef {
        generation: 3,
        ..segment_ref(SegmentKind::Pack, 'a')
    };
    let index = append_segment(SegmentIndex::default(), segment);
    assert_eq!(index.generation, 3);
    assert_eq!(index.total_records, 2);
    assert_eq!(index.total_bytes, 99);
    assert_eq!(index.segments.len(), 1);
}

#[test]
fn compact_snapshot_replaces_prior_segments() {
    let segment = SegmentRef {
        generation: 8,
        records: 10,
        bytes: 500,
        ..segment_ref(SegmentKind::Shard, 'b')
    };
    let index = compact_to_snapshot(8, segment);
    assert_eq!(index.segments.len(), 1);
    assert!(index.segments[0].snapshot);
    assert_eq!(index.total_records, 10);
}

#[test]
fn parse_segment_index_reports_malformed_json_as_corrupt_object() {
    let error = parse_segment_index(b"{", "metadata/pack/indexes/bad.json").unwrap_err();

    assert!(error.to_string().contains("invalid segment index JSON"));
}

#[test]
fn segment_index_validation_accepts_matching_totals() {
    let index = append_segment(SegmentIndex::default(), segment_ref(SegmentKind::Pack, 'c'));

    validate_segment_index_shape(SegmentKind::Pack, &index).unwrap();
}

#[test]
fn segment_index_validation_rejects_malformed_shape() {
    let mut index = append_segment(
        SegmentIndex::default(),
        segment_ref(SegmentKind::Shard, 'd'),
    );
    index.segments[0].path = "metadata/shard/segments/other.jsonl".to_owned();
    assert!(validate_segment_index_shape(SegmentKind::Shard, &index).is_err());

    let mut bad_total =
        append_segment(SegmentIndex::default(), segment_ref(SegmentKind::Pack, 'e'));
    bad_total.total_records = 10;
    assert!(validate_segment_index_shape(SegmentKind::Pack, &bad_total).is_err());
}

#[test]
fn append_only_index_validation_rejects_rewritten_base() {
    let base = append_segment(SegmentIndex::default(), segment_ref(SegmentKind::Pack, 'f'));
    let candidate = append_segment(SegmentIndex::default(), segment_ref(SegmentKind::Pack, '1'));

    assert!(validate_append_only_index(SegmentKind::Pack, &base, &candidate).is_err());
}

#[test]
fn parse_segment_records_rejects_record_count_mismatch() {
    let segment = SegmentRef {
        records: 2,
        ..segment_ref(SegmentKind::Shard, 'a')
    };
    let bytes = to_jsonl(&[ShardSegmentEntry {
        shard_hash: valid_hash('b'),
        size: 0,
    }])
    .unwrap();

    assert!(
        parse_segment_records::<ShardSegmentEntry>(
            SegmentKind::Shard,
            &segment,
            &bytes,
            "metadata/shard/segments/bad.jsonl",
        )
        .is_err()
    );
}

#[test]
fn shard_segment_entry_validation_rejects_malformed_hash() {
    let segment = SegmentRef {
        records: 1,
        ..segment_ref(SegmentKind::Shard, 'c')
    };
    let bytes = to_jsonl(&[ShardSegmentEntry {
        shard_hash: "not-a-hash".to_owned(),
        size: 0,
    }])
    .unwrap();

    assert!(parse_shard_segment_entries(&segment, &bytes, "shard-segment").is_err());
}
