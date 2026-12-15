//! Thin wrapper over [`slatedb::Db`] / [`slatedb::DbReader`] exposing a
//! crab-native KV surface.
//!
//! One seam between the metadb module and the `slatedb` crate. Every
//! caller inside `metadata::metadb::*` talks to this type; the raw
//! SlateDB handles are never re-exported. The wrapper holds the handle
//! plus a static label ("file_index_db" or "chunk_index_db") so error
//! payloads and tracing spans can identify which logical database
//! failed without the caller needing to thread the name through.
//!
//! The surface is deliberately narrow: `open` / `open_readonly`, point
//! `get`, adaptive `get_batch`, a single `write(WriteBatch)`,
//! plus `flush` / `close` and a diagnostic `scan` for integrity
//! checks. Large same-keyspace batches use one ordered scan/merge because
//! SlateDB has no multi-get API; small or mixed-keyspace batches retain
//! bounded point reads.
//!
//! # Read-only vs read-write
//!
//! Opening a SlateDB in read-write mode fences any other writer
//! holding the same manifest. Hydrate, fsck, diff, and the `metadb
//! diagnose` / `doctor` surfaces only issue point reads, so they open
//! through [`Db::open_readonly`] which materialises a
//! [`slatedb::DbReader`] — no WAL writes, no fencing, so a concurrent
//! `crab push` keeps running uninterrupted. Write paths (push, gc,
//! metadb rebuild) keep using [`Db::open`] which hands back a full
//! writer handle.

use std::sync::Arc;

use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt};
use object_store::ObjectStore;
use object_store::path::Path as ObjectPath;
use slatedb::config::ScanOptions;
use slatedb::db_cache::DbCache;
use tracing::Instrument;

use crate::core::error::{CrabError, MetaDbError, Result};
use crate::core::metrics::Metrics;
use crate::metadata::metadb::MetaDbEngineConfig;

const GET_BATCH_CONCURRENCY: usize = 256;
const DENSE_BATCH_SCAN_THRESHOLD: usize = 16_384;
const DENSE_BATCH_MIN_HASH_PREFIX_SPAN: u32 = (u16::MAX as u32 + 1) / 4;
const DENSE_BATCH_SCAN_READ_AHEAD_BYTES: usize = 1024 * 1024;
pub(super) const DB_CACHE_CAPACITY_BYTES: u64 = 256 * 1024 * 1024;

pub(super) fn new_db_cache() -> Arc<dyn DbCache> {
    crab_metadata::slatedb_cache(DB_CACHE_CAPACITY_BYTES)
}

pub(crate) fn compactor_options(
    config: &MetaDbEngineConfig,
) -> Result<slatedb::config::CompactorOptions> {
    validate_engine_config(config)?;
    let threshold =
        usize::try_from(config.compaction_threshold).map_err(|_| CrabError::Configuration {
            key: "metadb compaction_threshold".to_owned(),
            origin: "value cannot be represented by SlateDB".to_owned(),
        })?;
    let defaults = slatedb::config::SizeTieredCompactionSchedulerOptions::default();
    let scheduler = slatedb::config::SizeTieredCompactionSchedulerOptions {
        min_compaction_sources: threshold,
        max_compaction_sources: defaults.max_compaction_sources.max(threshold),
        ..defaults
    };
    Ok(slatedb::config::CompactorOptions {
        scheduler_options: scheduler.into(),
        ..slatedb::config::CompactorOptions::default()
    })
}

pub(crate) fn filter_policies(
    config: &MetaDbEngineConfig,
) -> Result<Vec<Arc<dyn slatedb::FilterPolicy>>> {
    validate_engine_config(config)?;
    Ok(vec![Arc::new(slatedb::BloomFilterPolicy::new(
        config.bloom_bits_per_key,
    ))])
}

fn validate_engine_config(config: &MetaDbEngineConfig) -> Result<()> {
    for (key, value) in [
        (
            "compaction_threshold",
            u64::from(config.compaction_threshold),
        ),
        ("wal_flush_size", config.wal_flush_size),
        ("bloom_bits_per_key", u64::from(config.bloom_bits_per_key)),
    ] {
        if value == 0 {
            return Err(CrabError::Configuration {
                key: format!("metadb {key}"),
                origin: "value must be greater than zero".to_owned(),
            });
        }
    }
    usize::try_from(config.wal_flush_size).map_err(|_| CrabError::Configuration {
        key: "metadb wal_flush_size".to_owned(),
        origin: "value cannot be represented by SlateDB".to_owned(),
    })?;
    Ok(())
}

