use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crab_metadata::git_object_locator::GitObjectKind;
use crab_metadata::git_visibility::{compact_journal_edits, upload_edit, upload_if_absent};
use crab_metadata::manifests::Manifest;
use crab_metadata::ref_journal::RefJournalEdit;
use crab_remote_git::RepositoryRef;
use crab_storage::{Store, StoreLayout};
use object_store::memory::InMemory;

use super::*;

fn oid(value: char) -> ObjectId {
    ObjectId::from_hex(value.to_string().repeat(40).as_bytes()).expect("test object ID")
}

fn transition_objects(objects: &[ObjectId]) -> crab_metadata::git_visibility::GitVisibilityObjects {
    objects
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .into()
}

fn visibility() -> GitVisibilityIndex {
    GitVisibilityIndex::new(
        7,
        "a".repeat(64),
        "b".repeat(64),
        [
            (
                "refs/heads/main".to_owned(),
                vec![oid('1').to_hex().to_string(), oid('3').to_hex().to_string()],
            ),
            (
                "refs/heads/secret".to_owned(),
                vec![oid('2').to_hex().to_string(), oid('3').to_hex().to_string()],
            ),
        ]
        .into_iter()
        .collect(),
    )
    .expect("valid visibility proof")
}

fn references() -> Vec<RepositoryRef> {
    vec![
        RepositoryRef {
            name: "refs/heads/main".to_owned(),
            target: oid('1'),
            peeled: None,
        },
        RepositoryRef {
            name: "refs/heads/secret".to_owned(),
            target: oid('2'),
            peeled: None,
        },
    ]
}

#[test]
fn requested_transition_refs_follow_the_planner_alias_choice_and_visibility() {
    let mut references = references();
    references.push(RepositoryRef {
        name: "refs/heads/alias".to_owned(),
        target: oid('1'),
        peeled: None,
    });
    let visible = vec!["refs/heads/main".to_owned(), "refs/heads/alias".to_owned()];
    assert_eq!(
        tip_bound_requested_refs(&references, &visible, &[oid('1'), oid('1')]).unwrap(),
        ["refs/heads/alias"]
    );
    for want in [oid('2'), oid('9')] {
        assert!(matches!(
            tip_bound_requested_refs(&references, &visible, &[want]),
            Err(ReadError::UnauthorizedObject)
        ));
    }
}

#[test]
fn catalog_selection_deduplicates_without_losing_pack_order() {
    let mut objects = vec![oid('3'), oid('1'), oid('3'), oid('2')];

    deduplicate_visibility_objects(&mut objects, true);

    assert_eq!(objects, [oid('3'), oid('1'), oid('2')]);
}

#[test]
fn legacy_selection_deduplicates_in_canonical_oid_order() {
    let mut objects = vec![oid('3'), oid('1'), oid('3'), oid('2')];

    deduplicate_visibility_objects(&mut objects, false);

    assert_eq!(objects, [oid('1'), oid('2'), oid('3')]);
}

#[test]
fn already_held_tips_need_no_transition_history() {
    let references = references();
    let names = vec!["refs/heads/main".to_owned()];
    let visible = tip_bound_visible_refs(&references, &names);
    let histories = BTreeMap::new();
    for history in [None, Some(&histories)] {
        for have in [oid('1'), oid('9')] {
            let request = UploadPackRequest {
                wants: vec![oid('1')],
                haves: vec![have],
                ..Default::default()
            };
            let plan = plan_from_tip_bound_transitions(&visible, history, &request, 1)
                .unwrap()
                .map(|plan| (plan.object_ids, plan.common_haves));
            assert_eq!(
                (
                    tip_bound_transitions_cover_wants(
                        &references,
                        &names,
                        &histories,
                        &request.wants,
                        &request.haves,
                    ),
                    plan,
                ),
                (
                    have == oid('1'),
                    (have == oid('1')).then(|| (Vec::new(), vec![have])),
                )
            );
        }
    }
}

#[test]
fn tip_bound_transition_delta_folds_additions_and_removals() {
    let transitions = vec![
        CapsuleVisibilityTransition {
            old_oid: Some(oid('1')),
            new_oid: oid('2'),
            added: transition_objects(&[oid('2'), oid('3')]),
            removed: Default::default(),
        },
        CapsuleVisibilityTransition {
            old_oid: Some(oid('2')),
            new_oid: oid('4'),
            added: transition_objects(&[oid('4'), oid('5')]),
            removed: transition_objects(&[oid('3')]),
        },
    ];

    let (have, delta) = transition_delta_for_haves(&transitions, oid('4'), &[oid('1')])
        .unwrap()
        .expect("chain");

    assert_eq!(have, oid('1'));
    assert_eq!(delta, [oid('2'), oid('4'), oid('5')]);
    assert!(
        transition_delta_for_haves(&transitions, oid('4'), &[oid('9')])
            .unwrap()
            .is_none()
    );
}

