//! Shared ref→commit→tree→blob traversal for GC and push pipeline.
//!
//! Both GC's reachable-set walk and the push pipeline's pointer enumeration
//! need to traverse from refs down to blobs. This module provides a single
//! implementation backed by `gix-odb` (for object lookup), `gix-traverse`
//! (for commit and tree walking), and `gix-object` (for blob parsing and
//! pointer detection).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use gix_hash::ObjectId;
use gix_object::{Find, FindExt, FindHeader};
use tracing::{debug, warn};

use thiserror::Error;

use crate::{LfsPointer, MAX_LFS_POINTER_SIZE, PointerKind, classify};

mod scan;
pub use scan::{PointerScan, PointerScanLimits, scan_pointers};

/// Errors returned while traversing a local Git object database.
#[derive(Debug, Error)]
pub enum WalkError {
    #[error("git objects directory not found: {path}")]
    ObjectsDirectoryNotFound { path: String },
    #[error("reachable walk crossed missing local history at {oid}")]
    BeyondShallowBoundary { oid: String },
    #[error("reachable walk exceeded {maximum} objects (observed at least {actual})")]
    LimitExceeded { actual: usize, maximum: usize },
    #[error("Git pointer scan cancelled")]
    Cancelled,
    #[error("Git pointer scan exceeded {maximum} object lookups")]
    LookupLimitExceeded { maximum: usize },
    #[error("{operation}")]
    Git {
        operation: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

/// Result type for Git object walks.
pub type Result<T> = std::result::Result<T, WalkError>;

fn commit_walk_error(tip: &str, err: gix_traverse::commit::simple::Error) -> WalkError {
    match err {
        gix_traverse::commit::simple::Error::Find(
            gix_object::find::existing_iter::Error::NotFound { .. },
        ) => {
            debug!(tip, "reachable walk crossed missing local history");
            WalkError::BeyondShallowBoundary {
                oid: tip.to_owned(),
            }
        }
        other => WalkError::Git {
            operation: "commit walk failed".to_owned(),
            source: Box::new(other),
        },
    }
}

/// A blob that parses as a crab pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointerBlob {
    /// The git object ID (SHA-1) of the blob.
    pub oid: [u8; 20],
    /// Exact byte length of the verified Git representation.
    pub git_size: u64,
    /// The Blake3 file hash from the pointer content.
    pub file_hash: [u8; 32],
    /// The original file size in bytes.
    pub size: u64,
}

/// A blob that parses as a Git LFS pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LfsPointerBlob {
    /// The git object ID (SHA-1) of the blob.
    pub oid: [u8; 20],
    /// The exact LFS identity and declared size from the blob.
    pub pointer: LfsPointer,
}

/// The set of all reachable git objects discovered by [`walk_reachable`].
#[derive(Debug, Clone)]
pub struct ReachableSet {
    /// Reachable commit OIDs.
    pub commits: HashSet<[u8; 20]>,
    /// Reachable tree OIDs.
    pub trees: HashSet<[u8; 20]>,
    /// Reachable blob OIDs (includes pointer blobs).
    pub blobs: HashSet<[u8; 20]>,
    /// Reachable annotated-tag OIDs.
    pub tags: HashSet<[u8; 20]>,
    /// Blobs that parse as crab pointers.
    pub pointers: Vec<PointerBlob>,
    /// Blobs that parse as Git LFS pointers.
    pub lfs_pointers: Vec<LfsPointerBlob>,
}

impl ReachableSet {
    fn new() -> Self {
        Self {
            commits: HashSet::new(),
            trees: HashSet::new(),
            blobs: HashSet::new(),
            tags: HashSet::new(),
            pointers: Vec::new(),
            lfs_pointers: Vec::new(),
        }
    }

    /// Return the number of distinct Git objects in this closure.
    #[must_use]
    pub fn object_count(&self) -> usize {
        self.commits
            .len()
            .saturating_add(self.trees.len())
            .saturating_add(self.blobs.len())
            .saturating_add(self.tags.len())
    }
}

/// Convert a 20-byte SHA-1 slice to a fixed-size array.
fn oid_to_bytes(oid: &gix_hash::oid) -> [u8; 20] {
    let mut buf = [0u8; 20];
    buf.copy_from_slice(oid.as_bytes());
    buf
}

