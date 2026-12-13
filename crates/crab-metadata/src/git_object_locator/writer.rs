use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bytes::Bytes;
use crab_xet::hash::MerkleHash;
use futures_util::stream::{self, StreamExt, TryStreamExt};
use object_store::ObjectStore;
use object_store::path::Path as ObjectPath;
use slatedb::config::{
    CheckpointOptions, CheckpointScope, CompactorOptions, CompressionCodec,
    GarbageCollectorOptions, ScanOptions, Settings,
};
use tracing::{debug, warn};

use super::format::{
    LocatorMetadata, METADATA_KEY, OBJECT_FAMILY, ORDINAL_METADATA_FAMILY, PACK_BINDINGS_KEY,
    PACK_FAMILY, PACK_OBJECT_FAMILY, PACK_OBJECT_INDEX_MARKER_KEY, PACK_OBJECT_INDEX_MARKER_VALUE,
    PACK_OBJECT_INDEX_REBUILDING_VALUE, PACK_OBJECT_VALUE_LEN, StoredObjectLocation, coverage,
    decode_metadata, decode_object_key, decode_object_location, decode_pack_bindings,
    decode_pack_key, decode_pack_object_key, decode_pack_object_ordinal, decode_pack_record,
    encode_metadata, encode_object_location, encode_object_metadata, encode_pack_bindings,
    encode_pack_object_ordinal, encode_pack_record, object_key, ordinal_key, ordinal_metadata_key,
    pack_key, pack_object_key, pack_object_prefix, validate_location_for_pack,
};
use super::{
    GitLocatorCoverage, GitObjectCatalogIdentity, GitObjectCatalogStats, GitObjectLocatorEntry,
    GitObjectMetadata, GitObjectOrdinal, GitPackLocatorBinding, GitPackLocatorRecord,
    git_object_locator_path,
};
use crate::error::{MetadataError, Result};

const DB_LABEL: &str = "git_object_catalog_db";
const MAX_BATCH_ROWS: usize = 25_000;
const MAX_BATCH_LOGICAL_BYTES: usize = 2 * 1024 * 1024;
const LOCATOR_L0_SST_BYTES: usize = 64 * 1024 * 1024;
// The scheduler favors L0 until similarly sized sorted runs fill this fan-in.
// Bound both frontiers so frequent checkpoint flushes cannot accumulate dozens
// of runs while new L0 work continually takes the sole compaction slot.
const LOCATOR_L0_MAX_SSTS: usize = 16;
const LOCATOR_COMPACTION_TRIGGER_SSTS: usize = LOCATOR_L0_MAX_SSTS / 2;
const LOCATOR_COMPACTION_MAX_CONCURRENT: usize = 1;
const LOCATOR_COMPACTION_MAX_SUBCOMPACTIONS: usize = 1;
const LOCATOR_COMPACTION_MAX_FETCH_TASKS: usize = 4;
const LOCATOR_SCAN_READ_AHEAD_BYTES: usize = 16 * 1024 * 1024;
const LOCATOR_SCAN_FETCH_TASKS: usize = 8;
const LOCATOR_EXISTING_LOOKUP_CONCURRENCY: usize = 256;
// Each object now contributes an OID row, reverse-ordinal row, and metadata
// sidecar row. B-tree nodes and SlateDB bookkeeping make the in-memory rows
// materially larger than their 147 encoded bytes. This bound only starts
// maintenance early; the hard L0 limit remains authoritative.
const ESTIMATED_OBJECT_ROW_BYTES: u128 = 192;
const FIXED_PUBLICATION_SSTS: usize = 4;
// Amortize one directory scan over a normal fan-out while bounding the number
// of superseded locator generations. This cadence is cost policy, not safety.
const GC_GENERATION_INTERVAL: u64 = 32;
// A catalog scan is cheaper than one remote point lookup per object once a
// batch covers a meaningful fraction of the current ordinal universe. Keep
// small incremental pushes on the point-read path.
const BULK_ORDINAL_LOOKUP_FACTOR: u64 = 64;
// Small catalogs have fewer rows than the fixed SST/read-ahead overhead of a
// full scan. Keep their incremental writes on bounded OID point lookups.
const BULK_ORDINAL_LOOKUP_MIN_CATALOG_OBJECTS: u64 = 4_096;
// A point lookup can touch one index/data block in every active SST. When a
// publication covers enough of the catalog, one ordered scan is cheaper and
// keeps incremental repair from multiplying object-store reads by SST fan-out.
const EXISTING_LOOKUP_SCAN_MIN_SSTS: u64 = 4;
const EXISTING_LOOKUP_SCAN_CATALOG_COST_DIVISOR: u64 = 2;
const EXISTING_LOOKUP_SCAN_SMALL_CATALOG_MAX_OBJECTS: u64 = 4_096;
const EXISTING_LOOKUP_SCAN_SMALL_CATALOG_RATIO: u64 = 4;
const RETIRED_CHECKPOINT_LIFETIME: std::time::Duration =
    std::time::Duration::from_secs(2 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExistingObject {
    ordinal: GitObjectOrdinal,
    pack_slot: u64,
    metadata: GitObjectMetadata,
}

// Existing rows are read-mostly during repack. Keep the repository-sized base
// compact and mutate it in place; overlays hold only new OIDs and deletions.
#[derive(Debug, Default)]
struct ExistingOrdinalIndex {
    base: Vec<([u8; 20], ExistingObject)>,
    updates: HashMap<[u8; 20], ExistingObject>,
    removed: HashSet<[u8; 20]>,
}

impl ExistingOrdinalIndex {
    fn from_sorted_entries(entries: Vec<([u8; 20], ExistingObject)>) -> Self {
        Self {
            base: entries,
            updates: HashMap::new(),
            removed: HashSet::new(),
        }
    }

    fn get(&self, oid: &[u8; 20]) -> Option<ExistingObject> {
        if let Some(object) = self.updates.get(oid) {
            return Some(*object);
        }
        if self.removed.contains(oid) {
            return None;
        }
        self.base
            .binary_search_by_key(oid, |(existing, _)| *existing)
            .ok()
            .map(|index| self.base[index].1)
    }

    fn insert(&mut self, oid: [u8; 20], object: ExistingObject) {
        self.removed.remove(&oid);
        if let Ok(index) = self
            .base
            .binary_search_by_key(&oid, |(existing, _)| *existing)
        {
            self.base[index].1 = object;
        } else {
            self.updates.insert(oid, object);
        }
    }

    fn remove(&mut self, oid: &[u8; 20]) {
        self.updates.remove(oid);
        if self
            .base
            .binary_search_by_key(oid, |(existing, _)| *existing)
            .is_ok()
        {
            self.removed.insert(*oid);
        }
    }

    fn len(&self) -> usize {
        self.base
            .len()
            .saturating_add(self.updates.len())
            .saturating_sub(self.removed.len())
    }
}

/// Counts produced by one stale-locator sweep.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct LocatorSweepStats {
    /// Object rows examined.
    pub object_rows_scanned: u64,
    /// Object rows deleted because their pack slot is not retained.
    pub object_rows_deleted: u64,
    /// Pack rows examined.
    pub pack_rows_scanned: u64,
    /// Pack rows deleted because their slot is not retained.
    pub pack_rows_deleted: u64,
}

/// Counts produced by one locator writer session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LocatorWriteStats {
    /// Object rows submitted to SlateDB.
    pub object_rows_written: u64,
    /// Approximate logical key and value bytes submitted.
    pub logical_bytes_written: u64,
    /// Explicit object/memtable flushes completed.
    pub flushes: u64,
    /// Whether this session durably advanced exact inventory coverage.
    pub coverage_updated: bool,
}

/// Exclusive writer for the compact Git object locator.
pub struct GitObjectLocatorWriter {
    db: slatedb::Db,
    path: String,
    repo_prefix: String,
    store: Arc<dyn ObjectStore>,
    initial_coverage: Option<GitLocatorCoverage>,
    metadata: LocatorMetadata,
    bindings: HashMap<u64, GitPackLocatorRecord>,
    empty_catalog_binding: Option<u64>,
    replacement_ordinals: Option<HashMap<[u8; 20], ExistingObject>>,
    existing_ordinals: Option<ExistingOrdinalIndex>,
    ordinal_lookup_candidates: u64,
    pack_membership_index_ready: bool,
    rebuild_remaining_rows: Option<HashMap<u64, u64>>,
    catalog_dirty: bool,
    checkpoint_required: bool,
    stats: LocatorWriteStats,
    writes_durable: bool,
}

