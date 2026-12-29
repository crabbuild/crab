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
#[cfg(feature = "storage")]
mod resume;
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
pub use reader::{PathChange, PathStateReader};
#[cfg(feature = "storage")]
mod storage;

#[cfg(any(feature = "storage", test))]
use codec::decode_layer;
use codec::encode_layer;
#[cfg(feature = "storage")]
pub use storage::{
    load_path_state, load_path_state_checkpoint_record, load_path_state_descriptor,
    open_path_state, open_path_state_checkpoint, publish_path_state_checkpoint, upload_path_state,
    verify_path_state,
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
///
/// It bounds storage and the work of a complete check. Nothing holds all layers in memory.
pub const DEFAULT_MAX_PATH_STATE_BYTES: u64 = 1024 * 1024 * 1024;

/// Decoded bytes of stored layers that one append merges, or that a build keeps whole.
/// In memory they take about twice as much.
const MAX_WHOLE_BYTES: u64 = 96 * 1024 * 1024;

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

/// Validated persistent path-state index, as far as this process has read it.
///
/// A loaded index holds every layer. An opened one holds its descriptor, and
/// what `PathStateBuild::read_stored` added for the next append. One that comes
/// from a write holds its newest layers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathStateIndex {
    descriptor: PathStateDescriptor,
    layers: Vec<LayerState>,
    /// Commits in the graph whose order the descriptor's digest pins.
    graph_commits: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LayerState {
    Whole(PathStateLayer),
    #[cfg(feature = "storage")]
    Stored(StoredLayer),
}

/// Parts of a stored layer by their index in it.
#[cfg(feature = "storage")]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct StoredLayer {
    /// Every component name in stored order, once a node needed them.
    names: Vec<Arc<[u8]>>,
    records: BTreeMap<u32, PathStateRecord>,
    nodes: BTreeMap<u32, PathStateNode>,
}

impl LayerState {
    #[cfg(feature = "storage")]
    fn is_stored(&self) -> bool {
        matches!(self, Self::Stored(_))
    }

    fn record(&self, index: u32) -> Option<&PathStateRecord> {
        match self {
            Self::Whole(layer) => layer.records.get(index as usize),
            #[cfg(feature = "storage")]
            Self::Stored(layer) => layer.records.get(&index),
        }
    }

    fn node(&self, index: u32) -> Option<&PathStateNode> {
        match self {
            Self::Whole(layer) => layer.nodes.get(index as usize),
            #[cfg(feature = "storage")]
            Self::Stored(layer) => layer.nodes.get(&index),
        }
    }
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

    /// Consume uploaded bytes and return the index that the next append continues.
    ///
    /// It holds only its newest layers, so `PathStateBuild::read_stored` has to prepare
    /// that append. A long build could not keep all layers in memory.
    #[must_use]
    pub fn into_index(self) -> PathStateIndex {
        #[cfg(feature = "storage")]
        let index = self.index.released(MAX_WHOLE_BYTES);
        #[cfg(not(feature = "storage"))]
        let index = self.index;
        index
    }
}

impl PathStateIndex {
    /// Return the validated descriptor without allowing mutation of its binding.
    #[must_use]
    pub fn descriptor(&self) -> &PathStateDescriptor {
        &self.descriptor
    }

    /// Bind a validated descriptor to its commit graph before reading any layer.
    #[cfg(feature = "storage")]
    fn open(descriptor: PathStateDescriptor, graph: &SplitCommitGraph) -> Result<Self> {
        if descriptor.generation != graph.descriptor.generation
            || descriptor.pack_index_hash != graph.descriptor.pack_index_hash
            || descriptor.git_validation_digest != graph.descriptor.git_validation_digest
            || descriptor.commit_count > graph.descriptor.commit_count
            || descriptor.commit_ordinal_digest != graph.ordinal_digest()
        {
            return corrupt("path-state descriptor does not match its commit graph");
        }
        Ok(Self {
            layers: vec![LayerState::Stored(StoredLayer::default()); descriptor.layers.len()],
            descriptor,
            graph_commits: graph.descriptor.commit_count,
        })
    }

    /// Forget what this index read of all layers but its last ones, which take up to
    /// `bytes`. The newest layer stays, whatever its size, because most nodes that the
    /// next append copies are there.
    #[cfg(feature = "storage")]
    fn released(mut self, bytes: u64) -> Self {
        let mut following = 0;
        for (layer, reference) in self.layers.iter_mut().zip(&self.descriptor.layers).rev() {
            let is_newest = following == 0;
            following += reference.decoded_bytes();
            if is_newest || following <= bytes {
                continue;
            }
            // Later appends copy other nodes of a stored layer, but read all of its names.
            let names = match layer {
                LayerState::Stored(stored) => std::mem::take(&mut stored.names),
                LayerState::Whole(_) => Vec::new(),
            };
            *layer = LayerState::Stored(StoredLayer {
                names,
                ..StoredLayer::default()
            });
        }
        self
    }