/// Walk all refs and return the set of reachable object IDs, plus any
/// blobs that parse as crab pointers.
///
/// Opens the git object database at `git_dir/objects` and uses
/// `gix-traverse` for commit/tree traversal. Each blob is tested against
/// [`Pointer::parse`] to detect pointer files.
///
/// # Errors
///
/// Returns [`WalkError::ObjectsDirectoryNotFound`] if the objects directory
/// is missing, or [`WalkError::Git`] if a referenced object is corrupt.
pub fn walk_reachable(git_dir: &Path, refs: &[(String, String)]) -> Result<ReachableSet> {
    walk_reachable_with_limit(git_dir, refs, None)
}

/// Walk reachable objects with a fail-closed distinct-object bound.
pub fn walk_reachable_bounded(
    git_dir: &Path,
    refs: &[(String, String)],
    maximum: usize,
) -> Result<ReachableSet> {
    walk_reachable_with_limit(git_dir, refs, Some(maximum))
}

fn walk_reachable_with_limit(
    git_dir: &Path,
    refs: &[(String, String)],
    maximum: Option<usize>,
) -> Result<ReachableSet> {
    let objects_dir = git_dir.join("objects");
    if !objects_dir.is_dir() {
        return Err(WalkError::ObjectsDirectoryNotFound {
            path: objects_dir.display().to_string(),
        });
    }

    let odb = gix_odb::at(&objects_dir).map_err(|source| WalkError::Git {
        operation: format!("failed to open git ODB at {}", objects_dir.display()),
        source: Box::new(source),
    })?;

    walk_commits(&odb, refs, maximum, &mut HashSet::new())
}

fn walk_commits(
    odb: &(impl Find + FindHeader),
    refs: &[(String, String)],
    maximum: Option<usize>,
    inspected: &mut HashSet<[u8; 20]>,
) -> Result<ReachableSet> {
    let mut result = ReachableSet::new();

    // Parse ref SHAs into ObjectIds and use them as tips for the commit walk.
    let tips: Vec<ObjectId> = refs
        .iter()
        .filter_map(|(ref_name, sha)| {
            match ObjectId::from_hex(sha.as_bytes()) {
                Ok(oid) => Some(oid),
                Err(e) => {
                    warn!(ref_name = %ref_name, sha = %sha, error = %e, "skipping ref with invalid SHA");
                    None
                }
            }
        })
        .collect();

    if tips.is_empty() {
        debug!("no valid ref tips, returning empty reachable set");
        return Ok(result);
    }
    let error_tip = refs
        .iter()
        .find_map(|(_, sha)| (!sha.is_empty()).then_some(sha.as_str()))
        .unwrap_or("(unknown)");

    // Walk commits using gix-traverse's Simple iterator.
    let commit_walk = gix_traverse::commit::Simple::new(tips, odb);

    for info_result in commit_walk {
        let info = info_result.map_err(|e| commit_walk_error(error_tip, e))?;

        let commit_bytes = oid_to_bytes(&info.id);
        result.commits.insert(commit_bytes);
        check_reachable_limit(&result, maximum)?;

        // Get the tree OID from this commit.
        let tree_id = {
            let mut buf = Vec::new();
            let mut commit_iter =
                odb.find_commit_iter(&info.id, &mut buf)
                    .map_err(|source| WalkError::Git {
                        operation: format!("failed to read commit {}", info.id),
                        source: Box::new(source),
                    })?;
            commit_iter.tree_id().map_err(|source| WalkError::Git {
                operation: format!("failed to parse tree from commit {}", info.id),
                source: Box::new(source),
            })?
        };

        // Walk the tree breadth-first, collecting trees and blobs.
        walk_tree(odb, &tree_id, &mut result, maximum, inspected)?;
    }

    debug!(
        commits = result.commits.len(),
        trees = result.trees.len(),
        blobs = result.blobs.len(),
        crab_pointers = result.pointers.len(),
        lfs_pointers = result.lfs_pointers.len(),
        "walk complete"
    );

    Ok(result)
}

