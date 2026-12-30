//! Lazy lookups bound to an authenticated descriptor.
use crab_storage::{Store, StoreLayout};
use futures_util::{StreamExt, TryStreamExt};
use std::{collections::BTreeMap, sync::Arc};

use super::{
    PathStateDescriptor, PathStateNodeRef, PathStateRecord, PathStateSummary, Result, codec,
    corrupt, corrupt_at, corruption, validate_path,
};
use crate::error::MetadataError;
use crate::pages::{self, Kind, PageCache, PageRef, PageWork, Rows};
use crate::split_commit_graph::{CommitGraphLayerRef, CommitGraphView};

/// Stored and decoded bytes that one lookup may read, however large its index is.
const MAX_QUERY_BYTES: u64 = 256 * 1024 * 1024;

/// Verified path attribution with bounded, shared immutable-page caching.
#[derive(Debug)]
pub struct PathStateReader {
    layers: LayerPages,
    graph_layers: Vec<CommitGraphLayerRef>,
    descriptor_bytes: u64,
    max_bytes: u64,
}

/// One step along the history of a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathChange {
    /// The commit that the change was looked up for.
    pub start: [u8; 20],
    /// The last commit up to `start` that changed the path. A deletion counts, and so does
    /// a new type of a directory above it.
    pub commit: Option<[u8; 20]>,
}

/// Page reads from the layers of one verified descriptor.
#[derive(Debug)]
pub(super) struct LayerPages {
    descriptor: PathStateDescriptor,
    paths: Vec<object_store::path::Path>,
    cache: PageCache,
}

/// Keys to find in one tree of one layer.
struct TreeKeys<'a> {
    layer: usize,
    root: &'a PageRef,
    keys: Vec<Vec<u8>>,
}

/// Value, reset and child map of one stored node.
pub(super) type NodePage = (Option<u32>, Option<u32>, Option<PageRef>);

struct ChildBatch {
    root: PageRef,
    requests: Vec<(usize, u32)>,
}

impl PathStateReader {
    /// Load only a descriptor and bind its positional roots to the supplied graph.
    pub async fn load(
        store: &Store,
        layout: &StoreLayout<Store>,
        hash: &str,
        graph: CommitGraphView<'_>,
        max_bytes: u64,
    ) -> Result<Self> {
        let (descriptor, descriptor_bytes) =
            super::storage::load_path_state_descriptor_with_size(store, layout, hash, max_bytes)
                .await?;
        if !matches_graph(&descriptor, graph)
            || descriptor.commit_ordinal_digest != graph.ordinal_digest()?
        {
            return corrupt("path-state descriptor does not match its commit graph");
        }
        Ok(Self {
            layers: LayerPages::new(descriptor, layout),
            graph_layers: graph.descriptor().layers.clone(),
            descriptor_bytes,
            max_bytes: max_bytes.min(MAX_QUERY_BYTES),
        })
    }

    /// Resolve raw paths using the captured graph and an operation-admitted store for the same origin.
    pub async fn latest(
        &self,
        store: &Store,
        graph: CommitGraphView<'_>,
        start: &[u8; 20],
        paths: &[&[u8]],
    ) -> Result<Vec<PathStateSummary>> {
        self.check_query(graph, paths)?;
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let start = start_ordinal(store, graph, start).await?;
        let (_, records) = self.records_at(store, graph, start, paths, true).await?;
        records
            .into_iter()
            .map(|record| {
                let record = record.ok_or_else(|| corruption("visible path has no attribution"))?;
                Ok(PathStateSummary {
                    oid: record.oid,
                    author: record.author,
                    author_seconds: record.author_seconds,
                    message: record.message,
                })
            })
            .collect()
    }

