use super::super::tests::fixture;
use super::*;
use crate::path_state::{DEFAULT_MAX_PATH_STATE_BYTES, PathStateLayer, PathStateNode};
use crab_storage::{StorageObservation, StorageObserver, StorageOperation};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
struct ScanReads(AtomicU64);

impl StorageObserver for ScanReads {
    fn started(&self, operation: StorageOperation) {
        if matches!(operation, StorageOperation::Get | StorageOperation::Range) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn finished(&self, _: StorageObservation) {}
}

#[tokio::test]
async fn cancelled_page_read_can_resume_without_skipping_records() {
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
    let throttled = Arc::new(object_store::throttle::ThrottledStore::new(
        store.inner().clone(),
        object_store::throttle::ThrottleConfig {
            wait_get_per_call: std::time::Duration::from_secs(60),
            ..Default::default()
        },
    ));
    let slow = Store::new(throttled.clone());
    let pages = LayerPages::streaming(reader.descriptor.layers[0].bytes);
    let mut cursor = Cursor::new(reader.descriptor.layers[0].pages.records.clone());
    let mut audit = paged::PageAudit::new(DEFAULT_MAX_PATH_STATE_BYTES);
    {
        let pending = cursor.row(&reader, &slow, 0, &pages, Kind::Records, &mut audit);
        tokio::pin!(pending);
        assert!(futures_util::poll!(pending.as_mut()).is_pending());
    }
    throttled.config_mut(|config| config.wait_get_per_call = std::time::Duration::ZERO);
    let row = cursor
        .row(&reader, &slow, 0, &pages, Kind::Records, &mut audit)
        .await
        .unwrap();
    assert_eq!(
        row.map(|(key, bytes)| (
            integer(&key).unwrap(),
            codec::decode_record(&bytes, "test").unwrap()
        )),
        Some((0, write.index.record(0).unwrap().clone()))
    );
}

#[tokio::test]
async fn scan_reconstructs_the_full_index_in_dependency_order() {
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
    let reads = Arc::new(ScanReads::default());
    let store = store.with_storage_observer(reads.clone());
    let mut scan = reader
        .scan(&store, &graph, 0..reader.descriptor.layers.len())
        .unwrap();
    let mut layers = reader
        .descriptor
        .layers
        .iter()
        .map(|reference| PathStateLayer {
            base_ordinal: reference.base_ordinal,
            records: Vec::new(),
            nodes: Vec::new(),
        })
        .collect::<Vec<_>>();
    while let Some(item) = scan.next().await.unwrap() {
        match item {
            PathStateItem::Node {
                reference,
                value,
                reset,
            } => {
                assert_eq!(
                    reference.index as usize,
                    layers[reference.layer as usize].nodes.len()
                );
                layers[reference.layer as usize].nodes.push(PathStateNode {
                    value,
                    reset,
                    children: BTreeMap::new(),
                });
            }
            PathStateItem::Edge {
                parent,
                name,
                child,
            } => {
                assert!(
                    layers[child.layer as usize]
                        .nodes
                        .get(child.index as usize)
                        .is_some()
                );
                layers[parent.layer as usize].nodes[parent.index as usize]
                    .children
                    .insert(name, child);
            }
            PathStateItem::Record { ordinal, record } => {
                let layer = layers.partition_point(|layer| layer.base_ordinal <= ordinal) - 1;
                layers[layer].records.push(record);
            }
        }
    }
    assert_eq!(layers, write.index.layers());
    assert_eq!(reads.0.load(Ordering::Relaxed), layers.len() as u64);
}

#[tokio::test]
async fn layer_range_scan_reads_only_the_selected_layers() {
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
    let layers = reader.descriptor.layers.len();
    let mut full = Vec::new();
    let mut scan = reader.scan(&store, &graph, 0..layers).unwrap();
    while let Some(item) = scan.next().await.unwrap() {
        full.push(item);
    }
    assert!(reader.scan(&store, &graph, layers..layers + 1).is_err());
    let reads = Arc::new(ScanReads::default());
    let observed = store.with_storage_observer(reads.clone());
    let mut last = Vec::new();
    let mut scan = reader.scan(&observed, &graph, layers - 1..layers).unwrap();
    while let Some(item) = scan.next().await.unwrap() {
        last.push(item);
    }
    assert!(!last.is_empty());
    assert_eq!(last, full[full.len() - last.len()..]);
    assert!(last.iter().all(|item| match item {
        PathStateItem::Node { reference, .. } => reference.layer as usize == layers - 1,
        PathStateItem::Edge { parent, .. } => parent.layer as usize == layers - 1,
        PathStateItem::Record { .. } => true,
    }));
    assert_eq!(reads.0.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn full_scan_rejects_unreferenced_bytes_and_cannot_resume_after_error() {
    let (store, layout, graph, write) = fixture().await;
    let mut descriptor = write.index.descriptor().clone();
    let layer = descriptor.layers.last_mut().unwrap();
    let mut bytes = store
        .get_with_etag_bounded(&layout.repo_path(&layer.path), layer.bytes)
        .await
        .unwrap()
        .0
        .to_vec();
    bytes.push(0);
    layer.hash = blake3::hash(&bytes).to_hex().to_string();
    layer.path = crate::path_state::path_state_layer_path(&layer.hash);
    layer.bytes = bytes.len() as u64;
    store
        .put(&layout.repo_path(&layer.path), bytes::Bytes::from(bytes))
        .await
        .unwrap();
    let bytes = serde_json::to_vec(&descriptor).unwrap();
    let hash = blake3::hash(&bytes).to_hex().to_string();
    store
        .put(
            &layout.bulk_manifest_path("path-state", &hash),
            bytes::Bytes::from(bytes),
        )
        .await
        .unwrap();
    let reader = PathStateReader::load(
        &store,
        &layout,
        &hash,
        CommitGraphView::Materialized(&graph),
        DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    let mut scan = reader
        .scan(&store, &graph, 0..reader.descriptor.layers.len())
        .unwrap();
    while matches!(scan.next().await, Ok(Some(_))) {}
    assert!(scan.next().await.is_err());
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
    let reference = &reader.descriptor.layers[1].pages.records;
    let pages = LayerPages::streaming(reader.descriptor.layers[1].bytes);
    pages
        .page(&reader, &store, 1, reference, Kind::Records)
        .await
        .unwrap();
    assert!(
        pages
            .page(&reader, &store, 1, reference, Kind::Nodes)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn streaming_scan_shares_blocks_across_adjacent_pages() {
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
    let reads = Arc::new(ScanReads::default());
    let store = store.with_storage_observer(reads.clone());
    let layer = &reader.descriptor.layers[0];
    let pages = LayerPages::streaming(layer.bytes);
    let mut audit = paged::PageAudit::new(DEFAULT_MAX_PATH_STATE_BYTES);
    for (kind, root) in [
        (Kind::Names, layer.pages.names.as_ref().unwrap()),
        (Kind::Nodes, &layer.pages.nodes),
        (Kind::Records, &layer.pages.records),
    ] {
        let mut cursor = Cursor::new(root.clone());
        while cursor
            .row(&reader, &store, 0, &pages, kind, &mut audit)
            .await
            .unwrap()
            .is_some()
        {}
    }
    let blocks = layer.bytes.div_ceil(paged::READ_AHEAD_BYTES);
    assert!(reads.0.load(Ordering::Relaxed) <= blocks && blocks < 3);
}
