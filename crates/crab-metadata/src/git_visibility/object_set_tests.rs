use super::*;

fn dictionary(count: usize) -> Arc<GitVisibilityDictionary> {
    GitVisibilityDictionary::new((0..count).map(|index| format!("{index:040x}")).collect()).unwrap()
}

fn objects(dictionary: Arc<GitVisibilityDictionary>, positions: &[usize]) -> GitVisibilityObjects {
    let mut chunks =
        vec![[0; VISIBILITY_CHUNK_BYTES]; dictionary.objects.len().div_ceil(CHUNK_BITS)];
    for &position in positions {
        chunks[position / CHUNK_BITS][position % CHUNK_BITS / 8] |= 1 << (position % 8);
    }
    GitVisibilityObjects::from_shared_chunks(dictionary, chunks.into_iter().map(Arc::new).collect())
        .unwrap()
}

#[test]
fn binary_memberships_preserve_gaps_across_list_sparse_and_bitmap_sets() {
    let dictionary = dictionary(2051);
    let positions = [0_u32, 7, 1023, 1024, 2050];
    let expected = positions.map(|position| {
        let mut oid = [0; 20];
        oid[16..].copy_from_slice(&position.to_be_bytes());
        oid
    });
    let list: GitVisibilityObjects = positions
        .iter()
        .map(|position| format!("{position:040x}"))
        .collect::<Vec<_>>()
        .into();
    let sparse =
        GitVisibilityObjects::from_shared_ordinals(dictionary.clone(), positions.to_vec()).unwrap();
    let bitmap = objects(dictionary, &[0, 7, 1023, 1024, 2050]);
    for set in [list, sparse, bitmap] {
        assert_eq!(
            set.binary_oids().collect::<Result<Vec<_>>>().unwrap(),
            expected
        );
    }
}

#[test]
fn binary_memberships_reject_noncanonical_list_oids() {
    for invalid in ["0".repeat(39), "g".repeat(40), "A".repeat(40)] {
        let set: GitVisibilityObjects = vec![invalid].into();
        assert!(matches!(
            set.binary_oids().next().unwrap(),
            Err(crate::error::MetadataError::CorruptObject { .. })
        ));
    }
}

#[test]
fn union_keeps_shared_dictionary_gaps_and_sparse_boundaries_exact() {
    let dictionary = dictionary(3500);
    let first = objects(dictionary.clone(), &[0, 1024, 3499]);
    let second =
        GitVisibilityObjects::from_shared_ordinals(dictionary.clone(), vec![1023, 2048]).unwrap();
    let union = GitVisibilityObjects::union([&first, &second, &first]).unwrap();
    let expected = [0, 1023, 1024, 2048, 3499].map(|index| format!("{index:040x}"));
    assert_eq!(union, expected);
    assert!(!union.contains(&format!("{:040x}", 1)));
    assert!(Arc::ptr_eq(union.shared_dictionary().unwrap(), &dictionary));
    assert_eq!(
        serde_json::to_vec(&union).unwrap(),
        serde_json::to_vec(&expected).unwrap()
    );
    assert_eq!(first, [0, 1024, 3499].map(|index| format!("{index:040x}")));
}

#[test]
fn union_handles_distinct_dictionaries_lists_empty_sets_and_invalid_inputs() {
    let first = objects(dictionary(3500), &[1024, 3499]);
    let second = objects(dictionary(16), &[5]);
    let list: GitVisibilityObjects = vec![format!("{:040x}", 5), format!("{:040x}", 7)].into();
    let empty: GitVisibilityObjects = Vec::new().into();
    assert_eq!(
        GitVisibilityObjects::union([&first, &second, &list, &empty]).unwrap(),
        [5, 7, 1024, 3499].map(|index| format!("{index:040x}"))
    );
    assert!(GitVisibilityObjects::union([&empty]).unwrap().is_empty());
    let invalid: GitVisibilityObjects = vec!["invalid".to_owned()].into();
    assert!(GitVisibilityObjects::union([&invalid]).is_err());
}

