mod ahead;
mod blame;
mod history;
mod membership;
mod merge_base;
mod path_changes;
mod root_attribution;
pub use blame::SharedBlame;
pub use membership::CommitMembership;

use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::mem;
use std::ops::Range;
use std::pin::Pin;
use std::sync::Arc;

use crab_xet::hash::MerkleHash;
use gix_hash::ObjectId;

use self::path_changes::PathChanges;
use crate::commit_graph::CommitGraphIndex;
use crate::objects::{RawTreeEntry, SharedTree, find_tree_entry_index, materialize_tree};
use crate::state::RepositoryState;
use crate::traversal::AheadHistoryOrder;
use crate::{
    ArchiveEntry, ArchiveStream, Blame, BlameRange, BlameUnsupportedReason, Blob, BlobMetadata,
    BudgetDimension, ChangeKind, Commit, CommitSummary, Comparison, ContentClassification,
    CorruptionStage, CursorError, Diff, DiffClassification, DiffHunk, DirectoryMetadata, EntryKind,
    EntryMode, Error, GitPath, HistoryTraversal, OperationContext, Page, PageCursor, PageRequest,
    PathHistoryEntry, Result, Submodule, Symlink, TreeChange, TreeEntry,
};

/// Immutable commit snapshot used by all repository browsing operations.
///
/// A snapshot is pinned to one validated manifest generation, pack inventory,
/// commit, and root tree. Moving refs and later pushes cannot mutate it.
#[derive(Clone)]
pub struct RemoteGitSnapshot {
    pub(crate) generation: u64,
    pub(crate) pack_index_hash: MerkleHash,
    pub(crate) commit_oid: ObjectId,
    pub(crate) root_tree_oid: ObjectId,
    pub(crate) repository: Arc<RepositoryState>,
    pub(crate) commit_graph: Option<Arc<CommitGraphIndex>>,
}

/// A pinned directory page with logical sizes for blob-backed entries.
pub struct DirectoryPage {
    pub oid: ObjectId,
    pub items: Vec<(TreeEntry, Option<BlobMetadata>)>,
    pub next: Option<PageCursor>,
}

enum AheadHistory<'a> {
    Page(&'a PageRequest),
    Commit(ObjectId),
}

impl RemoteGitSnapshot {
    /// Return the pinned manifest generation.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Return the immutable pack-inventory identity.
    #[must_use]
    pub const fn pack_index_hash(&self) -> MerkleHash {
        self.pack_index_hash
    }

    /// Return the resolved immutable commit ID.
    #[must_use]
    pub const fn commit_oid(&self) -> ObjectId {
        self.commit_oid
    }

    /// Return the root tree ID parsed from the verified commit.
    #[must_use]
    pub const fn root_tree_oid(&self) -> ObjectId {
        self.root_tree_oid
    }

    /// Read and parse the snapshot commit through the supplied operation.
    pub async fn commit(&self, operation: &OperationContext) -> Result<Commit> {
        self.ensure_operation(operation)?;
        operation.read_commit(self.commit_oid).await
    }

    /// Test whether each candidate is the pinned commit or an ancestor of it.
    pub async fn commit_membership(
        &self,
        candidates: &[ObjectId],
        operation: &OperationContext,
    ) -> Result<Vec<bool>> {
        self.commit_membership_reader(operation)?
            .contains(candidates)
            .await
    }

    /// Return commits reachable from this snapshot and not from the base snapshot.
    ///
    /// Every parent is considered, so merge-side commits remain visible while
    /// commits already contained by the base are excluded. Continuations bind
    /// both immutable commits and may rewalk their bounded history after cache loss.
    pub async fn ahead_history(
        &self,
        base: &Self,
        page: &PageRequest,
        operation: &OperationContext,
    ) -> Result<Page<Commit>> {
        self.ahead_history_across_captures(base, page, operation, operation)
            .await
    }

    /// Return the head-only history of separately captured and authorized snapshots.
    ///
    /// The cursor binds the two tips. Each operation must belong to its
    /// snapshot, and callers finish both operations after the read.
    pub async fn ahead_history_across_captures(
        &self,
        base: &Self,
        page: &PageRequest,
        operation: &OperationContext,
        base_operation: &OperationContext,
    ) -> Result<Page<Commit>> {
        self.walk_ahead_history(base, AheadHistory::Page(page), operation, base_operation)
            .await
    }

    /// Read a commit only if it is in the head-only history of two authorized snapshots.
    /// The operations must belong to their respective snapshots. An excluded or
    /// unreachable ID returns no commit without resolving it from the inventory.
    pub async fn ahead_commit_across_captures(
        &self,
        base: &Self,
        commit: ObjectId,
        operation: &OperationContext,
        base_operation: &OperationContext,
    ) -> Result<Option<Commit>> {
        let result = self
            .walk_ahead_history(
                base,
                AheadHistory::Commit(commit),
                operation,
                base_operation,
            )
            .await?;
        Ok(result.items.into_iter().next())
    }

    async fn walk_ahead_history(
        &self,
        base: &Self,
        selection: AheadHistory<'_>,
        operation: &OperationContext,
        base_operation: &OperationContext,
    ) -> Result<Page<Commit>> {
        self.ensure_operation(operation)?;
        base.ensure_operation(base_operation)?;
        let (limit, cursor, target) = match selection {
            AheadHistory::Page(page) => (page.limit(), page.after(), None),
            AheadHistory::Commit(oid) => (1, None, Some(oid)),
        };
        let (skip, order) = match cursor {
            Some(cursor) => {
                let decoded = cursor.decode_ahead_history()?;
                if decoded.start != self.commit_oid || decoded.base != base.commit_oid {
                    return Err(Error::InvalidCursor {
                        reason: CursorError::ContextMismatch,
                    });
                }
                (decoded.skip, decoded.order)
            }
            None => (0, AheadHistoryOrder::Parents),
        };
        if self.commit_oid == base.commit_oid {
            return Ok(Page {
                items: vec![],
                next: None,
            });
        }

        enum BaseAncestors<'a> {
            Indexed(&'a CommitGraphIndex),
            Walked(HashSet<ObjectId>),
        }
        let graph = base.commit_graph.as_deref();
        // Alpha.1 offsets counted commits in the order of their captured graph.
        // New offsets follow Git parent order regardless of index readiness.
        let ordering_graph = match order {
            AheadHistoryOrder::Legacy => self.commit_graph.as_deref(),
            AheadHistoryOrder::Parents => None,
        };
        let mut prefetched = HashMap::new();
        let base_ancestors = match graph.filter(|graph| graph.has_ancestor_sets()) {
            Some(graph) => BaseAncestors::Indexed(graph),
            None => {
                let (shared, commits) = ahead::raw_base_ancestry(
                    self.commit_oid,
                    base.commit_oid,
                    operation,
                    base_operation,
                    graph,
                )
                .await?;
                prefetched = commits;
                BaseAncestors::Walked(shared)
            }
        };
        let mut pending = vec![self.commit_oid];
        let mut visited = HashSet::new();
        let mut traversed = 0u64;
        let mut items = Vec::new();
        let mut has_next = false;
        while let Some(oid) = pending.pop() {
            operation.ensure_active()?;
            if !visited.insert(oid) {
                continue;
            }
            // A shared commit cuts off all of its parents. Resolve membership
            // against the authorized base even when the head is in a fork.
            let shared = match &base_ancestors {
                BaseAncestors::Indexed(graph) => {
                    graph
                        .reachable_from_roots(&[oid], &[base.commit_oid], base_operation)
                        .await?[0]
                }
                BaseAncestors::Walked(ancestors) => ancestors.contains(&oid),
            };
            if shared {
                continue;
            }
            if traversed >= skip && items.len() == limit {
                has_next = true;
                break;
            }
            let commit = match prefetched.remove(&oid) {
                Some(commit) => commit?,
                None => ahead::read_commit(oid, operation).await?,
            };
            let commit = &commit.value;
            queue_all_parents(&mut pending, commit, ordering_graph, operation).await?;
            if traversed >= skip && target.is_none_or(|target| target == oid) {
                operation
                    .charge(
                        BudgetDimension::ResponseBytes,
                        commit_response_bytes(commit),
                    )
                    .await?;
                items.try_reserve(1).map_err(|source| Error::Allocation {
                    requested: mem::size_of::<Commit>(),
                    source,
                })?;
                items.push(commit.clone());
                if target.is_some() {
                    break;
                }
            }
            traversed = traversed.checked_add(1).ok_or(Error::LimitExceeded {
                limit: "history commits",
                actual: u64::MAX,
                maximum: u64::MAX,
            })?;
        }
        let next = if has_next {
            let next_skip = skip
                .checked_add(items.len() as u64)
                .ok_or(Error::LimitExceeded {
                    limit: "history commits",
                    actual: u64::MAX,
                    maximum: u64::MAX,
                })?;
            Some(PageCursor::ahead_history(
                self.commit_oid,
                base.commit_oid,
                next_skip,
                order,
            ))
        } else {
            None
        };
        Ok(Page { items, next })
    }

    async fn first_parent_path_history(
        &self,
        start: ObjectId,
        path: &GitPath,
        page: &PageRequest,
        operation: &OperationContext,
    ) -> Result<Page<PathHistoryEntry>> {
        if !path.is_root()
            && let Some(index) = self.repository.path_state(operation).await?
        {
            return self
                .indexed_first_parent_path_history(start, path, page, operation, index)
                .await;
        }
        if let Some(commit_graph) = self.commit_graph.as_deref() {
            return self
                .commit_graph_path_history(start, path, page, operation, commit_graph)
                .await;
        }
        self.raw_first_parent_path_history(start, path, page, operation, Vec::new())
            .await
    }

