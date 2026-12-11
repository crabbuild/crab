//! Generation-bound persistent path attribution.

use std::{collections::BTreeMap, sync::Arc};

use serde::{Deserialize, Serialize};

use crate::{
    error::{MetadataError, Result},
    split_commit_graph::SplitCommitGraph,
    validation::validate_content_hash,
};

mod codec;
use crate::pages as paged;
#[cfg(feature = "storage")]
mod reader;
pub use crate::PageRef;

/// Bounded page roots committed by an immutable layer descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathStateLayerPages {
    pub records: PageRef,
    pub nodes: PageRef,
    pub names: Option<PageRef>,
}

#[cfg(feature = "storage")]
pub use reader::{PathStateItem, PathStateReader, PathStateScan};
#[cfg(feature = "storage")]
mod storage;

#[cfg(any(feature = "storage", test))]
use codec::decode_layer;
use codec::encode_layer;
#[cfg(feature = "storage")]
pub use storage::{
    load_path_state, load_path_state_checkpoint, load_path_state_checkpoint_record,
    load_path_state_descriptor, publish_path_state_checkpoint, upload_path_state,
};

// Whole-layer predecessors are unreleased derived data. Rebuild them before
// publishing paged readiness, retaining the exact tree-comparison semantics.
const DESCRIPTOR_VERSION: u32 = 1;
const MAX_DESCRIPTOR_BYTES: u64 = 128 * 1024;
const MAX_AUTHOR_BYTES: usize = 16 * 1024;
const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
const MAX_PATH_BYTES: usize = 1024 * 1024;
const MAX_PATH_COMPONENTS: usize = 1024;
const MAX_MUTATIONS_PER_COMMIT: usize = 10_000_000;
const MAX_CHILDREN_PER_NODE: usize = 10_000_000;
/// Most layers one descriptor holds; appends compact a suffix before exceeding it.
pub const MAX_LAYERS_BEFORE_COMPACTION: usize = 32;
const COMPACTION_FAN_IN: usize = 4;

/// Default aggregate descriptor and layer budget for one repository path-state index.
pub const DEFAULT_MAX_PATH_STATE_BYTES: u64 = 256 * 1024 * 1024;

/// One exact mutation applied to the first parent's persistent path trie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathStateMutation {
    pub path: Vec<u8>,
    /// The path exists after this commit and receives this commit's ordinal.
    pub present: bool,
    /// Existing descendants become absent unless recreated by this commit.
    pub reset: bool,
}

/// One verified commit and its exact first-parent path mutations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathStateInput {
    pub oid: [u8; 20],
    pub first_parent: Option<[u8; 20]>,
    pub author: Vec<u8>,
    pub author_seconds: i64,
    pub message: Vec<u8>,
    pub mutations: Vec<PathStateMutation>,
}

/// Response metadata retained without reading the raw Git commit again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathStateSummary {
    pub oid: [u8; 20],
    pub author: Vec<u8>,
    pub author_seconds: i64,
    pub message: Vec<u8>,
}

/// Stable location of one node in an immutable path-state layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PathStateNodeRef {
    pub layer: u32,
    pub index: u32,
}

/// One positional commit record aligned with the split commit graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathStateRecord {
    pub oid: [u8; 20],
    pub first_parent: Option<u32>,
    pub author: Vec<u8>,
    pub author_seconds: i64,
    pub message: Vec<u8>,
    pub root: PathStateNodeRef,
}

/// One immutable persistent trie node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathStateNode {
    pub value: Option<u32>,
    /// Last deletion or type reset covering this path and its descendants.
    pub reset: Option<u32>,
    pub children: BTreeMap<Arc<[u8]>, PathStateNodeRef>,
}

/// One immutable positional path-state layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathStateLayer {
    pub base_ordinal: u32,
    pub records: Vec<PathStateRecord>,
    pub nodes: Vec<PathStateNode>,
}

/// Content-addressed layer reference in a path-state descriptor.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PathStateLayerRef {
    pub hash: String,
    pub path: String,
    pub base_ordinal: u32,
    pub commit_count: u32,
    pub node_count: u32,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    decoded_bytes: Option<u64>,
    pub pages: PathStateLayerPages,
}

