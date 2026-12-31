//! SlateDB-backed metadata session facade.
//!
//! Holds lazy-open slots for the two SlateDB instances that carry
//! crab metadata — the per-repo `file_index_db` and the globally
//! shared `chunk_index_db` — plus the two local cache tiers. A session
//! opens at most one of each remote database; the only writer is the
//! session itself, which keeps the close-on-exit invariant simple.
//!
//! Writes cross both databases through a single [`Transaction`]; the
//! session splits the transaction per database at commit time and runs
//! the two `slatedb::WriteBatch` writes in parallel.
//!
//! Local cache warming (install_shard on the in-memory `ChunkIndex`
//! and on the on-disk `PersistentChunkIndex`) is NOT done inside
//! `commit` — the push pipeline drives those calls alongside `commit`
//! so the local tiers stay shard-atomic. Keeping `commit` narrow means
//! failures on the local cache never bleed into the remote write path.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use object_store::ObjectStore;
use object_store::path::Path as ObjectPath;
use tracing::{debug, info, warn};

use crate::core::error::{CrabError, MetaDbError, Result};
use crate::core::metrics::Metrics;
use crab_metadata::chunk_index::ChunkIndex;
use crab_metadata::key_codec::METADB_FORMAT_VERSION;
use crab_metadata::persistent_chunk_index::PersistentChunkIndex;
use crab_metadata::{key_codec, value_codec};

pub mod db;
pub mod guard;
pub mod once;
pub mod stores;
pub mod transaction;

pub use db::Db;
pub use guard::MetaDbGuard;
pub use once::OnceAsync;
pub use stores::{ChunkIndexStore, FileIndexStore, XorbRef};
pub use transaction::{DbTarget, PushWriteReceipt, Transaction};

/// Default in-memory ceiling for the chunk-index local cache. Matches
/// the existing `ChunkIndex::CEILING` so the cache behaves identically
/// when reached through `MetaDb` vs. direct construction.
const DEFAULT_IN_MEMORY_CEILING_BYTES: u64 = 1024 * 1024 * 1024;

/// Default grace window (in GC generations) before drift between
/// local cache and remote forces a cache wipe.
const DEFAULT_CACHE_GC_GRACE: u64 = 3;

/// Default SlateDB compaction threshold (number of SSTables at level 0
/// before a compaction is scheduled).
const DEFAULT_COMPACTION_THRESHOLD: u32 = 4;

/// Default L0 SST target for the per-repository file index (4 MiB).
///
/// The shipped configuration key is named `wal_flush_size`; SlateDB 0.14
/// exposes this boundary as `l0_sst_size_bytes`.
const DEFAULT_WAL_FLUSH_SIZE: u64 = 4 * 1024 * 1024;

/// Default bloom-filter density per key in bits. Ten bits per key gives
/// a ~1% false-positive rate, which SlateDB recommends for point
/// lookups.
const DEFAULT_BLOOM_BITS_PER_KEY: u32 = 10;

/// Aggregated snapshot of `sys:*` keys in one database.
///
/// Returned by [`MetaDb::file_index_system_keys`] and
/// [`MetaDb::chunk_index_system_keys`]. Every field is `Option`, although
/// `format_version` is always present after a canonical session opens.
/// Wrong-length values surface as [`MetaDbError::CorruptValue`] from the
/// accessor, never as `None`.
///
/// `created_at_unix_ms` is the raw u64 milliseconds-since-epoch value
/// as it sits in the DB; callers render it however their UI needs.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SystemKeySnapshot {
    pub format_version: Option<u32>,
    pub epoch: Option<u64>,
    pub created_at_unix_ms: Option<u64>,
    pub gc_generation: Option<u64>,
}

/// Outcome of a [`MetaDb::check_cache_gc_drift`] invocation.
///
/// Reported back so callers (push start, clone after shard sync,
/// diagnostics) can emit structured logs and distinguish the no-op
/// case from an actual invalidation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheDriftOutcome {
    /// Local cache is within the grace window of the remote
    /// `sys:gc_generation`. Cache left intact.
    NoDrift {
        /// Local `cache_gc_generation` from the `PersistentChunkIndex`.
        local_generation: u64,
        /// Remote `sys:gc_generation` read from chunk_index_db. Zero
        /// if GC has never run against the database.
        remote_generation: u64,
    },
    /// Remote generation exceeded `local + grace`. Both cache tiers
    /// have been wiped and the local cursor advanced.
    WipedCache {
        /// Local generation observed before the wipe.
        old_generation: u64,
        /// New local generation after the wipe.
        new_generation: u64,
    },
}

/// SlateDB tuning applied independently to one metadata database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetaDbEngineConfig {
    /// Minimum number of similarly sized sources before compaction is proposed.
    pub compaction_threshold: u32,
    /// L0 SST target in bytes, retained under the shipped `wal_flush_size` name.
    pub wal_flush_size: u64,
    /// Bloom-filter bits per key per SSTable.
    pub bloom_bits_per_key: u32,
}

