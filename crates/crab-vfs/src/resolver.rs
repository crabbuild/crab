//! VFS resolver: merges the base snapshot with the overlay layer.
//!
//! The resolver is the single source of truth for path lookups in the
//! mounted filesystem. It checks the overlay first (local writes take
//! precedence), then falls back to the base snapshot. This mirrors
//! artifact-fs's `Resolver` pattern.
//!
//! The overlay is accessed through the [`OverlayLookup`] trait so the
//! resolver can compile and be tested before the real `OverlayStore`
//! (task 51) lands.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use tracing::{debug, trace};

use crate::core::error::{CrabError, Result};
use crate::hydration::HydrationService;
use crate::snapshot::{BaseNode, NodeType, SnapshotPin, SnapshotStore};

// ---------------------------------------------------------------------------
// Overlay abstraction (placeholder until task 51 lands)
// ---------------------------------------------------------------------------

/// The kind of mutation tracked by the overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    Create,
    Modify,
    Delete,
    Rename,
    Mkdir,
    Symlink,
}

/// A single entry in the overlay store.
///
/// This is the minimal shape needed by the resolver. The real
/// `OverlayStore` (task 51) will own the canonical definition and
/// implement [`OverlayLookup`].
#[derive(Debug, Clone)]
pub struct OverlayEntry {
    pub path: String,
    pub kind: OverlayKind,
    pub mode: u32,
    pub size: u64,
    pub mtime_ns: i64,
    pub node_type: NodeType,
}

impl OverlayEntry {
    /// Whether this entry represents a deletion marker.
    pub fn is_deleted(&self) -> bool {
        self.kind == OverlayKind::Delete
    }
}

/// Trait for looking up overlay entries.
///
/// The real `OverlayStore` will implement this. For now the resolver
/// accepts `Option<Arc<dyn OverlayLookup>>` so it works without an
/// overlay at all.
pub trait OverlayLookup: Send + Sync {
    /// Look up a single path in the overlay.
    fn get(&self, path: &str) -> Option<OverlayEntry>;

    /// List overlay entries whose paths are immediate children of
    /// `parent_path`, or have `parent_path` as a prefix (for deletion
    /// filtering in `readdir`).
    fn list_by_prefix(&self, parent_path: &str) -> Vec<OverlayEntry>;

    /// List sorted immediate children after `after_name`.
    fn list_children_page(
        &self,
        parent_path: &str,
        after_name: Option<&str>,
        limit: usize,
    ) -> Vec<OverlayEntry> {
        let mut entries = self
            .list_by_prefix(parent_path)
            .into_iter()
            .filter(|entry| {
                let name = immediate_child_name(parent_path, &entry.path);
                let child_path = if parent_path.is_empty() {
                    name.clone()
                } else {
                    format!("{parent_path}/{name}")
                };
                entry.path == child_path
                    && after_name.is_none_or(|after_name| name.as_str() > after_name)
            })
            .collect::<Vec<_>>();
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        entries.truncate(limit);
        entries
    }

    /// Original base snapshot path for a metadata-only overlay entry.
    fn base_path(&self, _path: &str) -> Option<String> {
        None
    }
}

// ---------------------------------------------------------------------------
// ResolvedNode
// ---------------------------------------------------------------------------

/// The result of resolving a path: either a base snapshot node or an
/// overlay entry.
#[derive(Debug, Clone)]
pub enum ResolvedNode {
    Base(BaseNode),
    Overlay(OverlayEntry),
}

impl ResolvedNode {
    /// Normalized Unix file mode.
    pub fn mode(&self) -> u32 {
        match self {
            Self::Base(n) => normalize_mode(n.mode, n.node_type),
            Self::Overlay(e) => normalize_overlay_mode(e.mode, e.node_type),
        }
    }

    /// File size in bytes.
    pub fn size(&self) -> u64 {
        match self {
            Self::Base(n) => n.size,
            Self::Overlay(e) => e.size,
        }
    }

