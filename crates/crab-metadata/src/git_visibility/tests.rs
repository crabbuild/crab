use proptest::prelude::*;

use super::*;

proptest! {
    #[test]
    fn sparse_additions_match_sorted_set_union(
        original in prop::collection::btree_set(0_u32..512, 0..128),
        additions in prop::collection::btree_set(0_u32..512, 0..128),
    ) {
        let expected = original.union(&additions).copied().collect::<Vec<_>>();
        let mut closure = GitVisibilityClosure::Sparse(original.into_iter().collect());
        closure.add_positions(&additions.into_iter().collect::<Vec<_>>(), 512)
            .expect("sorted admitted additions");
        prop_assert_eq!(closure.positions(), expected);
    }

    #[test]
    fn bitmap_queries_match_sorted_closure_sets(
        closures in prop::collection::vec(prop::collection::vec(0_u8..64, 0..64), 1..8),
        selected in prop::collection::vec(0_usize..16, 0..16),
        query in 0_u8..64,
    ) {
        let refs = closures
            .iter()
            .enumerate()
            .map(|(index, objects)| {
                (
                    format!("refs/heads/{index}"),
                    objects.iter().map(|object| format!("{object:040x}")).collect(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let index = GitVisibilityIndex::new(
            4,
            "a".repeat(64),
            "b".repeat(64),
            refs,
        )
        .expect("generated visibility index is valid");
        let selected = selected
            .into_iter()
            .map(|value| format!("refs/heads/{}", value % closures.len()))
            .collect::<BTreeSet<_>>();
        let expected = selected
            .iter()
            .filter_map(|name| name.rsplit('/').next())
            .filter_map(|index| index.parse::<usize>().ok())
            .flat_map(|index| closures[index].iter().copied())
            .collect::<BTreeSet<_>>();
        let selected_names = selected.iter().map(String::as_str).collect::<Vec<_>>();
        let actual = index
            .objects_for_refs(selected_names.iter().copied())
            .into_iter()
            .map(|oid| oid[19])
            .collect::<BTreeSet<_>>();
        let query_oid = decode_oid(&format!("{query:040x}"))
            .expect("generated OID is valid");

        prop_assert_eq!(actual, expected.clone());
        prop_assert_eq!(
            index.object_count_for_refs(selected_names.iter().copied()),
            expected.len(),
        );
        prop_assert_eq!(
            index.contains_for_refs(selected_names.iter().copied(), &query_oid),
            expected.contains(&query),
        );
        prop_assert_eq!(
            index.membership_count(),
            closures
                .iter()
                .map(|closure| closure.iter().collect::<BTreeSet<_>>().len() as u64)
                .sum::<u64>(),
        );
    }

    #[test]
    fn visibility_edits_match_set_difference(
        old_tail in prop::collection::vec(2_u8..64, 0..64),
        new_tail in prop::collection::vec(2_u8..64, 0..64),
    ) {
        let old = old_tail
            .into_iter()
            .chain([0])
            .map(|object| format!("{object:040x}"))
            .collect::<BTreeSet<_>>();
        let new = new_tail
            .into_iter()
            .chain([1])
            .map(|object| format!("{object:040x}"))
            .collect::<BTreeSet<_>>();
        let edit = GitVisibilityEdit::delta(
            Some(format!("{:040x}", 0)),
            format!("{:040x}", 1),
            &old,
            &new,
        );

        prop_assert_eq!(
            edit.apply(Some(&old.into_iter().collect::<Vec<_>>()))
                .expect("generated edit is valid"),
            new.into_iter().collect::<Vec<_>>(),
        );
    }

    #[test]
    fn objects_admitted_together_leave_the_same_proof(
        steps in prop::collection::vec(
            (0_usize..3, prop::collection::vec(0_u32..600, 0..40), any::<bool>()),
            1..24,
        ),
    ) {
        let oid = |value: u32| format!("{value:040x}");
        let refs = ["refs/heads/a", "refs/heads/b", "refs/heads/c"];
        let mut tips = [1000, 1001, 1002].map(|tip| (oid(tip), BTreeSet::from([oid(tip)])));
        let closures = refs.iter().zip(&tips).map(|(name, (_, objects))| {
            ((*name).to_owned(), objects.iter().cloned().collect())
        });
        let index = GitVisibilityIndex::new(
            4,
            "a".repeat(64),
            "b".repeat(64),
            closures.collect(),
        )
        .expect("valid visibility index");
        let edits = (2000..).zip(steps).map(|(tip, (at, objects, rewrites))| {
            let (old_oid, old) = tips[at].clone();
            let mut new = if rewrites { BTreeSet::new() } else { old.clone() };
            new.extend(objects.into_iter().chain([tip]).map(oid));
            tips[at] = (oid(tip), new.clone());
            let edit = GitVisibilityEdit::delta(Some(old_oid), oid(tip), &old, &new);
            (refs[at].to_owned(), edit)
        });
        let edits = edits.collect::<Vec<_>>();
        let mut admitted = index.clone();
        admitted
            .admit_objects(edits.iter().map(|(_, edit)| edit))
            .expect("bounded dictionary");
        let [one_by_one, together] = [index, admitted].map(|mut index| {
            for (name, edit) in &edits {
                index.apply_ref_edit(name.clone(), edit).expect("generated edit is valid");
            }
            let parts = index.ordinal_parts().expect("valid visibility index");
            (parts.objects, parts.refs, parts.transitions, parts.incremental_history)
        });
        prop_assert_eq!(one_by_one, together);
    }
}

#[test]
fn normalizes_and_authorizes_ref_closure() {
    let index = GitVisibilityIndex::new(
        4,
        "a".repeat(64),
        "c".repeat(64),
        BTreeMap::from([(
            "refs/heads/main".to_owned(),
            vec!["b".repeat(40), "a".repeat(40), "b".repeat(40)],
        )]),
    )
    .expect("valid visibility index");

    assert!(index.validate().is_ok());
    assert!(index.contains_hex_in_ref("refs/heads/main", &"a".repeat(40)));
    assert!(index.contains_hex_in_any_ref(&"a".repeat(40)));
    assert!(!index.contains_hex_in_any_ref(&"c".repeat(40)));
    assert_eq!(index.objects_for_refs(["refs/heads/main"]).len(), 2);
    assert_eq!(
        index.object_count_for_refs(["refs/heads/main", "refs/heads/main"]),
        2
    );
}

#[test]
fn ordinal_export_round_trips_thousand_ref_shared_history() {
    let object = |value: u32| format!("{value:040x}");
    let common = 32_000;
    let private = 30;
    let count = 1000;
    let mut index = GitVisibilityIndex::new(
        4,
        "a".repeat(64),
        "c".repeat(64),
        BTreeMap::from([
            (
                "refs/heads/main".to_owned(),
                (0..common).map(object).collect(),
            ),
            (
                "refs/heads/retained".to_owned(),
                (common..common + count * private).map(object).collect(),
            ),
        ]),
    )
    .unwrap();
    index.remove_ref("refs/heads/retained");
    let base = index.refs["refs/heads/main"].clone();
    for actor in 0..count {
        let mut closure = base.clone();
        let added = (0..private)
            .map(|offset| {
                let oid = decode_oid(&object(common + actor * private + offset)).unwrap();
                index.positions[&oid]
            })
            .collect::<Vec<_>>();
        closure.add_positions(&added, index.objects.len()).unwrap();
        index
            .refs
            .insert(format!("refs/heads/actor-{actor:04}"), closure);
    }
    let parts = index.ordinal_parts().unwrap();
    let restored = GitVisibilityIndex::from_ordinal_parts(
        index.generation,
        index.pack_index_hash.clone(),
        index.git_validation_digest.clone(),
        parts.objects,
        parts.refs,
        parts.transitions,
        parts.incremental_history,
    )
    .unwrap();
    assert_eq!(restored, index);
}

#[test]
fn ordinal_parts_canonicalize_unsorted_dictionary_and_remap_closures() {
    let objects = vec![
        decode_oid(&"b".repeat(40)).expect("valid object"),
        decode_oid(&"a".repeat(40)).expect("valid object"),
        decode_oid(&"c".repeat(40)).expect("valid object"),
    ];
    let refs = BTreeMap::from([(
        "refs/heads/main".to_owned(),
        GitVisibilityClosure::from_positions(vec![0, 1, 2], objects.len()).expect("valid closure"),
    )]);
    let transitions = BTreeMap::from([(
        "refs/heads/main".to_owned(),
        vec![GitVisibilityTransition {
            from_oid: objects[0],
            to_oid: objects[2],
            objects: GitVisibilityClosure::from_positions(vec![1], objects.len())
                .expect("valid closure"),
        }],
    )]);
    let index = GitVisibilityIndex::from_parts(
        GIT_VISIBILITY_INDEX_VERSION,
        4,
        "a".repeat(64),
        "c".repeat(64),
        objects,
        refs,
        transitions,
    )
    .expect("unsorted in-memory dictionary is valid");

    let parts = index
        .ordinal_parts()
        .expect("ordinal projection canonicalizes the dictionary");
    assert_eq!(
        parts.objects,
        vec![
            decode_oid(&"a".repeat(40)).expect("valid object"),
            decode_oid(&"b".repeat(40)).expect("valid object"),
            decode_oid(&"c".repeat(40)).expect("valid object"),
        ]
    );
    assert_eq!(parts.remap, vec![1, 0, 2]);
    assert_eq!(parts.refs["refs/heads/main"].positions(), vec![0, 1, 2]);
    let transition = &parts.transitions["refs/heads/main"][0];
    assert_eq!(transition.from_ordinal, 1);
    assert_eq!(transition.to_ordinal, 2);
    assert_eq!(transition.objects, vec![0]);
    assert!(parts.incremental_history.is_empty());
}

#[test]
fn authorization_digest_tracks_object_union_without_ref_names() {
    let index = GitVisibilityIndex::new(
        4,
        "a".repeat(64),
        "c".repeat(64),
        BTreeMap::from([
            ("refs/heads/main".to_owned(), vec!["1".repeat(40)]),
            ("refs/heads/alias".to_owned(), vec!["1".repeat(40)]),
            ("refs/heads/private".to_owned(), vec!["2".repeat(40)]),
        ]),
    )
    .expect("valid visibility index");

    assert_eq!(
        index.authorization_digest_for_refs(["refs/heads/main"]),
        index.authorization_digest_for_refs(["refs/heads/alias"])
    );
    assert_ne!(
        index.authorization_digest_for_refs(["refs/heads/main"]),
        index.authorization_digest_for_refs(["refs/heads/main", "refs/heads/private"])
    );
}

#[test]
fn rejects_stale_or_malformed_proof() {
    let index = GitVisibilityIndex::new(
        4,
        "a".repeat(64),
        "c".repeat(64),
        BTreeMap::from([("refs/heads/main".to_owned(), vec!["A".repeat(40)])]),
    );
    assert!(index.is_err());
}

#[test]
fn rejects_proofs_with_too_many_refs_before_authorization() {
    let refs = (0..=MAX_GIT_VISIBILITY_REFS)
        .map(|index| (format!("refs/heads/{index}"), Vec::new()))
        .collect();
    assert!(GitVisibilityIndex::new(4, "a".repeat(64), "c".repeat(64), refs).is_err());
}

#[test]
fn initial_shared_capture_binds_identity_after_structural_admission() {
    use std::sync::Arc;
    let dictionary =
        GitVisibilityDictionary::new(vec![format!("{:040x}", 1), format!("{:040x}", 2)]).unwrap();
    let mut bits = [0; VISIBILITY_CHUNK_BYTES];
    bits[0] = 3;
    let added = GitVisibilityObjects::from_shared_chunks(dictionary, vec![Arc::new(bits)]).unwrap();
    let edits = BTreeMap::from([(
        "refs/heads/main".to_owned(),
        GitVisibilityEdit {
            version: GIT_VISIBILITY_EDIT_VERSION,
            old_oid: None,
            new_oid: format!("{:040x}", 2),
            replaces: false,
            added,
            removed: Default::default(),
            borrows: false,
        },
    )]);
    let mut index = GitVisibilityIndex::new(0, "", "0".repeat(64), BTreeMap::new()).unwrap();
    assert!(index.apply_initial_shared_ref_edits(&edits).unwrap());
    assert!(
        index.validate().is_err(),
        "capture identity must remain unbound until completion"
    );
    index
        .bind_identity(1, &"1".repeat(64), &"2".repeat(64))
        .unwrap();
    index.validate().unwrap();
    assert!(index.contains_hex_in_ref("refs/heads/main", &format!("{:040x}", 1)));
    assert!(!index.contains_hex_in_ref("refs/heads/main", &format!("{:040x}", 3)));
}

#[test]
fn initial_shared_refs_preserve_exact_membership_and_reject_uncovered_retention() {
    use std::sync::Arc;
    let dictionary =
        GitVisibilityDictionary::new((1..=1025).map(|value| format!("{value:040x}")).collect())
            .unwrap();
    let first = GitVisibilityObjects::from_shared_chunks(
        dictionary.clone(),
        vec![
            Arc::new([255; VISIBILITY_CHUNK_BYTES]),
            Arc::new([0; VISIBILITY_CHUNK_BYTES]),
        ],
    )
    .unwrap();
    let last = GitVisibilityObjects::from_shared_ordinals(dictionary.clone(), vec![1024]).unwrap();
    let mut edits = BTreeMap::from([(
        "refs/heads/main".to_owned(),
        GitVisibilityEdit {
            version: GIT_VISIBILITY_EDIT_VERSION,
            old_oid: None,
            new_oid: format!("{:040x}", 1),
            replaces: false,
            added: first,
            removed: Default::default(),
            borrows: false,
        },
    )]);
    let empty =
        GitVisibilityIndex::new(1, "1".repeat(64), "2".repeat(64), BTreeMap::new()).unwrap();
    let mut actual = empty.clone();
    assert!(!actual.apply_initial_shared_ref_edits(&edits).unwrap());
    assert_eq!(actual, empty);
    edits.insert(
        "refs/heads/sparse".to_owned(),
        GitVisibilityEdit {
            version: GIT_VISIBILITY_EDIT_VERSION,
            old_oid: None,
            new_oid: format!("{:040x}", 1025),
            replaces: true,
            added: last,
            removed: Default::default(),
            borrows: false,
        },
    );
    let mut expected = empty.clone();
    for (name, edit) in &edits {
        expected.apply_ref_edit(name.clone(), edit).unwrap();
    }
    assert!(actual.apply_initial_shared_ref_edits(&edits).unwrap());
    assert_eq!(actual, expected);
    assert!(!actual.contains_hex_in_ref("refs/heads/main", &format!("{:040x}", 1025)));
    assert!(!actual.apply_initial_shared_ref_edits(&edits).unwrap());
    edits.get_mut("refs/heads/main").unwrap().new_oid = format!("{:040x}", 1025);
    let mut rejected = empty.clone();
    assert!(rejected.apply_initial_shared_ref_edits(&edits).is_err());
    assert_eq!(rejected, empty);
}

#[test]
fn applied_dense_ref_closures_use_bounded_bitmaps() {
    let mut index =
        GitVisibilityIndex::new(0, "1".repeat(64), "2".repeat(64), BTreeMap::new()).unwrap();
    let objects = (1..=4096)
        .map(|value| format!("{value:040x}"))
        .collect::<Vec<_>>();
    let edit = GitVisibilityEdit::from_delta_objects(None, objects[0].clone(), objects, Vec::new());
    for ref_index in 0..64 {
        let name = format!("refs/heads/dense-{ref_index}");
        index.apply_ref_edit(name.clone(), &edit).unwrap();
        assert!(
            matches!(&index.refs[&name], GitVisibilityClosure::Bitmap(bits) if bits.len() == 512)
        );
        assert!(index.contains_hex_in_ref(&name, &format!("{:040x}", 4096)));
        assert!(!index.contains_hex_in_ref(&name, &format!("{:040x}", 4097)));
    }
    index.validate().unwrap();
}

#[test]
fn sparse_visibility_appends_and_overlapping_additions_keep_exact_membership() {
    let mut closure = GitVisibilityClosure::Sparse(vec![1, 3, 5]);
    closure
        .add_positions(&[7, 9], 16)
        .expect("append sorted new ordinals");
    closure
        .add_positions(&[3, 6, 9, 10], 16)
        .expect("merge existing and new ordinals");
    closure
        .add_positions(&[], 16)
        .expect("empty additions preserve membership");
    assert_eq!(closure.positions(), vec![1, 3, 5, 6, 7, 9, 10]);
    assert_eq!(
        closure.validate(16).expect("canonical sparse membership"),
        7
    );
}

#[test]
fn shared_ref_history_uses_unique_dictionary_limit() {
    let objects = (0..101)
        .map(|value| {
            let mut oid = [0; 20];
            oid[..4].copy_from_slice(&(value as u32).to_be_bytes());
            oid
        })
        .collect::<Vec<_>>();
    let closure =
        GitVisibilityClosure::from_positions((0..objects.len() as u32).collect(), objects.len())
            .expect("shared closure is valid");
    let refs: BTreeMap<String, GitVisibilityClosure> = (0..MAX_GIT_VISIBILITY_REFS)
        .map(|index| (format!("refs/heads/{index}"), closure.clone()))
        .collect();
    #[cfg(feature = "remote-index")]
    let catalog_refs = refs.clone();

    let index = GitVisibilityIndex::from_parts(
        GIT_VISIBILITY_INDEX_VERSION,
        4,
        "a".repeat(64),
        "c".repeat(64),
        objects,
        refs,
        BTreeMap::new(),
    )
    .expect("shared ref history fits the unique dictionary limit");

    assert_eq!(
        index.membership_count(),
        101 * MAX_GIT_VISIBILITY_REFS as u64
    );

    #[cfg(feature = "remote-index")]
    let catalog = GitCatalogVisibilityIndex::from_parts(
        4,
        "a".repeat(64),
        "c".repeat(64),
        "d".repeat(64),
        101,
        catalog_refs,
        BTreeMap::new(),
        BTreeMap::new(),
    )
    .expect("shared catalog history fits the unique dictionary limit");
    #[cfg(feature = "remote-index")]
    assert_eq!(
        catalog.membership_count(),
        101 * MAX_GIT_VISIBILITY_REFS as u64
    );
}

#[test]
fn manifest_match_requires_ref_and_peeled_tip_coverage() {
    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.generation = 4;
    manifest.pack_index_hash = "a".repeat(64);
    manifest
        .refs
        .insert("refs/tags/release".to_owned(), "1".repeat(40));
    manifest
        .peeled_refs
        .insert("refs/tags/release".to_owned(), "2".repeat(40));
    manifest.seal_git_validation();
    let index = GitVisibilityIndex::new(
        manifest.generation,
        &manifest.pack_index_hash,
        &manifest.git_validation_digest,
        BTreeMap::from([(
            "refs/tags/release".to_owned(),
            vec!["1".repeat(40), "2".repeat(40)],
        )]),
    )
    .expect("valid visibility index");

    assert!(index.matches_manifest(&manifest));
    let missing_peeled = GitVisibilityIndex::new(
        manifest.generation,
        &manifest.pack_index_hash,
        &manifest.git_validation_digest,
        BTreeMap::from([("refs/tags/release".to_owned(), vec!["1".repeat(40)])]),
    )
    .expect("valid incomplete proof");
    assert!(!missing_peeled.matches_manifest(&manifest));
}

#[test]
fn ref_edit_delta_reconstructs_exact_new_closure() {
    let old = BTreeSet::from(["a".repeat(40), "b".repeat(40)]);
    let new = BTreeSet::from(["b".repeat(40), "c".repeat(40)]);
    let edit = GitVisibilityEdit::delta(Some("a".repeat(40)), "c".repeat(40), &old, &new);

    assert_eq!(
        edit.apply(Some(&old.into_iter().collect::<Vec<_>>()))
            .unwrap(),
        new.into_iter().collect::<Vec<_>>()
    );
}

#[test]
fn new_ref_delta_can_reuse_an_existing_base_closure() {
    let base_oid = "a".repeat(40);
    let new_oid = "c".repeat(40);
    let mut index = GitVisibilityIndex::new(
        4,
        "b".repeat(64),
        "d".repeat(64),
        BTreeMap::from([(
            "refs/heads/main".to_owned(),
            vec![base_oid.clone(), "b".repeat(40)],
        )]),
    )
    .expect("valid base visibility index");
    let edit = GitVisibilityEdit {
        borrows: true,
        ..GitVisibilityEdit::from_delta_objects(
            Some(base_oid.clone()),
            new_oid.clone(),
            vec![new_oid.clone()],
            Vec::new(),
        )
    };

    index
        .keep_bases(
            BTreeSet::from([decode_oid(&base_oid).unwrap()]),
            &BTreeMap::from([("refs/heads/main".to_owned(), base_oid)]),
        )
        .unwrap();
    index
        .apply_borrowed_ref_edit("refs/heads/feature".to_owned(), &edit)
        .expect("base closure delta applies");

    assert_eq!(
        index
            .objects_for_ref("refs/heads/feature")
            .expect("feature closure"),
        vec!["a".repeat(40), "b".repeat(40), "c".repeat(40)]
    );
}

#[test]
fn evidence_extends_its_own_ref_or_says_that_it_borrows() {
    let own = "1".repeat(40);
    let edit = |base: Option<&str>, borrows| GitVisibilityEdit {
        borrows,
        ..GitVisibilityEdit::from_delta_objects(
            base.map(str::to_owned),
            "3".repeat(40),
            vec!["3".repeat(40)],
            Vec::new(),
        )
    };
    let other = "2".repeat(40);
    for (expected, base, borrows, extends) in [
        (None, None, false, true),
        (None, Some(&*other), true, true),
        (None, Some(&*other), false, false),
        (Some(&*own), Some(&*own), false, true),
        (Some(&*own), Some(&*own), true, false),
        (Some(&*own), Some(&*other), true, true),
        (Some(&*own), Some(&*other), false, false),
        (Some(&*own), None, false, false),
    ] {
        let edit = edit(base, borrows);
        assert_eq!(edit.extends(expected), extends, "{expected:?} {edit:?}");
        assert!(edit.validate().is_ok());
    }
    let complete = GitVisibilityEdit::from_replacement_objects(Some(other), own.clone(), vec![own]);
    for refused in [
        edit(None, true),
        GitVisibilityEdit {
            borrows: true,
            ..complete
        },
    ] {
        assert!(refused.validate().is_err(), "{refused:?}");
    }
}

#[test]
fn ref_edit_normalizes_exact_delta_objects() {
    let edit = GitVisibilityEdit::from_delta_objects(
        Some("1".repeat(40)),
        "2".repeat(40),
        vec!["4".repeat(40), "3".repeat(40), "4".repeat(40)],
        vec!["1".repeat(40), "1".repeat(40)],
    );

    assert_eq!(edit.added, ["3".repeat(40), "4".repeat(40)]);
    assert_eq!(edit.removed, ["1".repeat(40)]);
    assert!(edit.validate().is_ok());
}

#[test]
fn checkpoint_skips_reintroduced_objects_only_from_the_same_ref() {
    let name = "refs/heads/main";
    let oid = |n: u32| format!("{n:040x}");
    let mut index = GitVisibilityIndex::new(
        4,
        "a".repeat(64),
        "b".repeat(64),
        BTreeMap::from([
            (name.to_owned(), vec![oid(1), oid(2)]),
            ("refs/heads/side".to_owned(), vec![oid(3)]),
        ]),
    )
    .unwrap();
    // The pack repeats a blob from main and introduces a blob known only
    // on side. A client at the previous main tip still needs the latter.
    for (old, new) in [(1, 4), (4, 5)] {
        let edit = GitVisibilityEdit::from_delta_objects(
            Some(oid(old)),
            oid(new),
            vec![oid(2), oid(3), oid(new)],
            Vec::new(),
        );
        index.apply_ref_edit(name.to_owned(), &edit).unwrap();
    }
    let history = index.recent_checkpoint_history();
    assert_eq!(history[name][0].objects, [oid(3), oid(4)]);
    assert_eq!(history[name][1].objects, [oid(5)]);
    let binary = |n| decode_oid(&oid(n)).unwrap();
    assert_eq!(
        index.incremental_objects(name, &binary(5), &[binary(1)]),
        Some(vec![binary(3), binary(4), binary(5)])
    );
    assert!(index.contains_in_ref(name, &binary(2)));
}

#[test]
fn fast_forward_transitions_compose_and_rewrites_invalidate_them() {
    let mut index = GitVisibilityIndex::new(
        4,
        "a".repeat(64),
        "b".repeat(64),
        BTreeMap::from([(
            "refs/heads/main".to_owned(),
            vec!["1".repeat(40), "2".repeat(40)],
        )]),
    )
    .expect("valid visibility index");
    let first = GitVisibilityEdit::delta(
        Some("1".repeat(40)),
        "3".repeat(40),
        &BTreeSet::from(["1".repeat(40), "2".repeat(40)]),
        &BTreeSet::from([
            "1".repeat(40),
            "2".repeat(40),
            "3".repeat(40),
            "4".repeat(40),
        ]),
    );
    index
        .apply_ref_edit("refs/heads/main".to_owned(), &first)
        .expect("first fast-forward");
    let second = GitVisibilityEdit::delta(
        Some("3".repeat(40)),
        "5".repeat(40),
        &BTreeSet::from([
            "1".repeat(40),
            "2".repeat(40),
            "3".repeat(40),
            "4".repeat(40),
        ]),
        &BTreeSet::from([
            "1".repeat(40),
            "2".repeat(40),
            "3".repeat(40),
            "4".repeat(40),
            "5".repeat(40),
        ]),
    );
    index
        .apply_ref_edit("refs/heads/main".to_owned(), &second)
        .expect("second fast-forward");
    let first_tip = decode_oid(&"1".repeat(40)).expect("valid OID");
    let second_tip = decode_oid(&"3".repeat(40)).expect("valid OID");
    let current_tip = decode_oid(&"5".repeat(40)).expect("valid OID");

    assert_eq!(
        index.incremental_objects("refs/heads/main", &current_tip, &[first_tip]),
        Some(vec![
            decode_oid(&"3".repeat(40)).expect("valid OID"),
            decode_oid(&"4".repeat(40)).expect("valid OID"),
            current_tip,
        ])
    );
    assert_eq!(
        index.incremental_objects("refs/heads/main", &current_tip, &[second_tip]),
        Some(vec![current_tip])
    );

    let rewrite = GitVisibilityEdit::replacement(
        Some("5".repeat(40)),
        "6".repeat(40),
        &BTreeSet::from(["6".repeat(40)]),
    );
    index
        .apply_ref_edit("refs/heads/main".to_owned(), &rewrite)
        .expect("replacement update");
    let rewritten_tip = decode_oid(&"6".repeat(40)).expect("valid OID");

    assert_eq!(
        index.incremental_objects("refs/heads/main", &rewritten_tip, &[first_tip]),
        None
    );
}

#[test]
fn long_fast_forward_history_keeps_exact_incremental_closures() {
    let oid = |value: usize| format!("{value:040x}");
    let mut index = GitVisibilityIndex::new(
        4,
        "a".repeat(64),
        "b".repeat(64),
        BTreeMap::from([("refs/heads/main".to_owned(), vec![oid(0)])]),
    )
    .expect("valid visibility index");
    let mut prior = BTreeSet::from([oid(0)]);

    for value in 1..=100 {
        let new_oid = oid(value);
        let mut next = prior.clone();
        next.insert(new_oid.clone());
        let edit = GitVisibilityEdit::delta(Some(oid(value - 1)), new_oid, &prior, &next);
        index
            .apply_ref_edit("refs/heads/main".to_owned(), &edit)
            .expect("fast-forward visibility edit");
        prior = next;
    }

    let tip = decode_oid(&oid(100)).expect("valid tip OID");
    let from_start = decode_oid(&oid(0)).expect("valid base OID");
    let from_checkpoint = decode_oid(&oid(10)).expect("valid checkpoint OID");
    let expected = (1..=100)
        .map(|value| decode_oid(&oid(value)).expect("valid expected OID"))
        .collect::<Vec<_>>();
    let expected_after_checkpoint = (11..=100)
        .map(|value| decode_oid(&oid(value)).expect("valid expected OID"))
        .collect::<Vec<_>>();

    assert_eq!(
        index.incremental_objects("refs/heads/main", &tip, &[from_start]),
        Some(expected)
    );
    assert_eq!(
        index.incremental_objects("refs/heads/main", &tip, &[from_checkpoint]),
        Some(expected_after_checkpoint)
    );
    index
        .validate()
        .expect("long visibility history remains valid");
}

#[test]
fn checkpoint_history_retains_one_fetch_interval() {
    let oid = |value: usize| format!("{value:040x}");
    let mut index = GitVisibilityIndex::new(
        4,
        "a".repeat(64),
        "b".repeat(64),
        BTreeMap::from([("refs/heads/main".to_owned(), vec![oid(0)])]),
    )
    .expect("valid initial visibility index");
    let mut prior = BTreeSet::from([oid(0)]);

    for value in 1..=520 {
        let new_oid = oid(value);
        let mut next = prior.clone();
        next.insert(new_oid.clone());
        let edit = GitVisibilityEdit::delta(Some(oid(value - 1)), new_oid, &prior, &next);
        index
            .apply_ref_edit("refs/heads/main".to_owned(), &edit)
            .expect("fast-forward visibility edit");
        prior = next;
    }

    let mut histories = index.recent_checkpoint_history();
    let history = histories
        .remove("refs/heads/main")
        .expect("main checkpoint history");
    assert_eq!(history.len(), MAX_CHECKPOINT_FOOTER_TRANSITIONS_PER_REF);
    assert_eq!(
        history.first().map(|entry| entry.from_oid.as_str()),
        Some("0000000000000000000000000000000000000008")
    );
    assert_eq!(
        history.last().map(|entry| entry.to_oid.as_str()),
        Some("0000000000000000000000000000000000000208")
    );
}

/// Refs that hold the objects from 1 to their tip.
fn numbered_refs(tips: &[(&str, u32)]) -> GitVisibilityIndex {
    let objects = |tip| (1..=tip).map(|number| format!("{number:040x}")).collect();
    let refs = tips
        .iter()
        .map(|(name, tip)| ((*name).to_owned(), objects(*tip)));
    GitVisibilityIndex::new(4, "a".repeat(64), "b".repeat(64), refs.collect()).unwrap()
}

fn numbered(number: u32) -> GitVisibilityOid {
    decode_oid(&format!("{number:040x}")).unwrap()
}

fn numbered_step(from: u32, to: u32, added: &[u32]) -> GitVisibilityStep {
    GitVisibilityStep {
        from: numbered(from),
        to: numbered(to),
        added: added.iter().copied().map(numbered).collect(),
    }
}

#[test]
fn earlier_steps_tell_what_older_tips_lack() {
    let name = "refs/heads/main";
    let mut index = numbered_refs(&[(name, 6)]);
    // The dictionary appends the objects of this push, whatever their order.
    let hex = |number: u32| format!("{number:040x}");
    let added = vec![hex(0), hex(9)];
    let push = GitVisibilityEdit::from_delta_objects(Some(hex(6)), hex(9), added, Vec::new());
    index.apply_ref_edit(name.to_owned(), &push).unwrap();
    let steps = [numbered_step(2, 4, &[3, 4]), numbered_step(4, 6, &[5, 6])];
    assert!(index.record_earlier_steps(name, &numbered(9), &steps));
    index.validate().unwrap();
    let since = [2, 4, 6].map(|tip| {
        let have = [numbered(tip)];
        let objects = index.incremental_objects(name, &numbered(9), &have);
        BTreeSet::from_iter(objects.unwrap())
    });
    let expected: [&[u32]; 3] = [&[0, 3, 4, 5, 6, 9], &[0, 5, 6, 9], &[0, 9]];
    let expected = expected.map(|numbers| numbers.iter().copied().map(numbered).collect());
    assert_eq!(since, expected);
}

#[test]
fn earlier_steps_that_do_not_fit_their_ref_change_nothing() {
    let name = "refs/heads/main";
    let index = numbered_refs(&[(name, 6), ("refs/heads/other", 8)]);
    let ends_elsewhere = vec![numbered_step(2, 4, &[3, 4])];
    let has_a_gap = vec![numbered_step(1, 3, &[2, 3]), numbered_step(4, 6, &[5, 6])];
    let adds_what_only_another_ref_has = vec![numbered_step(4, 6, &[5, 6, 8])];
    let adds_an_unknown_object = vec![numbered_step(4, 6, &[5, 6, 9])];
    let starts_outside = vec![numbered_step(8, 6, &[5, 6])];
    let misfits = [
        Vec::new(),
        ends_elsewhere,
        has_a_gap,
        adds_what_only_another_ref_has,
        adds_an_unknown_object,
        starts_outside,
    ];
    let mut changed = index.clone();
    let fits = misfits.map(|steps| changed.record_earlier_steps(name, &numbered(6), &steps));
    assert_eq!((fits, changed), ([false; 6], index));
}

#[test]
fn fast_forward_delta_positions_are_catalog_sorted() {
    let oid = |value: usize| format!("{value:040x}");
    let mut index = GitVisibilityIndex::new(
        4,
        "a".repeat(64),
        "b".repeat(64),
        BTreeMap::from([
            ("refs/heads/main".to_owned(), vec![oid(0)]),
            ("refs/heads/other".to_owned(), vec![oid(2), oid(4)]),
        ]),
    )
    .expect("valid visibility index");
    let old = BTreeSet::from([oid(0)]);
    let new = BTreeSet::from([oid(0), oid(1), oid(2), oid(3)]);
    let edit = GitVisibilityEdit::delta(Some(oid(0)), oid(3), &old, &new);

    index
        .apply_ref_edit("refs/heads/main".to_owned(), &edit)
        .expect("fast-forward visibility edit");

    index
        .validate()
        .expect("catalog-ordered transition positions remain valid");
    let from = decode_oid(&oid(0)).expect("valid base OID");
    let tip = decode_oid(&oid(3)).expect("valid tip OID");
    let mut actual = index
        .incremental_objects("refs/heads/main", &tip, &[from])
        .expect("fast-forward transition");
    actual.sort_unstable();
    let expected = [oid(1), oid(2), oid(3)]
        .into_iter()
        .map(|value| decode_oid(&value).expect("valid expected OID"))
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

#[cfg(feature = "remote-index")]
#[test]
fn catalog_fast_forward_rejects_missing_old_tip() {
    let mut index = GitCatalogVisibilityIndex::from_parts(
        4,
        "a".repeat(64),
        "b".repeat(64),
        "c".repeat(64),
        2,
        BTreeMap::from([(
            "refs/heads/main".to_owned(),
            GitVisibilityClosure::from_positions(vec![0], 2).expect("valid catalog closure"),
        )]),
        BTreeMap::new(),
        BTreeMap::new(),
    )
    .expect("valid catalog visibility index");
    let edit = GitVisibilityEdit::delta(
        Some("1".repeat(40)),
        "2".repeat(40),
        &BTreeSet::from(["1".repeat(40)]),
        &BTreeSet::from(["2".repeat(40)]),
    );

    assert!(
        index
            .apply_ordinal_edit(
                "refs/heads/main".to_owned(),
                &edit,
                None,
                1,
                None,
                vec![1],
                vec![0]
            )
            .is_err()
    );
}

#[cfg(feature = "remote-index")]
#[test]
fn catalog_new_ref_delta_reuses_existing_base_closure() {
    let base_oid = "1".repeat(40);
    let new_oid = "2".repeat(40);
    let mut index = GitCatalogVisibilityIndex::from_parts(
        4,
        "a".repeat(64),
        "b".repeat(64),
        "c".repeat(64),
        2,
        BTreeMap::from([(
            "refs/heads/main".to_owned(),
            GitVisibilityClosure::from_positions(vec![0], 2).expect("valid catalog closure"),
        )]),
        BTreeMap::new(),
        BTreeMap::new(),
    )
    .expect("valid catalog visibility index");
    let edit = GitVisibilityEdit::from_delta_objects(
        Some(base_oid),
        new_oid,
        vec!["2".repeat(40)],
        Vec::new(),
    );

    index
        .apply_ordinal_edit(
            "refs/heads/feature".to_owned(),
            &edit,
            Some(0),
            1,
            Some("refs/heads/main"),
            vec![1],
            Vec::new(),
        )
        .expect("base closure delta applies");

    assert!(index.contains_ordinal_in_ref("refs/heads/feature", 0));
    assert!(index.contains_ordinal_in_ref("refs/heads/feature", 1));
}

#[cfg(feature = "remote-index")]
#[test]
fn catalog_add_rejects_an_existing_ref_closure() {
    let mut index = GitCatalogVisibilityIndex::from_parts(
        4,
        "a".repeat(64),
        "b".repeat(64),
        "c".repeat(64),
        2,
        BTreeMap::from([(
            "refs/heads/main".to_owned(),
            GitVisibilityClosure::from_positions(vec![0], 2).expect("valid catalog closure"),
        )]),
        BTreeMap::new(),
        BTreeMap::new(),
    )
    .expect("valid catalog visibility index");
    let edit =
        GitVisibilityEdit::from_replacement_objects(None, "2".repeat(40), vec!["2".repeat(40)]);

    assert!(
        index
            .apply_ordinal_edit(
                "refs/heads/main".to_owned(),
                &edit,
                None,
                1,
                None,
                vec![1],
                Vec::new(),
            )
            .is_err()
    );
}

#[test]
fn bitmap_growth_reserves_only_the_required_dictionary_bytes() {
    for shared in [true, false] {
        let expected = vec![0x55; 4096];
        let bitmap = Arc::new(expected.clone());
        let captured = shared.then(|| Arc::clone(&bitmap));
        let mut closure = GitVisibilityClosure::Bitmap(bitmap);
        let object_count = expected.len() * 8 + 1;
        let bitmap_len = object_count.div_ceil(8);

        closure.resize_bitmap(bitmap_len);

        let GitVisibilityClosure::Bitmap(grown) = &closure else {
            panic!("bitmap growth changed the closure representation");
        };
        assert_eq!(
            grown.capacity(),
            bitmap_len,
            "dictionary growth retained spare bytes (shared={shared})"
        );
        assert_eq!(&grown[..expected.len()], expected.as_slice());
        assert_eq!(grown[expected.len()], 0);
        let members = u64::try_from(expected.len() * 4).expect("bounded membership count");
        assert_eq!(closure.validate(object_count).unwrap(), members);

        let new_position = u32::try_from(object_count - 1).expect("bounded dictionary");
        assert!(!closure.contains(new_position));
        closure
            .add_positions(&[new_position], object_count)
            .unwrap();
        assert!(closure.contains(new_position));
        assert_eq!(closure.validate(object_count).unwrap(), members + 1);
        if let Some(captured) = captured {
            assert_eq!(captured.as_slice(), expected.as_slice());
        }
    }
}

#[test]
fn unrelated_ref_transition_bitmaps_follow_dictionary_growth() {
    let oid = |value: usize| format!("{value:040x}");
    let mut index = GitVisibilityIndex::new(
        4,
        "a".repeat(64),
        "b".repeat(64),
        BTreeMap::from([
            (
                "refs/heads/main".to_owned(),
                (0..64).map(oid).collect::<Vec<_>>(),
            ),
            (
                "refs/heads/other".to_owned(),
                (100..164).map(oid).collect::<Vec<_>>(),
            ),
        ]),
    )
    .expect("valid visibility index");

    let other_old = (100..164).map(oid).collect::<BTreeSet<_>>();
    let other_new = (100..196).map(oid).collect::<BTreeSet<_>>();
    index
        .apply_ref_edit(
            "refs/heads/other".to_owned(),
            &GitVisibilityEdit::delta(Some(oid(163)), oid(195), &other_old, &other_new),
        )
        .expect("create a dense transition bitmap");

    let main_old = (0..64).map(oid).collect::<BTreeSet<_>>();
    let mut main_new = main_old.clone();
    main_new.insert(oid(196));
    index
        .apply_ref_edit(
            "refs/heads/main".to_owned(),
            &GitVisibilityEdit::delta(Some(oid(63)), oid(196), &main_old, &main_new),
        )
        .expect("grow the shared object dictionary");

    index
        .bind_identity(5, &"c".repeat(64), &"d".repeat(64))
        .expect("all transition bitmaps must match the grown dictionary");
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn stored_long_fast_forward_history_keeps_incremental_fetch_exact() {
    use std::sync::Arc;

    use crab_storage::{Store, StoreLayout};
    use object_store::memory::InMemory;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let oid = |value: usize| format!("{value:040x}");
    let mut index = GitVisibilityIndex::new(
        4,
        "a".repeat(64),
        "b".repeat(64),
        BTreeMap::from([("refs/heads/main".to_owned(), vec![oid(0)])]),
    )
    .expect("valid visibility index");
    let mut prior = BTreeSet::from([oid(0)]);

    for value in 1..=100 {
        let new_oid = oid(value);
        let mut next = prior.clone();
        next.insert(new_oid.clone());
        let edit = GitVisibilityEdit::delta(Some(oid(value - 1)), new_oid, &prior, &next);
        index
            .apply_ref_edit("refs/heads/main".to_owned(), &edit)
            .expect("fast-forward visibility edit");
        prior = next;
    }
    upload_if_absent(&store, &router, &index)
        .await
        .expect("upload visibility history");

    let stored = read_with_format(
        &store,
        &router,
        index.generation,
        &index.pack_index_hash,
        &index.git_validation_digest,
    )
    .await
    .expect("read visibility history");
    assert_eq!(stored.format, GitVisibilityFormat::DigestV1);
    let tip = decode_oid(&oid(100)).expect("valid tip OID");
    let from = decode_oid(&oid(10)).expect("valid checkpoint OID");
    assert_eq!(
        stored
            .index
            .incremental_objects("refs/heads/main", &tip, &[from])
            .map(|mut objects| {
                objects.sort_unstable();
                objects
            }),
        Some(
            (11..=100)
                .map(|value| decode_oid(&oid(value)).expect("valid expected OID"))
                .collect()
        )
    );
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn digest_bound_keys_keep_ref_only_candidates_independent() {
    use std::sync::Arc;

    use crab_storage::{Store, StoreLayout};
    use object_store::memory::InMemory;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let pack_hash = "a".repeat(64);
    let left = GitVisibilityIndex::new(
        7,
        &pack_hash,
        "b".repeat(64),
        BTreeMap::from([("refs/heads/left".to_owned(), vec!["1".repeat(40)])]),
    )
    .expect("valid left visibility index");
    let right = GitVisibilityIndex::new(
        7,
        &pack_hash,
        "c".repeat(64),
        BTreeMap::from([("refs/heads/right".to_owned(), vec!["2".repeat(40)])]),
    )
    .expect("valid right visibility index");

    upload_if_absent(&store, &router, &left).await.unwrap();
    upload_if_absent(&store, &router, &right).await.unwrap();

    let left_read = read(&store, &router, 7, &pack_hash, &left.git_validation_digest)
        .await
        .unwrap();
    let right_read = read(&store, &router, 7, &pack_hash, &right.git_validation_digest)
        .await
        .unwrap();
    assert_eq!(left_read, left);
    assert_eq!(right_read, right);
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn digest_bound_availability_tracks_bounded_immutable_proof_presence() {
    use std::sync::Arc;

    use crab_storage::{Store, StoreLayout};
    use object_store::memory::InMemory;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let index = GitVisibilityIndex::new(
        7,
        "a".repeat(64),
        "b".repeat(64),
        BTreeMap::from([("refs/heads/main".to_owned(), vec!["1".repeat(40)])]),
    )
    .expect("valid visibility index");

    assert!(
        !digest_bound_available(&store, &router, &index.git_validation_digest)
            .await
            .expect("missing proof is unavailable")
    );
    upload_digest_bound_if_absent(&store, &router, &index)
        .await
        .expect("upload proof");
    assert!(
        digest_bound_available(&store, &router, &index.git_validation_digest)
            .await
            .expect("uploaded proof is available")
    );
}

#[cfg(all(feature = "storage", feature = "remote-index"))]
#[tokio::test]
async fn digest_fallback_requires_missing_catalog_dependency() {
    use std::sync::Arc;

    use bytes::Bytes;
    use crab_storage::{Store, StoreLayout};
    use object_store::memory::InMemory;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let index = GitVisibilityIndex::new(
        7,
        "a".repeat(64),
        "b".repeat(64),
        BTreeMap::from([("refs/heads/main".to_owned(), vec!["1".repeat(40)])]),
    )
    .expect("valid visibility index");
    upload_digest_bound_if_absent(&store, &router, &index)
        .await
        .expect("upload independent digest proof");
    let catalog_path = router.git_visibility_catalog_path(&index.git_validation_digest);
    let catalog = serde_json::json!({
        "version": GIT_VISIBILITY_INDEX_VERSION,
        "generation": index.generation,
        "pack_index_hash": index.pack_index_hash,
        "git_validation_digest": index.git_validation_digest,
        "catalog_digest": "f".repeat(64),
        "object_count": 0,
        "refs": {},
        "transitions": {},
        "incremental_history": {},
    });
    store
        .put(
            &catalog_path,
            Bytes::from(serde_json::to_vec(&catalog).expect("encode catalog proof")),
        )
        .await
        .expect("upload proof for retired checkpoint");

    let recovered = read_with_format(
        &store,
        &router,
        index.generation,
        &index.pack_index_hash,
        &index.git_validation_digest,
    )
    .await
    .expect("read independent digest proof");

    assert_eq!(recovered.format, GitVisibilityFormat::DigestV1);
    assert_eq!(recovered.index, index);
    store
        .delete(&catalog_path)
        .await
        .expect("remove retired catalog proof");
    store
        .put(&catalog_path, Bytes::from_static(b"not-json"))
        .await
        .expect("upload corrupt catalog proof");

    let error = read_with_format(
        &store,
        &router,
        index.generation,
        &index.pack_index_hash,
        &index.git_validation_digest,
    )
    .await
    .expect_err("corrupt catalog must fail closed");

    assert!(matches!(
        error,
        crate::error::MetadataError::CorruptObject { .. }
    ));
}

#[cfg(all(feature = "storage", feature = "remote-index"))]
#[tokio::test]
async fn digest_v1_proof_promotes_to_exact_catalog_ordinals() {
    use std::sync::Arc;

    use crab_storage::{Store, StoreLayout};
    use crab_xet::hash::MerkleHash;
    use object_store::memory::InMemory;
    use object_store::path::Path as ObjectPath;

    use crate::git_object_locator::{
        GitLocatorCoverage, GitObjectLocation, GitObjectLocatorEntry, GitObjectLocatorWriter,
        GitPackLocatorRecord,
    };

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let pack_hash = "a".repeat(64);
    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.generation = 7;
    manifest.pack_index_hash.clone_from(&pack_hash);
    manifest
        .refs
        .insert("refs/heads/main".to_owned(), "1".repeat(40));
    manifest.seal_git_validation();
    let digest = manifest.git_validation_digest.clone();
    let index = GitVisibilityIndex::new(
        7,
        &pack_hash,
        &digest,
        BTreeMap::from([(
            "refs/heads/main".to_owned(),
            vec!["1".repeat(40), "2".repeat(40)],
        )]),
    )
    .expect("visibility index");

    upload_if_absent(&store, &router, &index)
        .await
        .expect("upload dictionary proof");
    assert_eq!(
        read_with_format(&store, &router, 7, &pack_hash, &digest)
            .await
            .expect("read dictionary proof")
            .format,
        GitVisibilityFormat::DigestV1
    );

    let pack_index_hash = MerkleHash::from_hex(&pack_hash).expect("pack hash");
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(store.inner()), router.repo_prefix())
        .await
        .expect("open catalog writer");
    let binding = writer
        .bind_packs(&[GitPackLocatorRecord {
            pack_id: MerkleHash::from([3; 32]),
            committed_generation: 7,
            pack_index_hash,
            object_count: 2,
            pack_size: 256,
        }])
        .await
        .expect("bind pack")[0];
    writer
        .write_locations(
            binding,
            &[
                GitObjectLocatorEntry {
                    oid: [0x22; 20],
                    location: GitObjectLocation {
                        pack_offset: 12,
                        entry_len: 64,
                        crc32: 1,
                    },
                    metadata: Default::default(),
                },
                GitObjectLocatorEntry {
                    oid: [0x11; 20],
                    location: GitObjectLocation {
                        pack_offset: 76,
                        entry_len: 64,
                        crc32: 2,
                    },
                    metadata: Default::default(),
                },
            ],
        )
        .await
        .expect("write catalog objects");
    writer
        .set_coverage(GitLocatorCoverage {
            generation: 7,
            pack_index_hash,
        })
        .await
        .expect("publish catalog coverage");
    let catalog_identity = writer.catalog_identity().expect("catalog identity");
    writer.close().await.expect("close catalog writer");

    assert!(
        ensure_catalog_bound(&store, &router, &manifest)
            .await
            .expect("promote catalog proof")
    );
    assert!(
        catalog_bound_available(
            &store,
            &router,
            manifest.generation,
            &manifest.pack_index_hash,
            &manifest.git_validation_digest,
        )
        .await
        .expect("checkpoint marker is available")
    );
    let marker_path = ObjectPath::from(crate::git_object_locator::catalog_checkpoint_marker_path(
        router.repo_prefix(),
        catalog_identity.catalog_digest,
    ));
    store.delete(&marker_path).await.expect("remove marker");
    assert!(
        !catalog_bound_available(
            &store,
            &router,
            manifest.generation,
            &manifest.pack_index_hash,
            &manifest.git_validation_digest,
        )
        .await
        .expect("missing marker is a failed readiness check")
    );
    assert!(
        ensure_catalog_bound(&store, &router, &manifest)
            .await
            .expect("repair missing checkpoint marker")
    );
    assert!(
        catalog_bound_available(
            &store,
            &router,
            manifest.generation,
            &manifest.pack_index_hash,
            &manifest.git_validation_digest,
        )
        .await
        .expect("check catalog proof")
    );
    assert!(
        catalog_bound_available(
            &store,
            &router,
            manifest.generation.saturating_add(1),
            &manifest.pack_index_hash,
            &manifest.git_validation_digest,
        )
        .await
        .is_err()
    );
    let promoted = read_with_format(&store, &router, 7, &pack_hash, &digest)
        .await
        .expect("read catalog proof");
    assert_eq!(promoted.format, GitVisibilityFormat::CatalogV1);
    assert_eq!(
        promoted.index.objects_for_ref("refs/heads/main"),
        index.objects_for_ref("refs/heads/main")
    );
    assert!(promoted.index.matches_manifest(&manifest));

    let lazy = read_catalog_with_format(&store, &router, 7, &pack_hash, &digest)
        .await
        .expect("read lazy catalog proof");
    assert_eq!(lazy.format, GitVisibilityFormat::CatalogV1);
    assert_eq!(lazy.index.object_count, 2);
    assert_eq!(
        lazy.index.catalog_identity().expect("catalog identity"),
        catalog_identity
    );
    assert_eq!(lazy.index.ordinals_for_refs(["refs/heads/main"]), [0, 1]);
    assert!(lazy.index.contains_ordinal_for_refs(["refs/heads/main"], 0));
    assert_eq!(
        lazy.index.object_count_for_refs(["refs/heads/main"]),
        promoted.index.object_count_for_refs(["refs/heads/main"])
    );

    let mut history_index = index.clone();
    let closure = BTreeSet::from(["1".repeat(40), "2".repeat(40)]);
    let edit = GitVisibilityEdit::delta(Some("1".repeat(40)), "2".repeat(40), &closure, &closure);
    history_index
        .apply_ref_edit("refs/heads/main".to_owned(), &edit)
        .expect("append catalog-bound visibility history");
    let mut history_manifest = manifest.clone();
    history_manifest
        .refs
        .insert("refs/heads/main".to_owned(), "2".repeat(40));
    history_manifest.seal_git_validation();
    history_index
        .bind_identity(
            history_manifest.generation,
            &history_manifest.pack_index_hash,
            &history_manifest.git_validation_digest,
        )
        .expect("bind catalog-bound visibility history");
    upload_if_absent(&store, &router, &history_index)
        .await
        .expect("upload catalog-bound visibility history");
    let stored_history = read_with_format(
        &store,
        &router,
        history_manifest.generation,
        &history_manifest.pack_index_hash,
        &history_manifest.git_validation_digest,
    )
    .await
    .expect("read catalog-bound visibility history");
    assert_eq!(stored_history.format, GitVisibilityFormat::CatalogV1);
    let from = decode_oid(&"1".repeat(40)).expect("valid history base OID");
    let to = decode_oid(&"2".repeat(40)).expect("valid history target OID");
    assert_eq!(
        stored_history
            .index
            .incremental_objects("refs/heads/main", &to, &[from]),
        Some(Vec::new())
    );
    let lazy_history = read_catalog_with_format(
        &store,
        &router,
        history_manifest.generation,
        &history_manifest.pack_index_hash,
        &history_manifest.git_validation_digest,
    )
    .await
    .expect("read lazy catalog-bound visibility history");
    assert_eq!(
        lazy_history
            .index
            .incremental_ordinals("refs/heads/main", 0, &[1]),
        Some(Vec::new())
    );
}

#[cfg(all(feature = "storage", feature = "remote-index"))]
#[tokio::test]
async fn catalog_journal_handoff_applies_updates_and_new_ref_from_prior_tip() {
    use std::sync::Arc;

    use crab_storage::{Store, StoreLayout};
    use crab_xet::hash::MerkleHash;
    use object_store::memory::InMemory;

    use crate::git_object_locator::{
        GitLocatorCoverage, GitObjectLocation, GitObjectLocatorEntry, GitObjectLocatorWriter,
        GitPackLocatorRecord,
    };
    use crate::manifests::{BulkData, PackManifestEntry, compact_pack_index};
    use crate::ref_journal::RefJournalEdit;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let base_pack_id = MerkleHash::from([3; 32]).to_string();
    let new_pack_id = MerkleHash::from([4; 32]).to_string();
    let base_packs = vec![PackManifestEntry {
        pack_id: base_pack_id.clone(),
        size: 256,
        content_hash: base_pack_id.clone(),
        ref_tips: vec!["1".repeat(40)],
        object_count: 2,
    }];
    let target_packs = [
        base_packs[0].clone(),
        PackManifestEntry {
            pack_id: new_pack_id.clone(),
            size: 512,
            content_hash: new_pack_id.clone(),
            ref_tips: vec!["5".repeat(40)],
            object_count: 4,
        },
    ];
    let (base_pack_index_hash, _, base_pack_index) =
        compact_pack_index(4, &base_packs).expect("base pack index");
    let (target_pack_index_hash, _, target_pack_index) =
        compact_pack_index(5, &target_packs).expect("target pack index");
    crate::manifest_store::upload_segmented_bulk(
        &store,
        &router,
        &BulkData {
            shard_index: crate::segmented::SegmentWrite::default(),
            pack_index: base_pack_index,
        },
    )
    .await
    .expect("upload base pack index");
    crate::manifest_store::upload_segmented_bulk(
        &store,
        &router,
        &BulkData {
            shard_index: crate::segmented::SegmentWrite::default(),
            pack_index: target_pack_index,
        },
    )
    .await
    .expect("upload target pack index");

    let mut base = Manifest::default_for_repo("refs/heads/main");
    base.generation = 4;
    base.pack_index_hash = base_pack_index_hash.clone();
    base.refs
        .insert("refs/heads/main".to_owned(), "1".repeat(40));
    base.seal_git_validation();
    let base_index = GitVisibilityIndex::new(
        base.generation,
        &base.pack_index_hash,
        &base.git_validation_digest,
        BTreeMap::from([(
            "refs/heads/main".to_owned(),
            vec!["1".repeat(40), "2".repeat(40)],
        )]),
    )
    .expect("base visibility index");
    let base_pack_index_hash =
        MerkleHash::from_hex(&base_pack_index_hash).expect("base pack index hash");
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(store.inner()), router.repo_prefix())
        .await
        .expect("open base catalog writer");
    let base_binding = writer
        .bind_packs(&[GitPackLocatorRecord {
            pack_id: MerkleHash::from_hex(&base_pack_id).expect("base pack ID"),
            committed_generation: 4,
            pack_index_hash: base_pack_index_hash,
            object_count: 2,
            pack_size: 256,
        }])
        .await
        .expect("bind base pack")[0];
    writer
        .write_locations(
            base_binding,
            &[
                GitObjectLocatorEntry {
                    oid: [0x11; 20],
                    location: GitObjectLocation {
                        pack_offset: 12,
                        entry_len: 64,
                        crc32: 1,
                    },
                    metadata: Default::default(),
                },
                GitObjectLocatorEntry {
                    oid: [0x22; 20],
                    location: GitObjectLocation {
                        pack_offset: 76,
                        entry_len: 64,
                        crc32: 2,
                    },
                    metadata: Default::default(),
                },
            ],
        )
        .await
        .expect("write base catalog rows");
    writer
        .set_coverage(GitLocatorCoverage {
            generation: 4,
            pack_index_hash: base_pack_index_hash,
        })
        .await
        .expect("publish base catalog");
    writer.close().await.expect("close base catalog writer");
    upload_if_absent(&store, &router, &base_index)
        .await
        .expect("upload base catalog-bound proof");

    let mut target = base.clone();
    target.generation = 5;
    target.pack_index_hash = target_pack_index_hash.clone();
    target
        .refs
        .insert("refs/heads/main".to_owned(), "5".repeat(40));
    target
        .refs
        .insert("refs/heads/feature".to_owned(), "1".repeat(40));
    target.seal_git_validation();
    let target_pack_index_hash =
        MerkleHash::from_hex(&target_pack_index_hash).expect("target pack index hash");
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(store.inner()), router.repo_prefix())
        .await
        .expect("open target catalog writer");
    let bindings = writer
        .bind_packs(&[
            GitPackLocatorRecord {
                pack_id: MerkleHash::from_hex(&base_pack_id).expect("base pack ID"),
                committed_generation: 4,
                pack_index_hash: base_pack_index_hash,
                object_count: 2,
                pack_size: 256,
            },
            GitPackLocatorRecord {
                pack_id: MerkleHash::from_hex(&new_pack_id).expect("new pack ID"),
                committed_generation: 5,
                pack_index_hash: target_pack_index_hash,
                object_count: 4,
                pack_size: 512,
            },
        ])
        .await
        .expect("bind target packs");
    writer
        .write_locations(
            bindings[1],
            &[
                GitObjectLocatorEntry {
                    oid: [0x33; 20],
                    location: GitObjectLocation {
                        pack_offset: 12,
                        entry_len: 64,
                        crc32: 3,
                    },
                    metadata: Default::default(),
                },
                GitObjectLocatorEntry {
                    oid: [0x44; 20],
                    location: GitObjectLocation {
                        pack_offset: 76,
                        entry_len: 64,
                        crc32: 4,
                    },
                    metadata: Default::default(),
                },
                GitObjectLocatorEntry {
                    oid: [0x55; 20],
                    location: GitObjectLocation {
                        pack_offset: 140,
                        entry_len: 64,
                        crc32: 5,
                    },
                    metadata: Default::default(),
                },
                GitObjectLocatorEntry {
                    oid: [0x66; 20],
                    location: GitObjectLocation {
                        pack_offset: 204,
                        entry_len: 64,
                        crc32: 6,
                    },
                    metadata: Default::default(),
                },
            ],
        )
        .await
        .expect("write target catalog rows");
    writer
        .set_coverage(GitLocatorCoverage {
            generation: 5,
            pack_index_hash: target_pack_index_hash,
        })
        .await
        .expect("publish target catalog");
    writer.close().await.expect("close target catalog writer");

    let first_evidence = GitVisibilityEdit::delta(
        Some("1".repeat(40)),
        "3".repeat(40),
        &BTreeSet::from(["1".repeat(40), "2".repeat(40)]),
        &BTreeSet::from([
            "1".repeat(40),
            "2".repeat(40),
            "3".repeat(40),
            "4".repeat(40),
        ]),
    );
    let first_evidence_hash = upload_edit(&store, &router, &first_evidence)
        .await
        .expect("upload visibility evidence");
    let second_evidence = GitVisibilityEdit::delta(
        Some("3".repeat(40)),
        "5".repeat(40),
        &BTreeSet::from([
            "1".repeat(40),
            "2".repeat(40),
            "3".repeat(40),
            "4".repeat(40),
        ]),
        &BTreeSet::from([
            "1".repeat(40),
            "2".repeat(40),
            "3".repeat(40),
            "4".repeat(40),
            "5".repeat(40),
            "6".repeat(40),
        ]),
    );
    let second_evidence_hash = upload_edit(&store, &router, &second_evidence)
        .await
        .expect("upload second visibility evidence");
    let branch_evidence = GitVisibilityEdit::from_delta_objects(
        Some("1".repeat(40)),
        "1".repeat(40),
        Vec::new(),
        Vec::new(),
    );
    let branch_evidence_hash = upload_edit(&store, &router, &branch_evidence)
        .await
        .expect("upload branch visibility evidence");
    let edits = vec![
        RefJournalEdit {
            ref_name: "refs/heads/feature".to_owned(),
            old_oid: None,
            new_oid: Some("1".repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: Some(branch_evidence_hash),
        },
        RefJournalEdit {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: Some("1".repeat(40)),
            new_oid: Some("3".repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: Some(first_evidence_hash),
        },
        RefJournalEdit {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: Some("3".repeat(40)),
            new_oid: Some("5".repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: Some(second_evidence_hash),
        },
    ];
    assert!(
        prepare_catalog_journal_edits(
            &store,
            &router,
            &base,
            &edits,
            &target.refs,
            target.generation,
            &target.pack_index_hash,
            &target.git_validation_digest,
        )
        .await
        .expect("prepare catalog visibility handoff")
    );
    assert!(
        pending_bound_available(&store, &router, &target)
            .await
            .expect("pending handoff is admission evidence")
    );
    for mismatch in [
        Manifest {
            generation: target.generation + 1,
            ..target.clone()
        },
        Manifest {
            pack_index_hash: "f".repeat(64),
            ..target.clone()
        },
    ] {
        assert!(
            pending_bound_available(&store, &router, &mismatch)
                .await
                .is_err(),
            "pending admission must reject a mismatched target binding"
        );
    }
    assert!(
        ensure_catalog_bound(&store, &router, &target)
            .await
            .expect("apply catalog visibility handoff")
    );
    let lazy = read_catalog_with_format(
        &store,
        &router,
        target.generation,
        &target.pack_index_hash,
        &target.git_validation_digest,
    )
    .await
    .expect("read target catalog proof");
    assert_eq!(
        lazy.index.ordinals_for_refs(["refs/heads/main"]),
        vec![0, 1, 2, 3, 4, 5]
    );
    assert_eq!(
        lazy.index.incremental_ordinals("refs/heads/main", 4, &[0]),
        Some(vec![2, 3, 4, 5])
    );
    assert_eq!(
        lazy.index.ordinals_for_refs(["refs/heads/feature"]),
        vec![0, 1]
    );

    let (repacked_pack_index_hash, _, repacked_pack_index) =
        compact_pack_index(6, &target_packs).expect("repacked pack index");
    crate::manifest_store::upload_segmented_bulk(
        &store,
        &router,
        &BulkData {
            shard_index: crate::segmented::SegmentWrite::default(),
            pack_index: repacked_pack_index,
        },
    )
    .await
    .expect("upload repacked pack index");
    let mut repacked = target.clone();
    repacked.generation = 6;
    repacked.pack_index_hash = repacked_pack_index_hash.clone();
    repacked.seal_git_validation();
    assert!(
        prepare_catalog_journal_edits(
            &store,
            &router,
            &target,
            &[],
            &repacked.refs,
            repacked.generation,
            &repacked.pack_index_hash,
            &repacked.git_validation_digest,
        )
        .await
        .expect("prepare zero-edit catalog handoff")
    );
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(store.inner()), router.repo_prefix())
        .await
        .expect("open repacked catalog writer");
    writer
        .set_coverage(GitLocatorCoverage {
            generation: repacked.generation,
            pack_index_hash: MerkleHash::from_hex(&repacked_pack_index_hash)
                .expect("repacked pack index hash"),
        })
        .await
        .expect("publish repacked catalog");
    writer.close().await.expect("close repacked catalog writer");
    assert!(
        ensure_catalog_bound(&store, &router, &repacked)
            .await
            .expect("apply zero-edit catalog handoff")
    );
    let repacked_visibility = read_catalog_with_format(
        &store,
        &router,
        repacked.generation,
        &repacked.pack_index_hash,
        &repacked.git_validation_digest,
    )
    .await
    .expect("read repacked catalog proof");
    assert_eq!(
        repacked_visibility
            .index
            .incremental_ordinals("refs/heads/main", 4, &[0]),
        Some(vec![2, 3, 4, 5])
    );

    // The removed tip is absent from both the new ref and its replacement
    // evidence. Deletion must explicitly resolve it before checking closure.
    let mut after_delete = repacked.clone();
    after_delete.generation += 1;
    after_delete.refs = BTreeMap::from([
        ("refs/heads/feature".into(), "1".repeat(40)),
        ("refs/heads/kept".into(), "1".repeat(40)),
    ]);
    after_delete.seal_git_validation();
    let replacement = GitVisibilityEdit::from_replacement_objects(
        None,
        "1".repeat(40),
        vec!["1".repeat(40), "2".repeat(40)],
    );
    let evidence = upload_edit(&store, &router, &replacement).await.unwrap();
    let deletion = [
        RefJournalEdit {
            ref_name: "refs/heads/main".into(),
            old_oid: Some("5".repeat(40)),
            new_oid: None,
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: None,
        },
        RefJournalEdit {
            ref_name: "refs/heads/kept".into(),
            old_oid: None,
            new_oid: Some("1".repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: Some(evidence),
        },
    ];
    assert!(
        prepare_catalog_journal_edits(
            &store,
            &router,
            &repacked,
            &deletion,
            &after_delete.refs,
            after_delete.generation,
            &after_delete.pack_index_hash,
            &after_delete.git_validation_digest,
        )
        .await
        .unwrap()
    );
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(store.inner()), router.repo_prefix())
        .await
        .unwrap();
    writer
        .set_coverage(GitLocatorCoverage {
            generation: after_delete.generation,
            pack_index_hash: MerkleHash::from_hex(&repacked_pack_index_hash)
                .expect("repacked pack index hash"),
        })
        .await
        .unwrap();
    writer.close().await.unwrap();
    assert!(
        ensure_catalog_bound(&store, &router, &after_delete)
            .await
            .unwrap()
    );
    let final_index = read_catalog_with_format(
        &store,
        &router,
        after_delete.generation,
        &after_delete.pack_index_hash,
        &after_delete.git_validation_digest,
    )
    .await
    .unwrap();
    assert_eq!(
        final_index.index.ordinals_for_refs(["refs/heads/kept"]),
        vec![0, 1]
    );
    assert_eq!(
        final_index.index.ordinals_for_refs(["refs/heads/feature"]),
        vec![0, 1]
    );
    assert!(!final_index.index.contains_ref("refs/heads/main"));
}

#[cfg(all(feature = "storage", feature = "remote-index"))]
#[tokio::test]
async fn catalog_deletion_resolves_tip_absent_from_surviving_refs() {
    use std::sync::Arc;

    use crab_storage::{Store, StoreLayout};
    use crab_xet::hash::MerkleHash;
    use object_store::memory::InMemory;

    use crate::git_object_locator::{
        GitLocatorCoverage, GitObjectLocation, GitObjectLocatorEntry, GitObjectLocatorWriter,
        GitPackLocatorRecord,
    };
    use crate::manifests::{BulkData, PackManifestEntry, compact_pack_index};
    use crate::ref_journal::RefJournalEdit;

    for deleted_ref in ["refs/heads/retired", "refs/tags/released"] {
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
        let pack_id = MerkleHash::from([3; 32]);
        let packs = [PackManifestEntry {
            pack_id: pack_id.to_string(),
            size: 256,
            content_hash: pack_id.to_string(),
            ref_tips: vec!["1".repeat(40), "2".repeat(40)],
            object_count: 2,
        }];
        let (pack_hash, _, pack_index) = compact_pack_index(4, &packs).unwrap();
        crate::manifest_store::upload_segmented_bulk(
            &store,
            &router,
            &BulkData {
                shard_index: Default::default(),
                pack_index,
            },
        )
        .await
        .unwrap();
        let mut base = Manifest::default_for_repo("refs/heads/main");
        base.generation = 4;
        base.pack_index_hash = pack_hash.clone();
        base.refs = BTreeMap::from([
            ("refs/heads/main".to_owned(), "1".repeat(40)),
            (deleted_ref.to_owned(), "2".repeat(40)),
        ]);
        base.seal_git_validation();
        let base_index = GitVisibilityIndex::new(
            base.generation,
            &base.pack_index_hash,
            &base.git_validation_digest,
            BTreeMap::from([
                ("refs/heads/main".to_owned(), vec!["1".repeat(40)]),
                (deleted_ref.to_owned(), vec!["1".repeat(40), "2".repeat(40)]),
            ]),
        )
        .unwrap();
        let pack_index_hash = MerkleHash::from_hex(&pack_hash).unwrap();
        let mut writer =
            GitObjectLocatorWriter::open(Arc::clone(store.inner()), router.repo_prefix())
                .await
                .unwrap();
        let binding = writer
            .bind_packs(&[GitPackLocatorRecord {
                pack_id,
                committed_generation: 4,
                pack_index_hash,
                object_count: 2,
                pack_size: 256,
            }])
            .await
            .unwrap()[0];
        let entries = [0x11, 0x22]
            .into_iter()
            .enumerate()
            .map(|(index, byte)| GitObjectLocatorEntry {
                oid: [byte; 20],
                location: GitObjectLocation {
                    pack_offset: 12 + index as u64 * 64,
                    entry_len: 64,
                    crc32: index as u32 + 1,
                },
                metadata: Default::default(),
            })
            .collect::<Vec<_>>();
        writer.write_locations(binding, &entries).await.unwrap();
        writer
            .set_coverage(GitLocatorCoverage {
                generation: 4,
                pack_index_hash,
            })
            .await
            .unwrap();
        writer.close().await.unwrap();
        upload_if_absent(&store, &router, &base_index)
            .await
            .unwrap();

        let mut target = base.clone();
        target.generation = 5;
        target.refs.remove(deleted_ref);
        target.seal_git_validation();
        let mut writer =
            GitObjectLocatorWriter::open(Arc::clone(store.inner()), router.repo_prefix())
                .await
                .unwrap();
        writer
            .set_coverage(GitLocatorCoverage {
                generation: 5,
                pack_index_hash,
            })
            .await
            .unwrap();
        writer.close().await.unwrap();
        let edits = [RefJournalEdit {
            ref_name: deleted_ref.to_owned(),
            old_oid: Some("2".repeat(40)),
            new_oid: None,
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: None,
        }];
        assert!(
            prepare_catalog_journal_edits(
                &store,
                &router,
                &base,
                &edits,
                &target.refs,
                target.generation,
                &target.pack_index_hash,
                &target.git_validation_digest,
            )
            .await
            .unwrap()
        );
        assert!(
            ensure_catalog_bound(&store, &router, &target)
                .await
                .unwrap()
        );
        let proof = read_catalog_with_format(
            &store,
            &router,
            target.generation,
            &target.pack_index_hash,
            &target.git_validation_digest,
        )
        .await
        .unwrap();
        assert_eq!(
            proof
                .index
                .ordinals_for_refs(["refs/heads/main", deleted_ref]),
            vec![0]
        );
    }
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn digest_v1_deduplicates_shared_ref_history() {
    use std::sync::Arc;

    use crab_storage::{Store, StoreLayout};
    use object_store::memory::InMemory;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let objects = (0..256)
        .map(|position| format!("{position:040x}"))
        .collect::<Vec<_>>();
    let mut refs = (0..8)
        .map(|position| (format!("refs/heads/branch-{position}"), objects.clone()))
        .collect::<BTreeMap<_, _>>();
    refs.insert("refs/heads/sparse".to_owned(), vec![objects[0].clone()]);
    let expanded_refs = refs.clone();
    let index = GitVisibilityIndex::new(7, "a".repeat(64), "b".repeat(64), refs)
        .expect("valid visibility index");
    let expanded = serde_json::to_vec(&serde_json::json!({
        "version": index.version,
        "generation": index.generation,
        "pack_index_hash": &index.pack_index_hash,
        "git_validation_digest": &index.git_validation_digest,
        "refs": expanded_refs,
    }))
    .unwrap();

    upload_if_absent(&store, &router, &index).await.unwrap();

    let (body, _) = store
        .get_with_etag(&router.git_visibility_path(&index.git_validation_digest))
        .await
        .unwrap();
    let stored: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(stored["objects"].as_array().unwrap().len(), 256);
    assert!(stored["refs"]["refs/heads/branch-0"]["bitmap"].is_string());
    assert!(stored["refs"]["refs/heads/sparse"]["sparse"].is_array());
    assert!(body.len() < expanded.len() / 4);
    assert_eq!(
        read(
            &store,
            &router,
            index.generation,
            &index.pack_index_hash,
            &index.git_validation_digest,
        )
        .await
        .unwrap(),
        index
    );
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn digest_v1_rejects_closure_positions_outside_dictionary() {
    use std::sync::Arc;

    use bytes::Bytes;
    use crab_storage::{Store, StoreLayout};
    use object_store::memory::InMemory;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let pack_hash = "a".repeat(64);
    let digest = "b".repeat(64);
    let malformed = serde_json::json!({
        "version": 1,
        "generation": 7,
        "pack_index_hash": pack_hash.clone(),
        "git_validation_digest": digest.clone(),
        "objects": ["1".repeat(40)],
        "refs": {"refs/heads/main": {"sparse": [1]}},
        "transitions": {},
        "incremental_history": {},
    });
    store
        .put(
            &router.git_visibility_path(&digest),
            Bytes::from(serde_json::to_vec(&malformed).unwrap()),
        )
        .await
        .unwrap();

    assert!(read(&store, &router, 7, &pack_hash, &digest).await.is_err());
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn digest_v1_rejects_bitmap_bits_outside_dictionary() {
    use std::sync::Arc;

    use bytes::Bytes;
    use crab_storage::{Store, StoreLayout};
    use object_store::memory::InMemory;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let pack_hash = "a".repeat(64);
    let digest = "b".repeat(64);
    let malformed = serde_json::json!({
        "version": 1,
        "generation": 7,
        "pack_index_hash": pack_hash.clone(),
        "git_validation_digest": digest.clone(),
        "objects": ["1".repeat(40)],
        "refs": {"refs/heads/main": {"bitmap": "gA"}},
        "transitions": {},
        "incremental_history": {},
    });
    store
        .put(
            &router.git_visibility_path(&digest),
            Bytes::from(serde_json::to_vec(&malformed).unwrap()),
        )
        .await
        .unwrap();

    assert!(read(&store, &router, 7, &pack_hash, &digest).await.is_err());
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn non_v1_digest_proof_is_rejected() {
    use std::sync::Arc;

    use bytes::Bytes;
    use crab_storage::{Store, StoreLayout};
    use object_store::memory::InMemory;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let pack_hash = "a".repeat(64);
    let digest = "b".repeat(64);
    let stored = serde_json::json!({
        "version": 3,
        "generation": 7,
        "pack_index_hash": pack_hash.clone(),
        "git_validation_digest": digest.clone(),
        "objects": ["1".repeat(40), "2".repeat(40)],
        "refs": {"refs/heads/main": {"sparse": [0, 1]}},
        "transitions": {},
        "incremental_history": {},
    });
    store
        .put(
            &router.git_visibility_path(&digest),
            Bytes::from(serde_json::to_vec(&stored).unwrap()),
        )
        .await
        .unwrap();

    assert!(
        read_with_format(&store, &router, 7, &pack_hash, &digest)
            .await
            .is_err()
    );
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn stored_proofs_reject_dictionary_order_and_identity_mismatches() {
    use std::sync::Arc;

    use bytes::Bytes;
    use crab_storage::{Store, StoreLayout};
    use object_store::memory::InMemory;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let pack_hash = "a".repeat(64);
    let digest = "b".repeat(64);
    let malformed = serde_json::json!({
        "version": 1,
        "generation": 7,
        "pack_index_hash": pack_hash.clone(),
        "git_validation_digest": digest.clone(),
        "objects": ["2".repeat(40), "1".repeat(40)],
        "refs": {"refs/heads/main": {"sparse": [0, 1]}},
        "transitions": {},
        "incremental_history": {},
    });
    store
        .put(
            &router.git_visibility_path(&digest),
            Bytes::from(serde_json::to_vec(&malformed).unwrap()),
        )
        .await
        .unwrap();

    assert!(read(&store, &router, 7, &pack_hash, &digest).await.is_err());

    let valid_digest = "c".repeat(64);
    let valid = GitVisibilityIndex::new(
        7,
        &pack_hash,
        &valid_digest,
        BTreeMap::from([("refs/heads/main".to_owned(), vec!["1".repeat(40)])]),
    )
    .expect("valid visibility index");
    upload_if_absent(&store, &router, &valid).await.unwrap();

    assert!(
        read(&store, &router, 8, &pack_hash, &valid_digest)
            .await
            .is_err()
    );
    assert!(
        read(&store, &router, 7, &"d".repeat(64), &valid_digest)
            .await
            .is_err()
    );
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn current_storage_rejects_invalid_transitions() {
    use std::sync::Arc;

    use bytes::Bytes;
    use crab_storage::{Store, StoreLayout};
    use object_store::memory::InMemory;

    let cases = [
        serde_json::json!({
            "version": 4,
            "generation": 7,
            "pack_index_hash": "a".repeat(64),
            "git_validation_digest": "b".repeat(64),
            "objects": ["1".repeat(40)],
            "refs": {"refs/heads/main": {"sparse": [0]}},
            "transitions": {
                "refs/heads/absent": [{
                    "from_oid": "1".repeat(40),
                    "to_oid": "1".repeat(40),
                    "objects": {"sparse": [0]},
                }],
            },
        }),
        serde_json::json!({
            "version": 4,
            "generation": 7,
            "pack_index_hash": "a".repeat(64),
            "git_validation_digest": "b".repeat(64),
            "objects": ["1".repeat(40), "2".repeat(40)],
            "refs": {
                "refs/heads/main": {"sparse": [0]},
                "refs/heads/hidden": {"sparse": [1]},
            },
            "transitions": {
                "refs/heads/main": [{
                    "from_oid": "1".repeat(40),
                    "to_oid": "1".repeat(40),
                    "objects": {"sparse": [1]},
                }],
            },
        }),
        serde_json::json!({
            "version": 4,
            "generation": 7,
            "pack_index_hash": "a".repeat(64),
            "git_validation_digest": "b".repeat(64),
            "objects": ["1".repeat(40)],
            "refs": {"refs/heads/main": {"sparse": [0]}},
            "transitions": {
                "refs/heads/main": [{
                    "from_oid": "1".repeat(40),
                    "to_oid": "1".repeat(40),
                    "objects": {"bitmap": "AAA"},
                }],
            },
        }),
    ];

    for body in cases {
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
        let digest = "b".repeat(64);
        store
            .put(
                &router.git_visibility_path(&digest),
                Bytes::from(serde_json::to_vec(&body).unwrap()),
            )
            .await
            .unwrap();

        assert!(
            read(&store, &router, 7, &"a".repeat(64), &digest)
                .await
                .is_err()
        );
    }
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn journal_fast_forward_retains_the_exact_incremental_closure() {
    use std::sync::Arc;

    use crab_storage::{Store, StoreLayout};
    use object_store::memory::InMemory;

    use crate::ref_journal::RefJournalEdit;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let mut base = Manifest::default_for_repo("refs/heads/main");
    base.generation = 4;
    base.pack_index_hash = "a".repeat(64);
    base.refs
        .insert("refs/heads/main".to_owned(), "1".repeat(40));
    base.seal_git_validation();
    let base_index = GitVisibilityIndex::new(
        base.generation,
        &base.pack_index_hash,
        &base.git_validation_digest,
        BTreeMap::from([(
            "refs/heads/main".to_owned(),
            vec!["1".repeat(40), "2".repeat(40)],
        )]),
    )
    .unwrap();
    upload_if_absent(&store, &router, &base_index)
        .await
        .unwrap();

    let old = BTreeSet::from(["1".repeat(40), "2".repeat(40)]);
    let new = BTreeSet::from([
        "1".repeat(40),
        "2".repeat(40),
        "3".repeat(40),
        "4".repeat(40),
    ]);
    let evidence = GitVisibilityEdit::delta(Some("1".repeat(40)), "3".repeat(40), &old, &new);
    let evidence_hash = upload_edit(&store, &router, &evidence).await.unwrap();
    let edits = [RefJournalEdit {
        ref_name: "refs/heads/main".to_owned(),
        old_oid: Some("1".repeat(40)),
        new_oid: Some("3".repeat(40)),
        peeled_oid: None,
        lock_holder: None,
        visibility_evidence_hash: Some(evidence_hash),
    }];
    let final_refs = BTreeMap::from([("refs/heads/main".to_owned(), "3".repeat(40))]);
    let mut final_manifest = base.clone();
    final_manifest.generation = 5;
    final_manifest.pack_index_hash = "c".repeat(64);
    final_manifest.refs.clone_from(&final_refs);
    final_manifest.seal_git_validation();

    let compacted = compact_journal_edits(
        &store,
        &router,
        &base,
        &edits,
        final_manifest.generation,
        &final_manifest.pack_index_hash,
        &final_manifest.git_validation_digest,
        &final_refs,
    )
    .await
    .unwrap()
    .expect("complete edit evidence");
    upload_if_absent(&store, &router, &compacted).await.unwrap();
    let current = read_with_format(
        &store,
        &router,
        final_manifest.generation,
        &final_manifest.pack_index_hash,
        &final_manifest.git_validation_digest,
    )
    .await
    .unwrap();
    let from = decode_oid(&"1".repeat(40)).unwrap();
    let to = decode_oid(&"3".repeat(40)).unwrap();

    assert_eq!(current.format, GitVisibilityFormat::DigestV1);
    assert_eq!(
        current
            .index
            .incremental_objects("refs/heads/main", &to, &[from]),
        Some(vec![
            decode_oid(&"3".repeat(40)).unwrap(),
            decode_oid(&"4".repeat(40)).unwrap(),
        ])
    );
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn new_ref_journal_delta_reuses_the_exact_base_closure() {
    use std::sync::Arc;

    use crab_storage::{Store, StoreLayout};
    use object_store::memory::InMemory;

    use crate::ref_journal::RefJournalEdit;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let base_oid = "1".repeat(40);
    let new_oid = "3".repeat(40);
    let mut base = Manifest::default_for_repo("refs/heads/main");
    base.generation = 4;
    base.pack_index_hash = "a".repeat(64);
    base.refs
        .insert("refs/heads/main".to_owned(), base_oid.clone());
    base.seal_git_validation();
    let base_index = GitVisibilityIndex::new(
        base.generation,
        &base.pack_index_hash,
        &base.git_validation_digest,
        BTreeMap::from([(
            "refs/heads/main".to_owned(),
            vec![base_oid.clone(), "2".repeat(40)],
        )]),
    )
    .expect("valid base visibility index");
    upload_if_absent(&store, &router, &base_index)
        .await
        .expect("upload base visibility index");

    let evidence = GitVisibilityEdit::from_delta_objects(
        Some(base_oid.clone()),
        new_oid.clone(),
        vec![new_oid.clone()],
        Vec::new(),
    );
    let evidence_hash = upload_edit(&store, &router, &evidence)
        .await
        .expect("upload new-ref visibility evidence");
    let moved_oid = "4".repeat(40);
    let moved = GitVisibilityEdit::from_delta_objects(
        Some(base_oid.clone()),
        moved_oid.clone(),
        vec![moved_oid.clone()],
        Vec::new(),
    );
    let moved_hash = upload_edit(&store, &router, &moved)
        .await
        .expect("upload evidence of the base ref's later update");
    let edit = |name: &str, old_oid, new_oid: &str, evidence| RefJournalEdit {
        ref_name: name.to_owned(),
        old_oid,
        new_oid: Some(new_oid.to_owned()),
        peeled_oid: None,
        lock_holder: None,
        visibility_evidence_hash: Some(evidence),
    };
    let edits = [
        edit("refs/heads/main", Some(base_oid), &moved_oid, moved_hash),
        edit("refs/heads/feature", None, &new_oid, evidence_hash),
    ];
    let final_refs = BTreeMap::from([
        ("refs/heads/feature".to_owned(), new_oid.clone()),
        ("refs/heads/main".to_owned(), moved_oid),
    ]);
    let mut target = base.clone();
    target.generation = 5;
    target.pack_index_hash = "b".repeat(64);
    target.refs.clone_from(&final_refs);
    target.seal_git_validation();

    let compacted = compact_journal_edits(
        &store,
        &router,
        &base,
        &edits,
        target.generation,
        &target.pack_index_hash,
        &target.git_validation_digest,
        &final_refs,
    )
    .await
    .expect("compact new-ref visibility evidence")
    .expect("base-anchored evidence should avoid a full rebuild");

    assert_eq!(
        compacted.objects_for_ref("refs/heads/feature"),
        Some(["1", "2", "3"].map(|digit| digit.repeat(40)).to_vec())
    );
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn journal_compaction_combines_independent_writer_evidence() {
    use std::sync::Arc;

    use crab_storage::{Store, StoreLayout};
    use object_store::memory::InMemory;

    use crate::manifests::Manifest;
    use crate::ref_journal::RefJournalEdit;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let pack_hash = "f".repeat(64);
    let mut base = Manifest::default_for_repo("refs/heads/left");
    base.generation = 4;
    base.pack_index_hash.clone_from(&pack_hash);
    base.refs
        .insert("refs/heads/left".to_owned(), "a".repeat(40));
    base.refs
        .insert("refs/heads/right".to_owned(), "b".repeat(40));
    base.seal_git_validation();
    let base_index = GitVisibilityIndex::new(
        4,
        &pack_hash,
        &base.git_validation_digest,
        BTreeMap::from([
            (
                "refs/heads/left".to_owned(),
                vec!["1".repeat(40), "a".repeat(40)],
            ),
            (
                "refs/heads/right".to_owned(),
                vec!["2".repeat(40), "b".repeat(40)],
            ),
        ]),
    )
    .expect("valid base visibility index");
    upload_if_absent(&store, &router, &base_index)
        .await
        .unwrap();

    let left_evidence = GitVisibilityEdit::delta(
        Some("a".repeat(40)),
        "c".repeat(40),
        &BTreeSet::from(["1".repeat(40), "a".repeat(40)]),
        &BTreeSet::from(["1".repeat(40), "3".repeat(40), "c".repeat(40)]),
    );
    let right_evidence = GitVisibilityEdit::delta(
        Some("b".repeat(40)),
        "d".repeat(40),
        &BTreeSet::from(["2".repeat(40), "b".repeat(40)]),
        &BTreeSet::from(["2".repeat(40), "4".repeat(40), "d".repeat(40)]),
    );
    let left_hash = upload_edit(&store, &router, &left_evidence).await.unwrap();
    let right_hash = upload_edit(&store, &router, &right_evidence).await.unwrap();
    let edits = vec![
        RefJournalEdit {
            ref_name: "refs/heads/left".to_owned(),
            old_oid: Some("a".repeat(40)),
            new_oid: Some("c".repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: Some(left_hash),
        },
        RefJournalEdit {
            ref_name: "refs/heads/right".to_owned(),
            old_oid: Some("b".repeat(40)),
            new_oid: Some("d".repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: Some(right_hash),
        },
    ];
    let final_refs = BTreeMap::from([
        ("refs/heads/left".to_owned(), "c".repeat(40)),
        ("refs/heads/right".to_owned(), "d".repeat(40)),
    ]);
    let mut final_manifest = base.clone();
    final_manifest.generation = 5;
    final_manifest.pack_index_hash = "e".repeat(64);
    final_manifest.refs.clone_from(&final_refs);
    final_manifest.seal_git_validation();

    let compacted = compact_journal_edits(
        &store,
        &router,
        &base,
        &edits,
        5,
        &"e".repeat(64),
        &final_manifest.git_validation_digest,
        &final_refs,
    )
    .await
    .unwrap()
    .expect("every writer published visibility evidence");

    assert_eq!(
        compacted.objects_for_ref("refs/heads/left"),
        Some(vec!["1".repeat(40), "3".repeat(40), "c".repeat(40)])
    );
    assert_eq!(
        compacted.objects_for_ref("refs/heads/right"),
        Some(vec!["2".repeat(40), "4".repeat(40), "d".repeat(40)])
    );
}
