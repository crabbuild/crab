use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::mem;
use std::pin::Pin;

use gix_hash::ObjectId;

use crate::objects::{RawTreeEntry, SharedTree, find_tree_entry_index};
use crate::{
    BudgetDimension, Commit, CommitSummary, CorruptionStage, EntryKind, Error, GitPath,
    OperationContext, Result, TreeEntry,
};

use super::{RemoteGitSnapshot, next_depth, path_history_commits};

// One wave verifies graph-shaped commits against raw parents, then reads its
// distinct root trees in a single admitted batch.
const WAVE_COMMITS: usize = 256;

impl RemoteGitSnapshot {
    /// Resolve each root entry's last first-parent change in one bounded walk.
    ///
    /// Entries must be immediate root children listed from this snapshot. Rows
    /// follow path-state semantics without needing it: the newest commit whose
    /// first-parent comparison reports a change at or below the entry, else the
    /// root commit. Results keep entry order. Returns `None` without a verified
    /// commit graph, or when a reappearing directory holds no files; complete
    /// path state alone attributes that case.
    pub async fn walk_root_entry_commits(
        &self,
        entries: &[TreeEntry],
        operation: &OperationContext,
    ) -> Result<Option<Vec<CommitSummary>>> {
        self.ensure_operation(operation)?;
        let Some(graph) = self.commit_graph.as_deref() else {
            return Ok(None);
        };
        let mut walk = RootWalk::new(entries)?;
        let mut child: Option<(Commit, SharedTree)> = None;
        let mut next = Some(self.commit_oid);
        while !walk.pending.is_empty()
            && let Some(start) = next
        {
            operation.ensure_active()?;
            let oids = graph
                .first_parent_chain(start, WAVE_COMMITS, operation)
                .await?
                .filter(|oids| oids.first() == Some(&start))
                .ok_or(Error::Corrupt {
                    stage: CorruptionStage::CommitGraph,
                })?;
            let commits = path_history_commits(&oids, operation).await?;
            // The graph only shapes the wave. Raw parents confirm every link
            // before a skipped commit can hide a change.
            if !graph.parents_match(&commits, operation).await?
                || !commits
                    .windows(2)
                    .all(|pair| pair[0].parents.first() == Some(&pair[1].oid))
            {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::CommitGraph,
                });
            }
            let trees = operation
                .read_comparison_trees(commits.iter().map(|commit| commit.tree).collect())
                .await?;
            next = commits
                .last()
                .and_then(|commit| commit.parents.first().copied());
            for commit in commits {
                let tree = trees
                    .get(&commit.tree)
                    .cloned()
                    .ok_or(Error::InternalInvariant {
                        invariant: "root tree batch omitted a walked commit",
                    })?;
                match child.take() {
                    None => walk.bind(self, &commit, &tree, operation).await?,
                    Some((current, current_tree)) => {
                        if current.tree != commit.tree
                            && !walk
                                .compare(&current, &current_tree, &tree, operation)
                                .await?
                        {
                            return Ok(None);
                        }
                    }
                }
                child = Some((commit, tree));
                if walk.pending.is_empty() {
                    break;
                }
            }
        }
        if !walk.pending.is_empty() {
            // Only a parentless commit ends the chain. Its recursive listing
            // records every entry carried to it unchanged, directories included.
            let (root, _) = child.ok_or(Error::InternalInvariant {
                invariant: "root attribution walk read no commits",
            })?;
            walk.attribute_pending(&root);
        }
        walk.finish(operation).await.map(Some)
    }
}

struct RootWalk<'a> {
    entries: &'a [TreeEntry],
    names: Vec<&'a [u8]>,
    pending: Vec<usize>,
    found: Vec<Option<usize>>,
    commits: Vec<CommitSummary>,
}

impl<'a> RootWalk<'a> {
    fn new(entries: &'a [TreeEntry]) -> Result<Self> {
        let names = entries
            .iter()
            .map(|entry| {
                let name = entry.path.file_name().ok_or(Error::InternalInvariant {
                    invariant: "root attribution entry was the repository root",
                })?;
                if GitPath::root().join(name)? != entry.path {
                    return Err(Error::InternalInvariant {
                        invariant: "root attribution entry was not an immediate child",
                    });
                }
                Ok(name)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            entries,
            names,
            pending: (0..entries.len()).collect(),
            found: vec![None; entries.len()],
            commits: Vec::new(),
        })
    }

    /// Bind the listed rows to the snapshot root the walk starts from.
    async fn bind(
        &self,
        snapshot: &RemoteGitSnapshot,
        head: &Commit,
        tree: &[RawTreeEntry],
        operation: &OperationContext,
    ) -> Result<()> {
        if head.oid != snapshot.commit_oid || head.tree != snapshot.root_tree_oid {
            return Err(Error::InternalInvariant {
                invariant: "root attribution walk did not start at its snapshot",
            });
        }
        for (entry, name) in self.entries.iter().zip(&self.names) {
            let listed = lookup(tree, name, operation).await?;
            if listed.is_none_or(|listed| listed.oid != entry.oid || listed.mode != entry.mode) {
                return Err(Error::InternalInvariant {
                    invariant: "root attribution entry is not listed by its snapshot",
                });
            }
        }
        Ok(())
    }

