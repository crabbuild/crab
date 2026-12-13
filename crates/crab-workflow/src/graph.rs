//! Workflow DAG planner.
//!
//! [`petgraph::graph::DiGraph`] wrapper with path-based
//! edge inference, cycle detection, and deterministic topological
//! sort.
//!
//! The graph is constructed from a stage map by walking every stage's `outs`
//! and `deps`:
//!
//! - Two stages that both declare the same out path are rejected
//!   up front with [`WorkflowError::WorkflowDuplicateOutput`], because
//!   otherwise edge inference and materialization both race.
//! - An edge runs from producer to consumer when the consumer's
//!   [`Dep::Path`] equals a producer's [`Out`] of kind
//!   [`OutKind::File`], OR when the consumer's path descends into
//!   a producer's directory-kind out.
//! - A [`Dep::StageOut`] is a canonical, explicit edge. The
//!   referenced stage must exist AND must declare the named out
//!   path; otherwise [`WorkflowError::WorkflowUndefinedOut`].
//! - Self-loops (a stage consuming its own out) and larger cycles
//!   are rejected with [`WorkflowError::WorkflowCycle`].
//!
//! Topological order is deterministic: Kahn's algorithm with a
//! min-heap on stage name for tie-breaking, so any two runs
//! against the same workflow produce identical schedules.

use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::path::{Component, Path, PathBuf};

use petgraph::Direction;
use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::visit::EdgeRef;

use crate::{Dep, Out, OutKind, Result, Stage, StageName, WorkflowError};

/// Workflow DAG.
///
/// Wraps a [`DiGraph<StageName, ()>`][DiGraph] (edges are the producer to
/// consumer relation; no per-edge payload is needed
/// today). [`Graph::build`] is the only constructor; it validates
/// the workflow in full before returning, so callers can assume a
/// successfully-built graph is cycle-free and has no duplicate out
/// paths.
#[derive(Debug)]
pub struct Graph {
    inner: DiGraph<StageName, ()>,
    indices: BTreeMap<StageName, NodeIndex>,
    /// Cached toposort, computed once at build time.
    toposorted: Vec<StageName>,
}

struct OutputOwners {
    file_producers: BTreeMap<PathBuf, StageName>,
    dir_producers: BTreeMap<PathBuf, StageName>,
}

impl OutputOwners {
    fn new(stages: &BTreeMap<StageName, Stage>) -> Result<Self> {
        // Producers indexed by normalized out path. Duplicate
        // declarations are a hard error: the edge-inference rule
        // below would pick an arbitrary producer, and at runtime
        // two stages writing the same path race.
        let mut file_producers: BTreeMap<PathBuf, StageName> = BTreeMap::new();
        let mut dir_producers: BTreeMap<PathBuf, StageName> = BTreeMap::new();

        for (stage_name, stage) in stages {
            for out in &stage.outs {
                let normalized = stage_path(stage, &out.path);
                // Reject duplicates across both maps: a file
                // produced by stage A and a directory covering
                // the same path produced by stage B would also
                // collide at materialization.
                if let Some(prev) = file_producers.get(&normalized) {
                    return Err(WorkflowError::WorkflowDuplicateOutput {
                        first: prev.as_str().to_owned(),
                        second: stage_name.as_str().to_owned(),
                        path: normalized,
                    });
                }
                if let Some(prev) = dir_producers.get(&normalized) {
                    return Err(WorkflowError::WorkflowDuplicateOutput {
                        first: prev.as_str().to_owned(),
                        second: stage_name.as_str().to_owned(),
                        path: normalized,
                    });
                }
                match out.kind {
                    OutKind::File | OutKind::Stdout => {
                        file_producers.insert(normalized, stage_name.clone());
                    }
                    OutKind::Directory => {
                        dir_producers.insert(normalized, stage_name.clone());
                    }
                }
            }
        }

        Ok(Self {
            file_producers,
            dir_producers,
        })
    }

    fn producer(&self, path: &Path) -> Option<&StageName> {
        self.file_producers
            .get(path)
            .or_else(|| find_directory_producer(&self.dir_producers, path))
    }
}

