//! Shallow boundary computation and `.git/shallow` file management.
//!
//! Provides boundary computation over a [`CommitGraphTraversal`],
//! pack filtering by depth, and helpers for writing/removing the
//! `.git/shallow` sentinel file.

use std::path::Path;

use tokio::fs;
use tracing::{Instrument, debug};

use crate::core::error::{CrabError, Result};
use crab_metadata::commit_graph::CommitGraphTraversal;
use crab_metadata::manifests::PackList;

/// Compute the shallow boundary for a given depth and ref set.
///
/// Walks the commit graph from each ref tip, stopping
/// at depth `depth`. Commits at exactly depth N form the boundary.
///
/// Special cases:
/// - `depth == 0`: the boundary equals the ref tips themselves (no commits
///   are fetched).
/// - `depth` exceeds the graph height: the boundary is empty (full clone).
/// - Empty graph or no matching tips: the boundary is empty.
pub fn compute_shallow_boundary(
    graph: &dyn CommitGraphTraversal,
    ref_tips: &[String],
    depth: u32,
) -> Vec<String> {
    let boundary = graph.shallow_boundary(ref_tips, depth).unwrap_or_default();
    debug!(
        boundary_len = boundary.len(),
        depth,
        tips = ref_tips.len(),
        "computed shallow boundary"
    );
    boundary
}

/// Filter packs to only those containing objects within the shallow boundary.
///
/// Uses BFS from `ref_tips` through the commit graph (bounded by `boundary`)
/// to determine which commits are reachable. Packs whose `ref_tips` metadata
/// intersects the reachable set are included. An empty tip set carries no
/// filtering proof, so that pack is included to preserve the superset guarantee.
pub fn filter_packs_by_depth(
    pack_list: &PackList,
    graph: &dyn CommitGraphTraversal,
    boundary: &[String],
    ref_tips: &[String],
) -> Vec<String> {
    let Some(reachable) = graph.reachable_to_boundary(ref_tips, boundary) else {
        return pack_list
            .entries
            .iter()
            .map(|entry| entry.pack_id.clone())
            .collect();
    };

    let mut result = Vec::new();
    for entry in &pack_list.entries {
        if entry.ref_tips.is_empty()
            || entry
                .ref_tips
                .iter()
                .any(|tip| reachable.contains(tip.as_str()))
        {
            result.push(entry.pack_id.clone());
        }
    }

    if !result.is_empty() {
        debug!(
            total = pack_list.entries.len(),
            filtered = result.len(),
            reachable_commits = reachable.len(),
            "filtered packs by depth"
        );
    }

    result
}

/// Write the `.git/shallow` file with boundary commit OIDs.
///
/// Each OID is written on its own line. If the boundary is empty the file
/// is not created (an empty shallow file is meaningless to git).
///
/// Accepts any slice whose elements implement `AsRef<str>`, so it works
/// with both `String` and `Cow<str>`.
///
/// ## `gix-shallow` adoption
///
/// `gix-shallow` provides `read()` and `write()` APIs. The read API
/// decodes each non-empty line as a `gix_hash::ObjectId`; the write
/// API takes a `gix_lock::File` plus a delta list of
/// `Update::Shallow(oid)` / `Update::Unshallow(oid)` — it's structured
/// around fetch-time shallow-boundary updates rather than whole-file
/// replacement, which is crab's current shape.
///
/// Scope: at this stage this site wraps I/O in `gix_boundary!` spans
/// so flamegraphs attribute shallow-file time to the gitoxide side of
/// the adoption boundary. Full `gix_shallow::write` adoption would
/// require restructuring shallow-file production around delta
/// [`gix_shallow::Update`] values plus a `gix_lock::File`, which is
/// more code than crab currently has for the plain-text path. The
/// LOC target "shrink git/shallow.rs" is documented in the task
/// summary as "minimal add — boundary tracing only — because
/// `gix-shallow` is a parser/delta writer, not a whole-file store
/// abstraction."
pub async fn write_shallow_file(git_dir: &Path, boundary: &[impl AsRef<str>]) -> Result<()> {
    if boundary.is_empty() {
        debug!("empty boundary — skipping .git/shallow write");
        return Ok(());
    }

    let content: String = boundary
        .iter()
        .map(std::convert::AsRef::as_ref)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let shallow_path = git_dir.join("shallow");
    let write_path = shallow_path.clone();
    let temp_dir = git_dir.to_owned();
    tokio::task::spawn_blocking(move || {
        use std::io::Write as _;

        let mut temp = tempfile::NamedTempFile::new_in(temp_dir)?;
        temp.write_all(content.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(write_path).map_err(|error| error.error)?;
        Ok::<(), std::io::Error>(())
    })
    .instrument(crate::gix_boundary!("shallow", "write"))
    .await
    .map_err(|error| CrabError::Internal(format!("shallow write join error: {error}")))??;

    debug!(
        path = %shallow_path.display(),
        entries = boundary.len(),
        "wrote .git/shallow"
    );

    Ok(())
}

/// Remove the `.git/shallow` file (for `--unshallow`).
///
/// Silently succeeds if the file does not exist.
pub async fn remove_shallow_file(git_dir: &Path) -> Result<()> {
    let shallow_path = git_dir.join("shallow");
    match fs::remove_file(&shallow_path)
        .instrument(crate::gix_boundary!("shallow", "remove"))
        .await
    {
        Ok(()) => {
            debug!(path = %shallow_path.display(), "removed .git/shallow");
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            debug!(path = %shallow_path.display(), "no .git/shallow to remove");
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

/// Read the `.git/shallow` file and return boundary OIDs as lowercase
/// hex strings.
///
/// Under `--features gix-revwalk` this delegates to
/// [`gix_shallow::read`], which parses every non-empty line as a
/// `gix_hash::ObjectId`. Outside the feature, falls back to a plain
/// tokio line-reader. Returns `Ok(vec![])` for a missing file (git's
/// semantics — no shallow file means not a shallow clone).
pub async fn read_shallow_file(git_dir: &Path) -> Result<Vec<String>> {
    let shallow_path = git_dir.join("shallow");

    #[cfg(feature = "gix-revwalk")]
    {
        // `gix_shallow::read` is a sync API; hop to blocking pool
        // to keep the async caller non-blocking. The file is small
        // (tens of OIDs in practice) so the hop is negligible.
        let path = shallow_path.clone();
        let boundary = tokio::task::spawn_blocking(move || gix_shallow::read(&path))
            .instrument(crate::gix_boundary!("shallow", "read"))
            .await
            .map_err(|e| {
                crate::core::error::CrabError::Internal(format!("shallow read join error: {e}"))
            })?
            .map_err(|e| {
                crate::core::error::CrabError::Internal(format!("gix_shallow::read failed: {e}"))
            })?;

        return Ok(match boundary {
            None => Vec::new(),
            Some(nonempty) => nonempty
                .into_iter()
                .map(|oid| oid.to_hex().to_string())
                .collect(),
        });
    }

    #[cfg(not(feature = "gix-revwalk"))]
    {
        match fs::read_to_string(&shallow_path)
            .instrument(crate::gix_boundary!("shallow", "read"))
            .await
        {
            Ok(content) => Ok(content
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| l.trim().to_ascii_lowercase())
                .collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "shallow_tests.rs"]
mod tests;