impl PathStateLayerRef {
    fn decoded_bytes(&self) -> u64 {
        self.decoded_bytes.unwrap_or(self.bytes)
    }
}

/// Immutable generation-bound path-state descriptor.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PathStateDescriptor {
    pub version: u32,
    pub generation: u64,
    pub pack_index_hash: String,
    pub git_validation_digest: String,
    pub commit_ordinal_digest: String,
    pub commit_count: u32,
    pub layers: Vec<PathStateLayerRef>,
}

/// Mutable locator for resumable generation-owner construction.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PathStateCheckpoint {
    pub version: u32,
    pub generation: u64,
    pub pack_index_hash: String,
    pub git_validation_digest: String,
    pub commit_ordinal_digest: String,
    pub commit_count: u32,
    pub descriptor_hash: String,
}

/// Complete validated persistent path-state index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathStateIndex {
    descriptor: PathStateDescriptor,
    layers: Vec<PathStateLayer>,
}

/// One encoded immutable layer.
#[derive(Debug, Clone)]
pub struct PathStateLayerObject {
    pub reference: PathStateLayerRef,
    pub bytes: Vec<u8>,
}

/// Immutable objects that must be durable before descriptor publication.
#[derive(Debug, Clone)]
pub struct PathStateWrite {
    pub descriptor_hash: String,
    pub descriptor_bytes: Vec<u8>,
    pub layers: Vec<PathStateLayerObject>,
    index: PathStateIndex,
}

impl PathStateWrite {
    /// Return the number of commit roots covered by the descriptor.
    #[must_use]
    pub fn commit_count(&self) -> u32 {
        self.index.descriptor.commit_count
    }

    /// Consume uploaded bytes and retain the validated in-memory prefix.
    #[must_use]
    pub fn into_index(self) -> PathStateIndex {
        self.index
    }
}

impl PathStateIndex {
    /// Return the validated descriptor without allowing mutation of its binding.
    #[must_use]
    pub fn descriptor(&self) -> &PathStateDescriptor {
        &self.descriptor
    }

    /// Return the validated immutable layers.
    #[must_use]
    pub fn layers(&self) -> &[PathStateLayer] {
        &self.layers
    }

    /// Validate decoded layers against one exact positional commit graph.
    pub fn new(
        descriptor: PathStateDescriptor,
        layers: Vec<PathStateLayer>,
        graph: &SplitCommitGraph,
    ) -> Result<Self> {
        if descriptor.commit_count != graph.descriptor.commit_count {
            return corrupt("path-state descriptor is not complete");
        }
        Self::new_prefix(descriptor, layers, graph)
    }

    /// Validate a construction checkpoint against a commit-graph prefix.
    pub fn new_prefix(
        descriptor: PathStateDescriptor,
        layers: Vec<PathStateLayer>,
        graph: &SplitCommitGraph,
    ) -> Result<Self> {
        validate_descriptor(&descriptor, &layers)?;
        if descriptor.generation != graph.descriptor.generation
            || descriptor.pack_index_hash != graph.descriptor.pack_index_hash
            || descriptor.git_validation_digest != graph.descriptor.git_validation_digest
            || descriptor.commit_count > graph.descriptor.commit_count
            || descriptor.commit_ordinal_digest != graph.ordinal_digest()
        {
            return corrupt("path-state descriptor does not match its commit graph");
        }
        let index = Self { descriptor, layers };
        for ordinal in 0..index.descriptor.commit_count {
            let record = index
                .record(ordinal)
                .ok_or_else(|| corruption("path-state record is missing"))?;
            let commit = graph
                .record(ordinal)
                .ok_or_else(|| corruption("commit graph record is missing"))?;
            if record.oid != commit.oid || record.first_parent != commit.parents.first().copied() {
                return corrupt("path-state record does not match its commit ordinal");
            }
        }
        Ok(index)
    }

    /// Return one positional record.
    #[must_use]
    pub fn record(&self, ordinal: u32) -> Option<&PathStateRecord> {
        let layer_index = self
            .descriptor
            .layers
            .partition_point(|layer| layer.base_ordinal <= ordinal)
            .checked_sub(1)?;
        let reference = &self.descriptor.layers[layer_index];
        self.layers[layer_index]
            .records
            .get(ordinal.checked_sub(reference.base_ordinal)? as usize)
    }

