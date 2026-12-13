//! Dual pointer detection for LFS and Crab formats.
//!
//! Classifies a blob as an LFS pointer, a Crab pointer, or not a pointer
//! by inspecting the version line prefix. Uses a fast path that checks the
//! first 256 bytes before attempting a full parse.

use crab_types::pointer::{Pointer, is_supported_version_line};

use crate::lfs_pointer::{LfsPointer, MAX_LFS_POINTER_SIZE};

/// Version line prefixes used for fast-path detection.
const LFS_VERSION_PREFIX: &str = "version https://git-lfs.github.com/spec/v1";
const LEGACY_GIT_MEDIA_PREFIX: &str = "version http://git-media.io/v/2";
const LEGACY_HAWSER_PREFIX: &str = "version https://hawser.github.com/spec/v1";

/// Result of classifying a blob's pointer format.
#[derive(Debug, Clone)]
pub enum PointerKind {
    /// Standard Git LFS pointer (spec v1).
    Lfs(LfsPointer),
    /// Crab-native pointer.
    Crab(Pointer),
    /// Not a recognized pointer format.
    NotAPointer,
}

/// Classify a blob by inspecting the version line prefix.
///
/// Checks the first 256 bytes for a known version line before attempting a
/// full parse. Empty or oversized blobs are classified as `NotAPointer`.
#[must_use]
pub fn classify(bytes: &[u8]) -> PointerKind {
    if bytes.is_empty() || bytes.len() >= MAX_LFS_POINTER_SIZE {
        return PointerKind::NotAPointer;
    }

    let window = &bytes[..bytes.len().min(256)];
    let first_line = match window.iter().position(|&b| b == b'\n') {
        Some(pos) => &window[..pos],
        None => return PointerKind::NotAPointer,
    };

    if first_line == LFS_VERSION_PREFIX.as_bytes()
        || first_line == LEGACY_GIT_MEDIA_PREFIX.as_bytes()
        || first_line == LEGACY_HAWSER_PREFIX.as_bytes()
    {
        match LfsPointer::parse(bytes) {
            Ok(pointer) => PointerKind::Lfs(pointer),
            Err(_) => PointerKind::NotAPointer,
        }
    } else if std::str::from_utf8(first_line).is_ok_and(is_supported_version_line) {
        match Pointer::parse(bytes) {
            Ok(pointer) => PointerKind::Crab(pointer),
            Err(_) => PointerKind::NotAPointer,
        }
    } else {
        PointerKind::NotAPointer
    }
}

#[cfg(test)]
#[path = "pointer_detect_tests.rs"]
mod tests;
