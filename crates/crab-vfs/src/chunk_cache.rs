//! Chunk-hash adapter over Crab's shared decoded-range cache.
//!
//! Directory validation, disk layout, and capacity belong to `crab-cache`.
//! An unavailable cache stores nothing and always misses; mounted reads must
//! not depend on disposable storage. Whole-pointer reads use `crab-read`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use tokio::runtime::{Handle, RuntimeFlavor};
use tracing::{debug, warn};
use xet_client::cas_types::{ChunkRange, Key};
use xet_client::chunk_cache::error::ChunkCacheError;
use xet_client::chunk_cache::{CacheRange, ChunkCache as XetChunkCacheTrait};

use crate::core::error::Result;
use crab_xet::xorb::format::MerkleHash;

/// Default chunk cache ceiling: 4 GiB.
///
/// Kept identical to the prior self-written cache so existing callers
/// behave the same when they pass `None`.
const DEFAULT_MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Optional chunk storage using the shared Xet cache contract.
pub struct ChunkCache {
    dir: PathBuf,
    max_bytes: u64,
    inner: Arc<dyn XetChunkCacheTrait>,
}

// Xet allows a miss immediately after a put. Keeping this stateless handle
// preserves the tagged xet_handle API without giving cache failure authority
// over reads or creating a replacement cache directory.
struct UnavailableCache;

#[async_trait::async_trait]
impl XetChunkCacheTrait for UnavailableCache {
    async fn get(
        &self,
        _key: &Key,
        _range: &ChunkRange,
    ) -> std::result::Result<Option<CacheRange>, ChunkCacheError> {
        Ok(None)
    }

    async fn put(
        &self,
        _key: &Key,
        _range: &ChunkRange,
        _chunk_byte_indices: &[u32],
        _data: &[u8],
    ) -> std::result::Result<(), ChunkCacheError> {
        Ok(())
    }
}

impl std::fmt::Debug for ChunkCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChunkCache")
            .field("dir", &self.dir)
            .field("max_bytes", &self.max_bytes)
            .finish_non_exhaustive()
    }
}

impl ChunkCache {
    /// Open optional chunk storage, bypassing an unsafe or unavailable cache.
    ///
    /// The `Result` signature is retained from release tags v1.0.1/v1.1.0;
    /// cache-only initialization failures now return a non-storing handle.
    pub fn open(dir: PathBuf, max_bytes: Option<u64>) -> Result<Self> {
        let max_bytes = max_bytes.unwrap_or(DEFAULT_MAX_BYTES);
        let root = dir.parent().unwrap_or(&dir).to_owned();
        let catalog = crab_cache::CacheCatalog::new(root, max_bytes);

        let inner: Arc<dyn XetChunkCacheTrait> =
            match crab_cache::XetChunkCacheHandle::open(dir.clone(), catalog) {
                Ok(handle) => {
                    debug!(dir = %dir.display(), max_bytes, "chunk cache opened");
                    handle.cache
                }
                Err(error) => {
                    warn!(
                        family = "decoded-range",
                        operation = "open",
                        path = %dir.display(),
                        recovery = "use-verified-origin",
                        %error,
                        "VFS chunk cache unavailable"
                    );
                    Arc::new(UnavailableCache)
                }
            };

        Ok(Self {
            dir,
            max_bytes,
            inner,
        })
    }

    /// Fetch a cached chunk by its blake3 hash.
    ///
    /// Returns `None` on miss, on a backend error, or when the caller is
    /// not inside a tokio runtime (no `Handle::try_current`). Errors are
    /// logged at `warn!` — callers treat any `None` as "fetch it again",
    /// matching the previous contract.
    pub fn get(&self, hash: &MerkleHash) -> Option<Bytes> {
        let key = make_key(hash);
        let range = ChunkRange::new(0, 1);

        let result = block_on_async(async { self.inner.get(&key, &range).await })?;

        match result {
            Ok(Some(cache_range)) => Some(Bytes::from(cache_range.data)),
            Ok(None) => None,
            Err(e) => {
                warn!(error = %e, "chunk cache get failed");
                None
            }
        }
    }

    /// Store a chunk in the cache, keyed by its blake3 hash.
    ///
    /// Silently drops on backend error so the caller's reconstruction
    /// path is not blocked by cache-layer problems — matches prior
    /// semantics. The `put` is async under the hood; callers are on
    /// the multi-thread runtime, so blocking briefly is acceptable.
    pub fn put(&self, hash: MerkleHash, data: Bytes) {
        let key = make_key(&hash);
        let range = ChunkRange::new(0, 1);
        // xet-core expects offsets[0] = 0 and offsets[last] = data.len().
        let Ok(len) = u32::try_from(data.len()) else {
            return;
        };
        let indices = [0, len];

        let Some(result) =
            block_on_async(async { self.inner.put(&key, &range, &indices, &data).await })
        else {
            return;
        };

        if let Err(e) = result {
            warn!(error = %e, "chunk cache put failed");
        }
    }

    /// Return `true` if the chunk is present in the cache.
    ///
    /// Implemented as a probing `get` — xet-core does not expose a
    /// cheaper metadata lookup on the trait. `contains` callers in the
    /// hydration path only use this to skip already-cached entries
    /// during prefetch, so the extra read is not hot.
    pub fn contains(&self, hash: &MerkleHash) -> bool {
        self.get(hash).is_some()
    }

    /// Cache directory path.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Configured maximum cache size in bytes.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Return the shared cache handle, which always misses if storage is unavailable.
    pub fn xet_handle(&self) -> Arc<dyn XetChunkCacheTrait> {
        Arc::clone(&self.inner)
    }
}

/// Build a crab-prefixed xet-core key for a chunk hash.
fn make_key(hash: &MerkleHash) -> Key {
    Key {
        prefix: crab_cache::xet_chunk_cache::CHUNK_HASH_PREFIX.to_owned(),
        hash: *hash,
    }
}

/// Run an async future to completion from a sync context.
///
/// Requires a multi-thread runtime; other contexts bypass this optional cache.
fn block_on_async<F, T>(fut: F) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    let Ok(handle) = Handle::try_current() else {
        return None;
    };
    if handle.runtime_flavor() != RuntimeFlavor::MultiThread {
        return None;
    }
    Some(tokio::task::block_in_place(|| handle.block_on(fut)))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
#[path = "chunk_cache_tests.rs"]
mod tests;