/// Walk each ref independently, preserving the object closure rooted at that
/// ref. Annotated tags are peeled only for commit traversal, but every tag in
/// the tag chain is retained in the corresponding closure.
pub fn walk_reachable_by_ref(
    git_dir: &Path,
    refs: &[(String, String)],
    peeled_refs: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, ReachableSet>> {
    walk_reachable_by_ref_with_limit(git_dir, refs, peeled_refs, None)
}

/// Walk each ref independently with a fail-closed distinct-object bound.
///
/// The bound applies to the union of all ref closures, so branches that share
/// history do not consume the same object budget repeatedly.
pub fn walk_reachable_by_ref_bounded(
    git_dir: &Path,
    refs: &[(String, String)],
    peeled_refs: &BTreeMap<String, String>,
    maximum: usize,
) -> Result<BTreeMap<String, ReachableSet>> {
    walk_reachable_by_ref_with_limit(git_dir, refs, peeled_refs, Some(maximum))
}

fn walk_reachable_by_ref_with_limit(
    git_dir: &Path,
    refs: &[(String, String)],
    peeled_refs: &BTreeMap<String, String>,
    maximum: Option<usize>,
) -> Result<BTreeMap<String, ReachableSet>> {
    let objects_dir = git_dir.join("objects");
    if !objects_dir.is_dir() {
        return Err(WalkError::ObjectsDirectoryNotFound {
            path: objects_dir.display().to_string(),
        });
    }
    let odb = gix_odb::at(&objects_dir).map_err(|source| WalkError::Git {
        operation: format!("failed to open git ODB at {}", objects_dir.display()),
        source: Box::new(source),
    })?;

    let mut closures = BTreeMap::new();
    visit_reachable_by_ref(&odb, refs, peeled_refs, maximum, |name, closure| {
        closures.insert(name.to_owned(), closure);
        Ok(())
    })?;
    Ok(closures)
}

fn visit_reachable_by_ref(
    odb: &(impl Find + FindHeader),
    refs: &[(String, String)],
    peeled_refs: &BTreeMap<String, String>,
    maximum: Option<usize>,
    mut visit: impl FnMut(&str, ReachableSet) -> Result<()>,
) -> Result<()> {
    validate_ref_roots(odb, refs)?;

    let mut seen_objects = maximum.map(|_| HashSet::new());
    for (name, oid) in refs {
        let mut closure = ReachableSet::new();
        let mut inspected = HashSet::new();
        let (root, kind) = ref_target(odb, name, oid, peeled_refs, &mut closure, maximum)?;
        match kind {
            gix_object::Kind::Commit => {
                merge_reachable(
                    &mut closure,
                    walk_commits(
                        odb,
                        &[(name.clone(), root.to_string())],
                        maximum,
                        &mut inspected,
                    )?,
                );
            }
            gix_object::Kind::Tree => walk_tree(odb, &root, &mut closure, maximum, &mut inspected)?,
            gix_object::Kind::Blob => {
                closure.blobs.insert(oid_to_bytes(&root));
                check_blob_for_pointer(odb, &root, &mut closure)?;
                check_reachable_limit(&closure, maximum)?;
            }
            gix_object::Kind::Tag => {
                return Err(WalkError::Git {
                    operation: format!("annotated tag {root} did not resolve"),
                    source: Box::new(std::io::Error::other("tag chain did not resolve")),
                });
            }
        }
        if let (Some(seen_objects), Some(maximum)) = (seen_objects.as_mut(), maximum) {
            record_reachable_objects(seen_objects, &closure);
            if seen_objects.len() > maximum {
                return Err(WalkError::LimitExceeded {
                    actual: seen_objects.len(),
                    maximum,
                });
            }
        }
        visit(name, closure)?;
    }
    Ok(())
}

fn validate_ref_roots(odb: &impl FindHeader, refs: &[(String, String)]) -> Result<()> {
    // A push client may not have tips concurrently published by another
    // writer. Prove every root is locally available before walking any large
    // closure so an incomplete ODB fails in O(refs), not O(repository size).
    for (_, oid) in refs {
        let root = ObjectId::from_hex(oid.as_bytes()).map_err(|source| WalkError::Git {
            operation: format!("invalid ref object {oid}"),
            source: Box::new(source),
        })?;
        if odb
            .try_header(&root)
            .map_err(|source| WalkError::Git {
                operation: format!("failed to read ref object {root}"),
                source,
            })?
            .is_none()
        {
            return Err(WalkError::BeyondShallowBoundary { oid: oid.clone() });
        }
    }

    Ok(())
}

fn ref_target(
    odb: &(impl Find + FindHeader),
    name: &str,
    oid: &str,
    peeled_refs: &BTreeMap<String, String>,
    closure: &mut ReachableSet,
    maximum: Option<usize>,
) -> Result<(ObjectId, gix_object::Kind)> {
    let object = ObjectId::from_hex(oid.as_bytes()).map_err(|source| WalkError::Git {
        operation: format!("invalid ref object {oid}"),
        source: Box::new(source),
    })?;
    let annotated = odb
        .try_header(&object)
        .map_err(|source| WalkError::Git {
            operation: format!("failed to read ref object {object}"),
            source,
        })?
        .is_some_and(|header| header.kind == gix_object::Kind::Tag);
    let traversal_tip = if annotated || peeled_refs.contains_key(name) {
        collect_annotated_tag_chain(odb, oid, closure, maximum)?
            .to_hex()
            .to_string()
    } else {
        oid.to_owned()
    };
    check_reachable_limit(closure, maximum)?;
    let root = ObjectId::from_hex(traversal_tip.as_bytes()).map_err(|source| WalkError::Git {
        operation: format!("invalid ref object {traversal_tip}"),
        source: Box::new(source),
    })?;
    let data = odb
        .try_header(&root)
        .map_err(|source| WalkError::Git {
            operation: format!("failed to read ref object {root}"),
            source,
        })?
        .ok_or_else(|| WalkError::BeyondShallowBoundary {
            oid: traversal_tip.clone(),
        })?;
    if data.kind == gix_object::Kind::Tag {
        return Err(WalkError::Git {
            operation: format!("annotated tag {root} did not resolve"),
            source: Box::new(std::io::Error::other("tag chain did not resolve")),
        });
    }
    Ok((root, data.kind))
}

fn walk_ref_union(
    odb: &(impl Find + FindHeader),
    refs: &[(String, String)],
    maximum: usize,
) -> Result<ReachableSet> {
    validate_ref_roots(odb, refs)?;
    let mut result = ReachableSet::new();
    let mut commits = Vec::new();
    let mut inspected = HashSet::new();
    let mut other_roots = Vec::new();
    for (name, oid) in refs {
        let (root, kind) =
            ref_target(odb, name, oid, &BTreeMap::new(), &mut result, Some(maximum))?;
        if kind == gix_object::Kind::Commit {
            commits.push((name.clone(), root.to_string()));
        } else {
            other_roots.push((root, kind));
        }
    }
    // Pointer discovery needs a union, unlike per-ref publication closures.
    // One multi-tip commit walk shares both ancestry and tree visitation;
    // tag objects have already consumed their disjoint part of the budget.
    let commit_limit = maximum.saturating_sub(result.tags.len());
    merge_reachable(
        &mut result,
        walk_commits(odb, &commits, Some(commit_limit), &mut inspected)?,
    );
    for (root, kind) in other_roots {
        if kind == gix_object::Kind::Tree {
            walk_tree(odb, &root, &mut result, Some(maximum), &mut inspected)?;
        } else if inspected.insert(oid_to_bytes(&root)) {
            result.blobs.insert(oid_to_bytes(&root));
            check_blob_for_pointer(odb, &root, &mut result)?;
            check_reachable_limit(&result, Some(maximum))?;
        }
    }
    Ok(result)
}

fn record_reachable_objects(seen: &mut HashSet<[u8; 20]>, closure: &ReachableSet) {
    seen.extend(closure.commits.iter().copied());
    seen.extend(closure.trees.iter().copied());
    seen.extend(closure.blobs.iter().copied());
    seen.extend(closure.tags.iter().copied());
}

fn merge_reachable(target: &mut ReachableSet, source: ReachableSet) {
    target.commits.extend(source.commits);
    target.trees.extend(source.trees);
    target.blobs.extend(source.blobs);
    target.tags.extend(source.tags);
    target.pointers.extend(source.pointers);
    target.lfs_pointers.extend(source.lfs_pointers);
}

fn collect_annotated_tag_chain(
    odb: &impl Find,
    start: &str,
    result: &mut ReachableSet,
    maximum: Option<usize>,
) -> Result<ObjectId> {
    let mut current = ObjectId::from_hex(start.as_bytes()).map_err(|source| WalkError::Git {
        operation: format!("invalid annotated tag object {start}"),
        source: Box::new(source),
    })?;

    for _ in 0..32 {
        let mut buf = Vec::new();
        let Some(data) = odb
            .try_find(&current, &mut buf)
            .map_err(|source| WalkError::Git {
                operation: format!("failed to read annotated tag {current}"),
                source,
            })?
        else {
            return Err(WalkError::Git {
                operation: format!("annotated tag {current} is missing"),
                source: Box::new(std::io::Error::other("missing object")),
            });
        };
        if data.kind != gix_object::Kind::Tag {
            return Ok(current);
        }
        result.tags.insert(oid_to_bytes(&current));
        check_reachable_limit(result, maximum)?;
        let tag = gix_object::TagRef::from_bytes(data.data, data.hash_kind).map_err(|source| {
            WalkError::Git {
                operation: format!("failed to parse annotated tag {current}"),
                source: Box::new(source),
            }
        })?;
        let target = tag.target();
        if tag.target_kind == gix_object::Kind::Tag {
            current = target;
            continue;
        }
        return Ok(target);
    }

    Err(WalkError::Git {
        operation: format!("annotated tag chain from {start} exceeds the limit"),
        source: Box::new(std::io::Error::other("tag recursion limit")),
    })
}

/// Walk a single tree and all its descendants, collecting tree and blob OIDs.
fn walk_tree(
    odb: &(impl Find + FindHeader),
    tree_id: &gix_hash::oid,
    result: &mut ReachableSet,
    maximum: Option<usize>,
    inspected: &mut HashSet<[u8; 20]>,
) -> Result<()> {
    let tree_bytes = oid_to_bytes(tree_id);
    if !result.trees.insert(tree_bytes) {
        // Already visited this tree — skip to avoid redundant work.
        return Ok(());
    }
    check_reachable_limit(result, maximum)?;

    let mut buf = Vec::new();
    let tree_iter = odb
        .find_tree_iter(tree_id, &mut buf)
        .map_err(|source| WalkError::Git {
            operation: format!("failed to read tree {tree_id}"),
            source: Box::new(source),
        })?;

    // Use gix-traverse breadth-first tree walk with a custom visitor.
    let mut visitor = ObjectCollector::new(result, maximum, inspected);
    let mut state = gix_traverse::tree::breadthfirst::State::default();

    let traversal = gix_traverse::tree::breadthfirst(tree_iter, &mut state, odb, &mut visitor);

    if visitor.overflowed
        && let Some(maximum) = maximum
    {
        return Err(limit_error(visitor.result, maximum));
    }

    traversal.map_err(|source| WalkError::Git {
        operation: format!("tree walk error at {tree_id}"),
        source: Box::new(source),
    })?;

    // Now read each newly discovered blob to check for pointers.
    for blob_oid in &visitor.pending_blobs {
        check_blob_for_pointer(odb, blob_oid, result)?;
    }

    Ok(())
}

/// Classify a reachable pointer blob and retain its exact Git object identity.
fn check_blob_for_pointer(
    odb: &(impl Find + FindHeader),
    blob_id: &ObjectId,
    result: &mut ReachableSet,
) -> Result<()> {
    // Ordinary file bodies need not be decoded to classify pointer candidates.
    // Missing or unreadable headers are incomplete history, never non-pointers.
    let header = odb
        .try_header(blob_id)
        .map_err(|source| WalkError::Git {
            operation: format!("failed to read blob header {blob_id}"),
            source,
        })?
        .ok_or_else(|| WalkError::BeyondShallowBoundary {
            oid: blob_id.to_string(),
        })?;
    if header.kind != gix_object::Kind::Blob {
        return Err(WalkError::Git {
            operation: format!("tree references non-blob object {blob_id} as a blob"),
            source: Box::new(std::io::Error::other("Git object kind mismatch")),
        });
    }
    if header.size >= MAX_LFS_POINTER_SIZE as u64 {
        return Ok(());
    }
    let mut buf = Vec::new();
    let data = odb
        .try_find(blob_id, &mut buf)
        .map_err(|source| WalkError::Git {
            operation: format!("failed to read pointer candidate {blob_id}"),
            source,
        })?
        .ok_or_else(|| WalkError::BeyondShallowBoundary {
            oid: blob_id.to_string(),
        })?;
    data.verify_checksum(blob_id)
        .map_err(|source| WalkError::Git {
            operation: format!("pointer candidate checksum differs from {blob_id}"),
            source: Box::new(source),
        })?;

    match classify(data.data) {
        PointerKind::Crab(pointer) => result.pointers.push(PointerBlob {
            git_size: data.data.len() as u64,
            oid: oid_to_bytes(blob_id),
            file_hash: pointer.file_hash,
            size: pointer.size,
        }),
        PointerKind::Lfs(pointer) => result.lfs_pointers.push(LfsPointerBlob {
            oid: oid_to_bytes(blob_id),
            pointer,
        }),
        PointerKind::NotAPointer => {}
    }
    Ok(())
}

/// A [`gix_traverse::tree::Visit`] implementation that collects tree and blob
/// OIDs into a [`ReachableSet`], skipping already-visited trees.
struct ObjectCollector<'a> {
    result: &'a mut ReachableSet,
    /// Blob OIDs discovered during this tree walk, to be checked for pointers
    /// after the walk completes (we can't read blobs during the walk because
    /// the visitor borrows the ODB buffer).
    pending_blobs: Vec<ObjectId>,
    inspected: &'a mut HashSet<[u8; 20]>,
    maximum: Option<usize>,
    overflowed: bool,
}