    async fn indexed_first_parent_path_history(
        &self,
        start: ObjectId,
        path: &GitPath,
        page: &PageRequest,
        operation: &OperationContext,
        index: &crate::path_state::PathStateIndex,
    ) -> Result<Page<PathHistoryEntry>> {
        let mut items = Vec::new();
        let mut next = Some(start);
        let mut visited = HashSet::new();
        let mut changes = PathChanges::page(index, path, page.limit());
        while let Some(start) = next {
            let Some(changed) = changes.last_change(start, operation).await? else {
                break;
            };
            if !visited.insert(changed) {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::PathState,
                });
            }
            let commit = path_history_commit(changed, operation).await?;
            let mut commits = vec![commit.clone()];
            next = commit.parents.first().copied();
            if let Some(parent) = next {
                commits.push(path_history_commit(parent, operation).await?);
            }
            if let Some(graph) = self.commit_graph.as_deref()
                && !graph.parents_match(&commits, operation).await?
            {
                return Err(Error::Corrupt {
                    stage: CorruptionStage::PathState,
                });
            }
            // Reset markers also cover never-existing descendants. Raw entries
            // decide whether this candidate actually changed the requested path.
            let entries = entries_at_trees(&commits, path, operation).await?;
            if append_path_history_change(
                &mut items,
                commit,
                entries[0].as_ref(),
                &entries[1..],
                page,
                operation,
            )
            .await?
            {
                return self.first_parent_path_page(path, items, next);
            }
        }
        Ok(Page { items, next: None })
    }

    async fn commit_graph_path_history(
        &self,
        start: ObjectId,
        path: &GitPath,
        page: &PageRequest,
        operation: &OperationContext,
        commit_graph: &CommitGraphIndex,
    ) -> Result<Page<PathHistoryEntry>> {
        // Keep speculative reads below the aggregate object budget when the
        // requested page ends inside a batch.
        const PREFETCH: usize = 16;

        let mut items = Vec::new();
        let mut carry: Option<(Commit, Option<TreeEntry>)> = None;
        let mut next_oid = start;
        loop {
            let Some(oids) = commit_graph
                .first_parent_chain(next_oid, PREFETCH, operation)
                .await?
            else {
                let fallback = carry.as_ref().map_or(next_oid, |(commit, _)| commit.oid);
                return self
                    .raw_first_parent_path_history(fallback, path, page, operation, items)
                    .await;
            };
            if oids.is_empty() {
                return Err(Error::InternalInvariant {
                    invariant: "commit graph returned an empty first-parent batch",
                });
            }
            let commits = path_history_commits(&oids, operation).await?;
            // The graph only supplies the batch shape. Raw commit objects must
            // confirm every positional parent before the batch can affect history.
            if !commit_graph.parents_match(&commits, operation).await? {
                let fallback = carry.as_ref().map_or(next_oid, |(commit, _)| commit.oid);
                return self
                    .raw_first_parent_path_history(fallback, path, page, operation, items)
                    .await;
            }
            let entries = entries_at_trees(&commits, path, operation).await?;
            let batch = commits.into_iter().zip(entries);
            let mut batch = batch.into_iter();
            let mut current = match carry.take() {
                Some(carry) => carry,
                None => batch.next().ok_or(Error::InternalInvariant {
                    invariant: "first-parent prefetch produced no commits",
                })?,
            };
            for parent in batch {
                let resume = parent.0.oid;
                if append_path_history_change(
                    &mut items,
                    current.0,
                    current.1.as_ref(),
                    std::slice::from_ref(&parent.1),
                    page,
                    operation,
                )
                .await?
                {
                    return self.first_parent_path_page(path, items, Some(resume));
                }
                current = parent;
            }
            let Some(parent) = current.0.parents.first().copied() else {
                let _ = append_path_history_change(
                    &mut items,
                    current.0,
                    current.1.as_ref(),
                    &[],
                    page,
                    operation,
                )
                .await?;
                return Ok(Page { items, next: None });
            };
            carry = Some(current);
            next_oid = parent;
        }
    }

    async fn raw_first_parent_path_history(
        &self,
        start: ObjectId,
        path: &GitPath,
        page: &PageRequest,
        operation: &OperationContext,
        mut items: Vec<PathHistoryEntry>,
    ) -> Result<Page<PathHistoryEntry>> {
        const PREFETCH: usize = 16;

        let mut carry: Option<(Commit, Option<TreeEntry>)> = None;
        let mut next_oid = start;
        loop {
            let mut commits = Vec::new();
            commits
                .try_reserve_exact(PREFETCH)
                .map_err(|source| Error::Allocation {
                    requested: PREFETCH.saturating_mul(mem::size_of::<Commit>()),
                    source,
                })?;
            let mut oid = Some(next_oid);
            while commits.len() < PREFETCH
                && let Some(current_oid) = oid
            {
                operation.ensure_active()?;
                let commit = path_history_commit(current_oid, operation).await?;
                oid = commit.parents.first().copied();
                commits.push(commit);
            }
            let entries = entries_at_trees(&commits, path, operation).await?;
            let mut batch = commits.into_iter().zip(entries);
            let mut current = match carry.take() {
                Some(carry) => carry,
                None => batch.next().ok_or(Error::InternalInvariant {
                    invariant: "first-parent prefetch produced no commits",
                })?,
            };
            for parent in batch {
                let resume = parent.0.oid;
                if append_path_history_change(
                    &mut items,
                    current.0,
                    current.1.as_ref(),
                    std::slice::from_ref(&parent.1),
                    page,
                    operation,
                )
                .await?
                {
                    return self.first_parent_path_page(path, items, Some(resume));
                }
                current = parent;
            }
            let Some(parent) = current.0.parents.first().copied() else {
                let _ = append_path_history_change(
                    &mut items,
                    current.0,
                    current.1.as_ref(),
                    &[],
                    page,
                    operation,
                )
                .await?;
                return Ok(Page { items, next: None });
            };
            carry = Some(current);
            next_oid = parent;
        }
    }

    fn first_parent_path_page(
        &self,
        path: &GitPath,
        items: Vec<PathHistoryEntry>,
        resume: Option<ObjectId>,
    ) -> Result<Page<PathHistoryEntry>> {
        let next = resume
            .map(|resume| {
                PageCursor::path_history(
                    self.commit_oid,
                    HistoryTraversal::FirstParent,
                    path,
                    0,
                    resume,
                )
            })
            .transpose()?;
        Ok(Page { items, next })
    }

    /// Return commits that changed one exact path under a parent policy.
    ///
    /// Content, mode, type, addition, and deletion changes are detected from
    /// raw tree entries. Rename similarity is intentionally not inferred.
    pub async fn path_history(
        &self,
        path: &GitPath,
        traversal: HistoryTraversal,
        page: &PageRequest,
        operation: &OperationContext,
    ) -> Result<Page<PathHistoryEntry>> {
        self.ensure_operation(operation)?;
        let (skip, first_parent_start) = match page.after() {
            Some(cursor) => {
                let decoded = cursor.decode_path_history()?;
                if decoded.start != self.commit_oid
                    || decoded.mode != traversal
                    || decoded.path != path.as_bytes()
                {
                    return Err(Error::InvalidCursor {
                        reason: CursorError::ContextMismatch,
                    });
                }
                (decoded.skip, decoded.resume)
            }
            None => (0, self.commit_oid),
        };
        if traversal == HistoryTraversal::FirstParent {
            return self
                .first_parent_path_history(first_parent_start, path, page, operation)
                .await;
        }
        let mut pending = vec![self.commit_oid];
        let mut visited = HashSet::new();
        let mut traversed = 0u64;
        let mut items = Vec::new();
        let mut next_skip = None;
        while let Some(oid) = pending.pop() {
            operation.ensure_active()?;
            if !visited.insert(oid) {
                continue;
            }
            operation.charge(BudgetDimension::HistoryCommits, 1).await?;
            let commit = operation.read_commit(oid).await?;
            match traversal {
                HistoryTraversal::FirstParent => {
                    if let Some(parent) = commit.parents.first() {
                        pending.push(*parent);
                    }
                }
                HistoryTraversal::AllParents => {
                    queue_all_parents(
                        &mut pending,
                        &commit,
                        self.commit_graph.as_deref(),
                        operation,
                    )
                    .await?;
                }
            }
            let mut filled_page = false;
            if traversed >= skip
                && let Some(kind) = path_change(&commit, path, traversal, operation).await?
            {
                operation
                    .charge(
                        BudgetDimension::ResponseBytes,
                        commit_response_bytes(&commit)
                            .saturating_add(mem::size_of::<PathHistoryEntry>() as u64),
                    )
                    .await?;
                items.try_reserve(1).map_err(|source| Error::Allocation {
                    requested: mem::size_of::<PathHistoryEntry>(),
                    source,
                })?;
                items.push(PathHistoryEntry { commit, kind });
                filled_page = items.len() == page.limit();
            }
            traversed = traversed.checked_add(1).ok_or(Error::LimitExceeded {
                limit: "history commits",
                actual: u64::MAX,
                maximum: u64::MAX,
            })?;
            if filled_page {
                while pending.last().is_some_and(|oid| visited.contains(oid)) {
                    pending.pop();
                }
                if !pending.is_empty() {
                    next_skip = Some(traversed);
                }
                break;
            }
        }
        let next = next_skip
            .map(|skip| {
                PageCursor::path_history(self.commit_oid, traversal, path, skip, self.commit_oid)
            })
            .transpose()?;
        Ok(Page { items, next })
    }

    /// Recursively compare this snapshot with an older snapshot.
    ///
    /// Equal tree IDs prune complete subtrees. Results preserve raw Git path
    /// ordering and fail with a limit error rather than returning an
    /// unmarked partial comparison.
    pub async fn compare(&self, base: &Self, operation: &OperationContext) -> Result<Comparison> {
        self.ensure_operation(operation)?;
        base.ensure_operation(operation)?;
        if !Arc::ptr_eq(&self.repository, &base.repository) {
            return Err(Error::InternalInvariant {
                invariant: "comparison snapshots belong to different repository generations",
            });
        }
        let mut changes = Vec::new();
        compare_trees(
            base.root_tree_oid,
            self.root_tree_oid,
            &GitPath::root(),
            0,
            &mut changes,
            operation,
        )
        .await?;
        changes.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(Comparison {
            base: base.commit_oid,
            head: self.commit_oid,
            changes,
        })
    }

    /// Produce a deterministic bounded textual diff for one exact path.
    ///
    /// Binary, pointer, oversized, and unsupported-encoding inputs return an
    /// explicit classification with no hunks. This implementation emits one
    /// complete replacement hunk and performs no rename similarity analysis.
    pub async fn diff(
        &self,
        base: &Self,
        path: &GitPath,
        operation: &OperationContext,
    ) -> Result<Diff> {
        self.ensure_operation(operation)?;
        base.ensure_operation(operation)?;
        if !Arc::ptr_eq(&self.repository, &base.repository) {
            return Err(Error::InternalInvariant {
                invariant: "diff snapshots belong to different repository generations",
            });
        }
        let old = read_optional_blob(base, path, operation).await?;
        let new = read_optional_blob(self, path, operation).await?;
        let old_bytes = old.as_ref().map_or(&[][..], |blob| blob.bytes.as_ref());
        let new_bytes = new.as_ref().map_or(&[][..], |blob| blob.bytes.as_ref());
        let input_bytes = (old_bytes.len() as u64).saturating_add(new_bytes.len() as u64);
        if let Err(error) = operation
            .charge(BudgetDimension::DiffInputBytes, input_bytes)
            .await
        {
            return limit_as_diff(path, error);
        }
        let classification = classify_diff(old.as_ref(), new.as_ref(), operation.cancellation())?;
        if classification != DiffClassification::Text {
            return Ok(Diff {
                path: path.clone(),
                classification,
                hunks: Vec::new(),
            });
        }
        if old_bytes == new_bytes {
            return Ok(Diff {
                path: path.clone(),
                classification,
                hunks: Vec::new(),
            });
        }
        let old_lines = line_count(old_bytes, operation.cancellation())?;
        let new_lines = line_count(new_bytes, operation.cancellation())?;
        let output_size = old_bytes
            .len()
            .saturating_add(new_bytes.len())
            .saturating_add(old_lines)
            .saturating_add(new_lines);
        if let Err(error) = operation
            .charge(BudgetDimension::DiffOutputBytes, output_size as u64)
            .await
        {
            return limit_as_diff(path, error);
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(output_size)
            .map_err(|source| Error::Allocation {
                requested: output_size,
                source,
            })?;
        append_diff_lines(&mut bytes, b'-', old_bytes, operation.cancellation())?;
        append_diff_lines(&mut bytes, b'+', new_bytes, operation.cancellation())?;
        operation
            .charge(BudgetDimension::ResponseBytes, bytes.len() as u64)
            .await?;
        Ok(Diff {
            path: path.clone(),
            classification,
            hunks: vec![DiffHunk {
                old_start: 1,
                old_lines: old_lines as u64,
                new_start: 1,
                new_lines: new_lines as u64,
                bytes: bytes::Bytes::from(bytes),
            }],
        })
    }

    /// Traverse the snapshot into bounded archive entries without a checkout.
    ///
    /// Tree and submodule entries carry metadata only. Blob and symlink entries
    /// contain verified Git-representation bytes. Results use canonical raw
    /// path order and cancellation is checked throughout traversal.
    pub async fn archive(&self, operation: &OperationContext) -> Result<Vec<ArchiveEntry>> {
        self.ensure_operation(operation)?;
        let mut pending = vec![(self.root_tree_oid, GitPath::root(), 0u64)];
        let mut entries = Vec::new();
        while let Some((tree_oid, parent, depth)) = pending.pop() {
            operation.ensure_active()?;
            let tree = operation.read_tree(tree_oid, &parent).await?;
            for entry in tree.into_iter().rev() {
                operation.ensure_active()?;
                let entry_depth = next_depth(depth)?;
                operation
                    .charge(BudgetDimension::Depth, entry_depth)
                    .await?;
                operation.charge(BudgetDimension::ArchiveEntries, 1).await?;
                let (bytes, metadata) =
                    if matches!(entry.kind, EntryKind::Blob | EntryKind::Symlink) {
                        let blob = operation
                            .parse_blob(operation.read_object(entry.oid).await?, entry.mode)
                            .await?;
                        operation
                            .charge(BudgetDimension::ArchiveBytes, blob.bytes.len() as u64)
                            .await?;
                        (Some(blob.bytes), Some(blob.metadata))
                    } else {
                        (None, None)
                    };
                entries.try_reserve(1).map_err(|source| Error::Allocation {
                    requested: mem::size_of::<ArchiveEntry>(),
                    source,
                })?;
                if entry.kind == EntryKind::Tree {
                    pending.push((entry.oid, entry.path.clone(), entry_depth));
                }
                entries.push(ArchiveEntry {
                    path: entry.path,
                    oid: entry.oid,
                    mode: entry.mode,
                    kind: entry.kind,
                    bytes,
                    metadata,
                });
            }
        }
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        let response_bytes = entries.iter().fold(0u64, |total, entry| {
            total
                .saturating_add(entry.path.as_bytes().len() as u64)
                .saturating_add(entry.bytes.as_ref().map_or(0, |bytes| bytes.len() as u64))
        });
        operation
            .charge(BudgetDimension::ResponseBytes, response_bytes)
            .await?;
        Ok(entries)
    }

    /// Traverse every entry beneath one directory without reading blob bodies.
    ///
    /// The root lists the whole snapshot; another directory reads only its own
    /// subtree and excludes itself. Results use deterministic raw path order. A
    /// missing path fails with [`Error::PathNotFound`] and a non-directory with
    /// [`Error::PathComponentNotTree`]. Tree reads are batched while the
    /// operation's object, entry, response-byte, depth, time, and cancellation
    /// limits bound the traversal.
    pub async fn list_tree_recursive(
        &self,
        path: &GitPath,
        operation: &OperationContext,
    ) -> Result<Vec<TreeEntry>> {
        // Neighbouring trees of a pack share a request. This bounds the parsed
        // trees in memory, not the requests in flight.
        const TREE_READ_BATCH: usize = 1024;

        self.ensure_operation(operation)?;
        let directory = self
            .entry(path, operation)
            .await?
            .ok_or(Error::PathNotFound)?;
        if directory.kind != EntryKind::Tree {
            return Err(Error::PathComponentNotTree {
                actual: directory.kind,
            });
        }
        // Depth stays absolute, so a subtree meets the same bound as a full listing.
        let depth = path.components().count() as u64;
        let mut pending = vec![(directory.oid, directory.path, depth)];
        let mut entries = Vec::new();
        while !pending.is_empty() {
            operation.ensure_active()?;
            let start = pending.len().saturating_sub(TREE_READ_BATCH);
            let batch = pending.split_off(start);
            let trees = operation
                .read_trees(batch.iter().map(|(oid, _, _)| *oid).collect())
                .await?;
            for (oid, parent, depth) in batch {
                let tree = trees.get(&oid).ok_or(Error::InternalInvariant {
                    invariant: "recursive tree batch omitted a directory",
                })?;
                let tree = materialize_tree(tree, &parent)?;
                entries
                    .try_reserve(tree.len())
                    .map_err(|source| Error::Allocation {
                        requested: tree.len().saturating_mul(mem::size_of::<TreeEntry>()),
                        source,
                    })?;
                pending
                    .try_reserve(tree.len())
                    .map_err(|source| Error::Allocation {
                        requested: tree.len().saturating_mul(mem::size_of::<(
                            ObjectId,
                            GitPath,
                            u64,
                        )>()),
                        source,
                    })?;
                for entry in tree {
                    let entry_depth = next_depth(depth)?;
                    operation
                        .charge(BudgetDimension::Depth, entry_depth)
                        .await?;
                    operation.charge(BudgetDimension::Entries, 1).await?;
                    operation
                        .charge(
                            BudgetDimension::ResponseBytes,
                            entry.path.as_bytes().len() as u64,
                        )
                        .await?;
                    if entry.kind == EntryKind::Tree {
                        pending.push((entry.oid, entry.path.clone(), entry_depth));
                    }
                    entries.push(entry);
                }
            }
        }
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(entries)
    }

    /// Stream bounded archive entries while owning and finalizing the operation.
    ///
    /// The stream reads no descendants until polled. Dropping it triggers the
    /// operation's tracked cleanup fallback; normal completion reports locator
    /// close failures as the terminal stream error.
    pub fn archive_stream(&self, operation: OperationContext) -> Result<ArchiveStream> {
        let reader = self.archive_reader(operation)?;
        Ok(Box::pin(futures_util::stream::try_unfold(
            reader,
            |mut reader| async move { Ok(reader.next().await?.map(|entry| (entry, reader))) },
        )))
    }

    /// Open a bounded archive reader with explicit asynchronous close.
    ///
    /// No descendants are fetched until the reader advances. Close releases the
    /// read session without traversing remaining entries or claiming their integrity.
    pub fn archive_reader(&self, operation: OperationContext) -> Result<ArchiveReader> {
        self.ensure_operation(&operation)?;
        Ok(ArchiveReader {
            operation: Some(operation),
            logical_sizes: false,
            pending: vec![ArchiveWork::Tree {
                oid: self.root_tree_oid,
                parent: GitPath::root(),
                depth: 0,
            }],
        })
    }

    /// Resolve one exact byte path without following symlinks.
    ///
    /// Traversal reads at most one dependent tree per path component and uses
    /// canonical Git tree order for bounded exact-name lookup. The root is
    /// returned as a synthetic tree entry. Missing final entries return `None`;
    /// a non-tree intermediate component returns a structured error.
    pub async fn entry(
        &self,
        path: &GitPath,
        operation: &OperationContext,
    ) -> Result<Option<TreeEntry>> {
        self.ensure_operation(operation)?;
        if path.is_root() {
            return Ok(Some(TreeEntry {
                path: GitPath::root(),
                oid: self.root_tree_oid,
                mode: EntryMode::Tree,
                kind: EntryKind::Tree,
                size: None,
            }));
        }

        let mut tree_oid = self.root_tree_oid;
        let mut parent = GitPath::root();
        let mut components = path.components().peekable();
        let mut depth = 0u64;
        while let Some(component) = components.next() {
            operation.ensure_active()?;
            depth = depth.checked_add(1).ok_or(Error::LimitExceeded {
                limit: "traversal depth",
                actual: u64::MAX,
                maximum: u64::MAX,
            })?;
            operation.charge(BudgetDimension::Depth, depth).await?;
            let found = operation
                .read_tree_entry(tree_oid, &parent, component)
                .await?;
            let Some(entry) = found else {
                return Ok(None);
            };
            if components.peek().is_none() {
                return Ok(Some(entry));
            }
            if entry.kind != EntryKind::Tree {
                return Err(Error::PathComponentNotTree { actual: entry.kind });
            }
            tree_oid = entry.oid;
            parent = entry.path;
        }
        Err(Error::InternalInvariant {
            invariant: "non-root path traversal had no components",
        })
    }

    /// List immediate children of one directory in canonical Git order.
    ///
    /// This method never recursively reads descendants and leaves child blob
    /// sizes absent. Pagination is based on exact raw names from the pinned
    /// tree; the HTTP boundary is responsible for signing repository-bound
    /// cursors before exposing them to clients.
    pub async fn list_directory(
        &self,
        path: &GitPath,
        page: &PageRequest,
        operation: &OperationContext,
    ) -> Result<Page<TreeEntry>> {
        self.list_directory_with_metadata(path, page, DirectoryMetadata::None, operation)
            .await
    }

    /// List immediate children with an explicit bounded metadata policy.
    ///
    /// `BlobSizes` reads only blob-backed entries contained in the returned
    /// page and performs one batched exact-locator lookup for those objects.
    pub async fn list_directory_with_metadata(
        &self,
        path: &GitPath,
        page: &PageRequest,
        metadata: DirectoryMetadata,
        operation: &OperationContext,
    ) -> Result<Page<TreeEntry>> {
        let (_, mut result) = self.directory_page(path, page, operation).await?;
        let items = &mut result.items;
        if metadata == DirectoryMetadata::BlobSizes {
            let positions_and_oids = items
                .iter()
                .enumerate()
                .filter(|(_, entry)| matches!(entry.kind, EntryKind::Blob | EntryKind::Symlink))
                .map(|(position, entry)| (position, entry.oid))
                .collect::<Vec<_>>();
            let oids = positions_and_oids
                .iter()
                .map(|(_, oid)| *oid)
                .collect::<Vec<_>>();
            let objects = operation.read_objects(&oids).await?;
            for ((position, _), object) in positions_and_oids.into_iter().zip(objects) {
                let mode = items[position].mode;
                let blob = operation.parse_blob(object, mode).await?;
                items[position].size = Some(blob.metadata.git_size);
            }
        }
        Ok(result)
    }

    /// Classify this page without walking child paths or hydrating external content.
    pub async fn list_directory_content(
        &self,
        path: &GitPath,
        page: &PageRequest,
        operation: &OperationContext,
    ) -> Result<DirectoryPage> {
        let (oid, page) = self.directory_page(path, page, operation).await?;
        let items = operation.directory_content(page.items).await?;
        Ok(DirectoryPage {
            oid,
            items,
            next: page.next,
        })
    }

    async fn directory_page(
        &self,
        path: &GitPath,
        page: &PageRequest,
        operation: &OperationContext,
    ) -> Result<(ObjectId, Page<TreeEntry>)> {
        self.ensure_operation(operation)?;
        let directory = self
            .entry(path, operation)
            .await?
            .ok_or(Error::PathNotFound)?;
        if directory.kind != EntryKind::Tree {
            return Err(Error::PathComponentNotTree {
                actual: directory.kind,
            });
        }
        operation.charge(BudgetDimension::LogicalObjects, 1).await?;
        let entries = operation.read_raw_tree(directory.oid).await?;
        let start = match page.after() {
            Some(cursor) => {
                let decoded = cursor.decode_directory()?;
                let expected_limit =
                    u64::try_from(page.limit()).map_err(|_| Error::InvalidCursor {
                        reason: crate::CursorError::ContextMismatch,
                    })?;
                if decoded.commit != self.commit_oid
                    || decoded.tree != directory.oid
                    || decoded.limit != expected_limit
                    || decoded.path != path.as_bytes()
                {
                    return Err(Error::InvalidCursor {
                        reason: crate::CursorError::ContextMismatch,
                    });
                }
                // Git orders directories with a trailing slash. Seek the exact
                // pinned name in that order instead of rescanning previous pages.
                let (index, comparisons) = find_tree_entry_index(&entries, decoded.last_name);
                operation
                    .charge(BudgetDimension::Entries, comparisons)
                    .await?;
                index.ok_or(Error::InvalidCursor {
                    reason: crate::CursorError::ContextMismatch,
                })? + 1
            }
            None => 0,
        };
        let end = start.saturating_add(page.limit()).min(entries.len());
        // Charge and allocate only the selected entries. Charging unused page
        // capacity rejects valid multi-directory mutations at page boundaries.
        operation
            .charge(BudgetDimension::Entries, (end - start) as u64)
            .await?;
        operation.ensure_active()?;
        let items = materialize_tree(&entries[start..end], path)?;
        operation.ensure_active()?;
        let next = if end < entries.len() {
            items
                .last()
                .and_then(|entry| entry.path.file_name())
                .map(|name| {
                    PageCursor::directory(self.commit_oid, directory.oid, path, page.limit(), name)
                })
                .transpose()?
        } else {
            None
        };
        Ok((directory.oid, Page { items, next }))
    }

    /// Find the newest first-parent commit that changed each listed directory entry.
    ///
    /// Entries must be immediate children returned by this snapshot. The result
    /// preserves their order and batches authenticated path-state page reads.
    pub async fn latest_directory_entry_commits(
        &self,
        directory: &GitPath,
        entries: &[TreeEntry],
        operation: &OperationContext,
    ) -> Result<Vec<CommitSummary>> {
        self.ensure_operation(operation)?;
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        for entry in entries {
            let name = entry.path.file_name().ok_or(Error::InternalInvariant {
                invariant: "directory listing contained the repository root",
            })?;
            if directory.join(name)? != entry.path {
                return Err(Error::InternalInvariant {
                    invariant: "directory history entry was not an immediate child",
                });
            }
        }

        if let Some(index) = self.repository.path_state(operation).await? {
            let paths = entries
                .iter()
                .map(|entry| entry.path.clone())
                .collect::<Vec<_>>();
            return index
                .latest(&self.repository.store, self.commit_oid, &paths, operation)
                .await;
        }
        Err(Error::PathStateIndexing {
            generation: self.repository.generation,
        })
    }

    /// Read and verify blob-backed content at one exact path.
    ///
    /// Ordinary and symlink entries return their Git representation bytes.
    /// Trees and submodules return [`Error::EntryNotBlob`]. Object and aggregate
    /// byte limits plus cancellation are enforced by the shared operation.
    pub async fn read_blob(&self, path: &GitPath, operation: &OperationContext) -> Result<Blob> {
        self.ensure_operation(operation)?;
        let entry = self
            .entry(path, operation)
            .await?
            .ok_or(Error::PathNotFound)?;
        if !matches!(entry.kind, EntryKind::Blob | EntryKind::Symlink) {
            return Err(Error::EntryNotBlob { actual: entry.kind });
        }
        let blob = operation
            .parse_blob(operation.read_object(entry.oid).await?, entry.mode)
            .await?;
        operation
            .charge(BudgetDimension::ResponseBytes, blob.bytes.len() as u64)
            .await?;
        Ok(blob)
    }

    /// Read metadata for blob-backed content without materializing pointer targets.
    pub async fn blob_metadata(
        &self,
        path: &GitPath,
        operation: &OperationContext,
    ) -> Result<BlobMetadata> {
        self.ensure_operation(operation)?;
        let entry = self
            .entry(path, operation)
            .await?
            .ok_or(Error::PathNotFound)?;
        if !matches!(entry.kind, EntryKind::Blob | EntryKind::Symlink) {
            return Err(Error::EntryNotBlob { actual: entry.kind });
        }
        let metadata = operation.read_object_metadata(entry.oid).await?;
        if metadata.kind != gix_object::Kind::Blob {
            return Err(Error::ObjectKind {
                oid: metadata.oid,
                expected: gix_object::Kind::Blob,
                actual: metadata.kind,
            });
        }
        if metadata.size <= crab_git::MAX_LFS_POINTER_SIZE as u64 {
            return operation
                .parse_blob(
                    operation.read_small_metadata_object(entry.oid).await?,
                    entry.mode,
                )
                .await
                .map(|blob| blob.metadata);
        }
        Ok(BlobMetadata {
            oid: metadata.oid,
            git_size: metadata.size,
            logical_size: Some(metadata.size),
            mode: entry.mode,
            kind: entry.kind,
            classification: crate::ContentClassification::OrdinaryGit,
        })
    }

    /// Read a symbolic link's exact target bytes without following it.
    pub async fn symlink(&self, path: &GitPath, operation: &OperationContext) -> Result<Symlink> {
        self.ensure_operation(operation)?;
        let entry = self
            .entry(path, operation)
            .await?
            .ok_or(Error::PathNotFound)?;
        if entry.kind != EntryKind::Symlink {
            return Err(Error::EntryNotSymlink { actual: entry.kind });
        }
        let blob = operation
            .parse_blob(operation.read_object(entry.oid).await?, entry.mode)
            .await?;
        operation
            .charge(BudgetDimension::ResponseBytes, blob.bytes.len() as u64)
            .await?;
        Ok(Symlink {
            entry,
            target: blob.bytes,
        })
    }

    /// Return a submodule's recorded gitlink commit without network access.
    pub async fn submodule(
        &self,
        path: &GitPath,
        operation: &OperationContext,
    ) -> Result<Submodule> {
        self.ensure_operation(operation)?;
        let entry = self
            .entry(path, operation)
            .await?
            .ok_or(Error::PathNotFound)?;
        if entry.kind != EntryKind::Submodule {
            return Err(Error::EntryNotSubmodule { actual: entry.kind });
        }
        Ok(Submodule {
            commit: entry.oid,
            entry,
        })
    }

    fn ensure_operation(&self, operation: &OperationContext) -> Result<()> {
        if operation.belongs_to(&self.repository) {
            Ok(())
        } else {
            Err(Error::InternalInvariant {
                invariant: "operation belongs to another repository generation",
            })
        }
    }
}