impl GitObjectLocatorWriter {
    /// Open the compact locator and require its exact format metadata.
    pub async fn open(store: Arc<dyn ObjectStore>, repo_prefix: &str) -> Result<Self> {
        Self::open_with_settings(store, repo_prefix, locator_settings(true)).await
    }

    /// Open a bounded publication writer, starting compaction only under L0 pressure.
    ///
    /// `planned_object_rows` must bound the object rows the caller may submit;
    /// large plans also select the in-memory existing-ordinal lookup before
    /// the first pack is written.
    pub async fn open_for_publication(
        store: Arc<dyn ObjectStore>,
        repo_prefix: &str,
        planned_object_rows: u64,
    ) -> Result<Self> {
        let path = git_object_locator_path(repo_prefix);
        let compact =
            locator_compaction_required(&path, Arc::clone(&store), planned_object_rows).await?;
        let mut writer =
            Self::open_with_settings(store, repo_prefix, locator_settings(compact)).await?;
        // The owner already knows the total uncovered inventory it will write.
        // Seed the lookup policy before the first pack so a large rebind does
        // not spend its initial batches on one remote point read per object.
        writer.ordinal_lookup_candidates = planned_object_rows;
        Ok(writer)
    }

    /// Open a bounded publication writer without starting a compactor.
    ///
    /// Latency-sensitive readers use this for a small coverage repair. The
    /// repository owner remains responsible for geometric locator maintenance.
    pub async fn open_for_incremental_publication(
        store: Arc<dyn ObjectStore>,
        repo_prefix: &str,
    ) -> Result<Self> {
        Self::open_with_settings(store, repo_prefix, locator_settings(false)).await
    }

    /// Open a writer for a coverage-only update without starting a compactor.
    ///
    /// The caller must already have proved that the current pack inventory is
    /// unchanged. This keeps a generation-only owner pass from waiting for a
    /// repository-sized locator compaction when no object rows will be written.
    pub async fn open_for_coverage_update(
        store: Arc<dyn ObjectStore>,
        repo_prefix: &str,
    ) -> Result<Self> {
        Self::open_with_settings(store, repo_prefix, locator_settings(false)).await
    }

    async fn open_with_settings(
        store: Arc<dyn ObjectStore>,
        repo_prefix: &str,
        settings: Settings,
    ) -> Result<Self> {
        let path = git_object_locator_path(repo_prefix);
        let db = slatedb::Db::builder(ObjectPath::from(path.as_str()), Arc::clone(&store))
            .with_settings(settings)
            // Publication writes each row once and stale-row cleanup performs
            // one sequential scan. Caching that scan in SlateDB's default
            // 640 MiB block/metadata cache only inflates writer RSS.
            .with_db_cache_disabled()
            .build()
            .await
            .map_err(|source| MetadataError::SlateDbOpen {
                db: DB_LABEL.to_owned(),
                path: path.clone(),
                source,
            })?;

        let open_result = Self::load_or_initialize(db, path, repo_prefix.to_owned(), store).await;
        match open_result {
            Ok(writer) => Ok(writer),
            Err((db, operation)) => close_after_error(db, operation).await,
        }
    }

    async fn load_or_initialize(
        db: slatedb::Db,
        path: String,
        repo_prefix: String,
        store: Arc<dyn ObjectStore>,
    ) -> std::result::Result<Self, (slatedb::Db, MetadataError)> {
        let value = match db.get(METADATA_KEY).await {
            Ok(value) => value,
            Err(source) => {
                return Err((
                    db,
                    MetadataError::SlateDbRead {
                        db: DB_LABEL.to_owned(),
                        source,
                    },
                ));
            }
        };

        let metadata = if let Some(value) = value {
            let Some(metadata) = decode_metadata(&value) else {
                return Err((db, corrupt("metadata", "invalid compact locator metadata")));
            };
            metadata
        } else {
            match database_is_empty(&db).await {
                Ok(true) => {}
                Ok(false) => {
                    return Err((
                        db,
                        corrupt("metadata", "locator rows exist without format metadata"),
                    ));
                }
                Err(error) => return Err((db, error)),
            }
            let metadata = LocatorMetadata::empty();
            let mut batch = metadata_batch(metadata);
            batch.put(PACK_OBJECT_INDEX_MARKER_KEY, PACK_OBJECT_INDEX_MARKER_VALUE);
            if let Err(error) = write_batch(&db, batch, "initialize compact locator metadata").await
            {
                return Err((db, error));
            }
            metadata
        };

        let bindings = match load_bindings(&db, metadata).await {
            Ok(bindings) => bindings,
            Err(error) => return Err((db, error)),
        };
        let pack_membership_index_ready = match db.get(PACK_OBJECT_INDEX_MARKER_KEY).await {
            Ok(Some(value)) if value.as_ref() == PACK_OBJECT_INDEX_MARKER_VALUE => true,
            Ok(Some(value)) if value.as_ref() == PACK_OBJECT_INDEX_REBUILDING_VALUE => false,
            Ok(Some(_)) => {
                return Err((
                    db,
                    corrupt(
                        "pack-object-index",
                        "invalid compact locator pack membership marker",
                    ),
                ));
            }
            // Marker-less empty databases predate the derived index and are
            // safe because they have no bindings or canonical object rows.
            // A populated marker-less catalog must rebuild before a sweep.
            Ok(None) => metadata.next_object_ordinal == 0 && bindings.is_empty(),
            Err(source) => {
                return Err((
                    db,
                    MetadataError::SlateDbRead {
                        db: DB_LABEL.to_owned(),
                        source,
                    },
                ));
            }
        };
        let catalog_dirty = metadata.identity.map_or_else(
            || metadata.next_object_ordinal != 0 || !bindings.is_empty(),
            |identity| {
                identity.object_count != metadata.next_object_ordinal
                    || bindings
                        .values()
                        .any(|record| record.committed_generation > identity.generation)
            },
        );
        let checkpoint_required = if catalog_dirty {
            false
        } else if let Some(identity) = metadata.identity {
            match catalog_checkpoint_marker_exists(&store, &repo_prefix, identity).await {
                Ok(present) => !present,
                Err(error) => return Err((db, error)),
            }
        } else {
            false
        };
        Ok(Self {
            db,
            path,
            repo_prefix,
            store,
            initial_coverage: coverage(metadata),
            metadata,
            bindings,
            empty_catalog_binding: None,
            replacement_ordinals: None,
            existing_ordinals: None,
            ordinal_lookup_candidates: 0,
            pack_membership_index_ready,
            rebuild_remaining_rows: None,
            catalog_dirty,
            checkpoint_required,
            stats: LocatorWriteStats::default(),
            // The first metadata batch can share the first binding or
            // coverage flush; no reader checkpoint exists before that point.
            writes_durable: false,
        })
    }

    /// Return the last fully published manifest inventory, if any.
    #[must_use]
    pub fn coverage(&self) -> Option<GitLocatorCoverage> {
        coverage(self.metadata)
    }

    /// Return the exact immutable identity of the latest published catalog.
    #[must_use]
    pub fn catalog_identity(&self) -> Option<GitObjectCatalogIdentity> {
        self.metadata.identity
    }

    /// Return active layer and checkpoint facts without listing object-store keys.
    pub async fn catalog_stats(&self) -> Result<GitObjectCatalogStats> {
        let admin = slatedb::admin::AdminBuilder::new(
            ObjectPath::from(self.path.as_str()),
            Arc::clone(&self.store),
        )
        .build();
        let manifest = admin
            .read_manifest(None)
            .await
            .map_err(read_error)?
            .ok_or_else(|| corrupt("manifest", "Git object catalog manifest is missing"))?;
        let l0 = manifest.l0();
        let compacted = manifest.compacted();
        Ok(GitObjectCatalogStats {
            object_count: self
                .metadata
                .identity
                .map_or(0, |identity| identity.object_count),
            active_layers: u64::try_from(l0.len().saturating_add(compacted.len()))
                .unwrap_or(u64::MAX),
            active_ssts: u64::try_from(
                l0.len().saturating_add(
                    compacted
                        .iter()
                        .map(|run| run.sst_views().len())
                        .sum::<usize>(),
                ),
            )
            .unwrap_or(u64::MAX),
            active_bytes: l0
                .iter()
                .map(|sst| sst.estimate_size())
                .chain(compacted.iter().map(|run| run.estimate_size()))
                .fold(0_u64, u64::saturating_add),
            checkpoints: u64::try_from(manifest.checkpoints().len()).unwrap_or(u64::MAX),
        })
    }

