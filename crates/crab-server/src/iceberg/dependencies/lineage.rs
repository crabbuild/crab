//! Resolve stored and inherited IDs with the delete mask of the owning snapshot.

use std::{collections::BTreeMap, sync::Arc};

use crab_metadata::iceberg_avro::ParseResult;
use crab_storage::{Store, StoreLayout};
use futures_util::{TryStreamExt, stream::FuturesUnordered};
use roaring::RoaringTreemap;
use serde::{Deserialize, Serialize};

mod receipts;
use receipts::{Receipt, bitmap};
use uuid::Uuid;

use super::{
    super::preview,
    CatalogError, MAX_AVRO_BYTES, Vector,
    deletes::{Delta, Positions},
    equality, invalid, key,
    manifest_cache::{self, Index},
    physical, puffin,
    source::Source,
};

pub(super) struct File<'a> {
    pub record: &'a super::DataFile,
    pub claim: physical::Claim,
    pub first: Option<u64>,
    pub vector: Option<Vector>,
}

// Store inherited IDs as positions because two branches can assign
// different bases to the same pre-upgrade file.
#[derive(Default, Debug, Serialize, Deserialize)]
struct Updated {
    #[serde(with = "bitmap")]
    ids: RoaringTreemap,
    #[serde(with = "bitmap")]
    positions: RoaringTreemap,
}

#[derive(Default, Debug, Serialize, Deserialize)]
pub(super) struct Rows {
    #[serde(skip)]
    pub(super) source: Option<bytes::Bytes>,
    // Keep actual deletes distinct from overrides. An explicit row ID
    // masks inheritance but cannot prove a previously deleted row is gone.
    #[serde(with = "bitmap")]
    pub(super) deleted: Arc<RoaringTreemap>,
    #[serde(skip)]
    pub(super) positions: Positions,
    #[serde(skip)]
    pub(super) keys: equality::Keys,
    #[serde(with = "bitmap")]
    pub(super) matches: Arc<RoaringTreemap>,
    #[serde(with = "bitmap")]
    masked: RoaringTreemap,
    #[serde(with = "bitmap")]
    stored: RoaringTreemap,
    updates: BTreeMap<u64, Updated>,
    maximum: Option<u64>,
    recorded: u64,
}

impl Rows {
    fn removed(&self, position: u64) -> bool {
        self.deleted.contains(position) || self.matches.contains(position)
    }

    pub(super) fn record(
        &mut self,
        position: u64,
        id: Option<u64>,
        updated: Option<u64>,
    ) -> ParseResult<()> {
        if id.is_none() && updated.is_none() {
            return Ok(());
        }
        self.maximum = self.maximum.max(id);
        if !self.removed(position) {
            if let Some(id) = id
                && (!self.masked.insert(position) || !self.stored.insert(id))
            {
                return Err("Duplicate live Iceberg row ID in one file".into());
            }
            if let Some(seq) = updated {
                let group = self.updates.entry(seq).or_default();
                if let Some(id) = id {
                    group.ids.insert(id);
                } else {
                    group.positions.insert(position);
                }
            }
        }
        // Bound sparse inputs as well as dense columns. A different high
        // word for every value costs much more than a sequential rewrite.
        self.recorded += 1;
        if self.recorded.is_multiple_of(65536) && self.weight() > LIMIT {
            return Err("Iceberg lineage bitmap budget exceeded".into());
        }
        Ok(())
    }

    // Uniqueness and disjoint inherited ranges are already proven per
    // snapshot. The actual live set is the inherited range XOR the holes
    // (deletes and overrides) XOR all explicitly stored live IDs.
    pub(super) fn changes(
        &self,
        first: u64,
        count: u64,
        deleted: &RoaringTreemap,
        sequence: u64,
        changes: &mut BTreeMap<u64, Delta>,
    ) -> Result<(), CatalogError> {
        if !self.masked.is_disjoint(deleted) {
            return Err(CatalogError::BadRequest(
                "Cannot reconcile stored IDs under legacy position deletes".into(),
            ));
        }
        // Start with the manifest data sequence for every row, then
        // move each explicit override into its own sequence's comparison.
        let mut inherited = self.stored.clone();
        for (&seq, group) in &self.updates {
            if seq == sequence {
                continue;
            }
            let mut ids = group.ids.clone();
            if !group.positions.is_empty() {
                let offsets = &group.positions - deleted;
                ids |= RoaringTreemap::from_sorted_iter(offsets.iter().map(|pos| first + pos))
                    .map_err(|_| {
                        CatalogError::BadRequest("Invalid Iceberg row positions".into())
                    })?;
            }
            inherited ^= &ids;
            changes.entry(seq).or_default().flips ^= ids;
        }
        let delta = changes.entry(sequence).or_default();
        delta.flips ^= inherited;
        let mut holes = deleted | self.matches.as_ref();
        holes |= &self.masked;
        if holes.len() != count {
            delta.points.extend([first, first + count]);
            let shifted = RoaringTreemap::from_sorted_iter(holes.iter().map(|pos| first + pos))
                .map_err(|_| CatalogError::BadRequest("Invalid Iceberg row positions".into()))?;
            delta.flips ^= shifted;
        }
        Ok(())
    }