    /// Resolve the exact last-change commit for each raw path at one commit.
    pub fn latest(
        &self,
        graph: &SplitCommitGraph,
        start: &[u8; 20],
        paths: &[&[u8]],
    ) -> Result<Vec<PathStateSummary>> {
        let start_ordinal = graph
            .ordinal(start)
            .ok_or_else(|| corruption("path-state start commit is absent from the graph"))?;
        let root = self
            .record(start_ordinal)
            .ok_or_else(|| corruption("path-state start record is missing"))?
            .root;
        paths
            .iter()
            .map(|path| {
                validate_path(path, false)?;
                let ordinal = self
                    .lookup(root, path)?
                    .ok_or_else(|| corruption("path-state has no value for a visible path"))?;
                if ordinal > start_ordinal {
                    return corrupt("path-state points to a future commit");
                }
                let record = self
                    .record(ordinal)
                    .ok_or_else(|| corruption("path-state summary record is missing"))?;
                Ok(PathStateSummary {
                    oid: record.oid,
                    author: record.author.clone(),
                    author_seconds: record.author_seconds,
                    message: record.message.clone(),
                })
            })
            .collect()
    }

    fn lookup(&self, root: PathStateNodeRef, path: &[u8]) -> Result<Option<u32>> {
        let mut current = root;
        let mut reset = None;
        for component in path.split(|byte| *byte == b'/') {
            let node = self.node(current)?;
            reset = reset.max(node.reset);
            let Some(next) = node.children.get(component) else {
                return Ok(None);
            };
            current = *next;
        }
        Ok(self
            .node(current)?
            .value
            .filter(|value| reset.is_none_or(|reset| *value >= reset)))
    }

    fn node(&self, reference: PathStateNodeRef) -> Result<&PathStateNode> {
        self.layers
            .get(reference.layer as usize)
            .and_then(|layer| layer.nodes.get(reference.index as usize))
            .ok_or_else(|| corruption("path-state node reference is out of bounds"))
    }
}

/// Pin one commit graph and its positional digest for a sequence of path-state checkpoints.
pub struct PathStateBuild<'a> {
    graph: &'a SplitCommitGraph,
    ordinal_digest: String,
    #[cfg(feature = "storage")]
    checkpoint: Option<storage::CheckpointVersion>,
}

impl<'a> PathStateBuild<'a> {
    #[must_use]
    pub fn new(graph: &'a SplitCommitGraph) -> Self {
        Self {
            graph,
            ordinal_digest: graph.ordinal_digest(),
            #[cfg(feature = "storage")]
            checkpoint: None,
        }
    }

    /// Append persistent trie roots for the commit-graph suffix missing from the base.
    pub fn append(
        &self,
        base: Option<PathStateIndex>,
        inputs: Vec<PathStateInput>,
    ) -> Result<PathStateWrite> {
        append_bound_path_state(base, self, inputs)
    }
}

/// Append persistent trie roots for the commit-graph suffix missing from the base.
pub fn append_path_state(
    base: Option<PathStateIndex>,
    graph: &SplitCommitGraph,
    inputs: Vec<PathStateInput>,
) -> Result<PathStateWrite> {
    PathStateBuild::new(graph).append(base, inputs)
}

