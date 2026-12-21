//! Per-repo local cache with hash-verified reads and LRU eviction.
//!
//! Chunks and shards are stored under `{dir}/{hash[:2]}/{hash}` and
//! verified via `compute_data_hash` on every read. Ref-journal transactions
//! and file-backed native Git packs retain their native plain-Blake3 identity. A
//! mismatch evicts the stale entry and refetches via the caller-supplied closure.
//!
//! Xorbs also use the two-level layout, but validate their aggregate xorb
//! identity from serialized metadata instead of hashing the whole object.
//!
//! LRU eviction uses file modification time (mtime) as the access
//! timestamp — object hits touch their retained file descriptor, with
//! ref-transaction touches coalesced to avoid repeated snapshot write
//! amplification. Manifest reads and metadata-only existence/size probes do
//! not touch. Prune sorts by mtime ascending and removes the oldest entries
//! until the cache fits within its configured byte budget.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use rusqlite::{Connection, OptionalExtension, params};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tracing::{debug, warn};

use crate::catalog::PayloadRead;
use crate::error::{CacheError, Result};
use crate::key::CacheKey;
use crab_xet::hash::{compute_data_hash, xorb_hash};
#[cfg(test)]
use crab_xet::xorb::builder::FOOTER_SIZE;
use crab_xet::xorb::format::{ChunkMeta, MAX_XORB_SIZE, MerkleHash};
use crab_xet::xorb::parser::XorbParser;

mod capsule_control;
pub use capsule_control::CAPSULE_HISTORY_BYTES;
mod git_pack_file;
mod lfs_file;
mod maintenance;
mod xorb_file;
pub use lfs_file::{LfsCacheFile, LfsCacheFill};
use xorb_file::{read_xorb_file_metadata, verify_xorb_file_identity, verify_xorb_file_payload};

/// Maximum metadata-shard body retained in or read from the local cache.
pub const MAX_CACHE_SHARD_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum uncompressed chunk body retained in or read from the local cache.
pub const MAX_CACHE_CHUNK_BYTES: u64 = MAX_XORB_SIZE as u64;
/// Maximum workflow stage entry body retained in or read from the local cache.
pub const MAX_CACHE_STAGE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum metadata manifest body retained in or read from the local cache.
pub const MAX_CACHE_MANIFEST_BYTES: u64 = 256 * 1024 * 1024;
const XORB_INDEX_DIR: &str = "xorb-index";
const XORB_INDEX_DB: &str = "index.db";
const HASH_BYTES: usize = 32;
const XORB_INDEX_BUSY_TIMEOUT: Duration = Duration::from_secs(30);
const XORB_INDEX_OPEN_RETRY_DELAYS_MS: [u64; 4] = [5, 20, 50, 100];
const CACHE_FILL_LOCK_STRIPES: usize = 256;
const REF_TRANSACTION_TOUCH_INTERVAL: Duration = Duration::from_secs(60);
static CACHE_PROBE_SEQUENCE: AtomicU64 = AtomicU64::new(0);
pub const XORB_INDEX_SCHEMA_VERSION: i64 = 1;

fn new_fill_locks() -> Box<[tokio::sync::Mutex<()>]> {
    std::iter::repeat_with(|| tokio::sync::Mutex::new(()))
        .take(CACHE_FILL_LOCK_STRIPES)
        .collect()
}

/// Statistics returned by [`LocalCache::prune`].
#[derive(Debug, Clone, Default)]
pub struct PruneStats {
    /// Number of chunk files evicted.
    pub chunks_evicted: u64,
    /// Number of shard files evicted.
    pub shards_evicted: u64,
    /// Number of xorb files evicted.
    pub xorbs_evicted: u64,
    /// Number of immutable ref-journal transaction files evicted.
    pub ref_transactions_evicted: u64,
    /// Number of verified capsule control windows evicted.
    pub capsule_controls_evicted: u64,
    /// Number of native Git pack files evicted.
    pub git_packs_evicted: u64,
    /// Number of complete LFS objects evicted.
    pub lfs_objects_evicted: u64,
    /// Total bytes freed across all evictions.
    pub bytes_freed: u64,
    /// Cache objects pruned or selected for pruning.
    pub entries: Vec<PrunedCacheObject>,
}

/// Options for local cache LRU pruning.
#[derive(Debug, Clone, Copy, Default)]
pub struct PruneOptions {
    /// Return the prune plan without deleting files.
    pub dry_run: bool,
    /// Include each pruned object in [`PruneStats::entries`].
    pub record_entries: bool,
}

/// Cache object type selected by LRU pruning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PruneObjectKind {
    Chunk,
    Shard,
    Xorb,
    RefTransaction,
    CapsuleControl,
    GitPack,
    Lfs,
}

impl PruneObjectKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chunk => "chunk",
            Self::Shard => "shard",
            Self::Xorb => "xorb",
            Self::RefTransaction => "ref-transaction",
            Self::CapsuleControl => "capsule-control",
            Self::GitPack => "git-pack",
            Self::Lfs => "lfs",
        }
    }
}

/// One cache object pruned or selected for pruning.
#[derive(Debug, Clone)]
pub struct PrunedCacheObject {
    pub kind: PruneObjectKind,
    pub path: PathBuf,
    pub bytes: u64,
}

impl PruneStats {
    /// Total object count pruned or selected for pruning.
    #[must_use]
    pub fn objects_evicted(&self) -> u64 {
        self.chunks_evicted
            + self.shards_evicted
            + self.xorbs_evicted
            + self.ref_transactions_evicted
            + self.capsule_controls_evicted
            + self.git_packs_evicted
            + self.lfs_objects_evicted
    }
}

/// Report returned by [`LocalCache::verify`].
#[derive(Debug, Clone, Default)]
pub struct VerifyReport {
    /// Total objects checked.
    pub total: u64,
    /// Objects whose hash matched.
    pub valid: u64,
    /// Objects whose hash did not match (evicted).
    pub corrupt: u64,
}

/// Aggregate cache statistics.
#[derive(Debug, Clone, Default)]
pub struct CacheStats {
    /// Total bytes used by cached chunks.
    pub chunk_bytes: u64,
    /// Number of cached chunk files.
    pub chunk_count: u64,
    /// Total bytes used by cached shards.
    pub shard_bytes: u64,
    /// Number of cached shard files.
    pub shard_count: u64,
    /// Total bytes used by cached xorbs.
    pub xorb_bytes: u64,
    /// Number of cached xorb files.
    pub xorb_count: u64,
    /// Total bytes used by immutable ref-journal transactions.
    pub ref_transaction_bytes: u64,
    /// Number of cached immutable ref-journal transactions.
    pub ref_transaction_count: u64,
    /// Total bytes retained for capsule control windows.
    pub capsule_control_bytes: u64,
    /// Number of cached capsule control windows.
    pub capsule_control_count: u64,
    /// Total bytes used by native Git pack files.
    pub git_pack_bytes: u64,
    /// Number of cached native Git pack files.
    pub git_pack_count: u64,
    /// Total bytes used by complete LFS objects.
    pub lfs_bytes: u64,
    /// Number of complete LFS objects.
    pub lfs_count: u64,
    /// Total bytes used by cached workflow stage entries.
    pub stage_bytes: u64,
    /// Number of cached workflow stage entries.
    pub stage_count: u64,
    /// Number of cached manifests.
    pub manifest_count: u64,
}

/// Parsed remote xorb metadata proven against a provider object identity token.
#[derive(Debug, Clone)]
pub struct CachedRemoteXorbIndex {
    pub xorb_hash: MerkleHash,
    pub payload_digest: [u8; 32],
    pub chunks: Vec<ChunkMeta>,
}

/// Per-repo local cache with hash-verified reads and LRU eviction.
///
/// Async entry points delegate scans and file verification to cancellable
/// blocking workers. Writes publish complete private files atomically.
pub struct LocalCache {
    root: PathBuf,
    relative_root: PathBuf,
    catalog: crate::catalog::CacheCatalog,
    /// Shared byte ceiling for large data objects: chunk fragments, xorbs, Git packs, and LFS.
    chunk_max_bytes: Option<u64>,
    shard_max_bytes: Option<u64>,
    fill_locks: Box<[tokio::sync::Mutex<()>]>,
    // SQLite coordinates processes; this prevents same-cache writers from starving each other.
    xorb_index_write_lock: std::sync::Mutex<()>,
}

