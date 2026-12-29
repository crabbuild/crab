use super::super::{
    DEFAULT_MAX_PATH_STATE_BYTES, PathStateInput, PathStateMutation, append_path_state,
    upload_path_state,
};
use super::*;
use crate::split_commit_graph::SplitCommitGraph;
use bytes::Bytes;
use object_store::throttle::{ThrottleConfig, ThrottledStore};
use object_store::{ObjectStoreExt, memory::InMemory};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

async fn fixture() -> (
    Store,
    StoreLayout<Store>,
    SplitCommitGraph,
    super::super::PathStateWrite,
) {
    let graph = super::super::tests::graph_with_commits(2);
    let input = |n| PathStateInput {
        oid: [n; 20],
        first_parent: (n == 2).then_some([1; 20]),
        author: b"author".to_vec(),
        author_seconds: i64::from(n),
        message: vec![n],
        mutations: if n == 1 {
            (0..3000)
                .map(|index| PathStateMutation {
                    path: format!("tree/name-{index:04}").into_bytes(),
                    present: true,
                    reset: false,
                })
                .collect()
        } else {
            vec![PathStateMutation {
                path: b"tree/name-0001".to_vec(),
                present: true,
                reset: false,
            }]
        },
    };
    let base = append_path_state(None, &graph, vec![input(1)]).unwrap();
    let store = Store::new(Arc::new(InMemory::new()));
    let layout = StoreLayout::new(store.clone(), "paged-attribution".to_owned());
    upload_path_state(&store, &layout, &base, DEFAULT_MAX_PATH_STATE_BYTES)
        .await
        .unwrap();
    let write = append_path_state(Some(base.into_index()), &graph, vec![input(2)]).unwrap();
    upload_path_state(&store, &layout, &write, DEFAULT_MAX_PATH_STATE_BYTES)
        .await
        .unwrap();
    (store, layout, graph, write)
}