fn append_bound_path_state(
    base: Option<PathStateIndex>,
    build: &PathStateBuild<'_>,
    inputs: Vec<PathStateInput>,
) -> Result<PathStateWrite> {
    let graph = build.graph;
    let base_count = base
        .as_ref()
        .map_or(0, |index| index.descriptor.commit_count);
    if base_count > graph.descriptor.commit_count {
        return corrupt("path-state base exceeds the commit graph");
    }
    if let Some(base) = &base
        && base.descriptor.commit_ordinal_digest != build.ordinal_digest
    {
        for ordinal in 0..base_count {
            let record = base
                .record(ordinal)
                .ok_or_else(|| corruption("path-state base record is missing"))?;
            let graph_record = graph
                .record(ordinal)
                .ok_or_else(|| corruption("path-state base commit is missing"))?;
            if record.oid != graph_record.oid
                || record.first_parent != graph_record.parents.first().copied()
            {
                return corrupt("path-state base does not match the commit graph prefix");
            }
        }
    }

    let mut by_oid = BTreeMap::new();
    for mut input in inputs {
        normalize_input(&mut input)?;
        if by_oid.insert(input.oid, input).is_some() {
            return corrupt("path-state inputs contain a duplicate commit");
        }
    }
    let target_count = base_count
        .checked_add(
            u32::try_from(by_oid.len())
                .map_err(|_| corruption("path-state input count overflows"))?,
        )
        .ok_or_else(|| corruption("path-state target count overflows"))?;
    if target_count > graph.descriptor.commit_count {
        return corrupt("path-state inputs exceed the commit graph");
    }

    let layer_ordinal = base.as_ref().map_or(0, |index| index.layers.len() as u32);
    let mut records = Vec::new();
    let mut nodes = Vec::new();
    for ordinal in base_count..target_count {
        let graph_record = graph
            .record(ordinal)
            .ok_or_else(|| corruption("path-state commit graph record is missing"))?;
        let input = by_oid
            .remove(&graph_record.oid)
            .ok_or_else(|| corruption("path-state input is incomplete"))?;
        let first_parent = graph_record.parents.first().copied();
        let expected_parent = first_parent
            .and_then(|parent| graph.record(parent))
            .map(|parent| parent.oid);
        if input.first_parent != expected_parent {
            return corrupt("path-state input first parent does not match the graph");
        }

        let parent_root = first_parent
            .and_then(|parent| record_from_parts(base.as_ref(), &records, base_count, parent))
            .map(|record| record.root);
        let mut root = match parent_root {
            Some(root) => {
                WorkingNode::from_node(node_from_parts(base.as_ref(), &nodes, layer_ordinal, root)?)
            }
            None => WorkingNode::default(),
        };
        for mutation in &input.mutations {
            apply_mutation(
                &mut root,
                mutation,
                ordinal,
                base.as_ref(),
                &nodes,
                layer_ordinal,
            )?;
        }
        let root = freeze_node(root, &mut nodes, layer_ordinal)?;
        records.push(PathStateRecord {
            oid: input.oid,
            first_parent,
            author: input.author,
            author_seconds: input.author_seconds,
            message: input.message,
            root,
        });
    }
    if !by_oid.is_empty() {
        return corrupt("path-state inputs contain commits outside the graph suffix");
    }

    let mut references = base
        .as_ref()
        .map(|index| index.descriptor.layers.clone())
        .unwrap_or_default();
    let mut layers = base.map_or_else(Vec::new, |index| index.layers);
    let mut objects = Vec::new();
    if !records.is_empty() {
        let mut layer = PathStateLayer {
            base_ordinal: base_count,
            records,
            nodes,
        };
        let mut first = layers.len();
        let mut commits = layer.records.len();
        // Carry a suffix of similar sizes. References into earlier layers stay
        // stable, so small appends never rewrite a much larger historical layer.
        while let Some(start) = first.checked_sub(COMPACTION_FAN_IN - 1) {
            if layers[start..first]
                .iter()
                .any(|previous| previous.records.len().ilog2() > commits.ilog2())
            {
                break;
            }
            commits += layers[start..first]
                .iter()
                .map(|previous| previous.records.len())
                .sum::<usize>();
            first = start;
        }
        first = first.min(MAX_LAYERS_BEFORE_COMPACTION - 1);
        if first < layers.len() {
            layers.push(layer);
            layer = compact_layers(&layers, first)?;
            layers.truncate(first);
            references.truncate(first);
        }
        let encoded = encode_layer(&layer)?;
        let bytes = encoded.bytes;
        let hash = blake3::hash(&bytes).to_hex().to_string();
        let reference = PathStateLayerRef {
            path: path_state_layer_path(&hash),
            hash,
            base_ordinal: layer.base_ordinal,
            commit_count: layer.records.len() as u32,
            node_count: layer.nodes.len() as u32,
            bytes: bytes.len() as u64,
            decoded_bytes: (encoded.decoded_bytes > bytes.len() as u64)
                .then_some(encoded.decoded_bytes),
            pages: encoded.pages,
        };
        references.push(reference.clone());
        objects.push(PathStateLayerObject { reference, bytes });
        layers.push(layer);
    }
    let descriptor = PathStateDescriptor {
        version: DESCRIPTOR_VERSION,
        generation: graph.descriptor.generation,
        pack_index_hash: graph.descriptor.pack_index_hash.clone(),
        git_validation_digest: graph.descriptor.git_validation_digest.clone(),
        commit_ordinal_digest: build.ordinal_digest.clone(),
        commit_count: target_count,
        layers: references,
    };
    validate_descriptor_shape(&descriptor)?;
    // The base is immutable and was fully verified on construction/load. New
    // records and trie references are built from checked inputs above; scanning
    // every retained edge on each checkpoint makes construction quadratic.
    let index = PathStateIndex {
        descriptor: descriptor.clone(),
        layers,
    };
    let descriptor_bytes = serde_json::to_vec(&descriptor).map_err(|source| {
        MetadataError::Internal(format!("path-state descriptor encode: {source}"))
    })?;
    if descriptor_bytes.len() as u64 > MAX_DESCRIPTOR_BYTES {
        return corrupt("path-state descriptor exceeds its byte bound");
    }
    Ok(PathStateWrite {
        descriptor_hash: blake3::hash(&descriptor_bytes).to_hex().to_string(),
        descriptor_bytes,
        layers: objects,
        index,
    })
}