impl LocalCache {
    /// Create a cache rooted at `root` without a disk-retention cap.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        let catalog = crate::catalog::CacheCatalog::new(root, None);
        Self::at(catalog, PathBuf::new(), None)
    }

    /// Create a cache with explicit byte budgets.
    ///
    /// `chunk_max` is the shared ceiling for chunks, xorbs, Git packs, and LFS; `None` is unlimited.
    #[must_use]
    pub fn with_limits(
        root: PathBuf,
        chunk_max: impl Into<Option<u64>>,
        shard_max: Option<u64>,
    ) -> Self {
        let chunk_max = chunk_max.into();
        let catalog = crate::catalog::CacheCatalog::new(root, chunk_max);
        Self::at(catalog, PathBuf::new(), shard_max)
    }

    /// Bind an identity namespace to an existing catalog and retention authority.
    ///
    /// The namespace must be a lowercase 64-character hash. Payloads remain
    /// separate while reservations, leases and maintenance share the catalog.
    pub fn namespaced(catalog: crate::catalog::CacheCatalog, namespace: &str) -> Result<Self> {
        if !crate::clean::hex(namespace, 64) {
            return Err(CacheError::UnsafeRoot {
                path: catalog.root().display().to_string(),
                reason: "cache namespace must be a lowercase 64-character hash".into(),
            });
        }
        let relative_root = PathBuf::from("namespaces").join(namespace);
        Ok(Self::at(catalog, relative_root, None))
    }

    /// Isolate an authorized view while retaining the current catalog and limits.
    #[must_use]
    pub fn for_authorized_reads(&self, namespace: &[u8; 32]) -> Self {
        let mut hash = blake3::Hasher::new_derive_key("crab cache source v1");
        hash.update(namespace);
        hash.update(self.relative_root.as_os_str().as_encoded_bytes());
        let root = PathBuf::from("namespaces").join(hash.finalize().to_hex().as_str());
        Self::at(self.catalog.clone(), root, self.shard_max_bytes)
    }

    fn at(
        catalog: crate::catalog::CacheCatalog,
        relative_root: PathBuf,
        shard_max_bytes: Option<u64>,
    ) -> Self {
        let mut root = catalog.root().to_owned();
        if !relative_root.as_os_str().is_empty() {
            root.push(&relative_root);
        }
        Self {
            root,
            relative_root,
            chunk_max_bytes: catalog.max_bytes(),
            shard_max_bytes,
            catalog,
            fill_locks: new_fill_locks(),
            xorb_index_write_lock: std::sync::Mutex::new(()),
        }
    }

    /// Shared catalog governing this payload view.
    #[must_use]
    pub fn catalog(&self) -> &crate::catalog::CacheCatalog {
        &self.catalog
    }

    /// Root directory of this cache.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Caller admission ceiling, further constrained by the catalog's root policy.
    #[must_use]
    pub fn max_bytes(&self) -> Option<u64> {
        self.catalog.max_bytes()
    }

    /// Prepare the private root, catalog, and payload publication boundary.
    ///
    /// Services should call this during startup when local-cache persistence is a required
    /// deployment contract. Catalog initialization completes before the write probe so
    /// read-only service health cannot race the first cache fill. The probe uses the same
    /// pinned, descriptor-relative filesystem operations as cache payloads and leaves no
    /// payload entry behind on success.
    pub fn prepare(&self) -> Result<()> {
        crate::ensure_private_cache_directory(self.catalog.root())?;
        let root = crate::private_fs::PinnedRoot::create(self.catalog.root())?;
        // Establish the catalog before service metrics can race the first cache fill.
        // Read-only health probes must keep treating incomplete schemas as failures.
        self.catalog.prepare_at(&root)?;
        let sequence = CACHE_PROBE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let relative = self
            .relative_root
            .join(format!(".write-probe-{}-{sequence}", std::process::id()));
        let pending = root.pending_file(&relative)?;
        pending.write_body_sync(&[])?;
        pending.commit_sync()?;
        root.remove_file(&relative)?;
        Ok(())
    }

    /// Read advisory clean-filter bloom bytes without creating a missing cache.
    ///
    /// The caller validates the bloom encoding and treats cache errors as misses.
    pub fn read_clean_bloom(&self) -> Result<Option<Vec<u8>>> {
        let path = self.root.join("hints/clean-bloom.bin");
        match crate::private_fs::read_bounded_sync(&self.root, &path, 1024 * 1024) {
            Ok(data) => Ok(Some(data)),
            Err(CacheError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Publish advisory clean-filter bloom bytes through private, budgeted storage.
    ///
    /// Concurrent sessions may replace this hint; a hit still needs remote proof.
    pub fn put_clean_bloom(&self, data: &[u8]) -> Result<()> {
        let path = self.root.join("hints/clean-bloom.bin");
        if data.len() > 1024 * 1024 {
            return Err(CacheError::CorruptObject {
                path: path.display().to_string(),
                reason: "clean bloom exceeds the 1 MiB safety limit".to_owned(),
            });
        }
        self.catalog.write_sync(&path, "bloom", data)
    }

    /// Get a cached object, or fetch and cache it.
    ///
    /// Hash-verifies on read; evicts and refetches on mismatch.
    /// For manifests, `ETag` freshness is checked instead of content hash.
    ///
    /// # Errors
    ///
    /// Returns the fetch closure's error or a size/integrity validation error.
    /// Cache storage failures are logged without discarding verified fetch data.
    pub async fn get_or_fetch<F, Fut>(&self, key: &CacheKey, fetch: F) -> Result<Bytes>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<Bytes>>,
    {
        self.get_or_fetch_with(key, fetch).await
    }

    /// Get a cached object, allowing the fetch closure to use an outer error.
    ///
    /// This keeps cache ownership in `crab-cache` while allowing upper crates
    /// to compose origin fetches that return their own domain errors.
    pub async fn get_or_fetch_with<F, Fut, E>(
        &self,
        key: &CacheKey,
        fetch: F,
    ) -> std::result::Result<Bytes, E>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = std::result::Result<Bytes, E>>,
        E: From<CacheError>,
    {
        self.get_or_fetch_with_limit(key, None, fetch).await
    }

    /// Get a cached object while bounding every cache and fetch body read.
    pub async fn get_or_fetch_bounded_with<F, Fut, E>(
        &self,
        key: &CacheKey,
        max_bytes: u64,
        fetch: F,
    ) -> std::result::Result<Bytes, E>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = std::result::Result<Bytes, E>>,
        E: From<CacheError>,
    {
        self.get_or_fetch_with_limit(key, Some(max_bytes), fetch)
            .await
    }

    async fn get_or_fetch_with_limit<F, Fut, E>(
        &self,
        key: &CacheKey,
        max_bytes: Option<u64>,
        fetch: F,
    ) -> std::result::Result<Bytes, E>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = std::result::Result<Bytes, E>>,
        E: From<CacheError>,
    {
        let max_bytes = effective_read_limit(key, max_bytes);
        if let Some(data) = self.try_read_key_limited(key, max_bytes).await {
            return Ok(data);
        }

        let fill_path = self.hash_path(key);
        let _fill_guard = self.fill_lock(&fill_path).lock().await;
        if let Some(data) = self.try_read_key_limited(key, max_bytes).await {
            return Ok(data);
        }

        let data = fetch().await?;
        enforce_size_limit(key, &data, max_bytes).map_err(E::from)?;
        Self::validate_bytes(key, &data).map_err(E::from)?;
        // Validation above owns fetch integrity. Everything below is optional
        // cache storage; its failure must not discard or retry a valid fetch.
        if let Err(error) = self.write_validated(key, &data).await {
            warn!(
                family = cache_family_for_path(&self.root, &fill_path),
                operation = "store-fetched",
                path = %fill_path.display(),
                recovery = "return-verified-bytes",
                %error,
                "local cache write failed"
            );
        }
        Ok(data)
    }

    /// Cache a committed remote xorb after verifying its identity and serialized digest.
    ///
    /// Read-through consumers verify the requested decoded chunks separately;
    /// this path does not decompress unrelated chunks merely to install the file.
    pub async fn put_read_xorb(&self, hash: &MerkleHash, data: Bytes) -> Result<()> {
        let key = CacheKey::Xorb(*hash);
        let path = self.hash_path(&key);
        enforce_size_limit(&key, &data, Some(MAX_XORB_SIZE as u64))?;
        verify_xorb_serialized_payload(&data, hash)?;
        self.atomic_write(&path, &data).await
    }

    /// Read an existing complete xorb without creating a cache entry on miss.
    ///
    /// Metadata identity is checked here; callers decoding ranges remain
    /// responsible for verifying the selected chunk payloads.
    ///
    /// # Errors
    ///
    /// Returns an I/O or corruption error when an existing entry cannot be
    /// read as the requested content-addressed xorb. Repair targets only the
    /// failed read's file; busy entries and later replacements are retained.
    pub async fn get_read_xorb_if_present(&self, hash: &MerkleHash) -> Result<Option<Bytes>> {
        let key = CacheKey::Xorb(*hash);
        let path = self.hash_path(&key);
        let Some((data, entry)) =
            read_file_bounded_result(self.catalog.root(), &path, MAX_XORB_SIZE as u64, |data| {
                verify_xorb_identity(data, hash)
            })
            .await?
        else {
            return Ok(None);
        };
        entry.touch().await;
        Ok(Some(data))
    }

    async fn try_read_key_limited(&self, key: &CacheKey, max_bytes: Option<u64>) -> Option<Bytes> {
        if !crate::root::private_cache_directory_is_safe(&self.root) {
            warn!(
                family = cache_family_for_path(&self.root, &self.hash_path(key)),
                operation = "validate-root",
                path = %self.root.display(),
                recovery = "disable-cache-and-use-origin",
                "unsafe local cache root"
            );
            return None;
        }
        match key {
            CacheKey::Chunk(hash) | CacheKey::Shard(hash) => {
                self.try_read_verified_limited(&self.hash_path(key), hash, max_bytes)
                    .await
            }
            CacheKey::RefTransaction(hash) => {
                self.try_read_ref_transaction_limited(&self.hash_path(key), hash, max_bytes)
                    .await
            }
            CacheKey::Xorb(hash) => {
                self.try_read_xorb_bytes_limited(&self.hash_path(key), hash, max_bytes)
                    .await
            }
            CacheKey::Stage(_) => {
                let path = self.hash_path(key);
                let limit = max_bytes.unwrap_or(MAX_CACHE_STAGE_BYTES);
                let (data, entry) =
                    read_file_bounded_result(self.catalog.root(), &path, limit, |_| Ok(()))
                        .await
                        .ok()??;
                entry.touch().await;
                Some(data)
            }
            CacheKey::Manifest { name, etag } => {
                let want_etag = etag.as_deref()?;
                let cached_etag =
                    read_string_if_exists(&self.root, &self.manifest_etag_path(name)).await?;
                if cached_etag.trim() != want_etag {
                    return None;
                }
                let path = self.manifest_data_path(name);
                // A body-read failure cannot authorize deleting a later ETag
                // publication. Missing bodies are misses regardless of ETag.
                let limit = max_bytes.unwrap_or(MAX_CACHE_MANIFEST_BYTES);
                let (data, _entry) =
                    read_file_bounded_result(self.catalog.root(), &path, limit, |_| Ok(()))
                        .await
                        .ok()??;
                debug!(manifest = %name, "manifest cache hit (ETag match)");
                Some(data)
            }
        }
    }

    fn fill_lock(&self, path: &Path) -> &tokio::sync::Mutex<()> {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        path.hash(&mut hasher);
        let stripe_count = u64::try_from(self.fill_locks.len()).unwrap_or(1);
        let index = usize::try_from(hasher.finish() % stripe_count).unwrap_or(0);
        &self.fill_locks[index]
    }

    /// Put an object into the cache directly.
    ///
    /// # Errors
    ///
    /// Returns [`CacheError::Io`] on write failure.
    pub async fn put(&self, key: &CacheKey, data: &[u8]) -> Result<()> {
        Self::validate(key, data)?;
        self.write_validated(key, data).await
    }

    /// Put an object into the cache without copying an existing [`Bytes`] body.
    ///
    /// # Errors
    ///
    /// Returns a hash/corruption error when `data` does not match `key`, or
    /// [`CacheError::Io`] on write failure.
    pub async fn put_bytes(&self, key: &CacheKey, data: Bytes) -> Result<()> {
        Self::validate_bytes(key, &data)?;
        self.write_validated(key, &data).await
    }

    async fn write_validated(&self, key: &CacheKey, data: &[u8]) -> Result<()> {
        let path = self.hash_path(key);
        self.atomic_write(&path, data).await?;
        if let CacheKey::Manifest {
            name,
            etag: Some(tag),
        } = key
        {
            self.atomic_write(&self.manifest_etag_path(name), tag.as_bytes())
                .await?;
        }
        Ok(())
    }

    /// Put an existing xorb file into the cache without loading it whole.
    ///
    /// The copied tempfile is payload-verified before it becomes visible,
    /// so readers never observe partially-copied or corrupt cache entries.
    pub async fn put_xorb_file(
        &self,
        hash: &MerkleHash,
        source: &Path,
        expected_len: u64,
    ) -> Result<()> {
        if self
            .catalog
            .max_bytes()
            .is_some_and(|max| expected_len > max)
        {
            return Ok(());
        }

        let path = self.hash_path(&CacheKey::Xorb(*hash));
        let Some(reservation) = self.catalog.reserve(&path, expected_len).await? else {
            return Ok(());
        };
        let temporary = reservation.pending_file().await?;
        let mut file = temporary.file()?;
        copy_xorb_temp_file_with_blake3(source, &mut file, expected_len).await?;
        verify_xorb_file_payload(file, &path, expected_len, hash).await?;
        let reservation = temporary.commit().await?;
        self.record_completed_file("xorb", &path, hash.hex(), expected_len, reservation)
            .await;
        Ok(())
    }

    /// Put an already verified xorb file into the cache without reparsing every chunk.
    ///
    /// `expected_blake3` must come from bytes that were already payload-verified
    /// against `hash`. This method still copies into an unpublished temp file,
    /// checks the copied bytes against that digest, and verifies xorb metadata
    /// identity before publishing the cache entry.
    pub async fn put_preverified_xorb_file(
        &self,
        hash: &MerkleHash,
        source: &Path,
        expected_len: u64,
        expected_blake3: [u8; 32],
    ) -> Result<()> {
        if self
            .catalog
            .max_bytes()
            .is_some_and(|max| expected_len > max)
        {
            return Ok(());
        }

        let path = self.hash_path(&CacheKey::Xorb(*hash));
        let Some(reservation) = self.catalog.reserve(&path, expected_len).await? else {
            return Ok(());
        };
        let temporary = reservation.pending_file().await?;
        let mut file = temporary.file()?;
        let actual_blake3 =
            copy_xorb_temp_file_with_blake3(source, &mut file, expected_len).await?;
        if actual_blake3 != expected_blake3 {
            return Err(CacheError::CorruptObject {
                path: source.display().to_string(),
                reason: "copied xorb payload digest did not match preverified digest".to_owned(),
            });
        }
        drop(verify_xorb_file_identity(file, &path, expected_len, hash).await?);
        let reservation = temporary.commit().await?;
        self.record_completed_file("xorb", &path, hash.hex(), expected_len, reservation)
            .await;
        Ok(())
    }

    /// Seed cache bytes without integrity checks for disk-corruption tests.
    #[doc(hidden)]
    pub async fn put_unchecked_for_test(&self, key: &CacheKey, data: &[u8]) -> Result<()> {
        let path = match key {
            CacheKey::Chunk(_)
            | CacheKey::Shard(_)
            | CacheKey::Xorb(_)
            | CacheKey::RefTransaction(_)
            | CacheKey::Stage(_) => self.hash_path(key),
            CacheKey::Manifest { name, .. } => self.manifest_data_path(name),
        };
        self.atomic_write(&path, data).await
    }

    /// Verify that `data` is valid for `key` without writing it.
    ///
    /// Manifest and stage entries are keyed by logical identities rather
    /// than body hashes, so this is a no-op for them.
    pub fn validate(key: &CacheKey, data: &[u8]) -> Result<()> {
        enforce_key_size(key, data.len() as u64)?;
        match key {
            CacheKey::Chunk(hash) | CacheKey::Shard(hash) => verify_data_hash(data, hash),
            CacheKey::RefTransaction(hash) => verify_blake3_hash(data, hash),
            CacheKey::Xorb(hash) => verify_xorb_payload(&Bytes::copy_from_slice(data), hash),
            CacheKey::Stage(_) | CacheKey::Manifest { .. } => Ok(()),
        }
    }

    /// Verify that `data` is valid for `key` without copying an existing body.
    pub fn validate_bytes(key: &CacheKey, data: &Bytes) -> Result<()> {
        enforce_key_size(key, data.len() as u64)?;
        match key {
            CacheKey::Chunk(hash) | CacheKey::Shard(hash) => verify_data_hash(data, hash),
            CacheKey::RefTransaction(hash) => verify_blake3_hash(data, hash),
            CacheKey::Xorb(hash) => verify_xorb_payload(data, hash),
            CacheKey::Stage(_) | CacheKey::Manifest { .. } => Ok(()),
        }
    }

    /// Check if a key exists in cache (does not verify hash).
    pub async fn contains(&self, key: &CacheKey) -> bool {
        let path = match key {
            CacheKey::Chunk(_)
            | CacheKey::Shard(_)
            | CacheKey::Xorb(_)
            | CacheKey::RefTransaction(_)
            | CacheKey::Stage(_) => self.hash_path(key),
            CacheKey::Manifest { name, .. } => self.manifest_data_path(name),
        };
        private_cache_file_metadata(&self.root, &path)
            .await
            .ok()
            .flatten()
            .is_some()
    }

    /// Return the size of an existing cache entry without reading its body.
    pub async fn cached_size(&self, key: &CacheKey) -> Result<Option<u64>> {
        let path = match key {
            CacheKey::Chunk(_)
            | CacheKey::Shard(_)
            | CacheKey::Xorb(_)
            | CacheKey::RefTransaction(_)
            | CacheKey::Stage(_) => self.hash_path(key),
            CacheKey::Manifest { name, .. } => self.manifest_data_path(name),
        };
        Ok(private_cache_file_metadata(&self.root, &path)
            .await?
            .map(|metadata| metadata.len()))
    }

    /// Check whether a cache entry exists and matches its key.
    ///
    /// For xorbs this verifies every compressed chunk payload, so callers
    /// should reserve it for paths where avoiding a stale cache entry matters
    /// more than the extra local read.
    pub async fn contains_verified(&self, key: &CacheKey) -> bool {
        match key {
            CacheKey::Chunk(hash) => self
                .try_read_verified_limited(&self.hash_path(key), hash, Some(MAX_CACHE_CHUNK_BYTES))
                .await
                .is_some(),
            CacheKey::Shard(hash) => self
                .try_read_verified_limited(&self.hash_path(key), hash, Some(MAX_CACHE_SHARD_BYTES))
                .await
                .is_some(),
            CacheKey::Xorb(hash) => {
                let path = self.hash_path(key);
                self.try_verify_xorb_payload_file(&path, hash).await
            }
            CacheKey::RefTransaction(hash) => self
                .try_read_ref_transaction_limited(&self.hash_path(key), hash, None)
                .await
                .is_some(),
            CacheKey::Stage(_) | CacheKey::Manifest { .. } => self.contains(key).await,
        }
    }

    /// Check whether a previous origin payload proof still matches object metadata.
    ///
    /// The proof is usable only when the provider gives an immutable object
    /// identity token (`ETag` or version). Size must match as well, and any
    /// token recorded with the proof must still match the current HEAD.
    pub fn remote_xorb_proof_matches(
        &self,
        hash: &MerkleHash,
        payload_digest: &[u8; 32],
        xorb_bytes: u64,
        e_tag: Option<&str>,
        version: Option<&str>,
    ) -> Result<bool> {
        remote_xorb_proof_matches(
            &self.xorb_index_path(),
            hash,
            payload_digest,
            xorb_bytes,
            e_tag,
            version,
        )
    }

    /// Record a successful origin payload proof for a whole xorb.
    ///
    /// Returns `false` when the provider did not return an object identity
    /// token, because a size-only proof is not strong enough to reuse.
    pub fn record_remote_xorb_proof(
        &self,
        hash: &MerkleHash,
        payload_digest: &[u8; 32],
        xorb_bytes: u64,
        e_tag: Option<&str>,
        version: Option<&str>,
    ) -> Result<bool> {
        let _write = self.xorb_index_write();
        record_remote_xorb_proof(
            &self.xorb_index_path(),
            hash,
            payload_digest,
            xorb_bytes,
            e_tag,
            version,
        )
    }

    /// Return parsed remote xorb metadata when the object identity still matches.
    ///
    /// This is an optimization only. A miss means callers should read and parse
    /// the remote xorb metadata through the authoritative object store.
    pub fn cached_remote_xorb_index(
        &self,
        hash: &MerkleHash,
        xorb_bytes: u64,
        e_tag: Option<&str>,
        version: Option<&str>,
    ) -> Result<Option<CachedRemoteXorbIndex>> {
        cached_remote_xorb_index(&self.xorb_index_path(), hash, xorb_bytes, e_tag, version)
    }

    /// Record parsed remote xorb metadata under a strong object identity token.
    ///
    /// Returns `false` when the provider did not return an ETag or version.
    pub fn record_remote_xorb_index(
        &self,
        hash: &MerkleHash,
        payload_digest: &[u8; 32],
        xorb_bytes: u64,
        e_tag: Option<&str>,
        version: Option<&str>,
        chunks: &[ChunkMeta],
    ) -> Result<bool> {
        let _write = self.xorb_index_write();
        record_remote_xorb_index(
            &self.xorb_index_path(),
            hash,
            payload_digest,
            xorb_bytes,
            e_tag,
            version,
            chunks,
        )
    }

    fn xorb_index_write(&self) -> std::sync::MutexGuard<'_, ()> {
        self.xorb_index_write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Evict a cache entry if present.
    ///
    /// Missing entries are treated as success so verifier callsites can
    /// invalidate stale data without racing other cleanup paths.
    ///
    /// # Errors
    ///
    /// Returns [`CacheError::Io`] when the entry exists but cannot be removed.
    pub async fn evict(&self, key: &CacheKey) -> Result<()> {
        let path = match key {
            CacheKey::Chunk(_)
            | CacheKey::Shard(_)
            | CacheKey::Xorb(_)
            | CacheKey::RefTransaction(_)
            | CacheKey::Stage(_) => self.hash_path(key),
            CacheKey::Manifest { name, .. } => self.manifest_data_path(name),
        };
        crate::catalog::remove_file(self.catalog.root(), &path).await?;
        Ok(())
    }

    /// Return a byte range from a cached xorb without reading the whole file.
    ///
    /// Returns `None` on miss, invalid range, or local I/O error. Callers
    /// treat this as a cache miss and fall back to the remote object store.
    pub async fn get_xorb_range_if_present(
        &self,
        hash: &MerkleHash,
        range: std::ops::Range<u64>,
    ) -> Option<Bytes> {
        self.get_xorb_range_with_size_if_present(hash, |_| Some(range))
            .await
            .map(|(data, _)| data)
    }

    /// Resolve and read a byte range using the opened cached xorb's size.
    ///
    /// The resolver supplies policy (for example, suffix or EOF clamping).
    /// Size resolution, identity verification, and payload reads use one file
    /// handle, so concurrent replacement cannot mix their object versions.
    ///
    /// Returns `None` on miss, invalid range, or local I/O error. Callers
    /// treat this as a cache miss and fall back to the remote object store.
    pub async fn get_xorb_range_with_size_if_present(
        &self,
        hash: &MerkleHash,
        resolve_range: impl FnOnce(u64) -> Option<std::ops::Range<u64>> + Send,
    ) -> Option<(Bytes, u64)> {
        let path = self.hash_path(&CacheKey::Xorb(*hash));
        let (entry, file) = PayloadRead::open(self.catalog.root(), &path).await.ok()?;
        let result: Result<_> = async {
            let bytes = file.metadata().await?.len();
            if bytes > MAX_XORB_SIZE as u64 {
                return Ok(None);
            }
            let Some(range) = resolve_range(bytes) else {
                return Ok(None);
            };
            // Request bounds do not prove the cached object is corrupt.
            if range.start > range.end || range.end > bytes {
                return Ok(None);
            }
            let Ok(len) = usize::try_from(range.end - range.start) else {
                return Ok(None);
            };
            let mut file = verify_xorb_file_identity(file, &path, bytes, hash).await?;
            file.seek(std::io::SeekFrom::Start(range.start)).await?;
            let mut buf = vec![0u8; len];
            file.read_exact(&mut buf).await?;
            Ok(Some((Bytes::from(buf), bytes)))
        }
        .await;
        let (data, entry) = entry.finish(result).await.ok()?;
        let data = data?;
        entry.touch().await;
        Some(data)
    }

    /// Return verified chunk metadata and payload length for a cached xorb.
    ///
    /// Invalid entries return errors and repair targets the failed read's file,
    /// retaining busy entries and later replacements.
    ///
    /// # Errors
    ///
    /// Returns an I/O or corruption error when an existing cache entry cannot
    /// provide valid metadata for the requested content address.
    pub async fn get_xorb_metadata_if_present(
        &self,
        hash: &MerkleHash,
    ) -> Result<Option<(Vec<ChunkMeta>, u64)>> {
        let path = self.hash_path(&CacheKey::Xorb(*hash));
        let (entry, file) = match PayloadRead::open(self.catalog.root(), &path).await {
            Ok(opened) => opened,
            Err(CacheError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let result = async {
            let bytes = file.metadata().await?.len();
            let (chunks, actual) = read_xorb_file_metadata(file, &path, bytes).await?;
            if actual != *hash {
                return Err(CacheError::HashMismatch {
                    requested: hash.hex(),
                    actual: actual.hex(),
                });
            }
            let payload_len = chunks.last().map_or(0, |chunk| {
                u64::from(chunk.offset) + u64::from(chunk.compressed_len)
            });
            Ok((chunks, payload_len))
        }
        .await;
        let (metadata, entry) = entry.finish(result).await?;
        entry.touch().await;
        Ok(Some(metadata))
    }

    // --- private helpers ---

    fn xorb_index_path(&self) -> PathBuf {
        self.root.join(XORB_INDEX_DIR).join(XORB_INDEX_DB)
    }

    /// Resolve the on-disk path for a hash-keyed entry.
    fn hash_path(&self, key: &CacheKey) -> PathBuf {
        match key {
            CacheKey::Chunk(h) => self.merkle_path("chunks", h),
            CacheKey::Shard(h) => self.merkle_path("shards", h),
            CacheKey::Xorb(h) => self.merkle_path("xorbs", h),
            CacheKey::RefTransaction(h) => {
                let hex = h.to_hex();
                self.root
                    .join("ref-transactions")
                    .join(&hex[..2])
                    .join(hex.as_str())
            }
            CacheKey::Stage(h) => {
                let hex = h.as_hex();
                self.root.join("stages").join(&hex[..2]).join(&hex)
            }
            CacheKey::Manifest { name, .. } => self.manifest_data_path(name),
        }
    }

    fn merkle_path(&self, dir: &str, hash: &MerkleHash) -> PathBuf {
        let hex = hash.hex();
        self.root.join(dir).join(&hex[..2]).join(&hex)
    }

    fn manifest_data_path(&self, name: &str) -> PathBuf {
        self.root.join("manifests").join(format!("{name}.json"))
    }

    fn manifest_etag_path(&self, name: &str) -> PathBuf {
        self.root.join("manifests").join(format!("{name}.etag"))
    }

    /// Read the cached ETag for a manifest, if any.
    pub async fn cached_manifest_etag(&self, name: &str) -> Option<String> {
        read_string_if_exists(&self.root, &self.manifest_etag_path(name)).await
    }

    async fn try_read_verified_limited(
        &self,
        path: &Path,
        expected: &MerkleHash,
        max_bytes: Option<u64>,
    ) -> Option<Bytes> {
        let max_bytes = max_bytes?;
        let (data, entry) =
            read_file_bounded_result(self.catalog.root(), path, max_bytes, |data| {
                verify_data_hash(data, expected)
            })
            .await
            .ok()??;
        entry.touch().await;
        Some(data)
    }

    async fn try_read_ref_transaction_limited(
        &self,
        path: &Path,
        expected: &blake3::Hash,
        max_bytes: Option<u64>,
    ) -> Option<Bytes> {
        let limit = max_bytes.unwrap_or(u64::MAX);
        let (data, entry) = read_file_bounded_result(self.catalog.root(), path, limit, |data| {
            verify_blake3_hash(data, expected)
        })
        .await
        .ok()??;
        entry.touch_if_stale(REF_TRANSACTION_TOUCH_INTERVAL).await;
        Some(data)
    }

    async fn try_read_xorb_bytes_limited(
        &self,
        path: &Path,
        expected: &MerkleHash,
        max_bytes: Option<u64>,
    ) -> Option<Bytes> {
        let max_bytes = max_bytes
            .unwrap_or(MAX_XORB_SIZE as u64)
            .min(MAX_XORB_SIZE as u64);
        let (data, entry) =
            read_file_bounded_result(self.catalog.root(), path, max_bytes, |data| {
                verify_xorb_identity(data, expected)
            })
            .await
            .ok()??;
        entry.touch().await;
        Some(data)
    }

    async fn try_verify_xorb_payload_file(&self, path: &Path, expected: &MerkleHash) -> bool {
        let Ok((entry, file)) = PayloadRead::open(self.catalog.root(), path).await else {
            return false;
        };
        let result = async {
            let bytes = file.metadata().await?.len();
            verify_xorb_file_payload(file, path, bytes, expected).await
        }
        .await;
        let Ok(((), entry)) = entry.finish(result).await else {
            return false;
        };
        entry.touch().await;
        true
    }

    /// Atomically write `data` to `path` via tempfile + rename.
    ///
    /// Uses a unique per-call tempfile suffix (PID + monotonic counter)
    /// so concurrent writers for the same cache key don't clobber each
    /// other's in-flight tempfile. One writer wins the rename; the
    /// losers' tempfiles are cleaned up (best-effort) and the file on
    /// disk reflects the last successful rename.
    async fn atomic_write(&self, path: &Path, data: &[u8]) -> Result<()> {
        if self
            .catalog
            .max_bytes()
            .is_some_and(|max| data.len() as u64 > max)
        {
            debug!(
                family = cache_family_for_path(&self.root, path),
                bytes = data.len(),
                max_bytes = self.catalog.max_bytes(),
                "cache entry exceeds product budget; serving without caching"
            );
            return Ok(());
        }
        let Some(reservation) = self.catalog.reserve(path, data.len() as u64).await? else {
            debug!(
                family = cache_family_for_path(&self.root, path),
                bytes = data.len(),
                max_bytes = self.catalog.max_bytes(),
                "cache budget has no room for entry; serving without caching"
            );
            return Ok(());
        };
        let reservation = reservation.write(data).await?;
        self.record_completed_file(
            cache_family_for_path(&self.root, path),
            path,
            path.file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
            data.len() as u64,
            reservation,
        )
        .await;
        Ok(())
    }

    async fn record_completed_file(
        &self,
        family: &'static str,
        path: &Path,
        logical_key: String,
        size: u64,
        reservation: crate::catalog::CacheReservation,
    ) {
        if let Err(error) = self
            .catalog
            .record_and_maintain(family, logical_key, size, reservation)
            .await
        {
            warn!(
                family,
                operation = "record-and-maintain",
                path = %path.display(),
                recovery = "retain-entry-and-continue",
                %error,
                "cache maintenance failed"
            );
        }
    }
}

// --- free-standing helpers ---

fn cache_family_for_path(root: &Path, path: &Path) -> &'static str {
    match path
        .strip_prefix(root)
        .ok()
        .and_then(|relative| relative.components().next())
        .and_then(|component| component.as_os_str().to_str())
    {
        Some("chunks") => "chunk",
        Some("xorbs") => "xorb",
        Some("shards") => "shard",
        Some("ref-transactions") => "ref-transaction",
        Some("capsule-controls") => "capsule-control",
        Some("manifests") => "manifest",
        Some("stages") => "stage",
        _ => "other",
    }
}

fn enforce_size_limit(
    key: &CacheKey,
    data: &Bytes,
    max_bytes: Option<u64>,
) -> std::result::Result<(), CacheError> {
    let Some(max_bytes) = max_bytes else {
        return Ok(());
    };
    let actual = data.len() as u64;
    if actual <= max_bytes {
        return Ok(());
    }
    Err(CacheError::CorruptObject {
        path: format!("{key:?}"),
        reason: format!(
            "object is {actual} bytes; bounded read supports at most {max_bytes} bytes"
        ),
    })
}

fn enforce_key_size(key: &CacheKey, actual: u64) -> std::result::Result<(), CacheError> {
    let Some(max_bytes) = effective_read_limit(key, None) else {
        return Ok(());
    };
    if actual <= max_bytes {
        return Ok(());
    }
    Err(CacheError::CorruptObject {
        path: format!("{key:?}"),
        reason: format!(
            "object is {actual} bytes; cache format supports at most {max_bytes} bytes"
        ),
    })
}

fn effective_read_limit(key: &CacheKey, requested: Option<u64>) -> Option<u64> {
    let format_limit = match key {
        CacheKey::Shard(_) => Some(MAX_CACHE_SHARD_BYTES),
        CacheKey::Xorb(_) => Some(MAX_XORB_SIZE as u64),
        CacheKey::Chunk(_) => Some(MAX_CACHE_CHUNK_BYTES),
        CacheKey::RefTransaction(_) => None,
        CacheKey::Stage(_) => Some(MAX_CACHE_STAGE_BYTES),
        CacheKey::Manifest { .. } => Some(MAX_CACHE_MANIFEST_BYTES),
    };
    match (requested, format_limit) {
        (Some(requested), Some(format_limit)) => Some(requested.min(format_limit)),
        (None, Some(format_limit)) => Some(format_limit),
        (requested, None) => requested,
    }
}

async fn read_file_bounded_result(
    root: &Path,
    path: &Path,
    max_bytes: u64,
    validate: impl FnOnce(&Bytes) -> Result<()>,
) -> Result<Option<(Bytes, PayloadRead)>> {
    let (entry, file) = match PayloadRead::open(root, path).await {
        Ok(opened) => opened,
        Err(CacheError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let result = async {
        let metadata = file.metadata().await?;
        if metadata.len() > max_bytes {
            return Err(CacheError::CorruptObject {
                path: path.display().to_string(),
                reason: format!(
                    "file is {} bytes; bounded read supports at most {max_bytes} bytes",
                    metadata.len()
                ),
            });
        }
        let mut data = Vec::new();
        file.take(max_bytes.saturating_add(1))
            .read_to_end(&mut data)
            .await?;
        if data.len() as u64 > max_bytes {
            return Err(CacheError::CorruptObject {
                path: path.display().to_string(),
                reason: format!(
                    "file grew beyond the bounded read limit of {max_bytes} bytes while reading"
                ),
            });
        }
        let data = Bytes::from(data);
        validate(&data)?;
        Ok(data)
    }
    .await;
    entry.finish(result).await.map(Some)
}

async fn private_cache_file_metadata(
    root: &Path,
    path: &Path,
) -> Result<Option<std::fs::Metadata>> {
    let file = match crate::private_fs::open_read(root, path).await {
        Ok(file) => file,
        Err(CacheError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    Ok(Some(file.metadata().await?))
}

fn verify_data_hash(data: &[u8], expected: &MerkleHash) -> Result<()> {
    let actual = compute_data_hash(data);
    if actual == *expected {
        return Ok(());
    }
    Err(CacheError::HashMismatch {
        requested: expected.hex(),
        actual: actual.hex(),
    })
}

fn verify_blake3_hash(data: &[u8], expected: &blake3::Hash) -> Result<()> {
    let actual = blake3::hash(data);
    if actual == *expected {
        return Ok(());
    }
    Err(CacheError::HashMismatch {
        requested: expected.to_hex().to_string(),
        actual: actual.to_hex().to_string(),
    })
}

async fn copy_xorb_temp_file_with_blake3(
    source: &Path,
    tmp_file: &mut tokio::fs::File,
    expected_len: u64,
) -> Result<[u8; 32]> {
    if expected_len > MAX_XORB_SIZE as u64 {
        return Err(CacheError::CorruptObject {
            path: source.display().to_string(),
            reason: format!("xorb is {expected_len} bytes; format limit is {MAX_XORB_SIZE} bytes"),
        });
    }
    copy_file_with_blake3(source, tmp_file, expected_len)
        .await
        .map(|hash| *hash.as_bytes())
}

async fn copy_file_with_blake3(
    source: &Path,
    tmp_file: &mut tokio::fs::File,
    expected_len: u64,
) -> Result<blake3::Hash> {
    let mut source_file = tokio::fs::File::open(source)
        .await?
        .take(expected_len.saturating_add(1));
    let mut hasher = blake3::Hasher::new();
    let mut copied = 0u64;
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = source_file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        let chunk = &buffer[..read];
        copied = copied
            .checked_add(read as u64)
            .ok_or_else(|| CacheError::CorruptObject {
                path: source.display().to_string(),
                reason: "copied byte count overflowed".to_owned(),
            })?;
        if copied > expected_len {
            return Err(CacheError::CorruptObject {
                path: source.display().to_string(),
                reason: format!("source exceeds its expected {expected_len} bytes"),
            });
        }
        tmp_file.write_all(chunk).await?;
        hasher.update(chunk);
    }
    tmp_file.flush().await?;

    if copied == expected_len {
        return Ok(hasher.finalize());
    }
    Err(CacheError::CorruptObject {
        path: source.display().to_string(),
        reason: format!("expected {expected_len} bytes, copied {copied}"),
    })
}

fn verify_xorb_identity(data: &Bytes, expected: &MerkleHash) -> Result<()> {
    let parser = XorbParser::parse(data.clone())?;
    let actual = parser.hash();
    if actual == *expected {
        return Ok(());
    }
    Err(CacheError::HashMismatch {
        requested: expected.hex(),
        actual: actual.hex(),
    })
}

fn verify_xorb_payload(data: &Bytes, expected: &MerkleHash) -> Result<()> {
    let parser = verify_xorb_serialized_payload(data, expected)?;
    Ok(parser.verify_all_chunks()?)
}

fn verify_xorb_serialized_payload(data: &Bytes, expected: &MerkleHash) -> Result<XorbParser> {
    let parser = XorbParser::parse(data.clone())?;
    let actual = parser.hash();
    if actual != *expected {
        return Err(CacheError::HashMismatch {
            requested: expected.hex(),
            actual: actual.hex(),
        });
    }
    parser.verify_payload_digest()?;
    Ok(parser)
}

fn record_remote_xorb_proof(
    index_path: &Path,
    hash: &MerkleHash,
    payload_digest: &[u8; 32],
    xorb_bytes: u64,
    e_tag: Option<&str>,
    version: Option<&str>,
) -> Result<bool> {
    if e_tag.is_none() && version.is_none() {
        return Ok(false);
    }

    let xorb_bytes = i64::try_from(xorb_bytes).map_err(|_| CacheError::CorruptObject {
        path: index_path.display().to_string(),
        reason: "remote xorb proof byte count does not fit sqlite integer".to_owned(),
    })?;
    let conn = open_xorb_index(index_path)?;
    let xorb_hash: [u8; 32] = (*hash).into();
    conn.execute(
        "INSERT OR REPLACE INTO remote_xorb_proof
         (xorb_hash, payload_digest, xorb_bytes, e_tag, version)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            xorb_hash.as_slice(),
            payload_digest.as_slice(),
            xorb_bytes,
            e_tag,
            version
        ],
    )
    .map_err(|source| cache_index_error(index_path, source))?;
    Ok(true)
}

fn remote_xorb_proof_matches(
    index_path: &Path,
    hash: &MerkleHash,
    payload_digest: &[u8; 32],
    xorb_bytes: u64,
    e_tag: Option<&str>,
    version: Option<&str>,
) -> Result<bool> {
    if e_tag.is_none() && version.is_none() {
        return Ok(false);
    }
    if !index_path.exists() {
        return Ok(false);
    }

    let conn = open_xorb_index(index_path)?;
    let xorb_hash: [u8; 32] = (*hash).into();
    let row = conn
        .query_row(
            "SELECT payload_digest, xorb_bytes, e_tag, version
             FROM remote_xorb_proof
             WHERE xorb_hash = ?1",
            params![xorb_hash.as_slice()],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()
        .map_err(|source| cache_index_error(index_path, source))?;
    let Some((stored_digest, stored_bytes, stored_e_tag, stored_version)) = row else {
        return Ok(false);
    };
    if stored_digest.as_slice() != payload_digest {
        return Ok(false);
    }
    let Ok(stored_bytes) = u64::try_from(stored_bytes) else {
        return Ok(false);
    };
    if stored_bytes != xorb_bytes {
        return Ok(false);
    }

    if let Some(stored) = stored_e_tag.as_deref()
        && e_tag != Some(stored)
    {
        return Ok(false);
    }
    if let Some(stored) = stored_version.as_deref()
        && version != Some(stored)
    {
        return Ok(false);
    }

    Ok(stored_e_tag.is_some() || stored_version.is_some())
}

fn record_remote_xorb_index(
    index_path: &Path,
    hash: &MerkleHash,
    payload_digest: &[u8; 32],
    xorb_bytes: u64,
    e_tag: Option<&str>,
    version: Option<&str>,
    chunks: &[ChunkMeta],
) -> Result<bool> {
    if e_tag.is_none() && version.is_none() {
        return Ok(false);
    }

    let xorb_bytes = i64::try_from(xorb_bytes).map_err(|_| CacheError::CorruptObject {
        path: index_path.display().to_string(),
        reason: "remote xorb index byte count does not fit sqlite integer".to_owned(),
    })?;
    let mut conn = open_xorb_index(index_path)?;
    let tx = conn
        .transaction()
        .map_err(|source| cache_index_error(index_path, source))?;
    let xorb_hash: [u8; 32] = (*hash).into();
    tx.execute(
        "DELETE FROM remote_xorb_index WHERE xorb_hash = ?1",
        params![xorb_hash.as_slice()],
    )
    .map_err(|source| cache_index_error(index_path, source))?;
    {
        let mut stmt = tx
            .prepare(
                "INSERT INTO remote_xorb_index
                 (xorb_hash, payload_digest, xorb_bytes, e_tag, version, chunk_index, chunk_hash,
                  chunk_offset, compressed_len, uncompressed_len, scheme)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )
            .map_err(|source| cache_index_error(index_path, source))?;
        for (chunk_index, chunk) in chunks.iter().enumerate() {
            let chunk_index =
                i64::try_from(chunk_index).map_err(|_| CacheError::CorruptObject {
                    path: index_path.display().to_string(),
                    reason: "remote xorb index chunk count does not fit sqlite integer".to_owned(),
                })?;
            let chunk_hash: [u8; 32] = chunk.hash.into();
            stmt.execute(params![
                xorb_hash.as_slice(),
                payload_digest.as_slice(),
                xorb_bytes,
                e_tag,
                version,
                chunk_index,
                chunk_hash.as_slice(),
                i64::from(chunk.offset),
                i64::from(chunk.compressed_len),
                i64::from(chunk.uncompressed_len),
                i64::from(chunk.scheme as u8),
            ])
            .map_err(|source| cache_index_error(index_path, source))?;
        }
    }
    tx.commit()
        .map_err(|source| cache_index_error(index_path, source))?;
    Ok(true)
}

fn cached_remote_xorb_index(
    index_path: &Path,
    hash: &MerkleHash,
    xorb_bytes: u64,
    e_tag: Option<&str>,
    version: Option<&str>,
) -> Result<Option<CachedRemoteXorbIndex>> {
    if e_tag.is_none() && version.is_none() {
        return Ok(None);
    }
    if !index_path.exists() {
        return Ok(None);
    }

    let conn = open_xorb_index(index_path)?;
    let xorb_hash_bytes: [u8; 32] = (*hash).into();
    let mut stmt = conn
        .prepare(
            "SELECT xorb_bytes, e_tag, version, chunk_index, chunk_hash,
                    chunk_offset, compressed_len, uncompressed_len, scheme, payload_digest
             FROM remote_xorb_index
             WHERE xorb_hash = ?1
             ORDER BY chunk_index ASC",
        )
        .map_err(|source| cache_index_error(index_path, source))?;
    let mut rows = stmt
        .query(params![xorb_hash_bytes.as_slice()])
        .map_err(|source| cache_index_error(index_path, source))?;

    let mut chunks = Vec::new();
    let mut expected_index = 0i64;
    let mut stored_payload_digest = None;
    while let Some(row) = rows
        .next()
        .map_err(|source| cache_index_error(index_path, source))?
    {
        let stored_bytes = row
            .get::<_, i64>(0)
            .map_err(|source| cache_index_error(index_path, source))?;
        let stored_e_tag = row
            .get::<_, Option<String>>(1)
            .map_err(|source| cache_index_error(index_path, source))?;
        let stored_version = row
            .get::<_, Option<String>>(2)
            .map_err(|source| cache_index_error(index_path, source))?;
        let chunk_index = row
            .get::<_, i64>(3)
            .map_err(|source| cache_index_error(index_path, source))?;
        let chunk_hash = row
            .get::<_, Vec<u8>>(4)
            .map_err(|source| cache_index_error(index_path, source))?;
        let offset = row
            .get::<_, i64>(5)
            .map_err(|source| cache_index_error(index_path, source))?;
        let compressed_len = row
            .get::<_, i64>(6)
            .map_err(|source| cache_index_error(index_path, source))?;
        let uncompressed_len = row
            .get::<_, i64>(7)
            .map_err(|source| cache_index_error(index_path, source))?;
        let scheme = row
            .get::<_, i64>(8)
            .map_err(|source| cache_index_error(index_path, source))?;
        let payload_digest = row
            .get::<_, Vec<u8>>(9)
            .map_err(|source| cache_index_error(index_path, source))?;

        let Ok(stored_bytes) = u64::try_from(stored_bytes) else {
            return Ok(None);
        };
        if stored_bytes != xorb_bytes
            || !identity_tokens_match(
                stored_e_tag.as_deref(),
                stored_version.as_deref(),
                e_tag,
                version,
            )
            || chunk_index != expected_index
        {
            return Ok(None);
        }
        let Some(chunk_hash) = decode_fixed_hash(&chunk_hash) else {
            return Ok(None);
        };
        let Some(payload_digest) = decode_fixed_hash(&payload_digest) else {
            return Ok(None);
        };
        let (Ok(offset), Ok(compressed_len), Ok(uncompressed_len), Ok(scheme)) = (
            u32::try_from(offset),
            u32::try_from(compressed_len),
            u32::try_from(uncompressed_len),
            u8::try_from(scheme),
        ) else {
            return Ok(None);
        };
        let Ok(scheme) = crab_xet::xorb::format::CompressionScheme::try_from(scheme) else {
            return Ok(None);
        };
        if stored_payload_digest.is_some_and(|stored| stored != payload_digest) {
            return Ok(None);
        }
        stored_payload_digest = Some(payload_digest);
        chunks.push(ChunkMeta {
            hash: MerkleHash::from(chunk_hash),
            offset,
            compressed_len,
            uncompressed_len,
            scheme,
        });
        expected_index += 1;
    }

    if chunks.is_empty() {
        return Ok(None);
    }
    let Some(payload_digest) = stored_payload_digest else {
        return Ok(None);
    };
    let hash_pairs: Vec<(MerkleHash, u64)> = chunks
        .iter()
        .map(|chunk| (chunk.hash, u64::from(chunk.uncompressed_len)))
        .collect();
    if xorb_hash(&hash_pairs) != *hash {
        return Ok(None);
    }

    Ok(Some(CachedRemoteXorbIndex {
        xorb_hash: *hash,
        payload_digest,
        chunks,
    }))
}

fn identity_tokens_match(
    stored_e_tag: Option<&str>,
    stored_version: Option<&str>,
    e_tag: Option<&str>,
    version: Option<&str>,
) -> bool {
    if stored_e_tag.is_none() && stored_version.is_none() {
        return false;
    }
    if let Some(stored) = stored_e_tag
        && e_tag != Some(stored)
    {
        return false;
    }
    if let Some(stored) = stored_version
        && version != Some(stored)
    {
        return false;
    }
    true
}

fn open_xorb_index(index_path: &Path) -> Result<crate::private_fs::Database> {
    let mut last_error = None;
    for delay_ms in [0].into_iter().chain(XORB_INDEX_OPEN_RETRY_DELAYS_MS) {
        if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }

        match open_xorb_index_once(index_path) {
            Ok(conn) => return Ok(conn),
            Err(error) if is_retryable_xorb_index_error(&error) => {
                debug!(
                    path = %index_path.display(),
                    error = %error,
                    "retrying xorb index open"
                );
                last_error = Some(error);
            }
            Err(error) => return Err(error),
        }
    }

    if let Some(error) = last_error {
        return Err(error);
    }

    Err(CacheError::CorruptObject {
        path: index_path.display().to_string(),
        reason: "xorb index open retry loop exited without a sqlite error".to_owned(),
    })
}

fn open_xorb_index_once(index_path: &Path) -> Result<crate::private_fs::Database> {
    let root =
        index_path
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| CacheError::UnsafeRoot {
                path: index_path.display().to_string(),
                reason: "xorb index has no cache root".into(),
            })?;
    let conn = crate::private_fs::open_database(
        root,
        index_path,
        crate::private_fs::DatabaseMode::Create,
        XORB_INDEX_BUSY_TIMEOUT,
    )?;

    let schema_version = conn
        .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        .map_err(|source| cache_index_error(index_path, source))?;
    if schema_version == XORB_INDEX_SCHEMA_VERSION {
        validate_xorb_index_schema(&conn, index_path, schema_version)?;
        return Ok(conn);
    }

    // Only initialization reserves the writer slot. Recheck after acquiring it
    // because another opener may have committed the schema while this one waited.
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(|source| cache_index_error(index_path, source))?;
    let schema_version = conn
        .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        .map_err(|source| cache_index_error(index_path, source))?;
    if schema_version == XORB_INDEX_SCHEMA_VERSION {
        validate_xorb_index_schema(&conn, index_path, schema_version)?;
        conn.execute_batch("COMMIT")
            .map_err(|source| cache_index_error(index_path, source))?;
        return Ok(conn);
    }

    let objects = xorb_index_schema_objects(&conn, index_path)?;
    if schema_version != 0 || !objects.is_empty() {
        return Err(noncanonical_xorb_index_error(index_path, schema_version));
    }
    conn.execute_batch(
        // v1.0.1 shipped this table beside the live remote-proof tables. It
        // remains only until an explicit migration can preserve those proofs;
        // runtime code no longer reads or writes local placement rows.
        "CREATE TABLE xorb_index (
            chunk_hash BLOB PRIMARY KEY NOT NULL,
            xorb_hash BLOB NOT NULL,
            chunk_index INTEGER NOT NULL,
            uncompressed_size INTEGER NOT NULL,
            xorb_bytes INTEGER NOT NULL,
            payload_hash BLOB NOT NULL
        );
        CREATE INDEX idx_xorb_index_xorb_hash
            ON xorb_index (xorb_hash);
        CREATE TABLE remote_xorb_proof (
            xorb_hash BLOB PRIMARY KEY NOT NULL,
            payload_digest BLOB NOT NULL,
            xorb_bytes INTEGER NOT NULL,
            e_tag TEXT,
            version TEXT
        );
        CREATE TABLE remote_xorb_index (
            xorb_hash BLOB NOT NULL,
            payload_digest BLOB NOT NULL,
            xorb_bytes INTEGER NOT NULL,
            e_tag TEXT,
            version TEXT,
            chunk_index INTEGER NOT NULL,
            chunk_hash BLOB NOT NULL,
            chunk_offset INTEGER NOT NULL,
            compressed_len INTEGER NOT NULL,
            uncompressed_len INTEGER NOT NULL,
            scheme INTEGER NOT NULL,
            PRIMARY KEY (xorb_hash, chunk_index)
        );
        PRAGMA user_version = 1;
        COMMIT;",
    )
    .map_err(|source| cache_index_error(index_path, source))?;
    Ok(conn)
}

fn validate_xorb_index_schema(
    conn: &Connection,
    index_path: &Path,
    schema_version: i64,
) -> Result<()> {
    let objects = xorb_index_schema_objects(conn, index_path)?;
    let expected = vec![
        ("index".to_owned(), "idx_xorb_index_xorb_hash".to_owned()),
        ("table".to_owned(), "remote_xorb_index".to_owned()),
        ("table".to_owned(), "remote_xorb_proof".to_owned()),
        ("table".to_owned(), "xorb_index".to_owned()),
    ];
    if schema_version != XORB_INDEX_SCHEMA_VERSION || objects != expected {
        return Err(noncanonical_xorb_index_error(index_path, schema_version));
    }
    Ok(())
}

fn xorb_index_schema_objects(
    conn: &Connection,
    index_path: &Path,
) -> Result<Vec<(String, String)>> {
    let mut statement = conn
        .prepare(
            "SELECT type, name FROM sqlite_schema
             WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
        )
        .map_err(|source| cache_index_error(index_path, source))?;
    let objects = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|source| cache_index_error(index_path, source))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|source| cache_index_error(index_path, source))?;
    Ok(objects)
}

fn noncanonical_xorb_index_error(index_path: &Path, version: i64) -> CacheError {
    CacheError::CorruptObject {
        path: index_path.display().to_string(),
        reason: format!(
            "xorb index is not canonical v1; delete this cache file and retry (version={version})"
        ),
    }
}

fn is_retryable_xorb_index_error(error: &CacheError) -> bool {
    matches!(
        error,
        CacheError::Index { source, .. }
            if matches!(source.sqlite_error_code(),
        Some(
            rusqlite::ffi::ErrorCode::CannotOpen
                | rusqlite::ffi::ErrorCode::DatabaseBusy
                | rusqlite::ffi::ErrorCode::DatabaseLocked
        )
        )
    )
}

fn cache_index_error(index_path: &Path, source: rusqlite::Error) -> CacheError {
    CacheError::Index {
        path: index_path.display().to_string(),
        source,
    }
}

fn decode_fixed_hash(value: &[u8]) -> Option<[u8; HASH_BYTES]> {
    value.try_into().ok()
}

/// Read a file to a string, returning `None` on any error.
async fn read_string_if_exists(root: &Path, path: &Path) -> Option<String> {
    let (bytes, _entry) = read_file_bounded_result(root, path, 16 * 1024, |_| Ok(()))
        .await
        .ok()??;
    std::str::from_utf8(&bytes).ok().map(str::to_owned)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
