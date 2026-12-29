use super::*;

#[cfg(feature = "storage")]
#[test]
fn dictionary_and_filter_pages_have_distinct_wire_kinds() {
    let cases = [
        (
            Kind::VisibilityDictionary,
            Kind::CapsuleChunkFilters,
            vec![(b"abcdefghijklmnopqrst".to_vec(), b"payload!".to_vec())],
        ),
        (
            Kind::CapsuleChunkFilters,
            Kind::VisibilityDictionary,
            vec![(0_u32.to_be_bytes().to_vec(), b"filters!".to_vec())],
        ),
    ];
    for (kind, other, rows) in cases {
        let mut writer = Writer::default();
        let root = writer.tree(kind, rows.clone()).unwrap();
        let body = writer.bytes.as_slice();
        let size = body.len() as u64;
        assert_ne!(kind as u8, other as u8);
        assert!(
            matches!(decode(body, &root, kind, size, "fixture"), Ok(Page::Leaf(leaf)) if leaf.to_rows() == rows)
        );
        assert!(decode(body, &root, other, size, "fixture").is_err());
        let mut forged = root.clone();
        forged.first = vec![0; other.key_bytes()];
        forged.last = forged.first.clone();
        assert!(decode(body, &forged, other, size, "fixture").is_err());
        let mut wrong_tag = body.to_vec();
        wrong_tag[8] = other as u8;
        let mut resigned = root.clone();
        resigned.hash = *blake3::hash(&wrong_tag).as_bytes();
        assert!(decode(&wrong_tag, &resigned, kind, size, "fixture").is_err());
    }
}

fn rows(count: u32, value_bytes: usize) -> Rows {
    (0..count)
        .map(|index| (index.to_be_bytes().to_vec(), vec![7; value_bytes]))
        .collect()
}

#[test]
fn streamed_pages_reject_cross_page_ordering_gaps_and_input_errors() {
    let boundary = (TARGET_BYTES - HEADER) / (4 + 4 + 1000);
    for invalid in [0, boundary as u32 - 1, boundary as u32 + 1] {
        let mut writer = Writer::default();
        let rows = (0..boundary as u32)
            .chain(std::iter::once(invalid))
            .map(|key| Ok((key.to_be_bytes(), [7; 1000])));
        assert!(writer.tree_from_iter(Kind::Records, rows).is_err());
    }
    let mut writer = Writer::default();
    let rows = (0..boundary as u32)
        .map(|key| Ok((key.to_be_bytes(), [7; 1000])))
        .chain(std::iter::once(Err(corruption("input failed"))));
    assert!(writer.tree_from_iter(Kind::Records, rows).is_err());
    assert!(
        Writer::default()
            .tree_from_iter(Kind::Records, [Ok(([0; 3], []))])
            .is_err()
    );
    assert!(
        Writer::default()
            .tree_from_iter(Kind::Records, [Ok(([0; 4], vec![0; MAX_BYTES]))])
            .is_err()
    );
}

#[test]
fn large_trees_page_their_internal_directories() {
    let expected = rows(20_000, 1000);
    let mut writer = Writer::default();
    let root = writer.tree(Kind::Records, expected.clone()).unwrap();
    let actual = scan(
        &writer.bytes,
        &root,
        Kind::Records,
        "tree",
        &mut Default::default(),
    )
    .unwrap();
    assert_eq!(
        (
            root.height >= 2,
            writer
                .pages
                .values()
                .all(|page| page.bytes as usize <= MAX_BYTES),
            actual == expected
        ),
        (true, true, true)
    );
}

#[test]
fn authenticated_directories_reject_overlapping_routing() {
    let mut writer = Writer::default();
    let mut root = writer.tree(Kind::Records, rows(100, 1000)).unwrap();
    let mut body = page_bytes(&writer.bytes, &root, "tree").unwrap().to_vec();
    let first = body[HEADER..HEADER + ref_bytes(Kind::Records)].to_vec();
    body[HEADER + ref_bytes(Kind::Records)..HEADER + 2 * ref_bytes(Kind::Records)]
        .copy_from_slice(&first);
    root.hash = *blake3::hash(&body).as_bytes();
    assert!(
        decode(
            &body,
            &root,
            Kind::Records,
            writer.bytes.len() as u64,
            "tree"
        )
        .is_err()
    );
}

#[test]
fn page_counts_cannot_allocate_beyond_encoded_bytes() {
    let mut writer = Writer::default();
    let mut root = writer.tree(Kind::Records, rows(3, 48)).unwrap();
    let mut body = page_bytes(&writer.bytes, &root, "tree").unwrap().to_vec();
    body[10..14].copy_from_slice(&u32::MAX.to_le_bytes());
    root.hash = *blake3::hash(&body).as_bytes();
    assert!(
        decode(
            &body,
            &root,
            Kind::Records,
            writer.bytes.len() as u64,
            "tree"
        )
        .is_err()
    );
}

#[test]
fn page_hash_lengths_and_bounds_are_checked_before_decoding() {
    let mut writer = Writer::default();
    let root = writer.tree(Kind::Records, rows(3, 48)).unwrap();
    let body = page_bytes(&writer.bytes, &root, "tree").unwrap().to_vec();
    let mut invalid = root.clone();
    invalid.first = 1u32.to_be_bytes().to_vec();
    let mut damaged = body.clone();
    damaged[HEADER] ^= 1;
    let oversized = PageRef {
        bytes: (MAX_BYTES + 1) as u32,
        ..root.clone()
    };
    assert_eq!(
        (
            decode(
                &body,
                &invalid,
                Kind::Records,
                writer.bytes.len() as u64,
                "tree"
            )
            .is_err(),
            decode(
                &damaged,
                &root,
                Kind::Records,
                writer.bytes.len() as u64,
                "tree"
            )
            .is_err(),
            oversized.validate(Kind::Records, u64::MAX).is_err()
        ),
        (true, true, true)
    );
}

proptest::proptest! {
    #[test]
    fn ordered_page_trees_round_trip(count in 1u32..1000, value in proptest::collection::vec(proptest::num::u8::ANY, 0..300)) {
        let expected = (0..count).map(|index| (index.to_be_bytes().to_vec(), value.clone())).collect::<Rows>();
        let mut writer = Writer::default();
        let root = writer.tree(Kind::Records, expected.clone()).unwrap();
        let actual = scan(&writer.bytes, &root, Kind::Records, "tree", &mut Default::default()).unwrap();
        proptest::prop_assert_eq!(actual, expected);
    }
}