    /// Follow the changes of one path from `start` on, newest first.
    ///
    /// Every change after the first is looked up for the first parent of the one before
    /// it. Ends after `limit` of them, with the one that has no `commit`, or before a later
    /// one that cannot be read. The caller gets that error if it asks from there on.
    pub async fn changes(
        &self,
        store: &Store,
        graph: CommitGraphView<'_>,
        start: &[u8; 20],
        path: &[u8],
        limit: usize,
    ) -> Result<Vec<PathChange>> {
        let paths = [path];
        self.check_query(graph, &paths)?;
        let mut next = Some(start_ordinal(store, graph, start).await?);
        let mut changes = Vec::new();
        while let Some(ordinal) = next
            && changes.len() < limit
        {
            let step = self.records_at(store, graph, ordinal, &paths, false);
            let (start, mut records) = match step.await {
                Err(_) if !changes.is_empty() => break,
                step => step?,
            };
            let record = records.pop().flatten();
            next = record.as_ref().and_then(|record| record.first_parent);
            changes.push(PathChange {
                start: start.oid,
                commit: record.map(|record| record.oid),
            });
        }
        Ok(changes)
    }

    /// Every file that a query can read pages of, with its length.
    pub fn files(&self) -> impl Iterator<Item = (&object_store::path::Path, u64)> {
        let layers = &self.layers;
        let lengths = layers.descriptor.layers.iter().map(|layer| layer.bytes);
        layers.paths.iter().zip(lengths)
    }

    fn check_query(&self, graph: CommitGraphView<'_>, paths: &[&[u8]]) -> Result<()> {
        // Scalars can match two rebuilt graphs with different ordinals. The
        // immutable layer identities pin the ordering verified during load.
        if !matches_graph(&self.layers.descriptor, graph)
            || self.graph_layers != graph.descriptor().layers
        {
            return corrupt("path-state query graph identity changed");
        }
        paths.iter().try_for_each(|path| validate_path(path, false))
    }