impl<'a> ObjectCollector<'a> {
    fn new(
        result: &'a mut ReachableSet,
        maximum: Option<usize>,
        inspected: &'a mut HashSet<[u8; 20]>,
    ) -> Self {
        Self {
            result,
            pending_blobs: Vec::new(),
            inspected,
            maximum,
            overflowed: false,
        }
    }

    fn exceeds_limit(&self) -> bool {
        self.maximum
            .is_some_and(|maximum| self.result.object_count() > maximum)
    }
}

impl gix_traverse::tree::Visit for ObjectCollector<'_> {
    fn pop_front_tracked_path_and_set_current(&mut self) {}

    fn pop_back_tracked_path_and_set_current(&mut self) {}

    fn push_back_tracked_path_component(&mut self, _component: &gix_object::bstr::BStr) {}

    fn push_path_component(&mut self, _component: &gix_object::bstr::BStr) {}

    fn pop_path_component(&mut self) {}

    fn visit_tree(
        &mut self,
        entry: &gix_object::tree::EntryRef<'_>,
    ) -> std::ops::ControlFlow<(), bool> {
        let bytes = oid_to_bytes(entry.oid);
        if self.result.trees.insert(bytes) {
            if self.exceeds_limit() {
                self.overflowed = true;
                return std::ops::ControlFlow::Break(());
            }
            // New tree — descend into it.
            std::ops::ControlFlow::Continue(true)
        } else {
            // Already visited — skip.
            std::ops::ControlFlow::Continue(false)
        }
    }

    fn visit_nontree(
        &mut self,
        entry: &gix_object::tree::EntryRef<'_>,
    ) -> std::ops::ControlFlow<(), bool> {
        if entry.mode.is_commit() {
            // A gitlink records a submodule commit, but that object belongs to
            // another repository and is not part of this superproject's closure.
            return std::ops::ControlFlow::Continue(false);
        }

        let bytes = oid_to_bytes(entry.oid);
        self.result.blobs.insert(bytes);
        // Visibility includes symlink targets as raw Git blobs, but symlinks
        // cannot suppress dependency proof for a later regular-file occurrence.
        if entry.mode.is_blob() && self.inspected.insert(bytes) {
            self.pending_blobs.push(entry.oid.to_owned());
        }
        if self.exceeds_limit() {
            self.overflowed = true;
            return std::ops::ControlFlow::Break(());
        }
        std::ops::ControlFlow::Continue(true)
    }
}

fn check_reachable_limit(result: &ReachableSet, maximum: Option<usize>) -> Result<()> {
    if let Some(maximum) = maximum
        && result.object_count() > maximum
    {
        return Err(limit_error(result, maximum));
    }
    Ok(())
}

fn limit_error(result: &ReachableSet, maximum: usize) -> WalkError {
    WalkError::LimitExceeded {
        actual: result.object_count(),
        maximum,
    }
}

#[cfg(test)]
mod tests;