impl Default for MetaDbEngineConfig {
    fn default() -> Self {
        Self {
            compaction_threshold: DEFAULT_COMPACTION_THRESHOLD,
            wal_flush_size: DEFAULT_WAL_FLUSH_SIZE,
            bloom_bits_per_key: DEFAULT_BLOOM_BITS_PER_KEY,
        }
    }
}

/// Tunables and paths for a [`MetaDb`] session.
///
/// Defaults are safe for production: paths are derived from the repo
/// prefix, tunables match SlateDB's recommended point-lookup profile,
/// and the local cache lands at a placeholder path intended to be
/// overridden by callers that know the bucket / repo hash.
#[derive(Debug, Clone)]
pub struct MetaDbConfig {
    /// Object-store subpath for this repo's `file_index_db`.
    /// Default: `{repo_prefix}/file_index_db/`.
    pub file_index_path: String,

    /// Object-store subpath for the globally shared `chunk_index_db`.
    /// Default: `.crab/chunk_index_db/`.
    pub chunk_index_path: String,

    /// Path to the local `PersistentChunkIndex` SQLite file (warm tier).
    pub local_chunk_index_path: PathBuf,

    /// In-memory ceiling for the chunk-index hot tier, in bytes.
    pub in_memory_ceiling_bytes: u64,

    /// Grace window (in GC generations) before the local cache is
    /// wiped to stay consistent with an advanced remote.
    pub cache_gc_grace: u64,

    /// SlateDB tuning for the per-repository file index.
    pub file_index: MetaDbEngineConfig,

    /// SlateDB tuning for the bucket-shared chunk index.
    pub chunk_index: MetaDbEngineConfig,

    /// Open the underlying SlateDB instances in read-only mode.
    ///
    /// Read-only sessions use [`slatedb::DbReader`] under the hood,
    /// which reads through a pinned manifest checkpoint and does not
    /// fence other writers. Hydrate, clone, diff, fsck, and the
    /// `metadb diagnose` / `doctor --metadb` surfaces set this to
    /// `true` so a concurrent `crab push` is not interrupted.
    ///
    /// Attempting [`MetaDb::commit`] or
    /// [`MetaDb::bump_gc_generation`] on a read-only session returns
    /// [`crate::core::error::MetaDbError::ReadOnly`] immediately
    /// rather than opening the writer side. Defaults to `false` so
    /// existing callers keep their read-write behavior.
    pub read_only: bool,
}

impl MetaDbConfig {
    /// Build a config with paths anchored at `repo_prefix`. Other
    /// tunables take their defaults.
    ///
    /// Callers that know the final local cache location (bucket
    /// name, repo hash) should override `local_chunk_index_path` after
    /// construction. The default placeholder is a relative path so a
    /// forgetful caller gets a visible, relocatable file rather than
    /// a surprise write into `$HOME`.
    pub fn for_repo(repo_prefix: &str) -> Self {
        Self {
            file_index_path: format!("{}/file_index_db/", repo_prefix.trim_end_matches('/')),
            ..Self::default()
        }
    }

    /// Builder-style setter for [`Self::read_only`]. Chainable with
    /// [`Self::for_repo`] at the call site:
    ///
    /// ```ignore
    /// let cfg = MetaDbConfig::for_repo("org/ml").with_read_only(true);
    /// ```
    #[must_use]
    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }
}

impl Default for MetaDbConfig {
    fn default() -> Self {
        Self {
            file_index_path: String::from("file_index_db/"),
            chunk_index_path: String::from(crab_metadata::CHUNK_INDEX_DB_PATH),
            local_chunk_index_path: PathBuf::from(".cache/crab/chunk-index.sqlite"),
            in_memory_ceiling_bytes: DEFAULT_IN_MEMORY_CEILING_BYTES,
            cache_gc_grace: DEFAULT_CACHE_GC_GRACE,
            file_index: MetaDbEngineConfig::default(),
            chunk_index: MetaDbEngineConfig {
                wal_flush_size: crab_metadata::remote_index::DEFAULT_CHUNK_INDEX_L0_SST_SIZE_BYTES,
                ..MetaDbEngineConfig::default()
            },
            read_only: false,
        }
    }
}

/// Session-level facade over both SlateDB metadata databases.
///
/// Constructing a `MetaDb` does NOT open any SlateDB instance — opens
/// are lazy and happen on the first accessor call. The invariant this
/// type upholds is that every slot that ever became occupied gets
/// closed on [`MetaDb::close_all`].
pub struct MetaDb {
    /// Object store used to open the two SlateDB instances.
    store: Arc<dyn ObjectStore>,

    /// One bounded SlateDB cache shared by both lazy database handles.
    db_cache: Arc<dyn slatedb::db_cache::DbCache>,

    /// Repo-scoped prefix this session reads and writes under.
    repo_prefix: String,