#[test]
fn memberships_preserve_dictionary_gaps_chunk_boundaries_and_json() {
    let dictionary = dictionary(2051);
    let set = objects(dictionary.clone(), &[0, 7, 8, 1023, 1024, 2048, 2050]);
    let expected = [0, 7, 8, 1023, 1024, 2048, 2050].map(|index| format!("{index:040x}"));
    assert_eq!(set, expected);
    assert_eq!(set.len(), expected.len());
    for position in 0..2053 {
        let oid = format!("{position:040x}");
        assert_eq!(set.binary_search(&oid), expected.binary_search(&oid));
        assert_eq!(set.contains(&oid), expected.contains(&oid));
    }
    let json = serde_json::to_vec(&set).unwrap();
    assert_eq!(json, serde_json::to_vec(&expected).unwrap());
    let decoded: GitVisibilityObjects = serde_json::from_slice(&json).unwrap();
    decoded.validate("test").unwrap();
    assert_eq!(set, decoded);
    assert!(set.is_disjoint(&objects(dictionary.clone(), &[1, 2, 1025])));
    assert!(!set.is_disjoint(&objects(dictionary, &[2050])));
}

#[test]
fn rejects_noncanonical_dictionary_coverage_and_padding() {
    assert!(GitVisibilityDictionary::new(vec!["f".repeat(40), "0".repeat(40)]).is_err());
    assert!(GitVisibilityDictionary::new(vec!["a".repeat(40); 2]).is_err());
    assert!(GitVisibilityDictionary::new(vec!["invalid".into()]).is_err());
    for count in [1, 7, 8, 9, 1023, 1025] {
        let dictionary = dictionary(count);
        assert!(GitVisibilityObjects::from_shared_chunks(dictionary.clone(), Vec::new()).is_err());
        let mut chunks = vec![[0; VISIBILITY_CHUNK_BYTES]; count.div_ceil(CHUNK_BITS)];
        chunks[count / CHUNK_BITS][count % CHUNK_BITS / 8] = 1 << (count % 8);
        assert!(
            GitVisibilityObjects::from_shared_chunks(
                dictionary,
                chunks.into_iter().map(Arc::new).collect()
            )
            .is_err()
        );
    }
}

#[test]
fn sparse_ordinals_match_bitmap_and_list_without_dictionary_sized_storage() {
    let dictionary = dictionary(2051);
    let positions = vec![0, 7, 8, 1023, 1024, 2048, 2050];
    let sparse =
        GitVisibilityObjects::from_shared_ordinals(dictionary.clone(), positions.clone()).unwrap();
    let bitmap = objects(
        dictionary.clone(),
        &positions
            .iter()
            .map(|position| *position as usize)
            .collect::<Vec<_>>(),
    );
    assert_eq!(sparse, bitmap);
    assert_eq!(sparse.iter().len(), positions.len());
    assert!(sparse.shared_parts().is_none());
    assert_eq!(sparse.sharing_identity(), sparse.clone().sharing_identity());
    for position in 0..2053 {
        let oid = format!("{position:040x}");
        assert_eq!(sparse.binary_search(&oid), bitmap.binary_search(&oid));
        assert_eq!(sparse.contains(&oid), bitmap.contains(&oid));
    }
    for invalid in [vec![2, 1], vec![1, 1], vec![2051]] {
        assert!(GitVisibilityObjects::from_shared_ordinals(dictionary.clone(), invalid).is_err());
    }
}

#[test]
fn empty_and_exact_chunk_dictionaries_have_no_padding_alias() {
    let empty = objects(dictionary(0), &[]);
    assert!(empty.is_empty());
    assert_eq!(empty.iter().next(), None);
    assert_eq!(empty.binary_search(&"0".repeat(40)), Err(0));
    let full = objects(dictionary(1024), &(0..1024).collect::<Vec<_>>());
    assert_eq!(full.len(), 1024);
    assert_eq!(full.iter().count(), 1024);
    assert_eq!(full.binary_search(&"f".repeat(40)), Err(1024));
}

