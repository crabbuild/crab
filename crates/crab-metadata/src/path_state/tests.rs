use super::*;
use crate::split_commit_graph::{
    CommitGraphDescriptor, CommitGraphLayer, CommitGraphLayerRef, CommitGraphRecord,
};

#[cfg(feature = "storage")]
#[tokio::test]
async fn path_state_upload_admits_all_retained_layers_before_writing() {
    use futures_util::TryStreamExt;
    let graph = graph();
    let input = |n| PathStateInput {
        oid: [n; 20],
        first_parent: (n == 2).then_some([1; 20]),
        author: b"author".to_vec(),
        author_seconds: i64::from(n),
        message: b"change".to_vec(),
        mutations: vec![PathStateMutation {
            path: b"file".to_vec(),
            present: true,
            reset: false,
        }],
    };
    let store =
        crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store.clone(), "bounded-write".to_owned());
    let base = append_path_state(None, &graph, vec![input(1)]).unwrap();
    upload_path_state(&store, &layout, &base, DEFAULT_MAX_PATH_STATE_BYTES)
        .await
        .unwrap();
    let write = append_path_state(Some(base.into_index()), &graph, vec![input(2)]).unwrap();
    let suffix_bytes = write.descriptor_bytes.len() as u64 + write.layers[0].bytes.len() as u64;
    let total_bytes = write.descriptor_bytes.len() as u64
        + write
            .index
            .descriptor
            .layers
            .iter()
            .map(PathStateLayerRef::decoded_bytes)
            .sum::<u64>();
    let before = store
        .inner()
        .list(None)
        .map_ok(|meta| meta.location)
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    let result = upload_path_state(&store, &layout, &write, suffix_bytes).await;
    let after = store
        .inner()
        .list(None)
        .map_ok(|meta| meta.location)
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    let rejected_without_writes = result.is_err() && after == before;
    upload_path_state(&store, &layout, &write, total_bytes)
        .await
        .unwrap();
    let loaded = load_path_state(&store, &layout, &write.descriptor_hash, &graph, total_bytes)
        .await
        .unwrap();
    assert_eq!(
        (rejected_without_writes, loaded == write.index),
        (true, true)
    );
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn path_state_byte_budget_rejects_before_excess_body_reads() {
    use object_store::ObjectStoreExt;
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    let graph = graph();
    let inputs = (1..=2)
        .map(|n| PathStateInput {
            oid: [n; 20],
            first_parent: (n == 2).then_some([1; 20]),
            author: b"author".to_vec(),
            author_seconds: i64::from(n),
            message: b"change".to_vec(),
            mutations: vec![PathStateMutation {
                path: b"file".to_vec(),
                present: true,
                reset: false,
            }],
        })
        .collect();
    let write = append_path_state(None, &graph, inputs).unwrap();
    let observed = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&observed);
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_read_byte_observer(Arc::new(move |bytes| {
            counter.fetch_add(bytes, Ordering::Relaxed);
        }));
    let layout = crab_storage::StoreLayout::new(store.clone(), "bounded-path".to_owned());
    upload_path_state(&store, &layout, &write, DEFAULT_MAX_PATH_STATE_BYTES)
        .await
        .unwrap();
    let descriptor_bytes = write.descriptor_bytes.len() as u64;
    let layer = &write.layers[0];
    let total = descriptor_bytes + layer.reference.decoded_bytes();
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
            load_path_state(&store, &layout, &write.descriptor_hash, &graph, budget)
                .await
                .is_err()
        );
        assert_eq!(
            observed.load(Ordering::Relaxed),
            expected_read,
            "budget={budget}, oversized_layer={oversized_layer}"
        );
    }
    upload_path_state(&store, &layout, &write, DEFAULT_MAX_PATH_STATE_BYTES)
        .await
        .unwrap();
    observed.store(0, Ordering::Relaxed);
    let actual = load_path_state(&store, &layout, &write.descriptor_hash, &graph, total)
        .await
        .unwrap();
    assert_eq!(actual, write.index);
    assert_eq!(
        observed.load(Ordering::Relaxed),
        descriptor_bytes + layer.reference.bytes
    );
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn rebuilding_path_state_repairs_corrupt_immutable_bytes() {
    use object_store::ObjectStoreExt;
    let graph = graph();
    let inputs = (1..=2)
        .map(|n| PathStateInput {
            oid: [n; 20],
            first_parent: (n == 2).then_some([1; 20]),
            author: b"author".to_vec(),
            author_seconds: i64::from(n),
            message: b"change".to_vec(),
            mutations: vec![PathStateMutation {
                path: b"file".to_vec(),
                present: true,
                reset: false,
            }],
        })
        .collect();
    let write = append_path_state(None, &graph, inputs).unwrap();
    let store =
        crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store.clone(), "repair".to_owned());
    upload_path_state(&store, &layout, &write, DEFAULT_MAX_PATH_STATE_BYTES)
        .await
        .unwrap();
    for path in [
        layout.bulk_manifest_path("path-state", &write.descriptor_hash),
        layout.repo_path(&write.layers[0].reference.path),
    ] {
        for size in [1, 4096] {
            store
                .inner()
                .put(&path, bytes::Bytes::from(vec![b'!'; size]).into())
                .await
                .unwrap();
            assert!(
                load_path_state(&store, &layout, &write.descriptor_hash, &graph, 1 << 20)
                    .await
                    .is_err()
            );
            upload_path_state(&store, &layout, &write, DEFAULT_MAX_PATH_STATE_BYTES)
                .await
                .unwrap();
            let actual = load_path_state(&store, &layout, &write.descriptor_hash, &graph, 1 << 20)
                .await
                .unwrap();
            assert_eq!(actual, write.index);
        }
    }
}