    /// Tunables + resolved paths.
    config: MetaDbConfig,

    /// Optional metrics sink. Threaded into every lazy-opened
    /// [`Db`] handle so the `metadb_*` counters reflect traffic
    /// through both SlateDB instances.
    metrics: Option<Arc<Metrics>>,

    /// Lazy slot for the per-repo file_index_db handle.
    file_index_db: OnceAsync<Db>,

    /// Lazy slot for the global chunk_index_db handle.
    chunk_index_db: OnceAsync<Db>,

    /// Lazy slot for the in-memory `ChunkIndex` hot tier.
    in_memory_chunk_index: OnceAsync<Mutex<ChunkIndex>>,

    /// Lazy slot for the on-disk `PersistentChunkIndex` warm tier.
    persistent_chunk_index: OnceAsync<PersistentChunkIndex>,
}

impl MetaDb {
    /// Construct a new session. Does NOT open any SlateDB instance.
    pub fn new(store: Arc<dyn ObjectStore>, repo_prefix: String, config: MetaDbConfig) -> Self {
        Self {
            store,
            db_cache: db::new_db_cache(),
            repo_prefix,
            config,
            metrics: None,
            file_index_db: OnceAsync::new(),
            chunk_index_db: OnceAsync::new(),
            in_memory_chunk_index: OnceAsync::new(),
            persistent_chunk_index: OnceAsync::new(),
        }
    }

    /// Construct a new session that reuses an already-opened
    /// [`PersistentChunkIndex`] handle instead of opening the SQLite
    /// cache itself.
    ///
    /// Callers like the push pipeline open the persistent chunk index
    /// early (step 3's shard sync) and need to share that exact handle
    /// with every later step that touches the warm tier (step 9b's
    /// `warm_local_shard`). Prefer this constructor over [`Self::new`]
    /// whenever the caller already has an `Arc<PersistentChunkIndex>`.
    pub fn new_with_persistent_tier(
        store: Arc<dyn ObjectStore>,
        repo_prefix: String,
        config: MetaDbConfig,
        persistent: Arc<PersistentChunkIndex>,
    ) -> Self {
        let session = Self::new(store, repo_prefix, config);
        session.persistent_chunk_index.set(persistent);
        session
    }

    /// Construct a new session with a metrics sink attached.
    ///
    /// Both lazy-opened [`Db`] handles will bump `metadb_*` counters
    /// on every get / get_batch / write / close.
    pub fn new_with_metrics(
        store: Arc<dyn ObjectStore>,
        repo_prefix: String,
        config: MetaDbConfig,
        metrics: Arc<Metrics>,
    ) -> Self {
        let mut session = Self::new(store, repo_prefix, config);
        session.metrics = Some(metrics);
        session
    }

    /// Construct a new session with a metrics sink AND a pre-opened
    /// [`PersistentChunkIndex`] handle.
    ///
    /// See [`Self::new_with_persistent_tier`] for why sharing the
    /// handle matters.
    pub fn new_with_metrics_and_persistent_tier(
        store: Arc<dyn ObjectStore>,
        repo_prefix: String,
        config: MetaDbConfig,
        metrics: Arc<Metrics>,
        persistent: Arc<PersistentChunkIndex>,
    ) -> Self {
        let session = Self::new_with_metrics(store, repo_prefix, config, metrics);
        session.persistent_chunk_index.set(persistent);
        session
    }

    /// Install an already-opened [`PersistentChunkIndex`] handle into
    /// this session's lazy slot, but only if the slot is still empty.
    ///
    /// Returns `true` if the handle was installed and `false` if the
    /// session had already lazy-opened its own handle (in which case
    /// the passed `persistent` is dropped). Used when a long-running
    /// operation opens the warm tier before the session's first
    /// `chunk_index()` call — most notably the push pipeline, whose
    /// step 3 shard-sync opens the cache for classification before
    /// step 9b needs it for warming.
    pub fn install_persistent_tier(&self, persistent: Arc<PersistentChunkIndex>) -> bool {
        self.persistent_chunk_index.set(persistent)
    }

    /// Borrow the attached metrics sink, if any.
    pub fn metrics(&self) -> Option<&Arc<Metrics>> {
        self.metrics.as_ref()
    }

    /// Borrow the session config.
    pub fn config(&self) -> &MetaDbConfig {
        &self.config
    }

    /// Is this session opened in read-only mode?
    ///
    /// Read-only sessions reject [`Self::commit`] and
    /// [`Self::bump_gc_generation`] without opening the SlateDB
    /// writer side. Inspect this from the caller when branching on
    /// whether a write path is safe to take.
    pub fn is_read_only(&self) -> bool {
        self.config.read_only
    }

    /// The repo prefix this session reads and writes under.
    pub fn repo_prefix(&self) -> &str {
        &self.repo_prefix
    }