enum ArchiveWork {
    Tree {
        oid: ObjectId,
        parent: GitPath,
        depth: u64,
    },
    Entry {
        entry: TreeEntry,
        depth: u64,
    },
}

/// Incremental archive traversal owning its operation and locator session.
///
/// Observe EOF or call `close` to receive finalization errors. Drop schedules
/// tracked cleanup but cannot return its result to the consumer.
pub struct ArchiveReader {
    logical_sizes: bool,
    operation: Option<OperationContext>,
    pending: Vec<ArchiveWork>,
}

impl ArchiveReader {
    /// Account declared logical payload sizes instead of Git representation sizes.
    ///
    /// Bytes remain the verified Git representation. The consumer must reconstruct
    /// pointer content within this operation before advancing to the next entry.
    #[must_use]
    pub fn with_logical_content_sizes(mut self) -> Self {
        self.logical_sizes = true;
        self
    }

    /// Borrow the operation for reconstruction sharing this traversal's budget and session.
    #[must_use]
    pub fn operation(&self) -> Option<&OperationContext> {
        self.operation.as_ref()
    }

    /// Finalize traversal while retaining a consumer's primary failure.
    pub async fn finish<T>(mut self, result: Result<T>) -> Result<T> {
        self.pending.clear();
        match self.operation.take() {
            Some(operation) => operation.finish(result).await,
            None => result,
        }
    }

