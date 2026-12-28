//! Reads that let an append continue an index that is only opened.

use std::collections::{BTreeMap, BTreeSet};

use crab_storage::{Store, StoreLayout};
use futures_util::{StreamExt, TryStreamExt, stream};

use super::{
    LayerState, PathStateBuild, PathStateIndex, PathStateInput, PathStateNode, PathStateNodeRef,
    Result, compaction_start, corruption, reader::LayerPages, unread,
};
use crate::{
    pages::{PageAudit, PageWork},
    split_commit_graph::{CommitGraphView, SplitCommitGraph},
};

/// Layer bytes that take about as long to decode as one node takes to read by pages.
const NODE_READ_BYTES: u64 = 128 * 1024;
/// Child maps of one layer that load at once.
const CHILD_READS: usize = 8;

impl PathStateBuild<'_> {
    /// Read what an append of `inputs` needs from the stored layers of `base`.
    ///
    /// Each commit copies the nodes on its changed paths from its nearest
    /// stored first-parent ancestor, and the append rewrites the layers that it
    /// merges with its own. All other data stays in storage, so a small push to
    /// a long history reads a few pages. Each page is checked against the hash
    /// in its verified parent page. An index that holds all layers reads none.
    /// It reads up to `MAX_WHOLE_BYTES` of layers whole. Only a merge that keeps the
    /// number of layers down can exceed that.
    pub async fn read_stored(
        &self,
        store: &Store,
        layout: &StoreLayout<Store>,
        base: &mut PathStateIndex,
        inputs: &[PathStateInput],
        max_bytes: u64,
    ) -> Result<()> {
        self.read_parts(store, layout, base, inputs, max_bytes, NODE_READ_BYTES)
            .await
    }

    async fn read_parts(
        &self,
        store: &Store,
        layout: &StoreLayout<Store>,
        base: &mut PathStateIndex,
        inputs: &[PathStateInput],
        max_bytes: u64,
        node_read_bytes: u64,
    ) -> Result<()> {
        if inputs.is_empty() || !base.layers.iter().any(LayerState::is_stored) {
            return Ok(());
        }
        let copied = copied_paths(self.graph, base.descriptor.commit_count, inputs)?;
        let mut reads = StoredReads {
            store,
            layout,
            graph: self.graph,
            pages: LayerPages::new(base.descriptor.clone(), layout),
            work: PageWork::new(max_bytes, 0),
            audit: PageAudit::new(max_bytes),
            node_read_bytes,
        };
        let added = u32::try_from(inputs.len())
            .map_err(|_| corruption("path-state input count overflows"))?;
        for position in compaction_start(&base.descriptor.layers, added)..base.layers.len() {
            reads.layer(base, position).await?;
        }
        reads.records(base, copied.keys().copied()).await?;
        let mut pending = BTreeMap::<PathStateNodeRef, Vec<&[u8]>>::new();
        for (source, paths) in &copied {
            let record = base.record(*source).ok_or_else(|| unread("record"))?;
            pending.entry(record.root).or_default().extend(paths);
        }
        while !pending.is_empty() {
            reads.nodes(base, pending.keys().copied()).await?;
            let mut below = BTreeMap::<PathStateNodeRef, Vec<&[u8]>>::new();
            for (reference, paths) in pending {
                let children = &base.node(reference)?.children;
                for path in paths {
                    // An empty rest ends at this node: no child has an empty name.
                    let mut parts = path.splitn(2, |byte| *byte == b'/');
                    let name = parts.next().unwrap_or_default();
                    if let Some(child) = children.get(name) {
                        let rest = parts.next().unwrap_or_default();
                        below.entry(*child).or_default().push(rest);
                    }
                }
            }
            pending = below;
        }
        Ok(())
    }
}

/// Collect the changed paths of new commits by the stored commit that they copy from.
///
/// `first` is the ordinal of the first new commit. Where one new commit follows
/// another, both copy from the first stored commit of their first-parent chain,
/// because the append itself makes every node in which those two differ.
fn copied_paths<'a>(
    graph: &SplitCommitGraph,
    first: u32,
    inputs: &'a [PathStateInput],
) -> Result<BTreeMap<u32, BTreeSet<&'a [u8]>>> {
    let by_oid = inputs
        .iter()
        .map(|input| (input.oid, input))
        .collect::<BTreeMap<_, _>>();
    let mut sources = Vec::<Option<u32>>::with_capacity(inputs.len());
    let mut copied = BTreeMap::<u32, BTreeSet<&[u8]>>::new();
    for (ordinal, _) in (first..).zip(inputs) {
        let commit = graph
            .record(ordinal)
            .ok_or_else(|| corruption("path-state inputs exceed the commit graph"))?;
        let input = by_oid
            .get(&commit.oid)
            .ok_or_else(|| corruption("path-state input is incomplete"))?;
        let source = commit
            .parents
            .first()
            .and_then(|parent| match parent.checked_sub(first) {
                Some(new) => sources.get(new as usize).copied().flatten(),
                None => Some(*parent),
            });
        if let Some(source) = source {
            let paths = input.mutations.iter().map(|change| change.path.as_slice());
            copied.entry(source).or_default().extend(paths);
        }
        sources.push(source);
    }
    Ok(copied)
}