    /// Return an owned `FileIndexStore` over the per-repo
    /// `file_index_db`, lazy-opening the SlateDB on first call.
    ///
    /// The returned store is cheap to clone and carries no lifetime,
    /// so callers can stash it in long-lived structs. A failed open
    /// leaves the slot empty so a transient S3 error can be retried
    /// on the next call rather than poisoning the whole session.
    pub async fn file_index(&self) -> Result<FileIndexStore> {
        let db = self.open_file_index_db().await?;
        Ok(FileIndexStore::new(db))
    }

    /// Return an owned `ChunkIndexStore` over the global
    /// `chunk_index_db`, initialising every tier as needed.
    ///
    /// Both local cache tiers are initialised on the first call so
    /// the three-tier read path can run without extra branches. The
    /// remote SlateDB is lazy-opened on the first call as well — if
    /// a session only hits the local tiers, the remote open is still
    /// paid up front, matching the design expectation that mount and
    /// push callers almost always need the remote eventually.
    pub async fn chunk_index(&self) -> Result<ChunkIndexStore> {
        let memory = self.open_memory_tier().await?;
        let persistent = match self.open_persistent_tier().await {
            Ok(persistent) => Some(persistent),
            Err(e) => {
                warn!(
                    error = %e,
                    path = %self.config.local_chunk_index_path.display(),
                    "MetaDb chunk index: persistent tier unavailable; continuing with memory and remote tiers"
                );
                None
            }
        };
        let db = self.open_chunk_index_db().await?;
        let store = ChunkIndexStore::new_with_optional_persistent(db, memory, persistent);
        Ok(match self.metrics.as_ref() {
            Some(m) => store.with_metrics(Arc::clone(m)),
            None => store,
        })
    }

    /// Build a fresh empty transaction.
    pub fn new_transaction(&self) -> Transaction {
        Transaction::new()
    }

    /// Commit a transaction: split per database, write both batches
    /// in parallel via [`tokio::try_join!`].
    ///
    /// Empty per-database slices are skipped — if the transaction has
    /// no file-index ops, `file_index_db` is not opened; same for
    /// chunk-index. This preserves the lazy-open invariant: a
    /// chunk-only push never materialises the per-repo file_index_db
    /// handle.
    ///
    /// Returns [`crate::core::error::MetaDbError::ReadOnly`] without
    /// opening either database if the session was configured with
    /// `read_only = true`.
    pub async fn commit(&self, txn: Transaction) -> Result<PushWriteReceipt> {
        if self.config.read_only {
            return Err(crate::core::error::MetaDbError::ReadOnly {
                db: String::from("metadb"),
                op: "commit",
            }
            .into());
        }
        let start = Instant::now();

        let (file_ops, chunk_ops) = txn.counts();
        let (file_bytes, chunk_bytes) = txn.byte_volume();

        if file_ops == 0 && chunk_ops == 0 {
            // Empty transaction: no opens, no writes. Return a
            // zero-receipt so the caller can still bump metrics
            // uniformly.
            return Ok(PushWriteReceipt {
                file_index_epoch: 0,
                chunk_index_epoch: 0,
                file_ops_written: 0,
                chunk_ops_written: 0,
                bytes_written: 0,
                elapsed: start.elapsed(),
            });
        }

        let (fi_batch, ci_batch) = transaction::into_per_db_batches(txn);

        // Two independent futures; only the ones that have work to
        // do actually open their database. Empty-batch branches are
        // cheap no-ops so `try_join!` can still bind both arms.
        let file_future = async {
            if file_ops == 0 {
                return Ok::<(), crate::core::error::CrabError>(());
            }
            let db = self.open_file_index_db().await?;
            db.write(fi_batch).await
        };
        let chunk_future = async {
            if chunk_ops == 0 {
                return Ok::<(), crate::core::error::CrabError>(());
            }
            let db = self.open_chunk_index_db().await?;
            db.write(ci_batch).await
        };

        tokio::try_join!(file_future, chunk_future)?;

        let receipt = PushWriteReceipt {
            file_index_epoch: 0,
            chunk_index_epoch: 0,
            file_ops_written: file_ops as u64,
            chunk_ops_written: chunk_ops as u64,
            bytes_written: file_bytes + chunk_bytes,
            elapsed: start.elapsed(),
        };

        if let Some(m) = self.metrics.as_ref() {
            m.add_metadb_write_bytes(receipt.bytes_written);
            m.set_metadb_last_push_batch_ms(receipt.elapsed.as_millis() as u64);
        }

        debug!(
            file_ops = receipt.file_ops_written,
            chunk_ops = receipt.chunk_ops_written,
            bytes_written = receipt.bytes_written,
            elapsed_ms = receipt.elapsed.as_millis() as u64,
            "metadb commit completed"
        );

        Ok(receipt)
    }