    /// Return whether this session crossed the bounded garbage-collection cadence.
    #[must_use]
    pub fn maintenance_due(&self) -> bool {
        locator_gc_due(self.initial_coverage, coverage(self.metadata))
    }

    /// Return whether this binding's object rows belong to exact published coverage.
    ///
    /// Bindings created by an interrupted newer publication remain durable, but
    /// their rows must be rebuilt until this writer advances coverage.
    #[must_use]
    pub fn binding_has_covered_objects(&self, binding: GitPackLocatorBinding) -> bool {
        self.bindings.get(&binding.pack_slot) == Some(&binding.record)
            && self
                .metadata
                .identity
                .is_some_and(|coverage| binding.record.committed_generation <= coverage.generation)
    }

    /// Durably bind immutable packs to monotonic non-zero slots.
    pub async fn bind_packs(
        &mut self,
        packs: &[GitPackLocatorRecord],
    ) -> Result<Vec<GitPackLocatorBinding>> {
        let by_pack_id: HashMap<_, _> = self
            .bindings
            .iter()
            .map(|(slot, record)| (record.pack_id, (*slot, *record)))
            .collect();
        let mut seen = HashSet::with_capacity(packs.len());
        let mut results = Vec::with_capacity(packs.len());
        let mut additions = Vec::new();
        let mut next_pack_slot = self.metadata.next_pack_slot;

        for pack in packs {
            validate_pack_record(*pack)?;
            if !seen.insert(pack.pack_id) {
                return Err(MetadataError::Internal(
                    "Git locator pack binding request contains a duplicate pack".to_owned(),
                ));
            }
            if let Some((pack_slot, existing)) = by_pack_id.get(&pack.pack_id) {
                if existing.object_count != pack.object_count
                    || existing.pack_size != pack.pack_size
                {
                    return Err(MetadataError::Internal(
                        "Git locator pack identity is already bound to different physical facts"
                            .to_owned(),
                    ));
                }
                results.push(GitPackLocatorBinding {
                    pack_slot: *pack_slot,
                    record: *existing,
                });
                continue;
            }
            let pack_slot = next_pack_slot;
            next_pack_slot = next_pack_slot.checked_add(1).ok_or_else(|| {
                MetadataError::Internal("Git locator pack slots are exhausted".to_owned())
            })?;
            let binding = GitPackLocatorBinding {
                pack_slot,
                record: *pack,
            };
            additions.push(binding);
            results.push(binding);
        }

        if additions.is_empty() {
            return Ok(results);
        }

        let new_metadata = LocatorMetadata {
            next_pack_slot,
            next_object_ordinal: self.metadata.next_object_ordinal,
            identity: self.metadata.identity,
        };
        let mut batch = metadata_batch(new_metadata);
        batch.delete(PACK_BINDINGS_KEY);
        for binding in &additions {
            let key = pack_key(binding.pack_slot).ok_or_else(|| {
                MetadataError::Internal("Git locator allocated pack slot zero".to_owned())
            })?;
            batch.put(key, encode_pack_record(binding.record));
        }
        write_batch(&self.db, batch, "bind compact locator packs").await?;
        flush(&self.db).await?;

        self.metadata = new_metadata;
        self.catalog_dirty = true;
        self.checkpoint_required = true;
        self.stats.flushes = self.stats.flushes.saturating_add(1);
        self.writes_durable = true;
        for binding in additions {
            self.bindings.insert(binding.pack_slot, binding.record);
        }
        if self.metadata.next_object_ordinal == 0 && results.len() == 1 {
            self.empty_catalog_binding = results.first().map(|binding| binding.pack_slot);
        }
        Ok(results)
    }

    /// Write bounded current object rows for one previously bound pack.
    pub async fn write_locations(
        &mut self,
        binding: GitPackLocatorBinding,
        entries: &[GitObjectLocatorEntry],
    ) -> Result<()> {
        self.write_locations_inner(binding, entries, None).await
    }

    /// Write object rows without rebinding OIDs whose current pack remains canonical.
    ///
    /// `retained_slots` must be the complete pack-slot set for the target inventory.
    /// Every submitted entry still counts toward rebuild coverage, including a
    /// duplicate whose previously selected retained location wins.
    pub async fn write_locations_preserving_retained(
        &mut self,
        binding: GitPackLocatorBinding,
        entries: &[GitObjectLocatorEntry],
        retained_slots: &HashSet<u64>,
    ) -> Result<()> {
        self.write_locations_inner(binding, entries, Some(retained_slots))
            .await
    }

    async fn write_locations_inner(
        &mut self,
        binding: GitPackLocatorBinding,
        entries: &[GitObjectLocatorEntry],
        retained_slots: Option<&HashSet<u64>>,
    ) -> Result<()> {
        if self.bindings.get(&binding.pack_slot) != Some(&binding.record) {
            return Err(MetadataError::Internal(
                "Git locator object rows reference an unbound pack slot".to_owned(),
            ));
        }

        let entry_count = u64::try_from(entries.len()).map_err(|_| {
            MetadataError::Internal("Git locator object batch is too large".to_owned())
        })?;
        if let Some(remaining) = &self.rebuild_remaining_rows {
            let expected = remaining.get(&binding.pack_slot).ok_or_else(|| {
                MetadataError::Internal(
                    "Git locator rebuild received an object batch for an unplanned pack".to_owned(),
                )
            })?;
            if entry_count > *expected {
                return Err(MetadataError::Internal(
                    "Git locator rebuild received more objects than the pack index reports"
                        .to_owned(),
                ));
            }
        }

        self.prepare_ordinal_lookup(entries.len()).await?;
        let skip_existing_lookup = self.existing_ordinals.is_some()
            || self.replacement_ordinals.is_some()
            || self.empty_catalog_binding == Some(binding.pack_slot);
        let existing_objects = if skip_existing_lookup {
            vec![None; entries.len()]
        } else {
            self.lookup_existing_objects(entries).await?
        };

        let mut batch = slatedb::WriteBatch::new();
        let mut batch_rows = 0_usize;
        let mut batch_bytes = 0_usize;
        let mut submitted = HashSet::with_capacity(entries.len());
        for (entry_index, entry) in entries.iter().enumerate() {
            if !submitted.insert(entry.oid) {
                return Err(MetadataError::Internal(
                    "Git locator object batch contains a duplicate OID".to_owned(),
                ));
            }
            if !validate_location_for_pack(entry.location, binding.record.pack_size) {
                return Err(MetadataError::Internal(
                    "Git locator object range falls outside its bound pack".to_owned(),
                ));
            }
            if entry.metadata.delta_base_oid == Some(entry.oid) {
                return Err(MetadataError::Internal(
                    "Git locator object cannot use itself as a delta base".to_owned(),
                ));
            }
            let key = object_key(&entry.oid);
            let existing_object = self
                .replacement_ordinals
                .as_ref()
                .and_then(|ordinals| ordinals.get(&entry.oid).copied());
            let existing_object = existing_object.or_else(|| {
                self.existing_ordinals
                    .as_ref()
                    .and_then(|ordinals| ordinals.get(&entry.oid))
            });
            let existing_object = existing_object.or(existing_objects[entry_index]);
            if existing_object.is_some_and(|existing| {
                existing.pack_slot != binding.pack_slot
                    && retained_slots.is_some_and(|slots| slots.contains(&existing.pack_slot))
            }) {
                continue;
            }
            let (ordinal, previous_object) = match existing_object {
                Some(existing) => (existing.ordinal, Some(existing)),
                None => (self.allocate_ordinal()?, None),
            };
            // A repack changes the physical location but not the OID's
            // logical facts. Preserve facts already proven by the covered
            // catalog so owner maintenance need not download the whole new
            // pack merely to recover object kinds.
            let mut metadata = Self::merge_object_metadata(
                previous_object.map(|object| object.metadata),
                entry.metadata,
            );
            if retained_slots.is_some() {
                // Delta identity describes this physical pack entry. Catalog
                // evidence must clear it when a self-contained alias wins.
                metadata.delta_base_oid = entry.metadata.delta_base_oid;
            }
            let object = ExistingObject {
                ordinal,
                pack_slot: binding.pack_slot,
                metadata,
            };
            if let Some(previous) = previous_object
                && previous.pack_slot != binding.pack_slot
            {
                batch.delete(
                    pack_object_key(previous.pack_slot, &entry.oid).ok_or_else(|| {
                        corrupt("pack-object-index", "object row has an invalid pack slot")
                    })?,
                );
            }
            if let Some(ordinals) = &mut self.replacement_ordinals {
                ordinals.insert(entry.oid, object);
            }
            if let Some(ordinals) = &mut self.existing_ordinals {
                ordinals.insert(entry.oid, object);
            }
            let value = encode_object_location(StoredObjectLocation {
                ordinal,
                pack_slot: binding.pack_slot,
                pack_offset: entry.location.pack_offset,
                entry_len: entry.location.entry_len,
                crc32: entry.location.crc32,
                metadata,
            });
            batch.put(key, value);
            batch.put(ordinal_key(ordinal), entry.oid);
            let pack_object_key =
                pack_object_key(binding.pack_slot, &entry.oid).ok_or_else(|| {
                    corrupt("pack-object-index", "object row has an invalid pack slot")
                })?;
            batch.put(pack_object_key, encode_pack_object_ordinal(ordinal));
            let metadata_key = ordinal_metadata_key(ordinal);
            let metadata_value = encode_object_metadata(metadata);
            batch.put(metadata_key, metadata_value);
            batch_rows += 1;
            batch_bytes += key.len()
                + value.len()
                + ordinal_key(ordinal).len()
                + entry.oid.len()
                + pack_object_key.len()
                + PACK_OBJECT_VALUE_LEN
                + metadata_key.len()
                + metadata_value.len();
            if batch_rows >= MAX_BATCH_ROWS || batch_bytes >= MAX_BATCH_LOGICAL_BYTES {
                if self.pack_membership_index_ready {
                    batch.put(PACK_OBJECT_INDEX_MARKER_KEY, PACK_OBJECT_INDEX_MARKER_VALUE);
                }
                batch.put(METADATA_KEY, encode_metadata(self.metadata));
                write_batch(&self.db, batch, "write compact locator objects").await?;
                self.record_object_batch(batch_rows, batch_bytes);
                batch = slatedb::WriteBatch::new();
                batch_rows = 0;
                batch_bytes = 0;
            }
        }
        if batch_rows != 0 {
            if self.pack_membership_index_ready {
                batch.put(PACK_OBJECT_INDEX_MARKER_KEY, PACK_OBJECT_INDEX_MARKER_VALUE);
            }
            batch.put(METADATA_KEY, encode_metadata(self.metadata));
            write_batch(&self.db, batch, "write compact locator objects").await?;
            self.record_object_batch(batch_rows, batch_bytes);
        }
        if !entries.is_empty() {
            self.catalog_dirty = true;
            self.checkpoint_required = true;
        }
        if let Some(remaining) = &mut self.rebuild_remaining_rows {
            let count = remaining.get_mut(&binding.pack_slot).ok_or_else(|| {
                MetadataError::Internal(
                    "Git locator rebuild received an object batch for an unplanned pack".to_owned(),
                )
            })?;
            *count = count.saturating_sub(entry_count);
        }
        Ok(())
    }