#[test]
fn selected_transition_membership_errors_stop_pack_planning() {
    let request = UploadPackRequest {
        wants: vec![oid('1')],
        haves: vec![oid('3')],
        ..Default::default()
    };
    let visible = HashMap::from([("refs/heads/main".to_owned(), oid('1'))]);
    let invalid: crab_metadata::git_visibility::GitVisibilityObjects =
        vec!["invalid".to_owned()].into();
    for (added, removed) in [
        (invalid.clone(), Default::default()),
        (transition_objects(&[oid('1')]), invalid),
    ] {
        let transitions = BTreeMap::from([(
            "refs/heads/main".to_owned(),
            vec![CapsuleVisibilityTransition {
                old_oid: Some(oid('3')),
                new_oid: oid('1'),
                added,
                removed,
            }],
        )]);
        assert!(matches!(
            plan_from_tip_bound_transitions(&visible, Some(&transitions), &request, 100),
            Err(RemoteGitError::Metadata(
                crab_metadata::error::MetadataError::CorruptObject { .. }
            ))
        ));
    }
}

#[test]
fn tip_bound_ready_requires_a_visible_complete_chain_for_every_want() {
    let references = references();
    let transitions = BTreeMap::from([
        (
            "refs/heads/main".to_owned(),
            vec![CapsuleVisibilityTransition {
                old_oid: Some(oid('3')),
                new_oid: oid('1'),
                added: transition_objects(&[oid('1')]),
                removed: Default::default(),
            }],
        ),
        (
            "refs/heads/secret".to_owned(),
            vec![CapsuleVisibilityTransition {
                old_oid: Some(oid('4')),
                new_oid: oid('2'),
                added: transition_objects(&[oid('2')]),
                removed: Default::default(),
            }],
        ),
    ]);
    let main = vec!["refs/heads/main".to_owned()];
    let both = vec!["refs/heads/main".to_owned(), "refs/heads/secret".to_owned()];
    for (visible, wants, haves, expected) in [
        (&main, vec![oid('1')], vec![oid('3')], true),
        (&main, vec![oid('1')], vec![oid('9')], false),
        (&main, vec![oid('2')], vec![oid('4')], false),
        (&both, vec![oid('1'), oid('2')], vec![oid('3')], false),
        (
            &both,
            vec![oid('1'), oid('2')],
            vec![oid('3'), oid('4')],
            true,
        ),
    ] {
        assert_eq!(
            tip_bound_transitions_cover_wants(&references, visible, &transitions, &wants, &haves,),
            expected,
            "visible={visible:?}, wants={wants:?}, haves={haves:?}"
        );
    }
}

#[test]
fn tip_bound_ready_rejects_ambiguous_and_broken_history() {
    let references = references();
    let visible = vec!["refs/heads/main".to_owned()];
    for chain in [
        vec![(oid('3'), oid('1')), (oid('4'), oid('1'))],
        vec![(oid('3'), oid('2'))],
        vec![(oid('2'), oid('1')), (oid('1'), oid('2'))],
    ] {
        let history = chain
            .into_iter()
            .map(|(old_oid, new_oid)| CapsuleVisibilityTransition {
                old_oid: Some(old_oid),
                new_oid,
                added: transition_objects(&[new_oid]),
                removed: Default::default(),
            })
            .collect();
        let transitions = BTreeMap::from([("refs/heads/main".to_owned(), history)]);
        assert!(!tip_bound_transitions_cover_wants(
            &references,
            &visible,
            &transitions,
            &[oid('1')],
            &[oid('3')],
        ));
    }
}

#[test]
fn transition_delta_uses_the_nearest_proven_have() {
    let transitions = vec![
        CapsuleVisibilityTransition {
            old_oid: Some(oid('1')),
            new_oid: oid('2'),
            added: transition_objects(&[oid('2'), oid('3')]),
            removed: Default::default(),
        },
        CapsuleVisibilityTransition {
            old_oid: Some(oid('2')),
            new_oid: oid('4'),
            added: transition_objects(&[oid('4'), oid('5')]),
            removed: transition_objects(&[oid('3')]),
        },
    ];
    assert_eq!(
        transition_delta_for_haves(&transitions, oid('4'), &[oid('1'), oid('2')]).unwrap(),
        Some((oid('2'), vec![oid('4'), oid('5')]))
    );
}

#[test]
fn full_ref_visibility_plan_deduplicates_duplicate_wants() {
    let request = UploadPackRequest {
        wants: vec![oid('1'), oid('1')],
        ..UploadPackRequest::default()
    };
    let plan = plan_from_visibility(
        &references(),
        &["refs/heads/main".to_owned()],
        &visibility(),
        &request,
        10,
    )
    .expect("valid visibility closure")
    .expect("fresh full ref fetch should use the visibility plan");

    assert_eq!(plan.object_ids, [oid('1'), oid('3')]);
    assert_eq!(plan.wants, request.wants);
    assert!(plan.common_haves.is_empty());
    assert!(plan.shallow.is_empty());
    assert!(plan.unshallow.is_empty());
}