    /// Check whether the local chunk-index cache has drifted past the
    /// remote GC cursor and, if so, invalidate the local tiers.
    ///
    /// Reads a single `sys:gc_generation` entry from chunk_index_db
    /// (not 16 — there is one instance) and compares to the local
    /// cursor persisted in `PersistentChunkIndex`. When the remote
    /// exceeds `local + cache_gc_grace`, both cache tiers are wiped
    /// and the local cursor advances to the remote value.
    ///
    /// Missing keys are treated as generation `0` (fresh database).
    /// This is called explicitly by push start and clone/pull/fetch
    /// after shard sync; not from `chunk_index()` directly, which
    /// would force an eager remote open.
    pub async fn check_cache_gc_drift(&self) -> Result<CacheDriftOutcome> {
        let persistent = self.open_persistent_tier().await?;
        let memory = self.open_memory_tier().await?;
        let db = self.open_chunk_index_db().await?;

        let remote_key = key_codec::encode_system_key(key_codec::SYS_GC_GENERATION);
        let raw = db.get(&remote_key).await?;
        let remote_generation = decode_gc_generation_value(raw.as_deref())?;

        let local_generation = persistent.cache_gc_generation()?;
        let grace = self.config.cache_gc_grace;

        // Saturating add so a massive `grace` value (config typo)
        // can't overflow to zero and spuriously wipe the cache.
        if remote_generation > local_generation.saturating_add(grace) {
            info!(
                local_generation,
                remote_generation,
                grace,
                "chunk-index cache GC drift exceeds grace window; wiping local cache"
            );
            persistent.clear_entries()?;
            // Swap the in-memory tier in lockstep. Re-creating it is
            // simpler than clearing in place and keeps the
            // installed_shards marker consistent with the now-empty
            // persistent tier.
            {
                let mut guard = memory.lock().map_err(|_| {
                    crate::core::error::CrabError::Internal(String::from(
                        "in-memory chunk index mutex poisoned",
                    ))
                })?;
                *guard = ChunkIndex::new();
            }
            persistent.set_cache_gc_generation(remote_generation)?;
            return Ok(CacheDriftOutcome::WipedCache {
                old_generation: local_generation,
                new_generation: remote_generation,
            });
        }

        debug!(
            local_generation,
            remote_generation,
            grace,
            "chunk-index cache GC drift within grace window; cache preserved"
        );
        Ok(CacheDriftOutcome::NoDrift {
            local_generation,
            remote_generation,
        })
    }

    /// Read the four `sys:*` keys tracked in the per-repo
    /// `file_index_db` as a single snapshot.
    ///
    /// Opens `file_index_db` lazily; optional sys keys read as `None`.
    /// Every decode error surfaces as
    /// [`MetaDbError::CorruptValue`] with `db = "file_index_db"` and
    /// the offending key name so operators can locate the damage
    /// without inspecting the source chain.
    pub async fn file_index_system_keys(&self) -> Result<SystemKeySnapshot> {
        let db = self.open_file_index_db().await?;
        read_system_keys(&db, stores::file_index::DB_LABEL).await
    }

    /// Read the four `sys:*` keys tracked in the globally shared
    /// `chunk_index_db` as a single snapshot. `sys:gc_generation` is
    /// meaningful here (bumped by `crab gc`); the other three are
    /// written at initialisation and otherwise immutable.
    ///
    /// Opens `chunk_index_db` lazily; same error semantics as
    /// [`Self::file_index_system_keys`].
    pub async fn chunk_index_system_keys(&self) -> Result<SystemKeySnapshot> {
        let db = self.open_chunk_index_db().await?;
        read_system_keys(&db, stores::chunk_index::DB_LABEL).await
    }

    /// Expose the raw `file_index_db` handle for diagnostic scans.
    ///
    /// Intended exclusively for `metadb diagnose --deep` and `fsck`.
    /// Production code should use [`Self::file_index`] which returns
    /// the typed store.
    pub async fn file_index_db_handle(&self) -> Result<Arc<Db>> {
        self.open_file_index_db().await
    }

    /// Expose the raw `chunk_index_db` handle for diagnostic scans.
    ///
    /// Intended exclusively for `metadb diagnose --deep` and `fsck`.
    /// Production code should use [`Self::chunk_index`] which returns
    /// the typed store.
    pub async fn chunk_index_db_handle(&self) -> Result<Arc<Db>> {
        self.open_chunk_index_db().await
    }

