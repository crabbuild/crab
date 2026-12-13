//! ODB adapter: composes the native git ODB with a xorb-backed blob
//! resolver behind a single `gix_object::Find + FindExt` surface.
//!
//! Once this adapter is plugged in, every gitoxide primitive that wants
//! blob bytes — `gix_worktree_state::checkout`, `gix_pack::data::output::
//! FromEntriesIter`, `gix_fsck::Connectivity`, `gix_status::
//! index_as_worktree` — transparently pulls xorb-backed content through
//! the shard reconstruction pipeline.
//!
//! # Dispatch model
//!
//! `try_find` runs three passes:
//!
//! 1. LRU of previously-resolved xorb blobs — served directly from
//!    [`Bytes::clone`] + a memcpy into the caller's buffer.
//! 2. Fast path — [`gix_odb::Handle::try_find`] serves commits, trees,
//!    tags, and every blob that is stored natively in the git ODB.
//! 3. Slow path — when both (1) and (2) miss the adapter asks a
//!    [`XorbBlobResolver`] for the blob bytes. Hits are admitted to the
//!    LRU so the next read of the same `ObjectId` goes through (1).
//!
//! Checking the LRU before the native ODB is safe because entries in
//! the LRU are populated only from successful xorb-resolver calls —
//! reaching the resolver requires the native ODB to have returned
//! `None` already. A cached hit cannot therefore shadow a real git
//! object.
//!
//! # Sync/async boundary
//!
//! `gix_object::Find::try_find` is synchronous. Crab's real hydration
//! path is `async`. The adapter resolves this at the trait boundary:
//! [`XorbBlobResolver`] is a **sync** trait. The built-in
//! `NoopXorbResolver` covers native-only ODBs; product integrations can bridge
//! an async hydrator behind the resolver without making Git's `Find` surface
//! asynchronous.
//!
//! # Thread-safety
//!
//! [`gix_odb::HandleArc`] keeps the shared store in an `Arc` while retaining
//! per-handle caches. Cloning the adapter therefore gives each checkout
//! worker its own `Send` handle instead of serializing native ODB reads.
//! The resolved-blob LRU remains shared behind a mutex.

use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use gix_hash::{ObjectId, oid};
use gix_object::{Data, Find, Kind};
use lru::LruCache;
use thiserror::Error;

macro_rules! gix_boundary {
    ($operation:literal) => {
        tracing::debug_span!(
            concat!("gix.odb.", $operation),
            gix_crate = "odb",
            gix_fn = $operation
        )
    };
}

/// Errors returned by the composite Git object database.
#[derive(Debug, Error)]
pub enum OdbError {
    #[error("git objects directory not found: {path}")]
    ObjectsDirectoryNotFound { path: String },
    #[error("{operation}")]
    Git {
        operation: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("{resource} mutex poisoned")]
    Poisoned { resource: &'static str },
}

/// Result type for composite Git object database operations.
pub type Result<T> = std::result::Result<T, OdbError>;

/// Default byte budget for the resolved-blob LRU cache (128 MiB).
///
/// Blobs vary wildly in size, so the cap is measured in bytes rather
/// than entries. A single 200 MiB blob larger than the budget is
/// admitted (and immediately evicted on the next insert) rather than
/// rejected — inserting-then-evicting keeps the eviction path warm.
pub const DEFAULT_BLOB_CACHE_BYTES: u64 = 128 * 1024 * 1024;

/// Synchronous resolver for xorb-backed blobs.
///
/// The adapter queries this after the native git ODB returns `None`.
/// Implementations are responsible for their own sync/async bridging:
/// a production impl built on crab's hydration path wraps its async
/// calls in `spawn_blocking` (or a dedicated runtime) to present a
/// synchronous surface. The adapter never calls `block_on` itself.
///
/// # Errors
///
/// Returns `Ok(None)` when the resolver knows it does not own the
/// given `ObjectId`. `Err(...)` is reserved for genuine failures
/// (shard lookup failed, xorb fetch failed, reconstruction failed).
pub trait XorbBlobResolver: Send + Sync {
    /// Return the reconstructed blob bytes for `id`, or `None` when
    /// the resolver has no entry for this object.
    fn try_resolve_blob(&self, id: &oid) -> Result<Option<Bytes>>;
}

/// Resolver that knows about no blobs. Useful as a default in
/// integration sites that only need native git objects, and as the
/// default until a product-specific resolver is supplied.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopXorbResolver;

impl XorbBlobResolver for NoopXorbResolver {
    fn try_resolve_blob(&self, _id: &oid) -> Result<Option<Bytes>> {
        Ok(None)
    }
}

/// Byte-budget LRU for resolved blobs.
///
/// Internally wraps [`lru::LruCache`] and tracks a running byte total
/// of stored values. The cache uses a large entry-count ceiling so
/// eviction is effectively byte-driven, not count-driven.
struct BlobLruCache {
    inner: LruCache<ObjectId, Bytes>,
    /// Maximum sum of `Bytes::len()` across stored entries.
    byte_budget: u64,
    /// Current sum of `Bytes::len()` across stored entries.
    used_bytes: u64,
}

/// Upper bound on the number of distinct entries the LRU is allowed
/// to hold. The byte budget is the primary eviction trigger, but
/// `LruCache` requires an entry-count cap; ten million is large
/// enough that a realistic blob mix hits the byte budget first.
const BLOB_LRU_ENTRY_CEILING: usize = 10_000_000;

impl BlobLruCache {
    /// Build a cache with `byte_budget` bytes of capacity.
    fn new(byte_budget: u64) -> Self {
        let cap = NonZeroUsize::new(BLOB_LRU_ENTRY_CEILING).unwrap_or(NonZeroUsize::MIN);
        Self {
            inner: LruCache::new(cap),
            byte_budget,
            used_bytes: 0,
        }
    }