    /// Node type (file, dir, symlink).
    pub fn node_type(&self) -> NodeType {
        match self {
            Self::Base(n) => n.node_type,
            Self::Overlay(e) => e.node_type,
        }
    }

    /// Path relative to the repository root.
    pub fn path(&self) -> &str {
        match self {
            Self::Base(n) => &n.path,
            Self::Overlay(e) => &e.path,
        }
    }

    /// Whether this node came from the overlay.
    pub fn is_overlay(&self) -> bool {
        matches!(self, Self::Overlay(_))
    }
}

// ---------------------------------------------------------------------------
// Mode normalization
// ---------------------------------------------------------------------------

/// Ensure sane permission bits on a file mode.
///
/// Git tree entries for directories have mode `0o040000` which has zero
/// permission bits after masking. Directories need at least `0o755`,
/// regular files at least `0o644`, and symlinks get `0o120000`.
pub fn normalize_mode(mode: u32, node_type: NodeType) -> u32 {
    let perms = mode & 0o777;
    match node_type {
        NodeType::Dir => {
            if perms == 0 {
                0o040_755
            } else {
                // Ensure at least read+execute for owner and group.
                let fixed = perms | 0o755;
                (mode & !0o777) | fixed
            }
        }
        NodeType::Symlink => {
            // Symlinks are always 0o120777 on most systems.
            0o120_777
        }
        NodeType::File => {
            if perms == 0 {
                0o100_644
            } else {
                // Ensure at least read for owner and group.
                let fixed = perms | 0o644;
                (mode & !0o777) | fixed
            }
        }
    }
}

fn normalize_overlay_mode(mode: u32, node_type: NodeType) -> u32 {
    let perms = mode & 0o7777;
    match node_type {
        NodeType::Dir => 0o040_000 | perms,
        NodeType::File => 0o100_000 | perms,
        NodeType::Symlink => 0o120_777,
    }
}

// ---------------------------------------------------------------------------
// Readdir entry
// ---------------------------------------------------------------------------

/// A single directory entry returned by [`FuseResolver::readdir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaddirEntry {
    pub name: String,
    pub node_type: NodeType,
}

// ---------------------------------------------------------------------------
// FuseResolver
// ---------------------------------------------------------------------------

/// Merges the base snapshot with the overlay to present a unified view
/// of the filesystem tree.
pub struct FuseResolver {
    snapshot: Arc<SnapshotStore>,
    overlay: Option<Arc<dyn OverlayLookup>>,
    current: RwLock<Arc<SnapshotView>>,
}

pub(crate) struct SnapshotView {
    pub(crate) generation: i64,
    commit_time: i64,
    pub(crate) hydration: Option<Arc<HydrationService>>,
    pub(crate) head: Option<(String, String)>,
    pub(crate) tracked_ref: Option<String>,
    _pin: SnapshotPin,
}

impl SnapshotView {
    pub(crate) fn attributes(&self, node: &ResolvedNode) -> (u32, u64, NodeType, i64) {
        let mtime = match node {
            ResolvedNode::Overlay(entry) => entry.mtime_ns / 1_000_000_000,
            ResolvedNode::Base(_) if self.commit_time != 0 => self.commit_time,
            ResolvedNode::Base(_) => self.generation,
        };
        (node.mode(), node.size(), node.node_type(), mtime)
    }
}

impl FuseResolver {
    /// Create a new resolver.
    ///
    /// `overlay` may be `None` for a read-only mount (before the overlay
    /// store is wired in). Returns an error if `generation` is unavailable.
    pub fn new(
        snapshot: Arc<SnapshotStore>,
        overlay: Option<Arc<dyn OverlayLookup>>,
        generation: i64,
        commit_time: i64,
        hydration: Option<Arc<HydrationService>>,
        tracked_ref: Option<String>,
    ) -> Result<Self> {
        let (pin, head) = snapshot.pin_generation(generation)?;
        Ok(Self {
            snapshot,
            overlay,
            current: RwLock::new(Arc::new(SnapshotView {
                generation,
                commit_time,
                hydration,
                head,
                tracked_ref,
                _pin: pin,
            })),
        })
    }

