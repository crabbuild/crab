use super::*;
use futures_util::StreamExt;

const BUFFERED_LAYER_BYTES: u64 = 8 * 1024 * 1024;

/// One verified record, node or edge emitted in dependency order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathStateItem {
    Record {
        ordinal: u32,
        record: PathStateRecord,
    },
    Node {
        reference: PathStateNodeRef,
        value: Option<u32>,
        reset: Option<u32>,
    },
    Edge {
        parent: PathStateNodeRef,
        name: Arc<[u8]>,
        child: PathStateNodeRef,
    },
}

/// Exhaustive maintenance traversal bound to one verified layer at a time.
pub struct PathStateScan<'a> {
    reader: &'a PathStateReader,
    store: &'a Store,
    graph: &'a SplitCommitGraph,
    layer: usize,
    end: usize,
    phase: Phase,
    names: Vec<Arc<[u8]>>,
    used: Vec<bool>,
    audit: paged::PageAudit,
    nodes: Cursor,
    records: Cursor,
    children: Option<(PathStateNodeRef, Cursor)>,
    layer_body: Option<bytes::Bytes>,
}

enum Phase {
    Begin,
    Nodes,
    Records,
    Finish,
    Failed,
}

#[derive(Default)]
struct Cursor {
    pending: Vec<PageRef>,
    leaf: Option<Arc<Page>>,
    index: usize,
}

impl PathStateReader {
    /// Scan the given layer positions through authenticated pages; errors invalidate the unfinished traversal.
    ///
    /// Items of a layer may reference earlier layers; callers that scan a
    /// suffix must already hold those layers.
    pub fn scan<'a>(
        &'a self,
        store: &'a Store,
        graph: &'a SplitCommitGraph,
        layers: std::ops::Range<usize>,
    ) -> Result<PathStateScan<'a>> {
        if !matches_graph(&self.descriptor, CommitGraphView::Materialized(graph))
            || self.graph_layers != graph.descriptor.layers
        {
            return corrupt("path-state scan graph identity changed");
        }
        let selected = self
            .descriptor
            .layers
            .get(layers.clone())
            .ok_or_else(|| corruption("path-state scan range is out of bounds"))?;
        let bytes = selected
            .iter()
            .try_fold(self.descriptor_bytes, |bytes, layer| {
                bytes
                    .checked_add(layer.decoded_bytes())
                    .ok_or_else(|| corruption("scan byte count overflows"))
            })?;
        if bytes > self.max_bytes {
            return corrupt("path-state scan exceeds its byte limit");
        }
        Ok(PathStateScan {
            reader: self,
            store,
            graph,
            layer: layers.start,
            end: layers.end,
            phase: Phase::Begin,
            names: Vec::new(),
            used: Vec::new(),
            audit: paged::PageAudit::new(self.max_bytes.saturating_sub(self.descriptor_bytes)),
            nodes: Cursor::default(),
            records: Cursor::default(),
            children: None,
            layer_body: None,
        })
    }
}