#[test]
fn shared_chunks_are_immutable_and_each_ref_keeps_its_own_memberships() {
    let dictionary = dictionary(10);
    let mut original = Arc::new([0u8; VISIBILITY_CHUNK_BYTES]);
    Arc::get_mut(&mut original).unwrap()[0] = 1;
    let set = GitVisibilityObjects::from_shared_chunks(dictionary.clone(), vec![original.clone()])
        .unwrap();
    Arc::make_mut(&mut original)[0] = 2;
    assert!(set.contains(&format!("{:040x}", 0)));
    assert!(!set.contains(&format!("{:040x}", 1)));
    let other = objects(dictionary, &[1]);
    assert!(set.is_disjoint(&other));
    let mut iter = set.iter();
    assert_eq!(iter.len(), 1);
    assert!(iter.next().is_some());
    assert_eq!(iter.len(), 0);
    assert!(iter.next().is_none());
    assert!(iter.next().is_none());
}

#[test]
fn shared_edits_match_list_edits_and_reject_conflicting_directions() {
    use super::super::{GIT_VISIBILITY_EDIT_VERSION, GitVisibilityEdit};
    let dictionary = dictionary(4);
    let mut shared = GitVisibilityEdit {
        version: GIT_VISIBILITY_EDIT_VERSION,
        old_oid: Some(format!("{:040x}", 0)),
        new_oid: format!("{:040x}", 2),
        replaces: false,
        added: objects(dictionary.clone(), &[2, 3]),
        removed: objects(dictionary.clone(), &[1]),
        borrows: false,
    };
    let list = GitVisibilityEdit::from_delta_objects(
        shared.old_oid.clone(),
        shared.new_oid.clone(),
        vec![format!("{:040x}", 2), format!("{:040x}", 3)],
        vec![format!("{:040x}", 1)],
    );
    let prior = vec![format!("{:040x}", 0), format!("{:040x}", 1)];
    assert_eq!(shared, list);
    assert_eq!(
        shared.apply(Some(&prior)).unwrap(),
        list.apply(Some(&prior)).unwrap()
    );
    shared.removed = objects(dictionary, &[2]);
    assert!(
        shared
            .validate()
            .unwrap_err()
            .to_string()
            .contains("adds and removes")
    );
    let invalid: GitVisibilityObjects = serde_json::from_str(r#"["not-an-oid"]"#).unwrap();
    assert!(invalid.validate("added").is_err());
}

proptest::proptest! {
    #[test]
    fn union_matches_sorted_set_union_for_shared_sparse_and_list_memberships(
        first in proptest::collection::btree_set(0usize..3500, 0..100),
        second in proptest::collection::btree_set(0usize..3500, 0..100),
        third in proptest::collection::btree_set(0usize..3500, 0..100),
    ) {
        let dictionary = dictionary(3500);
        let a = objects(dictionary.clone(), &first.iter().copied().collect::<Vec<_>>());
        let b = GitVisibilityObjects::from_shared_ordinals(dictionary, second.iter().map(|p| *p as u32).collect()).unwrap();
        let c: GitVisibilityObjects = third.iter().map(|p| format!("{p:040x}")).collect::<Vec<_>>().into();
        let expected: GitVisibilityObjects = first.union(&second).map(|p| format!("{p:040x}")).collect::<Vec<_>>().into();
        proptest::prop_assert_eq!(GitVisibilityObjects::union([&a, &b]).unwrap(), expected);
        let expected: GitVisibilityObjects = first.iter().chain(&second).chain(&third).copied().collect::<std::collections::BTreeSet<_>>().into_iter().map(|p| format!("{p:040x}")).collect::<Vec<_>>().into();
        proptest::prop_assert_eq!(GitVisibilityObjects::union([&a, &b, &c]).unwrap(), expected);
    }

    #[test]
    fn shared_membership_matches_a_sorted_oid_list(positions in proptest::collection::btree_set(0usize..3500, 0..500)) {
        let set = objects(dictionary(3500), &positions.iter().copied().collect::<Vec<_>>());
        let list: GitVisibilityObjects = positions.iter().map(|position| format!("{position:040x}")).collect::<Vec<_>>().into();
        proptest::prop_assert_eq!(&set, &list);
        proptest::prop_assert_eq!(serde_json::to_vec(&set).unwrap(),serde_json::to_vec(&list).unwrap());
    }
}