    /// Atomically bump `sys:gc_generation` in the global
    /// `chunk_index_db`, returning the new value.
    ///
    /// Intended for the `crab gc` sweep: after dead chunks have been
    /// tombstoned, a bumped `sys:gc_generation` tells every client's
    /// next [`Self::check_cache_gc_drift`] call that a GC round
    /// completed and that its local cache should be compared against
    /// the new cursor.
    ///
    /// This is NOT atomic across read + write — two concurrent GC
    /// runs racing to bump the same counter may produce an
    /// out-of-order final value. In practice GC is operator-invoked
    /// and single-writer, so the race is theoretical; if it's ever
    /// hit, the higher of the two values wins and the cache-drift
    /// check still triggers correctly.
    pub async fn bump_gc_generation(&self) -> Result<u64> {
        if self.config.read_only {
            return Err(crate::core::error::MetaDbError::ReadOnly {
                db: String::from(stores::chunk_index::DB_LABEL),
                op: "bump_gc_generation",
            }
            .into());
        }
        let db = self.open_chunk_index_db().await?;

        let key = key_codec::encode_system_key(key_codec::SYS_GC_GENERATION);
        let current = decode_gc_generation_value(db.get(&key).await?.as_deref())?;
        let next = current.saturating_add(1);

        let mut batch = slatedb::WriteBatch::new();
        batch.put(
            key.as_slice(),
            value_codec::encode_gc_generation_value(next).as_slice(),
        );
        db.write(batch).await?;

        debug!(
            old_generation = current,
            new_generation = next,
            "bumped sys:gc_generation"
        );
        Ok(next)
    }

    /// Flush both opened SlateDB instances.
    ///
    /// Slots that were never populated are skipped — flushing an
    /// uninitialised `OnceAsync` is free. Runs the two flushes in
    /// parallel via [`tokio::try_join!`].
    pub async fn flush_all(&self) -> Result<()> {
        let fi = self.file_index_db.get().cloned();
        let ci = self.chunk_index_db.get().cloned();

        let fi_future = async {
            if let Some(db) = fi.as_ref() {
                db.flush().await
            } else {
                Ok(())
            }
        };
        let ci_future = async {
            if let Some(db) = ci.as_ref() {
                db.flush().await
            } else {
                Ok(())
            }
        };

        tokio::try_join!(fi_future, ci_future)?;
        Ok(())
    }

    /// Flush both opened writer memtables to bound long-running batch memory.
    pub async fn flush_memtables(&self) -> Result<()> {
        let fi = self.file_index_db.get().cloned();
        let ci = self.chunk_index_db.get().cloned();

        let fi_future = async {
            if let Some(db) = fi.as_ref() {
                db.flush_memtable().await
            } else {
                Ok(())
            }
        };
        let ci_future = async {
            if let Some(db) = ci.as_ref() {
                db.flush_memtable().await
            } else {
                Ok(())
            }
        };

        tokio::try_join!(fi_future, ci_future)?;
        Ok(())
    }

    /// Close every SlateDB instance this session opened.
    ///
    /// Runs both closes in parallel via [`tokio::try_join!`]. Slots
    /// that were never populated are skipped.
    pub async fn close_all(self) -> Result<()> {
        let Self {
            file_index_db,
            chunk_index_db,
            db_cache,
            ..
        } = self;

        let fi = file_index_db.get().cloned();
        let ci = chunk_index_db.get().cloned();

        let close_result = match (fi, ci) {
            (Some(fi), Some(ci)) => tokio::try_join!(fi.close(), ci.close()).map(|_| ()),
            (Some(fi), None) => fi.close().await,
            (None, Some(ci)) => ci.close().await,
            (None, None) => Ok(()),
        };
        let cache_result = db_cache.close().await.map_err(|source| {
            CrabError::from(MetaDbError::Close {
                db: String::from("shared_db_cache"),
                source,
            })
        });
        close_result?;
        cache_result
    }

    #[cfg(test)]
    const fn db_cache_capacity_bytes(&self) -> u64 {
        db::DB_CACHE_CAPACITY_BYTES
    }

    // --- internal lazy-open helpers ---

    /// Lazy-open the per-repo `file_index_db`.
    ///
    /// Opens in read-only mode when [`MetaDbConfig::read_only`] is set,
    /// handing back a non-fencing [`slatedb::DbReader`]-backed handle.
    /// The read-only path is otherwise indistinguishable to callers
    /// that only issue `get` / `get_batch` against the returned
    /// [`Db`].
    async fn open_file_index_db(&self) -> Result<Arc<Db>> {
        let store = Arc::clone(&self.store);
        let path = ObjectPath::from(self.config.file_index_path.as_str());
        let cache = Arc::clone(&self.db_cache);
        let config = self.config.file_index;
        let read_only = self.config.read_only;
        let metrics = self.metrics.clone();
        let handle = self
            .file_index_db
            .get_or_init(|| async move {
                // A cold SlateDB builder has a deeply nested future. Poll
                // it on a Tokio worker stack so filter-process/libtest stacks
                // stay bounded during the first push to a repository.
                let db = tokio::spawn(async move {
                    open_canonical_metadb(
                        store,
                        path,
                        stores::file_index::DB_LABEL,
                        cache,
                        FILE_INDEX_CACHE_ID,
                        &config,
                        read_only,
                    )
                    .await
                })
                .await
                .map_err(|error| {
                    CrabError::Internal(format!("file-index MetaDb open task failed: {error}"))
                })??;
                let db = match metrics {
                    Some(metrics) => {
                        metrics.inc_metadb_open_count();
                        db.with_metrics(Arc::clone(&metrics))
                    }
                    None => db,
                };
                Ok(Arc::new(db))
            })
            .await?;
        Ok(Arc::clone(handle))
    }