#[test]
fn visibility_plan_falls_back_when_request_semantics_need_traversal() {
    let cases = [
        UploadPackRequest {
            wants: vec![oid('3')],
            ..UploadPackRequest::default()
        },
        UploadPackRequest {
            wants: vec![oid('1')],
            haves: vec![oid('3')],
            ..UploadPackRequest::default()
        },
        UploadPackRequest {
            wants: vec![oid('1')],
            haves: vec![oid('3')],
            shallow: vec![oid('3')],
            ..UploadPackRequest::default()
        },
        UploadPackRequest {
            wants: vec![oid('1')],
            deepen: Some(1),
            ..UploadPackRequest::default()
        },
        UploadPackRequest {
            wants: vec![oid('1')],
            filter: UploadPackFilter::BlobNone,
            ..UploadPackRequest::default()
        },
    ];

    for request in cases {
        assert!(
            plan_from_visibility(
                &references(),
                &["refs/heads/main".to_owned()],
                &visibility(),
                &request,
                10,
            )
            .expect("fallback decision")
            .is_none()
        );
    }
}

#[test]
fn traversal_queue_keeps_only_context_that_changes_selection() {
    use gix_object::Kind::{Commit, Tree};
    fn item(kind: gix_object::Kind, depth: u32, tree_depth: u32, path: &[u8]) -> QueueItem {
        QueueItem {
            oid: oid('1'),
            depth: TraversalDepth::Absolute(depth),
            tree_depth,
            path: path.to_vec(),
            follow_children: true,
            known_kind: Some(kind),
        }
    }
    let unfiltered = UploadPackRequest::default();
    let shallow_update = UploadPackRequest {
        shallow: vec![oid('9')],
        deepen: Some(100),
        ..UploadPackRequest::default()
    };
    let tree_depth = UploadPackRequest {
        filter: UploadPackFilter::TreeDepth(2),
        ..UploadPackRequest::default()
    };
    let sparse = UploadPackRequest {
        filter: UploadPackFilter::Combine(vec![
            UploadPackFilter::BlobNone,
            UploadPackFilter::Sparse { oid: oid('8') },
        ]),
        ..UploadPackRequest::default()
    };
    // Each case queues one object twice in different contexts and counts
    // the entries the traversal walks.
    let cases = [
        // A commit reached along two merge paths is walked once unless a
        // shallow update reads its distance.
        (
            &unfiltered,
            item(Commit, 1, 0, b""),
            item(Commit, 2, 0, b""),
            1,
        ),
        (
            &tree_depth,
            item(Commit, 1, 0, b""),
            item(Commit, 2, 0, b""),
            1,
        ),
        (&sparse, item(Commit, 1, 0, b""), item(Commit, 2, 0, b""), 1),
        (
            &shallow_update,
            item(Commit, 1, 0, b""),
            item(Commit, 2, 0, b""),
            2,
        ),
        // Trees never read commit distances.
        (
            &shallow_update,
            item(Tree, 1, 0, b""),
            item(Tree, 2, 0, b""),
            1,
        ),
        // Tree depth matters only to tree:<depth>, and paths only to sparse.
        (
            &tree_depth,
            item(Tree, 0, 1, b"a"),
            item(Tree, 0, 2, b"a"),
            2,
        ),
        (
            &tree_depth,
            item(Tree, 0, 1, b"a"),
            item(Tree, 0, 1, b"b"),
            1,
        ),
        (&sparse, item(Tree, 0, 1, b"a"), item(Tree, 0, 1, b"b"), 2),
        (&sparse, item(Tree, 0, 1, b"a"), item(Tree, 0, 2, b"a"), 1),
    ];
    for (case, (request, first, second, entries)) in cases.into_iter().enumerate() {
        let context = QueueContext::for_request(request);
        let mut queue = VecDeque::new();
        let mut queued = HashSet::new();
        for item in [first, second] {
            enqueue(item, &mut queue, &mut queued, 10, context).expect("queue bound");
        }
        assert_eq!(queue.len(), entries, "case {case}");
    }
}

#[test]
fn shallow_closure_index_only_handles_single_fresh_unfiltered_fetches() {
    let supported = UploadPackRequest {
        wants: vec![oid('1')],
        deepen: Some(100),
        ..UploadPackRequest::default()
    };
    assert!(shallow_closure_request_supported(&supported));

    let include_tags = UploadPackRequest {
        wants: vec![oid('1')],
        deepen: Some(100),
        include_tags: true,
        ..UploadPackRequest::default()
    };
    assert!(shallow_closure_request_supported(&include_tags));

    for request in [
        UploadPackRequest {
            wants: vec![oid('1'), oid('2')],
            deepen: Some(100),
            ..UploadPackRequest::default()
        },
        UploadPackRequest {
            wants: vec![oid('1')],
            deepen: Some(100),
            filter: UploadPackFilter::BlobNone,
            ..UploadPackRequest::default()
        },
        UploadPackRequest {
            wants: vec![oid('1')],
            deepen: Some(100),
            shallow: vec![oid('2')],
            ..UploadPackRequest::default()
        },
    ] {
        assert!(!shallow_closure_request_supported(&request));
    }
}

fn shallow_fetch(
    references: &[RepositoryRef],
    visible_ref_names: &[&str],
    request: &UploadPackRequest,
) -> Option<NativeFetch> {
    let names = visible_ref_names
        .iter()
        .map(|name| (*name).to_owned())
        .collect::<Vec<_>>();
    native_fetch_selection(references, &visibility(), &names, request)
}