    /// Read the next verified entry, finalizing on EOF or failure.
    ///
    /// After termination, further calls return EOF. Drive calls to completion to
    /// observe finalization errors; dropping an in-flight call may leave only
    /// tracked fallback cleanup, and traversal need not be resumable.
    pub async fn next(&mut self) -> Result<Option<ArchiveEntry>> {
        if self.operation.is_none() {
            return Ok(None);
        }
        let result = self.next_entry().await;
        if matches!(result, Ok(Some(_))) {
            return result;
        }
        let operation = self.operation.take().ok_or(Error::InternalInvariant {
            invariant: "archive reader finalized without an operation",
        })?;
        self.pending.clear();
        operation.finish(result).await
    }

    /// Release the read session and report close errors without reading more entries.
    pub async fn close(self) -> Result<()> {
        self.finish(Ok(())).await
    }

    async fn next_entry(&mut self) -> Result<Option<ArchiveEntry>> {
        loop {
            let Some(work) = self.pending.pop() else {
                return Ok(None);
            };
            let operation = self.operation.as_ref().ok_or(Error::InternalInvariant {
                invariant: "archive stream has no operation",
            })?;
            operation.ensure_active()?;
            match work {
                ArchiveWork::Tree { oid, parent, depth } => {
                    let tree = operation.read_tree(oid, &parent).await?;
                    let entry_depth = next_depth(depth)?;
                    // One pending level comes from one verified tree object,
                    // so queue memory is bounded by the per-object byte limit.
                    self.pending
                        .try_reserve(tree.len())
                        .map_err(|source| Error::Allocation {
                            requested: tree.len().saturating_mul(mem::size_of::<ArchiveWork>()),
                            source,
                        })?;
                    self.pending
                        .extend(tree.into_iter().rev().map(|entry| ArchiveWork::Entry {
                            entry,
                            depth: entry_depth,
                        }));
                }
                ArchiveWork::Entry { entry, depth } => {
                    operation.charge(BudgetDimension::Depth, depth).await?;
                    operation.charge(BudgetDimension::ArchiveEntries, 1).await?;
                    let (bytes, metadata, content_size) =
                        if matches!(entry.kind, EntryKind::Blob | EntryKind::Symlink) {
                            let blob = operation
                                .parse_blob(operation.read_object(entry.oid).await?, entry.mode)
                                .await?;
                            let content_size = if self.logical_sizes {
                                blob.metadata.logical_size.ok_or(Error::InternalInvariant {
                                    invariant: "verified archive blob has no logical size",
                                })?
                            } else {
                                blob.metadata.git_size
                            };
                            operation
                                .charge(BudgetDimension::ArchiveBytes, content_size)
                                .await?;
                            (Some(blob.bytes), Some(blob.metadata), content_size)
                        } else {
                            (None, None, 0)
                        };
                    if entry.kind == EntryKind::Tree {
                        self.pending.push(ArchiveWork::Tree {
                            oid: entry.oid,
                            parent: entry.path.clone(),
                            depth,
                        });
                    }
                    let response_bytes =
                        (entry.path.as_bytes().len() as u64).saturating_add(content_size);
                    operation
                        .charge(BudgetDimension::ResponseBytes, response_bytes)
                        .await?;
                    return Ok(Some(ArchiveEntry {
                        path: entry.path,
                        oid: entry.oid,
                        mode: entry.mode,
                        kind: entry.kind,
                        bytes,
                        metadata,
                    }));
                }
            }
        }
    }
}