fn graph() -> SplitCommitGraph {
    graph_with_commits(2)
}

pub(super) fn graph_with_commits(count: u8) -> SplitCommitGraph {
    let layer = CommitGraphLayer {
        base_ordinal: 0,
        records: (1..=count)
            .map(|n| CommitGraphRecord {
                oid: [n; 20],
                tree_oid: [n + 10; 20],
                commit_time: i64::from(n),
                corrected_generation: u64::from(n),
                parents: if n == 1 {
                    Vec::new()
                } else {
                    vec![u32::from(n - 2)]
                },
            })
            .collect(),
    };
    SplitCommitGraph::new(
        CommitGraphDescriptor {
            version: 1,
            commit_ordinal_digest: None,
            generation: 7,
            pack_index_hash: "a".repeat(64),
            git_validation_digest: "b".repeat(64),
            commit_count: u32::from(count),
            layers: vec![CommitGraphLayerRef {
                hash: "c".repeat(64),
                path: format!("metadata/commit-graph/layers/{}.bin", "c".repeat(64)),
                base_ordinal: 0,
                commit_count: u32::from(count),
                bytes: 24,
                pages: None,
            }],
        },
        vec![layer],
    )
    .expect("graph")
}

fn decode_write(write: &PathStateWrite, graph: &SplitCommitGraph) -> PathStateIndex {
    let descriptor: PathStateDescriptor =
        serde_json::from_slice(&write.descriptor_bytes).expect("descriptor");
    validate_descriptor_shape(&descriptor).expect("descriptor shape");
    let layers = write
        .layers
        .iter()
        .enumerate()
        .map(|(position, object)| {
            let layer = decode_layer(
                &object.bytes,
                &object.reference,
                "layer",
                &mut crate::pages::PageAudit::new(u64::MAX),
            )
            .expect("layer");
            validate_layer(&descriptor, position, &layer, graph).expect("valid layer");
            LayerState::Whole(layer)
        })
        .collect();
    PathStateIndex {
        descriptor,
        layers,
        graph_commits: graph.descriptor.commit_count,
    }
}

#[test]
fn persistent_path_state_resolves_exact_values_without_history_scan() {
    let graph = graph();
    let write = append_path_state(
        None,
        &graph,
        vec![
            PathStateInput {
                oid: [1; 20],
                first_parent: None,
                author: b"Root".to_vec(),
                author_seconds: 1,
                message: b"root".to_vec(),
                mutations: vec![
                    PathStateMutation {
                        path: Vec::new(),
                        present: false,
                        reset: true,
                    },
                    PathStateMutation {
                        path: b"README.md".to_vec(),
                        present: true,
                        reset: false,
                    },
                    PathStateMutation {
                        path: b"src".to_vec(),
                        present: true,
                        reset: false,
                    },
                    PathStateMutation {
                        path: b"src/lib.rs".to_vec(),
                        present: true,
                        reset: false,
                    },
                    PathStateMutation {
                        path: b"raw/\xff.rs".to_vec(),
                        present: true,
                        reset: false,
                    },
                ],
            },
            PathStateInput {
                oid: [2; 20],
                first_parent: Some([1; 20]),
                author: b"Head".to_vec(),
                author_seconds: 2,
                message: b"head".to_vec(),
                mutations: vec![PathStateMutation {
                    path: b"src/lib.rs".to_vec(),
                    present: true,
                    reset: false,
                }],
            },
        ],
    )
    .expect("write");
    let index = decode_write(&write, &graph);
    let summaries = index
        .latest(&graph, &[2; 20], &[b"src/lib.rs", b"src", b"README.md"])
        .expect("latest");
    assert_eq!(
        summaries
            .iter()
            .map(|summary| summary.oid)
            .collect::<Vec<_>>(),
        vec![[2; 20], [1; 20], [1; 20]]
    );
    assert_eq!(
        index
            .latest(&graph, &[2; 20], &[b"raw/\xff.rs"])
            .expect("raw path")[0]
            .oid,
        [1; 20]
    );
}