fn compact_layers(layers: &[PathStateLayer], first: usize) -> Result<PathStateLayer> {
    let mut remapped = layers[first..]
        .iter()
        .map(|layer| vec![None; layer.nodes.len()])
        .collect::<Vec<_>>();
    let mut nodes = Vec::new();
    let mut records = Vec::new();
    for layer in &layers[first..] {
        for record in &layer.records {
            let mut record = record.clone();
            record.root =
                copy_compacted_node(record.root, layers, first as u32, &mut remapped, &mut nodes)?;
            records.push(record);
        }
    }
    Ok(PathStateLayer {
        base_ordinal: layers[first].base_ordinal,
        records,
        nodes,
    })
}

fn copy_compacted_node(
    source: PathStateNodeRef,
    layers: &[PathStateLayer],
    first: u32,
    remapped: &mut [Vec<Option<u32>>],
    nodes: &mut Vec<PathStateNode>,
) -> Result<PathStateNodeRef> {
    if source.layer < first {
        return Ok(source);
    }
    let slot = (source.layer - first) as usize;
    let index = source.index as usize;
    let node = layers
        .get(source.layer as usize)
        .and_then(|layer| layer.nodes.get(index))
        .ok_or_else(|| corruption("path-state compaction source node is missing"))?;
    if let Some(index) = remapped[slot][index] {
        return Ok(PathStateNodeRef {
            layer: first,
            index,
        });
    }
    let mut children = node.children.clone();
    for child in children.values_mut() {
        *child = copy_compacted_node(*child, layers, first, remapped, nodes)?;
    }
    let reference = PathStateNodeRef {
        layer: first,
        index: u32::try_from(nodes.len())
            .map_err(|_| corruption("compacted path-state has too many nodes"))?,
    };
    nodes.push(PathStateNode {
        value: node.value,
        reset: node.reset,
        children,
    });
    remapped[slot][index] = Some(reference.index);
    Ok(reference)
}

fn record_from_parts<'a>(
    base: Option<&'a PathStateIndex>,
    records: &'a [PathStateRecord],
    base_count: u32,
    ordinal: u32,
) -> Option<&'a PathStateRecord> {
    if ordinal < base_count {
        base?.record(ordinal)
    } else {
        records.get(ordinal.checked_sub(base_count)? as usize)
    }
}

fn node_from_parts<'a>(
    base: Option<&'a PathStateIndex>,
    nodes: &'a [PathStateNode],
    layer_ordinal: u32,
    reference: PathStateNodeRef,
) -> Result<&'a PathStateNode> {
    if reference.layer == layer_ordinal {
        return nodes
            .get(reference.index as usize)
            .ok_or_else(|| corruption("path-state current-layer node is missing"));
    }
    base.and_then(|index| index.layers.get(reference.layer as usize))
        .and_then(|layer| layer.nodes.get(reference.index as usize))
        .ok_or_else(|| corruption("path-state base node is missing"))
}