async fn read_optional_blob(
    snapshot: &RemoteGitSnapshot,
    path: &GitPath,
    operation: &OperationContext,
) -> Result<Option<Blob>> {
    let Some(entry) = snapshot.entry(path, operation).await? else {
        return Ok(None);
    };
    if !matches!(entry.kind, EntryKind::Blob | EntryKind::Symlink) {
        return Err(Error::EntryNotBlob { actual: entry.kind });
    }
    operation
        .parse_blob(operation.read_object(entry.oid).await?, entry.mode)
        .await
        .map(Some)
}

async fn read_blame_blob(
    snapshot: &RemoteGitSnapshot,
    path: &GitPath,
    operation: &OperationContext,
) -> Result<Blob> {
    let entry = snapshot
        .entry(path, operation)
        .await?
        .ok_or(Error::PathNotFound)?;
    blame_blob_for_entry(entry, operation).await
}

async fn optional_blame_blob_for_entry(
    entry: TreeEntry,
    operation: &OperationContext,
) -> Result<Option<Blob>> {
    let blob = operation
        .parse_blob(operation.read_object(entry.oid).await?, entry.mode)
        .await?;
    Ok(blame_unsupported_reason(&blob).is_none().then_some(blob))
}

async fn blame_blob_for_entry(entry: TreeEntry, operation: &OperationContext) -> Result<Blob> {
    if entry.kind != EntryKind::Blob {
        return Err(Error::BlameUnsupported {
            reason: BlameUnsupportedReason::EntryKind,
        });
    }
    let blob = operation
        .parse_blob(operation.read_object(entry.oid).await?, entry.mode)
        .await?;
    if let Some(reason) = blame_unsupported_reason(&blob) {
        return Err(Error::BlameUnsupported { reason });
    }
    Ok(blob)
}

fn blame_unsupported_reason(blob: &Blob) -> Option<BlameUnsupportedReason> {
    match blob.metadata.classification {
        ContentClassification::CrabPointer => return Some(BlameUnsupportedReason::CrabPointer),
        ContentClassification::LfsPointer => return Some(BlameUnsupportedReason::LfsPointer),
        ContentClassification::OrdinaryGit => {}
    }
    if blob.bytes.contains(&0) {
        return Some(BlameUnsupportedReason::Binary);
    }
    std::str::from_utf8(&blob.bytes)
        .is_err()
        .then_some(BlameUnsupportedReason::UnsupportedEncoding)
}