    async fn lookup_existing_objects(
        &self,
        entries: &[GitObjectLocatorEntry],
    ) -> Result<Vec<Option<ExistingObject>>> {
        if self.should_scan_existing_objects(entries.len()) {
            if let Some(existing) = self.lookup_existing_objects_by_scan(entries).await? {
                return Ok(existing);
            }
            debug!(
                locator_lookup_mode = "exact_fallback",
                requested_objects = entries.len(),
                catalog_objects = self.metadata.next_object_ordinal,
                active_ssts = active_sst_count(&self.db),
                "compact Git locator scan exceeded its row bound"
            );
        }
        // Move owned keys into each async lookup. Borrowing iterator entries
        // here prevents the writer future from satisfying Tokio's Send bound.
        let keys = entries
            .iter()
            .map(|entry| object_key(&entry.oid))
            .collect::<Vec<_>>();
        let fetched = stream::iter(keys.into_iter().enumerate().map(|(index, key)| {
            let db = &self.db;
            async move {
                db.get(key)
                    .await
                    .map(|value| (index, value))
                    .map_err(read_error)
            }
        }))
        .buffer_unordered(LOCATOR_EXISTING_LOOKUP_CONCURRENCY)
        .try_collect::<Vec<_>>()
        .await?;
        let mut existing = vec![None; entries.len()];
        for (index, value) in fetched {
            existing[index] = match value {
                None => None,
                Some(value) => Some(decode_existing_object(&value)?),
            };
        }
        Ok(existing)
    }

    fn should_scan_existing_objects(&self, requested_objects: usize) -> bool {
        should_scan_existing_objects(
            requested_objects,
            self.metadata.next_object_ordinal,
            active_sst_count(&self.db),
        )
    }