impl PathStateScan<'_> {
    /// Advance the scan; only EOF establishes complete physical and semantic closure.
    pub async fn next(&mut self) -> Result<Option<PathStateItem>> {
        if matches!(self.phase, Phase::Failed) {
            return corrupt("path-state scan previously failed");
        }
        let result = self.advance().await;
        if result.is_err() {
            self.phase = Phase::Failed;
        }
        result
    }

    async fn advance(&mut self) -> Result<Option<PathStateItem>> {
        while self.layer < self.end {
            let reference = &self.reader.descriptor.layers[self.layer];
            let path = &self.reader.paths[self.layer];
            if let Some((parent, cursor)) = self.children.as_mut() {
                if let Some((key, value)) = cursor
                    .row(
                        self.reader,
                        self.store,
                        self.layer,
                        self.layer_body.as_deref(),
                        Kind::Children,
                        &mut self.audit,
                    )
                    .await?
                {
                    let ordinal = integer(&key)? as usize;
                    let name = self
                        .names
                        .get(ordinal)
                        .ok_or_else(|| corruption("component ordinal is out of bounds"))?;
                    let child = codec::decode_child(&value, path.as_ref())?;
                    self.reader.validate_node(child, Some(*parent))?;
                    self.used[ordinal] = true;
                    return Ok(Some(PathStateItem::Edge {
                        parent: *parent,
                        name: name.clone(),
                        child,
                    }));
                }
                self.children = None;
            }
            match self.phase {
                Phase::Begin => {
                    // Reuse the verified body for ordinary layers. Larger
                    // compacted layers keep the streaming memory bound.
                    self.layer_body = if reference.bytes <= BUFFERED_LAYER_BYTES {
                        let (body, _) = self
                            .store
                            .get_with_etag_bounded(path, reference.bytes)
                            .await?;
                        if body.len() as u64 != reference.bytes
                            || blake3::hash(&body).to_hex().as_str() != reference.hash
                        {
                            return corrupt("layer content identity mismatch");
                        }
                        Some(body)
                    } else {
                        let (meta, _, mut stream) = self.store.get_stream(path, None).await?;
                        if meta.size != reference.bytes {
                            return corrupt("layer length mismatch");
                        }
                        let mut hasher = blake3::Hasher::new();
                        while let Some(bytes) = stream.next().await {
                            hasher.update(&bytes?);
                        }
                        if hasher.finalize().to_hex().as_str() != reference.hash {
                            return corrupt("layer content identity mismatch");
                        }
                        None
                    };
                    let mut ordered = BTreeMap::new();
                    if let Some(root) = &reference.pages.names {
                        let mut names = Cursor::new(root.clone());
                        while let Some((key, value)) = names
                            .row(
                                self.reader,
                                self.store,
                                self.layer,
                                self.layer_body.as_deref(),
                                Kind::Names,
                                &mut self.audit,
                            )
                            .await?
                        {
                            let (ordinal, name) = codec::decode_name(&key, &value, path.as_ref())?;
                            if ordered.insert(ordinal, Arc::<[u8]>::from(name)).is_some() {
                                return corrupt("duplicate component ordinal");
                            }
                        }
                    }
                    for (index, (ordinal, name)) in ordered.into_iter().enumerate() {
                        if ordinal as usize != index
                            || self
                                .names
                                .last()
                                .is_some_and(|previous| previous.as_ref() >= name.as_ref())
                        {
                            return corrupt("component ordinals are incomplete or unordered");
                        }
                        self.names.push(name);
                    }
                    self.used = vec![false; self.names.len()];
                    self.nodes = Cursor::new(reference.pages.nodes.clone());
                    self.records = Cursor::new(reference.pages.records.clone());
                    self.phase = Phase::Nodes;
                }
                Phase::Nodes => {
                    if let Some((key, value)) = self
                        .nodes
                        .row(
                            self.reader,
                            self.store,
                            self.layer,
                            self.layer_body.as_deref(),
                            Kind::Nodes,
                            &mut self.audit,
                        )
                        .await?
                    {
                        let node = PathStateNodeRef {
                            layer: self.layer as u32,
                            index: integer(&key)?,
                        };
                        self.reader.validate_node(node, None)?;
                        let (value, reset, children) =
                            codec::decode_node(&value, reference.bytes, path.as_ref())?;
                        if value
                            .into_iter()
                            .chain(reset)
                            .any(|ordinal| ordinal >= self.reader.descriptor.commit_count)
                        {
                            return corrupt("node attribution is out of bounds");
                        }
                        self.children = children.map(|root| (node, Cursor::new(root)));
                        return Ok(Some(PathStateItem::Node {
                            reference: node,
                            value,
                            reset,
                        }));
                    }
                    self.phase = Phase::Records;
                }
                Phase::Records => {
                    if let Some((key, value)) = self
                        .records
                        .row(
                            self.reader,
                            self.store,
                            self.layer,
                            self.layer_body.as_deref(),
                            Kind::Records,
                            &mut self.audit,
                        )
                        .await?
                    {
                        let ordinal = reference
                            .base_ordinal
                            .checked_add(integer(&key)?)
                            .ok_or_else(|| corruption("record ordinal overflows"))?;
                        let record = codec::decode_record(&value, path.as_ref())?;
                        let commit = self
                            .graph
                            .record(ordinal)
                            .ok_or_else(|| corruption("commit graph record is missing"))?;
                        if record.oid != commit.oid
                            || record.first_parent != commit.parents.first().copied()
                        {
                            return corrupt("path-state record does not match its commit ordinal");
                        }
                        self.reader.validate_node(record.root, None)?;
                        if record.root.layer as usize > self.layer {
                            return corrupt("record root points to a future layer");
                        }
                        return Ok(Some(PathStateItem::Record { ordinal, record }));
                    }
                    self.phase = Phase::Finish;
                }
                Phase::Finish => {
                    if self.used.contains(&false) {
                        return corrupt("unused path-state component");
                    }
                    self.audit.finish_layer(reference.bytes, path.as_ref())?;
                    self.layer += 1;
                    self.layer_body = None;
                    self.names.clear();
                    self.used.clear();
                    self.phase = Phase::Begin;
                }
                Phase::Failed => return corrupt("path-state scan previously failed"),
            }
        }
        Ok(None)
    }
}