    /// Look up an entry. A hit promotes the entry to most-recently-used.
    fn get(&mut self, id: &ObjectId) -> Option<Bytes> {
        self.inner.get(id).cloned()
    }

    /// Insert `bytes` for `id`. Evicts from the back until the cache
    /// fits in its byte budget, or until only the newly-inserted entry
    /// remains (single-entry oversize case — we prefer a warm cache to
    /// repeated slow-path reads).
    fn put(&mut self, id: ObjectId, bytes: Bytes) {
        let len = bytes.len() as u64;

        // Replacing an existing entry — subtract the outgoing size.
        if let Some(old) = self.inner.pop(&id) {
            self.used_bytes = self.used_bytes.saturating_sub(old.len() as u64);
        }

        self.inner.put(id, bytes);
        self.used_bytes = self.used_bytes.saturating_add(len);

        // Byte-budget eviction: pop from the LRU tail until we're under
        // budget or down to a single entry.
        while self.used_bytes > self.byte_budget && self.inner.len() > 1 {
            if let Some((_, evicted)) = self.inner.pop_lru() {
                self.used_bytes = self.used_bytes.saturating_sub(evicted.len() as u64);
            } else {
                break;
            }
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.inner.len()
    }

    #[cfg(test)]
    fn used_bytes(&self) -> u64 {
        self.used_bytes
    }
}

/// Composite object database: native git ODB + xorb-backed blob
/// resolver, wrapped in an LRU.
///
/// Implements [`gix_object::Find`]. The blanket
/// [`gix_object::FindExt`] impl is picked up for
/// free, so callers can use `find_blob`, `find_tree`, etc.
pub struct CrabOdb {
    git_odb: gix_odb::HandleArc,
    xorb_resolver: Arc<dyn XorbBlobResolver>,
    blob_cache: Arc<Mutex<BlobLruCache>>,
}

impl std::fmt::Debug for CrabOdb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrabOdb").finish_non_exhaustive()
    }
}

impl Clone for CrabOdb {
    /// Clone the ODB handle and shared resolver/cache state for a checkout
    /// worker. The native handle clone has independent per-thread caches.
    fn clone(&self) -> Self {
        Self {
            git_odb: self.git_odb.clone(),
            xorb_resolver: Arc::clone(&self.xorb_resolver),
            blob_cache: Arc::clone(&self.blob_cache),
        }
    }
}

impl CrabOdb {
    /// Open the git ODB at `objects_dir` and pair it with `resolver`.
    ///
    /// Uses the default blob-cache byte budget
    /// ([`DEFAULT_BLOB_CACHE_BYTES`], 128 MiB). Use
    /// [`CrabOdb::with_cache_size`] for a custom budget.
    ///
    /// # Errors
    ///
    /// Returns [`OdbError::ObjectsDirectoryNotFound`] if `objects_dir` does
    /// not exist, or [`OdbError::Git`] if `gix_odb::at` rejects the path.
    pub fn new(objects_dir: &Path, resolver: Arc<dyn XorbBlobResolver>) -> Result<Self> {
        Self::with_cache_size(objects_dir, resolver, DEFAULT_BLOB_CACHE_BYTES)
    }