    /// The record of a commit, and those of the commits that last changed `paths` there.
    async fn records_at(
        &self,
        store: &Store,
        graph: CommitGraphView<'_>,
        start_ordinal: u32,
        paths: &[&[u8]],
        visible: bool,
    ) -> Result<(PathStateRecord, Vec<Option<PathStateRecord>>)> {
        let layers = &self.layers;
        let work = PageWork::new(self.max_bytes, self.descriptor_bytes);
        let start = layers
            .records(store, graph, &[start_ordinal], &work)
            .await?
            .remove(0);
        let mut nodes = vec![start.root; paths.len()];
        let mut resets = vec![None; paths.len()];
        let mut found = vec![true; paths.len()];
        let mut remaining = paths
            .iter()
            .map(|path| path.split(|byte| *byte == b'/'))
            .collect::<Vec<_>>();
        let mut pending = (0..paths.len()).collect::<Vec<_>>();
        while !pending.is_empty() {
            let states = layers.nodes(store, &nodes, &pending, &work).await?;
            let mut components = BTreeMap::<usize, Vec<(usize, &[u8], PageRef)>>::new();
            for (&position, state) in pending.iter().zip(states) {
                resets[position] = resets[position].max(state.1);
                let Some(component) = remaining[position].next() else {
                    continue;
                };
                let Some(children) = state.2 else {
                    found[position] = false;
                    continue;
                };
                components
                    .entry(nodes[position].layer as usize)
                    .or_default()
                    .push((position, component, children));
            }
            let directories = components
                .iter()
                .map(|(&layer, requests)| {
                    let names = layers.descriptor.layers[layer].pages.names.as_ref();
                    Ok(TreeKeys {
                        layer,
                        root: names
                            .ok_or_else(|| corruption("children have no component directory"))?,
                        keys: requests
                            .iter()
                            .map(|(_, name, _)| blake3::hash(name).as_bytes().to_vec())
                            .collect(),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            let found_names = layers
                .lookups(store, Kind::Names, &directories, &work)
                .await?;
            let mut children = BTreeMap::<(usize, u64), ChildBatch>::new();
            for ((directory, requests), values) in directories
                .into_iter()
                .zip(components.into_values())
                .zip(found_names)
            {
                let (layer, names) = (directory.layer, directory.root);
                for ((position, component, root), (key, value)) in requests
                    .into_iter()
                    .zip(directory.keys.into_iter().zip(values))
                {
                    let Some(value) = value else {
                        found[position] = false;
                        continue;
                    };
                    let (ordinal, name) =
                        codec::decode_name(&key, &value, layers.paths[layer].as_ref())?;
                    if name != component || ordinal >= names.count {
                        return corrupt("component identity or ordinal mismatch");
                    }
                    let batch =
                        children
                            .entry((layer, root.offset))
                            .or_insert_with(|| ChildBatch {
                                root: root.clone(),
                                requests: Vec::new(),
                            });
                    if batch.root != root {
                        return corrupt("shared child roots have conflicting routing metadata");
                    }
                    batch.requests.push((position, ordinal));
                }
            }
            pending.clear();
            let maps = children
                .iter()
                .map(|(&(layer, _), batch)| TreeKeys {
                    layer,
                    root: &batch.root,
                    keys: batch
                        .requests
                        .iter()
                        .map(|(_, ordinal)| ordinal.to_be_bytes().to_vec())
                        .collect(),
                })
                .collect::<Vec<_>>();
            let found_children = layers.lookups(store, Kind::Children, &maps, &work).await?;
            for (((layer, _), batch), values) in children.into_iter().zip(found_children) {
                for ((position, _), value) in batch.requests.into_iter().zip(values) {
                    let Some(value) = value else {
                        found[position] = false;
                        continue;
                    };
                    let child = codec::decode_child(&value, layers.paths[layer].as_ref())?;
                    layers
                        .descriptor
                        .validate_node(child, Some(nodes[position]))?;
                    nodes[position] = child;
                    pending.push(position);
                }
            }
        }
        let positions = (0..paths.len())
            .filter(|position| found[*position])
            .collect::<Vec<_>>();
        let states = layers.nodes(store, &nodes, &positions, &work).await?;
        let mut ordinals = resets.clone();
        for (position, (value, reset, _)) in positions.into_iter().zip(states) {
            let reset = resets[position].max(reset);
            ordinals[position] = if visible {
                value.filter(|value| reset.is_none_or(|reset| *value >= reset))
            } else {
                value.max(reset)
            };
        }
        if visible {
            for (ordinal, found) in ordinals.iter_mut().zip(found) {
                if !found {
                    *ordinal = None;
                }
                if ordinal.is_none() {
                    return corrupt("visible path is absent from its trie");
                }
            }
        }
        if ordinals
            .iter()
            .flatten()
            .any(|ordinal| *ordinal > start_ordinal)
        {
            return corrupt("path attribution points to a future commit");
        }
        let requested = ordinals.iter().flatten().copied().collect::<Vec<_>>();
        let mut records = layers
            .records(store, graph, &requested, &work)
            .await?
            .into_iter();
        let mut record = || {
            records
                .next()
                .ok_or_else(|| corruption("path summary is missing"))
        };
        let records = ordinals
            .into_iter()
            .map(|ordinal| ordinal.map(|_| record()).transpose())
            .collect::<Result<Vec<_>>>()?;
        Ok((start, records))
    }
}

async fn start_ordinal(store: &Store, graph: CommitGraphView<'_>, start: &[u8; 20]) -> Result<u32> {
    let ordinals = graph.ordinals(store, &[*start]).await?;
    ordinals
        .first()
        .copied()
        .flatten()
        .ok_or_else(|| corruption("start commit is absent from graph"))
}

impl LayerPages {
    pub(super) fn new(descriptor: PathStateDescriptor, layout: &StoreLayout<Store>) -> Self {
        Self {
            paths: descriptor
                .layers
                .iter()
                .map(|layer| layout.repo_path(&layer.path))
                .collect(),
            descriptor,
            cache: PageCache::default(),
        }
    }

    /// Look keys up in several trees side by side.
    ///
    /// So a cold query waits as long as its deepest tree takes, however many layers
    /// it reads.
    async fn lookups(
        &self,
        store: &Store,
        kind: Kind,
        trees: &[TreeKeys<'_>],
        work: &PageWork,
    ) -> Result<Vec<Vec<Option<Vec<u8>>>>> {
        let reads = trees.iter().map(|TreeKeys { layer, root, keys }| {
            let mut work = work.clone();
            async move {
                let source = 0..self.descriptor.layers[*layer].bytes;
                let path = &self.paths[*layer];
                let read = self
                    .cache
                    .lookup(store, path, *layer, source, root, kind, keys, &mut work);
                self.finish(store, *layer, read).await
            }
        });
        futures_util::stream::iter(reads.collect::<Vec<_>>())
            .buffered(pages::LAYER_READS)
            .try_collect()
            .await
    }

    /// Read all rows of one tree through `cache`.
    async fn scan(
        &self,
        store: &Store,
        cache: &PageCache,
        layer: usize,
        root: &PageRef,
        kind: Kind,
        work: &mut PageWork,
    ) -> Result<Rows> {
        let source = 0..self.descriptor.layers[layer].bytes;
        let read = cache.scan(store, &self.paths[layer], layer, source, root, kind, work);
        self.finish(store, layer, read).await
    }

    /// Finish a read, and tell a layer that lost its end from storage that fails.
    ///
    /// Providers refuse a range behind the end of an object like any other request,
    /// but only a layer that is known to be damaged gets rebuilt.
    async fn finish<T>(
        &self,
        store: &Store,
        layer: usize,
        read: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let result = read.await;
        let path = &self.paths[layer];
        if let Err(MetadataError::Storage { .. }) = &result
            && let Ok(found) = store.head(path).await
            && found.size != self.descriptor.layers[layer].bytes
        {
            return corrupt_at(path.as_ref(), "path-state layer length mismatch");
        }
        result
    }

    /// Read every component name of one layer by the ordinal in its child maps.
    pub(super) async fn names(
        &self,
        store: &Store,
        layer: usize,
        work: &mut PageWork,
    ) -> Result<Vec<Arc<[u8]>>> {
        let reference = &self.descriptor.layers[layer];
        let Some(root) = &reference.pages.names else {
            return Ok(Vec::new());
        };
        // The encoder writes this directory first, so one request covers it.
        let region = 0..root.offset + u64::from(root.bytes);
        let cache = if region.end <= PageCache::MAX_SCAN_BYTES {
            PageCache::for_scan(region)
        } else {
            PageCache::default()
        };
        let rows = self.scan(store, &cache, layer, root, Kind::Names, work);
        codec::decode_names(rows.await?, self.paths[layer].as_ref())
    }

    /// Read the complete child map of one node whose layer has these `names`.
    pub(super) async fn children(
        &self,
        store: &Store,
        node: PathStateNodeRef,
        root: &PageRef,
        names: &[Arc<[u8]>],
        work: &mut PageWork,
    ) -> Result<BTreeMap<Arc<[u8]>, PathStateNodeRef>> {
        let layer = node.layer as usize;
        let path = &self.paths[layer];
        self.scan(store, &self.cache, layer, root, Kind::Children, work)
            .await?
            .into_iter()
            .map(|(key, value)| {
                let (_, name, child) =
                    codec::decode_named_child(&key, &value, names, path.as_ref())?;
                self.descriptor.validate_node(child, Some(node))?;
                Ok((name, child))
            })
            .collect()
    }

    pub(super) async fn records(
        &self,
        store: &Store,
        graph: CommitGraphView<'_>,
        ordinals: &[u32],
        work: &PageWork,
    ) -> Result<Vec<PathStateRecord>> {
        let mut grouped = BTreeMap::<usize, Vec<(usize, u32)>>::new();
        for (position, &ordinal) in ordinals.iter().enumerate() {
            let layer = self
                .descriptor
                .layer_of(ordinal)
                .ok_or_else(|| corruption("record ordinal is out of bounds"))?;
            grouped.entry(layer).or_default().push((position, ordinal));
        }
        let trees = grouped
            .iter()
            .map(|(&layer, requests)| {
                let reference = &self.descriptor.layers[layer];
                let position = |ordinal: u32| (ordinal - reference.base_ordinal).to_be_bytes();
                TreeKeys {
                    layer,
                    root: &reference.pages.records,
                    keys: requests
                        .iter()
                        .map(|(_, ordinal)| position(*ordinal).to_vec())
                        .collect(),
                }
            })
            .collect::<Vec<_>>();
        let (commits, found) = futures_util::future::try_join(
            graph.records(store, ordinals),
            self.lookups(store, Kind::Records, &trees, work),
        )
        .await?;
        let mut output = vec![None; ordinals.len()];
        for ((layer, requests), values) in grouped.into_iter().zip(found) {
            for ((position, _), value) in requests.into_iter().zip(values) {
                let value = value.ok_or_else(|| corruption("positional record is missing"))?;
                let record = codec::decode_record(&value, self.paths[layer].as_ref())?;
                let commit = commits[position]
                    .as_ref()
                    .ok_or_else(|| corruption("commit graph record is missing"))?;
                if record.oid != commit.oid
                    || record.first_parent != commit.parents.first().copied()
                {
                    return corrupt("path-state record does not match its commit ordinal");
                }
                self.descriptor.validate_node(record.root, None)?;
                if record.root.layer as usize > layer {
                    return corrupt("record root points to a future layer");
                }
                output[position] = Some(record);
            }
        }
        output
            .into_iter()
            .map(|record| record.ok_or_else(|| corruption("record result is incomplete")))
            .collect()
    }

    pub(super) async fn nodes(
        &self,
        store: &Store,
        nodes: &[PathStateNodeRef],
        positions: &[usize],
        work: &PageWork,
    ) -> Result<Vec<NodePage>> {
        let mut grouped = BTreeMap::<usize, Vec<(usize, PathStateNodeRef)>>::new();
        for (output, &position) in positions.iter().enumerate() {
            let node = nodes[position];
            self.descriptor.validate_node(node, None)?;
            grouped
                .entry(node.layer as usize)
                .or_default()
                .push((output, node));
        }
        let trees = grouped
            .iter()
            .map(|(&layer, requests)| TreeKeys {
                layer,
                root: &self.descriptor.layers[layer].pages.nodes,
                keys: requests
                    .iter()
                    .map(|(_, node)| node.index.to_be_bytes().to_vec())
                    .collect(),
            })
            .collect::<Vec<_>>();
        let found = self.lookups(store, Kind::Nodes, &trees, work).await?;
        let mut output = vec![None; positions.len()];
        for ((layer, requests), values) in grouped.into_iter().zip(found) {
            let reference = &self.descriptor.layers[layer];
            for ((position, _), value) in requests.into_iter().zip(values) {
                let value = value.ok_or_else(|| corruption("positional node is missing"))?;
                let node = codec::decode_node(&value, reference.bytes, self.paths[layer].as_ref())?;
                if node
                    .0
                    .into_iter()
                    .chain(node.1)
                    .any(|ordinal| ordinal >= self.descriptor.commit_count)
                {
                    return corrupt("node attribution is out of bounds");
                }
                output[position] = Some(node);
            }
        }
        output
            .into_iter()
            .map(|node| node.ok_or_else(|| corruption("node result is incomplete")))
            .collect()
    }
}

fn matches_graph(descriptor: &PathStateDescriptor, graph: CommitGraphView<'_>) -> bool {
    descriptor.generation == graph.descriptor().generation
        && descriptor.pack_index_hash == graph.descriptor().pack_index_hash
        && descriptor.git_validation_digest == graph.descriptor().git_validation_digest
        && descriptor.commit_count == graph.descriptor().commit_count
}

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;
