//! Persistent authenticated ancestor sets; full intervals collapse shared subtrees.
use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::BTreeSet;

use super::{
    CommitGraphLayer, CommitGraphLayerRef, CommitGraphRecord, Result, corrupt, corrupt_at,
};
use crate::error::MetadataError;
use crate::pages::{HeldPages, Kind, PageRef, Rows};
use crate::validation::corrupt_object;

/// Every stored node takes more, because its hashes do not compress.
const LEAST_NODE_BYTES: u64 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Reference {
    pub(super) hash: [u8; 32],
    pub(super) start: u32,
    pub(super) height: u8,
}

impl Reference {
    pub(super) fn end(self) -> u64 {
        u64::from(self.start) + (1u64 << self.height)
    }

    #[cfg(feature = "storage")]
    pub(super) fn contains(self, ordinal: u32) -> bool {
        ordinal >= self.start && u64::from(ordinal) < self.end()
    }

    pub(super) fn encode(self) -> Vec<u8> {
        let mut bytes = self.hash.to_vec();
        bytes.extend_from_slice(&self.start.to_le_bytes());
        bytes.push(self.height);
        bytes
    }

    pub(super) fn decode(bytes: &[u8], path: &str) -> Result<Self> {
        if bytes.len() != 37 {
            return corrupt_at(path, "invalid ancestry reference length");
        }
        let mut hash = [0; 32];
        hash.copy_from_slice(&bytes[..32]);
        let mut start = [0; 4];
        start.copy_from_slice(&bytes[32..36]);
        let reference = Self {
            hash,
            start: u32::from_le_bytes(start),
            height: bytes[36],
        };
        if reference.height > 32
            || u64::from(reference.start) & ((1u64 << reference.height) - 1) != 0
        {
            return corrupt_at(path, "invalid ancestry interval");
        }
        Ok(reference)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Node {
    pub(super) reference: Reference,
    pub(super) children: Option<[Reference; 2]>,
}

impl Node {
    fn new(start: u32, height: u8, children: Option<[Reference; 2]>) -> Self {
        let mut node = Self {
            reference: Reference {
                hash: [0; 32],
                start,
                height,
            },
            children,
        };
        node.reference.hash = *blake3::hash(&node.encode()).as_bytes();
        node
    }

    pub(super) fn encode(self) -> Vec<u8> {
        let mut bytes = vec![u8::from(self.children.is_some()), self.reference.height];
        bytes.extend_from_slice(&self.reference.start.to_le_bytes());
        if let Some(children) = self.children {
            for child in children {
                bytes.extend_from_slice(&child.encode());
            }
        }
        bytes
    }

    pub(super) fn decode(bytes: &[u8], expected: Reference, path: &str) -> Result<Self> {
        if !matches!(bytes.len(), 6 | 80) || *blake3::hash(bytes).as_bytes() != expected.hash {
            return corrupt_at(path, "ancestry node identity or length mismatch");
        }
        let children = match bytes[0] {
            0 if bytes.len() == 6 => None,
            1 if bytes.len() == 80 => Some([
                Reference::decode(&bytes[6..43], path)?,
                Reference::decode(&bytes[43..80], path)?,
            ]),
            _ => return corrupt_at(path, "invalid ancestry node kind"),
        };
        let mut start = [0; 4];
        start.copy_from_slice(&bytes[2..6]);
        if u32::from_le_bytes(start) != expected.start || bytes[1] != expected.height {
            return corrupt_at(path, "ancestry node disagrees with its reference");
        }
        if let Some([left, right]) = children {
            if expected.height == 0 {
                return corrupt_at(path, "ancestry branch has zero height");
            }
            let middle = u64::from(expected.start) + (1u64 << (expected.height - 1));
            if left.height >= expected.height
                || right.height >= expected.height
                || left.start < expected.start
                || left.end() > middle
                || u64::from(right.start) < middle
                || right.end() > expected.end()
                || (left.height == expected.height - 1
                    && right.height == left.height
                    && left.hash == Self::new(left.start, left.height, None).reference.hash
                    && right.hash == Self::new(right.start, right.height, None).reference.hash)
            {
                return corrupt_at(path, "invalid or noncanonical ancestry branch");
            }
        }
        Ok(Self {
            reference: expected,
            children,
        })
    }
}

/// Sets that one layer of an earlier graph stores.
struct StoredLayer {
    base_ordinal: u32,
    roots: PageRef,
    nodes: PageRef,
    pages: HeldPages,
}

/// The ancestor sets that the commits of a graph add to its stored layers.
///
/// Stored sets are read as new commits build on them, so an append costs what
/// it adds. Without stored layers, the index makes the sets of all commits.
#[derive(Default)]
pub(super) struct Index {
    stored: Vec<StoredLayer>,
    /// Ordinal of the first commit that no stored layer has.
    first: u32,
    /// One set for each commit from `first` on.
    roots: Vec<Reference>,
    nodes: BTreeMap<[u8; 32], Node>,
    /// The first commit that needs each node, for nodes that no stored layer has.
    first_use: BTreeMap<[u8; 32], u32>,
}

impl Index {
    /// Index the sets of all commits in `layers`, a complete graph.
    ///
    /// `stored` holds the verified bytes of the layers in `references`, which are
    /// the oldest of the graph, or nothing.
    ///
    /// Fails as soon as `max_bytes` certainly cannot store the new sets. The sets of
    /// a much longer history would take all memory first.
    pub(super) fn build(
        references: &[CommitGraphLayerRef],
        stored: Vec<bytes::Bytes>,
        layers: &[CommitGraphLayer],
        max_bytes: u64,
    ) -> Result<Self> {
        let mut index = Self::default();
        for (reference, bytes) in references.iter().zip(stored) {
            let pages = reference
                .pages
                .as_ref()
                .ok_or_else(|| corrupt_object("ancestry", "stored layer has no sets"))?;
            index.stored.push(StoredLayer {
                base_ordinal: reference.base_ordinal,
                roots: pages.ancestry_roots.clone(),
                nodes: pages.ancestry_nodes.clone(),
                pages: HeldPages::new(bytes, reference.path.clone()),
            });
            index.first = reference
                .base_ordinal
                .checked_add(reference.commit_count)
                .ok_or_else(|| corrupt_object("ancestry", "layer range overflow"))?;
        }
        let records = layers.iter().flat_map(|layer| &layer.records);
        for (ordinal, record) in records.enumerate().skip(index.first as usize) {
            let ordinal = u32::try_from(ordinal)
                .map_err(|_| corrupt_object("ancestry", "ordinal exceeds u32"))?;
            index.add(ordinal, record)?;
            if index.first_use.len() as u64 > max_bytes / LEAST_NODE_BYTES {
                return Err(MetadataError::CommitGraphSize { maximum: max_bytes });
            }
        }
        Ok(index)
    }

    fn add(&mut self, ordinal: u32, record: &CommitGraphRecord) -> Result<()> {
        let mut root = None;
        for parent in &record.parents {
            let parent = self.root(*parent)?;
            root = Some(match root {
                None => parent,
                Some(root) => self.union(root, parent)?,
            });
        }
        let leaf = self.intern(Node::new(ordinal, 0, None));
        let root = match root {
            None => leaf,
            Some(root) => self.union(root, leaf)?,
        };
        self.roots.push(root);
        // Union can create transient nodes. Only closure reachable from committed
        // roots belongs in the on-disk directory; its first use fixes the layer.
        let mut pending = vec![root];
        while let Some(reference) = pending.pop() {
            if self.first_use.contains_key(&reference.hash)
                || self.stored_node(reference)?.is_some()
            {
                continue;
            }
            self.first_use.insert(reference.hash, ordinal);
            if let Some(children) = self.node(reference)?.children {
                pending.extend(children);
            }
        }
        Ok(())
    }

    /// Return the root and node rows of a layer of `count` commits from `start` on.
    ///
    /// The layer takes over the rows of all stored layers that it covers.
    pub(super) fn rows(&self, start: u32, count: u32) -> Result<(Rows, Rows)> {
        let end = start
            .checked_add(count)
            .ok_or_else(|| corrupt_object("ancestry", "layer range overflow"))?;
        let covered = start..end;
        let (mut roots, mut nodes) = (Rows::new(), Rows::new());
        for layer in &self.stored {
            if covered.contains(&layer.base_ordinal) {
                roots.extend(layer.pages.rows(&layer.roots, Kind::CommitAncestryRoots)?);
                nodes.extend(layer.pages.rows(&layer.nodes, Kind::CommitAncestryNodes)?);
            }
        }
        for (ordinal, root) in (self.first..).zip(&self.roots) {
            if covered.contains(&ordinal) {
                roots.push((ordinal.to_be_bytes().to_vec(), root.encode()));
            }
        }
        for (hash, ordinal) in &self.first_use {
            if covered.contains(ordinal) {
                let node = self
                    .nodes
                    .get(hash)
                    .ok_or_else(|| corrupt_object("ancestry", "node disappeared"))?;
                nodes.push((hash.to_vec(), node.encode()));
            }
        }
        nodes.sort();
        Ok((roots, nodes))
    }

    fn root(&mut self, ordinal: u32) -> Result<Reference> {
        if let Some(added) = ordinal.checked_sub(self.first) {
            return self
                .roots
                .get(added as usize)
                .copied()
                .ok_or_else(|| corrupt_object("ancestry", "parent is not earlier than child"));
        }
        let (key, kind) = (ordinal.to_be_bytes(), Kind::CommitAncestryRoots);
        let mut layers = self.stored.iter_mut().rev();
        let row = layers
            .find(|layer| layer.base_ordinal <= ordinal)
            .map(|layer| layer.pages.find(&layer.roots, kind, &key))
            .transpose()?
            .flatten()
            .ok_or_else(|| corrupt_object("ancestry", "required root is absent"))?;
        Reference::decode(&row, "ancestry root")
    }

    fn intern(&mut self, node: Node) -> Reference {
        self.nodes.entry(node.reference.hash).or_insert(node);
        node.reference
    }

    fn node(&mut self, reference: Reference) -> Result<Node> {
        if let Some(node) = self.nodes.get(&reference.hash).copied() {
            if node.reference != reference {
                return corrupt("ancestry reference changed");
            }
            return Ok(node);
        }
        let row = self
            .stored_node(reference)?
            .ok_or_else(|| corrupt_object("ancestry", "required node is absent"))?;
        let node = Node::decode(&row, reference, "ancestry node")?;
        self.nodes.insert(reference.hash, node);
        Ok(node)
    }

    fn stored_node(&mut self, reference: Reference) -> Result<Option<Vec<u8>>> {
        for layer in &mut self.stored {
            let row = layer
                .pages
                .find(&layer.nodes, Kind::CommitAncestryNodes, &reference.hash)?;
            if row.is_some() {
                return Ok(row);
            }
        }
        Ok(None)
    }

    fn union(&mut self, left: Reference, right: Reference) -> Result<Reference> {
        if left == right {
            return Ok(left);
        }
        if left.start > right.start || (left.start == right.start && left.height < right.height) {
            return self.union(right, left);
        }
        let left_node = self.node(left)?;
        if left.start == right.start && left.height == right.height {
            let right_node = self.node(right)?;
            let (Some([a, b]), Some([c, d])) = (left_node.children, right_node.children) else {
                return Ok(if left_node.children.is_none() {
                    left
                } else {
                    right
                });
            };
            let first = self.union(a, c)?;
            let second = self.union(b, d)?;
            return self.branch(first, second);
        }
        if left.end() >= right.end() {
            let Some([first, second]) = left_node.children else {
                return Ok(left);
            };
            let middle = u64::from(left.start) + (1u64 << (left.height - 1));
            if u64::from(right.start) < middle {
                let first = self.union(first, right)?;
                return self.branch(first, second);
            }
            let second = self.union(second, right)?;
            return self.branch(first, second);
        }
        self.branch(left, right)
    }

    fn branch(&mut self, left: Reference, right: Reference) -> Result<Reference> {
        if left.start >= right.start || left.end() > u64::from(right.start) {
            return corrupt("ancestry branches overlap");
        }
        let last = u32::try_from(right.end() - 1)
            .map_err(|_| corrupt_object("ancestry", "interval exceeds u32"))?;
        let height = (32 - (left.start ^ last).leading_zeros()) as u8;
        let mask = u32::MAX.checked_shl(u32::from(height)).unwrap_or(0);
        let start = left.start & mask;
        let full = left.height + 1 == height
            && right.height == left.height
            && self.node(left)?.children.is_none()
            && self.node(right)?.children.is_none();
        Ok(self.intern(Node::new(start, height, (!full).then_some([left, right]))))
    }

    #[cfg(feature = "storage")]
    pub(super) fn validate_layers(
        &self,
        roots: &[Reference],
        rows: &BTreeMap<[u8; 32], (Vec<u8>, u32, u32)>,
    ) -> Result<()> {
        if self.roots != roots || self.first_use.len() != rows.len() {
            return corrupt("ancestry coverage differs from the verified DAG");
        }
        for hash in self.first_use.keys() {
            let node = self
                .nodes
                .get(hash)
                .ok_or_else(|| corrupt_object("ancestry", "verified node disappeared"))?;
            let first_use = self.first_use[hash];
            if rows.get(hash).is_none_or(|(bytes, start, count)| {
                *bytes != node.encode() || first_use < *start || first_use - *start >= *count
            }) {
                return corrupt("ancestry node differs from the verified DAG");
            }
        }
        Ok(())
    }

    #[cfg(test)]
    fn members(&mut self, root: Reference) -> Result<BTreeSet<u32>> {
        let mut members = BTreeSet::new();
        let mut pending = vec![root];
        while let Some(reference) = pending.pop() {
            match self.node(reference)?.children {
                Some(children) => pending.extend(children),
                None => members.extend(u64::from(reference.start)..reference.end()),
            }
        }
        Ok(members.into_iter().map(|value| value as u32).collect())
    }
}

#[cfg(test)]
#[path = "ancestry_tests.rs"]
mod tests;