/// Returns local dependency paths without an unconditional, stateless selected producer.
pub(crate) fn source_paths(stages: &BTreeMap<StageName, Stage>) -> Result<BTreeSet<PathBuf>> {
    let owners = OutputOwners::new(stages)?;
    let mut paths = BTreeSet::new();
    for stage in stages.values() {
        for dep in &stage.deps {
            let path = match dep {
                Dep::Path(path) => stage_path(stage, path),
                Dep::StageOut { out, .. } => normalize_path(out),
                _ => continue,
            };
            // Frozen/conditional stages can reuse existing outputs, and persist
            // keeps pre-run state. Selection alone cannot prove those bytes replaceable.
            let regenerated = owners
                .producer(&path)
                .and_then(|name| stages.get(name))
                .is_some_and(|producer| {
                    !producer.frozen
                        && producer.condition.is_none()
                        && !producer.persist
                        && producer.outs.iter().all(|out| !out.persist)
                });
            if !regenerated {
                paths.insert(path);
            }
        }
    }
    Ok(paths)
}

impl Graph {
    /// Build a DAG from parsed stages.
    ///
    /// Returns:
    /// - [`WorkflowError::WorkflowDuplicateOutput`] if two stages
    ///   declare the same normalized out path.
    /// - [`WorkflowError::WorkflowUndefinedOut`] if a
    ///   [`Dep::StageOut`] references a missing stage, or an out
    ///   path the producer does not declare.
    /// - [`WorkflowError::WorkflowCycle`] if the inferred DAG has a
    ///   cycle (including self-loops). The `stages` field lists
    ///   the members of one discovered cycle in order so the user
    ///   can read it back as a loop.
    pub fn build(stages: &BTreeMap<StageName, Stage>) -> Result<Self> {
        let mut inner = DiGraph::<StageName, ()>::new();
        let mut indices: BTreeMap<StageName, NodeIndex> = BTreeMap::new();

        // Materialize every node first so edge insertion below
        // can index by name in either order.
        for name in stages.keys() {
            let idx = inner.add_node(name.clone());
            indices.insert(name.clone(), idx);
        }

        let owners = OutputOwners::new(stages)?;

        // Walk every dep and either (a) resolve explicit
        // Dep::StageOut to its producer, or (b) infer an edge from
        // path matching against producer outs.
        //
        // Uses a set to dedup producer to consumer pairs so
        // petgraph's multigraph semantics don't produce double
        // edges when a stage declares the same dep twice.
        let mut edges: BTreeSet<(StageName, StageName)> = BTreeSet::new();

        for (consumer_name, stage) in stages {
            for dep in &stage.deps {
                match dep {
                    Dep::StageOut {
                        stage: producer_name,
                        out,
                    } => {
                        let producer_stage = stages.get(producer_name).ok_or_else(|| {
                            WorkflowError::WorkflowUndefinedOut {
                                consumer: consumer_name.as_str().to_owned(),
                                out: format!("{}:{}", producer_name.as_str(), out.display()),
                            }
                        })?;
                        let normalized = normalize_path(out);
                        if !producer_declares(producer_stage, &normalized) {
                            return Err(WorkflowError::WorkflowUndefinedOut {
                                consumer: consumer_name.as_str().to_owned(),
                                out: format!("{}:{}", producer_name.as_str(), normalized.display()),
                            });
                        }
                        edges.insert((producer_name.clone(), consumer_name.clone()));
                    }
                    Dep::Path(path) => {
                        let normalized = stage_path(stage, path);
                        if let Some(producer) = owners.producer(&normalized) {
                            edges.insert((producer.clone(), consumer_name.clone()));
                        }
                        // Otherwise the dep is an external input
                        // (working-tree file, committed-blob, etc);
                        // no intra-DAG edge.
                    }
                    // Remote / external deps never contribute
                    // intra-DAG edges. They participate in the
                    // stage hash but not in scheduling.
                    Dep::CrabRef { .. }
                    | Dep::GitRef { .. }
                    | Dep::Url { .. }
                    | Dep::OciImage { .. } => {}
                }
            }
        }

        for (producer, consumer) in edges {
            // Safe to unwrap indices: both nodes were created in
            // the first pass above.
            let src = indices
                .get(&producer)
                .ok_or_else(|| WorkflowError::GraphInvariant {
                    message: format!("graph builder lost producer index for '{producer}'"),
                })?;
            let dst = indices
                .get(&consumer)
                .ok_or_else(|| WorkflowError::GraphInvariant {
                    message: format!("graph builder lost consumer index for '{consumer}'"),
                })?;
            inner.add_edge(*src, *dst, ());
        }

        let toposorted = kahn_toposort(&inner, &indices)?;

        Ok(Self {
            inner,
            indices,
            toposorted,
        })
    }

