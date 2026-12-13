//! Cache-root resolution shared by Crab clients.

use std::path::PathBuf;

#[cfg(any(feature = "local-cache", feature = "xet-chunk-cache"))]
use crate::Result;

/// Return the default Crab cache root directory.
///
/// Respects `CRAB_CACHE_DIR` when set, otherwise falls back to
/// `~/.cache/crab`. Every client that touches the local cache should call this
/// instead of hard-coding the path.
#[must_use]
pub fn default_cache_root() -> PathBuf {
    if let Ok(dir) = std::env::var("CRAB_CACHE_DIR") {
        return PathBuf::from(dir);
    }
    std::env::var_os("HOME").map_or_else(
        || PathBuf::from(".cache/crab"),
        |h| PathBuf::from(h).join(".cache/crab"),
    )
}

/// Create or validate a private, non-symlinked cache directory.
#[cfg(any(feature = "local-cache", feature = "xet-chunk-cache"))]
pub fn ensure_private_cache_directory(path: &std::path::Path) -> Result<()> {
    crate::private_fs::ensure_directory(path)
}

/// Return whether an existing root is safe to consume as private cache state.
#[must_use]
#[cfg(any(feature = "local-cache", feature = "xet-chunk-cache"))]
pub fn private_cache_directory_is_safe(path: &std::path::Path) -> bool {
    crate::private_fs::directory_is_safe(path)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
#[path = "root_tests.rs"]
mod tests;