fn slatedb_settings(config: &MetaDbEngineConfig) -> Result<slatedb::config::Settings> {
    Ok(slatedb::config::Settings {
        // Crab owns explicit durability boundaries. Disabling SlateDB's
        // 100 ms timer prevents idle and post-commit batch work from
        // generating one WAL object per timer tick.
        flush_interval: None,
        l0_sst_size_bytes: usize::try_from(config.wal_flush_size).map_err(|_| {
            CrabError::Configuration {
                key: "metadb wal_flush_size".to_owned(),
                origin: "value cannot be represented by SlateDB".to_owned(),
            }
        })?,
        compactor_options: Some(compactor_options(config)?),
        ..slatedb::config::Settings::default()
    })
}

fn dense_batch_scan_options() -> ScanOptions {
    ScanOptions::default()
        .with_read_ahead_bytes(DENSE_BATCH_SCAN_READ_AHEAD_BYTES)
        .with_max_fetch_tasks(1)
        .with_cache_blocks(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatchLookupMode {
    Points,
    Scan,
}

impl BatchLookupMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Points => "points",
            Self::Scan => "scan",
        }
    }
}

#[derive(Debug)]
struct UniqueBatchKey {
    key: Bytes,
    input_indices: Vec<usize>,
}

#[derive(Debug)]
struct BatchLookupPlan {
    unique_keys: Vec<UniqueBatchKey>,
    mode: BatchLookupMode,
}

impl BatchLookupPlan {
    fn new(keys: &[Bytes]) -> Self {
        let mut indexed = keys
            .iter()
            .cloned()
            .enumerate()
            .map(|(index, key)| (key, index))
            .collect::<Vec<_>>();
        indexed.sort_unstable_by(|left, right| left.0.cmp(&right.0));

        let mut unique_keys: Vec<UniqueBatchKey> = Vec::with_capacity(indexed.len());
        for (key, input_index) in indexed {
            if let Some(last) = unique_keys.last_mut()
                && last.key == key
            {
                last.input_indices.push(input_index);
                continue;
            }
            unique_keys.push(UniqueBatchKey {
                key,
                input_indices: vec![input_index],
            });
        }

        let first = unique_keys.first().map(|entry| entry.key.as_ref());
        let fixed_record_family = first.is_some_and(|first| {
            first.len() >= 3
                && unique_keys.iter().all(|entry| {
                    entry.key.len() == first.len() && entry.key.first() == first.first()
                })
        });
        let hash_prefix_span = unique_keys
            .first()
            .zip(unique_keys.last())
            .filter(|_| fixed_record_family)
            .map(|(first, last)| {
                let first_prefix = u16::from_be_bytes([first.key[1], first.key[2]]) as u32;
                let last_prefix = u16::from_be_bytes([last.key[1], last.key[2]]) as u32;
                last_prefix.saturating_sub(first_prefix) + 1
            })
            .unwrap_or(0);
        let mode = if unique_keys.len() >= DENSE_BATCH_SCAN_THRESHOLD
            && hash_prefix_span >= DENSE_BATCH_MIN_HASH_PREFIX_SPAN
        {
            BatchLookupMode::Scan
        } else {
            BatchLookupMode::Points
        };

        Self { unique_keys, mode }
    }

    const fn mode(&self) -> BatchLookupMode {
        self.mode
    }
}

/// Which SlateDB interface a [`Db`] wraps.
///
/// Read-only handles use [`slatedb::DbReader`] which replays the
/// manifest through a checkpoint and therefore does not fence any
/// other writer. Attempting a `write` / `flush` on a read-only handle
/// fails fast with [`MetaDbError::ReadOnly`].
#[derive(Clone)]
enum Inner {
    /// Read-write handle. Fences other writers on the same path.
    Writer(Arc<slatedb::Db>),

    /// Read-only handle over a pinned checkpoint. Non-fencing.
    Reader(Arc<slatedb::DbReader>),
}

