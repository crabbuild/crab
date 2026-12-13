use super::*;

#[cfg(feature = "storage")]
#[tokio::test]
async fn commit_graph_byte_budget_rejects_before_excess_body_reads() {
    use object_store::ObjectStoreExt;
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    let observed = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&observed);
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_read_byte_observer(Arc::new(move |bytes| {
            counter.fetch_add(bytes, Ordering::Relaxed);
        }));
    let layout = StoreLayout::new(store.clone(), "bounded-graph".to_owned());
    let (write, expected) = append(None, 1, &[oid(1)], vec![input(1, 10, &[])]);
    upload_split_commit_graph(&store, &layout, &write)
        .await
        .unwrap();
    let descriptor_bytes = write.descriptor_bytes.len() as u64;
    let layer = &write.layers[0];
    let total = descriptor_bytes + layer.bytes.len() as u64;
    for (budget, oversized_layer, expected_read) in [
        (descriptor_bytes - 1, false, 0),
        (total - 1, false, descriptor_bytes),
        (total, true, descriptor_bytes),
    ] {
        if oversized_layer {
            store
                .inner()
                .put(
                    &layout.repo_path(&layer.reference.path),
                    bytes::Bytes::from(vec![b'!'; layer.bytes.len() + 1]).into(),
                )
                .await
                .unwrap();
        }
        observed.store(0, Ordering::Relaxed);
        assert!(
            load_split_commit_graph(&store, &layout, &write.descriptor_hash, budget)
                .await
                .is_err()
        );
        assert_eq!(
            observed.load(Ordering::Relaxed),
            expected_read,
            "budget={budget}, oversized_layer={oversized_layer}"
        );
    }
    upload_split_commit_graph(&store, &layout, &write)
        .await
        .unwrap();
    observed.store(0, Ordering::Relaxed);
    let actual = load_split_commit_graph(&store, &layout, &write.descriptor_hash, total)
        .await
        .unwrap();
    assert_eq!(actual.record(0), expected.record(0));
    assert_eq!(observed.load(Ordering::Relaxed), total);
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn rebuilding_commit_graph_repairs_corrupt_immutable_bytes() {
    use object_store::ObjectStoreExt;
    let store = Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let layout = StoreLayout::new(store.clone(), "repair".to_owned());
    let (write, expected) = append(None, 1, &[oid(1)], vec![input(1, 10, &[])]);
    upload_split_commit_graph(&store, &layout, &write)
        .await
        .unwrap();
    for path in [
        layout.bulk_manifest_path("commit-graph", &write.descriptor_hash),
        layout.repo_path(&write.layers[0].reference.path),
    ] {
        for size in [1, 4096] {
            store
                .inner()
                .put(&path, bytes::Bytes::from(vec![b'!'; size]).into())
                .await
                .unwrap();
            assert!(
                load_split_commit_graph(&store, &layout, &write.descriptor_hash, 1 << 20)
                    .await
                    .is_err()
            );
            upload_split_commit_graph(&store, &layout, &write)
                .await
                .unwrap();
            let actual = load_split_commit_graph(&store, &layout, &write.descriptor_hash, 1 << 20)
                .await
                .unwrap();
            assert_eq!(actual.record(0), expected.record(0));
        }
    }
}

fn oid(value: u8) -> [u8; 20] {
    [value; 20]
}

fn input(value: u8, time: i64, parents: &[u8]) -> CommitGraphInput {
    CommitGraphInput {
        oid: oid(value),
        tree_oid: oid(value.saturating_add(100)),
        commit_time: time,
        parents: parents.iter().copied().map(oid).collect(),
    }
}

fn hash(value: u8) -> String {
    format!("{value:02x}").repeat(32)
}