    /// Stages in topological order with stage-name tiebreak.
    ///
    /// Deterministic across runs: equal-priority nodes are drawn
    /// from a min-heap keyed on [`StageName`], which is lexicographic
    /// ASCII by construction.
    pub fn toposort(&self) -> Vec<StageName> {
        self.toposorted.clone()
    }

    /// Direct downstream stages of `stage`.
    ///
    /// Returns an empty vec if `stage` is not in the graph. Output
    /// is sorted by stage name for determinism.
    pub fn consumers_of(&self, stage: &StageName) -> Vec<StageName> {
        let Some(&idx) = self.indices.get(stage) else {
            return Vec::new();
        };
        let mut out: Vec<StageName> = self
            .inner
            .edges_directed(idx, Direction::Outgoing)
            .map(|edge| self.inner[edge.target()].clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Direct upstream stages of `stage`: the stages whose outs
    /// this stage depends on.
    ///
    /// Returns an empty vec if `stage` is not in the graph. Output
    /// is sorted by stage name for determinism.
    pub fn producers_of(&self, stage: &StageName) -> Vec<StageName> {
        let Some(&idx) = self.indices.get(stage) else {
            return Vec::new();
        };
        let mut out: Vec<StageName> = self
            .inner
            .edges_directed(idx, Direction::Incoming)
            .map(|edge| self.inner[edge.source()].clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Iterate every stage in topological order.
    pub fn stages(&self) -> impl Iterator<Item = &StageName> {
        self.toposorted.iter()
    }

    /// Number of nodes in the DAG. Useful for diagnostics; not
    /// part of any structured schema.
    pub fn len(&self) -> usize {
        self.inner.node_count()
    }

    /// Whether the DAG has no stages.
    pub fn is_empty(&self) -> bool {
        self.inner.node_count() == 0
    }
}

/// Kahn's algorithm with deterministic tie-breaking on stage name.
///
/// Uses a min-heap over [`StageName`] so equal-priority nodes
/// always come out in the same order regardless of iteration
/// order elsewhere. If the graph is cyclic, returns
/// [`WorkflowError::WorkflowCycle`] naming one discovered cycle.
fn kahn_toposort(
    graph: &DiGraph<StageName, ()>,
    indices: &BTreeMap<StageName, NodeIndex>,
) -> Result<Vec<StageName>> {
    // `BinaryHeap` is a max-heap, so wrap names in `Reverse` to
    // get min-heap behavior.
    use std::cmp::Reverse;

    let mut in_degree: Vec<usize> = graph
        .node_indices()
        .map(|idx| graph.edges_directed(idx, Direction::Incoming).count())
        .collect();

    let mut ready: BinaryHeap<Reverse<StageName>> = BinaryHeap::new();
    for (name, &idx) in indices {
        if in_degree[idx.index()] == 0 {
            ready.push(Reverse(name.clone()));
        }
    }

    let mut out = Vec::with_capacity(graph.node_count());
    while let Some(Reverse(name)) = ready.pop() {
        // Safe: `indices` is bijective with `graph`'s nodes.
        let Some(&idx) = indices.get(&name) else {
            return Err(WorkflowError::GraphInvariant {
                message: format!("toposort lost index for stage '{name}'"),
            });
        };
        out.push(name);
        for edge in graph.edges_directed(idx, Direction::Outgoing) {
            let dst = edge.target();
            in_degree[dst.index()] -= 1;
            if in_degree[dst.index()] == 0 {
                ready.push(Reverse(graph[dst].clone()));
            }
        }
    }

    if out.len() != graph.node_count() {
        // Some node was not drained; by Kahn's theorem the
        // remainder contains a cycle. Extract one representative
        // cycle so the error message is actionable.
        let cycle = find_cycle(graph, indices, &out);
        return Err(WorkflowError::WorkflowCycle {
            stages: cycle.into_iter().map(|n| n.as_str().to_owned()).collect(),
        });
    }

    Ok(out)
}

/// Depth-first search for one cycle among the nodes Kahn's
/// algorithm failed to drain.
///
/// The returned vector lists the cycle members in order with the
/// entry node repeated at the end, for example `[a, b, c, a]`, so the
/// user can read it off as the cycle it is.
fn find_cycle(
    graph: &DiGraph<StageName, ()>,
    indices: &BTreeMap<StageName, NodeIndex>,
    drained: &[StageName],
) -> Vec<StageName> {
    let drained: BTreeSet<&StageName> = drained.iter().collect();
    // Start from a node that wasn't drained. Walk an arbitrary
    // outgoing edge; mark every visit. The first time we revisit
    // a node already on the current path, we've closed a cycle.
    let Some(start_name) = indices.keys().find(|n| !drained.contains(n)).cloned() else {
        // Unreachable given the caller's invariant (`drained.len()
        // < graph.node_count()`); return an empty cycle rather
        // than manufacturing a placeholder name.
        return Vec::new();
    };

    let mut stack: Vec<StageName> = Vec::new();
    let mut on_path: BTreeSet<StageName> = BTreeSet::new();
    let mut cursor = start_name;

    loop {
        if on_path.contains(&cursor) {
            // Walk back through `stack` until we find the
            // matching entry; return the closed loop.
            let mut cycle: Vec<StageName> = Vec::new();
            let mut started = false;
            for name in &stack {
                if name == &cursor {
                    started = true;
                }
                if started {
                    cycle.push(name.clone());
                }
            }
            cycle.push(cursor);
            return cycle;
        }
        on_path.insert(cursor.clone());
        stack.push(cursor.clone());

        let Some(&idx) = indices.get(&cursor) else {
            // Graph/indices invariant lost; return what we
            // walked so far for diagnostic value.
            return stack;
        };

        // Deterministic choice of next edge: lowest-named
        // successor that is itself not yet drained.
        let mut next: Option<StageName> = None;
        for edge in graph.edges_directed(idx, Direction::Outgoing) {
            let candidate = graph[edge.target()].clone();
            if drained.contains(&candidate) {
                continue;
            }
            next = Some(match next {
                Some(prev) if prev < candidate => prev,
                _ => candidate,
            });
        }
        match next {
            Some(name) => cursor = name,
            None => return stack, // dead end; caller should treat as degraded diagnostic.
        }
    }
}

/// Normalize a path for comparison: drop leading `./` components
/// and collapse repeated separators, without touching the
/// filesystem (no canonicalization, no symlink resolution). A
/// dep at `./data/clean.csv` must match a producer out declared
/// as `data/clean.csv`.
fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(s) => out.push(s),
            Component::RootDir | Component::Prefix(_) | Component::ParentDir => {
                // These are rejected by `Out::validate` upstream;
                // if they somehow reach us, preserve them so
                // matching fails loudly instead of collapsing
                // into something bogus.
                out.push(component.as_os_str());
            }
        }
    }
    out
}

// Graph ownership must use the same repository-relative paths as execution
// and the artifact cache; raw paths collide or miss edges across stage wdirs.
fn stage_path(stage: &Stage, path: &Path) -> PathBuf {
    normalize_path(
        &stage
            .wdir
            .as_deref()
            .unwrap_or_else(|| Path::new(""))
            .join(path),
    )
}

/// Whether `stage` declares an out at exactly `normalized_path`
/// (of either kind).
fn producer_declares(stage: &Stage, normalized_path: &Path) -> bool {
    stage
        .outs
        .iter()
        .any(|out: &Out| stage_path(stage, &out.path) == normalized_path)
}

/// Find the producer whose directory-kind out covers
/// `consumer_path`: either the out's path equals the consumer
/// path (exact dir match) or the consumer path descends into the
/// producer's directory.
fn find_directory_producer<'a>(
    dir_producers: &'a BTreeMap<PathBuf, StageName>,
    consumer_path: &Path,
) -> Option<&'a StageName> {
    // Longest-prefix wins: a consumer at `data/sub/file.csv` with
    // producers at `data/` and `data/sub/` should attach to the
    // more specific one.
    let mut best: Option<(&PathBuf, &StageName)> = None;
    for (dir_path, producer) in dir_producers {
        if consumer_path == dir_path.as_path() || path_starts_with(consumer_path, dir_path) {
            match best {
                Some((prev, _)) if prev.components().count() >= dir_path.components().count() => {}
                _ => best = Some((dir_path, producer)),
            }
        }
    }
    best.map(|(_, p)| p)
}

/// Same-as-Path::starts_with but comparing components to avoid
/// substring matches like `data` matching `data_backup`.
fn path_starts_with(candidate: &Path, prefix: &Path) -> bool {
    let mut c = candidate.components();
    for pc in prefix.components() {
        match c.next() {
            Some(cc) if cc == pc => {}
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
#[path = "graph_tests.rs"]
mod tests;