    async fn lookup_existing_objects_by_scan(
        &self,
        entries: &[GitObjectLocatorEntry],
    ) -> Result<Option<Vec<Option<ExistingObject>>>> {
        let mut requested = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.oid, index))
            .collect::<Vec<_>>();
        requested.sort_unstable_by_key(|(oid, _)| *oid);
        let Some((first_oid, _)) = requested.first() else {
            return Ok(Some(Vec::new()));
        };
        let last_oid = requested
            .last()
            .map(|(oid, _)| oid)
            .ok_or_else(|| MetadataError::Internal("locator scan lost its request".to_owned()))?;
        let row_limit = usize::try_from(self.metadata.next_object_ordinal).unwrap_or(usize::MAX);
        let options = slatedb::config::ScanOptions::default()
            .with_read_ahead_bytes(LOCATOR_SCAN_READ_AHEAD_BYTES)
            .with_max_fetch_tasks(LOCATOR_SCAN_FETCH_TASKS);
        let mut rows = self
            .db
            .scan_prefix_with_options(
                [OBJECT_FAMILY],
                first_oid.as_slice()..=last_oid.as_slice(),
                &options,
            )
            .await
            .map_err(read_error)?;
        let mut existing = vec![None; entries.len()];
        let mut request_index = 0_usize;
        let mut rows_scanned = 0_usize;
        while let Some(row) = rows.next().await.map_err(read_error)? {
            rows_scanned = rows_scanned.saturating_add(1);
            if rows_scanned > row_limit {
                return Ok(None);
            }
            let oid = decode_object_key(&row.key)
                .ok_or_else(|| corrupt("object", "invalid compact locator object key"))?;
            while requested
                .get(request_index)
                .is_some_and(|(requested_oid, _)| *requested_oid < oid)
            {
                request_index += 1;
            }
            while requested
                .get(request_index)
                .is_some_and(|(requested_oid, _)| *requested_oid == oid)
            {
                let (_, output_index) = requested[request_index];
                existing[output_index] = Some(decode_existing_object(&row.value)?);
                request_index += 1;
            }
            if request_index == requested.len() {
                break;
            }
        }
        debug!(
            locator_lookup_mode = "scan",
            requested_objects = entries.len(),
            rows_scanned,
            catalog_objects = self.metadata.next_object_ordinal,
            active_ssts = active_sst_count(&self.db),
            "compact Git locator existing-object scan completed"
        );
        Ok(Some(existing))
    }

    async fn prepare_ordinal_lookup(&mut self, entry_count: usize) -> Result<()> {
        if self.replacement_ordinals.is_some() || self.existing_ordinals.is_some() {
            return Ok(());
        }
        self.ordinal_lookup_candidates = self
            .ordinal_lookup_candidates
            .saturating_add(u64::try_from(entry_count).unwrap_or(u64::MAX));
        let current_objects = self.metadata.next_object_ordinal;
        if current_objects == 0 {
            self.existing_ordinals = Some(ExistingOrdinalIndex::default());
        } else if should_load_existing_ordinals(current_objects, self.ordinal_lookup_candidates) {
            self.load_existing_ordinals().await?;
        }
        Ok(())
    }

    async fn load_existing_ordinals(&mut self) -> Result<()> {
        if self.existing_ordinals.is_some() {
            return Ok(());
        }
        let started = std::time::Instant::now();
        let options = slatedb::config::ScanOptions::default()
            .with_read_ahead_bytes(LOCATOR_SCAN_READ_AHEAD_BYTES)
            .with_max_fetch_tasks(LOCATOR_SCAN_FETCH_TASKS);
        let mut rows = self
            .db
            .scan_prefix_with_options([OBJECT_FAMILY], .., &options)
            .await
            .map_err(read_error)?;
        let mut ordinals = Vec::new();
        while let Some(row) = rows.next().await.map_err(read_error)? {
            let oid = decode_object_key(&row.key)
                .ok_or_else(|| corrupt("object", "invalid compact locator object key"))?;
            let location = decode_object_location(&row.value)
                .ok_or_else(|| corrupt("object", "invalid compact locator object location"))?;
            if u64::from(location.ordinal) >= self.metadata.next_object_ordinal {
                return Err(corrupt(
                    "object",
                    "compact locator object ordinal exceeds catalog metadata",
                ));
            }
            ordinals.push((
                oid,
                ExistingObject {
                    ordinal: location.ordinal,
                    pack_slot: location.pack_slot,
                    metadata: location.metadata,
                },
            ));
        }
        ordinals.sort_unstable_by_key(|(oid, _)| *oid);
        if ordinals.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(corrupt(
                "object",
                "compact locator contains duplicate object rows",
            ));
        }
        self.existing_ordinals = Some(ExistingOrdinalIndex::from_sorted_entries(ordinals));
        tracing::debug!(
            locator_existing_objects = self
                .existing_ordinals
                .as_ref()
                .map_or(0, ExistingOrdinalIndex::len),
            locator_existing_objects_ms = started.elapsed().as_millis() as u64,
            "loaded existing Git locator ordinals"
        );
        Ok(())
    }

    fn allocate_ordinal(&mut self) -> Result<GitObjectOrdinal> {
        if self.metadata.next_object_ordinal >= u64::from(GitObjectOrdinal::MAX) {
            return Err(MetadataError::Internal(
                "Git object catalog ordinals are exhausted".to_owned(),
            ));
        }
        let ordinal =
            GitObjectOrdinal::try_from(self.metadata.next_object_ordinal).map_err(|_| {
                MetadataError::Internal("Git object catalog ordinals are exhausted".to_owned())
            })?;
        self.metadata.next_object_ordinal = self
            .metadata
            .next_object_ordinal
            .checked_add(1)
            .ok_or_else(|| {
                MetadataError::Internal("Git object catalog ordinals are exhausted".to_owned())
            })?;
        self.catalog_dirty = true;
        self.checkpoint_required = true;
        Ok(ordinal)
    }

    fn merge_object_metadata(
        existing: Option<GitObjectMetadata>,
        incoming: GitObjectMetadata,
    ) -> GitObjectMetadata {
        let existing = existing.unwrap_or_default();
        GitObjectMetadata {
            kind: incoming.kind.or(existing.kind),
            logical_size: incoming.logical_size.or(existing.logical_size),
            delta_base_oid: incoming.delta_base_oid.or(existing.delta_base_oid),
        }
    }

    /// Replace the current object/ordinal universe while retaining pack slots.
    ///
    /// Historical checkpoints retain the prior universe. The caller must
    /// rewrite every current pack before advancing coverage.
    pub async fn replace_object_catalog(&mut self, retained_slots: &HashSet<u64>) -> Result<()> {
        let mut rebuild_remaining_rows = HashMap::with_capacity(retained_slots.len());
        for slot in retained_slots {
            if *slot == 0 {
                return Err(MetadataError::Internal(
                    "Git locator rebuild retained an invalid pack slot".to_owned(),
                ));
            }
            let record = self.bindings.get(slot).ok_or_else(|| {
                MetadataError::Internal(
                    "Git locator rebuild retained an unbound pack slot".to_owned(),
                )
            })?;
            rebuild_remaining_rows.insert(*slot, record.object_count);
        }
        for family in [
            OBJECT_FAMILY,
            super::format::ORDINAL_FAMILY,
            ORDINAL_METADATA_FAMILY,
            PACK_OBJECT_FAMILY,
        ] {
            let mut rows = self
                .db
                .scan_prefix([family], ..)
                .await
                .map_err(read_error)?;
            let mut batch = slatedb::WriteBatch::new();
            let mut batch_rows = 0usize;
            while let Some(row) = rows.next().await.map_err(read_error)? {
                batch.delete(row.key);
                batch_rows += 1;
                if batch_rows == MAX_BATCH_ROWS {
                    write_batch(&self.db, batch, "replace Git object catalog").await?;
                    batch = slatedb::WriteBatch::new();
                    batch_rows = 0;
                    self.writes_durable = false;
                }
            }
            if batch_rows != 0 {
                write_batch(&self.db, batch, "replace Git object catalog").await?;
                self.writes_durable = false;
            }
        }
        self.metadata.next_object_ordinal = 0;
        self.metadata.identity = None;
        self.catalog_dirty = true;
        let mut reset = metadata_batch(self.metadata);
        reset.delete(PACK_BINDINGS_KEY);
        reset.put(
            PACK_OBJECT_INDEX_MARKER_KEY,
            PACK_OBJECT_INDEX_REBUILDING_VALUE,
        );
        write_batch(&self.db, reset, "reset Git object catalog metadata").await?;
        self.writes_durable = false;
        self.flush_objects().await?;
        self.empty_catalog_binding = None;
        self.replacement_ordinals = Some(HashMap::new());
        self.existing_ordinals = None;
        self.ordinal_lookup_candidates = 0;
        self.pack_membership_index_ready = false;
        self.rebuild_remaining_rows = Some(rebuild_remaining_rows);
        Ok(())
    }

    /// Mark a fully replayed object catalog's derived membership index ready.
    pub async fn complete_object_catalog_rebuild(&mut self) -> Result<()> {
        let Some(remaining) = &self.rebuild_remaining_rows else {
            if self.pack_membership_index_ready {
                return Ok(());
            }
            return Err(MetadataError::Internal(
                "Git locator rebuild completion was not planned".to_owned(),
            ));
        };
        if let Some((slot, count)) = remaining
            .iter()
            .find_map(|(slot, count)| (*count != 0).then_some((*slot, *count)))
        {
            return Err(MetadataError::Internal(format!(
                "Git locator rebuild is missing {count} objects for pack slot {slot}"
            )));
        }
        let mut marker = slatedb::WriteBatch::new();
        marker.put(PACK_OBJECT_INDEX_MARKER_KEY, PACK_OBJECT_INDEX_MARKER_VALUE);
        write_batch(
            &self.db,
            marker,
            "mark rebuilt compact locator pack membership index",
        )
        .await?;
        self.writes_durable = false;
        self.flush_objects().await?;
        self.pack_membership_index_ready = true;
        self.rebuild_remaining_rows = None;
        Ok(())
    }

    /// Make all submitted object rows durable in object storage.
    pub async fn flush_objects(&mut self) -> Result<()> {
        if self.writes_durable {
            return Ok(());
        }
        flush(&self.db).await?;
        self.stats.flushes = self.stats.flushes.saturating_add(1);
        self.writes_durable = true;
        Ok(())
    }

    /// Delete rows whose pack slots are absent from canonical inventory.
    ///
    /// A complete membership index makes the object work proportional to stale
    /// rows; a marker-less historical catalog is rebuilt once before sweeping.
    pub async fn sweep_unreferenced(
        &mut self,
        retained_slots: &HashSet<u64>,
    ) -> Result<LocatorSweepStats> {
        if retained_slots
            .iter()
            .any(|slot| *slot == 0 || !self.bindings.contains_key(slot))
        {
            return Err(MetadataError::Internal(
                "Git locator sweep retained an invalid pack slot".to_owned(),
            ));
        }
        let mut stale_slots = self
            .bindings
            .keys()
            .filter(|slot| !retained_slots.contains(slot))
            .copied()
            .collect::<Vec<_>>();
        stale_slots.sort_unstable();
        if stale_slots.is_empty() && self.pack_membership_index_ready {
            return Ok(LocatorSweepStats::default());
        }

        let mut stats = if self.pack_membership_index_ready {
            self.sweep_stale_pack_membership(&stale_slots).await?
        } else {
            self.rebuild_pack_membership_and_sweep(retained_slots)
                .await?
        };
        stats.pack_rows_scanned = u64::try_from(stale_slots.len()).unwrap_or(u64::MAX);
        stats.pack_rows_deleted = stats.pack_rows_scanned;

        let mut deletes = slatedb::WriteBatch::new();
        for slot in &stale_slots {
            deletes.delete(
                pack_key(*slot)
                    .ok_or_else(|| corrupt("pack", "stale locator pack slot is invalid"))?,
            );
        }
        if !stale_slots.is_empty() {
            deletes.delete(PACK_BINDINGS_KEY);
            write_batch(&self.db, deletes, "sweep compact locator packs").await?;
            self.writes_durable = false;
            self.catalog_dirty = true;
            self.checkpoint_required = true;
        }
        self.flush_objects().await?;
        for slot in stale_slots {
            self.bindings.remove(&slot);
        }
        Ok(stats)
    }

    async fn sweep_stale_pack_membership(
        &mut self,
        stale_slots: &[u64],
    ) -> Result<LocatorSweepStats> {
        let mut stats = LocatorSweepStats::default();
        let mut deletes = slatedb::WriteBatch::new();
        let mut delete_count = 0_usize;
        for slot in stale_slots {
            let prefix = pack_object_prefix(*slot).ok_or_else(|| {
                corrupt("pack-object-index", "stale locator pack slot is invalid")
            })?;
            let options = ScanOptions::default()
                .with_read_ahead_bytes(LOCATOR_SCAN_READ_AHEAD_BYTES)
                .with_max_fetch_tasks(LOCATOR_SCAN_FETCH_TASKS);
            let mut rows = self
                .db
                .scan_prefix_with_options(prefix, .., &options)
                .await
                .map_err(read_error)?;
            while let Some(row) = rows.next().await.map_err(read_error)? {
                stats.object_rows_scanned = stats.object_rows_scanned.saturating_add(1);
                let (row_slot, oid) = decode_pack_object_key(&row.key).ok_or_else(|| {
                    corrupt(
                        "pack-object-index",
                        "invalid compact locator pack membership key",
                    )
                })?;
                let ordinal = decode_pack_object_ordinal(&row.value).ok_or_else(|| {
                    corrupt(
                        "pack-object-index",
                        "invalid compact locator pack membership ordinal",
                    )
                })?;
                if row_slot != *slot {
                    return Err(corrupt(
                        "pack-object-index",
                        "pack membership row crossed its slot prefix",
                    ));
                }
                let delete_object = if let Some(ordinals) = &self.existing_ordinals {
                    let Some(current) = ordinals.get(&oid) else {
                        return Err(corrupt(
                            "pack-object-index",
                            "pack membership row has no canonical object row",
                        ));
                    };
                    if current.ordinal != ordinal {
                        return Err(corrupt(
                            "pack-object-index",
                            "pack membership row disagrees with its object ordinal",
                        ));
                    }
                    current.pack_slot == *slot
                } else {
                    let value = self
                        .db
                        .get(object_key(&oid))
                        .await
                        .map_err(read_error)?
                        .ok_or_else(|| {
                            corrupt(
                                "pack-object-index",
                                "pack membership row has no canonical object row",
                            )
                        })?;
                    let location = decode_object_location(&value).ok_or_else(|| {
                        corrupt("object", "invalid compact locator object location")
                    })?;
                    if location.pack_slot != *slot || location.ordinal != ordinal {
                        return Err(corrupt(
                            "pack-object-index",
                            "pack membership row disagrees with its object row",
                        ));
                    }
                    true
                };
                if let Some(ordinals) = &mut self.existing_ordinals
                    && delete_object
                {
                    ordinals.remove(&oid);
                }
                if delete_object {
                    deletes.delete(object_key(&oid));
                    deletes.delete(ordinal_key(ordinal));
                    deletes.delete(ordinal_metadata_key(ordinal));
                    stats.object_rows_deleted = stats.object_rows_deleted.saturating_add(1);
                    self.catalog_dirty = true;
                    self.checkpoint_required = true;
                }
                deletes.delete(row.key);
                delete_count += 1;
                if delete_count == MAX_BATCH_ROWS {
                    write_batch(&self.db, deletes, "sweep compact locator membership").await?;
                    self.writes_durable = false;
                    deletes = slatedb::WriteBatch::new();
                    delete_count = 0;
                }
            }
        }
        if delete_count != 0 {
            write_batch(&self.db, deletes, "sweep compact locator membership").await?;
            self.writes_durable = false;
        }
        Ok(stats)
    }

    async fn rebuild_pack_membership_and_sweep(
        &mut self,
        retained_slots: &HashSet<u64>,
    ) -> Result<LocatorSweepStats> {
        let mut stats = LocatorSweepStats::default();
        let mut rows = self
            .db
            .scan_prefix([OBJECT_FAMILY], ..)
            .await
            .map_err(read_error)?;
        let mut batch = slatedb::WriteBatch::new();
        let mut batch_rows = 0_usize;
        while let Some(row) = rows.next().await.map_err(read_error)? {
            stats.object_rows_scanned = stats.object_rows_scanned.saturating_add(1);
            let oid = decode_object_key(&row.key)
                .ok_or_else(|| corrupt("object", "invalid compact locator object key"))?;
            let location = decode_object_location(&row.value)
                .ok_or_else(|| corrupt("object", "invalid compact locator object location"))?;
            if retained_slots.contains(&location.pack_slot) {
                batch.put(
                    pack_object_key(location.pack_slot, &oid).ok_or_else(|| {
                        corrupt("pack-object-index", "object row has an invalid pack slot")
                    })?,
                    encode_pack_object_ordinal(location.ordinal),
                );
            } else {
                if let Some(ordinals) = &mut self.existing_ordinals {
                    ordinals.remove(&oid);
                }
                batch.delete(row.key);
                batch.delete(ordinal_key(location.ordinal));
                batch.delete(ordinal_metadata_key(location.ordinal));
                stats.object_rows_deleted = stats.object_rows_deleted.saturating_add(1);
                self.catalog_dirty = true;
                self.checkpoint_required = true;
            }
            batch_rows += 1;
            if batch_rows == MAX_BATCH_ROWS {
                write_batch(&self.db, batch, "rebuild compact locator membership").await?;
                self.writes_durable = false;
                batch = slatedb::WriteBatch::new();
                batch_rows = 0;
            }
        }
        if batch_rows != 0 {
            write_batch(&self.db, batch, "rebuild compact locator membership").await?;
            self.writes_durable = false;
        }
        let mut marker = slatedb::WriteBatch::new();
        marker.put(PACK_OBJECT_INDEX_MARKER_KEY, PACK_OBJECT_INDEX_MARKER_VALUE);
        write_batch(&self.db, marker, "mark rebuilt compact locator membership").await?;
        self.writes_durable = false;
        self.pack_membership_index_ready = true;
        Ok(stats)
    }

    /// Mark one immutable manifest inventory fully covered with one durability flush.
    pub async fn set_coverage(&mut self, coverage: GitLocatorCoverage) -> Result<()> {
        if !self.pack_membership_index_ready {
            return Err(MetadataError::Internal(
                "Git locator coverage cannot advance before catalog rebuild completion".to_owned(),
            ));
        }
        if coverage.generation == 0 {
            return Err(MetadataError::Internal(
                "Git locator coverage generation must be non-zero".to_owned(),
            ));
        }
        let identity = GitObjectCatalogIdentity {
            generation: coverage.generation,
            pack_index_hash: coverage.pack_index_hash,
            object_count: self.metadata.next_object_ordinal,
            catalog_digest: catalog_digest(
                coverage,
                self.metadata.next_pack_slot,
                self.metadata.next_object_ordinal,
                &self.bindings,
            ),
        };
        let metadata = LocatorMetadata {
            next_pack_slot: self.metadata.next_pack_slot,
            next_object_ordinal: self.metadata.next_object_ordinal,
            identity: Some(identity),
        };
        let mut publication = metadata_batch(metadata);
        let bindings = self.bindings.iter().map(|(slot, record)| (*slot, *record));
        let bindings = bindings.collect::<Vec<_>>();
        publication.put(
            PACK_BINDINGS_KEY,
            encode_pack_bindings(identity, metadata.next_pack_slot, &bindings),
        );
        write_batch(&self.db, publication, "write compact locator coverage").await?;
        self.writes_durable = false;
        // Object rows and their coverage marker share the same active
        // memtable, so one flush makes the marker impossible to observe
        // without the rows it covers.
        self.flush_objects().await?;
        self.metadata = metadata;
        self.replacement_ordinals = None;
        self.catalog_dirty = false;
        self.checkpoint_required = true;
        self.stats.coverage_updated = true;
        Ok(())
    }

    /// Publish a read-only checkpoint without closing this writer.
    ///
    /// All submitted rows and coverage are flushed before the checkpoint. A
    /// long-lived exclusive owner can then serve multiple manifest generations
    /// from one SlateDB session while readers open only immutable checkpoints.
    pub async fn publish_checkpoint(&mut self) -> Result<()> {
        if !self.checkpoint_required {
            return Ok(());
        }
        self.flush_objects().await?;
        let published_identity = match (self.metadata.identity, self.catalog_dirty) {
            (Some(identity), false) => Some(identity),
            _ => None,
        };
        let name = published_identity.map_or_else(
            || super::UNPUBLISHED_CHECKPOINT_NAME.to_owned(),
            |identity| super::catalog_checkpoint_name(identity.catalog_digest),
        );
        let checkpoint = self
            .db
            .create_checkpoint(
                // `set_coverage` flushes object rows and the identity before
                // publication, so another best-effort memtable flush is redundant.
                CheckpointScope::Durable,
                &CheckpointOptions {
                    name: Some(name.clone()),
                    ..CheckpointOptions::default()
                },
            )
            .await
            .map_err(|source| MetadataError::SlateDbWrite {
                db: DB_LABEL.to_owned(),
                source,
            })?;

        if let Some(identity) = published_identity {
            let marker_path = ObjectPath::from(super::catalog_checkpoint_marker_path(
                &self.repo_prefix,
                identity.catalog_digest,
            ));
            let marker_body =
                serde_json::to_vec(&super::CatalogCheckpointMarker::for_identity(identity))
                    .map_err(|error| {
                        MetadataError::Internal(format!(
                            "catalog checkpoint marker serialize: {error}"
                        ))
                    })?;
            crab_storage::Store::new(Arc::clone(&self.store))
                .put(&marker_path, Bytes::from(marker_body))
                .await
                .map_err(|source| MetadataError::Storage { source })?;
        }
        self.checkpoint_required = false;
        if let Err(error) =
            retire_old_catalog_checkpoints(&self.path, Arc::clone(&self.store), &checkpoint, &name)
                .await
        {
            warn!(%error, "old Git catalog checkpoints require retirement retry");
        }
        Ok(())
    }

    /// Flush and close the SlateDB writer.
    pub async fn close(mut self) -> Result<LocatorWriteStats> {
        if let Err(operation) = self.publish_checkpoint().await {
            return close_after_error(self.db, operation).await;
        }
        let Self {
            db,
            path,
            store,
            initial_coverage,
            metadata,
            stats,
            ..
        } = self;
        let collect_garbage = locator_gc_due(initial_coverage, coverage(metadata));
        if let Err(source) = db.close().await {
            return Err(MetadataError::SlateDbClose {
                db: DB_LABEL.to_owned(),
                source,
            });
        }
        if collect_garbage {
            match run_locator_gc(&path, store).await {
                Ok(()) => debug!("Git locator garbage collection completed"),
                Err(error) => warn!(%error, "Git locator garbage collection requires retry"),
            }
        }
        Ok(stats)
    }

    fn record_object_batch(&mut self, rows: usize, bytes: usize) {
        self.writes_durable = false;
        self.stats.object_rows_written = self.stats.object_rows_written.saturating_add(rows as u64);
        self.stats.logical_bytes_written = self
            .stats
            .logical_bytes_written
            .saturating_add(bytes as u64);
    }
}