#[derive(Debug, Default)]
struct WorkingNode {
    value: Option<u32>,
    reset: Option<u32>,
    children: BTreeMap<Arc<[u8]>, WorkingChild>,
}

#[derive(Debug)]
enum WorkingChild {
    Shared(PathStateNodeRef),
    Owned(Box<WorkingNode>),
}

impl WorkingNode {
    fn from_node(node: &PathStateNode) -> Self {
        Self {
            value: node.value,
            reset: node.reset,
            children: node
                .children
                .iter()
                .map(|(name, reference)| (name.clone(), WorkingChild::Shared(*reference)))
                .collect(),
        }
    }
}

fn apply_mutation(
    root: &mut WorkingNode,
    mutation: &PathStateMutation,
    ordinal: u32,
    base: Option<&PathStateIndex>,
    nodes: &[PathStateNode],
    layer_ordinal: u32,
) -> Result<()> {
    if mutation.path.is_empty() {
        if mutation.reset {
            root.reset = Some(ordinal);
        }
        root.value = mutation.present.then_some(ordinal);
        return Ok(());
    }
    let components = mutation
        .path
        .split(|byte| *byte == b'/')
        .collect::<Vec<_>>();
    apply_components(
        root,
        &components,
        mutation,
        ordinal,
        base,
        nodes,
        layer_ordinal,
    )
}

fn apply_components(
    node: &mut WorkingNode,
    components: &[&[u8]],
    mutation: &PathStateMutation,
    ordinal: u32,
    base: Option<&PathStateIndex>,
    nodes: &[PathStateNode],
    layer_ordinal: u32,
) -> Result<()> {
    let name = components
        .first()
        .ok_or_else(|| corruption("path-state mutation has no component"))?;
    if components.len() == 1 {
        let mut child =
            take_working_child(node.children.remove(*name), base, nodes, layer_ordinal)?;
        // Retain deletion/reset history without walking every old descendant.
        // The reset ordinal masks old visible values, while old roots stay immutable.
        if mutation.reset || !mutation.present {
            child.reset = Some(ordinal);
        }
        child.value = mutation.present.then_some(ordinal);
        node.children
            .insert(Arc::from(*name), WorkingChild::Owned(Box::new(child)));
        return Ok(());
    }

    let mut child = take_working_child(node.children.remove(*name), base, nodes, layer_ordinal)?;
    apply_components(
        &mut child,
        &components[1..],
        mutation,
        ordinal,
        base,
        nodes,
        layer_ordinal,
    )?;
    node.children
        .insert(Arc::from(*name), WorkingChild::Owned(Box::new(child)));
    Ok(())
}

fn take_working_child(
    child: Option<WorkingChild>,
    base: Option<&PathStateIndex>,
    nodes: &[PathStateNode],
    layer_ordinal: u32,
) -> Result<WorkingNode> {
    match child {
        Some(WorkingChild::Owned(node)) => Ok(*node),
        Some(WorkingChild::Shared(reference)) => Ok(WorkingNode::from_node(node_from_parts(
            base,
            nodes,
            layer_ordinal,
            reference,
        )?)),
        None => Ok(WorkingNode::default()),
    }
}

fn freeze_node(
    node: WorkingNode,
    nodes: &mut Vec<PathStateNode>,
    layer_ordinal: u32,
) -> Result<PathStateNodeRef> {
    if node.children.len() > MAX_CHILDREN_PER_NODE {
        return corrupt("path-state node has too many children");
    }
    let mut children = BTreeMap::new();
    for (name, child) in node.children {
        let reference = match child {
            WorkingChild::Shared(reference) => reference,
            WorkingChild::Owned(child) => freeze_node(*child, nodes, layer_ordinal)?,
        };
        children.insert(name, reference);
    }
    let index = u32::try_from(nodes.len())
        .map_err(|_| corruption("path-state layer has too many nodes"))?;
    nodes.push(PathStateNode {
        value: node.value,
        reset: node.reset,
        children,
    });
    Ok(PathStateNodeRef {
        layer: layer_ordinal,
        index,
    })
}

