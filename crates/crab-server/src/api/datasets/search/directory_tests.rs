use super::*;

#[test]
fn sparse_routes_preserve_positions_and_reject_overlaps_and_spec_drift() {
    let spec: SearchSpec = serde_json::from_value(json!({
        "field":"vector","dimension":1,"metric":"l2","model":"survey","revision":"1","columns":[]
    }))
    .unwrap();
    let segments = (0..128)
        .map(|i| Segment {
            start: i * 1024,
            rows: 1024,
            bytes: 128,
            center: vec![i as f32],
            page: Page::Stored(Artifact {
                bytes: 20,
                digest: [1; 32],
            }),
        })
        .collect();
    let mut root = Root::new(&spec, segments);
    assert!(root.validate(&spec, 131072).is_ok());
    assert_eq!(root.choose(&[100.5], 2), vec![100, 101]);
    let changed = SearchSpec {
        revision: "2".into(),
        ..spec.clone()
    };
    assert!(root.validate(&changed, 131072).is_err());
    root.segments[80].start -= 1;
    assert!(root.validate(&spec, 131072).is_err());
}

#[test]
fn checkpoint_groups_reject_gaps_overlaps_and_nested_pages() {
    let spec: SearchSpec = serde_json::from_value(json!({
        "field":"vector","dimension":1,"metric":"l2","model":"survey","revision":"1","columns":[]
    }))
    .unwrap();
    let artifact = Artifact {
        bytes: 90,
        digest: [1; 32],
    };
    let leaf = |start| Segment {
        start,
        rows: 10,
        bytes: 90,
        center: vec![1.],
        page: Page::Stored(artifact.clone()),
    };
    for start in [9, 11] {
        assert!(Segment::group(artifact.clone(), &[leaf(0), leaf(start)], &spec).is_err());
    }
    let group = Segment::group(artifact.clone(), &[leaf(0), leaf(10)], &spec).unwrap();
    assert!(Segment::group(artifact.clone(), &[group], &spec).is_err());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "uses the sandboxed Lance reader and a three-node Fleet"]
async fn ten_million_logical_vectors_route_to_two_peers_and_recover_a_lost_leaf() {
    use arrow_array::types::Float32Type;
    use crab_storage::{
        Store,
        test_support::{CountingObjectStore, ObjectReadKind},
    };
    use std::sync::atomic::Ordering;
    let counter = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let store = Store::new(counter.clone());
    crate::server::peer_e2e_tests::query_cluster_on(
        &[2 << 30; 2],
        store,
        false,
        async |h, hosts| {
            let server = &h.server;
            let repo = &server.repositories.values()[0];
            let cache = &server.dataset_indexes.sharded;
            let spec = SearchSpec {
                field: "vector".into(),
                dimension: 768,
                metric: "l2".into(),
                model: "test".into(),
                revision: "one".into(),
                columns: vec![],
            };
            let mut files = Vec::new();
            // Repeated unselected windows keep this routing fixture small.
            // Ingestion and recall need a separately provisioned corpus.
            let values = [0.0f32, 1.0, 1.01, 1.02, 1.03, 1.5];
            for value in values {
                let vectors = FixedSizeListArray::from_iter_primitive::<Float32Type, _, _>(
                    (0..1000).map(|_| Some(vec![Some(value); 768])),
                    768,
                );
                let batch = RecordBatch::try_from_iter([(
                    "vector",
                    Arc::new(vectors) as arrow_array::ArrayRef,
                )])
                .unwrap();
                let group = build::canonical(batch, &spec).unwrap().pop().unwrap();
                let (_, mut body) = lance::worker::partition(server, repo, Scan::Seal(&group.body))
                    .await
                    .unwrap();
                let block = Artifact {
                    bytes: body.len() as u64,
                    digest: *blake3::hash(&body).as_bytes(),
                };
                let lists = vec![ivf::Posting {
                    block,
                    fields: Default::default(),
                    center: group.center,
                    rows: group.rows,
                    tuples: None,
                }];
                ivf::finish(&mut body, &lists).unwrap();
                let file = store::publish(cache, repo, body.into(), MAX_FILE)
                    .await
                    .unwrap();
                let bytes = file.bytes;
                let part = ivf::Partition {
                    file,
                    lists,
                    start: None,
                };
                files.push((
                    bytes,
                    store::publish_json(cache, repo, &part, MAX_ROOT)
                        .await
                        .unwrap(),
                ));
            }
            let mut groups = Vec::new();
            for start in (0usize..10000).step_by(32) {
                let leaves: Vec<_> = (start..(start + 32).min(10000))
                    .map(|i| {
                        // Give each selected leaf a distinct digest. Only the
                        // unselected windows share payloads with one another.
                        let key = i.saturating_sub(4991).min(5);
                        let (bytes, page) = &files[key];
                        Segment {
                            start: i * 1000,
                            rows: 1000,
                            bytes: *bytes,
                            center: vec![values[key]; 768],
                            page: Page::Stored(page.clone()),
                        }
                    })
                    .collect();
                let file = store::publish_json(cache, repo, &leaves, MAX_ROOT)
                    .await
                    .unwrap();
                groups.push(Segment::group(file, &leaves, &spec).unwrap());
            }
            let directory = Root::new(&spec, groups);
            let root = store::publish_json(cache, repo, &directory, MAX_DIRECTORY)
                .await
                .unwrap();
            directory.verify(&Decoder { server, repo }).await.unwrap();
            cache.evict_for_qualification().await;
            for lost in [None, Some(0usize), Some(1)] {
                if let Some(node) = lost {
                    hosts[node].lose_partial.store(true, Ordering::Release);
                }
                counter.reset();
                let request = serde_json::from_value(json!({
                    "rev":"a".repeat(40),"config":"default","split":"train","spec":"b".repeat(64),
                    "query":{"vector":vec![1.;768],"model":"test","revision":"one"},"k":10,"nprobes":4,
                    "release":uuid::Uuid::now_v7()
                }))
                .unwrap();
                let item = SearchIndex {
                    id: "b".repeat(64),
                    spec: spec.clone(),
                    rows: 10_000_000,
                    root: root.clone(),
                };
                let bytes = search(&Decoder { server, repo }, item, request, Some(1))
                    .await
                    .unwrap();
                let result: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(result["indexed_rows"], 10_000_000);
                assert_eq!(result["lists_read"], 4);
                assert_eq!(result["peer_lists"], 4 - usize::from(lost.is_some()));
                let reads = counter.requests();
                let count = |kind| {
                    reads
                        .iter()
                        .filter(|r| r.location.contains("dataset-shards-v1/") && r.kind == kind)
                        .count()
                };
                let observed = (
                    count(ObjectReadKind::Full),
                    count(ObjectReadKind::Range),
                    count(ObjectReadKind::Head),
                );
                eprintln!(
                    "10M routing GET/range/HEAD {observed:?}, bytes {}",
                    counter.response_bytes()
                );
                assert_eq!(observed, if lost.is_some() { (0, 0, 0) } else { (9, 4, 0) });
                let ordinals: Vec<_> = result["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["row_idx"].as_u64().unwrap())
                    .collect();
                assert_eq!(ordinals, (4_992_000..4_992_010).collect::<Vec<_>>());
            }
            h.close().await;
        },
    )
    .await
}