fn line_ranges(
    bytes: &[u8],
    expected: usize,
    cancellation: &tokio_util::sync::CancellationToken,
) -> Result<Vec<Range<usize>>> {
    check_cpu_cancellation(cancellation)?;
    let mut start = 0;
    let mut ranges = Vec::new();
    ranges
        .try_reserve_exact(expected)
        .map_err(|source| Error::Allocation {
            requested: expected.saturating_mul(mem::size_of::<Range<usize>>()),
            source,
        })?;
    for (position, byte) in bytes.iter().enumerate() {
        if position % CPU_CANCELLATION_INTERVAL == 0 && cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if *byte == b'\n' {
            ranges.push(start..position + 1);
            start = position + 1;
        }
    }
    if start < bytes.len() {
        ranges.push(start..bytes.len());
    }
    if ranges.len() != expected {
        return Err(Error::InternalInvariant {
            invariant: "line count changed while building ranges",
        });
    }
    Ok(ranges)
}

fn comparison_cells(parent_lines: usize, current_lines: usize) -> Result<u64> {
    let rows = u64::try_from(parent_lines)
        .ok()
        .and_then(|value| value.checked_add(1));
    let columns = u64::try_from(current_lines)
        .ok()
        .and_then(|value| value.checked_add(1));
    rows.zip(columns)
        .and_then(|(rows, columns)| rows.checked_mul(columns))
        .ok_or(Error::LimitExceeded {
            limit: "blame comparison cells",
            actual: u64::MAX,
            maximum: u64::MAX,
        })
}

