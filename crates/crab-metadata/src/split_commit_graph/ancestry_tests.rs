use super::*;

#[test]
fn membership_storage_growth_is_bounded_for_linear_branch_and_merge_shapes() {
    for shape in 0..4 {
        let mut previous = None;
        for count in [1_000, 2_000, 4_000, 8_000] {
            let records = (0..count)
                .map(|i| {
                    let parents = match shape {
                        0 if i > 0 => vec![i - 1],
                        1 if i >= 8 => vec![i - 8],
                        2 if i >= 2 => vec![(i / 2 - 1) * 2, (i / 2 - 1) * 2 + 1],
                        _ => Vec::new(),
                    };
                    CommitGraphRecord {
                        oid: [0; 20],
                        tree_oid: [0; 20],
                        commit_time: 0,
                        corrected_generation: 0,
                        parents,
                    }
                })
                .collect();
            let index = Index::build(
                &[],
                Vec::new(),
                &[CommitGraphLayer {
                    base_ordinal: 0,
                    records,
                }],
                u64::MAX,
            )
            .unwrap();
            let bytes = index
                .first_use
                .keys()
                .map(|hash| index.nodes[hash].encode().len() + 36)
                .sum::<usize>()
                + index.roots.len() * 45;
            if let Some(previous) = previous {
                assert!(
                    bytes <= previous * 3,
                    "shape {shape}, count {count}: {bytes} > 3 * {previous}"
                );
            }
            previous = Some(bytes);
        }
    }
}

#[test]
fn sets_that_cannot_be_stored_end_the_build_before_its_last_commits() {
    let mut records = (0..1_000_u32)
        .map(|ordinal| CommitGraphRecord {
            oid: [0; 20],
            tree_oid: [0; 20],
            commit_time: 0,
            corrected_generation: 0,
            parents: ordinal.checked_sub(1).into_iter().collect(),
        })
        .collect::<Vec<_>>();
    // A build that comes to this commit fails with another error.
    records.last_mut().unwrap().parents = vec![u32::MAX];
    let layers = [CommitGraphLayer {
        base_ordinal: 0,
        records,
    }];
    let built = Index::build(&[], Vec::new(), &layers, 100 * LEAST_NODE_BYTES);
    assert!(matches!(built, Err(MetadataError::CommitGraphSize { .. })));
}

#[test]
fn a_small_append_reads_few_of_the_stored_sets() {
    let record = |ordinal: u32| {
        let mut oid = [0; 20];
        oid[..4].copy_from_slice(&ordinal.to_be_bytes());
        CommitGraphRecord {
            oid,
            tree_oid: [0; 20],
            commit_time: 0,
            corrected_generation: 0,
            parents: ordinal.checked_sub(1).into_iter().collect(),
        }
    };
    let count = 4_000;
    let mut layers = vec![CommitGraphLayer {
        base_ordinal: 0,
        records: (0..count).map(record).collect(),
    }];
    let sets = Index::build(&[], Vec::new(), &layers, u64::MAX).unwrap();
    let (bytes, pages) = super::super::paged::encode_layer(&layers[0], &sets).unwrap();
    let reference = CommitGraphLayerRef {
        hash: String::new(),
        path: String::new(),
        base_ordinal: 0,
        commit_count: count,
        bytes: bytes.len() as u64,
        pages: Some(pages),
    };
    layers.push(CommitGraphLayer {
        base_ordinal: count,
        records: vec![record(count)],
    });

    let appended = Index::build(&[reference], vec![bytes.into()], &layers, u64::MAX).unwrap();

    // `nodes` has every set that the append read or made.
    let (used, stored) = (appended.nodes.len(), sets.nodes.len());
    assert!(used < 32, "used {used} of {stored} stored sets");
}

#[test]
fn ancestry_nodes_reject_invalid_intervals_and_noncanonical_branch_shapes() {
    let left = Node::new(0, 0, None).reference;
    let right = Node::new(1, 0, None).reference;
    let reducible = Node::new(0, 1, Some([left, right]));
    let mut invalid = left.encode();
    invalid[36] = 33;
    assert!(Reference::decode(&invalid, "invalid").is_err());
    assert!(Node::decode(&reducible.encode(), reducible.reference, "reducible").is_err());
    let overlapping = Node::new(0, 1, Some([left, left]));
    assert!(Node::decode(&overlapping.encode(), overlapping.reference, "overlapping").is_err());
}

proptest::proptest! {
    #[test]
    fn persistent_sets_match_dags_with_arbitrary_distant_parent_edges(edges in proptest::collection::vec(proptest::collection::vec(0u16..u16::MAX, 0..5), 1..60)) {
        let records = edges.iter().enumerate().map(|(i, edges)| CommitGraphRecord {
            oid:[0;20], tree_oid:[0;20], commit_time:0, corrected_generation:0,
            parents: if i == 0 { Vec::new() } else { edges.iter().map(|edge| u32::from(*edge) % i as u32).collect() },
        }).collect::<Vec<_>>();
        let mut index = Index::build(&[], Vec::new(), &[CommitGraphLayer {base_ordinal:0, records:records.clone()}], u64::MAX).unwrap();
        for ordinal in 0..records.len() {
            let mut expected=BTreeSet::new(); let mut pending=vec![ordinal as u32];
            while let Some(current)=pending.pop() { if expected.insert(current) { pending.extend(records[current as usize].parents.iter().copied()); } }
            let root = index.roots[ordinal];
            proptest::prop_assert_eq!(index.members(root).unwrap(), expected);
        }
    }

    #[test]
    fn persistent_sets_match_full_dag_walk(selectors in proptest::collection::vec(0u8..8, 1..80)) {
        let records = selectors.iter().enumerate().map(|(i,s)| CommitGraphRecord {
            oid:[0;20],tree_oid:[0;20],commit_time:0,corrected_generation:0,
            parents: [(i>0 && s&1!=0).then_some(i.saturating_sub(1) as u32), (i>1 && s&2!=0).then_some(i.saturating_sub(2) as u32)].into_iter().flatten().collect(),
        }).collect::<Vec<_>>();
        let mut index = Index::build(&[], Vec::new(), &[CommitGraphLayer {base_ordinal:0, records:records.clone()}], u64::MAX).unwrap();
        for ordinal in 0..records.len() {
            let mut expected=BTreeSet::new(); let mut pending=vec![ordinal as u32];
            while let Some(current)=pending.pop() { if expected.insert(current) { pending.extend(records[current as usize].parents.iter().copied()); } }
            let root = index.roots[ordinal];
            proptest::prop_assert_eq!(index.members(root).unwrap(), expected);
        }
    }
}