#[test]
fn checkpoint_append_and_compaction_preserve_all_historical_path_values() {
    let graph = graph_with_commits(40);
    let input = |n| PathStateInput {
        oid: [n; 20],
        first_parent: (n > 1).then(|| [n - 1; 20]),
        author: Vec::new(),
        author_seconds: i64::from(n),
        message: vec![n],
        mutations: if n == 1 {
            vec![
                PathStateMutation {
                    path: b"tree/\xff".to_vec(),
                    present: true,
                    reset: false,
                },
                PathStateMutation {
                    path: b"tree/stable".to_vec(),
                    present: true,
                    reset: false,
                },
            ]
        } else {
            vec![PathStateMutation {
                path: b"tree/\xff".to_vec(),
                present: true,
                reset: false,
            }]
        },
    };
    let complete = append_path_state(None, &graph, (1..=40).map(input).collect())
        .unwrap()
        .into_index();
    let mut base = None;
    let mut prefix_hash = None;
    for n in 1..=40 {
        let index = append_path_state(base, &graph, vec![input(n)])
            .unwrap()
            .into_index();
        let hash = &index.descriptor.layers[0].hash;
        if n == 16 {
            prefix_hash = Some(hash.clone());
        }
        if n > 16 {
            assert_eq!(Some(hash), prefix_hash.as_ref());
        }
        base = Some(index);
    }
    let resumed = base.unwrap();
    assert!(resumed.layers.len() < 40);
    for n in 1..=40 {
        let paths = [b"tree/\xff".as_slice(), b"tree/stable".as_slice()];
        assert_eq!(
            resumed.latest(&graph, &[n; 20], &paths).unwrap(),
            complete.latest(&graph, &[n; 20], &paths).unwrap(),
            "commit {n}"
        );
    }
}

fn edit(n: u8) -> PathStateInput {
    PathStateInput {
        oid: [n; 20],
        first_parent: (n > 1).then(|| [n - 1; 20]),
        author: Vec::new(),
        author_seconds: i64::from(n),
        message: vec![n],
        mutations: vec![PathStateMutation {
            path: format!("tree/{}/file-{n}", n % 3).into_bytes(),
            present: true,
            reset: n.is_multiple_of(5),
        }],
    }
}

#[test]
fn a_merge_gives_the_layer_that_one_append_would_have_written() {
    let graph = graph_with_commits(9);
    let append = |base: &PathStateIndex, commits: std::ops::RangeInclusive<u8>| {
        append_path_state(Some(base.clone()), &graph, commits.map(edit).collect())
            .unwrap()
            .index
    };
    let base = append_path_state(None, &graph, (1..=4).map(edit).collect())
        .unwrap()
        .index;
    let whole = |layer: &LayerState| match layer {
        LayerState::Whole(layer) => layer.clone(),
        #[cfg(feature = "storage")]
        LayerState::Stored(_) => panic!("a write holds all layers"),
    };
    // Appends merge nothing before there are three layers.
    let parts = append(&append(&base, 5..=6), 7..=9);
    let last = whole(&parts.layers[2]);
    let merged = compact_layers(parts.layers[1..2].to_vec(), last, 1).unwrap();
    assert_eq!(merged, whole(&append(&base, 5..=9).layers[1]));
}

/// Appends of a history by the commits and the decoded bytes that each one adds.
struct Appends {
    layers: Vec<PathStateLayerRef>,
    template: PathStateLayerRef,
    added: u64,
    /// Decoded bytes that all merges wrote again.
    rewritten: u64,
}