fn matching_ends(
    parent: &[u8],
    parent_lines: &[Range<usize>],
    current: &[u8],
    current_lines: &[Range<usize>],
    cancellation: &tokio_util::sync::CancellationToken,
) -> Result<(usize, usize)> {
    let shared = parent_lines.len().min(current_lines.len());
    let mut prefix = 0;
    while prefix < shared
        && parent[parent_lines[prefix].clone()] == current[current_lines[prefix].clone()]
    {
        if prefix % CPU_CANCELLATION_INTERVAL == 0 {
            check_cpu_cancellation(cancellation)?;
        }
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < shared - prefix
        && parent[parent_lines[parent_lines.len() - suffix - 1].clone()]
            == current[current_lines[current_lines.len() - suffix - 1].clone()]
    {
        if suffix % CPU_CANCELLATION_INTERVAL == 0 {
            check_cpu_cancellation(cancellation)?;
        }
        suffix += 1;
    }
    Ok((prefix, suffix))
}

async fn git_line_matches(
    runtime: &crate::RemoteGitRuntime,
    parent: bytes::Bytes,
    parent_line_count: usize,
    current: bytes::Bytes,
    current_line_count: usize,
    cancellation: tokio_util::sync::CancellationToken,
) -> Result<crate::runtime::LineMatches> {
    let input_memory = runtime
        .reserve_bytes(
            parent_line_count
                .saturating_add(current_line_count)
                .saturating_mul(128),
        )
        .await?;
    let output_memory = runtime
        .reserve_bytes(
            parent_line_count
                .min(current_line_count)
                .saturating_mul(mem::size_of::<(usize, usize)>())
                .saturating_add(mem::size_of::<Vec<(usize, usize)>>()),
        )
        .await?;
    let token = cancellation.clone();
    runtime
        .run_cpu(&cancellation, move || {
            let _input_memory = input_memory;
            check_cpu_cancellation(&token)?;
            let supported_lines = i32::MAX as usize - 1;
            if parent_line_count > supported_lines || current_line_count > supported_lines {
                return Err(Error::LimitExceeded {
                    limit: "blame diff lines",
                    actual: parent_line_count.max(current_line_count) as u64,
                    maximum: supported_lines as u64,
                });
            }
            let input = gix_imara_diff::InternedInput::new(parent.as_ref(), current.as_ref());
            if input.before.len() != parent_line_count || input.after.len() != current_line_count {
                return Err(Error::InternalInvariant {
                    invariant: "blob line count changed while preparing blame diff",
                });
            }
            // Git's default blame attribution uses Myers, including line-slider
            // postprocessing to place ambiguous repeated-line changes.
            let mut diff = gix_imara_diff::Diff::compute(gix_imara_diff::Algorithm::Myers, &input);
            diff.postprocess_lines(&input);
            check_cpu_cancellation(&token)?;
            let mut matches = Vec::new();
            matches
                .try_reserve_exact(input.before.len().min(input.after.len()))
                .map_err(|source| Error::Allocation {
                    requested: input
                        .before
                        .len()
                        .min(input.after.len())
                        .saturating_mul(mem::size_of::<(usize, usize)>()),
                    source,
                })?;
            let (mut parent_line, mut current_line) = (0usize, 0usize);
            for hunk in diff.hunks() {
                let unchanged = (hunk.before.start as usize)
                    .checked_sub(parent_line)
                    .ok_or(Error::InternalInvariant {
                        invariant: "blob diff moved a hunk backwards",
                    })?;
                let current_unchanged = (hunk.after.start as usize)
                    .checked_sub(current_line)
                    .ok_or(Error::InternalInvariant {
                        invariant: "blob diff moved a hunk backwards",
                    })?;
                if current_unchanged != unchanged {
                    return Err(Error::InternalInvariant {
                        invariant: "blob diff changed unmatched line offsets",
                    });
                }
                matches
                    .extend((0..unchanged).map(|line| (parent_line + line, current_line + line)));
                parent_line = hunk.before.end as usize;
                current_line = hunk.after.end as usize;
            }
            let unchanged =
                input
                    .before
                    .len()
                    .checked_sub(parent_line)
                    .ok_or(Error::InternalInvariant {
                        invariant: "blob diff exceeded the parent line count",
                    })?;
            let current_unchanged =
                input
                    .after
                    .len()
                    .checked_sub(current_line)
                    .ok_or(Error::InternalInvariant {
                        invariant: "blob diff exceeded the current line count",
                    })?;
            if current_unchanged != unchanged {
                return Err(Error::InternalInvariant {
                    invariant: "blob diff changed unmatched line tails",
                });
            }
            matches.extend((0..unchanged).map(|line| (parent_line + line, current_line + line)));
            check_cpu_cancellation(&token)?;
            Ok(Arc::new(crate::resident::Retained::new(
                matches,
                output_memory,
            )))
        })
        .await
}

async fn blame_ranges(
    path: &GitPath,
    origins: &[ObjectId],
    commits: &HashMap<ObjectId, crate::objects::SharedCommit>,
    operation: &OperationContext,
) -> Result<(Vec<BlameRange>, crate::resident::ReadReservation)> {
    let mut count = 0usize;
    let mut header_slots = 0usize;
    let mut response_bytes = path.as_bytes().len() as u64;
    for group in origins.chunk_by(|left, right| left == right) {
        operation.ensure_active()?;
        let commit = commits.get(&group[0]).ok_or(Error::InternalInvariant {
            invariant: "blame origin commit metadata is absent",
        })?;
        count += 1;
        header_slots = header_slots.saturating_add(
            commit
                .signature_headers
                .len()
                .saturating_mul(mem::size_of::<crate::SignatureHeader>()),
        );
        response_bytes = response_bytes
            .saturating_add(commit_response_bytes(commit))
            .saturating_add(path.as_bytes().len() as u64)
            .saturating_add(mem::size_of::<BlameRange>() as u64);
    }
    operation
        .charge(BudgetDimension::ResponseBytes, response_bytes)
        .await?;
    let requested = usize::try_from(response_bytes)
        .map_err(|_| Error::LimitExceeded {
            limit: "resident read bytes",
            actual: response_bytes,
            maximum: usize::MAX as u64,
        })?
        .saturating_add(mem::size_of::<Blame>())
        .saturating_add(header_slots);
    let reservation = operation.runtime().reserve_bytes(requested).await?;
    let mut ranges = Vec::new();
    ranges
        .try_reserve_exact(count)
        .map_err(|source| Error::Allocation {
            requested: count.saturating_mul(mem::size_of::<BlameRange>()),
            source,
        })?;
    let mut start = 1;
    for group in origins.chunk_by(|left, right| left == right) {
        operation.ensure_active()?;
        let commit = commits.get(&group[0]).ok_or(Error::InternalInvariant {
            invariant: "blame origin commit metadata is absent",
        })?;
        ranges.push(BlameRange {
            start,
            lines: group.len() as u64,
            commit: commit.value.clone(),
            source_path: path.clone(),
        });
        start += group.len() as u64;
    }
    Ok((ranges, reservation))
}

async fn path_change(
    commit: &Commit,
    path: &GitPath,
    traversal: HistoryTraversal,
    operation: &OperationContext,
) -> Result<Option<ChangeKind>> {
    let parent_oids: Vec<ObjectId> = match traversal {
        HistoryTraversal::FirstParent => commit.parents.first().copied().into_iter().collect(),
        HistoryTraversal::AllParents => commit.parents.clone(),
    };
    let mut commits = vec![commit.clone()];
    for oid in parent_oids {
        commits.push(operation.read_commit(oid).await?);
    }
    let entries = entries_at_trees(&commits, path, operation).await?;
    Ok(path_change_kind(entries[0].as_ref(), &entries[1..]))
}

async fn path_history_commit(oid: ObjectId, operation: &OperationContext) -> Result<Commit> {
    operation.charge(BudgetDimension::HistoryCommits, 1).await?;
    operation.read_commit(oid).await
}

async fn path_history_commits(
    oids: &[ObjectId],
    operation: &OperationContext,
) -> Result<Vec<Commit>> {
    operation
        .charge(BudgetDimension::HistoryCommits, oids.len() as u64)
        .await?;
    operation.read_commits(oids).await
}

async fn blame_parent_commits(
    start: ObjectId,
    commit_graph: Option<&CommitGraphIndex>,
    operation: &OperationContext,
) -> Result<Vec<crate::objects::SharedCommit>> {
    // This wave reduces repeated range setup without spanning enough unrelated
    // pack data to turn coalescing into repository-sized over-fetch.
    const GRAPH_PREFETCH: usize = 2 * 1_024;
    const RAW_PREFETCH: usize = 16;

    if let Some(commit_graph) = commit_graph
        && let Some(oids) = commit_graph
            .first_parent_chain(start, GRAPH_PREFETCH, operation)
            .await?
        && !oids.is_empty()
    {
        operation
            .charge(BudgetDimension::HistoryCommits, oids.len() as u64)
            .await?;
        let commits = operation.read_commits_shared(&oids).await?;
        let valid = commit_graph.parents_match(&commits, operation).await?
            && commits
                .windows(2)
                .all(|pair| pair[0].parents.first() == Some(&pair[1].oid));
        if valid {
            return Ok(commits);
        }
    }

    let mut commits = Vec::new();
    commits
        .try_reserve_exact(RAW_PREFETCH)
        .map_err(|source| Error::Allocation {
            requested: RAW_PREFETCH.saturating_mul(mem::size_of::<Commit>()),
            source,
        })?;
    let mut oid = Some(start);
    while commits.len() < RAW_PREFETCH
        && let Some(current_oid) = oid
    {
        operation.ensure_active()?;
        operation.charge(BudgetDimension::HistoryCommits, 1).await?;
        let commit = operation.read_commit_shared(current_oid).await?;
        oid = commit.parents.first().copied();
        commits.push(commit);
    }
    Ok(commits)
}

async fn entries_at_trees<C: Borrow<Commit>>(
    commits: &[C],
    path: &GitPath,
    operation: &OperationContext,
) -> Result<Vec<Option<TreeEntry>>> {
    if path.is_root() {
        return Ok(commits
            .iter()
            .map(|commit| {
                let commit = commit.borrow();
                Some(TreeEntry {
                    path: GitPath::root(),
                    oid: commit.tree,
                    mode: EntryMode::Tree,
                    kind: EntryKind::Tree,
                    size: None,
                })
            })
            .collect());
    }

    let mut trees = commits
        .iter()
        .map(|commit| Some(commit.borrow().tree))
        .collect::<Vec<_>>();
    let mut result = vec![None; commits.len()];
    let mut parent = GitPath::root();
    let mut components = path.components().peekable();
    let mut depth = 0u64;
    while let Some(component) = components.next() {
        operation.ensure_active()?;
        depth = depth.checked_add(1).ok_or(Error::LimitExceeded {
            limit: "traversal depth",
            actual: u64::MAX,
            maximum: u64::MAX,
        })?;
        let active = trees
            .iter()
            .enumerate()
            .filter_map(|(index, oid)| oid.map(|oid| (index, oid)))
            .collect::<Vec<_>>();
        if active.is_empty() {
            return Ok(result);
        }
        operation.charge(BudgetDimension::Depth, depth).await?;
        let oids = active.iter().map(|(_, oid)| *oid).collect::<Vec<_>>();
        let entries = operation
            .read_tree_entries(&oids, &parent, component)
            .await?;
        if components.peek().is_none() {
            for ((index, _), entry) in active.into_iter().zip(entries) {
                result[index] = entry;
            }
            return Ok(result);
        }
        for ((index, _), entry) in active.into_iter().zip(entries) {
            trees[index] = match entry {
                Some(entry) if entry.kind == EntryKind::Tree => Some(entry.oid),
                // Historical descendants are absent when an ancestor was a blob.
                // Direct entry reads keep their stricter component-kind error.
                Some(_) | None => None,
            };
        }
        parent = parent.join(component)?;
    }
    Err(Error::InternalInvariant {
        invariant: "non-root path traversal had no components",
    })
}

async fn append_path_history_change(
    items: &mut Vec<PathHistoryEntry>,
    commit: Commit,
    entry: Option<&TreeEntry>,
    parent_entries: &[Option<TreeEntry>],
    page: &PageRequest,
    operation: &OperationContext,
) -> Result<bool> {
    let Some(kind) = path_change_kind(entry, parent_entries) else {
        return Ok(false);
    };
    operation
        .charge(
            BudgetDimension::ResponseBytes,
            commit_response_bytes(&commit)
                .saturating_add(mem::size_of::<PathHistoryEntry>() as u64),
        )
        .await?;
    items.try_reserve(1).map_err(|source| Error::Allocation {
        requested: mem::size_of::<PathHistoryEntry>(),
        source,
    })?;
    items.push(PathHistoryEntry { commit, kind });
    Ok(items.len() == page.limit())
}

fn path_change_kind(
    current: Option<&TreeEntry>,
    parents: &[Option<TreeEntry>],
) -> Option<ChangeKind> {
    if parents.is_empty() {
        return current.map(|_| ChangeKind::Added);
    }
    let Some(current) = current else {
        return parents
            .iter()
            .any(Option::is_some)
            .then_some(ChangeKind::Deleted);
    };
    if parents.iter().all(Option::is_none) {
        return Some(ChangeKind::Added);
    }
    if parents
        .iter()
        .flatten()
        .any(|parent| parent.kind != current.kind)
    {
        return Some(ChangeKind::TypeChanged);
    }
    if parents
        .iter()
        .flatten()
        .any(|parent| parent.oid != current.oid)
    {
        return Some(ChangeKind::Modified);
    }
    parents
        .iter()
        .flatten()
        .any(|parent| parent.mode != current.mode)
        .then_some(ChangeKind::ModeChanged)
}

async fn commit_ancestors(
    root: ObjectId,
    operation: &OperationContext,
    commit_graph: Option<&CommitGraphIndex>,
) -> Result<HashSet<ObjectId>> {
    ahead::BaseWalk::new(root)
        .finish(operation, commit_graph)
        .await
}

async fn queue_all_parents(
    pending: &mut Vec<ObjectId>,
    commit: &Commit,
    commit_graph: Option<&CommitGraphIndex>,
    operation: &OperationContext,
) -> Result<()> {
    pending
        .try_reserve(commit.parents.len())
        .map_err(|source| Error::Allocation {
            requested: commit
                .parents
                .len()
                .saturating_mul(mem::size_of::<ObjectId>()),
            source,
        })?;
    let Some(commit_graph) = commit_graph else {
        pending.extend(commit.parents.iter().rev().copied());
        return Ok(());
    };
    if !commit_graph
        .parents_match(std::slice::from_ref(commit), operation)
        .await?
    {
        pending.extend(commit.parents.iter().rev().copied());
        return Ok(());
    }
    let mut ordered = Vec::new();
    ordered
        .try_reserve_exact(commit.parents.len())
        .map_err(|source| Error::Allocation {
            requested: commit
                .parents
                .len()
                .saturating_mul(mem::size_of::<ObjectId>()),
            source,
        })?;
    let generations = commit_graph.generations(&commit.parents, operation).await?;
    ordered.extend(commit.parents.iter().copied().zip(generations));
    ordered.sort_unstable_by(|(left, left_generation), (right, right_generation)| {
        right_generation
            .cmp(left_generation)
            .then_with(|| left.cmp(right))
    });
    pending.extend(ordered.into_iter().rev().map(|(oid, _)| oid));
    Ok(())
}

const CPU_CANCELLATION_INTERVAL: usize = 4 * 1024;

fn classify_diff(
    old: Option<&Blob>,
    new: Option<&Blob>,
    cancellation: &tokio_util::sync::CancellationToken,
) -> Result<DiffClassification> {
    for blob in [old, new].into_iter().flatten() {
        match blob.metadata.classification {
            ContentClassification::CrabPointer => return Ok(DiffClassification::CrabPointer),
            ContentClassification::LfsPointer => return Ok(DiffClassification::LfsPointer),
            ContentClassification::OrdinaryGit => {}
        }
        for chunk in blob.bytes.chunks(CPU_CANCELLATION_INTERVAL) {
            check_cpu_cancellation(cancellation)?;
            if chunk.contains(&0) {
                return Ok(DiffClassification::Binary);
            }
        }
        check_cpu_cancellation(cancellation)?;
        if std::str::from_utf8(&blob.bytes).is_err() {
            return Ok(DiffClassification::UnsupportedEncoding);
        }
    }
    Ok(DiffClassification::Text)
}

fn limit_as_diff(path: &GitPath, error: Error) -> Result<Diff> {
    match error {
        Error::LimitExceeded { .. } => Ok(Diff {
            path: path.clone(),
            classification: DiffClassification::TooLarge,
            hunks: Vec::new(),
        }),
        error => Err(error),
    }
}

fn line_count(bytes: &[u8], cancellation: &tokio_util::sync::CancellationToken) -> Result<usize> {
    if bytes.is_empty() {
        return Ok(0);
    }
    let mut lines = 0usize;
    for chunk in bytes.chunks(CPU_CANCELLATION_INTERVAL) {
        check_cpu_cancellation(cancellation)?;
        lines = lines
            .checked_add(chunk.iter().filter(|byte| **byte == b'\n').count())
            .ok_or(Error::LimitExceeded {
                limit: "line count",
                actual: u64::MAX,
                maximum: u64::MAX,
            })?;
    }
    lines
        .checked_add(usize::from(!bytes.ends_with(b"\n")))
        .ok_or(Error::LimitExceeded {
            limit: "line count",
            actual: u64::MAX,
            maximum: u64::MAX,
        })
}

fn append_diff_lines(
    output: &mut Vec<u8>,
    prefix: u8,
    bytes: &[u8],
    cancellation: &tokio_util::sync::CancellationToken,
) -> Result<()> {
    let mut start = 0;
    for (position, byte) in bytes.iter().enumerate() {
        if position % CPU_CANCELLATION_INTERVAL == 0 {
            check_cpu_cancellation(cancellation)?;
        }
        if *byte == b'\n' {
            output.push(prefix);
            output.extend_from_slice(&bytes[start..=position]);
            start = position + 1;
        }
    }
    if start < bytes.len() {
        output.push(prefix);
        output.extend_from_slice(&bytes[start..]);
    }
    Ok(())
}

fn check_cpu_cancellation(cancellation: &tokio_util::sync::CancellationToken) -> Result<()> {
    if cancellation.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn next_depth(depth: u64) -> Result<u64> {
    depth.checked_add(1).ok_or(Error::LimitExceeded {
        limit: "traversal depth",
        actual: u64::MAX,
        maximum: u64::MAX,
    })
}

fn commit_response_bytes(commit: &Commit) -> u64 {
    let bytes = mem::size_of::<Commit>()
        .saturating_add(
            commit
                .parents
                .len()
                .saturating_mul(mem::size_of::<ObjectId>()),
        )
        .saturating_add(commit.author.name.len())
        .saturating_add(commit.author.email.len())
        .saturating_add(commit.committer.name.len())
        .saturating_add(commit.committer.email.len())
        .saturating_add(commit.encoding.as_ref().map_or(0, bytes::Bytes::len))
        .saturating_add(commit.message.len())
        .saturating_add(
            commit
                .signature_headers
                .iter()
                .map(|header| header.name.len().saturating_add(header.value.len()))
                .sum::<usize>(),
        );
    bytes as u64
}

fn compare_trees<'a>(
    base_oid: ObjectId,
    head_oid: ObjectId,
    parent: &'a GitPath,
    depth: u64,
    changes: &'a mut Vec<TreeChange>,
    operation: &'a OperationContext,
) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        operation.ensure_active()?;
        if base_oid == head_oid {
            return Ok(());
        }
        operation.charge(BudgetDimension::Depth, depth).await?;
        operation.charge(BudgetDimension::LogicalObjects, 2).await?;
        let base = operation.read_raw_tree(base_oid).await?;
        let head = operation.read_raw_tree(head_oid).await?;
        let base_order = comparison_name_order(&base, operation).await?;
        let head_order = comparison_name_order(&head, operation).await?;
        let child_depth = next_depth(depth)?;
        let mut base_position = 0;
        let mut head_position = 0;
        loop {
            operation.ensure_active()?;
            let old = comparison_entry(&base, base_order.as_deref(), base_position);
            let new = comparison_entry(&head, head_order.as_deref(), head_position);
            match (old, new) {
                (Some(old), Some(new)) if old.name == new.name => {
                    base_position += 1;
                    head_position += 1;
                    let kind = if old.kind != new.kind {
                        ChangeKind::TypeChanged
                    } else if old.kind == EntryKind::Tree {
                        if old.oid != new.oid {
                            let path = parent.join(&old.name)?;
                            compare_trees(old.oid, new.oid, &path, child_depth, changes, operation)
                                .await?;
                        }
                        continue;
                    } else if old.oid != new.oid {
                        ChangeKind::Modified
                    } else if old.mode != new.mode {
                        ChangeKind::ModeChanged
                    } else {
                        continue;
                    };
                    let old = old.materialize(parent)?;
                    let new = new.materialize(parent)?;
                    push_change(
                        changes,
                        TreeChange {
                            path: old.path.clone(),
                            kind,
                            old: Some(old),
                            new: Some(new),
                        },
                        operation,
                    )
                    .await?;
                }
                (Some(old), new) if new.is_none_or(|new| old.name < new.name) => {
                    collect_subtree(
                        old.materialize(parent)?,
                        ChangeKind::Deleted,
                        child_depth,
                        changes,
                        operation,
                    )
                    .await?;
                    base_position += 1;
                }
                (_, Some(new)) => {
                    collect_subtree(
                        new.materialize(parent)?,
                        ChangeKind::Added,
                        child_depth,
                        changes,
                        operation,
                    )
                    .await?;
                    head_position += 1;
                }
                _ => break,
            }
        }
        Ok(())
    })
}