async fn catalog_checkpoint_marker_exists(
    store: &Arc<dyn ObjectStore>,
    repo_prefix: &str,
    identity: GitObjectCatalogIdentity,
) -> Result<bool> {
    let path = ObjectPath::from(super::catalog_checkpoint_marker_path(
        repo_prefix,
        identity.catalog_digest,
    ));
    match crab_storage::Store::new(Arc::clone(store))
        .head(&path)
        .await
    {
        Ok(_) => Ok(true),
        Err(crab_storage::StorageError::NotFound { .. }) => Ok(false),
        Err(source) => Err(MetadataError::Storage { source }),
    }
}

async fn retire_old_catalog_checkpoints(
    path: &str,
    store: Arc<dyn ObjectStore>,
    current: &slatedb::CheckpointCreateResult,
    current_name: &str,
) -> Result<()> {
    let storage = crab_storage::Store::new(Arc::clone(&store));
    let admin =
        slatedb::admin::AdminBuilder::new(ObjectPath::from(path), Arc::clone(&store)).build();
    let checkpoints =
        admin
            .list_checkpoints(None)
            .await
            .map_err(|source| MetadataError::SlateDbWrite {
                db: DB_LABEL.to_owned(),
                source,
            })?;
    for checkpoint in checkpoints.into_iter().filter(|checkpoint| {
        let Some(name) = checkpoint.name.as_deref() else {
            return false;
        };
        let retired_publication = name == super::UNPUBLISHED_CHECKPOINT_NAME
            || (current_name != super::UNPUBLISHED_CHECKPOINT_NAME
                && name.starts_with(super::READER_CHECKPOINT_PREFIX));
        checkpoint.id != current.id && checkpoint.expire_time.is_none() && retired_publication
    }) {
        admin
            .refresh_checkpoint(checkpoint.id, Some(RETIRED_CHECKPOINT_LIFETIME))
            .await
            .map_err(|source| MetadataError::SlateDbWrite {
                db: DB_LABEL.to_owned(),
                source,
            })?;
        if let Some(digest) = checkpoint
            .name
            .as_deref()
            .and_then(catalog_digest_from_checkpoint_name)
        {
            let marker_path =
                ObjectPath::from(format!("{}checkpoints/{}.json", path, digest.hex()));
            match storage.delete(&marker_path).await {
                Ok(()) | Err(crab_storage::StorageError::NotFound { .. }) => {}
                Err(source) => return Err(MetadataError::Storage { source }),
            }
        }
    }
    Ok(())
}