struct StoredReads<'a> {
    store: &'a Store,
    layout: &'a StoreLayout<Store>,
    graph: &'a SplitCommitGraph,
    pages: LayerPages,
    /// Budget of the page reads.
    work: PageWork,
    /// Budget of the layers that are read whole.
    audit: PageAudit,
    node_read_bytes: u64,
}

impl StoredReads<'_> {
    async fn layer(&mut self, base: &mut PathStateIndex, position: usize) -> Result<()> {
        base.read_layer(
            self.store,
            self.layout,
            position,
            self.graph,
            &mut self.audit,
        )
        .await
    }

    async fn records(
        &mut self,
        base: &mut PathStateIndex,
        ordinals: impl Iterator<Item = u32>,
    ) -> Result<()> {
        let missing = ordinals
            .filter(|ordinal| base.record(*ordinal).is_none())
            .collect::<Vec<_>>();
        let graph = CommitGraphView::Materialized(self.graph);
        let records = self
            .pages
            .records(self.store, graph, &missing, &mut self.work)
            .await?;
        for (ordinal, record) in missing.into_iter().zip(records) {
            let position = base
                .descriptor
                .layer_of(ordinal)
                .ok_or_else(|| unread("record"))?;
            if let LayerState::Stored(layer) = &mut base.layers[position] {
                let index = ordinal - base.descriptor.layers[position].base_ordinal;
                layer.records.insert(index, record);
            }
        }
        Ok(())
    }

    async fn nodes(
        &mut self,
        base: &mut PathStateIndex,
        wanted: impl Iterator<Item = PathStateNodeRef>,
    ) -> Result<()> {
        let mut missing = BTreeMap::<usize, Vec<PathStateNodeRef>>::new();
        for node in wanted.filter(|node| base.held_node(*node).is_none()) {
            missing.entry(node.layer as usize).or_default().push(node);
        }
        for (position, nodes) in missing {
            let Some(LayerState::Stored(layer)) = base.layers.get(position) else {
                continue;
            };
            // Count the nodes that this append has read before, so page reads
            // never cost much more than the whole layer.
            let count = (layer.nodes.len() + nodes.len()) as u64;
            let is_layer_cheaper =
                count * self.node_read_bytes >= base.descriptor.layers[position].bytes;
            if is_layer_cheaper && base.has_room_for(position) {
                self.layer(base, position).await?;
            } else {
                self.node_pages(base, position, &nodes).await?;
            }
        }
        Ok(())
    }

    async fn node_pages(
        &mut self,
        base: &mut PathStateIndex,
        position: usize,
        nodes: &[PathStateNodeRef],
    ) -> Result<()> {
        let LayerState::Stored(layer) = &mut base.layers[position] else {
            return Ok(());
        };
        let positions = (0..nodes.len()).collect::<Vec<_>>();
        let stored = self
            .pages
            .nodes(self.store, nodes, &positions, &mut self.work)
            .await?;
        if layer.names.is_empty() && stored.iter().any(|(_, _, root)| root.is_some()) {
            layer.names = self
                .pages
                .names(self.store, position, &mut self.work)
                .await?;
        }
        let (store, pages, names) = (self.store, &self.pages, &layer.names);
        let reads = nodes
            .iter()
            .zip(&stored)
            .map(|(node, (_, _, root))| {
                // Clones charge the same budget.
                let mut work = self.work.clone();
                async move {
                    match root {
                        Some(root) => pages.children(store, *node, root, names, &mut work).await,
                        None => Ok(BTreeMap::new()),
                    }
                }
            })
            .collect::<Vec<_>>();
        let children = stream::iter(reads)
            .buffered(CHILD_READS)
            .try_collect::<Vec<_>>()
            .await?;
        for ((node, (value, reset, _)), children) in nodes.iter().zip(stored).zip(children) {
            let node_state = PathStateNode {
                value,
                reset,
                children,
            };
            layer.nodes.insert(node.index, node_state);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "resume_tests.rs"]
mod tests;