#[tokio::test]
async fn batched_pages_preserve_old_roots_order_and_repeated_paths() {
    let (store, layout, graph, write) = fixture().await;
    let reader = PathStateReader::load(
        &store,
        &layout,
        &write.descriptor_hash,
        CommitGraphView::Materialized(&graph),
        DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    let paths = [
        b"tree/name-2999".as_slice(),
        b"tree/name-0001",
        b"tree/name-2999",
        b"tree/name-0000",
    ];
    for commit in [[1; 20], [2; 20]] {
        let actual = reader
            .latest(
                &store,
                CommitGraphView::Materialized(&graph),
                &commit,
                &paths,
            )
            .await
            .unwrap();
        let expected = write.index.latest(&graph, &commit, &paths).unwrap();
        assert_eq!(actual, expected);
    }
}

#[tokio::test]
async fn query_reads_only_dependency_pages_and_caches_verified_results() {
    let (store, layout, graph, write) = fixture().await;
    let bytes = Arc::new(AtomicU64::new(0));
    let observed = bytes.clone();
    let store = store.with_read_byte_observer(Arc::new(move |read| {
        observed.fetch_add(read, Ordering::Relaxed);
    }));
    let reader = PathStateReader::load(
        &store,
        &layout,
        &write.descriptor_hash,
        CommitGraphView::Materialized(&graph),
        DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    bytes.store(0, Ordering::Relaxed);
    let paths = [b"tree/name-0001".as_slice()];
    reader
        .latest(
            &store,
            CommitGraphView::Materialized(&graph),
            &[2; 20],
            &paths,
        )
        .await
        .unwrap();
    let cold = bytes.swap(0, Ordering::Relaxed);
    reader
        .latest(
            &store,
            CommitGraphView::Materialized(&graph),
            &[2; 20],
            &paths,
        )
        .await
        .unwrap();
    let full = write
        .index
        .descriptor
        .layers
        .iter()
        .map(|layer| layer.bytes)
        .sum::<u64>();
    assert_eq!((cold < full, bytes.load(Ordering::Relaxed)), (true, 0));
}

#[tokio::test(start_paused = true)]
async fn files_from_several_layers_take_no_longer_than_the_slowest_of_them() {
    let graph = super::super::tests::graph_with_commits(4);
    let slow = Arc::new(ThrottledStore::new(
        InMemory::new(),
        ThrottleConfig::default(),
    ));
    let store = Store::new(Arc::clone(&slow) as Arc<dyn object_store::ObjectStore>);
    let layout = StoreLayout::new(store.clone(), "several-layers".to_owned());
    // Each commit adds a directory with far fewer files than the last one, so no
    // layers merge.
    let mut index = None;
    let mut hash = String::new();
    for (n, files) in [(1, 3000), (2, 400), (3, 50), (4, 1)] {
        let input = PathStateInput {
            oid: [n; 20],
            first_parent: (n > 1).then(|| [n - 1; 20]),
            author: b"author".to_vec(),
            author_seconds: i64::from(n),
            message: vec![n],
            mutations: (0..files)
                .map(|index| PathStateMutation {
                    path: format!("{n}/name-{index:04}").into_bytes(),
                    present: true,
                    reset: false,
                })
                .collect(),
        };
        let write = append_path_state(index, &graph, vec![input]).unwrap();
        upload_path_state(&store, &layout, &write, DEFAULT_MAX_PATH_STATE_BYTES)
            .await
            .unwrap();
        hash = write.descriptor_hash.clone();
        index = Some(write.into_index());
    }
    assert_eq!(index.unwrap().descriptor.layers.len(), 4);
    let request = Duration::from_millis(100);
    slow.config_mut(|config| config.wait_get_per_call = request);
    let view = CommitGraphView::Materialized(&graph);
    let time = async |paths: &[&[u8]]| {
        let maximum = DEFAULT_MAX_PATH_STATE_BYTES;
        let cold = PathStateReader::load(&store, &layout, &hash, view, maximum)
            .await
            .unwrap();
        let began = tokio::time::Instant::now();
        cold.latest(&store, view, &[4; 20], paths).await.unwrap();
        began.elapsed().as_millis() / request.as_millis()
    };
    let files: [&[u8]; 4] = [
        b"1/name-0000",
        b"2/name-0000",
        b"3/name-0000",
        b"4/name-0000",
    ];
    let mut slowest = 0;
    for file in files {
        slowest = slowest.max(time(&[file]).await);
    }
    assert_eq!(time(&files).await, slowest);
}

#[tokio::test]
async fn query_rejects_a_rebuilt_graph_with_matching_scalar_identity() {
    let (store, layout, mut graph, write) = fixture().await;
    let reader = PathStateReader::load(
        &store,
        &layout,
        &write.descriptor_hash,
        CommitGraphView::Materialized(&graph),
        DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    graph.descriptor.layers[0].hash = "f".repeat(64);
    assert!(
        reader
            .latest(
                &store,
                CommitGraphView::Materialized(&graph),
                &[2; 20],
                &[b"tree/name-0001"]
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn required_corrupt_or_missing_pages_never_become_a_lookup_miss() {
    let (store, layout, graph, write) = fixture().await;
    let reference = &write.index.descriptor.layers[1];
    let path = layout.repo_path(&reference.path);
    for corruption in [true, false] {
        if corruption {
            store
                .inner()
                .put(&path, Bytes::from(vec![0; reference.bytes as usize]).into())
                .await
                .unwrap();
        } else {
            store.delete(&path).await.unwrap();
        }
        let reader = PathStateReader::load(
            &store,
            &layout,
            &write.descriptor_hash,
            CommitGraphView::Materialized(&graph),
            DEFAULT_MAX_PATH_STATE_BYTES,
        )
        .await
        .unwrap();
        assert!(
            reader
                .latest(
                    &store,
                    CommitGraphView::Materialized(&graph),
                    &[2; 20],
                    &[b"tree/name-0001"]
                )
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn cache_identity_includes_the_page_kind() {
    let (store, layout, graph, write) = fixture().await;
    let reader = PathStateReader::load(
        &store,
        &layout,
        &write.descriptor_hash,
        CommitGraphView::Materialized(&graph),
        DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    let layers = &reader.layers;
    let layer = &layers.descriptor.layers[1];
    let (path, records) = (&layers.paths[1], &layer.pages.records);
    let fetch = |kind| {
        layers
            .cache
            .fetch(&store, path, 1, 0..layer.bytes, records, kind)
    };
    fetch(Kind::Records).await.unwrap();
    assert!(fetch(Kind::Nodes).await.is_err());
}

#[tokio::test]
async fn warm_cache_cannot_bypass_the_query_byte_limit() {
    let (store, layout, graph, write) = fixture().await;
    let mut reader = PathStateReader::load(
        &store,
        &layout,
        &write.descriptor_hash,
        CommitGraphView::Materialized(&graph),
        DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    reader
        .latest(
            &store,
            CommitGraphView::Materialized(&graph),
            &[2; 20],
            &[b"tree/name-0001"],
        )
        .await
        .unwrap();
    reader.max_bytes = reader.descriptor_bytes;
    assert!(
        reader
            .latest(
                &store,
                CommitGraphView::Materialized(&graph),
                &[2; 20],
                &[b"tree/name-0001"]
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn page_queries_remain_send_without_holding_cache_guards_across_io() {
    fn require_send<T: Send>(future: T) -> T {
        future
    }
    let (store, layout, graph, write) = fixture().await;
    let reader = PathStateReader::load(
        &store,
        &layout,
        &write.descriptor_hash,
        CommitGraphView::Materialized(&graph),
        DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    let result = require_send(reader.latest(
        &store,
        CommitGraphView::Materialized(&graph),
        &[2; 20],
        &[b"tree/name-0001"],
    ))
    .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn paged_graph_binding_matches_materialized_attribution_without_layer_loading() {
    use crate::split_commit_graph::{
        CommitGraphReader, append_paged_commit_graph, upload_split_commit_graph,
    };
    let (store, layout, graph, write) = fixture().await;
    let paged = append_paged_commit_graph(
        Some(graph.clone()),
        graph.descriptor.generation,
        graph.descriptor.pack_index_hash.clone(),
        graph.descriptor.git_validation_digest.clone(),
        &[[2; 20]],
        Vec::new(),
    )
    .unwrap()
    .unwrap();
    upload_split_commit_graph(&store, &layout, &paged)
        .await
        .unwrap();
    let bytes = Arc::new(AtomicU64::new(0));
    let observed = bytes.clone();
    let store = store.with_read_byte_observer(Arc::new(move |read| {
        observed.fetch_add(read, Ordering::Relaxed);
    }));
    let graph_reader = CommitGraphReader::load(&store, &layout, &paged.descriptor_hash, 512 * 1024)
        .await
        .unwrap();
    let reader = PathStateReader::load(
        &store,
        &layout,
        &write.descriptor_hash,
        CommitGraphView::Paged(&graph_reader),
        DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    assert_eq!(
        bytes.load(Ordering::Relaxed),
        paged.descriptor_bytes.len() as u64 + reader.descriptor_bytes
    );
    let paths = [
        b"tree/name-0001".as_slice(),
        b"tree/name-2999",
        b"tree/name-0001",
    ];
    let expected = write.index.latest(&graph, &[2; 20], &paths).unwrap();
    assert_eq!(
        reader
            .latest(
                &store,
                CommitGraphView::Paged(&graph_reader),
                &[2; 20],
                &paths
            )
            .await
            .unwrap(),
        expected
    );
}

/// Six commits that delete and reset `foo` and the files in it.
async fn resets() -> (Store, SplitCommitGraph, PathStateReader) {
    let graph = super::super::tests::graph_with_commits(6);
    let mutation = |path: &[u8], present, reset| PathStateMutation {
        path: path.to_vec(),
        present,
        reset,
    };
    let inputs = (1..=6)
        .map(|n| PathStateInput {
            oid: [n; 20],
            first_parent: (n > 1).then_some([n - 1; 20]),
            author: Vec::new(),
            author_seconds: i64::from(n),
            message: Vec::new(),
            mutations: match n {
                1 => vec![mutation(b"", false, true), mutation(b"foo/a", true, false)],
                2 => vec![mutation(b"foo", false, false)],
                3 => vec![
                    mutation(b"foo", true, true),
                    mutation(b"foo/b", true, false),
                ],
                4 => vec![mutation(b"unrelated", true, false)],
                5 => vec![mutation(b"foo/b", false, false)],
                _ => vec![mutation(b"foo", true, true)],
            },
        })
        .collect();
    let write = append_path_state(None, &graph, inputs).unwrap();
    let store = Store::new(Arc::new(InMemory::new()));
    let layout = StoreLayout::new(store.clone(), "change-points".to_owned());
    upload_path_state(&store, &layout, &write, DEFAULT_MAX_PATH_STATE_BYTES)
        .await
        .unwrap();
    let reader = PathStateReader::load(
        &store,
        &layout,
        &write.descriptor_hash,
        CommitGraphView::Materialized(&graph),
        DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    (store, graph, reader)
}

#[tokio::test]
async fn changes_are_what_repeated_lookups_find() {
    let (store, graph, reader) = resets().await;
    let view = CommitGraphView::Materialized(&graph);
    let mut expected = Vec::new();
    let mut next = Some([6; 20]);
    while let Some(start) = next {
        let change = reader.changes(&store, view, &start, b"foo/b", 1);
        let change = change.await.unwrap()[0];
        // Commit n has n - 1 as its parent here.
        next = change.commit.filter(|oid| oid[0] > 1);
        next = next.map(|oid| [oid[0] - 1; 20]);
        expected.push(change);
    }
    let changes = reader.changes(&store, view, &[6; 20], b"foo/b", 10);
    assert_eq!(changes.await.unwrap(), expected);
}

#[tokio::test]
async fn changes_end_at_their_limit() {
    let (store, graph, reader) = resets().await;
    let view = CommitGraphView::Materialized(&graph);
    let changes = reader.changes(&store, view, &[6; 20], b"foo/b", 2);
    let commits = changes
        .await
        .unwrap()
        .into_iter()
        .map(|change| change.commit);
    assert_eq!(commits.collect::<Vec<_>>(), [Some([6; 20]), Some([5; 20])]);
}

#[tokio::test]
async fn changes_end_before_one_that_cannot_be_read() {
    let (store, layout, graph, write) = fixture().await;
    let view = CommitGraphView::Materialized(&graph);
    let hash = &write.descriptor_hash;
    let reader = PathStateReader::load(&store, &layout, hash, view, DEFAULT_MAX_PATH_STATE_BYTES);
    let reader = reader.await.unwrap();
    // The first of both commits stands alone in this layer.
    let path = layout.repo_path(&write.index.descriptor.layers[0].path);
    store.inner().delete(&path).await.unwrap();
    let changes = reader.changes(&store, view, &[2; 20], b"tree/name-0001", 2);
    let newest = PathChange {
        start: [2; 20],
        commit: Some([2; 20]),
    };
    assert_eq!(changes.await.unwrap(), [newest]);
    let changes = reader.changes(&store, view, &[1; 20], b"tree/name-0001", 2);
    assert!(changes.await.is_err());
}

#[tokio::test]
async fn deletion_and_reset_candidates_survive_unrelated_commits_and_old_roots() {
    let (store, graph, reader) = resets().await;
    for (commit, expected) in [
        (1, [1, 1]),
        (2, [2, 2]),
        (3, [3, 3]),
        (4, [3, 3]),
        (5, [3, 5]),
        (6, [6, 6]),
    ] {
        let view = CommitGraphView::Materialized(&graph);
        let mut actual = Vec::new();
        let start = [commit; 20];
        for path in [b"foo/a", b"foo/b"] {
            let change = reader.changes(&store, view, &start, path, 1);
            actual.push(change.await.unwrap()[0].commit.unwrap());
        }
        assert_eq!(actual, expected.map(|value| [value; 20]));
    }
    let visible = reader
        .latest(
            &store,
            CommitGraphView::Materialized(&graph),
            &[4; 20],
            &[b"foo/b"],
        )
        .await
        .unwrap();
    assert_eq!(visible[0].oid, [3; 20]);
    assert!(
        reader
            .latest(
                &store,
                CommitGraphView::Materialized(&graph),
                &[4; 20],
                &[b"foo/a"]
            )
            .await
            .is_err()
    );
}