impl Cursor {
    fn new(root: PageRef) -> Self {
        Self {
            pending: vec![root],
            ..Self::default()
        }
    }

    async fn row(
        &mut self,
        reader: &PathStateReader,
        store: &Store,
        layer: usize,
        layer_body: Option<&[u8]>,
        kind: Kind,
        audit: &mut paged::PageAudit,
    ) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        loop {
            if let Some(page) = &self.leaf {
                let Page::Leaf(rows) = page.as_ref() else {
                    return corrupt("scan leaf changed kind");
                };
                if let Some(row) = rows.get(self.index) {
                    self.index += 1;
                    return Ok(Some(row.clone()));
                }
                self.leaf = None;
            }
            let Some(reference) = self.pending.last().cloned() else {
                return Ok(None);
            };
            reference.validate(kind, reader.descriptor.layers[layer].bytes)?;
            audit.record(kind, &reference, reader.paths[layer].as_ref())?;
            let page = if let Some(body) = layer_body {
                reader.cache.fetch_inline(
                    reader.paths[layer].as_ref(),
                    layer,
                    &reference,
                    kind,
                    body,
                )?
            } else {
                reader.page(store, layer, &reference, kind).await?
            };
            // Keep the cursor unchanged across I/O. A dropped next() future
            // must not skip a page and later claim complete scan coverage.
            self.pending.pop();
            match page.as_ref() {
                Page::Leaf(_) => {
                    self.leaf = Some(page);
                    self.index = 0;
                }
                Page::Branch(children) => self.pending.extend(children.iter().rev().cloned()),
            }
        }
    }
}

fn integer(key: &[u8]) -> Result<u32> {
    Ok(u32::from_be_bytes(
        key.try_into()
            .map_err(|_| corruption("invalid ordinal key"))?,
    ))
}

#[cfg(test)]
mod tests {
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
        let mut cursor = Cursor::new(reader.descriptor.layers[0].pages.records.clone());
        let mut audit = paged::PageAudit::new(DEFAULT_MAX_PATH_STATE_BYTES);
        {
            let pending = cursor.row(&reader, &slow, 0, None, Kind::Records, &mut audit);
            tokio::pin!(pending);
            assert!(futures_util::poll!(pending.as_mut()).is_pending());
        }
        throttled.config_mut(|config| config.wait_get_per_call = std::time::Duration::ZERO);
        let row = cursor
            .row(&reader, &slow, 0, None, Kind::Records, &mut audit)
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
}