#[test]
fn native_fetch_selection_takes_fresh_depth_and_filter_clones() {
    let clone = UploadPackRequest {
        wants: vec![oid('1')],
        ..UploadPackRequest::default()
    };
    let selected = |request: UploadPackRequest| {
        shallow_fetch(&references(), &["refs/heads/main"], &request)
            .map(|fetch| (fetch.deepen, fetch.filter))
    };
    assert_eq!(
        selected(UploadPackRequest {
            deepen: Some(100),
            ..clone.clone()
        }),
        Some((Some(100), None))
    );
    assert_eq!(
        selected(UploadPackRequest {
            filter: UploadPackFilter::BlobNone,
            ..clone.clone()
        }),
        Some((None, Some("blob:none".to_owned())))
    );
    assert_eq!(
        selected(UploadPackRequest {
            deepen: Some(2),
            filter: UploadPackFilter::Combine(vec![
                UploadPackFilter::BlobNone,
                UploadPackFilter::TreeDepth(1),
            ]),
            ..clone.clone()
        }),
        Some((Some(2), Some("combine:blob:none+tree:1".to_owned())))
    );

    let sparse = UploadPackFilter::Sparse { oid: oid('1') };
    for (case, request) in [
        ("unconstrained clone", clone.clone()),
        (
            "zero depth",
            UploadPackRequest {
                deepen: Some(0),
                ..clone.clone()
            },
        ),
        (
            "sparse filter",
            UploadPackRequest {
                filter: sparse.clone(),
                ..clone.clone()
            },
        ),
        (
            "combined sparse filter",
            UploadPackRequest {
                filter: UploadPackFilter::Combine(vec![UploadPackFilter::BlobNone, sparse]),
                ..clone.clone()
            },
        ),
        (
            "hidden want",
            UploadPackRequest {
                wants: vec![oid('2')],
                deepen: Some(1),
                ..clone.clone()
            },
        ),
        (
            "deepen-since",
            UploadPackRequest {
                deepen_since: Some(1),
                ..clone.clone()
            },
        ),
    ] {
        assert_eq!(selected(request), None, "{case}");
    }
}

#[test]
fn shallow_fetch_selection_keeps_only_visible_negotiation_inputs() {
    let request = UploadPackRequest {
        wants: vec![oid('1')],
        haves: vec![oid('3'), oid('2'), oid('3')],
        shallow: vec![oid('2'), oid('3')],
        ..UploadPackRequest::default()
    };

    let selection = shallow_fetch(&references(), &["refs/heads/main"], &request)
        .expect("visible shallow negotiation");

    assert_eq!(
        (selection.common_haves, selection.shallow),
        (vec![oid('3')], vec![oid('3')])
    );
}

#[test]
fn shallow_fetch_selection_includes_only_visible_annotated_tags() {
    let mut references = references();
    for (name, target) in [("refs/tags/v1", '4'), ("refs/tags/hidden", '5')] {
        references.push(RepositoryRef {
            name: name.to_owned(),
            target: oid(target),
            peeled: Some(oid('1')),
        });
    }
    let request = UploadPackRequest {
        wants: vec![oid('1')],
        haves: vec![oid('3')],
        shallow: vec![oid('3')],
        include_tags: true,
        ..UploadPackRequest::default()
    };

    let selection = shallow_fetch(&references, &["refs/heads/main", "refs/tags/v1"], &request)
        .expect("visible shallow negotiation");

    assert_eq!(
        selection
            .included_tags
            .iter()
            .map(|tag| (tag.target, tag.peeled))
            .collect::<Vec<_>>(),
        vec![(oid('4'), oid('1'))]
    );
}

#[test]
fn shallow_fetch_selection_leaves_other_requests_to_the_planner() {
    let shallow_fetch_request = UploadPackRequest {
        wants: vec![oid('1')],
        haves: vec![oid('3')],
        shallow: vec![oid('3')],
        ..UploadPackRequest::default()
    };
    let cases = [
        (
            "not shallow",
            UploadPackRequest {
                shallow: Vec::new(),
                ..shallow_fetch_request.clone()
            },
        ),
        (
            "no haves",
            UploadPackRequest {
                haves: Vec::new(),
                ..shallow_fetch_request.clone()
            },
        ),
        (
            "deepen",
            UploadPackRequest {
                deepen: Some(1),
                ..shallow_fetch_request.clone()
            },
        ),
        (
            "deepen-since",
            UploadPackRequest {
                deepen_since: Some(1),
                ..shallow_fetch_request.clone()
            },
        ),
        (
            "deepen-not",
            UploadPackRequest {
                deepen_not: vec!["refs/heads/main".to_owned()],
                ..shallow_fetch_request.clone()
            },
        ),
        (
            "deepen-relative",
            UploadPackRequest {
                deepen_relative: true,
                ..shallow_fetch_request.clone()
            },
        ),
        (
            "filter",
            UploadPackRequest {
                filter: UploadPackFilter::BlobNone,
                ..shallow_fetch_request.clone()
            },
        ),
        (
            "hidden want",
            UploadPackRequest {
                wants: vec![oid('1'), oid('2')],
                ..shallow_fetch_request.clone()
            },
        ),
        (
            "only hidden haves",
            UploadPackRequest {
                haves: vec![oid('2')],
                ..shallow_fetch_request.clone()
            },
        ),
        (
            "only hidden boundaries",
            UploadPackRequest {
                shallow: vec![oid('2')],
                ..shallow_fetch_request.clone()
            },
        ),
    ];

    let selected = cases
        .iter()
        .filter(|(_, request)| {
            shallow_fetch(&references(), &["refs/heads/main"], request).is_some()
        })
        .map(|(name, _)| *name)
        .collect::<Vec<_>>();

    assert!(selected.is_empty(), "selected: {selected:?}");
}