fn catalog_digest_from_checkpoint_name(name: &str) -> Option<MerkleHash> {
    name.strip_prefix(super::READER_CHECKPOINT_PREFIX)
        .and_then(|digest| MerkleHash::from_hex(digest).ok())
}

fn catalog_digest(
    coverage: GitLocatorCoverage,
    next_pack_slot: u64,
    object_count: u64,
    bindings: &HashMap<u64, GitPackLocatorRecord>,
) -> MerkleHash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"crab.git-object-catalog.v1\0");
    hasher.update(&coverage.generation.to_be_bytes());
    hasher.update(&<[u8; 32]>::from(coverage.pack_index_hash));
    hasher.update(&next_pack_slot.to_be_bytes());
    hasher.update(&object_count.to_be_bytes());
    let mut bindings = bindings.iter().collect::<Vec<_>>();
    bindings.sort_unstable_by_key(|(slot, _)| **slot);
    for (slot, record) in bindings {
        hasher.update(&slot.to_be_bytes());
        hasher.update(&<[u8; 32]>::from(record.pack_id));
        hasher.update(&record.object_count.to_be_bytes());
        hasher.update(&record.pack_size.to_be_bytes());
    }
    MerkleHash::from(*hasher.finalize().as_bytes())
}

fn locator_gc_due(
    initial: Option<GitLocatorCoverage>,
    published: Option<GitLocatorCoverage>,
) -> bool {
    let initial_band = initial
        .map(|coverage| coverage.generation / GC_GENERATION_INTERVAL)
        .unwrap_or(0);
    published.is_some_and(|coverage| coverage.generation / GC_GENERATION_INTERVAL > initial_band)
}

async fn run_locator_gc(path: &str, store: Arc<dyn ObjectStore>) -> Result<()> {
    let admin = slatedb::admin::AdminBuilder::new(ObjectPath::from(path), store).build();
    admin
        .run_gc_once(locator_gc_options())
        .await
        .map_err(|source| MetadataError::SlateDbWrite {
            db: DB_LABEL.to_owned(),
            source,
        })
}

fn locator_gc_options() -> GarbageCollectorOptions {
    GarbageCollectorOptions {
        // Locator WALs contain only a permanent fencing object; there are no
        // clone parents. Collect only directories that publication supersedes.
        wal_options: None,
        wal_fence_options: None,
        detach_options: None,
        ..GarbageCollectorOptions::default()
    }
}

async fn locator_compaction_required(
    path: &str,
    store: Arc<dyn ObjectStore>,
    planned_object_rows: u64,
) -> Result<bool> {
    let admin = slatedb::admin::AdminBuilder::new(ObjectPath::from(path), store).build();
    let manifest =
        admin
            .read_manifest(None)
            .await
            .map_err(|source| MetadataError::SlateDbOpen {
                db: DB_LABEL.to_owned(),
                path: path.to_owned(),
                source,
            })?;
    let l0_ssts = manifest.map_or(0, |manifest| manifest.l0().len());
    Ok(should_start_compactor(l0_ssts, planned_object_rows))
}

fn should_start_compactor(l0_ssts: usize, planned_object_rows: u64) -> bool {
    let object_bytes = u128::from(planned_object_rows).saturating_mul(ESTIMATED_OBJECT_ROW_BYTES);
    let object_ssts = object_bytes.saturating_add(LOCATOR_L0_SST_BYTES as u128 - 1)
        / LOCATOR_L0_SST_BYTES as u128;
    let planned_ssts = object_ssts
        .saturating_add(FIXED_PUBLICATION_SSTS as u128)
        .min(usize::MAX as u128) as usize;
    l0_ssts.saturating_add(planned_ssts) >= LOCATOR_COMPACTION_TRIGGER_SSTS
}