/// Heuristic: does this SlateDB error indicate that the database has
/// never been written (no manifest on object storage)?
///
/// SlateDB 0.12 surfaces this as `ErrorKind::Data` with a message
/// that mentions "latest transactional object (e.g. manifest)
/// version". Matching on the message is fragile but the public API
/// does not (yet) expose a dedicated kind for this case, and
/// swallowing the wrong `Data` error would mask real corruption, so
/// the match is intentionally tight.
fn is_manifest_missing(err: &slatedb::Error) -> bool {
    if !matches!(err.kind(), slatedb::ErrorKind::Data) {
        return false;
    }
    let msg = err.to_string();
    msg.contains("failed to find latest transactional object")
}

/// Crab-native wrapper over [`slatedb::Db`] or [`slatedb::DbReader`].
///
/// Cheap to clone via `Arc<Self>` — the inner handle is itself
/// reference-counted, so handing a store a fresh `Arc<Db>` costs one
/// atomic increment and shares the underlying WAL, block cache, and
/// background compactor (or, for readers, the checkpoint poller).
#[derive(Clone)]
pub struct Db {
    /// Writer or reader handle, selected at open time.
    inner: Inner,

    /// Session cache retained for identity checks and shared ownership.
    _cache: Arc<dyn DbCache>,

    /// Stable label used in error payloads and structured logs. One of
    /// `"file_index_db"` or `"chunk_index_db"` today.
    label: &'static str,

    /// Optional metrics sink. When populated, every `open`, `get`,
    /// `get_batch`, `write`, and `close` call bumps the corresponding
    /// `metadb_*` counter. Left `None` for unit tests that don't
    /// exercise the observability surface.
    metrics: Option<Arc<Metrics>>,
}

impl Db {
    /// Open (or create) a SlateDB instance at `path` on `store` in
    /// read-write mode.
    ///
    /// `label` is the logical name that will appear in every error
    /// variant produced by this instance — pick it carefully, callers
    /// grep logs by this string.
    ///
    /// Opening in read-write mode fences any other writer holding the
    /// same manifest. Use [`Self::open_readonly`] for surfaces that
    /// only issue point reads.
    pub async fn open(
        store: Arc<dyn ObjectStore>,
        path: ObjectPath,
        label: &'static str,
    ) -> Result<Self> {
        Self::open_with_cache(
            store,
            path,
            label,
            new_db_cache(),
            0,
            &MetaDbEngineConfig::default(),
        )
        .await
    }

    pub(super) async fn open_with_cache(
        store: Arc<dyn ObjectStore>,
        path: ObjectPath,
        label: &'static str,
        cache: Arc<dyn DbCache>,
        cache_id: u64,
        config: &MetaDbEngineConfig,
    ) -> Result<Self> {
        let span = tracing::debug_span!("metadb.open", db = label, path = %path, mode = "rw");
        let start = std::time::Instant::now();
        let settings = slatedb_settings(config)?;
        match slatedb::Db::builder(path.clone(), store)
            .with_settings(settings)
            .with_filter_policies(filter_policies(config)?)
            .with_db_cache(Arc::clone(&cache), cache_id)
            .build()
            .instrument(span.clone())
            .await
        {
            Ok(db) => {
                let _enter = span.enter();
                tracing::debug!(
                    db = label,
                    path = %path,
                    elapsed_ms = start.elapsed().as_millis() as u64,
                    "metadb: opened slatedb instance (read-write)"
                );
                Ok(Self {
                    inner: Inner::Writer(Arc::new(db)),
                    _cache: cache,
                    label,
                    metrics: None,
                })
            }
            Err(source) => Err(MetaDbError::Open {
                db: String::from(label),
                path: path.to_string(),
                source,
            }
            .into()),
        }
    }

