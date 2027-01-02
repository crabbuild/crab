use super::*;
use crab_xet::hash::MerkleHash;

fn make_entry(hash_seed: u64, start: u32, end: u32, bytes: u32) -> FileDataSequenceEntry {
    FileDataSequenceEntry::new(
        MerkleHash::from([hash_seed, hash_seed, hash_seed, hash_seed]),
        bytes,
        start,
        end,
    )
}

#[test]
fn identical_lists_report_zero_changes() {
    let terms = vec![make_entry(1, 0, 3, 1000), make_entry(2, 0, 5, 2000)];
    let report = compare_terms("test.bin", &terms, &terms, 3000, 3000);

    assert_eq!(report.unchanged_segments, 2);
    assert_eq!(report.removed_segments, 0);
    assert_eq!(report.added_segments, 0);
    assert_eq!(report.unchanged_bytes, 3000);
    assert_eq!(report.removed_bytes, 0);
    assert_eq!(report.added_bytes, 0);
    assert_eq!(report.delta_bytes, 0);
    assert_eq!(report.status, FileStatus::Modified);
    assert!(report.changed_byte_ranges.is_empty());
}

#[test]
fn repeated_term_details_pair_the_last_occurrence_with_the_new_size() {
    let old = [make_entry(7, 0, 1, 10), make_entry(7, 0, 1, 15)];
    let new = [make_entry(7, 0, 1, 20)];
    let report = compare_terms("test.bin", &old, &new, 25, 20);
    let hash = new[0].xorb_hash.to_string();
    let details = &report.segment_details;
    assert_eq!(details[0].status, SegmentStatus::Removed);
    assert_eq!(details[0].bytes, 10);
    assert_eq!(details[1].status, SegmentStatus::Unchanged);
    assert_eq!(details[1].old_xorb_hash.as_ref(), Some(&hash));
    assert_eq!(details[1].new_xorb_hash.as_ref(), Some(&hash));
    assert_eq!(details[1].bytes, 20);
}

#[test]
fn large_duplicate_lists_preserve_occurrence_counts() {
    let old = vec![make_entry(1, 0, 1, 10); LCS_SEGMENT_CEILING / 2 + 1];
    let mut new = old.clone();
    new.push(make_entry(1, 0, 1, 10));

    for (old, new) in [(&old, &new), (&new, &old)] {
        let report = compare_terms(
            "repeated.bin",
            old,
            new,
            old.len() as u64 * 10,
            new.len() as u64 * 10,
        );

        assert_eq!(
            (
                report.unchanged_bytes + report.removed_bytes,
                report.unchanged_bytes + report.added_bytes,
                report.segment_details.len(),
            ),
            (
                old.len() as u64 * 10,
                new.len() as u64 * 10,
                old.len().max(new.len())
            ),
        );
    }
}

#[test]
fn large_reordered_lists_only_pair_equal_segments() {
    let old: Vec<_> = (0..=LCS_SEGMENT_CEILING / 2)
        .map(|seed| make_entry(seed as u64, 0, 1, 10))
        .collect();
    let mut new = old.clone();
    new.reverse();
    let size = old.len() as u64 * 10;
    let report = compare_terms("reordered.bin", &old, &new, size, size);

    assert!(report.segment_details.iter().all(|detail| {
        detail.status != SegmentStatus::Unchanged
            || (detail.old_xorb_hash == detail.new_xorb_hash
                && detail.old_chunk_range == detail.new_chunk_range)
    }));
}

#[test]
fn added_file_all_segments_added() {
    let new_terms = vec![make_entry(1, 0, 3, 1000), make_entry(2, 0, 5, 2000)];
    let report = compare_terms("new.bin", &[], &new_terms, 0, 3000);

    assert_eq!(report.status, FileStatus::Added);
    assert_eq!(report.added_segments, 2);
    assert_eq!(report.added_bytes, 3000);
    assert_eq!(report.delta_bytes, 3000);
    assert_eq!(report.unchanged_segments, 0);
    assert_eq!(report.removed_segments, 0);
    assert_eq!(report.dedup_ratio, 0.0);
}

#[test]
fn deleted_file_all_segments_removed() {
    let old_terms = vec![make_entry(1, 0, 3, 1000), make_entry(2, 0, 5, 2000)];
    let report = compare_terms("old.bin", &old_terms, &[], 3000, 0);

    assert_eq!(report.status, FileStatus::Deleted);
    assert_eq!(report.removed_segments, 2);
    assert_eq!(report.removed_bytes, 3000);
    assert_eq!(report.delta_bytes, 0);
    assert_eq!(report.unchanged_segments, 0);
    assert_eq!(report.added_segments, 0);
    assert_eq!(report.dedup_ratio, 0.0);
}

#[test]
fn one_segment_changed_in_middle() {
    let old = vec![
        make_entry(1, 0, 3, 1000),
        make_entry(2, 0, 5, 2000),
        make_entry(3, 0, 2, 500),
    ];
    let new = vec![
        make_entry(1, 0, 3, 1000),
        make_entry(99, 0, 5, 2500),
        make_entry(3, 0, 2, 500),
    ];
    let report = compare_terms("mod.bin", &old, &new, 3500, 4000);

    assert_eq!(report.unchanged_segments, 2);
    assert_eq!(report.removed_segments, 1);
    assert_eq!(report.added_segments, 1);
    assert_eq!(report.unchanged_bytes, 1500);
    assert_eq!(report.removed_bytes, 2000);
    assert_eq!(report.added_bytes, 2500);
    assert_eq!(report.delta_bytes, 2500);
    assert_eq!(report.changed_byte_ranges, vec![(1000, 2500)]);
}