    /// Lazy-open the global `chunk_index_db`.
    ///
    /// Same read-only semantics as [`Self::open_file_index_db`]: a
    /// [`MetaDbConfig::read_only`] session hands back a non-fencing
    /// [`slatedb::DbReader`]-backed handle.
    async fn open_chunk_index_db(&self) -> Result<Arc<Db>> {
        let store = Arc::clone(&self.store);
        let path = ObjectPath::from(self.config.chunk_index_path.as_str());
        let cache = Arc::clone(&self.db_cache);
        let config = self.config.chunk_index;
        let read_only = self.config.read_only;
        let metrics = self.metrics.clone();
        let handle = self
            .chunk_index_db
            .get_or_init(|| async move {
                let db = tokio::spawn(async move {
                    open_canonical_metadb(
                        store,
                        path,
                        stores::chunk_index::DB_LABEL,
                        cache,
                        CHUNK_INDEX_CACHE_ID,
                        &config,
                        read_only,
                    )
                    .await
                })
                .await
                .map_err(|error| {
                    CrabError::Internal(format!("chunk-index MetaDb open task failed: {error}"))
                })??;
                let db = match metrics {
                    Some(metrics) => {
                        metrics.inc_metadb_open_count();
                        db.with_metrics(Arc::clone(&metrics))
                    }
                    None => db,
                };
                Ok(Arc::new(db))
            })
            .await?;
        Ok(Arc::clone(handle))
    }

    /// Lazy-initialise the in-memory `ChunkIndex` tier.
    async fn open_memory_tier(&self) -> Result<Arc<Mutex<ChunkIndex>>> {
        let handle = self
            .in_memory_chunk_index
            .get_or_init(|| async {
                Ok(Arc::new(Mutex::new(ChunkIndex::with_ceiling(
                    self.config.in_memory_ceiling_bytes,
                ))))
            })
            .await?;
        Ok(Arc::clone(handle))
    }

    /// Lazy-initialise the on-disk `PersistentChunkIndex` tier.
    async fn open_persistent_tier(&self) -> Result<Arc<PersistentChunkIndex>> {
        let handle = self
            .persistent_chunk_index
            .get_or_init(|| async {
                let path = self.config.local_chunk_index_path.clone();
                Ok(PersistentChunkIndex::open_shared(&path)?)
            })
            .await?;
        Ok(Arc::clone(handle))
    }
}

// Both indexes share the cache. SlateDB WAL table IDs are only unique within one DB.
const FILE_INDEX_CACHE_ID: u64 = 0;
const CHUNK_INDEX_CACHE_ID: u64 = 1;

async fn open_canonical_metadb(
    store: Arc<dyn ObjectStore>,
    path: ObjectPath,
    label: &'static str,
    cache: Arc<dyn slatedb::db_cache::DbCache>,
    cache_id: u64,
    config: &MetaDbEngineConfig,
    read_only: bool,
) -> Result<Db> {
    if read_only {
        let reader =
            Db::open_readonly_with_cache(store, path, label, cache, cache_id, config).await?;
        if let Err(error) = validate_metadb_format(&reader, label).await {
            reader.close().await?;
            return Err(error);
        }
        return Ok(reader);
    }

    let fresh = match Db::open_readonly_with_cache(
        Arc::clone(&store),
        path.clone(),
        label,
        Arc::clone(&cache),
        cache_id,
        config,
    )
    .await
    {
        Ok(reader) => {
            let validation = validate_metadb_format(&reader, label).await;
            reader.close().await?;
            validation?;
            false
        }
        Err(CrabError::MetaDb(MetaDbError::ReadOnlyUninitialized { .. })) => true,
        Err(error) => return Err(error),
    };

    let writer = Db::open_with_cache(store, path, label, cache, cache_id, config).await?;
    if fresh {
        let initialization = async {
            let format_key = key_codec::encode_system_key(key_codec::SYS_FORMAT_VERSION);
            match writer.get(&format_key).await? {
                Some(value) => validate_metadb_format_value(label, &value),
                None => {
                    let mut batch = slatedb::WriteBatch::new();
                    batch.put(format_key, METADB_FORMAT_VERSION.to_le_bytes());
                    writer.write(batch).await
                }
            }
        }
        .await;
        if let Err(error) = initialization {
            writer.close().await?;
            return Err(error);
        }
    }
    Ok(writer)
}

async fn validate_metadb_format(db: &Db, label: &'static str) -> Result<()> {
    let key = key_codec::encode_system_key(key_codec::SYS_FORMAT_VERSION);
    let Some(value) = db.get(&key).await? else {
        return Err(MetaDbError::UnsupportedFormat {
            db: label.to_owned(),
            found: None,
        }
        .into());
    };
    validate_metadb_format_value(label, &value)
}