    pub(super) fn weight(&self) -> u64 {
        bitmap_weight(&self.masked)
            + bitmap_weight(&self.stored)
            + self
                .updates
                .values()
                .map(|u| 128 + bitmap_weight(&u.ids) + bitmap_weight(&u.positions))
                .sum::<u64>()
            + bitmap_weight(&self.deleted)
            + self.positions.weight()
            + self.keys.weight
            + bitmap_weight(&self.matches)
    }
}

pub(super) fn bitmap_weight(map: &RoaringTreemap) -> u64 {
    map.bitmaps()
        .map(|(_, bitmap)| {
            let s = bitmap.statistics();
            128 + u64::from(s.n_containers) * 64
                + s.n_bytes_array_containers
                + s.n_bytes_run_containers
                + s.n_bytes_bitset_containers
        })
        .sum()
}

pub(super) const LIMIT: u64 = 128 << 20;
#[derive(Default)]
pub(super) struct Verifier<'a> {
    preview: bool,
    schemas: &'a [serde_json::Value],
    specs: &'a [serde_json::Value],
    files: BTreeMap<String, Verified>,
    sources: BTreeMap<String, Arc<Source>>,
    cache: Index,
    schema_key: Option<[u8; 32]>,
    weight: u64,
}

struct Verified {
    partition: Arc<super::Partition>,
    binding: [u8; 32],
    predicate: Option<blake3::Hash>,
    claim: physical::Claim,
    result: Option<(Option<Vector>, Arc<Rows>)>,
    weight: u64,
}

impl<'a> Verifier<'a> {
    pub(super) fn new(
        schemas: &'a [serde_json::Value],
        specs: &'a [serde_json::Value],
        cache: Index,
    ) -> Self {
        Self {
            schemas,
            specs,
            schema_key: cache
                .enabled()
                .then(|| manifest_cache::key(&[], (schemas, specs)).ok())
                .flatten(),
            cache,
            ..Default::default()
        }
    }

    pub(super) fn preview(metadata: &'a super::TableMetadata) -> Self {
        Self {
            preview: true,
            ..Self::new(
                &metadata.schemas,
                &metadata.partition_specs,
                Index::default(),
            )
        }
    }

    pub(super) fn size_checked(&self, location: &str) -> bool {
        self.sources
            .get(location)
            .is_some_and(|s| s.version().is_some() || s.size <= physical::TAIL)
            || self
                .files
                .get(location)
                .is_some_and(|f| f.claim.read_whole())
    }

    pub(super) fn rewrite_context(
        &self,
        id: Option<i32>,
    ) -> Result<(&serde_json::Value, &[serde_json::Value]), CatalogError> {
        let schema = match id {
            Some(id) => self.schemas.iter().find(|schema| schema["schema-id"] == id),
            None if self.schemas.len() == 1 => self.schemas.first(),
            None => None,
        }
        .ok_or_else(|| {
            CatalogError::BadRequest("Cannot resolve Iceberg replacement schema".into())
        })?;
        Ok((schema, self.specs))
    }

    pub(super) fn rewrite_source(
        &self,
        location: &str,
    ) -> Result<(Arc<Source>, physical::Claim, Arc<super::Partition>), CatalogError> {
        let missing = || invalid(location, "Unverified Iceberg rewrite input");
        let file = self.files.get(location).ok_or_else(missing)?;
        let source = self.sources.get(location).ok_or_else(missing)?;
        Ok((source.clone(), file.claim, file.partition.clone()))
    }

    pub(super) fn index(&self) -> &Index {
        &self.cache
    }