    /// Open a read-only SlateDB view at `path` on `store`.
    ///
    /// Wraps [`slatedb::DbReader`], which reads through a pinned
    /// manifest checkpoint and never writes WAL records. Crucially,
    /// this does not fence other writers — a long-running `crab
    /// push` can keep writing while this handle serves hydrate,
    /// diff, fsck, or diagnose reads.
    ///
    /// The reader creates its own checkpoint on open and refreshes
    /// it periodically; [`Self::close`] cleans the checkpoint up.
    /// Writes through this handle fail fast with
    /// [`MetaDbError::ReadOnly`] — this is a programmer error and
    /// surfaces immediately rather than corrupting state.
    ///
    /// Returns [`MetaDbError::ReadOnlyUninitialized`] when the
    /// underlying database has never been written (no manifest on
    /// object storage). The read path uses this variant to treat a
    /// missing remote as "all lookups miss" rather than a hard
    /// failure — a freshly-cloned repo on a bucket whose
    /// `file_index_db` has never received a push is a legitimate
    /// state, not an error.
    pub async fn open_readonly(
        store: Arc<dyn ObjectStore>,
        path: ObjectPath,
        label: &'static str,
    ) -> Result<Self> {
        Self::open_readonly_with_cache(
            store,
            path,
            label,
            new_db_cache(),
            0,
            &MetaDbEngineConfig::default(),
        )
        .await
    }

    pub(super) async fn open_readonly_with_cache(
        store: Arc<dyn ObjectStore>,
        path: ObjectPath,
        label: &'static str,
        cache: Arc<dyn DbCache>,
        cache_id: u64,
        config: &MetaDbEngineConfig,
    ) -> Result<Self> {
        let span = tracing::debug_span!("metadb.open", db = label, path = %path, mode = "ro");
        let start = std::time::Instant::now();
        // `DbReader::builder` takes `P: Into<Path>`; our `ObjectPath`
        // value already satisfies that via the object_store re-export
        // slatedb uses. Clone the path so the error path below still
        // has the original to surface.
        match slatedb::DbReader::builder(path.clone(), store)
            .with_db_cache(Arc::clone(&cache), cache_id)
            .with_filter_policies(filter_policies(config)?)
            .build()
            .instrument(span.clone())
            .await
        {
            Ok(reader) => {
                let _enter = span.enter();
                tracing::debug!(
                    db = label,
                    path = %path,
                    elapsed_ms = start.elapsed().as_millis() as u64,
                    "metadb: opened slatedb reader (read-only)"
                );
                Ok(Self {
                    inner: Inner::Reader(Arc::new(reader)),
                    _cache: cache,
                    label,
                    metrics: None,
                })
            }
            Err(source) if is_manifest_missing(&source) => {
                // Fresh database: no manifest on object storage yet.
                // Surface a dedicated error so callers can map this
                // to "empty read" without having to string-match the
                // source chain.
                tracing::debug!(
                    db = label,
                    path = %path,
                    "metadb: read-only open against never-initialised database"
                );
                Err(MetaDbError::ReadOnlyUninitialized {
                    db: String::from(label),
                    path: path.to_string(),
                }
                .into())
            }
            Err(source) => Err(MetaDbError::Open {
                db: String::from(label),
                path: path.to_string(),
                source,
            }
            .into()),
        }
    }

    /// Attach a metrics sink to this handle (builder-style).
    ///
    /// All subsequent `get`, `get_batch`, `write`, and `close` calls
    /// bump the `metadb_*` counters. The open itself is already
    /// complete at this point, but the caller can bump the open
    /// counter explicitly via [`Metrics::inc_metadb_open_count`] once
    /// the handle is attached to a session.
    #[must_use]
    pub fn with_metrics(mut self, metrics: Arc<Metrics>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    /// Open a SlateDB instance with a metrics sink attached from the
    /// start. Bumps `metadb_open_count` on success so the counter
    /// reflects actual SlateDB opens, not just handle attachments.
    ///
    /// Equivalent to [`Self::open`] followed by
    /// [`Self::with_metrics`] but with the open counter bump folded
    /// in — use this when the caller already has an `Arc<Metrics>`
    /// available at open time.
    pub async fn open_with_metrics(
        store: Arc<dyn ObjectStore>,
        path: ObjectPath,
        label: &'static str,
        metrics: Arc<Metrics>,
    ) -> Result<Self> {
        let db = Self::open(store, path, label).await?;
        metrics.inc_metadb_open_count();
        Ok(db.with_metrics(metrics))
    }

    /// Open a read-only SlateDB instance with a metrics sink
    /// attached from the start. Sibling of [`Self::open_readonly`]
    /// that bumps `metadb_open_count` on success.
    pub async fn open_readonly_with_metrics(
        store: Arc<dyn ObjectStore>,
        path: ObjectPath,
        label: &'static str,
        metrics: Arc<Metrics>,
    ) -> Result<Self> {
        let db = Self::open_readonly(store, path, label).await?;
        metrics.inc_metadb_open_count();
        Ok(db.with_metrics(metrics))
    }

    /// Is this handle read-only?
    ///
    /// `true` for [`Self::open_readonly`] handles and their metrics
    /// sibling. Read-only handles reject `write` and `flush`.
    pub fn is_read_only(&self) -> bool {
        matches!(self.inner, Inner::Reader(_))
    }

    /// The logical name of this database.
    pub fn label(&self) -> &'static str {
        self.label
    }