    /// Open the git ODB at `objects_dir` with a custom cache byte budget.
    pub fn with_cache_size(
        objects_dir: &Path,
        resolver: Arc<dyn XorbBlobResolver>,
        cache_bytes: u64,
    ) -> Result<Self> {
        if !objects_dir.is_dir() {
            return Err(OdbError::ObjectsDirectoryNotFound {
                path: objects_dir.display().to_string(),
            });
        }

        let odb = {
            let _span = gix_boundary!("at").entered();
            gix_odb::at(objects_dir)
                .and_then(gix_odb::Handle::into_arc)
                .map_err(|source| OdbError::Git {
                    operation: format!("failed to open git ODB at {}", objects_dir.display()),
                    source: Box::new(source),
                })?
        };

        Ok(Self {
            git_odb: odb,
            xorb_resolver: resolver,
            blob_cache: Arc::new(Mutex::new(BlobLruCache::new(cache_bytes))),
        })
    }

    /// Internal resolver that returns ODB-domain `Result`s.
    ///
    /// Separated from the trait impl because `gix_object::Find::try_find`
    /// has a fixed error type (`Box<dyn std::error::Error + Send + Sync>`)
    /// while callers want [`OdbError`]. The `Find` impl wraps
    /// anything this returns into the gitoxide error type.
    ///
    /// # Dispatch order
    ///
    /// 1. **LRU of xorb-resolved blobs.** Checked first so repeat reads
    ///    of a xorb-backed OID hit `Bytes::clone` + a memcpy instead of
    ///    paying for a native-ODB lookup on every call. Entries in the
    ///    LRU are always xorb-backed by construction (we only ever
    ///    admit on a successful xorb-resolver call), so short-circuiting
    ///    to the cache does not hide a git object.
    /// 2. **Native git ODB.** Covers commits, trees, tags, and any blob
    ///    stored natively in `{objects_dir}`.
    /// 3. **Xorb resolver.** Asked only after both the LRU and the
    ///    native ODB miss. Hits are admitted into the LRU so the next
    ///    read goes through path (1).
    fn resolve_internal(&self, id: &oid, out_buf: &mut Vec<u8>) -> Result<Option<Kind>> {
        let id_owned = id.to_owned();

        // (1) LRU of xorb-resolved blobs.
        let cached = {
            let mut cache = self.blob_cache.lock().map_err(|_| OdbError::Poisoned {
                resource: "blob cache",
            })?;
            cache.get(&id_owned)
        };
        if let Some(bytes) = cached {
            out_buf.clear();
            out_buf.extend_from_slice(&bytes);
            return Ok(Some(Kind::Blob));
        }

        // (2) Native git ODB. Each checkout worker owns a cloned handle with
        // independent caches over the same thread-safe store.
        {
            let _span = gix_boundary!("try_find").entered();
            let mut git_buf = Vec::new();
            match self.git_odb.try_find(id, &mut git_buf) {
                Ok(Some(data)) => {
                    let kind = data.kind;
                    out_buf.clear();
                    out_buf.extend_from_slice(data.data);
                    return Ok(Some(kind));
                }
                Ok(None) => {
                    // Fall through to the xorb path.
                }
                Err(source) => {
                    return Err(OdbError::Git {
                        operation: format!("git ODB read failed for {id}"),
                        source,
                    });
                }
            }
        }

        // (3) Xorb resolver. Admit hits into the LRU for future reads.
        let resolved = {
            let _span = gix_boundary!("xorb_resolve").entered();
            self.xorb_resolver.try_resolve_blob(id)?
        };

        match resolved {
            Some(bytes) => {
                out_buf.clear();
                out_buf.extend_from_slice(&bytes);
                let mut cache = self.blob_cache.lock().map_err(|_| OdbError::Poisoned {
                    resource: "blob cache",
                })?;
                cache.put(id_owned, bytes);
                Ok(Some(Kind::Blob))
            }
            None => Ok(None),
        }
    }
}

impl Find for CrabOdb {
    fn try_find<'a>(
        &self,
        id: &oid,
        buffer: &'a mut Vec<u8>,
    ) -> std::result::Result<Option<Data<'a>>, gix_object::find::Error> {
        match self.resolve_internal(id, buffer) {
            Ok(Some(kind)) => Ok(Some(Data::new(buffer, kind, gix_hash::Kind::Sha1))),
            Ok(None) => Ok(None),
            // `find::Error` is `Box<dyn Error + Send + Sync + 'static>`; our
            // `OdbError` implements those traits via `thiserror`.
            Err(e) => Err(Box::new(e)),
        }
    }
}

#[cfg(test)]
#[path = "odb_adapter_tests.rs"]
mod tests;