impl Appends {
    fn new() -> Self {
        let write = append_path_state(None, &graph(), vec![edit(1)]).unwrap();
        Self {
            layers: Vec::new(),
            template: write.layers[0].reference.clone(),
            added: 0,
            rewritten: 0,
        }
    }

    /// Add one layer and return how many bytes of earlier ones it merged.
    fn append(&mut self, commits: u32, bytes: u64) -> u64 {
        let first = compaction_start(&self.layers, commits);
        let merged = self.layers.split_off(first);
        let old = merged
            .iter()
            .map(PathStateLayerRef::decoded_bytes)
            .sum::<u64>();
        self.layers.push(PathStateLayerRef {
            commit_count: commits + merged.iter().map(|layer| layer.commit_count).sum::<u32>(),
            decoded_bytes: Some(old + bytes),
            ..self.template.clone()
        });
        self.added += bytes;
        self.rewritten += old;
        old
    }
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]
    #[test]
    fn appends_keep_few_layers_and_merge_little(
        // Bytes and commits of each append in the parts of a history.
        parts in proptest::collection::vec((16_u32..26, 0_u32..11), 1..5),
    ) {
        let mut appends = Appends::new();
        let share = DEFAULT_MAX_PATH_STATE_BYTES / parts.len() as u64;
        for (part, (bytes, commits)) in parts.into_iter().enumerate() {
            while appends.added < share * (part as u64 + 1) {
                let merged = appends.append(1 << commits, 1 << bytes);
                let layers = appends.layers.len();
                proptest::prop_assert!(layers <= MAX_LAYERS_BEFORE_COMPACTION);
                // Without room for one more layer the last one has to be merged.
                let is_full = layers == MAX_LAYERS_BEFORE_COMPACTION;
                proptest::prop_assert!(merged <= MAX_WHOLE_BYTES || is_full);
            }
        }
        let (rewritten, added) = (appends.rewritten, appends.added);
        proptest::prop_assert!(rewritten <= 6 * added, "{rewritten} of {added} bytes");
    }
}

#[cfg(feature = "storage")]
#[test]
fn an_index_from_a_write_holds_its_newest_layers() {
    let graph = graph_with_commits(3);
    let mut index = append_path_state(None, &graph, vec![edit(1)])
        .unwrap()
        .index;
    for n in 2..=3 {
        index = append_path_state(Some(index), &graph, vec![edit(n)])
            .unwrap()
            .index;
    }
    for layer in &mut index.descriptor.layers {
        layer.decoded_bytes = Some(10);
    }
    let stored = |bytes| {
        let index = index.clone().released(bytes);
        let layers = index.layers.iter();
        layers.map(LayerState::is_stored).collect::<Vec<_>>()
    };
    let expected = [
        [true, true, false],
        [true, false, false],
        [false, false, false],
    ];
    assert_eq!([stored(0), stored(20), stored(30)], expected);
}

#[cfg(feature = "storage")]
#[test]
fn a_layer_is_read_whole_only_if_it_fits_beside_the_others() {
    let graph = graph_with_commits(2);
    let base = append_path_state(None, &graph, vec![edit(1)]).unwrap();
    let write = append_path_state(Some(base.index), &graph, vec![edit(2)]).unwrap();
    let mut index = write.index.released(0);
    let has_room = [MAX_WHOLE_BYTES - 10, MAX_WHOLE_BYTES - 9].map(|bytes| {
        index.descriptor.layers[0].decoded_bytes = Some(bytes);
        index.descriptor.layers[1].decoded_bytes = Some(10);
        index.has_room_for(0)
    });
    assert_eq!(has_room, [true, false]);
}

