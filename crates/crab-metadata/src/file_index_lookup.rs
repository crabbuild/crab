//! Snapshot-bound file/shard lookup over authenticated repository metadata.
//!
//! This Module owns the read Interface for `file_hash -> shard_hash` point
//! lookups. It does not own metadata writes, CLI error presentation, metrics,
//! or `MetaDb` session lifecycle.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use futures_util::stream;
use futures_util::{StreamExt, TryStreamExt};
use object_store::ObjectStore;
use object_store::path::Path as ObjectPath;

use crate::error::{MetadataError, Result};
use crate::key_codec::{decode_committed_file_key, encode_committed_content_prefix};
use crate::manifest_store::RepositorySnapshot;
use crate::value_codec::{CommittedFileRecord, decode_committed_file_record};
use crab_xet::xorb::format::MerkleHash;

const DB_LABEL: &str = "file_index_db";
const GET_BATCH_CONCURRENCY: usize = 256;
const SHARD_SEARCH_CONCURRENCY: usize = 4;
const MAX_VERIFIED_CATALOG_FILES: usize = 4096;
const MAX_VERIFIED_CATALOG_XORBS: usize = 4096;
static SHARD_SCANS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(SHARD_SEARCH_CONCURRENCY)));

/// Resource limits for one snapshot-bound file lookup session.
///
/// File count bounds each batch and the session's cached distinct files. Shard
/// visits count cumulatively, including bloom misses and failed scans. Each
/// visit reads at most one bounded body plus a 12-byte trailer and 4 KiB bloom;
/// transport retry limits remain owned by `Store`. At most four visits overlap
/// across all sessions in the process, including detached blocking parsers.
#[derive(Debug, Clone, Copy)]
pub struct FileIndexLookupLimits {
    pub max_files: usize,
    pub max_shard_visits: usize,
    pub max_shard_bytes: u64,
    pub max_recipe_entries: usize,
}

impl FileIndexLookupLimits {
    // Existing current-state readers keep their established batch/scan policy.
    const CURRENT_STATE: Self = Self {
        max_files: usize::MAX,
        max_shard_visits: usize::MAX,
        max_shard_bytes: crab_xet::shard_parse::MAX_SHARD_SIZE_BYTES as u64,
        max_recipe_entries: crab_xet::shard_parse::MAX_SHARD_CHUNK_ENTRIES,
    };
}

fn check_limit(value: usize, maximum: usize, resource: &'static str) -> Result<()> {
    if value > maximum {
        return Err(MetadataError::FileLookupLimit { resource, maximum });
    }
    Ok(())
}

fn file_index_path(repo_prefix: &str) -> String {
    format!("{}/file_index_db/", repo_prefix.trim_end_matches('/'))
}

fn is_manifest_missing(err: &slatedb::Error) -> bool {
    if !matches!(err.kind(), slatedb::ErrorKind::Data) {
        return false;
    }
    err.to_string()
        .contains("failed to find latest transactional object")
}

fn map_decode_error(key: &[u8], error: MetadataError) -> MetadataError {
    match error {
        MetadataError::CorruptObject { reason, .. } => MetadataError::CorruptObject {
            path: format!("{}:{}", DB_LABEL, hex_key(key)),
            reason,
        },
        other => other,
    }
}