#[test]
fn segment_counts_add_up() {
    let old = vec![make_entry(1, 0, 3, 1000), make_entry(2, 0, 5, 2000)];
    let new = vec![
        make_entry(1, 0, 3, 1000),
        make_entry(3, 0, 5, 3000),
        make_entry(4, 0, 2, 500),
    ];
    let report = compare_terms("test.bin", &old, &new, 3000, 4500);

    assert_eq!(
        report.unchanged_segments + report.removed_segments,
        old.len() as u32
    );
    assert_eq!(
        report.unchanged_segments + report.added_segments,
        new.len() as u32
    );
}

#[test]
fn byte_sums_consistent() {
    let old = vec![make_entry(1, 0, 3, 1000), make_entry(2, 0, 5, 2000)];
    let new = vec![make_entry(1, 0, 3, 1000), make_entry(3, 0, 5, 3000)];
    let old_total: u64 = old.iter().map(|e| e.unpacked_segment_bytes as u64).sum();
    let new_total: u64 = new.iter().map(|e| e.unpacked_segment_bytes as u64).sum();
    let report = compare_terms("test.bin", &old, &new, old_total, new_total);

    assert_eq!(report.unchanged_bytes + report.removed_bytes, old_total);
    assert_eq!(report.unchanged_bytes + report.added_bytes, new_total);
    assert_eq!(report.delta_bytes, report.added_bytes);
}

#[test]
fn dedup_ratio_computed_correctly() {
    let old = vec![make_entry(1, 0, 3, 8000)];
    let new = vec![make_entry(1, 0, 3, 8000), make_entry(2, 0, 5, 2000)];
    let report = compare_terms("test.bin", &old, &new, 8000, 10000);

    // unchanged_bytes = 8000, max(8000, 10000) = 10000
    assert!((report.dedup_ratio - 0.8).abs() < 1e-10);
}

#[test]
fn both_empty_reports_no_changes() {
    let report = compare_terms("empty.bin", &[], &[], 0, 0);

    assert_eq!(report.unchanged_segments, 0);
    assert_eq!(report.removed_segments, 0);
    assert_eq!(report.added_segments, 0);
    assert_eq!(report.delta_bytes, 0);
}

#[test]
fn contiguous_changed_ranges_merged() {
    let old = vec![
        make_entry(1, 0, 1, 100),
        make_entry(2, 0, 1, 200),
        make_entry(3, 0, 1, 300),
        make_entry(4, 0, 1, 400),
    ];
    // Change middle two segments.
    let new = vec![
        make_entry(1, 0, 1, 100),
        make_entry(20, 0, 1, 200),
        make_entry(30, 0, 1, 300),
        make_entry(4, 0, 1, 400),
    ];
    let report = compare_terms("test.bin", &old, &new, 1000, 1000);

    // Two contiguous changed segments should merge into one range.
    assert_eq!(report.changed_byte_ranges, vec![(100, 500)]);
}

#[test]
fn packed_rows_preserve_term_ties_and_ranges_across_word_boundaries() {
    // A scalar reference preserves the choice of occurrence, including ties
    // where two valid LCS lengths would produce different byte ranges.
    for len in [1, 2, 63, 64, 65, 127, 128, 129, 257] {
        let old: Vec<_> = (0..len).map(|i| make_entry(i % 7, 0, 1, 1)).collect();
        let new: Vec<_> = (0..len + 5)
            .map(|i| make_entry((i * 3) % 9, 0, 1, 1))
            .collect();
        let mut table = vec![vec![0; new.len() + 1]; old.len() + 1];
        for (i, left) in old.iter().enumerate() {
            for (j, right) in new.iter().enumerate() {
                table[i + 1][j + 1] = if segment_key(left) == segment_key(right) {
                    table[i][j] + 1
                } else {
                    table[i][j + 1].max(table[i + 1][j])
                };
            }
        }
        let (mut i, mut j) = (old.len(), new.len());
        let mut expected = Vec::new();
        while i > 0 && j > 0 {
            if segment_key(&old[i - 1]) == segment_key(&new[j - 1]) {
                expected.push((j - 1, i - 1));
                i -= 1;
                j -= 1;
            } else if table[i - 1][j] >= table[i][j - 1] {
                i -= 1;
            } else {
                j -= 1;
            }
        }
        expected.reverse();
        assert_eq!(
            exact_matches(&new, &old, segment_key, TieBreak::Diagonal),
            expected,
            "len={len}"
        );
    }
}

#[test]
fn exact_limit_pairs_the_last_duplicate_even_with_uneven_inputs() {
    let mut old = vec![make_entry(1, 0, 1, 1); LCS_SEGMENT_CEILING - 1];
    old.last_mut().unwrap().unpacked_segment_bytes = 9;
    let report = compare_terms("repeated", &old, &[make_entry(1, 0, 1, 9)], 8199, 9);
    assert_eq!(report.unchanged_bytes, 9);
}