    /// Whether a stored layer fits into memory beside those that this index holds whole.
    #[cfg(feature = "storage")]
    fn has_room_for(&self, position: usize) -> bool {
        let layers = self.layers.iter().zip(&self.descriptor.layers);
        let whole = layers.filter(|(layer, _)| !layer.is_stored());
        let held = whole.map(|(_, reference)| reference.decoded_bytes());
        held.sum::<u64>() + self.descriptor.layers[position].decoded_bytes() <= MAX_WHOLE_BYTES
    }

    /// Return one positional record that this index holds.
    #[must_use]
    pub fn record(&self, ordinal: u32) -> Option<&PathStateRecord> {
        let layer = self.descriptor.layer_of(ordinal)?;
        self.layers[layer].record(ordinal - self.descriptor.layers[layer].base_ordinal)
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
        self.held_node(reference)
            .ok_or_else(|| corruption("path-state node reference is out of bounds"))
    }

    fn held_node(&self, reference: PathStateNodeRef) -> Option<&PathStateNode> {
        self.layers
            .get(reference.layer as usize)?
            .node(reference.index)
    }
}

impl PathStateDescriptor {
    /// Position of the layer that holds one commit's record.
    fn layer_of(&self, ordinal: u32) -> Option<usize> {
        if ordinal >= self.commit_count {
            return None;
        }
        self.layers
            .partition_point(|layer| layer.base_ordinal <= ordinal)
            .checked_sub(1)
    }