fn locator_settings(compact: bool) -> Settings {
    let compactor_options = compact.then(|| {
        let mut compactor = CompactorOptions {
            // Flush backpressure waits for coordinator scheduling, not worker
            // polling. Keep all three phases aligned so a full frontier does
            // not idle for SlateDB's five-second default coordinator tick.
            poll_interval: std::time::Duration::from_millis(500),
            commit_compacted_interval: std::time::Duration::from_millis(500),
            max_concurrent_compactions: LOCATOR_COMPACTION_MAX_CONCURRENT,
            ..CompactorOptions::default()
        };
        // The locator is one unsharded keyspace. Let one compaction consume the
        // whole bounded L0 frontier so repeated short-lived writers do not
        // rewrite the same history through several eight-source jobs. Keep
        // read-ahead fetches bounded but concurrent enough to finish before
        // the repository maintenance lease needs another renewal.
        compactor.scheduler_options.insert(
            "max_compaction_sources".to_owned(),
            LOCATOR_L0_MAX_SSTS.to_string(),
        );
        if let Some(worker) = &mut compactor.worker {
            worker.max_concurrent_compactions = LOCATOR_COMPACTION_MAX_CONCURRENT;
            worker.compactions_poll_interval = std::time::Duration::from_millis(500);
            worker.max_subcompactions = LOCATOR_COMPACTION_MAX_SUBCOMPACTIONS;
            worker.max_fetch_tasks = LOCATOR_COMPACTION_MAX_FETCH_TASKS;
        }
        compactor
    });
    Settings {
        flush_interval: None,
        wal_enabled: false,
        // SlateDB excludes the active memtable from max_unflushed_bytes.
        // Keep both limits small so B-tree and flush-encoding amplification
        // cannot turn a compact locator rebuild into multi-GiB process RSS.
        l0_sst_size_bytes: LOCATOR_L0_SST_BYTES,
        max_unflushed_bytes: 96 * 1024 * 1024,
        // Publication reads the persisted L0 count under the locator lock and
        // starts compaction before reaching half this ceiling. The remaining
        // headroom covers one conservatively estimated publication.
        l0_max_ssts: LOCATOR_L0_MAX_SSTS,
        l0_max_ssts_per_key: LOCATOR_L0_MAX_SSTS,
        l0_flush_parallelism: 1,
        // SlateDB tickers fire immediately. Starting these tasks only under
        // measured L0 pressure amortizes their fixed object-store request cost.
        compactor_options,
        // SlateDB tickers fire immediately, so default background GC runs its
        // full directory scan on every short-lived publication session.
        garbage_collector_options: None,
        compression_codec: Some(CompressionCodec::Zstd),
        ..Settings::default()
    }
}

fn metadata_batch(metadata: LocatorMetadata) -> slatedb::WriteBatch {
    let mut batch = slatedb::WriteBatch::new();
    batch.put(METADATA_KEY, encode_metadata(metadata));
    batch
}

async fn write_batch(
    db: &slatedb::Db,
    batch: slatedb::WriteBatch,
    _operation: &'static str,
) -> Result<()> {
    db.write(batch)
        .await
        .map(|_| ())
        .map_err(|source| MetadataError::SlateDbWrite {
            db: DB_LABEL.to_owned(),
            source,
        })
}

async fn flush(db: &slatedb::Db) -> Result<()> {
    db.flush()
        .await
        .map_err(|source| MetadataError::SlateDbWrite {
            db: DB_LABEL.to_owned(),
            source,
        })
}

async fn database_is_empty(db: &slatedb::Db) -> Result<bool> {
    let mut rows = db.scan(..).await.map_err(read_error)?;
    rows.next()
        .await
        .map(|row| row.is_none())
        .map_err(read_error)
}

async fn load_bindings(
    db: &slatedb::Db,
    metadata: LocatorMetadata,
) -> Result<HashMap<u64, GitPackLocatorRecord>> {
    if let Some(value) = db.get(PACK_BINDINGS_KEY).await.map_err(read_error)? {
        let identity = metadata
            .identity
            .ok_or_else(|| corrupt("pack", "binding snapshot has no catalog identity"))?;
        return Ok(
            decode_pack_bindings(&value, identity, metadata.next_pack_slot)
                .ok_or_else(|| corrupt("pack", "invalid compact locator binding snapshot"))?
                .into_iter()
                .collect(),
        );
    }

    let mut rows = db
        .scan_prefix([PACK_FAMILY], ..)
        .await
        .map_err(read_error)?;
    let mut bindings = HashMap::new();
    let mut pack_ids = HashSet::new();
    while let Some(row) = rows.next().await.map_err(read_error)? {
        let slot = decode_pack_key(&row.key)
            .ok_or_else(|| corrupt("pack", "invalid compact locator pack key"))?;
        let record = decode_pack_record(&row.value)
            .ok_or_else(|| corrupt("pack", "invalid compact locator pack record"))?;
        if slot >= metadata.next_pack_slot
            || bindings.insert(slot, record).is_some()
            || !pack_ids.insert(record.pack_id)
        {
            return Err(corrupt(
                "pack",
                "duplicate compact locator pack slot or identity",
            ));
        }
    }
    Ok(bindings)
}

fn validate_pack_record(pack: GitPackLocatorRecord) -> Result<()> {
    if decode_pack_record(&encode_pack_record(pack)) != Some(pack) {
        return Err(MetadataError::Internal(
            "Git locator pack record is incomplete".to_owned(),
        ));
    }
    Ok(())
}

fn read_error(source: slatedb::Error) -> MetadataError {
    MetadataError::SlateDbRead {
        db: DB_LABEL.to_owned(),
        source,
    }
}

fn corrupt(path: &str, reason: &str) -> MetadataError {
    MetadataError::CorruptObject {
        path: format!("{DB_LABEL}:{path}"),
        reason: reason.to_owned(),
    }
}

fn active_sst_count(db: &slatedb::Db) -> u64 {
    let manifest = db.manifest();
    let l0 = u64::try_from(manifest.l0().len()).unwrap_or(u64::MAX);
    manifest.compacted().iter().fold(l0, |total, run| {
        total.saturating_add(u64::try_from(run.sst_views().len()).unwrap_or(u64::MAX))
    })
}

fn decode_existing_object(value: &[u8]) -> Result<ExistingObject> {
    let location = decode_object_location(value)
        .ok_or_else(|| corrupt("object", "invalid Git catalog object location"))?;
    Ok(ExistingObject {
        ordinal: location.ordinal,
        pack_slot: location.pack_slot,
        metadata: location.metadata,
    })
}

async fn close_after_error<T>(db: slatedb::Db, operation: MetadataError) -> Result<T> {
    match db.close().await {
        Ok(()) => Err(operation),
        Err(close) => Err(MetadataError::SlateDbOperationAndClose {
            db: DB_LABEL.to_owned(),
            operation: Box::new(operation),
            close,
        }),
    }
}

fn should_scan_existing_objects(
    requested_objects: usize,
    catalog_objects: u64,
    active_ssts: u64,
) -> bool {
    let requested = u64::try_from(requested_objects).unwrap_or(u64::MAX);
    if requested == 0 || catalog_objects == 0 || active_ssts < EXISTING_LOOKUP_SCAN_MIN_SSTS {
        return false;
    }
    let small_catalog = catalog_objects <= EXISTING_LOOKUP_SCAN_SMALL_CATALOG_MAX_OBJECTS
        && requested.saturating_mul(EXISTING_LOOKUP_SCAN_SMALL_CATALOG_RATIO) >= catalog_objects;
    small_catalog
        || requested.saturating_mul(active_ssts)
            >= catalog_objects.saturating_add(EXISTING_LOOKUP_SCAN_CATALOG_COST_DIVISOR - 1)
                / EXISTING_LOOKUP_SCAN_CATALOG_COST_DIVISOR
}

fn should_load_existing_ordinals(current_objects: u64, candidate_objects: u64) -> bool {
    current_objects >= BULK_ORDINAL_LOOKUP_MIN_CATALOG_OBJECTS
        && candidate_objects.saturating_mul(BULK_ORDINAL_LOOKUP_FACTOR) >= current_objects
}

#[cfg(test)]
#[path = "writer_tests.rs"]
mod tests;