fn hex_key(key: &[u8]) -> String {
    let mut out = String::with_capacity(key.len() * 2);
    for byte in key {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[derive(Debug, Clone)]
struct CommittedShardAnchor {
    generation: u64,
    shard_index_hash: MerkleHash,
    shards: HashSet<MerkleHash>,
}

impl CommittedShardAnchor {
    fn from_snapshot(snapshot: &RepositorySnapshot) -> Result<Option<Self>> {
        if snapshot.journal.shards.is_empty() {
            return Ok(None);
        }
        // Journal commits are visible before manifest compaction. Use the
        // effective inventory, not the older compacted manifest's shard root.
        let (generation, shard_index_hash) = if snapshot.journal.transactions.is_empty() {
            (
                snapshot.manifest.generation,
                snapshot.manifest.shard_index_hash.clone(),
            )
        } else {
            let generation = snapshot.manifest.generation.checked_add(1).ok_or_else(|| {
                MetadataError::Internal("manifest generation overflow".to_owned())
            })?;
            let (hash, _, _) =
                crate::manifests::compact_shard_index(generation, &snapshot.journal.shards)?;
            (generation, hash)
        };
        let shard_index_hash = if shard_index_hash.is_empty() {
            MerkleHash::default()
        } else {
            MerkleHash::from_hex(&shard_index_hash).map_err(|error| {
                MetadataError::CorruptObject {
                    path: "repository shard inventory".to_owned(),
                    reason: format!("invalid shard-index hash: {error}"),
                }
            })?
        };
        let shards = snapshot
            .journal
            .shards
            .iter()
            .map(|hash| {
                MerkleHash::from_hex(hash).map_err(|error| MetadataError::CorruptObject {
                    path: "repository shard inventory".to_owned(),
                    reason: format!("invalid shard hash: {error}"),
                })
            })
            .collect::<Result<HashSet<_>>>()?;
        Ok(Some(Self {
            generation,
            shard_index_hash,
            shards,
        }))
    }
}

#[derive(Debug, Default)]
struct FileLookupCache {
    found: HashMap<MerkleHash, ShardLocation>,
    missing: HashSet<MerkleHash>,
    xorb_sizes: HashMap<MerkleHash, u64>,
    shard_visits: usize,
}

/// Shard identity for a file and its encoded size when committed by a native catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShardLocation {
    pub hash: MerkleHash,
    pub encoded_size: Option<u64>,
}

impl ShardLocation {
    fn origin(hash: MerkleHash) -> Self {
        Self {
            hash,
            encoded_size: None,
        }
    }
}

fn validate_record(
    record: CommittedFileRecord,
    anchor: Option<&CommittedShardAnchor>,
) -> Option<CommittedFileRecord> {
    let anchor = anchor?;
    if record.committed_generation == 0
        || record.committed_generation > anchor.generation
        || !anchor.shards.contains(&record.shard_hash)
    {
        return None;
    }
    if record.committed_generation == anchor.generation
        && record.shard_index_hash != anchor.shard_index_hash
    {
        return None;
    }
    Some(record)
}

async fn lookup_committed_record(
    reader: &slatedb::DbReader,
    file_hash: MerkleHash,
    anchor: Option<&CommittedShardAnchor>,
) -> Result<Option<CommittedFileRecord>> {
    let prefix = encode_committed_content_prefix(&file_hash);
    let mut rows =
        reader
            .scan_prefix(&prefix, ..)
            .await
            .map_err(|source| MetadataError::SlateDbRead {
                db: DB_LABEL.to_owned(),
                source,
            })?;
    let mut selected = None;
    while let Some(row) = rows
        .next()
        .await
        .map_err(|source| MetadataError::SlateDbRead {
            db: DB_LABEL.to_owned(),
            source,
        })?
    {
        let (key_hash, key_generation) = decode_committed_file_key(&row.key)
            .map_err(|error| map_decode_error(&row.key, error))?;
        if key_hash != file_hash {
            return Err(MetadataError::CorruptObject {
                path: format!("{DB_LABEL}:{}", hex_key(&row.key)),
                reason: "committed file prefix scan returned a different file hash".to_owned(),
            });
        }
        let record = decode_committed_file_record(&row.value)
            .map_err(|error| map_decode_error(&row.key, error))?;
        if record.committed_generation != key_generation {
            return Err(MetadataError::CorruptObject {
                path: format!("{DB_LABEL}:{}", hex_key(&row.key)),
                reason: format!(
                    "key generation {key_generation} does not match value generation {}",
                    record.committed_generation
                ),
            });
        }
        if validate_record(record, anchor).is_some() {
            selected = Some(record);
        }
    }
    Ok(selected)
}

/// Read-only file-index lookup session for repo-scoped batches.
///
/// Current-state opens capture native catalog authority without writes. Explicit
/// snapshot constructors retain their caller's authority and owned reader cleanup.
pub struct FileIndexLookupSession {
    catalog: Option<Arc<crate::capsule_protocol::PointerCatalogLookup>>,
    reader: Option<Arc<slatedb::DbReader>>,
    anchor: Option<CommittedShardAnchor>,
    storage: crab_storage::Store,
    router: crab_storage::StoreLayout<crab_storage::Store>,
    parsers: tokio_util::task::TaskTracker,
    resolved_files: tokio::sync::Mutex<FileLookupCache>,
    limits: FileIndexLookupLimits,
}

impl FileIndexLookupSession {
    /// Look up canonical recipes from the caller's captured snapshot without writes.
    ///
    /// The snapshot must belong to this storage layout. This does not acquire
    /// GC protection or revalidate freshness; the operation owner supplies both.
    pub fn from_snapshot(
        router: crab_storage::StoreLayout<crab_storage::Store>,
        snapshot: &RepositorySnapshot,
    ) -> Result<Self> {
        let anchor = CommittedShardAnchor::from_snapshot(snapshot)?;
        Ok(Self::from_anchor(router, anchor))
    }

    fn from_anchor(
        router: crab_storage::StoreLayout<crab_storage::Store>,
        anchor: Option<CommittedShardAnchor>,
    ) -> Self {
        Self {
            catalog: None,
            reader: None,
            anchor,
            storage: router.store().clone(),
            router,
            parsers: tokio_util::task::TaskTracker::new(),
            resolved_files: tokio::sync::Mutex::new(FileLookupCache::default()),
            limits: FileIndexLookupLimits::CURRENT_STATE,
        }
    }

    /// Open acceleration against the caller's captured repository snapshot.
    ///
    /// The caller binds the snapshot to this layout and owns freshness and GC
    /// protection. Unscoped SlateDB readers may write checkpoints and must be
    /// closed; scoped stores retain the write-free canonical shard lookup.
    pub async fn open_from_snapshot(
        router: crab_storage::StoreLayout<crab_storage::Store>,
        snapshot: &RepositorySnapshot,
    ) -> Result<Self> {
        let mut session = Self::from_snapshot(router, snapshot)?;
        if session.storage.storage_scope().is_none() {
            session.open_acceleration().await?;
        }
        Ok(session)
    }

    /// Open a read-only lookup session for `repo_prefix`.
    ///
    /// An absent native root produces an empty session. Legacy manifests and
    /// acceleration indexes never supply current repository authority.
    pub async fn open(store: Arc<dyn ObjectStore>, repo_prefix: &str) -> Result<Self> {
        Self::open_current(crab_storage::Store::new(store), repo_prefix).await
    }

    /// Open a native lookup using the caller's scoped storage layout.
    ///
    /// Current-state lookup never opens SlateDB or writes reader checkpoints.
    pub async fn open_for_storage(store: &crab_storage::Store, repo_prefix: &str) -> Result<Self> {
        Self::open_current(store.clone(), repo_prefix).await
    }

    /// Bind canonical shard lookups to an already captured repository snapshot.
    ///
    /// The snapshot must come from `read_repository_snapshot` for this layout.
    /// Later manifests, journals and file-index rows cannot widen its inventory.
    /// This mode does not open SlateDB or write reader checkpoints; dropping a
    /// lookup cannot leak a reader. Callers must still verify pointer content,
    /// hold GC fences and recheck their publication base before committing.
    pub fn for_snapshot(
        router: &crab_storage::StoreLayout<crab_storage::Store>,
        snapshot: &crate::manifest_store::RepositorySnapshot,
        limits: FileIndexLookupLimits,
    ) -> Result<Self> {
        check_limit(
            snapshot.journal.shards.len(),
            limits.max_shard_visits,
            "shard visits",
        )?;
        let anchor = CommittedShardAnchor::from_snapshot(snapshot)?;
        Ok(Self {
            catalog: None,
            reader: None,
            anchor,
            storage: router.store().clone(),
            router: router.clone(),
            parsers: tokio_util::task::TaskTracker::new(),
            resolved_files: tokio::sync::Mutex::new(FileLookupCache::default()),
            limits,
        })
    }

    async fn for_shard_index(
        router: &crab_storage::StoreLayout<crab_storage::Store>,
        hash: &str,
        generation: u64,
        limits: FileIndexLookupLimits,
    ) -> Result<Self> {
        let anchor = if hash.is_empty() {
            None
        } else {
            let shard_index_hash = MerkleHash::from_hex(hash)
                .map_err(|source| std::io::Error::new(std::io::ErrorKind::InvalidData, source))?;
            let index = crate::segmented_store::read_index(
                router.store(),
                router,
                crate::segmented::SegmentKind::Shard,
                hash,
            )
            .await?;
            if index.total_records > limits.max_shard_visits as u64 {
                return Err(MetadataError::FileLookupLimit {
                    resource: "shard visits",
                    maximum: limits.max_shard_visits,
                });
            }
            let hashes: Vec<crate::segmented::ShardSegmentEntry> =
                crate::segmented_store::read_records_from_index(
                    router.store(),
                    router,
                    crate::segmented::SegmentKind::Shard,
                    hash,
                    index,
                    limits.max_shard_visits as u64,
                )
                .await?;
            let shards = hashes
                .iter()
                .map(|entry| {
                    MerkleHash::from_hex(&entry.shard_hash).map_err(|source| {
                        std::io::Error::new(std::io::ErrorKind::InvalidData, source).into()
                    })
                })
                .collect::<Result<HashSet<_>>>()?;
            Some(CommittedShardAnchor {
                generation,
                shard_index_hash,
                shards,
            })
        };
        Ok(Self {
            catalog: None,
            reader: None,
            anchor,
            storage: router.store().clone(),
            router: router.clone(),
            parsers: tokio_util::task::TaskTracker::new(),
            resolved_files: tokio::sync::Mutex::new(FileLookupCache::default()),
            limits,
        })
    }

    async fn open_current(storage: crab_storage::Store, repo_prefix: &str) -> Result<Self> {
        let router = crab_storage::StoreLayout::new(storage.clone(), repo_prefix.to_owned());
        let catalog = match crate::capsule_protocol::load_root(&router).await {
            Ok(root) => {
                crate::capsule_protocol::load_current_pointer_catalog_lookup(&router, &root).await?
            }
            Err(MetadataError::Storage {
                source: crab_storage::StorageError::NotFound { .. },
            }) => crate::capsule_protocol::PointerCatalogLookup::empty(
                crate::capsule_protocol::MAX_CATALOG_BYTES,
            ),
            Err(error) => return Err(error),
        };
        // Clean/filter helpers also use this opener. An absent native root must
        // not revive a legacy manifest or create acceleration-reader checkpoints.
        Ok(Self {
            catalog: Some(Arc::new(catalog)),
            reader: None,
            anchor: None,
            storage,
            router,
            parsers: tokio_util::task::TaskTracker::new(),
            resolved_files: tokio::sync::Mutex::new(FileLookupCache::default()),
            limits: FileIndexLookupLimits::CURRENT_STATE,
        })
    }

    async fn open_acceleration(&mut self) -> Result<()> {
        let path = file_index_path(self.router.repo_prefix());
        self.reader = match slatedb::DbReader::builder(
            ObjectPath::from(path.as_str()),
            Arc::clone(self.storage.inner()),
        )
        .with_db_cache(crate::default_slatedb_cache(), 0)
        .build()
        .await
        {
            Ok(reader) => Some(Arc::new(reader)),
            Err(source) if is_manifest_missing(&source) => None,
            Err(source) => {
                return Err(MetadataError::SlateDbOpen {
                    db: DB_LABEL.to_owned(),
                    path,
                    source,
                });
            }
        };
        Ok(())
    }

    /// Look up one file hash in the open session.
    pub async fn lookup(&self, file_hash: &MerkleHash) -> Result<Option<MerkleHash>> {
        Ok(self.lookup_shard(file_hash).await?.map(|shard| shard.hash))
    }

    /// Resolve one file's shard and any size authenticated by the selected catalog.
    pub async fn lookup_shard(&self, file_hash: &MerkleHash) -> Result<Option<ShardLocation>> {
        if self.catalog.is_some() {
            return Ok(self
                .lookup_shards_batch(&[*file_hash])
                .await?
                .into_iter()
                .next()
                .flatten());
        }
        if let Some(reader) = self.reader.as_ref()
            && let Some(record) =
                lookup_committed_record(reader, *file_hash, self.anchor.as_ref()).await?
        {
            return Ok(Some(ShardLocation::origin(record.shard_hash)));
        }
        Ok(self
            .manifest_scoped_lookup_batch(&[*file_hash])
            .await?
            .into_iter()
            .next()
            .flatten()
            .map(ShardLocation::origin))
    }

    /// Look up file hashes in one bounded-parallel batch.
    ///
    /// The output vector is aligned with the input slice.
    pub async fn lookup_batch(
        &self,
        file_hashes: &[MerkleHash],
    ) -> Result<Vec<Option<MerkleHash>>> {
        Ok(self
            .lookup_shards_batch(file_hashes)
            .await?
            .into_iter()
            .map(|shard| shard.map(|shard| shard.hash))
            .collect())
    }

    /// Resolve file shard identities and committed sizes in input order.
    pub async fn lookup_shards_batch(
        &self,
        file_hashes: &[MerkleHash],
    ) -> Result<Vec<Option<ShardLocation>>> {
        check_limit(file_hashes.len(), self.limits.max_files, "file queries")?;
        if file_hashes.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(lookup) = &self.catalog {
            return self.catalog_lookup_batch(lookup, file_hashes).await;
        }
        let records = self.lookup_committed_records_batch(file_hashes).await?;
        let mut out = records
            .into_iter()
            .map(|record| record.map(|record| ShardLocation::origin(record.shard_hash)))
            .collect::<Vec<_>>();
        let misses = out
            .iter()
            .enumerate()
            .filter_map(|(index, value)| value.is_none().then_some((index, file_hashes[index])))
            .collect::<Vec<_>>();
        if misses.is_empty() {
            return Ok(out);
        }
        let missing_hashes = misses.iter().map(|(_, hash)| *hash).collect::<Vec<_>>();
        let repaired = self.manifest_scoped_lookup_batch(&missing_hashes).await?;
        for ((index, _), shard_hash) in misses.into_iter().zip(repaired) {
            out[index] = shard_hash.map(ShardLocation::origin);
        }
        Ok(out)
    }

    async fn catalog_lookup_batch(
        &self,
        lookup: &crate::capsule_protocol::PointerCatalogLookup,
        hashes: &[MerkleHash],
    ) -> Result<Vec<Option<ShardLocation>>> {
        let mut output = vec![None; hashes.len()];
        let missing = {
            let cache = self.resolved_files.lock().await;
            hashes
                .iter()
                .enumerate()
                .filter_map(|(index, hash)| {
                    if let Some(shard) = cache.found.get(hash) {
                        output[index] = Some(*shard);
                        return None;
                    }
                    (!cache.missing.contains(hash)).then_some((index, *hash))
                })
                .collect::<Vec<_>>()
        };
        let keys = missing
            .iter()
            .map(|(_, hash)| hash.hex())
            .collect::<Vec<_>>();
        let cached_files = hashes.len() - missing.len();
        // Verified bindings belong to this immutable capture. Keep only the
        // small result, but admit every input and validate cold dependency closure.
        let selected = lookup
            .files_for_lookup(&self.storage, &keys, cached_files)
            .await?;
        for (index, hash) in &missing {
            output[*index] = selected
                .files()
                .get(&hash.hex())
                .map(|entry| {
                    let hash = MerkleHash::from_hex(entry.shard_hash()).map_err(|source| {
                        MetadataError::CorruptObject {
                            path: "capsule-protocol pointer catalog".to_owned(),
                            reason: format!("invalid shard hash {}: {source}", entry.shard_hash()),
                        }
                    })?;
                    let shard = selected.shards().get(entry.shard_hash()).ok_or_else(|| {
                        MetadataError::CorruptObject {
                            path: "capsule-protocol pointer catalog".to_owned(),
                            reason: "file binding has no authenticated shard descriptor".to_owned(),
                        }
                    })?;
                    Ok::<_, MetadataError>(ShardLocation {
                        hash,
                        encoded_size: Some(shard.encoded_size()),
                    })
                })
                .transpose()?;
        }
        if !missing.is_empty() {
            let xorb_sizes = selected
                .xorbs()
                .iter()
                .take(MAX_VERIFIED_CATALOG_XORBS)
                .map(|(key, entry)| {
                    let hash = MerkleHash::from_hex(key).map_err(|source| {
                        MetadataError::CorruptObject {
                            path: "capsule-protocol pointer catalog".to_owned(),
                            reason: format!("invalid xorb hash {key}: {source}"),
                        }
                    })?;
                    Ok((hash, entry.encoded_size()))
                })
                .collect::<Result<Vec<_>>>()?;
            let mut cache = self.resolved_files.lock().await;
            // Preserve bounded lengths from the authenticated dependency closure.
            // A missing size must not trigger another catalog traversal per xorb.
            if cache.xorb_sizes.len() + xorb_sizes.len() > MAX_VERIFIED_CATALOG_XORBS {
                cache.xorb_sizes.clear();
            }
            cache.xorb_sizes.extend(xorb_sizes);
            for (index, hash) in missing {
                if cache.found.contains_key(&hash) || cache.missing.contains(&hash) {
                    continue;
                }
                // Duplicate occurrences consume input budget, but retain one fact.
                if cache.found.len() + cache.missing.len() == MAX_VERIFIED_CATALOG_FILES {
                    cache.found.clear();
                    cache.missing.clear();
                }
                match output[index] {
                    Some(shard) => {
                        cache.found.insert(hash, shard);
                    }
                    None => {
                        cache.missing.insert(hash);
                    }
                }
            }
        }
        Ok(output)
    }

    /// Return only generation-pinned acceleration hits, without invoking the
    /// manifest-scoped correctness fallback.
    pub async fn lookup_committed_records_batch(
        &self,
        file_hashes: &[MerkleHash],
    ) -> Result<Vec<Option<CommittedFileRecord>>> {
        check_limit(file_hashes.len(), self.limits.max_files, "file queries")?;
        if file_hashes.is_empty() {
            return Ok(Vec::new());
        }
        let Some(reader) = self.reader.as_ref() else {
            return Ok(vec![None; file_hashes.len()]);
        };
        let anchor = self.anchor.clone();
        let concurrency = GET_BATCH_CONCURRENCY.min(file_hashes.len()).max(1);
        let fetched: Vec<(usize, Option<CommittedFileRecord>)> = stream::iter(
            file_hashes
                .iter()
                .copied()
                .enumerate()
                .map(|(index, file_hash)| {
                    let reader = Arc::clone(reader);
                    let anchor = anchor.clone();
                    async move {
                        lookup_committed_record(&reader, file_hash, anchor.as_ref())
                            .await
                            .map(|record| (index, record))
                    }
                }),
        )
        .buffer_unordered(concurrency)
        .try_collect()
        .await?;
        let mut out = vec![None; file_hashes.len()];
        for (index, record) in fetched {
            out[index] = record;
        }
        Ok(out)
    }

    async fn manifest_scoped_lookup_batch(
        &self,
        file_hashes: &[MerkleHash],
    ) -> Result<Vec<Option<MerkleHash>>> {
        check_limit(file_hashes.len(), self.limits.max_files, "file queries")?;
        let Some(anchor) = self.anchor.as_ref() else {
            return Ok(vec![None; file_hashes.len()]);
        };
        let mut cache = self.resolved_files.lock().await;
        let unresolved = file_hashes
            .iter()
            .filter(|file_hash| {
                !cache.found.contains_key(*file_hash) && !cache.missing.contains(*file_hash)
            })
            .copied()
            .collect::<HashSet<_>>();
        if !unresolved.is_empty() {
            let cached_files = cache.found.len().saturating_add(cache.missing.len());
            check_limit(
                unresolved.len(),
                self.limits.max_files.saturating_sub(cached_files),
                "uncached file queries",
            )?;
            check_limit(
                anchor.shards.len(),
                self.limits
                    .max_shard_visits
                    .saturating_sub(cache.shard_visits),
                "remaining shard visits",
            )?;
            // Reserve the whole scan before dispatch. Failed/cancelled scans
            // consume their reservation and cannot create cached absences.
            cache.shard_visits += anchor.shards.len();
            let mut batches = stream::iter(anchor.shards.iter().copied().map(|shard_hash| {
                let storage = self.storage.clone();
                let router = self.router.clone();
                let unresolved = unresolved.clone();
                async move {
                    // Admit before fetching a body. The blocking parser takes
                    // this permit so a dropped caller cannot free capacity early.
                    let permit = Arc::clone(&SHARD_SCANS)
                        .acquire_owned()
                        .await
                        .map_err(|source| MetadataError::FileLookupAdmission { source })?;
                    let path = router.shard_path(&shard_hash);
                    if crate::bloom_prefilter::check_shard_file_bloom_any(
                        &storage,
                        &path,
                        &unresolved,
                    )
                    .await?
                        == crate::bloom_prefilter::BloomCheck::DefinitelyAbsent
                    {
                        return Ok::<_, MetadataError>(Vec::new());
                    }
                    let (body, _) = storage
                        .get_with_etag_bounded(
                            &path,
                            self.limits
                                .max_shard_bytes
                                .min(crab_xet::shard_parse::MAX_SHARD_SIZE_BYTES as u64),
                        )
                        .await?;
                    spawn_shard_parse(
                        &self.parsers,
                        body,
                        path,
                        shard_hash,
                        unresolved,
                        self.limits.max_recipe_entries,
                        permit,
                    )
                    .await
                    .map_err(|source| MetadataError::FileLookupWorker { source })?
                }
            }))
            .buffer_unordered(SHARD_SEARCH_CONCURRENCY.min(anchor.shards.len()).max(1));
            // Publish results only after the complete scan succeeds. Choosing
            // the smallest shard hash makes duplicate recipes independent of
            // provider completion order without retaining every shard result.
            let mut found = HashMap::new();
            while let Some(batch) = batches.try_next().await? {
                for (file_hash, shard_hash) in batch {
                    found
                        .entry(file_hash)
                        .and_modify(|selected: &mut MerkleHash| {
                            *selected = (*selected).min(shard_hash)
                        })
                        .or_insert(shard_hash);
                }
            }
            cache.found.extend(
                found
                    .into_iter()
                    .map(|(file, shard)| (file, ShardLocation::origin(shard))),
            );
            for file_hash in &unresolved {
                if !cache.found.contains_key(file_hash) {
                    cache.missing.insert(*file_hash);
                }
            }
        }
        let repaired_files = file_hashes
            .iter()
            .filter(|file_hash| cache.found.contains_key(*file_hash))
            .count();
        // Canonical-only sessions intentionally skip the index; finding a file
        // there does not indicate broken acceleration that needs a rebuild.
        if repaired_files > 0 && self.reader.is_some() {
            tracing::warn!(
                repaired_files,
                generation = anchor.generation,
                "file-index miss resolved from a bounded manifest-scoped shard scan; run metadb rebuild"
            );
        }
        Ok(file_hashes
            .iter()
            .map(|file_hash| cache.found.get(file_hash).map(|shard| shard.hash))
            .collect())
    }

    /// Drain shard parsers and close the SlateDB reader opened by this session.
    pub async fn close(self) -> Result<()> {
        // Dropping a lookup future cannot stop blocking parsing. Keep its work
        // inside the session lifetime before releasing the operation owner.
        self.parsers.close();
        self.parsers.wait().await;
        let Some(reader) = self.reader else {
            return Ok(());
        };
        reader
            .close()
            .await
            .map_err(|source| MetadataError::SlateDbClose {
                db: DB_LABEL.to_owned(),
                source,
            })
    }
}

fn spawn_shard_parse(
    parsers: &tokio_util::task::TaskTracker,
    body: bytes::Bytes,
    path: ObjectPath,
    shard_hash: MerkleHash,
    requested: HashSet<MerkleHash>,
    max_recipe_entries: usize,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> tokio::task::JoinHandle<Result<Vec<(MerkleHash, MerkleHash)>>> {
    parsers.spawn_blocking(move || {
        let _permit = permit;
        if crab_xet::hash::compute_data_hash(&body) != shard_hash {
            return Err(MetadataError::CorruptObject {
                path: path.to_string(),
                reason: "manifest-scoped shard body hash mismatch".to_owned(),
            });
        }
        let recipes = crab_xet::shard_parse::extract_file_recipes_for_hashes_with_limit(
            &body,
            &requested,
            max_recipe_entries,
        )?;
        Ok(recipes
            .into_iter()
            .map(|recipe| (recipe.file_hash, shard_hash))
            .collect())
    })
}

enum LookupSource {
    Catalog {
        router: crab_storage::StoreLayout<crab_storage::Store>,
        lookup: Arc<crate::capsule_protocol::PointerCatalogLookup>,
    },
    Snapshot {
        router: crab_storage::StoreLayout<crab_storage::Store>,
        anchor: Option<CommittedShardAnchor>,
    },
    Current {
        store: crab_storage::Store,
        repo_prefix: String,
    },
    ShardIndex {
        router: crab_storage::StoreLayout<crab_storage::Store>,
        hash: String,
        generation: u64,
        limits: FileIndexLookupLimits,
    },
}

impl LookupSource {
    async fn open(&self) -> Result<FileIndexLookupSession> {
        match self {
            Self::Catalog { router, lookup } => Ok(FileIndexLookupSession {
                catalog: Some(Arc::clone(lookup)),
                reader: None,
                anchor: None,
                storage: router.store().clone(),
                router: router.clone(),
                parsers: tokio_util::task::TaskTracker::new(),
                resolved_files: tokio::sync::Mutex::new(FileLookupCache::default()),
                limits: FileIndexLookupLimits::CURRENT_STATE,
            }),
            Self::Snapshot { router, anchor } => Ok(FileIndexLookupSession::from_anchor(
                router.clone(),
                anchor.clone(),
            )),
            Self::Current { store, repo_prefix } => {
                FileIndexLookupSession::open_current(store.clone(), repo_prefix).await
            }
            Self::ShardIndex {
                router,
                hash,
                generation,
                limits,
            } => FileIndexLookupSession::for_shard_index(router, hash, *generation, *limits).await,
        }
    }
}

struct SharedFileIndexLookupInner {
    source: LookupSource,
    literals: tokio::sync::OnceCell<std::collections::BTreeMap<String, u64>>,
    session: tokio::sync::RwLock<tokio::sync::OnceCell<FileIndexLookupSession>>,
    closed: AtomicBool,
}

/// Cloneable, lazy file-index reader for one repo-scoped operation.
///
/// The first lookup initializes the selected source; later clones reuse that
/// session until the owner calls [`close`](Self::close).
#[derive(Clone)]
pub struct SharedFileIndexLookup {
    inner: Arc<SharedFileIndexLookupInner>,
}

impl SharedFileIndexLookup {
    /// Resolve files lazily from the caller's captured authenticated catalog roots.
    ///
    /// The caller retains these roots against GC. Lookups never open mutable
    /// metadata or widen to a later repository state; dependency errors stay errors.
    #[must_use]
    pub fn for_pointer_catalog(
        router: crab_storage::StoreLayout<crab_storage::Store>,
        lookup: impl Into<Arc<crate::capsule_protocol::PointerCatalogLookup>>,
    ) -> Self {
        Self {
            inner: Arc::new(SharedFileIndexLookupInner {
                source: LookupSource::Catalog {
                    router,
                    lookup: lookup.into(),
                },
                literals: tokio::sync::OnceCell::new(),
                session: tokio::sync::RwLock::new(tokio::sync::OnceCell::new()),
                closed: AtomicBool::new(false),
            }),
        }
    }

    /// Capture literal intent before synchronous consumers publish a read generation.
    ///
    /// The rows share this lookup's authenticated roots, paging budget and GC
    /// lifetime. Capture failure must keep the prior filesystem generation.
    pub async fn capture_literal_blobs(&self) -> Result<()> {
        if !matches!(
            self.inner.source,
            LookupSource::Catalog { .. } | LookupSource::Current { .. }
        ) {
            return Ok(());
        }
        let session = self.session().await?;
        self.inner
            .literals
            .get_or_try_init(|| async {
                match &session.catalog {
                    Some(catalog) => catalog.all_literals(&session.storage).await,
                    None => Ok(std::collections::BTreeMap::new()),
                }
            })
            .await?;
        Ok(())
    }

    /// Report literal-bearing captured views without exposing their directory.
    /// Catalog callers must capture first; unopened or closed authority is an error.
    pub fn has_literal_blobs(&self) -> Result<bool> {
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(MetadataError::Internal(
                "file-index lookup is closed".to_owned(),
            ));
        }
        if !matches!(
            self.inner.source,
            LookupSource::Catalog { .. } | LookupSource::Current { .. }
        ) {
            return Ok(false);
        }
        self.inner
            .literals
            .get()
            .map(|literals| !literals.is_empty())
            .ok_or_else(|| {
                MetadataError::Internal("literal Git intent was not captured".to_owned())
            })
    }

    /// Test exact Git literal evidence without storage I/O.
    ///
    /// Catalog consumers must call `capture_literal_blobs` before publishing
    /// their generation. Older manifest/shard-index sources carry no evidence.
    pub fn is_literal_blob(&self, oid: &str, size: u64) -> Result<bool> {
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(MetadataError::Internal(
                "file-index lookup is closed".to_owned(),
            ));
        }
        if !matches!(
            self.inner.source,
            LookupSource::Catalog { .. } | LookupSource::Current { .. }
        ) {
            return Ok(false);
        }
        let literals = self.inner.literals.get().ok_or_else(|| {
            MetadataError::Internal("literal Git intent was not captured".to_owned())
        })?;
        let Some(expected) = literals.get(oid) else {
            return Ok(false);
        };
        if *expected != size {
            return Err(MetadataError::Internal(
                "literal Git blob length differs from authenticated catalog".to_owned(),
            ));
        }
        Ok(true)
    }

    /// Share canonical lookups bound to a caller-captured repository snapshot.
    ///
    /// The caller owns layout binding, freshness and GC protection. This never
    /// opens current authority or creates SlateDB reader checkpoints.
    pub fn from_snapshot(
        router: crab_storage::StoreLayout<crab_storage::Store>,
        snapshot: &RepositorySnapshot,
    ) -> Result<Self> {
        let anchor = CommittedShardAnchor::from_snapshot(snapshot)?;
        Ok(Self {
            inner: Arc::new(SharedFileIndexLookupInner {
                source: LookupSource::Snapshot { router, anchor },
                literals: tokio::sync::OnceCell::new(),
                session: tokio::sync::RwLock::new(tokio::sync::OnceCell::new()),
                closed: AtomicBool::new(false),
            }),
        })
    }

    /// Lazily resolve files from one captured immutable shard-index root without writes.
    ///
    /// The caller must bind the root and generation to this repository layout
    /// and retain its content for the operation. No latest manifest or SlateDB
    /// reader is opened; all searches remain within the supplied finite limits.
    #[must_use]
    pub fn for_shard_index(
        router: crab_storage::StoreLayout<crab_storage::Store>,
        hash: String,
        generation: u64,
        limits: FileIndexLookupLimits,
    ) -> Self {
        Self {
            inner: Arc::new(SharedFileIndexLookupInner {
                source: LookupSource::ShardIndex {
                    router,
                    hash,
                    generation,
                    limits,
                },
                literals: tokio::sync::OnceCell::new(),
                session: tokio::sync::RwLock::new(tokio::sync::OnceCell::new()),
                closed: AtomicBool::new(false),
            }),
        }
    }

    /// Create a lazy lookup handle bound to one object store and repo.
    pub fn new(store: Arc<dyn ObjectStore>, repo_prefix: impl Into<String>) -> Self {
        Self::new_with_storage(crab_storage::Store::new(store), repo_prefix)
    }

    /// Create a lazy current-native lookup within the caller's storage scope.
    #[must_use]
    pub fn new_for_storage(store: &crab_storage::Store, repo_prefix: impl Into<String>) -> Self {
        Self::new_with_storage(store.clone(), repo_prefix)
    }

    fn new_with_storage(store: crab_storage::Store, repo_prefix: impl Into<String>) -> Self {
        Self {
            inner: Arc::new(SharedFileIndexLookupInner {
                source: LookupSource::Current {
                    store,
                    repo_prefix: repo_prefix.into(),
                },
                literals: tokio::sync::OnceCell::new(),
                session: tokio::sync::RwLock::new(tokio::sync::OnceCell::new()),
                closed: AtomicBool::new(false),
            }),
        }
    }

    /// Look up one file hash, opening the shared reader on first use.
    pub async fn lookup(&self, file_hash: &MerkleHash) -> Result<Option<MerkleHash>> {
        self.session().await?.lookup(file_hash).await
    }

    /// Resolve a shard and its committed size through the shared reader.
    pub async fn lookup_shard(&self, file_hash: &MerkleHash) -> Result<Option<ShardLocation>> {
        self.session().await?.lookup_shard(file_hash).await
    }

    /// Look up file hashes through the shared reader.
    ///
    /// The output vector is aligned with the input slice.
    pub async fn lookup_batch(
        &self,
        file_hashes: &[MerkleHash],
    ) -> Result<Vec<Option<MerkleHash>>> {
        if file_hashes.is_empty() {
            return Ok(Vec::new());
        }
        self.session().await?.lookup_batch(file_hashes).await
    }

    /// Resolve shared shard locations in input order.
    pub async fn lookup_shards_batch(
        &self,
        file_hashes: &[MerkleHash],
    ) -> Result<Vec<Option<ShardLocation>>> {
        if file_hashes.is_empty() {
            return Ok(Vec::new());
        }
        self.session().await?.lookup_shards_batch(file_hashes).await
    }

    /// Return an encoded size already authenticated by a file dependency lookup.
    /// An unopened or closed session and a cache miss return no size without storage I/O.
    pub async fn cached_xorb_encoded_size(&self, hash: &MerkleHash) -> Option<u64> {
        let guard = self.inner.session.read().await;
        if self.inner.closed.load(Ordering::Acquire) {
            return None;
        }
        let session = guard.get()?;
        session
            .resolved_files
            .lock()
            .await
            .xorb_sizes
            .get(hash)
            .copied()
    }

    async fn session(&self) -> Result<tokio::sync::RwLockReadGuard<'_, FileIndexLookupSession>> {
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(MetadataError::Internal(
                "file-index lookup used after close".to_owned(),
            ));
        }
        let guard = self.inner.session.read().await;
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(MetadataError::Internal(
                "file-index lookup used after close".to_owned(),
            ));
        }
        // Initialization serializes only opening the reader, not its first I/O.
        // Keep read access through lookup so close cannot take an active session.
        guard.get_or_try_init(|| self.inner.source.open()).await?;
        tokio::sync::RwLockReadGuard::try_map(guard, tokio::sync::OnceCell::get).map_err(|_| {
            MetadataError::Internal("file-index lookup session was not initialized".to_owned())
        })
    }

    /// Reject new nonempty lookups and close the reader after active reads finish.
    ///
    /// Other handle clones need not be dropped. Concurrent close calls wait for
    /// reader cleanup. Await this future through completion; dropping it does not
    /// perform asynchronous cleanup.
    pub async fn close(self) -> Result<()> {
        self.inner.closed.store(true, Ordering::Release);
        // Retain exclusive ownership through cleanup: another close must not
        // mistake an empty slot for a reader whose checkpoint is already gone.
        let mut guard = self.inner.session.write().await;
        let Some(session) = guard.take() else {
            return Ok(());
        };
        session.close().await
    }
}

/// Open a one-shot read-only file-index session, look up `file_hash`, and close
/// the session before returning.
pub async fn resolve_file_hash_to_shard(
    store: Arc<dyn ObjectStore>,
    repo_prefix: &str,
    file_hash: &MerkleHash,
) -> Result<Option<MerkleHash>> {
    let session = FileIndexLookupSession::open(store, repo_prefix).await?;
    let result = session.lookup(file_hash).await;
    if let Err(close_err) = session.close().await {
        tracing::warn!(
            error = %close_err,
            "file_index_lookup: SlateDB reader close failed after read"
        );
    }
    result
}

#[cfg(test)]
#[path = "file_index_lookup_catalog_tests.rs"]
mod catalog_tests;
#[cfg(test)]
#[path = "file_index_lookup_shared_tests.rs"]
mod shared_tests;
#[cfg(test)]
#[path = "file_index_lookup_snapshot_tests.rs"]
mod snapshot_tests;

#[cfg(test)]
#[path = "file_index_lookup_tests.rs"]
mod tests;