    #[cfg(test)]
    pub(super) fn shares_cache_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self._cache, &other._cache)
    }

    /// Point lookup. Returns `Ok(None)` on a miss.
    ///
    /// Maps any SlateDB failure to [`MetaDbError::Read`] with this
    /// instance's label so the caller can tell which database produced
    /// the error without inspecting the source chain.
    pub async fn get(&self, key: &[u8]) -> Result<Option<Bytes>> {
        if let Some(m) = self.metrics.as_ref() {
            m.inc_metadb_get_count();
        }
        let span = tracing::trace_span!("metadb.get", db = self.label);
        let result = match &self.inner {
            Inner::Writer(db) => db.get(key).instrument(span).await,
            Inner::Reader(reader) => reader.get(key).instrument(span).await,
        }
        .map_err(|source| {
            CrabError::from(MetaDbError::Read {
                db: String::from(self.label),
                prefix: String::from("<content>"),
                source,
            })
        })?;
        if result.is_some()
            && let Some(m) = self.metrics.as_ref()
        {
            m.inc_metadb_get_hits();
        }
        Ok(result)
    }

    /// Adaptive stable-order batch lookup.
    ///
    /// Returns a `Vec` aligned with the input: `result[i]` corresponds
    /// to `keys[i]`. Duplicate keys are read once. Large batches in one
    /// fixed-width keyspace use an ordered range scan; other batches use
    /// bounded point reads. The first read error short-circuits.
    pub async fn get_batch(&self, keys: &[Bytes]) -> Result<Vec<Option<Bytes>>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(m) = self.metrics.as_ref() {
            m.inc_metadb_batch_get_count();
        }

        let plan = BatchLookupPlan::new(keys);
        let span = tracing::trace_span!(
            "metadb.get_batch",
            db = self.label,
            count = keys.len(),
            unique = plan.unique_keys.len(),
            mode = plan.mode().as_str()
        );
        let fetched = match plan.mode() {
            BatchLookupMode::Points => self.get_unique_points(&plan).instrument(span).await?,
            BatchLookupMode::Scan => self.scan_unique_keys(&plan).instrument(span).await?,
        };

        let mut results: Vec<Option<Bytes>> = vec![None; keys.len()];
        for (entry, value) in plan.unique_keys.iter().zip(fetched) {
            for &input_index in &entry.input_indices {
                results[input_index] = value.clone();
            }
        }

        Ok(results)
    }

    async fn get_unique_points(&self, plan: &BatchLookupPlan) -> Result<Vec<Option<Bytes>>> {
        let inner = self.inner.clone();
        let label = self.label;
        let keys = plan
            .unique_keys
            .iter()
            .map(|entry| entry.key.clone())
            .collect::<Vec<_>>();
        let concurrency = GET_BATCH_CONCURRENCY.min(keys.len()).max(1);
        let fetched: Vec<(usize, Option<Bytes>)> =
            futures_util::stream::iter(keys.into_iter().enumerate().map(|(index, key)| {
                let inner = inner.clone();
                async move {
                    let value = match &inner {
                        Inner::Writer(db) => db.get(key.as_ref()).await,
                        Inner::Reader(reader) => reader.get(key.as_ref()).await,
                    }
                    .map_err(|source| MetaDbError::Read {
                        db: String::from(label),
                        prefix: String::from("<content>"),
                        source,
                    })?;
                    Ok::<(usize, Option<Bytes>), CrabError>((index, value))
                }
            }))
            .buffer_unordered(concurrency)
            .try_collect()
            .await?;
        let mut values = vec![None; plan.unique_keys.len()];
        for (index, value) in fetched {
            values[index] = value;
        }
        Ok(values)
    }

    async fn scan_unique_keys(&self, plan: &BatchLookupPlan) -> Result<Vec<Option<Bytes>>> {
        let Some(first) = plan.unique_keys.first() else {
            return Ok(Vec::new());
        };
        let Some(last) = plan.unique_keys.last() else {
            return Ok(Vec::new());
        };
        let range = first.key.clone()..=last.key.clone();
        let options = dense_batch_scan_options();
        let mut rows = match &self.inner {
            Inner::Writer(db) => db.scan_with_options(range, &options).await,
            Inner::Reader(reader) => reader.scan_with_options(range, &options).await,
        }
        .map_err(|source| {
            CrabError::from(MetaDbError::Read {
                db: String::from(self.label),
                prefix: String::from("<batch-scan>"),
                source,
            })
        })?;

        let mut values = vec![None; plan.unique_keys.len()];
        let mut requested = 0usize;
        while requested < plan.unique_keys.len() {
            let Some(row) = rows.next().await.map_err(|source| {
                CrabError::from(MetaDbError::Read {
                    db: String::from(self.label),
                    prefix: String::from("<batch-scan>"),
                    source,
                })
            })?
            else {
                break;
            };

            while requested < plan.unique_keys.len()
                && plan.unique_keys[requested].key.as_ref() < row.key.as_ref()
            {
                requested += 1;
            }
            if requested == plan.unique_keys.len() {
                break;
            }
            if plan.unique_keys[requested].key == row.key {
                values[requested] = Some(row.value);
                requested += 1;
            }
        }
        Ok(values)
    }

    /// Commit a pre-built [`slatedb::WriteBatch`] atomically.
    ///
    /// Submit without awaiting durability, then explicitly flush the WAL before
    /// returning success. The session disables timer flushes, so awaiting a write
    /// handle first could wait for a flush this caller has not issued.
    /// Any failure is mapped to [`MetaDbError::Write`].
    ///
    /// Fails fast with [`MetaDbError::ReadOnly`] when called on a
    /// handle opened via [`Self::open_readonly`].
    pub async fn write(&self, batch: slatedb::WriteBatch) -> Result<()> {
        let db = match &self.inner {
            Inner::Writer(db) => Arc::clone(db),
            Inner::Reader(_) => {
                return Err(MetaDbError::ReadOnly {
                    db: String::from(self.label),
                    op: "write",
                }
                .into());
            }
        };
        let span = tracing::debug_span!("metadb.write", db = self.label);
        let start = std::time::Instant::now();
        if let Some(m) = self.metrics.as_ref() {
            m.inc_metadb_batch_write_count();
        }
        db.write(batch)
            .instrument(span.clone())
            .await
            .map_err(|source| {
                CrabError::from(MetaDbError::Write {
                    db: String::from(self.label),
                    source,
                })
            })?;
        let res = db.flush().await.map_err(|source| {
            CrabError::from(MetaDbError::Write {
                db: String::from(self.label),
                source,
            })
        });
        if res.is_ok() {
            if let Some(metrics) = self.metrics.as_ref() {
                metrics.inc_metadb_wal_flush_count();
            }
            let _enter = span.enter();
            tracing::trace!(
                db = self.label,
                elapsed_ms = start.elapsed().as_millis() as u64,
                "metadb: batch write committed"
            );
        }
        res
    }

    /// Flush any in-memory WAL segments to object storage.
    ///
    /// Read-only handles have no WAL to flush; `flush` on a read-only
    /// handle is a no-op that returns `Ok(())` rather than erroring.
    /// Treating it as a no-op keeps the session-level `flush_all`
    /// fan-out simple — callers don't have to branch on mode.
    pub async fn flush(&self) -> Result<()> {
        let db = match &self.inner {
            Inner::Writer(db) => Arc::clone(db),
            Inner::Reader(_) => return Ok(()),
        };
        db.flush().await.map_err(|source| {
            MetaDbError::Write {
                db: String::from(self.label),
                source,
            }
            .into()
        })
    }

    /// Flush the active memtable to object storage and release its entries.
    pub async fn flush_memtable(&self) -> Result<()> {
        let db = match &self.inner {
            Inner::Writer(db) => Arc::clone(db),
            Inner::Reader(_) => return Ok(()),
        };
        let result = db
            .flush_with_options(slatedb::config::FlushOptions {
                flush_type: slatedb::config::FlushType::MemTable,
            })
            .await
            .map_err(|source| {
                MetaDbError::Write {
                    db: String::from(self.label),
                    source,
                }
                .into()
            });
        if result.is_ok()
            && let Some(metrics) = self.metrics.as_ref()
        {
            metrics.inc_metadb_memtable_flush_count();
        }
        result
    }

    /// Full-range scan over all keys in the database.
    ///
    /// Returns a [`slatedb::DbIterator`] that yields `(key, value)`
    /// pairs in sorted order. Intended exclusively for diagnostic
    /// surfaces (`metadb diagnose --deep`, `fsck`) — production read
    /// paths use point lookups.
    ///
    /// The iterator holds references to in-memory tables and
    /// SSTables; callers should consume it promptly to avoid blocking
    /// compaction.
    pub async fn scan(&self) -> Result<slatedb::DbIterator> {
        let span = tracing::debug_span!("metadb.scan", db = self.label);
        let iter = match &self.inner {
            Inner::Writer(db) => db.scan(..).instrument(span).await,
            Inner::Reader(reader) => reader.scan(..).instrument(span).await,
        }
        .map_err(|source| {
            CrabError::from(MetaDbError::Read {
                db: String::from(self.label),
                prefix: String::from("<scan>"),
                source,
            })
        })?;
        Ok(iter)
    }

    /// Scan one ordered key prefix for a production generation lookup.
    ///
    /// Generation-pinned file/chunk records keep immutable history under a
    /// content-hash prefix. Point reads cannot select the newest record that
    /// is visible to an older manifest generation, so this is the one
    /// production exception to the point-only store surface.
    pub async fn scan_prefix(&self, prefix: &[u8]) -> Result<slatedb::DbIterator> {
        let span = tracing::trace_span!("metadb.scan_prefix", db = self.label);
        match &self.inner {
            Inner::Writer(db) => db.scan_prefix(prefix, ..).instrument(span).await,
            Inner::Reader(reader) => reader.scan_prefix(prefix, ..).instrument(span).await,
        }
        .map_err(|source| {
            CrabError::from(MetaDbError::Read {
                db: String::from(self.label),
                prefix: String::from("<committed-content>"),
                source,
            })
        })
    }

    /// Close the database cleanly.
    ///
    /// Idempotent at the crab layer — repeated calls against an
    /// already-closed SlateDB are mapped to [`MetaDbError::Close`]
    /// just like any other close failure; the session is expected to
    /// call this at most once via [`MetaDb::close_all`] anyway.
    ///
    /// For read-only handles this tears down the checkpoint poller
    /// and releases the reader's checkpoint on the manifest.
    pub async fn close(&self) -> Result<()> {
        let span = tracing::debug_span!("metadb.close", db = self.label);
        let start = std::time::Instant::now();
        let res: Result<()> = match &self.inner {
            Inner::Writer(db) => db.close().instrument(span.clone()).await.map_err(|source| {
                CrabError::from(MetaDbError::Close {
                    db: String::from(self.label),
                    source,
                })
            }),
            Inner::Reader(reader) => {
                reader
                    .close()
                    .instrument(span.clone())
                    .await
                    .map_err(|source| {
                        CrabError::from(MetaDbError::Close {
                            db: String::from(self.label),
                            source,
                        })
                    })
            }
        };
        if res.is_ok() {
            if let Some(m) = self.metrics.as_ref() {
                m.inc_metadb_close_count();
            }
            let _enter = span.enter();
            tracing::debug!(
                db = self.label,
                elapsed_ms = start.elapsed().as_millis() as u64,
                "metadb: closed slatedb instance"
            );
        }
        res
    }
}

#[cfg(test)]
#[path = "db_tests.rs"]
mod tests;