#[test]
fn reset_replaces_a_subtree_without_changing_an_old_commit_root() {
    let graph = graph();
    let write = append_path_state(
        None,
        &graph,
        vec![
            PathStateInput {
                oid: [1; 20],
                first_parent: None,
                author: Vec::new(),
                author_seconds: 1,
                message: Vec::new(),
                mutations: vec![PathStateMutation {
                    path: b"src/old.rs".to_vec(),
                    present: true,
                    reset: false,
                }],
            },
            PathStateInput {
                oid: [2; 20],
                first_parent: Some([1; 20]),
                author: Vec::new(),
                author_seconds: 2,
                message: Vec::new(),
                mutations: vec![
                    PathStateMutation {
                        path: b"src".to_vec(),
                        present: true,
                        reset: true,
                    },
                    PathStateMutation {
                        path: b"src/new.rs".to_vec(),
                        present: true,
                        reset: false,
                    },
                ],
            },
        ],
    )
    .expect("write");
    let index = decode_write(&write, &graph);
    assert_eq!(
        index
            .latest(&graph, &[1; 20], &[b"src/old.rs"])
            .expect("old root")[0]
            .oid,
        [1; 20]
    );
    assert!(
        index
            .lookup(index.record(1).expect("record").root, b"src/old.rs")
            .expect("lookup")
            .is_none()
    );
    assert_eq!(
        index
            .latest(&graph, &[2; 20], &[b"src/new.rs"])
            .expect("new root")[0]
            .oid,
        [2; 20]
    );
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn checkpoint_round_trip_resumes_a_verified_graph_prefix() {
    use std::sync::Arc;

    use object_store::memory::InMemory;

    let graph = graph();
    let store = crab_storage::Store::new(Arc::new(InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store.clone(), "org/repo".to_owned());
    let write = append_path_state(
        None,
        &graph,
        vec![PathStateInput {
            oid: [1; 20],
            first_parent: None,
            author: b"Root".to_vec(),
            author_seconds: 1,
            message: b"root".to_vec(),
            mutations: vec![PathStateMutation {
                path: b"README.md".to_vec(),
                present: true,
                reset: false,
            }],
        }],
    )
    .expect("prefix");
    upload_path_state(&store, &layout, &write, DEFAULT_MAX_PATH_STATE_BYTES)
        .await
        .expect("upload");
    publish_path_state_checkpoint(
        &store,
        &layout,
        &graph,
        &write.descriptor_hash,
        write.commit_count(),
        None,
    )
    .await
    .expect("publish checkpoint");

    let resumed = open_path_state_checkpoint(&store, &layout, &graph, DEFAULT_MAX_PATH_STATE_BYTES)
        .await
        .expect("open checkpoint")
        .expect("checkpoint exists");

    assert_eq!(resumed.descriptor.commit_count, 1);

    let replacement_hash = "e".repeat(64);
    publish_path_state_checkpoint(&store, &layout, &graph, &replacement_hash, 0, None)
        .await
        .expect("monotonic no-op");
    let checkpoint =
        load_path_state_checkpoint_record(&store, &layout, &graph.descriptor.git_validation_digest)
            .await
            .expect("checkpoint record")
            .expect("checkpoint exists");
    assert_eq!(checkpoint.descriptor_hash, write.descriptor_hash);

    publish_path_state_checkpoint(
        &store,
        &layout,
        &graph,
        &replacement_hash,
        0,
        Some(&write.descriptor_hash),
    )
    .await
    .expect("replace corrupt checkpoint");
    let checkpoint =
        load_path_state_checkpoint_record(&store, &layout, &graph.descriptor.git_validation_digest)
            .await
            .expect("replacement record")
            .expect("checkpoint exists");
    assert_eq!(checkpoint.descriptor_hash, replacement_hash);
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn cached_checkpoint_version_cannot_overwrite_newer_progress() {
    let graph = graph_with_commits(3);
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store.clone(), "checkpoint-race".to_owned());
    let mut builder = PathStateBuild::new(&graph);
    let mut base = None;
    let mut hashes = Vec::new();
    for n in 1..=3 {
        let write = builder
            .append(
                base,
                vec![PathStateInput {
                    oid: [n; 20],
                    first_parent: (n > 1).then(|| [n - 1; 20]),
                    author: Vec::new(),
                    author_seconds: i64::from(n),
                    message: Vec::new(),
                    mutations: Vec::new(),
                }],
            )
            .unwrap();
        upload_path_state(&store, &layout, &write, DEFAULT_MAX_PATH_STATE_BYTES)
            .await
            .unwrap();
        hashes.push(write.descriptor_hash.clone());
        base = Some(write.into_index());
    }
    builder
        .publish_checkpoint(&store, &layout, &hashes[0], 1, None)
        .await
        .unwrap();
    publish_path_state_checkpoint(&store, &layout, &graph, &hashes[2], 3, None)
        .await
        .unwrap();
    builder
        .publish_checkpoint(&store, &layout, &hashes[1], 2, None)
        .await
        .unwrap();
    let resumed = open_path_state_checkpoint(&store, &layout, &graph, DEFAULT_MAX_PATH_STATE_BYTES)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed.descriptor().commit_count, 3);
}