fn append(
    base: Option<SplitCommitGraph>,
    generation: u64,
    roots: &[[u8; 20]],
    additions: Vec<CommitGraphInput>,
) -> (CommitGraphWrite, SplitCommitGraph) {
    let write = append_split_commit_graph(base, generation, hash(1), hash(2), roots, additions)
        .unwrap()
        .unwrap();
    let descriptor = decode_commit_graph_descriptor(&write.descriptor_bytes, "descriptor").unwrap();
    let layers = descriptor
        .layers
        .iter()
        .map(|reference| {
            let object = write
                .layers
                .iter()
                .find(|object| object.reference.hash == reference.hash)
                .unwrap();
            decode_commit_graph_layer(&object.bytes, &reference.path).unwrap()
        })
        .collect();
    let graph = SplitCommitGraph::new(descriptor, layers).unwrap();
    (write, graph)
}

#[test]
fn hex_traversal_rejects_multibyte_commit_ids() {
    use crate::commit_graph::CommitGraphTraversal;

    let (_, graph) = append(None, 1, &[oid(1)], vec![input(1, 10, &[])]);
    let valid = vec![sha1_hex(&oid(1))];
    for invalid in [
        format!("€{}", "0".repeat(37)),
        format!("0é{}", "0".repeat(37)),
    ] {
        let invalid_ids = vec![invalid.clone()];
        let rejected = [
            !graph.contains_oid(&invalid),
            CommitGraphTraversal::shallow_boundary(&graph, &invalid_ids, 1).is_none(),
            CommitGraphTraversal::reachable_to_boundary(&graph, &invalid_ids, &valid).is_none(),
            CommitGraphTraversal::reachable_to_boundary(&graph, &valid, &invalid_ids).is_none(),
            CommitGraphTraversal::is_reachable_from(&graph, &valid, &invalid).is_none(),
            CommitGraphTraversal::is_reachable_from(&graph, &invalid_ids, &valid[0]).is_none(),
        ];
        assert_eq!(rejected, [true; 6]);
    }
}

#[test]
fn binary_layer_round_trip_preserves_merge_parent_order() {
    let layer = CommitGraphLayer {
        base_ordinal: 2,
        records: vec![CommitGraphRecord {
            oid: oid(3),
            tree_oid: oid(103),
            commit_time: 30,
            corrected_generation: 30,
            parents: vec![1, 0],
        }],
    };
    let bytes = encode_commit_graph_layer(&layer).unwrap();
    assert_eq!(decode_commit_graph_layer(&bytes, "layer").unwrap(), layer);
}

#[test]
fn append_orders_parents_before_children_and_answers_ancestry() {
    let (_, graph) = append(
        None,
        1,
        &[oid(4)],
        vec![
            input(4, 40, &[3]),
            input(2, 20, &[1]),
            input(1, 10, &[]),
            input(3, 30, &[2]),
        ],
    );
    assert_eq!(graph.descriptor.commit_count, 4);
    assert_eq!(graph.is_ancestor(&oid(1), &oid(4)), Some(true));
    assert_eq!(graph.is_ancestor(&oid(4), &oid(1)), Some(false));
    assert_eq!(graph.shallow_boundary(&[oid(4)], 2), Some(vec![oid(3)]));
    let tips = vec![sha1_hex(&oid(4))];
    let boundary =
        crate::commit_graph::CommitGraphTraversal::shallow_boundary(&graph, &tips, 2).unwrap();
    assert_eq!(boundary, [sha1_hex(&oid(3))]);
    assert_eq!(
        crate::commit_graph::CommitGraphTraversal::is_reachable_from(
            &graph,
            &tips,
            &sha1_hex(&oid(1)),
        ),
        Some(true)
    );
}

#[test]
fn append_returns_none_when_parent_closure_is_incomplete() {
    let result = append_split_commit_graph(
        None,
        1,
        hash(1),
        hash(2),
        &[oid(2)],
        vec![input(2, 20, &[1])],
    )
    .unwrap();
    assert!(result.is_none());
}

#[test]
fn rebind_reuses_existing_layer_objects() {
    let (_, graph) = append(None, 1, &[oid(1)], vec![input(1, 10, &[])]);
    let write = rebind_split_commit_graph(&graph, 2, hash(3), hash(4)).unwrap();
    let descriptor = decode_commit_graph_descriptor(&write.descriptor_bytes, "descriptor").unwrap();

    assert!(write.layers.is_empty());
    assert_eq!(descriptor.commit_count, graph.descriptor.commit_count);
    assert_eq!(descriptor.layers, graph.descriptor.layers);
    assert_eq!(descriptor.generation, 2);
}

