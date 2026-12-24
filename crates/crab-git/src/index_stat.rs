//! Git stat-cache updates after verified worktree publication.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use bstr::ByteSlice;

use crate::facade::{FacadeError, Result};

/// Expected index content supplied as small bytes or an already verified ID.
pub enum ExpectedBlob {
    /// Hash a small captured blob using the index's object format.
    Bytes(Vec<u8>),
    /// Reuse a verified identity without retaining a complete large blob.
    Id(gix::hash::ObjectId),
}

/// A captured verified stat; the optional blob fences concurrent index changes.
pub struct IndexStatUpdate {
    pub path: PathBuf,
    pub stat: gix::index::entry::Stat,
    pub expected_blob: Option<ExpectedBlob>,
}

impl IndexStatUpdate {
    /// Capture a verified output before publication, retaining its original stat.
    pub fn from_file(path: PathBuf, file: &std::fs::File, blob: &[u8]) -> Result<Self> {
        Self::capture(path, file, ExpectedBlob::Bytes(blob.into()))
    }

    /// Capture output stat fenced by a verified hexadecimal Git blob identity.
    pub fn from_file_oid(path: PathBuf, file: &std::fs::File, oid: &str) -> Result<Self> {
        let oid = gix::hash::ObjectId::from_hex(oid.as_bytes())
            .map_err(|error| operation("parse verified blob identity", error))?;
        Self::capture(path, file, ExpectedBlob::Id(oid))
    }

    fn capture(path: PathBuf, file: &std::fs::File, expected_blob: ExpectedBlob) -> Result<Self> {
        let metadata = gix::index::fs::Metadata::from_file(file)
            .map_err(|error| operation("read published file metadata", error))?;
        let mut stat = gix::index::entry::Stat::from_fs(&metadata)
            .map_err(|error| operation("read published file stat", error))?;
        stat.size = git_index_size(metadata.len());
        Ok(Self {
            path,
            stat,
            expected_blob: Some(expected_blob),
        })
    }
}

/// Git's 32-bit index size field for a file of `len` bytes.
///
/// Git keeps the low 32 bits, except that a non-zero multiple of 4 GiB is
/// stored as 0x80000000 (`munge_st_size`): zero marks a racily clean entry,
/// so a truncated size makes every status re-run the file's clean filter.
/// CLI captures apply the same rule in `crab_staging::stream::VerifiedIndexStat`.
fn git_index_size(len: u64) -> u32 {
    match len as u32 {
        0 if len != 0 => 0x8000_0000,
        size => size,
    }
}

/// Refresh verified paths, preserving object IDs, modes and sibling staging.
///
/// Callers must retain the stat captured during verification, rather than
/// capturing a later external edit. Paths are worktree-relative. A changed
/// expected blob is skipped; index lock/read/write failures retain their source.
pub fn refresh(root: &Path, updates: &[IndexStatUpdate]) -> Result<usize> {
    if updates.is_empty() {
        return Ok(0);
    }
    let repo = crate::facade::open_at(root)?;
    let index_path = repo.index_path();
    let lock = gix::lock::File::acquire_to_update_resource(
        &index_path,
        gix::lock::acquire::Fail::Immediately,
        None,
    )
    .map_err(|error| operation("lock Git index stat cache", error))?;
    let mut index = repo
        .open_index()
        .map_err(|error| operation("read Git index stat cache", error))?;
    let timestamp = index.timestamp();
    let updates: HashMap<_, _> = updates
        .iter()
        .map(|update| (path_bytes(&update.path), update))
        .collect();
    let mut updated = 0;
    for (entry, path) in index.entries_mut_with_paths() {
        if entry.stage() != gix::index::entry::Stage::Unconflicted
            || !matches!(
                entry.mode,
                gix::index::entry::Mode::FILE | gix::index::entry::Mode::FILE_EXECUTABLE
            )
        {
            continue;
        }
        // Rewriting advances the index timestamp. Unverified entries that alias
        // its old timestamp must retain Git's zero-size dirty-check marker, or
        // same-size sibling edits can become falsely clean after publication.
        if entry.stat.is_racy(timestamp, Default::default()) {
            entry.stat.size = 0;
        }
        let Some(update) = updates.get(path.as_bytes()) else {
            continue;
        };
        if let Some(expected) = &update.expected_blob {
            let id = match expected {
                ExpectedBlob::Bytes(bytes) => {
                    gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, bytes)
                        .map_err(|error| operation("hash expected blob for stat refresh", error))?
                }
                ExpectedBlob::Id(id) => *id,
            };
            if entry.id != id {
                continue;
            }
        }
        entry.stat = update.stat;
        updated += 1;
    }
    if updated == 0 {
        return Ok(0);
    }
    let mut writer = std::io::BufWriter::with_capacity(64 * 1024, lock);
    index
        .write_to(&mut writer, gix::index::write::Options::default())
        .map_err(|error| operation("write Git index stat cache", error))?;
    let lock = writer
        .into_inner()
        .map_err(|error| operation("flush Git index stat cache", error.into_error()))?;
    lock.commit()
        .map_err(|error| operation("commit Git index stat cache", error))?;
    Ok(updated)
}

fn operation(
    error_context: &str,
    source: impl std::error::Error + Send + Sync + 'static,
) -> FacadeError {
    FacadeError::Operation {
        operation: error_context.into(),
        source: Box::new(source),
    }
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().into()
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().as_bytes().into()
}

#[cfg(test)]
#[path = "index_stat_tests.rs"]
mod tests;