fn normalize_input(input: &mut PathStateInput) -> Result<()> {
    if input.author.len() > MAX_AUTHOR_BYTES || input.message.len() > MAX_MESSAGE_BYTES {
        return corrupt("path-state commit summary exceeds its byte limit");
    }
    let mut mutations = BTreeMap::new();
    for mutation in input.mutations.drain(..) {
        validate_path(&mutation.path, true)?;
        match mutations.entry(mutation.path.clone()) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(mutation);
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                let current = entry.get_mut();
                current.present = mutation.present;
                current.reset |= mutation.reset;
            }
        }
    }
    if mutations.len() > MAX_MUTATIONS_PER_COMMIT {
        return corrupt("path-state commit has too many mutations");
    }
    input.mutations = mutations.into_values().collect();
    Ok(())
}

fn validate_path(path: &[u8], allow_root: bool) -> Result<()> {
    if path.len() > MAX_PATH_BYTES
        || path.contains(&0)
        || (!path.is_empty() && path.split(|byte| *byte == b'/').any(<[u8]>::is_empty))
        || path.split(|byte| *byte == b'/').count() > MAX_PATH_COMPONENTS
        || (path.is_empty() && !allow_root)
    {
        return corrupt("path-state mutation contains an invalid Git path");
    }
    Ok(())
}

fn validate_descriptor(descriptor: &PathStateDescriptor, layers: &[PathStateLayer]) -> Result<()> {
    validate_descriptor_shape(descriptor)?;
    if descriptor.layers.len() != layers.len() {
        return corrupt("path-state descriptor layer count does not match loaded layers");
    }
    for (layer_ordinal, (reference, layer)) in descriptor.layers.iter().zip(layers).enumerate() {
        if reference.base_ordinal != layer.base_ordinal
            || reference.commit_count as usize != layer.records.len()
            || reference.node_count as usize != layer.nodes.len()
        {
            return corrupt("path-state layer does not match its descriptor reference");
        }
        for record in &layer.records {
            validate_node_ref(record.root, layer_ordinal, layers)?;
            if record.author.len() > MAX_AUTHOR_BYTES || record.message.len() > MAX_MESSAGE_BYTES {
                return corrupt("path-state record exceeds its summary limits");
            }
        }
        for (node_index, node) in layer.nodes.iter().enumerate() {
            if node
                .value
                .into_iter()
                .chain(node.reset)
                .any(|value| value >= descriptor.commit_count)
                || node.children.len() > MAX_CHILDREN_PER_NODE
            {
                return corrupt("path-state node exceeds its limits");
            }
            for (name, child) in &node.children {
                if name.is_empty() || name.contains(&b'/') || name.contains(&0) {
                    return corrupt("path-state node has an invalid child name");
                }
                validate_node_ref(*child, layer_ordinal, layers)?;
                if child.layer == layer_ordinal as u32 && child.index as usize >= node_index {
                    return corrupt("path-state node graph is not acyclic");
                }
            }
        }
    }
    Ok(())
}

fn validate_node_ref(
    reference: PathStateNodeRef,
    maximum_layer: usize,
    layers: &[PathStateLayer],
) -> Result<()> {
    if reference.layer as usize > maximum_layer
        || layers
            .get(reference.layer as usize)
            .and_then(|layer| layer.nodes.get(reference.index as usize))
            .is_none()
    {
        return corrupt("path-state node reference is out of bounds");
    }
    Ok(())
}