    pub(crate) fn capture_view(&self) -> Arc<SnapshotView> {
        Arc::clone(
            &self
                .current
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Current snapshot generation.
    pub fn generation(&self) -> i64 {
        self.capture_view().generation
    }

    /// Atomically install a retained snapshot and its commit timestamp.
    pub fn set_generation(
        &self,
        generation: i64,
        commit_time: i64,
        hydration: Option<Arc<HydrationService>>,
        tracked_ref: Option<String>,
    ) -> Result<()> {
        let (pin, head) = self.snapshot.pin_generation(generation)?;
        let view = Arc::new(SnapshotView {
            generation,
            commit_time,
            hydration,
            head,
            tracked_ref,
            _pin: pin,
        });
        *self
            .current
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = view;
        Ok(())
    }

    /// Return the HEAD identity installed with the current read view.
    pub fn head(&self) -> Option<(String, String)> {
        self.capture_view().head.clone()
    }

    /// HEAD commit timestamp (unix seconds) used as mtime for base files.
    pub fn commit_time(&self) -> i64 {
        self.capture_view().commit_time
    }

    /// Resolve a path to either an overlay entry or a base node.
    ///
    /// Overlay takes precedence. Overlay deletion markers produce
    /// `NotFound`.
    pub fn resolve_path(&self, path: &str) -> Result<ResolvedNode> {
        let view = self.capture_view();
        self.resolve_path_in(&view, path)
    }

    pub(crate) fn resolve_path_in(&self, view: &SnapshotView, path: &str) -> Result<ResolvedNode> {
        let path = clean_path(path);

        // 1. Check overlay first (local writes take precedence).
        if let Some(ref ov) = self.overlay
            && let Some(entry) = ov.get(&path)
        {
            if entry.is_deleted() {
                trace!(path = %path, "overlay deletion marker");
                return Err(CrabError::NotFound {
                    path: path.into_owned(),
                });
            }
            if let Some(base_path) = ov.base_path(&path) {
                let current_gen = view.generation;
                let Some(base) = self.snapshot.get_node(current_gen, &base_path)? else {
                    return Err(CrabError::NotFound {
                        path: path.into_owned(),
                    });
                };
                trace!(path = %path, base_path, "resolved from moved base");
                return Ok(ResolvedNode::Base(moved_base_node(base, &path, &entry)));
            }
            trace!(path = %path, "resolved from overlay");
            return Ok(ResolvedNode::Overlay(entry));
        }

        // 2. Fall back to base snapshot.
        let current_gen = view.generation;
        if let Some(node) = self.snapshot.get_node(current_gen, &path)? {
            trace!(path = %path, generation = current_gen, "resolved from snapshot");
            return Ok(ResolvedNode::Base(node));
        }

        Err(CrabError::NotFound {
            path: path.into_owned(),
        })
    }

    /// Get file attributes for a path.
    ///
    /// Returns `(mode, size, node_type, mtime_unix_secs)`.
    pub fn getattr(&self, path: &str) -> Result<(u32, u64, NodeType, i64)> {
        let view = self.capture_view();
        let node = self.resolve_path_in(&view, path)?;
        Ok(view.attributes(&node))
    }

    /// List directory entries, merging snapshot children with overlay
    /// mutations.
    ///
    /// Overlay deletions hide base entries. Overlay creates appear
    /// alongside base entries. Results are sorted by name.
    pub fn readdir(&self, path: &str) -> Result<Vec<ReaddirEntry>> {
        const PAGE_SIZE: usize = 512;

        let view = self.capture_view();
        let mut entries = Vec::new();
        let mut after_name = None;
        loop {
            let page = self.readdir_page_in(&view, path, after_name.as_deref(), PAGE_SIZE)?;
            let page_len = page.len();
            after_name = page.last().map(|entry| entry.name.clone());
            entries.extend(page);
            if page_len < PAGE_SIZE {
                break;
            }
        }
        debug!(path, count = entries.len(), "readdir");
        Ok(entries)
    }

    /// List one sorted directory page after `after_name`.
    pub fn readdir_page(
        &self,
        path: &str,
        after_name: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ReaddirEntry>> {
        let view = self.capture_view();
        self.readdir_page_in(&view, path, after_name, limit)
    }

    fn readdir_page_in(
        &self,
        view: &SnapshotView,
        path: &str,
        after_name: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ReaddirEntry>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let path = clean_path(path);
        let current_gen = view.generation;
        let batch_size = limit.max(64);
        let mut cursor = after_name.map(str::to_owned);
        let mut result = Vec::with_capacity(limit);

        loop {
            let base = self.snapshot.list_children_page(
                current_gen,
                &path,
                cursor.as_deref(),
                batch_size,
            )?;
            let overlay = self.overlay.as_ref().map_or_else(Vec::new, |overlay| {
                overlay.list_children_page(&path, cursor.as_deref(), batch_size)
            });
            if base.is_empty() && overlay.is_empty() {
                break;
            }

            let base_last = base.last().map(|entry| child_name_from_path(&entry.path));
            let overlay_last = overlay
                .last()
                .map(|entry| child_name_from_path(&entry.path));
            let base_exhausted = base.len() < batch_size;
            let overlay_exhausted = overlay.len() < batch_size;
            let frontier = match (base_exhausted, overlay_exhausted, base_last, overlay_last) {
                (true, true, Some(base), Some(overlay)) => base.max(overlay),
                (true, true, Some(last), None) | (true, true, None, Some(last)) => last,
                (false, true, Some(last), _) | (true, false, _, Some(last)) => last,
                (false, false, Some(base), Some(overlay)) => base.min(overlay),
                _ => break,
            };

            let mut merged = BTreeMap::new();
            for child in base {
                let name = child_name_from_path(&child.path);
                if name <= frontier && !is_macos_appledouble_name(&name) {
                    merged.insert(name, Some(child.node_type));
                }
            }
            for child in overlay {
                let name = child_name_from_path(&child.path);
                if name <= frontier && !is_macos_appledouble_name(&name) {
                    merged.insert(name, (!child.is_deleted()).then_some(child.node_type));
                }
            }
            for (name, node_type) in merged {
                if let Some(node_type) = node_type {
                    result.push(ReaddirEntry { name, node_type });
                    if result.len() == limit {
                        return Ok(result);
                    }
                }
            }

            cursor = Some(frontier);
            if base_exhausted && overlay_exhausted {
                break;
            }
        }

        Ok(result)
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Normalize a path: strip leading `/`, collapse `//`, trim trailing `/`.
/// Returns a `Cow` to avoid allocation when the path is already clean
/// (the common case on the FUSE hot path).
fn clean_path(path: &str) -> Cow<'_, str> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return Cow::Borrowed("");
    }
    // If trimming didn't change the string, return a borrow (zero alloc).
    if trimmed.len() == path.len() {
        Cow::Borrowed(path)
    } else {
        Cow::Owned(trimmed.to_owned())
    }
}

/// Extract the filename component from a full path.
fn child_name_from_path(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

/// Given a parent path and a child's full path, extract the immediate
/// child name (one level deep).
fn immediate_child_name(parent: &str, child_path: &str) -> String {
    let prefix = if parent.is_empty() {
        String::new()
    } else {
        format!("{parent}/")
    };

    let Some(rel) = child_path.strip_prefix(&prefix) else {
        return String::new();
    };

    if rel.is_empty() {
        return String::new();
    }

    // Take only the first path component.
    rel.split('/').next().unwrap_or_default().to_owned()
}

fn is_macos_appledouble_name(name: &str) -> bool {
    name.len() > 2 && name.starts_with("._")
}

fn moved_base_node(mut base: BaseNode, path: &str, entry: &OverlayEntry) -> BaseNode {
    path.clone_into(&mut base.path);
    base.mode = entry.mode;
    base.size = entry.size;
    base.node_type = entry.node_type;
    base
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    reason = "test setup and assertions fail on unexpected errors"
)]
#[path = "resolver_tests.rs"]
mod tests;