    pub(super) fn rows(&self, location: &str) -> Result<&Arc<Rows>, CatalogError> {
        self.files
            .get(location)
            .and_then(|item| item.result.as_ref())
            .map(|(_, rows)| rows)
            .ok_or_else(|| invalid(location, "Unverified Iceberg file"))
    }

    pub(super) async fn check(
        &mut self,
        repository: Uuid,
        layout: &StoreLayout<Store>,
        root: &str,
        live: &BTreeMap<String, File<'_>>,
        upper: i64,
    ) -> Result<(), CatalogError> {
        // Read the keys before projecting data. Data written in the same
        // sequence as an equality delete is intentionally left untouched.
        if live.values().any(|file| file.claim.content == 2) {
            self.read(repository, layout, root, live, upper, None)
                .await?;
        }
        let predicates = equality::Index::new(live, self)?;
        self.read(repository, layout, root, live, upper, Some(&predicates))
            .await?;
        let mut ranges = Vec::new();
        let mut has_stored = false;
        for (location, file) in live {
            if let Some(first) = file.first {
                let rows = self.rows(location)?;
                has_stored |= !rows.stored.is_empty();
                ranges.push((first, file.claim.rows, Arc::clone(rows)));
            }
        }
        if has_stored {
            tokio::task::spawn_blocking(move || unique(ranges))
                .await
                .map_err(|_| {
                    CatalogError::Internal("Iceberg lineage verification failed".into())
                })??;
        }
        Ok(())
    }