fn validate_descriptor_shape(descriptor: &PathStateDescriptor) -> Result<()> {
    if descriptor.version != DESCRIPTOR_VERSION
        || descriptor.layers.len() > MAX_LAYERS_BEFORE_COMPACTION
    {
        return corrupt("unsupported path-state descriptor version");
    }
    validate_content_hash(
        &descriptor.pack_index_hash,
        "path-state pack index hash",
        "path-state descriptor",
    )?;
    validate_content_hash(
        &descriptor.git_validation_digest,
        "path-state Git validation digest",
        "path-state descriptor",
    )?;
    validate_content_hash(
        &descriptor.commit_ordinal_digest,
        "path-state commit ordinal digest",
        "path-state descriptor",
    )?;
    let mut next = 0u32;
    for reference in &descriptor.layers {
        validate_content_hash(
            &reference.hash,
            "path-state layer hash",
            "path-state descriptor",
        )?;
        if reference.decoded_bytes() < reference.bytes
            || reference.path != path_state_layer_path(&reference.hash)
            || reference.base_ordinal != next
            || reference.commit_count == 0
            || reference.node_count == 0
            || reference.pages.records.count != reference.commit_count
            || reference.pages.nodes.count != reference.node_count
        {
            return corrupt("invalid path-state layer reference");
        }
        reference
            .pages
            .records
            .validate(paged::Kind::Records, reference.bytes)?;
        reference
            .pages
            .nodes
            .validate(paged::Kind::Nodes, reference.bytes)?;
        if reference.pages.records.first != 0u32.to_be_bytes()
            || reference.pages.nodes.first != 0u32.to_be_bytes()
        {
            return corrupt("positional layer roots do not start at zero");
        }
        if let Some(names) = &reference.pages.names {
            names.validate(paged::Kind::Names, reference.bytes)?;
        }
        next = next
            .checked_add(reference.commit_count)
            .ok_or_else(|| corruption("path-state commit count overflows"))?;
    }
    if next != descriptor.commit_count {
        return corrupt("path-state descriptor commit count does not match its layers");
    }
    Ok(())
}

/// Return the immutable path for one encoded layer.
#[must_use]
pub fn path_state_layer_path(hash: &str) -> String {
    format!("metadata/path-state/layers/{hash}.bin")
}

/// Return the mutable construction-checkpoint path for one Git generation.
#[must_use]
pub fn path_state_checkpoint_path(git_validation_digest: &str) -> String {
    format!("metadata/path-state/work/{git_validation_digest}.json")
}

fn corruption(reason: &str) -> MetadataError {
    MetadataError::CorruptObject {
        path: "path-state".to_owned(),
        reason: reason.to_owned(),
    }
}

fn corrupt<T>(reason: &str) -> Result<T> {
    Err(corruption(reason))
}

#[cfg(any(feature = "storage", test))]
fn corrupt_at<T>(path: &str, reason: &str) -> Result<T> {
    Err(MetadataError::CorruptObject {
        path: path.to_owned(),
        reason: reason.to_owned(),
    })
}

#[cfg(test)]
mod tests {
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
                let actual =
                    load_path_state(&store, &layout, &write.descriptor_hash, &graph, 1 << 20)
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
        let layers = write
            .layers
            .iter()
            .map(|layer| {
                decode_layer(
                    &layer.bytes,
                    &layer.reference,
                    "layer",
                    &mut crate::pages::PageAudit::new(u64::MAX),
                )
                .expect("layer")
            })
            .collect();
        PathStateIndex::new(descriptor, layers, graph).expect("index")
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
        assert!(resumed.layers().len() < 40);
        for n in 1..=40 {
            let paths = [b"tree/\xff".as_slice(), b"tree/stable".as_slice()];
            assert_eq!(
                resumed.latest(&graph, &[n; 20], &paths).unwrap(),
                complete.latest(&graph, &[n; 20], &paths).unwrap(),
                "commit {n}"
            );
        }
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

        let resumed =
            load_path_state_checkpoint(&store, &layout, &graph, DEFAULT_MAX_PATH_STATE_BYTES)
                .await
                .expect("load checkpoint")
                .expect("checkpoint exists");

        assert_eq!(resumed.descriptor.commit_count, 1);

        let replacement_hash = "e".repeat(64);
        publish_path_state_checkpoint(&store, &layout, &graph, &replacement_hash, 0, None)
            .await
            .expect("monotonic no-op");
        let checkpoint = load_path_state_checkpoint_record(
            &store,
            &layout,
            &graph.descriptor.git_validation_digest,
        )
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
        let checkpoint = load_path_state_checkpoint_record(
            &store,
            &layout,
            &graph.descriptor.git_validation_digest,
        )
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
        let resumed =
            load_path_state_checkpoint(&store, &layout, &graph, DEFAULT_MAX_PATH_STATE_BYTES)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(resumed.descriptor().commit_count, 3);
    }
}