    /// Check that a stored reference names a node, written before its parent.
    #[cfg(any(feature = "storage", test))]
    fn validate_node(
        &self,
        node: PathStateNodeRef,
        parent: Option<PathStateNodeRef>,
    ) -> Result<()> {
        if self
            .layers
            .get(node.layer as usize)
            .is_none_or(|layer| node.index >= layer.node_count)
            || parent.is_some_and(|parent| node >= parent)
        {
            return corrupt("path-state node reference is out of bounds or cyclic");
        }
        Ok(())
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
    ///
    /// `read_stored` prepares a base that does not hold every layer. The append fails
    /// if a part that it needs was not read.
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
    // A graph only ever grows at its end, so the digest that bound the base to
    // its own graph also proves that this graph starts with the same commits.
    if let Some(base) = &base
        && base.descriptor.commit_ordinal_digest != build.ordinal_digest
        && graph
            .prefix_digest(base.graph_commits)
            .is_none_or(|digest| digest != base.descriptor.commit_ordinal_digest)
    {
        return corrupt("path-state base does not match the commit graph prefix");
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

        let mut root = match first_parent {
            Some(parent) => {
                let root = record_from_parts(base.as_ref(), &records, base_count, parent)
                    .ok_or_else(|| unread("record"))?
                    .root;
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
        let first = compaction_start(&references, target_count - base_count);
        if first < layers.len() {
            layer = compact_layers(layers.split_off(first), layer, first)?;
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
        layers.push(LayerState::Whole(layer));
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
    // The base is immutable, and whatever it holds was verified when it was
    // read or built. New records and trie references are built from checked
    // inputs above; scanning every retained edge on each checkpoint makes
    // construction quadratic.
    let index = PathStateIndex {
        descriptor: descriptor.clone(),
        layers,
        graph_commits: graph.descriptor.commit_count,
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

/// First layer that an append of `added` commits merges into its own.
///
/// Three layers at a time join it while they are not much larger than all that
/// follows them. References into earlier layers stay stable, so small appends never
/// rewrite a much larger historical layer. A merge holds its layers in memory, so it
/// ends at `MAX_WHOLE_BYTES` even among layers of similar size.
fn compaction_start(layers: &[PathStateLayerRef], added: u32) -> usize {
    let mut first = layers.len();
    // Nobody knows the size of the added layer yet. Expect commits like the last ones.
    let mut following = layers.last().map_or(0, |last| {
        last.decoded_bytes().saturating_mul(added.into()) / u64::from(last.commit_count.max(1))
    });
    let mut merged = 0;
    while let Some(start) = first.checked_sub(COMPACTION_FAN_IN - 1) {
        let group = layers[start..first]
            .iter()
            .rev()
            .map(PathStateLayerRef::decoded_bytes);
        let bytes = group.clone().sum::<u64>();
        if bytes > following.saturating_mul(COMPACTION_FAN_IN as u64) {
            break;
        }
        for layer in group {
            merged += layer;
            if merged > MAX_WHOLE_BYTES {
                return first.min(MAX_LAYERS_BEFORE_COMPACTION - 1);
            }
            first -= 1;
        }
        following += bytes;
    }
    first.min(MAX_LAYERS_BEFORE_COMPACTION - 1)
}

/// Merge the layers from position `first` on with the commits that follow them.
///
/// A layer holds the nodes of its commits one after the other, and each node after the
/// ones that it refers to. So the merged layer is all layers behind each other.
fn compact_layers(
    stored: Vec<LayerState>,
    added: PathStateLayer,
    first: usize,
) -> Result<PathStateLayer> {
    let mut layers = stored
        .into_iter()
        .map(|layer| match layer {
            LayerState::Whole(layer) => Ok(layer),
            #[cfg(feature = "storage")]
            LayerState::Stored(_) => Err(unread("layer")),
        })
        .collect::<Result<Vec<_>>>()?;
    let mut merged = PathStateLayer {
        base_ordinal: layers.first().unwrap_or(&added).base_ordinal,
        records: Vec::new(),
        nodes: Vec::new(),
    };
    layers.push(added);
    let first = first as u32;
    // Where the nodes of each layer begin in the merged one.
    let mut starts = Vec::with_capacity(layers.len());
    for mut layer in layers {
        starts.push(
            u32::try_from(merged.nodes.len())
                .map_err(|_| corruption("compacted path-state has too many nodes"))?,
        );
        let roots = layer.records.iter_mut().map(|record| &mut record.root);
        let children = layer.nodes.iter_mut().map(|node| &mut node.children);
        for reference in roots.chain(children.flat_map(BTreeMap::values_mut)) {
            let Some(source) = reference.layer.checked_sub(first) else {
                continue;
            };
            let index = starts
                .get(source as usize)
                .and_then(|start| start.checked_add(reference.index))
                .ok_or_else(|| corruption("path-state compaction source node is missing"))?;
            *reference = PathStateNodeRef {
                layer: first,
                index,
            };
        }
        merged.records.append(&mut layer.records);
        merged.nodes.append(&mut layer.nodes);
    }
    Ok(merged)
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
    base.and_then(|index| index.held_node(reference))
        .ok_or_else(|| unread("node"))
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
    // Collecting fills the tree nodes of the map, while inserts in order leave them
    // half empty. Child maps are nearly all that a build holds in memory.
    let children = node
        .children
        .into_iter()
        .map(|(name, child)| {
            let reference = match child {
                WorkingChild::Shared(reference) => reference,
                WorkingChild::Owned(child) => freeze_node(*child, nodes, layer_ordinal)?,
            };
            Ok((name, reference))
        })
        .collect::<Result<_>>()?;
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

/// Check one decoded layer against its descriptor and the commits it covers.
#[cfg(any(feature = "storage", test))]
fn validate_layer(
    descriptor: &PathStateDescriptor,
    position: usize,
    layer: &PathStateLayer,
    graph: &SplitCommitGraph,
) -> Result<()> {
    let reference = descriptor
        .layers
        .get(position)
        .ok_or_else(|| corruption("path-state layer is absent from its descriptor"))?;
    if reference.base_ordinal != layer.base_ordinal
        || reference.commit_count as usize != layer.records.len()
        || reference.node_count as usize != layer.nodes.len()
    {
        return corrupt("path-state layer does not match its descriptor reference");
    }
    for (ordinal, record) in (layer.base_ordinal..).zip(&layer.records) {
        let commit = graph
            .record(ordinal)
            .ok_or_else(|| corruption("commit graph record is missing"))?;
        if record.oid != commit.oid || record.first_parent != commit.parents.first().copied() {
            return corrupt("path-state record does not match its commit ordinal");
        }
        descriptor.validate_node(record.root, None)?;
        if record.root.layer as usize > position {
            return corrupt("path-state record root points to a future layer");
        }
        if record.author.len() > MAX_AUTHOR_BYTES || record.message.len() > MAX_MESSAGE_BYTES {
            return corrupt("path-state record exceeds its summary limits");
        }
    }
    for (index, node) in (0..).zip(&layer.nodes) {
        if node
            .value
            .into_iter()
            .chain(node.reset)
            .any(|value| value >= descriptor.commit_count)
            || node.children.len() > MAX_CHILDREN_PER_NODE
        {
            return corrupt("path-state node exceeds its limits");
        }
        let parent = PathStateNodeRef {
            layer: position as u32,
            index,
        };
        for (name, child) in &node.children {
            if name.is_empty() || name.contains(&b'/') || name.contains(&0) {
                return corrupt("path-state node has an invalid child name");
            }
            descriptor.validate_node(*child, Some(parent))?;
        }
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

// Only `PathStateBuild::read_stored` knows what an append visits, so a missing
// part means that a caller skipped it. That is no reason to rebuild the index.
fn unread(part: &str) -> MetadataError {
    MetadataError::Internal(format!(
        "path-state append needs a stored {part} that was not read"
    ))
}

#[cfg(any(feature = "storage", test))]
fn corrupt_at<T>(path: &str, reason: &str) -> Result<T> {
    Err(MetadataError::CorruptObject {
        path: path.to_owned(),
        reason: reason.to_owned(),
    })
}

#[cfg(test)]
mod tests;
