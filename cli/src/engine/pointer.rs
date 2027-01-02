//! Crab pointer format: parse and serialize.
//!
//! A pointer is three or four LF-terminated lines totalling ≤256 bytes:
//!
//! ```text
//! version https://crab.build/spec/v1
//! file-hash {64-hex-blake3}
//! size {decimal-bytes}
//! shard-hint {64-hex-blake3}   (optional)
//! ```

use crate::core::error::Result;
use std::io::Read;
use std::path::Path;

use crab_types::pointer::{MAX_POINTER_SIZE, Pointer};

/// Hydration state of a tracked file in the working tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HydrationState {
    /// File contains a pointer blob (unhydrated).
    Pointer,
    /// File contains full content matching the committed pointer's size.
    Hydrated,
    /// File contains full content but its size differs from the committed pointer.
    Modified,
}

/// Determine the hydration state of a working-tree file relative to its
/// committed pointer.
///
/// 1. If the file is a valid pointer on disk → [`HydrationState::Pointer`].
/// 2. If the file size matches `pointer.size` → [`HydrationState::Hydrated`].
/// 3. Otherwise → [`HydrationState::Modified`].
///
/// Propagates I/O errors from metadata / file reads.
pub fn detect_hydration_state(path: &Path, pointer: &Pointer) -> Result<HydrationState> {
    if is_working_tree_pointer(path)? {
        return Ok(HydrationState::Pointer);
    }

    let meta = std::fs::metadata(path)?;
    if meta.len() == pointer.size {
        Ok(HydrationState::Hydrated)
    } else {
        Ok(HydrationState::Modified)
    }
}

/// Check if a working-tree file is an unhydrated crab pointer.
///
/// Reads at most 257 bytes from the file. Returns `true` when the file
/// size is within the pointer budget and `Pointer::parse` succeeds on
/// the contents.
///
/// Returns `Ok(false)` for empty files or files larger than
/// [`MAX_POINTER_SIZE`]. Propagates I/O errors from open/read.
pub fn is_working_tree_pointer(path: &Path) -> Result<bool> {
    Ok(working_tree_pointer(path)?.is_some())
}

pub(crate) fn working_tree_pointer(path: &Path) -> Result<Option<Pointer>> {
    read_if_small(path, path.metadata()?.len())
}

pub(crate) fn read_if_small(path: &Path, size: u64) -> Result<Option<Pointer>> {
    if size > MAX_POINTER_SIZE as u64 {
        return Ok(None);
    }

    let mut file = std::fs::File::open(path)?;
    let mut buf = [0u8; MAX_POINTER_SIZE + 1];
    let mut used = 0;
    // A short read is not EOF. The spare byte detects an oversized body
    // even when the file grew after its initial metadata check.
    loop {
        match file.read(&mut buf[used..]) {
            Ok(0) => return Ok(Pointer::parse(&buf[..used]).ok()),
            Ok(count) => used += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
        if used > MAX_POINTER_SIZE {
            return Ok(None);
        }
    }
}

#[cfg(test)]
#[path = "pointer_tests.rs"]
mod tests;