#[test]
fn shallow_closure_include_tags_requires_complete_visible_tag_objects() {
    let selected = [oid('1')];
    let lightweight = RepositoryRef {
        name: "refs/tags/lightweight".to_owned(),
        target: oid('1'),
        peeled: Some(oid('1')),
    };
    assert!(shallow_closure_tags_are_complete(
        &[lightweight],
        &["refs/tags/lightweight".to_owned()],
        &selected,
    ));

    let annotated = RepositoryRef {
        name: "refs/tags/annotated".to_owned(),
        target: oid('2'),
        peeled: Some(oid('1')),
    };
    assert!(!shallow_closure_tags_are_complete(
        std::slice::from_ref(&annotated),
        &["refs/tags/annotated".to_owned()],
        &selected,
    ));
    assert!(shallow_closure_tags_are_complete(
        &[annotated],
        &["refs/tags/annotated".to_owned()],
        &[oid('3')],
    ));

    let unpeeled = RepositoryRef {
        name: "refs/tags/unpeeled".to_owned(),
        target: oid('2'),
        peeled: None,
    };
    assert!(!shallow_closure_tags_are_complete(
        &[unpeeled],
        &["refs/tags/unpeeled".to_owned()],
        &selected,
    ));
}

#[test]
fn catalog_filter_supports_kind_only_combinations_and_rejects_contextual_filters() {
    assert!(UploadPackFilter::BlobNone.is_catalog_exact());
    assert!(UploadPackFilter::TreeDepth(0).is_catalog_exact());
    assert!(UploadPackFilter::ObjectType(UploadPackObjectType::Tree,).is_catalog_exact());
    assert!(
        UploadPackFilter::Combine(vec![
            UploadPackFilter::BlobNone,
            UploadPackFilter::ObjectType(UploadPackObjectType::Tree),
        ])
        .is_catalog_exact()
    );
    assert!(!UploadPackFilter::BlobLimit(1024).is_catalog_exact());
    assert!(!UploadPackFilter::TreeDepth(1).is_catalog_exact());
    assert!(!UploadPackFilter::Sparse { oid: oid('7') }.is_catalog_exact());
}

#[test]
fn catalog_filter_keeps_explicit_wants_and_matches_catalogued_kinds() {
    let filter = UploadPackFilter::BlobNone;
    let root = oid('1');
    let blob = oid('3');
    let roots = HashSet::from([root]);
    let planned = [
        (root, gix_object::Kind::Commit),
        (blob, gix_object::Kind::Blob),
    ]
    .into_iter()
    .filter_map(|(oid, kind)| {
        (roots.contains(&oid) || catalog_filter_accepts(&filter, kind)).then_some(oid)
    })
    .collect::<Vec<_>>();

    assert_eq!(planned, [root]);
    assert!(catalog_filter_accepts(
        &UploadPackFilter::ObjectType(UploadPackObjectType::Blob),
        gix_object::Kind::Blob
    ));
    assert!(!catalog_filter_accepts(
        &UploadPackFilter::ObjectType(UploadPackObjectType::Blob),
        gix_object::Kind::Tree
    ));
    let without_trees = [
        gix_object::Kind::Commit,
        gix_object::Kind::Tag,
        gix_object::Kind::Tree,
        gix_object::Kind::Blob,
    ]
    .map(|kind| catalog_filter_accepts(&UploadPackFilter::TreeDepth(0), kind));
    assert_eq!(without_trees, [true, true, false, false]);
    assert!(catalog_filter_accepts(
        &UploadPackFilter::ObjectType(UploadPackObjectType::Commit),
        gix_object::Kind::Tag
    ));
}

#[test]
fn a_tip_goes_by_the_first_visible_ref_that_has_it() {
    let reference = |name: &str, target| RepositoryRef {
        name: name.to_owned(),
        target,
        peeled: None,
    };
    let references = [
        reference("refs/heads/hidden", oid('1')),
        reference("refs/heads/main", oid('1')),
        reference("refs/heads/other", oid('1')),
        reference("refs/heads/secret", oid('2')),
    ];
    let visible = ["refs/heads/main", "refs/heads/other"].map(str::to_owned);
    assert_eq!(
        visible_tips(&references, &visible),
        HashMap::from([(oid('1'), "refs/heads/main")])
    );
}

#[test]
fn a_filter_leaves_out_neither_wants_nor_what_wanted_tags_name() {
    let tag = |name: &str, target, peeled| RepositoryRef {
        name: name.to_owned(),
        target,
        peeled: Some(peeled),
    };
    let references = [
        tag("refs/tags/wanted", oid('1'), oid('2')),
        tag("refs/tags/other", oid('3'), oid('4')),
    ];
    assert_eq!(
        explicit_objects(&references, &[oid('1'), oid('5')]),
        HashSet::from([oid('1'), oid('2'), oid('5')])
    );
}