    async fn read(
        &mut self,
        repository: Uuid,
        layout: &StoreLayout<Store>,
        root: &str,
        live: &BTreeMap<String, File<'_>>,
        upper: i64,
        predicates: Option<&equality::Index>,
    ) -> Result<(), CatalogError> {
        let empty = equality::Index::default();
        let schemas = self.schemas;
        let specs = self.specs;
        let preview = self.preview;
        let deletes = preview
            && live
                .values()
                .any(|file| file.claim.content != 0 || file.vector.is_some());
        let mut pending = BTreeMap::<_, Vec<_>>::new();
        for (location, file) in live {
            if (file.claim.content == 2) != predicates.is_none() {
                continue;
            }
            let filter = predicates.unwrap_or(&empty).filter(file)?;
            let predicate = filter.signature();
            // File contents are immutable. Changing a retained file’s
            // declared scope could silently disable a previously valid delete.
            let partition = manifest_cache::key(&[], &file.record.partition)
                .map_err(|_| invalid(location, "Invalid Iceberg partition"))?;
            let binding = manifest_cache::key(
                &[],
                (
                    &file.record.equality_ids,
                    &file.record.target,
                    file.record.sequence,
                    partition,
                ),
            )
            .map_err(|_| invalid(location, "Invalid Iceberg file scope"))?;
            let mut read_data = true;
            if let Some(previous) = self.files.get(location) {
                if previous.claim != file.claim || previous.binding != binding {
                    return Err(invalid(location, "Conflicting physical file metadata"));
                }
                // The identical data bytes can expose different live IDs
                // after MERGE replaces (or rollback removes) the vector.
                if let Some((vector, rows)) = &previous.result {
                    if rows.maximum.is_some_and(|id| id >= upper as u64) {
                        return Err(invalid(
                            location,
                            "Parquet or Avro row ID exceeds snapshot allocation",
                        ));
                    }
                    if vector == &file.vector && previous.predicate == predicate {
                        continue;
                    }
                    read_data = rows.recorded != 0 || predicate.is_some();
                }
            }
            let group = file.vector.as_ref().map(|vector| vector.location.as_str());
            pending.entry(group).or_default().push((
                location.clone(),
                filter,
                predicate,
                binding,
                read_data,
            ));
        }

        // Group requests before starting them. Share each Puffin footer
        // until the last reader finishes, without caching every file.
        let mut groups = pending.into_values().flat_map(|group| {
            let cell = Arc::new(tokio::sync::OnceCell::new());
            group.into_iter().map(move |item| (item, cell.clone()))
        });
        let mut reads = FuturesUnordered::new();
        let store = layout.store();
        let cache = &self.cache;
        let schema_key = self.schema_key;
        let mut source = |location: &str, size| -> Result<Arc<Source>, CatalogError> {
            if let Some(prior) = self.sources.get(location) {
                if prior.size != size {
                    return Err(invalid(location, "Conflicting Iceberg object size"));
                }
                return Ok(prior.clone());
            }
            let path = key(repository, layout, root, location)?;
            let object = Arc::new(Source::new(store, path, size));
            self.sources.insert(location.to_owned(), object.clone());
            Ok(object)
        };
        loop {
            while reads.len() < 4 {
                let Some(((location, filter, predicate, binding, read_data), cell)) = groups.next()
                else {
                    break;
                };
                let file = live
                    .get(&location)
                    .ok_or_else(|| invalid(&location, "Missing Iceberg file declaration"))?;
                let claim = file.claim;
                let object = source(&location, claim.size)?;
                let puffin = file
                    .vector
                    .as_ref()
                    .map(|v| source(&v.location, v.file_size))
                    .transpose()?;
                reads.push(async move {
                    let vector = file.vector.clone();
                    let receipt = Receipt {
                        cache,
                        location: &location,
                        data: &object,
                        vector: puffin.as_deref().zip(vector.as_ref()),
                    };
                    // Equality matches also depend on identity constants and
                    // initial defaults resolved from this metadata version.
                    let cache_key = if claim.content == 0 && read_data && schema_key.is_some() {
                        let context = predicate.map(|hash| (schema_key, *hash.as_bytes()));
                        receipt.key((claim, binding, context))
                    } else {
                        None
                    };
                    let hit = match cache_key {
                        Some(key) => receipt.load(store, key, upper).await?,
                        None => None,
                    };
                    let rows = if let Some(hit) = hit {
                        hit
                    } else {
                        let mut rows = Rows::default();
                        if let Some((source, vector)) = receipt.vector {
                            if vector.size() > MAX_AVRO_BYTES {
                                return Err(invalid(
                                    &vector.location,
                                    "Deletion vector exceeds 32 MiB",
                                ));
                            }
                            let puffin = cell
                                .get_or_try_init(|| puffin::File::load(store, source, vector))
                                .await?;
                            let bytes = puffin.read(store, source, &location, vector).await?;
                            let cardinality = vector.cardinality;
                            rows.deleted = tokio::task::spawn_blocking(move || {
                                let mut masks = Vec::new();
                                preview::decode_vector(
                                    &bytes,
                                    cardinality,
                                    claim.rows,
                                    |high, bitmap| masks.push((high, bitmap)),
                                )?;
                                Some(Arc::new(RoaringTreemap::from_bitmaps(masks)))
                            })
                            .await
                            .map_err(|_| {
                                CatalogError::Internal("Deletion vector reader failed".into())
                            })?
                            .ok_or_else(|| {
                                invalid(
                                    &vector.location,
                                    "Corrupt deletion vector or position outside the data file",
                                )
                            })?;
                        }
                        // Browser admission bounds the total before any data
                        // reads. Match against exactly the bytes sent to DuckDB.
                        if preview && claim.content == 0 {
                            rows.source = Some(object.read(store, &location, 0..claim.size).await?);
                        }
                        if read_data && (rows.source.is_none() || deletes) {
                            let projection = filter.plan(schemas, specs, file.record, &location)?;
                            rows = physical::verify(
                                store, &object, &location, claim, upper, rows, projection,
                            )
                            .await?;
                        }
                        let rows = Arc::new(rows);
                        if let Some(key) = cache_key {
                            receipt.save(key, rows.clone()).await;
                        }
                        rows
                    };
                    let weight = rows.weight();
                    Ok((
                        location,
                        Verified {
                            partition: file.record.partition.clone(),
                            binding,
                            predicate,
                            claim,
                            result: Some((vector, rows)),
                            weight,
                        },
                    ))
                });
            }
            let Some((location, checked)) = reads.try_next().await? else {
                break;
            };
            self.weight += checked.weight;
            if let Some(previous) = self.files.insert(location, checked) {
                self.weight -= previous.weight;
            }
            if self.weight > LIMIT {
                // Old snapshots are already proven. Re-read their files if
                // needed again instead of charging the entire history.
                for (location, file) in &mut self.files {
                    if file.weight != 0 && !live.contains_key(location) {
                        file.result = None;
                        self.weight -= file.weight;
                        file.weight = 0;
                    }
                }
                if self.weight > LIMIT {
                    return Err(CatalogError::BadRequest(
                        "Iceberg lineage bitmap budget exceeded".into(),
                    ));
                }
            }
        }
        Ok(())
    }
}