    /// Attribute pending rows that changed between a commit and its first parent.
    ///
    /// Returns false when a row's attribution cannot be proven by this walk.
    async fn compare(
        &mut self,
        commit: &Commit,
        tree: &[RawTreeEntry],
        parent: &[RawTreeEntry],
        operation: &OperationContext,
    ) -> Result<bool> {
        let mut unchanged = Vec::with_capacity(self.pending.len());
        let mut attributed = None;
        for index in mem::take(&mut self.pending) {
            let name = self.names[index];
            let current = lookup(tree, name, operation).await?;
            let previous = lookup(parent, name, operation).await?;
            let changed = match (current, previous) {
                // Pending rows stay present until attributed. A gap means a
                // directory without files reappeared; path state keeps its
                // older reset history, which this walk does not replay.
                (None, _) => return Ok(false),
                (Some(current), None) if current.kind == EntryKind::Tree => {
                    if !subtree_changed(None, Some(current.oid), 1, operation).await? {
                        return Ok(false);
                    }
                    true
                }
                (Some(_), None) => true,
                (Some(current), Some(previous)) if current.kind != previous.kind => true,
                (Some(current), Some(previous)) if current.kind == EntryKind::Tree => {
                    subtree_changed(Some(previous.oid), Some(current.oid), 1, operation).await?
                }
                (Some(current), Some(previous)) => {
                    current.oid != previous.oid || current.mode != previous.mode
                }
            };
            if changed {
                let position = *attributed.get_or_insert_with(|| {
                    self.commits.push(CommitSummary::from(commit));
                    self.commits.len() - 1
                });
                self.found[index] = Some(position);
            } else {
                unchanged.push(index);
            }
        }
        self.pending = unchanged;
        Ok(true)
    }

    fn attribute_pending(&mut self, root: &Commit) {
        self.commits.push(CommitSummary::from(root));
        let position = self.commits.len() - 1;
        for index in self.pending.drain(..) {
            self.found[index] = Some(position);
        }
    }

    async fn finish(self, operation: &OperationContext) -> Result<Vec<CommitSummary>> {
        let mut output = Vec::with_capacity(self.found.len());
        for position in self.found {
            let summary = position
                .and_then(|position| self.commits.get(position))
                .ok_or(Error::InternalInvariant {
                    invariant: "root attribution walk left an entry unattributed",
                })?;
            operation
                .charge(
                    BudgetDimension::ResponseBytes,
                    (summary.author.len() + summary.message.len() + 28) as u64,
                )
                .await?;
            output.push(summary.clone());
        }
        Ok(output)
    }
}

async fn lookup<'t>(
    tree: &'t [RawTreeEntry],
    name: &[u8],
    operation: &OperationContext,
) -> Result<Option<&'t RawTreeEntry>> {
    let (index, comparisons) = find_tree_entry_index(tree, name);
    operation
        .charge(BudgetDimension::Entries, comparisons)
        .await?;
    Ok(index.map(|index| &tree[index]))
}

/// Return whether comparing two optional trees reports any change.
///
/// Matches tree comparison without collecting it: file differences decide,
/// while directories count only through a differing file below them.
fn subtree_changed<'a>(
    base: Option<ObjectId>,
    head: Option<ObjectId>,
    depth: u64,
    operation: &'a OperationContext,
) -> Pin<Box<dyn Future<Output = Result<bool>> + Send + 'a>> {
    Box::pin(async move {
        operation.ensure_active()?;
        if base == head {
            return Ok(false);
        }
        operation.charge(BudgetDimension::Depth, depth).await?;
        let base = read_optional_tree(base, operation).await?;
        let head = read_optional_tree(head, operation).await?;
        let base = base
            .as_ref()
            .map(|tree| tree.as_slice())
            .unwrap_or_default();
        let head = head
            .as_ref()
            .map(|tree| tree.as_slice())
            .unwrap_or_default();
        operation
            .charge(BudgetDimension::Entries, (base.len() + head.len()) as u64)
            .await?;
        let child_depth = next_depth(depth)?;
        let previous = base
            .iter()
            .map(|entry| (entry.name.as_ref(), entry))
            .collect::<HashMap<&[u8], &RawTreeEntry>>();
        let mut nested = Vec::new();
        for entry in head {
            let decisive = match previous.get(entry.name.as_ref()) {
                None if entry.kind == EntryKind::Tree => {
                    nested.push((None, Some(entry.oid)));
                    false
                }
                None => true,
                Some(old) if old.kind != entry.kind => true,
                Some(old) if entry.kind == EntryKind::Tree && old.oid != entry.oid => {
                    nested.push((Some(old.oid), Some(entry.oid)));
                    false
                }
                Some(_) if entry.kind == EntryKind::Tree => false,
                Some(old) => old.oid != entry.oid || old.mode != entry.mode,
            };
            if decisive {
                return Ok(true);
            }
        }
        let current = head
            .iter()
            .map(|entry| entry.name.as_ref())
            .collect::<HashSet<&[u8]>>();
        for entry in base
            .iter()
            .filter(|entry| !current.contains(entry.name.as_ref()))
        {
            if entry.kind != EntryKind::Tree {
                return Ok(true);
            }
            nested.push((Some(entry.oid), None));
        }
        for (old, new) in nested {
            if subtree_changed(old, new, child_depth, operation).await? {
                return Ok(true);
            }
        }
        Ok(false)
    })
}

async fn read_optional_tree(
    oid: Option<ObjectId>,
    operation: &OperationContext,
) -> Result<Option<SharedTree>> {
    let Some(oid) = oid else {
        return Ok(None);
    };
    operation.charge(BudgetDimension::LogicalObjects, 1).await?;
    operation.read_raw_tree(oid).await.map(Some)
}