#[test]
fn ordinal_metadata_filter_keeps_roots_and_selected_kinds() {
    let filter = UploadPackFilter::BlobNone;
    let selected = catalog_filter_ordinals(
        &filter,
        &HashSet::from([0]),
        [
            (
                0,
                GitObjectMetadata {
                    kind: Some(GitObjectKind::Blob),
                    ..Default::default()
                },
            ),
            (
                1,
                GitObjectMetadata {
                    kind: Some(GitObjectKind::Tree),
                    ..Default::default()
                },
            ),
            (
                2,
                GitObjectMetadata {
                    kind: Some(GitObjectKind::Blob),
                    ..Default::default()
                },
            ),
        ],
    );

    assert_eq!(selected, [0, 1]);
}

#[test]
fn visibility_plan_adds_only_visible_tags_peeled_to_selected_objects() {
    let references = vec![
        RepositoryRef {
            name: "refs/heads/main".to_owned(),
            target: oid('1'),
            peeled: None,
        },
        RepositoryRef {
            name: "refs/tags/release".to_owned(),
            target: oid('4'),
            peeled: Some(oid('3')),
        },
        RepositoryRef {
            name: "refs/tags/unrelated".to_owned(),
            target: oid('5'),
            peeled: Some(oid('2')),
        },
        RepositoryRef {
            name: "refs/tags/hidden".to_owned(),
            target: oid('6'),
            peeled: Some(oid('3')),
        },
    ];
    let proof = GitVisibilityIndex::new(
        7,
        "a".repeat(64),
        "b".repeat(64),
        [
            (
                "refs/heads/main".to_owned(),
                vec![oid('1').to_string(), oid('3').to_string()],
            ),
            (
                "refs/tags/release".to_owned(),
                vec![oid('3').to_string(), oid('4').to_string()],
            ),
            (
                "refs/tags/unrelated".to_owned(),
                vec![oid('2').to_string(), oid('5').to_string()],
            ),
            (
                "refs/tags/hidden".to_owned(),
                vec![oid('3').to_string(), oid('6').to_string()],
            ),
        ]
        .into_iter()
        .collect(),
    )
    .expect("valid visibility proof");
    let request = UploadPackRequest {
        wants: vec![oid('1')],
        include_tags: true,
        ..UploadPackRequest::default()
    };
    let plan = plan_from_visibility(
        &references,
        &[
            "refs/heads/main".to_owned(),
            "refs/tags/release".to_owned(),
            "refs/tags/unrelated".to_owned(),
        ],
        &proof,
        &request,
        10,
    )
    .expect("valid visibility closure")
    .expect("fresh include-tag fetch should use the visibility plan");

    assert_eq!(plan.object_ids, [oid('1'), oid('3'), oid('4')]);
    assert!(plan.include_tags);
}

#[test]
fn visibility_plan_enforces_the_operation_object_bound() {
    let request = UploadPackRequest {
        wants: vec![oid('1')],
        ..UploadPackRequest::default()
    };
    let error = plan_from_visibility(
        &references(),
        &["refs/heads/main".to_owned()],
        &visibility(),
        &request,
        1,
    )
    .expect_err("two-object closure must exceed a one-object operation bound");

    assert!(matches!(
        error,
        RemoteGitError::LimitExceeded {
            actual: 2,
            maximum: 1,
            ..
        }
    ));
}

#[test]
fn visibility_plan_rejects_a_closure_missing_its_ref_target() {
    let proof = GitVisibilityIndex::new(
        7,
        "a".repeat(64),
        "b".repeat(64),
        [("refs/heads/main".to_owned(), vec![oid('3').to_string()])]
            .into_iter()
            .collect(),
    )
    .expect("valid visibility proof");
    let request = UploadPackRequest {
        wants: vec![oid('1')],
        ..UploadPackRequest::default()
    };
    let error = plan_from_visibility(
        &references(),
        &["refs/heads/main".to_owned()],
        &proof,
        &request,
        10,
    )
    .expect_err("a visibility closure must contain its exact ref target");

    assert!(matches!(error, RemoteGitError::RepositoryState { .. }));
}