// Git sorts directory names as if they ended in a slash. Comparisons join on
// exact names, and allocate full paths only for changed entries or subtrees.
async fn comparison_name_order(
    tree: &SharedTree,
    operation: &OperationContext,
) -> Result<Option<Vec<usize>>> {
    let cancellation = operation.cancellation().clone();
    let sort = |tree: &SharedTree, cancellation: &tokio_util::sync::CancellationToken| {
        check_cpu_cancellation(cancellation)?;
        if tree
            .windows(2)
            .all(|entries| entries[0].name <= entries[1].name)
        {
            return Ok(None);
        }
        let mut positions = Vec::new();
        positions
            .try_reserve_exact(tree.len())
            .map_err(|source| Error::Allocation {
                requested: tree.len().saturating_mul(mem::size_of::<usize>()),
                source,
            })?;
        positions.extend(0..tree.len());
        positions.sort_unstable_by(|&left, &right| tree[left].name.cmp(&tree[right].name));
        check_cpu_cancellation(cancellation)?;
        Ok(Some(positions))
    };
    if tree.len() <= 256 {
        return sort(tree, &cancellation);
    }
    let tree = Arc::clone(tree);
    operation
        .runtime()
        .run_cpu(operation.cancellation(), move || sort(&tree, &cancellation))
        .await
}

fn comparison_entry<'a>(
    tree: &'a [RawTreeEntry],
    order: Option<&[usize]>,
    position: usize,
) -> Option<&'a RawTreeEntry> {
    tree.get(match order {
        Some(order) => *order.get(position)?,
        None => position,
    })
}

fn collect_subtree<'a>(
    entry: TreeEntry,
    kind: ChangeKind,
    depth: u64,
    changes: &'a mut Vec<TreeChange>,
    operation: &'a OperationContext,
) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        operation.charge(BudgetDimension::Depth, depth).await?;
        if entry.kind != EntryKind::Tree {
            let (old, new) = match kind {
                ChangeKind::Added => (None, Some(entry.clone())),
                ChangeKind::Deleted => (Some(entry.clone()), None),
                _ => {
                    return Err(Error::InternalInvariant {
                        invariant: "subtree collection requires add or delete",
                    });
                }
            };
            return push_change(
                changes,
                TreeChange {
                    path: entry.path,
                    kind,
                    old,
                    new,
                },
                operation,
            )
            .await;
        }
        for child in operation.read_tree(entry.oid, &entry.path).await? {
            collect_subtree(child, kind, next_depth(depth)?, changes, operation).await?;
        }
        Ok(())
    })
}

async fn push_change(
    changes: &mut Vec<TreeChange>,
    change: TreeChange,
    operation: &OperationContext,
) -> Result<()> {
    operation.charge(BudgetDimension::Entries, 1).await?;
    operation
        .charge(
            BudgetDimension::ResponseBytes,
            change.path.as_bytes().len() as u64 + mem::size_of::<TreeChange>() as u64,
        )
        .await?;
    changes.try_reserve(1).map_err(|source| Error::Allocation {
        requested: mem::size_of::<TreeChange>(),
        source,
    })?;
    changes.push(change);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_cpu_helpers_preserve_lines_and_honor_cancellation() {
        let cancellation = tokio_util::sync::CancellationToken::new();
        let bytes = b"first\nsecond";
        assert_eq!(line_count(bytes, &cancellation).expect("line count"), 2);
        let mut output = Vec::new();
        append_diff_lines(&mut output, b'+', bytes, &cancellation).expect("diff lines");
        assert_eq!(output, b"+first\n+second");

        cancellation.cancel();
        assert!(matches!(
            line_count(bytes, &cancellation),
            Err(Error::Cancelled)
        ));
        assert!(matches!(
            line_ranges(bytes, usize::MAX, &cancellation),
            Err(Error::Cancelled)
        ));
    }

    #[tokio::test]
    async fn blame_diff_stops_when_cancelled() {
        let runtime = crate::RemoteGitRuntime::default();
        let cancellation = tokio_util::sync::CancellationToken::new();
        cancellation.cancel();
        let error = git_line_matches(
            &runtime,
            bytes::Bytes::from_static(b"parent\n"),
            1,
            bytes::Bytes::from_static(b"current\n"),
            1,
            cancellation,
        )
        .await
        .expect_err("cancelled blame diff");
        assert!(matches!(error, Error::Cancelled));
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn blame_diff_preserves_equal_prefix_and_suffix() {
        let runtime = crate::RemoteGitRuntime::default();
        let cancellation = tokio_util::sync::CancellationToken::new();
        let parent = bytes::Bytes::from_static(b"same\nold\ntail\n");
        let current = bytes::Bytes::from_static(b"same\nnew\ntail\n");
        let parent_lines = vec![0..5, 5..9, 9..14];
        let current_lines = vec![0..5, 5..9, 9..14];
        let ends = matching_ends(
            &parent,
            &parent_lines,
            &current,
            &current_lines,
            &cancellation,
        )
        .expect("matching ends");
        assert_eq!(ends, (1, 1));
        assert_eq!(
            git_line_matches(&runtime, parent, 3, current, 3, cancellation)
                .await
                .expect("line matches")
                .value,
            vec![(0, 0), (2, 2)]
        );
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn blame_diff_places_repeated_line_change_like_git() {
        let runtime = crate::RemoteGitRuntime::default();
        let cancellation = tokio_util::sync::CancellationToken::new();
        let matches = git_line_matches(
            &runtime,
            bytes::Bytes::from_static(b"a\na\nb\n"),
            3,
            bytes::Bytes::from_static(b"a\na\na\n"),
            3,
            cancellation,
        )
        .await
        .expect("line matches");
        assert_eq!(matches.value, vec![(0, 0), (1, 1)]);
        runtime.shutdown().await;
    }
}