// Allocation ranges are already disjoint. Only explicit IDs can introduce
// duplicates. Walk them once against the sorted ranges, without enumerating
// the positions of an append-only file.
fn unique(mut ranges: Vec<(u64, u64, Arc<Rows>)>) -> Result<(), CatalogError> {
    let duplicate = || CatalogError::BadRequest("Duplicate live Iceberg row ID in snapshot".into());
    let mut stored = RoaringTreemap::new();
    for (_, _, rows) in &ranges {
        if rows.stored.is_empty() {
            continue;
        }
        if !rows.stored.is_disjoint(&stored) {
            return Err(duplicate());
        }
        stored |= &rows.stored;
    }
    ranges.sort_unstable_by_key(|(first, _, _)| *first);
    let mut ranges = ranges.into_iter().peekable();
    for id in stored {
        while let Some((first, count, rows)) = ranges.peek() {
            if id < *first {
                break;
            }
            let pos = id - first;
            if pos < *count {
                if !rows.masked.contains(pos) && !rows.removed(pos) {
                    return Err(duplicate());
                }
                break;
            }
            ranges.next();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressed_check_matches_enumerating_live_rows() {
        // Four rows across two files. Each position inherits or carries
        // one of four explicit IDs and may independently be deleted.
        for encoded in 0..625 {
            for deletes in 0..16 {
                let mut choices = encoded;
                let mut ids = std::collections::BTreeSet::new();
                let mut expected = true;
                let mut actual = true;
                let mut files = Vec::new();
                for base in [0_u64, 2] {
                    let mut file = Rows::default();
                    for pos in 0..2 {
                        let choice = choices % 5;
                        choices /= 5;
                        let id = (choice != 4).then_some(choice);
                        if deletes & (1 << (base + pos)) != 0 {
                            Arc::make_mut(&mut file.deleted).insert(pos);
                        } else {
                            expected &= ids.insert(id.unwrap_or(base + pos));
                        }
                        if let Some(id) = id {
                            actual &= file.record(pos, Some(id), None).is_ok();
                        }
                    }
                    files.push((base, 2, Arc::new(file)));
                }
                files.reverse();
                actual &= unique(files).is_ok();
                assert_eq!(actual, expected, "ids={encoded} deleted={deletes}");
            }
        }
    }

    #[tokio::test]
    async fn deletion_mask_uses_absolute_positions_across_row_groups_batches_and_nulls() {
        use object_store::{memory::InMemory, path::Path};
        use parquet::{
            data_type::Int64Type, file::writer::SerializedFileWriter,
            schema::parser::parse_message_type,
        };
        let schema = parse_message_type("message t { OPTIONAL INT64 a = 2147483540; }").unwrap();
        let mut writer =
            SerializedFileWriter::new(Vec::new(), Arc::new(schema), Default::default()).unwrap();
        for nulls in [0, 8193] {
            let mut group = writer.next_row_group().unwrap();
            let mut column = group.next_column().unwrap().unwrap();
            let mut levels = vec![0; nulls];
            levels.push(1);
            column
                .typed::<Int64Type>()
                .write_batch(&[0], Some(&levels), None)
                .unwrap();
            column.close().unwrap();
            group.close().unwrap();
        }
        let bytes = writer.into_inner().unwrap();
        let store = Store::new(Arc::new(InMemory::new()));
        let path = Path::from("groups.parquet");
        let claim = physical::Claim {
            format: physical::Format::Parquet,
            rows: 8195,
            size: bytes.len() as u64,
            file_sequence: 1,
            content: 0,
        };
        store.put(&path, bytes.into()).await.unwrap();
        for (position, valid) in [(8193, false), (8194, true), (0, true)] {
            let mut rows = Rows::default();
            Arc::make_mut(&mut rows.deleted).insert(position);
            let result = physical::verify(
                &store,
                &super::super::source::Source::new(&store, path.clone(), claim.size),
                path.as_ref(),
                claim,
                8195,
                rows,
                Default::default(),
            )
            .await;
            assert_eq!(
                result.is_ok(),
                valid,
                "deleted position {position}: {result:?}"
            );
        }
    }

    #[test]
    fn a_high_deleted_position_releases_only_its_own_inherited_id() {
        let high = (1_u64 << 32) + 7;
        let mut old = Rows::default();
        Arc::make_mut(&mut old.deleted).insert(high);
        let old = Arc::new(old);
        for (id, valid) in [(high, true), (7, false)] {
            let mut replacement = Rows::default();
            replacement.record(0, Some(id), None).unwrap();
            assert_eq!(
                unique(vec![
                    (0, high + 1, old.clone()),
                    (high + 1, 1, Arc::new(replacement))
                ])
                .is_ok(),
                valid
            );
        }
    }
}