#[test]
fn geometric_compaction_keeps_layer_count_logarithmic() {
    let mut graph = None;
    let mut objects = HashMap::<String, Vec<u8>>::new();
    for value in 1..=64u8 {
        let additions = vec![input(
            value,
            i64::from(value),
            value.checked_sub(1).filter(|p| *p > 0).as_slice(),
        )];
        let write = append_split_commit_graph(
            graph,
            u64::from(value),
            hash(1),
            hash(2),
            &[oid(value)],
            additions,
        )
        .unwrap()
        .unwrap();
        for object in &write.layers {
            objects.insert(object.reference.hash.clone(), object.bytes.clone());
        }
        let descriptor =
            decode_commit_graph_descriptor(&write.descriptor_bytes, "descriptor").unwrap();
        let layers = descriptor
            .layers
            .iter()
            .map(|reference| {
                decode_commit_graph_layer(&objects[&reference.hash], &reference.path).unwrap()
            })
            .collect();
        let appended = SplitCommitGraph::new(descriptor, layers).unwrap();
        assert_eq!(write.layers.len(), 1, "push rewrites only its tip layer");
        graph = if let Some(compacted) = compact_split_commit_graph(appended.clone()).unwrap() {
            for object in &compacted.layers {
                objects.insert(object.reference.hash.clone(), object.bytes.clone());
            }
            let descriptor =
                decode_commit_graph_descriptor(&compacted.descriptor_bytes, "descriptor").unwrap();
            let layers = descriptor
                .layers
                .iter()
                .map(|reference| {
                    decode_commit_graph_layer(&objects[&reference.hash], &reference.path).unwrap()
                })
                .collect();
            Some(SplitCommitGraph::new(descriptor, layers).unwrap())
        } else {
            Some(appended)
        };
    }
    let graph = graph.unwrap();
    assert_eq!(graph.descriptor.commit_count, 64);
    assert_eq!(graph.layers.len(), 1);
    assert_eq!(graph.is_ancestor(&oid(1), &oid(64)), Some(true));
}

#[test]
fn descriptor_compaction_due_only_when_newest_layer_reaches_older_layer() {
    let descriptor = |counts: &[u32]| CommitGraphDescriptor {
        version: 1,
        commit_ordinal_digest: None,
        generation: 1,
        pack_index_hash: hash(1),
        git_validation_digest: hash(2),
        commit_count: counts.iter().sum(),
        layers: counts
            .iter()
            .enumerate()
            .map(|(index, count)| CommitGraphLayerRef {
                hash: hash(index as u8 + 3),
                path: String::new(),
                base_ordinal: 0,
                commit_count: *count,
                bytes: 1,
                pages: None,
            })
            .collect(),
    };

    assert!(!split_commit_graph_compaction_due(&descriptor(&[])));
    assert!(!split_commit_graph_compaction_due(&descriptor(&[8])));
    assert!(!split_commit_graph_compaction_due(&descriptor(&[8, 4])));
    assert!(split_commit_graph_compaction_due(&descriptor(&[8, 8])));
    assert!(split_commit_graph_compaction_due(&descriptor(&[2, 4, 4])));
}

#[test]
fn rejects_parent_that_is_not_earlier_than_child() {
    let descriptor = CommitGraphDescriptor {
        version: 1,
        commit_ordinal_digest: None,
        generation: 1,
        pack_index_hash: hash(1),
        git_validation_digest: hash(2),
        commit_count: 1,
        layers: vec![CommitGraphLayerRef {
            hash: hash(3),
            path: commit_graph_layer_path(&hash(3)),
            base_ordinal: 0,
            commit_count: 1,
            bytes: 88,
            pages: None,
        }],
    };
    let layer = CommitGraphLayer {
        base_ordinal: 0,
        records: vec![CommitGraphRecord {
            oid: oid(1),
            tree_oid: oid(101),
            commit_time: 1,
            corrected_generation: 1,
            parents: vec![0],
        }],
    };
    assert!(SplitCommitGraph::new(descriptor, vec![layer]).is_err());
}