fn validate_metadb_format_value(label: &'static str, value: &[u8]) -> Result<()> {
    let found = decode_u32_le_value(Some(value), label, key_codec::SYS_FORMAT_VERSION)?;
    if found != Some(METADB_FORMAT_VERSION) {
        return Err(MetaDbError::UnsupportedFormat {
            db: label.to_owned(),
            found,
        }
        .into());
    }
    Ok(())
}

/// Issue the four `sys:*` reads against `db` in parallel and stitch
/// the results into a [`SystemKeySnapshot`].
///
/// `db_label` is threaded through so decode errors point at the
/// logical database ("file_index_db" / "chunk_index_db") rather than
/// the generic `Db` wrapper. All four reads are independent, so
/// [`tokio::try_join!`] is the right fit — the first failure
/// short-circuits the others.
async fn read_system_keys(db: &Db, db_label: &'static str) -> Result<SystemKeySnapshot> {
    let fv_key = key_codec::encode_system_key(key_codec::SYS_FORMAT_VERSION);
    let ep_key = key_codec::encode_system_key(key_codec::SYS_EPOCH);
    let ca_key = key_codec::encode_system_key(key_codec::SYS_CREATED_AT);
    let gc_key = key_codec::encode_system_key(key_codec::SYS_GC_GENERATION);

    let (fv_raw, ep_raw, ca_raw, gc_raw) = tokio::try_join!(
        db.get(&fv_key),
        db.get(&ep_key),
        db.get(&ca_key),
        db.get(&gc_key),
    )?;

    debug!(
        db = db_label,
        format_version_present = fv_raw.is_some(),
        epoch_present = ep_raw.is_some(),
        created_at_present = ca_raw.is_some(),
        gc_generation_present = gc_raw.is_some(),
        "metadb: read sys:* snapshot"
    );

    Ok(SystemKeySnapshot {
        format_version: decode_u32_le_value(
            fv_raw.as_deref(),
            db_label,
            key_codec::SYS_FORMAT_VERSION,
        )?,
        epoch: decode_u64_le_value(ep_raw.as_deref(), db_label, key_codec::SYS_EPOCH)?,
        created_at_unix_ms: decode_u64_le_value(
            ca_raw.as_deref(),
            db_label,
            key_codec::SYS_CREATED_AT,
        )?,
        gc_generation: decode_u64_le_value(
            gc_raw.as_deref(),
            db_label,
            key_codec::SYS_GC_GENERATION,
        )?,
    })
}

/// Decode a raw `sys:*` value as a little-endian u32.
///
/// Returns `Ok(None)` on absence, `Ok(Some(n))` on a 4-byte value,
/// and [`MetaDbError::CorruptValue`] on any other length. `db` and
/// `key_name` are echoed back into the error payload so operators
/// can grep logs by database and key.
pub(crate) fn decode_u32_le_value(
    raw: Option<&[u8]>,
    db: &'static str,
    key_name: &str,
) -> Result<Option<u32>> {
    raw.map(|bytes| {
        value_codec::decode_u32_system_value(bytes)
            .map_err(|error| map_system_value_codec_error(error, db, key_name))
    })
    .transpose()
}

/// Decode a raw `sys:*` value as a little-endian u64. Mirrors
/// [`decode_u32_le_value`] for the eight-byte system keys
/// (`epoch`, `created_at`, `gc_generation`).
pub(crate) fn decode_u64_le_value(
    raw: Option<&[u8]>,
    db: &'static str,
    key_name: &str,
) -> Result<Option<u64>> {
    raw.map(|bytes| {
        value_codec::decode_u64_system_value(bytes)
            .map_err(|error| map_system_value_codec_error(error, db, key_name))
    })
    .transpose()
}

/// Decode a raw `sys:gc_generation` value as a u64 LE.
///
/// Returns `Ok(0)` when the key is absent (fresh database, GC never
/// ran). Returns [`MetaDbError::CorruptValue`] when the stored value
/// is not exactly 8 bytes.
fn decode_gc_generation_value(raw: Option<&[u8]>) -> Result<u64> {
    raw.map_or(Ok(0), |bytes| {
        value_codec::decode_gc_generation_value(bytes).map_err(|error| {
            map_system_value_codec_error(
                error,
                stores::chunk_index::DB_LABEL,
                key_codec::SYS_GC_GENERATION,
            )
        })
    })
}

fn map_system_value_codec_error(
    error: crab_metadata::error::MetadataError,
    db: &'static str,
    key_name: &str,
) -> crate::core::CrabError {
    match error {
        crab_metadata::error::MetadataError::CorruptObject { reason, .. } => {
            crate::core::error::MetaDbError::CorruptValue {
                db: String::from(db),
                key: format!("sys:{key_name}"),
                reason,
            }
            .into()
        }
        other => other.into(),
    }
}

#[cfg(test)]
mod tests;