#[tokio::test]
async fn visibility_plan_does_not_treat_shallow_haves_as_complete_closures() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let mut base = Manifest::default_for_repo("refs/heads/main");
    base.generation = 1;
    base.pack_index_hash = "a".repeat(64);
    base.refs
        .insert("refs/heads/main".to_owned(), oid('1').to_string());
    base.seal_git_validation();
    let base_index = GitVisibilityIndex::new(
        base.generation,
        &base.pack_index_hash,
        &base.git_validation_digest,
        BTreeMap::from([(
            "refs/heads/main".to_owned(),
            vec![oid('1').to_string(), oid('2').to_string()],
        )]),
    )
    .expect("base visibility");
    upload_if_absent(&store, &router, &base_index)
        .await
        .expect("upload base visibility");
    let old = BTreeSet::from([oid('1').to_string(), oid('2').to_string()]);
    let new = BTreeSet::from([
        oid('1').to_string(),
        oid('2').to_string(),
        oid('3').to_string(),
        oid('4').to_string(),
    ]);
    let evidence = crab_metadata::git_visibility::GitVisibilityEdit::delta(
        Some(oid('1').to_string()),
        oid('3').to_string(),
        &old,
        &new,
    );
    let evidence_hash = upload_edit(&store, &router, &evidence)
        .await
        .expect("upload transition evidence");
    let edits = [RefJournalEdit {
        ref_name: "refs/heads/main".to_owned(),
        old_oid: Some(oid('1').to_string()),
        new_oid: Some(oid('3').to_string()),
        peeled_oid: None,
        lock_holder: None,
        visibility_evidence_hash: Some(evidence_hash),
    }];
    let refs = BTreeMap::from([("refs/heads/main".to_owned(), oid('3').to_string())]);
    let mut current = base.clone();
    current.generation = 2;
    current.pack_index_hash = "c".repeat(64);
    current.refs.clone_from(&refs);
    current.seal_git_validation();
    let visibility = compact_journal_edits(
        &store,
        &router,
        &base,
        &edits,
        current.generation,
        &current.pack_index_hash,
        &current.git_validation_digest,
        &refs,
    )
    .await
    .expect("compact transition")
    .expect("complete evidence");
    let request = UploadPackRequest {
        wants: vec![oid('3')],
        haves: vec![oid('1'), oid('f')],
        // The client has the boundary object, not every object reachable through its
        // parents. A visibility difference would omit side histories required by Git.
        shallow: vec![oid('1')],
        ..UploadPackRequest::default()
    };

    let plan = plan_from_visibility(
        &[RepositoryRef {
            name: "refs/heads/main".to_owned(),
            target: oid('3'),
            peeled: None,
        }],
        &["refs/heads/main".to_owned()],
        &visibility,
        &request,
        10,
    )
    .expect("fallback decision");

    assert!(plan.is_none());
}

#[test]
fn oid_admission_accepts_visible_and_shared_objects() {
    let proof = visibility();
    authorize_wants(
        &proof,
        &["refs/heads/main".to_owned()],
        &[oid('1'), oid('3')],
    )
    .expect("visible and shared objects are authorized");
}

#[test]
fn oid_admission_rejects_hidden_only_and_unknown_objects() {
    let proof = visibility();
    let error = authorize_wants(&proof, &["refs/heads/main".to_owned()], &[oid('2')])
        .expect_err("hidden-only object must not be authorized");
    assert!(error.to_string().contains("outside the visible generation"));

    assert!(authorize_wants(&proof, &["refs/heads/main".to_owned()], &[oid('f')]).is_err());
}

#[test]
fn traversal_admission_rejects_an_unproven_batch_before_reader_access() {
    let proof = visibility();
    let batch = [
        QueueItem {
            oid: oid('1'),
            depth: TraversalDepth::Absolute(0),
            tree_depth: 0,
            path: Vec::new(),
            follow_children: true,
            known_kind: None,
        },
        QueueItem {
            oid: oid('2'),
            depth: TraversalDepth::Absolute(0),
            tree_depth: 0,
            path: Vec::new(),
            follow_children: true,
            known_kind: None,
        },
    ];
    let error = admit_batch(&proof, &["refs/heads/main".to_owned()], &batch)
        .expect_err("an unproven traversal child must be denied");
    assert!(matches!(error, RemoteGitError::AuthorizationDenied));
}

#[test]
fn traversal_queue_rejects_objects_beyond_the_operation_bound() {
    let mut queue = VecDeque::new();
    let mut queued = HashSet::new();
    enqueue(
        QueueItem {
            oid: oid('1'),
            depth: TraversalDepth::Absolute(0),
            tree_depth: 0,
            path: Vec::new(),
            follow_children: true,
            known_kind: None,
        },
        &mut queue,
        &mut queued,
        1,
        QueueContext::default(),
    )
    .expect("first object fits the bound");
    let error = enqueue(
        QueueItem {
            oid: oid('2'),
            depth: TraversalDepth::Absolute(0),
            tree_depth: 0,
            path: Vec::new(),
            follow_children: true,
            known_kind: None,
        },
        &mut queue,
        &mut queued,
        1,
        QueueContext::default(),
    )
    .expect_err("second object must exceed the bound");
    assert!(matches!(error, RemoteGitError::LimitExceeded { .. }));
}

#[test]
fn path_independent_filters_deduplicate_shared_objects() {
    let mut queue = VecDeque::new();
    let mut queued = HashSet::new();
    for path in [b"first/path".as_slice(), b"second/path".as_slice()] {
        enqueue(
            QueueItem {
                oid: oid('1'),
                depth: TraversalDepth::Absolute(0),
                tree_depth: 2,
                path: path.to_vec(),
                follow_children: false,
                known_kind: Some(gix_object::Kind::Blob),
            },
            &mut queue,
            &mut queued,
            1,
            QueueContext::default(),
        )
        .expect("shared object should be queued once");
    }
    assert_eq!(queue.len(), 1);
    assert_eq!(queued.len(), 1);
}

#[test]
fn parses_and_canonicalizes_supported_filter_forms() {
    let oid = "0123456789012345678901234567890123456789";
    let cases = [
        ("blob:none", "blob:none"),
        ("blob:limit=1m", "blob:limit=1048576"),
        ("object:type=tree", "object:type=tree"),
        ("tree:2", "tree:2"),
        (
            "sparse:oid=0123456789012345678901234567890123456789",
            "sparse:oid=0123456789012345678901234567890123456789",
        ),
        ("combine:blob%3Anone+tree%3A2", "combine:blob:none+tree:2"),
    ];
    for (spec, canonical) in cases {
        assert_eq!(
            parse_upload_pack_filter(spec)
                .expect("supported filter should parse")
                .canonical_spec(),
            canonical,
            "filter {spec}"
        );
    }
    assert_eq!(oid.len(), 40);
}

#[test]
fn blob_limit_omits_blobs_at_the_limit() {
    let item = QueueItem {
        oid: oid('1'),
        depth: TraversalDepth::Absolute(0),
        tree_depth: 0,
        path: Vec::new(),
        follow_children: false,
        known_kind: Some(gix_object::Kind::Blob),
    };
    let sparse_matchers = SparseMatchers {
        patterns: HashMap::new(),
    };

    assert!(filter_accepts_metadata(
        &UploadPackFilter::BlobLimit(4),
        gix_object::Kind::Blob,
        3,
        &item,
        &sparse_matchers,
    ));
    assert!(!filter_accepts_metadata(
        &UploadPackFilter::BlobLimit(4),
        gix_object::Kind::Blob,
        4,
        &item,
        &sparse_matchers,
    ));
}

#[test]
fn known_filtered_blob_is_rejected_without_reading_its_size() {
    let item = QueueItem {
        oid: oid('1'),
        depth: TraversalDepth::Absolute(0),
        tree_depth: 2,
        path: b"vendor/archive.bin".to_vec(),
        follow_children: false,
        known_kind: Some(gix_object::Kind::Blob),
    };
    let sparse_matchers = SparseMatchers {
        patterns: HashMap::new(),
    };

    assert!(filter_rejects_known_blob_without_size(
        &UploadPackFilter::BlobNone,
        &item,
        &sparse_matchers,
    ));
    assert!(filter_rejects_known_blob_without_size(
        &UploadPackFilter::ObjectType(UploadPackObjectType::Commit),
        &item,
        &sparse_matchers,
    ));
    assert!(filter_rejects_known_blob_without_size(
        &UploadPackFilter::Combine(vec![
            UploadPackFilter::BlobLimit(1),
            UploadPackFilter::BlobNone,
        ]),
        &item,
        &sparse_matchers,
    ));
    assert!(!filter_rejects_known_blob_without_size(
        &UploadPackFilter::BlobLimit(1),
        &item,
        &sparse_matchers,
    ));
    assert!(!filter_rejects_known_blob_without_size(
        &UploadPackFilter::ObjectType(UploadPackObjectType::Blob),
        &item,
        &sparse_matchers,
    ));
}

#[tokio::test]
async fn tree_gitlinks_are_not_dereferenced_as_superproject_objects() {
    let mut tree_data = b"160000 submodule\0".to_vec();
    tree_data.extend_from_slice(&[7; 20]);
    let object = RemoteGitObject {
        oid: oid('1'),
        kind: gix_object::Kind::Tree,
        data: bytes::Bytes::from(tree_data),
        chain: None,
    };
    let item = QueueItem {
        oid: oid('1'),
        depth: TraversalDepth::Absolute(0),
        tree_depth: 0,
        path: Vec::new(),
        follow_children: true,
        known_kind: Some(gix_object::Kind::Tree),
    };
    let mut queue = VecDeque::new();
    let mut queued = HashSet::new();
    let mut shallow = HashSet::new();
    let mut unshallow = HashSet::new();
    enqueue_children(
        &object,
        &item,
        &UploadPackRequest::default(),
        10,
        &HashSet::new(),
        None,
        &HashSet::new(),
        &SparseMatchers {
            patterns: HashMap::new(),
        },
        &mut queue,
        &mut queued,
        &mut shallow,
        &mut unshallow,
        &CancellationToken::new(),
        QueueContext::default(),
    )
    .await
    .expect("gitlink traversal should succeed without a submodule object");
    assert!(queue.is_empty());
}

#[test]
fn rejects_unbounded_or_unknown_filter_forms() {
    for spec in [
        "",
        "blob:depth=1",
        "blob:limit=1t",
        "tree:-1",
        "object:type=unknown",
        "sparse:oid=0123",
        "combine:",
        "combine:blob%3Anone+",
        "combine:blob%3A%zz",
    ] {
        assert!(
            parse_upload_pack_filter(spec).is_err(),
            "filter {spec} must be rejected"
        );
    }
}

#[test]
fn sparse_directory_pattern_matches_descendant_files() {
    let mut search = gix_ignore::Search::default();
    search.add_patterns_buffer(
        b"nested/\n!nested/third.txt\n",
        "sparse-checkout",
        None,
        gix_ignore::search::Ignore::default(),
    );
    let oid = oid('1');
    let sparse_matchers = SparseMatchers {
        patterns: [(oid, search)].into_iter().collect(),
    };
    assert!(
        sparse_path_matches(&sparse_matchers, &oid, b"nested/other.txt"),
        "nested/ must match a descendant"
    );
    assert!(!sparse_path_matches(
        &sparse_matchers,
        &oid,
        b"nested/third.txt"
    ));
    assert!(!sparse_path_matches(&sparse_matchers, &oid, b"normal.bin"));
}
