mod deletes;
mod equality;
mod lineage;
mod physical;
mod prefix;
mod puffin;
mod scalar;
pub(super) mod scan;
mod source;

use std::collections::BTreeMap;

use apache_avro::{Schema, types::Value};
use bytes::Bytes;
use crab_metadata::iceberg_avro::{self, ParseResult};
use crab_storage::{StorageError, Store, StoreLayout};
use futures_util::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};

use super::{
    CatalogError,
    manifest_cache::{self, Index},
    metadata::TableMetadata,
    tree,
};
use uuid::Uuid;

const MAX_AVRO_BYTES: u64 = 32 * 1024 * 1024;
const PREVIEW_FILE_LIMIT: usize = 64;
const PREVIEW_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
const PREVIEW_STORED_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
const MAX_REFERENCES: usize = 100_000;
const HEAD_CONCURRENCY: usize = 16;

type Files = BTreeMap<String, u64>;

#[derive(Default, Serialize, Deserialize)]
struct References {
    #[serde(skip)]
    version: Option<String>,
    files: Files,
    claims: BTreeMap<String, physical::Claim>,
    preview_blocked: bool,
    manifests: BTreeMap<String, Manifest>,
    // Cache the summaries with the list, before filtering for a particular query.
    encoded_bytes: u64,
    summaries: BTreeMap<String, Vec<Summary>>,
    records: BTreeMap<String, DataFile>,
    vectors: BTreeMap<String, (DataFile, Vector)>,
    inherited_rows: i64,
    partition_fields: Option<BTreeMap<String, i32>>,
}

impl References {
    fn delete_weight(&self) -> Result<usize, CatalogError> {
        // Paths recur in the verified index, pending reads and mask map.
        // The fixed charge covers tree nodes, claims, Sources and Rows.
        let mut weight = 2048;
        for (path, file) in self
            .records
            .iter()
            .chain(self.vectors.iter().map(|(k, (f, _))| (k, f)))
        {
            weight += 2048
                + 10 * path.len()
                + file.equality_ids.len() * 4
                + file.target.as_ref().map_or(0, String::len)
                + 128 * file.partition.values.len();
            for value in file.partition.values.values() {
                weight += match value {
                    PartitionValue::String(text) => text.len(),
                    PartitionValue::Bytes(bytes) | PartitionValue::Fixed(bytes) => bytes.len(),
                    PartitionValue::Decimal(number) => Vec::<u8>::try_from(number)
                        .map_err(|_| invalid(path, "Invalid decimal partition"))?
                        .len(),
                    _ => 0,
                };
            }
        }
        for (_, vector) in self.vectors.values() {
            weight += 4 * vector.location.len();
        }
        Ok(weight)
    }
}

// Preserve spec order even for unknown summary fields. Missing or malformed
// bounds are inconclusive and must never become a reason to prune a file.
#[derive(Default, Serialize, Deserialize)]
struct Summary {
    contains_null: Option<bool>,
    lower: Option<Vec<u8>>,
    upper: Option<Vec<u8>>,
}

impl From<&Value> for Summary {
    fn from(value: &Value) -> Self {
        let Value::Record(entries) = value else {
            return Self::default();
        };
        let get = |key: &str| optional(entries.iter().find(|(k, _)| k == key).map(|(_, v)| v));
        let bound = |name| match get(name)? {
            Value::Bytes(bytes) => Some(bytes.clone()),
            _ => None,
        };
        Self {
            contains_null: match get("contains_null") {
                Some(Value::Boolean(b)) => Some(*b),
                _ => None,
            },
            lower: bound("lower_bound"),
            upper: bound("upper_bound"),
        }
    }
}

struct VerifiedManifest {
    descriptor: Manifest,
    references: References,
}

// Resolve delete applicability inside each snapshot before checking
// whether its replacement vectors preserve the parent's deleted rows.
fn check_snapshot<'a, 'b>(
    snapshot: &super::metadata::Snapshot,
    paths: impl IntoIterator<Item = (&'b String, &'b Manifest)>,
    index: &'a BTreeMap<String, VerifiedManifest>,
    upper: i64,
) -> Result<BTreeMap<String, lineage::File<'a>>, CatalogError> {
    let mut files = BTreeMap::new();
    let mut vectors = BTreeMap::new();
    let mut ranges = Vec::new();
    for (path, descriptor) in paths {
        let Some(manifest) = index.get(path) else {
            return Err(invalid(path, "Unverified Iceberg manifest"));
        };
        let entries = &manifest.references;
        if descriptor.sequence > snapshot.sequence_number {
            return Err(invalid(path, "Manifest sequence exceeds snapshot sequence"));
        }
        if descriptor.first_row.is_some_and(|start| {
            descriptor.content != 0
                || start > upper
                || (descriptor.sequence == snapshot.sequence_number
                    && snapshot.first_row_id.is_some_and(|first| start < first))
        }) {
            return Err(invalid(path, "Invalid manifest first row ID"));
        }
        for (location, &claim) in &entries.claims {
            let mut first = None;
            let record = entries
                .records
                .get(location)
                .ok_or_else(|| invalid(location, "Missing Iceberg file declaration"))?;
            if claim.content == 0 && snapshot.first_row_id.is_some() && record.rows > 0 {
                let start = match record.start {
                    Start::Explicit(base) => base,
                    Start::Inherited(offset) => descriptor
                        .first_row
                        .ok_or_else(|| invalid(path, "Data manifest is missing its first row ID"))?
                        .checked_add(offset)
                        .ok_or_else(|| invalid(path, "Invalid manifest row allocation"))?,
                };
                let end = start
                    .checked_add(record.rows as i64)
                    .filter(|end| *end <= upper)
                    .ok_or_else(|| {
                        invalid(location, "Data file exceeds snapshot row allocation")
                    })?;
                ranges.push((start, end));
                first = Some(start as u64);
            }
            let input = lineage::File {
                record,
                claim,
                first,
                vector: None,
            };
            if files.insert(location.clone(), input).is_some() {
                return Err(invalid(location, "Repeated Iceberg file in snapshot"));
            }
        }
        for (target, pair) in &entries.vectors {
            if vectors.insert(target, pair).is_some() {
                return Err(invalid(
                    path,
                    "Multiple deletion vectors target one file in the same snapshot",
                ));
            }
        }
    }
    ranges.sort_unstable();
    if ranges.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err(CatalogError::BadRequest(
            "Overlapping Iceberg row IDs".into(),
        ));
    }
    let mut blobs = Vec::new();
    for (target, (delete, vector)) in vectors {
        let Some(file) = files.get_mut(target).filter(|f| f.claim.content == 0) else {
            return Err(invalid(
                target,
                "A deletion vector targets a file outside its snapshot",
            ));
        };
        applicable(file.record, delete, vector)?;
        blobs.push((&vector.location, vector.range.start, vector.range.end));
        file.vector = Some(vector.clone());
    }
    // A Puffin file can hold many independent blobs, each for one target.
    blobs.sort_unstable();
    for pair in blobs.windows(2) {
        if pair[0].0 == pair[1].0 && pair[0].2 > pair[1].1 {
            return Err(invalid(pair[0].0, "Overlapping deletion vector ranges"));
        }
    }
    Ok(files)
}

fn applicable(file: &DataFile, delete: &DataFile, vector: &Vector) -> Result<(), CatalogError> {
    if delete.sequence < file.sequence
        || delete.partition != file.partition
        || vector.cardinality > file.rows
    {
        return Err(invalid(
            &vector.location,
            "Invalid deletion vector partition, sequence or cardinality",
        ));
    }
    Ok(())
}

fn check_partition(
    path: &str,
    descriptor: Manifest,
    references: &References,
    specs: &BTreeMap<i32, std::collections::BTreeSet<i32>>,
) -> Result<(), CatalogError> {
    let expected = specs
        .get(&descriptor.spec_id)
        .ok_or_else(|| invalid(path, "Unknown Iceberg partition spec ID"))?;
    if let Some(fields) = &references.partition_fields
        && (fields.len() != expected.len() || fields.values().any(|id| !expected.contains(id)))
    {
        return Err(invalid(
            path,
            "Partition field IDs disagree with Iceberg spec",
        ));
    }
    Ok(())
}

pub(super) async fn verify(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    metadata: &TableMetadata,
    cache: Option<&std::path::Path>,
) -> Result<(), CatalogError> {
    let root = tree::table_location(repository, metadata.table_uuid);
    let cache = Index::open(cache).await;
    let mut index = BTreeMap::<String, VerifiedManifest>::new();
    let mut verified =
        lineage::Verifier::new(&metadata.schemas, &metadata.partition_specs, cache.clone());
    let mut remaining = MAX_REFERENCES;
    let (mut receipt, mut history_prefix) =
        prefix::Prefix::open(repository, layout, &root, metadata, &cache).await?;
    let (mut files, manifests) = history_prefix.take_inventory();
    for (path, descriptor) in manifests {
        index.insert(
            path,
            VerifiedManifest {
                descriptor,
                references: References::default(),
            },
        );
    }
    let vectors = metadata.format_version == 3;
    let specs = vectors.then(|| metadata.partition_ids()).transpose()?;
    let first_lineage = metadata
        .snapshots
        .iter()
        .filter(|snapshot| snapshot.first_row_id.is_some())
        .map(|snapshot| snapshot.sequence_number)
        .min();
    let mut snapshots: Vec<_> = metadata.snapshots.iter().collect();
    let mut history = if vectors {
        deletes::History::new(&snapshots)?
    } else {
        deletes::History::default()
    };
    if vectors {
        snapshots.sort_by_key(|snapshot| snapshot.sequence_number);
    }
    for snapshot in snapshots.into_iter().skip(history_prefix.count) {
        let location = &snapshot.manifest_list;
        let mut list = indexed(
            layout.store(),
            key(repository, layout, &root, location)?,
            location,
            Record::Manifest { preview: false },
            &cache,
        )
        .await?;
        history_prefix.observe(&mut receipt, location, &mut list);
        let paths = list.manifests;
        for (path, &descriptor) in &paths {
            if descriptor.sequence > snapshot.sequence_number {
                return Err(invalid(path, "Manifest sequence exceeds snapshot sequence"));
            }
            if let Some(previous) = index.get(path) {
                // An upgraded table assigns row IDs to reused v2 manifests in
                // the new list. Their Avro entries and inherited sequences stay fixed.
                if previous.descriptor
                    != (Manifest {
                        first_row: previous.descriptor.first_row,
                        ..descriptor
                    })
                {
                    return Err(invalid(path, "Conflicting Iceberg manifest descriptors"));
                }
                continue;
            }
            if index.len() >= MAX_REFERENCES {
                return Err(CatalogError::BadRequest(
                    "Too many Iceberg manifests in one table".into(),
                ));
            }
            let mut references = indexed(
                layout.store(),
                key(repository, layout, &root, path)?,
                path,
                Record::File {
                    vectors,
                    manifest: descriptor,
                    preview: false,
                },
                &cache,
            )
            .await?;
            history_prefix.observe(&mut receipt, path, &mut references);
            // A cached manifest can be reused under different table metadata.
            // Resolve its field IDs against this table even on a cache hit.
            if let Some(specs) = &specs {
                check_partition(path, descriptor, &references, specs)?;
            }
            // Rewritten v2 manifests may carry old position deletes. Only
            // the file sequence identifies when the physical file was added.
            if let Some(first) = first_lineage
                && let Some((location, _)) = references
                    .claims
                    .iter()
                    .find(|(_, claim)| claim.content == 1 && claim.file_sequence >= first)
            {
                return Err(invalid(
                    location,
                    "New v3 position deletes require deletion vectors",
                ));
            }
            // Multiple manifests can name the same paths. Bound the retained
            // summaries as well as the unique object inventory.
            remaining = remaining
                .checked_sub(references.claims.len() + references.vectors.len())
                .ok_or_else(|| invalid(path, "Too many live Iceberg manifest entries"))?;
            if receipt.is_some() {
                let descriptors = metadata.snapshots.len() + index.len() + 1;
                if !history_prefix.extend(path, descriptor, descriptors, &files, &references.files)
                {
                    receipt = None;
                }
            }
            for (location, length) in std::mem::take(&mut references.files) {
                insert(&mut files, location, length)?;
            }
            if !vectors {
                references = References::default();
            }
            index.insert(
                path.clone(),
                VerifiedManifest {
                    descriptor,
                    references,
                },
            );
        }
        if vectors {
            let next = metadata
                .next_row_id
                .ok_or_else(|| invalid(&snapshot.manifest_list, "Missing row allocation"))?;
            let upper = match snapshot.first_row_id {
                Some(first) => first
                    .checked_add(snapshot.added_rows.unwrap_or_default())
                    .ok_or_else(|| invalid(location, "Invalid snapshot row allocation"))?,
                None => next,
            };
            let live = check_snapshot(snapshot, &paths, &index, upper)?;
            verified
                .check(repository, layout, &root, &live, upper)
                .await?;
            history
                .observe(snapshot, &live, &verified, &root, layout.store())
                .await?;
        }
    }
    drop(index);
    for statistics in metadata
        .statistics
        .iter()
        .chain(&metadata.partition_statistics)
    {
        let path = statistics
            .get("statistics-path")
            .and_then(serde_json::Value::as_str);
        let size = statistics
            .get("file-size-in-bytes")
            .and_then(serde_json::Value::as_u64);
        let (Some(path), Some(size)) = (path, size) else {
            return Err(CatalogError::BadRequest(
                "Statistics need a path and file size".into(),
            ));
        };
        insert(&mut files, path.to_owned(), size)?;
    }

    // Full reads and version-bound range responses prove the object size.
    // Keep the independent inventory check for other partial reads.
    files.retain(|location, _| !verified.size_checked(location));
    inventory(repository, layout, metadata, &root, files).await?;
    // A failed inventory must leave the last complete receipt available.
    if let Some(id) = receipt
        && history_prefix.count < metadata.snapshots.len()
    {
        history_prefix.save(&cache, id, metadata).await;
    }
    Ok(())
}

async fn inventory(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    metadata: &TableMetadata,
    root: &str,
    files: Files,
) -> Result<(), CatalogError> {
    // A fresh listing proves presence after GC or restore. Never substitute
    // cached manifest results for the current object inventory.
    if files.len() >= 2 * HEAD_CONCURRENCY {
        let prefix = layout.table_path(&metadata.table_uuid.to_string());
        let mut wanted = files
            .iter()
            .map(|(location, size)| Ok((key(repository, layout, root, location)?, *size)))
            .collect::<Result<BTreeMap<_, _>, CatalogError>>()?;
        let mut inventory = layout.store().list_stream(&prefix);
        while let Some(object) = inventory.try_next().await.map_err(super::storage_failure)? {
            if wanted
                .remove(&object.location)
                .is_some_and(|size| size != object.size)
            {
                return Err(invalid(
                    object.location.as_ref(),
                    "Object size differs from Iceberg metadata",
                ));
            }
            if wanted.is_empty() {
                return Ok(());
            }
        }
        return Err(CatalogError::BadRequest(
            "Missing Iceberg table dependency".into(),
        ));
    }

    stream::iter(files)
        .map(|(location, size)| async move {
            let path = key(repository, layout, root, &location)?;
            let stored = layout
                .store()
                .head(&path)
                .await
                .map_err(|e| load_error(&location, e))?;
            if stored.size != size {
                return Err(invalid(
                    &location,
                    "Object size differs from Iceberg metadata",
                ));
            }
            Ok(())
        })
        .buffer_unordered(HEAD_CONCURRENCY)
        .try_for_each(|()| async { Ok(()) })
        .await
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Manifest {
    first_row: Option<i64>,
    size: u64,
    spec_id: i32,
    sequence: i64,
    content: i32,
}

#[derive(PartialEq, Serialize, Deserialize)]
struct Partition {
    spec_id: i32,
    values: BTreeMap<i32, PartitionValue>,
}

// Preserve logical types and float bits across index restarts. An untagged
// JSON number would conflate int and long, and lose NaN and signed zero.
#[derive(PartialEq, Serialize, Deserialize)]
enum PartitionValue {
    Null,
    Boolean(bool),
    Int(i32),
    Long(i64),
    Float(u32),
    Double(u64),
    String(String),
    Bytes(Vec<u8>),
    Fixed(Vec<u8>),
    Decimal(apache_avro::Decimal),
    Uuid(Uuid),
    Date(i32),
    Time(i64),
    Timestamp(i64),
    TimestampNs(i64),
    LocalTimestamp(i64),
    LocalTimestampNs(i64),
}

impl PartitionValue {
    fn parse(value: Value) -> ParseResult<Self> {
        Ok(match value {
            Value::Union(_, inner) => return Self::parse(*inner),
            Value::Null => Self::Null,
            Value::Boolean(v) => Self::Boolean(v),
            Value::Int(v) => Self::Int(v),
            Value::Long(v) => Self::Long(v),
            Value::Float(v) => Self::Float(v.to_bits()),
            Value::Double(v) => Self::Double(v.to_bits()),
            Value::String(v) => Self::String(v),
            Value::Bytes(v) => Self::Bytes(v),
            Value::Fixed(_, v) => Self::Fixed(v),
            Value::Decimal(v) => Self::Decimal(v),
            Value::Uuid(v) => Self::Uuid(v),
            Value::Date(v) => Self::Date(v),
            Value::TimeMicros(v) => Self::Time(v),
            Value::TimestampMicros(v) => Self::Timestamp(v),
            Value::TimestampNanos(v) => Self::TimestampNs(v),
            Value::LocalTimestampMicros(v) => Self::LocalTimestamp(v),
            Value::LocalTimestampNanos(v) => Self::LocalTimestampNs(v),
            _ => return Err("Invalid Iceberg partition value".into()),
        })
    }
}

// Inheritance follows the order of live records in the Avro stream.
// Sorting filenames later must not change a file's assigned row IDs.
#[derive(Serialize, Deserialize)]
enum Start {
    Explicit(i64),
    Inherited(i64),
}

#[derive(Serialize, Deserialize)]
struct DataFile {
    equality_ids: Vec<i32>,
    target: Option<String>,
    start: Start,
    rows: u64,
    size: u64,
    sequence: i64,
    partition: std::sync::Arc<Partition>,
}

pub(super) struct PreviewFile {
    pub(super) bytes: Bytes,
    pub(super) deleted: roaring::RoaringTreemap,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Vector {
    location: String,
    file_size: u64,
    range: std::ops::Range<u64>,
    pub(super) cardinality: u64,
}

impl Vector {
    pub(super) fn size(&self) -> u64 {
        self.range.end - self.range.start
    }
}

async fn scan_manifests(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    root: &str,
    metadata: &TableMetadata,
    snapshot: &super::metadata::Snapshot,
    cache: &Index,
    mut planner: Option<&mut scan::Planner>,
) -> Result<
    (
        BTreeMap<String, Manifest>,
        BTreeMap<String, VerifiedManifest>,
    ),
    CatalogError,
> {
    use super::preview::unsupported;
    let manifest_list = &snapshot.manifest_list;
    let format_version = metadata.format_version;
    let mut manifests = indexed(
        layout.store(),
        key(repository, layout, root, manifest_list)?,
        manifest_list,
        Record::Manifest { preview: true },
        cache,
    )
    .await?;
    let mut stored_bytes = manifests.encoded_bytes;
    if manifests.preview_blocked {
        return Err(super::preview::unsupported(
            "The snapshot uses encrypted or unsupported manifests",
        ));
    }
    let limit_files = if planner.is_some() {
        MAX_REFERENCES
    } else {
        PREVIEW_FILE_LIMIT
    };
    let limit = || {
        unsupported(&format!(
            "The snapshot exceeds the {limit_files}-manifest or {limit_files}-file limit"
        ))
    };
    if manifests.files.len() > limit_files {
        return Err(limit());
    }
    let specs = metadata.partition_ids()?;
    // Reject a foreign path or inconsistent descriptor even if its summary
    // would exclude the manifest from the physical read.
    for (path, manifest) in &manifests.manifests {
        key(repository, layout, root, path)?;
        if manifest.sequence > snapshot.sequence_number || !specs.contains_key(&manifest.spec_id) {
            return Err(invalid(path, "Invalid manifest sequence or partition spec"));
        }
    }
    if let Some(plan) = &mut planner {
        plan.select(metadata, &mut manifests);
    }
    // A delete can apply to data in another manifest. Keep the complete
    // selected set for that verifier, and the original browser preview cap.
    let stream_data = planner.is_some() && manifests.manifests.values().all(|m| m.content == 0);
    let byte_limit = if stream_data {
        128 << 20
    } else {
        PREVIEW_STORED_MANIFEST_BYTES
    };
    // Delete verification joins records across manifests. Charge both
    // per-file working state and variable-width partition and path data.
    let mut retained = 32usize << 20;
    for descriptor in manifests.manifests.values() {
        if descriptor.size > PREVIEW_MANIFEST_BYTES || descriptor.size > byte_limit - stored_bytes {
            return Err(unsupported("The snapshot exceeds the manifest byte limit"));
        }
        stored_bytes += descriptor.size;
    }
    let mut index = BTreeMap::new();
    let mut count = 0;
    let mut paths = BTreeMap::new();
    let mut pages = stream::iter(manifests.manifests).map(|(location, descriptor)| async move {
        let entries = indexed(
            layout.store(),
            key(repository, layout, root, &location)?,
            &location,
            Record::File {
                vectors: format_version == 3,
                manifest: descriptor,
                preview: true,
            },
            cache,
        )
        .await?;
        if entries.preview_blocked {
            return Err(unsupported(
                "The snapshot uses encrypted files or data outside the supported Parquet format",
            ));
        }
        Ok::<_, CatalogError>((location, descriptor, entries))
    }).buffered(if stream_data { 2 } else { 1 }).boxed();
    while let Some((location, descriptor, entries)) = pages.try_next().await? {
        check_partition(&location, descriptor, &entries, &specs)?;
        count += entries.claims.len() + entries.vectors.len();
        if count > limit_files {
            return Err(limit());
        }
        if planner.is_some() && !stream_data {
            let weight = entries.delete_weight()?;
            retained = retained.checked_sub(weight).ok_or_else(|| {
                unsupported("Query exceeds the delete-aware manifest memory budget")
            })?;
        }
        index.insert(
            location.clone(),
            VerifiedManifest {
                descriptor,
                references: entries,
            },
        );
        if stream_data && let Some(plan) = &mut planner {
            let live = check_snapshot(
                snapshot,
                std::iter::once((&location, &descriptor)),
                &index,
                metadata.next_row_id.unwrap_or(i64::MAX),
            )?;
            plan.page(repository, layout, root, metadata, live)?;
            index.clear();
        } else {
            paths.insert(location, descriptor);
        }
    }
    Ok((paths, index))
}

pub(super) async fn preview_files(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    root: &str,
    metadata: &TableMetadata,
    snapshot: &super::metadata::Snapshot,
) -> Result<Vec<PreviewFile>, CatalogError> {
    use super::preview::{MAX_DATA_BYTES, MAX_ROWS, MAX_VECTOR_BYTES, unsupported};
    let (manifests, index) = scan_manifests(
        repository,
        layout,
        root,
        metadata,
        snapshot,
        &Index::default(),
        None,
    )
    .await?;
    let upper = metadata.next_row_id.unwrap_or(i64::MAX);
    let live = check_snapshot(snapshot, &manifests, &index, upper)?;
    let mut bytes = 0;
    let mut rows = [0, 0];
    for file in live.values() {
        let vector_bytes = file.vector.as_ref().map_or(0, Vector::size);
        if file.claim.size == 0
            || vector_bytes > MAX_VECTOR_BYTES
            || file.claim.size.saturating_add(vector_bytes) > MAX_DATA_BYTES - bytes
        {
            return Err(unsupported(
                "The snapshot exceeds the browser scan byte limit",
            ));
        }
        bytes += file.claim.size + vector_bytes;
        rows[usize::from(file.claim.content != 0)] += file.claim.rows;
        rows[1] += file.vector.as_ref().map_or(0, |v| v.cardinality);
        if rows.iter().any(|n| *n > u64::from(MAX_ROWS)) {
            return Err(unsupported(
                "The snapshot exceeds the browser data or delete row limit",
            ));
        }
    }
    let mut verified = lineage::Verifier::preview(metadata);
    verified
        .check(repository, layout, root, &live, upper)
        .await
        .map_err(|e| match e {
            CatalogError::BadRequest(reason) => {
                unsupported(&format!("Invalid Iceberg data or delete file: {reason}"))
            }
            other => other,
        })?;
    deletes::State::new(snapshot, &live, &verified, root)?.preview()
}

fn insert(files: &mut Files, path: String, size: u64) -> Result<(), CatalogError> {
    if files.get(&path).is_some_and(|existing| *existing != size) {
        return Err(invalid(&path, "Conflicting Iceberg file sizes"));
    }
    files.insert(path, size);
    if files.len() > MAX_REFERENCES {
        return Err(CatalogError::BadRequest(
            "Too many Iceberg file references in one table".into(),
        ));
    }
    Ok(())
}

pub(super) fn key(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    root: &str,
    location: &str,
) -> Result<object_store::path::Path, CatalogError> {
    validate_location(root, location)?;
    let key = tree::storage_key(repository, location)
        .filter(|key| key.len() <= 1024)
        .ok_or_else(|| invalid(location, "Invalid Iceberg storage key"))?;
    Ok(layout.table_path(&key))
}

fn validate_location(root: &str, location: &str) -> Result<(), CatalogError> {
    let relative = location
        .strip_prefix(root)
        .and_then(|value| value.strip_prefix('/'));
    if !relative.is_some_and(|path| {
        path.split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
            && !path.chars().any(char::is_control)
    }) {
        return Err(invalid(
            location,
            "Iceberg file is outside the table's storage",
        ));
    }
    Ok(())
}

pub(super) async fn read(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    root: &str,
    location: &str,
    size: Option<u64>,
    limit: u64,
) -> Result<Bytes, CatalogError> {
    let path = key(repository, layout, root, location)?;
    let (bytes, _) = layout
        .store()
        .get_with_etag_bounded(&path, limit)
        .await
        .map_err(|error| load_error(location, error))?;
    if size.is_some_and(|expected| bytes.len() as u64 != expected) {
        return Err(invalid(
            location,
            "Object size differs from Iceberg metadata",
        ));
    }
    Ok(bytes)
}

fn invalid(location: &str, reason: &str) -> CatalogError {
    let location = location
        .chars()
        .take(512)
        .flat_map(char::escape_debug)
        .collect::<String>();
    CatalogError::BadRequest(format!("{reason}: {location}"))
}

pub(super) fn load_error(location: &str, error: StorageError) -> CatalogError {
    match error {
        StorageError::NotFound { .. } => {
            invalid(location, "Iceberg file is missing, upload it first")
        }
        StorageError::CorruptObject { .. } => {
            invalid(location, "Invalid or oversized Iceberg file")
        }
        error => super::storage_failure(error),
    }
}

#[derive(Clone, Copy, Serialize)]
enum Record {
    Manifest {
        preview: bool,
    },
    File {
        vectors: bool,
        manifest: Manifest,
        preview: bool,
    },
}

async fn indexed(
    store: &Store,
    path: object_store::path::Path,
    location: &str,
    record: Record,
    cache: &Index,
) -> Result<References, CatalogError> {
    let expected = match record {
        Record::Manifest { .. } => None,
        Record::File { manifest, .. } => Some(manifest.size),
    };
    let preview = match record {
        Record::File { preview, .. } | Record::Manifest { preview } => preview,
    };
    let limit = if preview {
        PREVIEW_MANIFEST_BYTES
    } else {
        MAX_AVRO_BYTES
    };
    let (mut references, size, hit, version) = cache
        .load(
            store,
            &path,
            limit,
            record,
            |error| load_error(location, error),
            move |bytes| {
                parse_container(bytes, record).map_err(|error| {
                    CatalogError::BadRequest(format!("Invalid Iceberg Avro metadata: {error}"))
                })
            },
        )
        .await?;
    if expected.is_some_and(|expected| expected != size) {
        return Err(invalid(
            location,
            "Object size differs from Iceberg metadata",
        ));
    }
    references.version = version;
    if hit {
        cache.version_hit(size);
    }
    Ok(references)
}

fn parse_container(bytes: &[u8], record: Record) -> ParseResult<References> {
    let limit = if matches!(
        record,
        Record::Manifest { preview: true } | Record::File { preview: true, .. }
    ) {
        PREVIEW_MANIFEST_BYTES
    } else {
        MAX_AVRO_BYTES
    } as usize;
    let mut references = References {
        encoded_bytes: bytes.len() as u64,
        ..Default::default()
    };
    iceberg_avro::visit_with_schema(bytes, limit, |schema, value| {
        if matches!(
            record,
            Record::File { vectors: true, .. } | Record::File { preview: true, .. }
        ) && references.partition_fields.is_none()
        {
            references.partition_fields = Some(partition_fields(schema)?);
        }
        if let Some((path, size)) = reference(value, record, &mut references)?
            && let Some(existing) = references.files.insert(path, size)
            && existing != size
        {
            return Err("Conflicting or repeated Avro file references".into());
        }
        Ok(())
    })?;
    Ok(references)
}

// File writers may escape or rename Avro fields. Iceberg identifies
// partition values by the field IDs in the writer schema.
fn partition_fields(mut schema: &Schema) -> ParseResult<BTreeMap<String, i32>> {
    for name in ["data_file", "partition"] {
        let Schema::Record(record) = schema else {
            return Err("Expected an Iceberg Avro record".into());
        };
        schema = &record
            .fields
            .iter()
            .find(|field| field.name == name)
            .ok_or("Missing Iceberg partition schema")?
            .schema;
    }
    let Schema::Record(tuple) = schema else {
        return Err("Invalid Iceberg partition tuple".into());
    };
    let mut fields = BTreeMap::new();
    let mut seen = std::collections::BTreeSet::new();
    for field in &tuple.fields {
        let id = field
            .custom_attributes
            .get("field-id")
            .and_then(serde_json::Value::as_u64)
            .and_then(|id| i32::try_from(id).ok())
            .ok_or("Missing or invalid partition field ID")?;
        if !seen.insert(id) || fields.insert(field.name.clone(), id).is_some() {
            return Err("Duplicate Iceberg partition field".into());
        }
    }
    Ok(fields)
}

fn reference(
    value: Value,
    record: Record,
    references: &mut References,
) -> ParseResult<Option<(String, u64)>> {
    fn fields(value: Value) -> ParseResult<BTreeMap<String, Value>> {
        match value {
            Value::Record(fields) => Ok(fields.into_iter().collect()),
            _ => Err("Expected an Avro record".into()),
        }
    }
    fn int(fields: &BTreeMap<String, Value>, name: &str) -> ParseResult<i32> {
        match fields.get(name) {
            Some(Value::Int(value)) if *value >= 0 => Ok(*value),
            None => Ok(0), // V1 manifests inherit zero for absent fields.
            _ => Err("Invalid manifest integer field".into()),
        }
    }
    fn path(
        fields: &BTreeMap<String, Value>,
        name: &str,
        length: &str,
    ) -> ParseResult<(String, u64)> {
        match (fields.get(name), fields.get(length)) {
            (Some(Value::String(path)), Some(Value::Long(size))) => {
                Ok((path.clone(), u64::try_from(*size)?))
            }
            _ => Err("Missing Iceberg file path or size".into()),
        }
    }

    let mut entry = fields(value)?;
    match record {
        Record::Manifest { .. } => {
            let (path, size) = path(&entry, "manifest_path", "manifest_length")?;
            let content = int(&entry, "content")?;
            references.preview_blocked |= content > 1 || encrypted(entry.get("key_metadata"));
            if matches!(record, Record::Manifest { preview: true })
                && let Some(Value::Array(fields)) = optional(entry.get("partitions"))
            {
                references
                    .summaries
                    .insert(path.clone(), fields.iter().map(Summary::from).collect());
            }
            let manifest = Manifest {
                first_row: row_id(&entry)?,
                size,
                content,
                spec_id: int(&entry, "partition_spec_id")?,
                sequence: sequence(entry.get("sequence_number"), 0)?,
            };
            if references
                .manifests
                .insert(path.clone(), manifest)
                .is_some()
            {
                return Err("Repeated Iceberg manifest".into());
            }
            Ok(Some((path, size)))
        }
        Record::File {
            vectors,
            manifest,
            preview,
        } => {
            let status = match entry.remove("status") {
                Some(Value::Int(2)) => return Ok(None), // Deleted entries do not contribute files to this snapshot.
                Some(Value::Int(status @ (0 | 1))) => status,
                _ => return Err("Invalid Iceberg manifest entry status".into()),
            };
            let mut file = fields(entry.remove("data_file").ok_or("Missing data_file")?)?;
            let (path, size) = path(&file, "file_path", "file_size_in_bytes")?;
            let (is_vector, is_parquet) = match file.get("file_format") {
                Some(Value::String(format)) => (
                    format.eq_ignore_ascii_case("puffin"),
                    format.eq_ignore_ascii_case("parquet"),
                ),
                _ => (false, false),
            };
            let sequence_field = entry.get("sequence_number");
            let file_field = entry.get("file_sequence_number");
            // Only added files inherit sequences. A v1 manifest predates both
            // fields and its files have the reserved sequence zero.
            if status == 0
                && (manifest.sequence > 0 || sequence_field.is_some() || file_field.is_some())
                && (optional(sequence_field).is_none() || optional(file_field).is_none())
            {
                return Err("Existing Iceberg file has no data or file sequence number".into());
            }
            let file_sequence = sequence(file_field, manifest.sequence)?;
            let sequence = sequence(sequence_field, manifest.sequence)?;
            if sequence > file_sequence || file_sequence > manifest.sequence {
                return Err("Invalid Iceberg data or file sequence number".into());
            }
            if !vectors && !preview && !is_vector {
                return Ok(Some((path, size)));
            }
            let content = int(&file, "content")?;
            if content > 2 || manifest.content != i32::from(content != 0) {
                return Err("Iceberg file and manifest content disagree".into());
            }
            let rows = match file.get("record_count") {
                Some(Value::Long(count)) => u64::try_from(*count)?,
                _ => return Err("Missing Iceberg record count".into()),
            };
            if content == 2 && rows == 0 {
                return Err("Empty equality delete file".into());
            }
            let first = row_id(&file)?;
            if content != 0 && first.is_some() {
                return Err("Delete files cannot assign row IDs".into());
            }
            let start = match first {
                Some(base) => {
                    base.checked_add(i64::try_from(rows)?)
                        .ok_or("Iceberg file row ID overflow")?;
                    Start::Explicit(base)
                }
                None => {
                    let offset = references.inherited_rows;
                    if content == 0 {
                        references.inherited_rows = offset
                            .checked_add(i64::try_from(rows)?)
                            .ok_or("Iceberg row ID overflow")?;
                    }
                    Start::Inherited(offset)
                }
            };
            if (vectors || preview) && !is_vector {
                let format = match file.get("file_format") {
                    _ if is_parquet => physical::Format::Parquet,
                    Some(Value::String(name)) if name.eq_ignore_ascii_case("avro") => {
                        physical::Format::Avro
                    }
                    _ => return Err("Unsupported Iceberg v3 physical file format".into()),
                };
                let claim = physical::Claim {
                    format,
                    rows,
                    size,
                    file_sequence,
                    content,
                };
                if references.claims.insert(path.clone(), claim).is_some() {
                    return Err("Repeated Iceberg physical file".into());
                }
            }
            let mut partition = Partition {
                spec_id: manifest.spec_id,
                values: BTreeMap::new(),
            };
            if let Some(ids) = &references.partition_fields {
                for (name, value) in fields(file.remove("partition").ok_or("Missing partition")?)? {
                    let id = ids.get(&name).ok_or("Unknown Iceberg partition field")?;
                    partition.values.insert(*id, PartitionValue::parse(value)?);
                }
                if partition.values.len() != ids.len() {
                    return Err("Incomplete Iceberg partition tuple".into());
                }
            }
            let target = if content == 1 && !is_vector {
                match optional(file.get("referenced_data_file")) {
                    None => None,
                    Some(Value::String(target)) => Some(target.clone()),
                    _ => return Err("Invalid Iceberg position delete target".into()),
                }
            } else {
                None
            };
            let equality_ids = equality::ids(content, optional(file.get("equality_ids")))?;
            let data = DataFile {
                equality_ids,
                target,
                start,
                size,
                rows,
                sequence,
                partition: partition.into(),
            };
            references.preview_blocked |= encrypted(file.get("key_metadata"));
            if is_vector {
                if !vectors {
                    return Err("Deletion vectors require Iceberg format version 3".into());
                }
                let (target, range) = deletion_vector(&file)?;
                let vector = Vector {
                    location: path.clone(),
                    file_size: size,
                    range,
                    cardinality: rows,
                };
                if references
                    .vectors
                    .insert(target.to_owned(), (data, vector))
                    .is_some()
                {
                    return Err(
                        "Two deletion vectors in a manifest target the same data file".into(),
                    );
                }
            } else {
                references.preview_blocked |= content == 0 && !is_parquet;
                if references.records.insert(path.clone(), data).is_some() {
                    return Err("Repeated Iceberg content file".into());
                }
            }
            Ok(Some((path, size)))
        }
    }
}

fn row_id(fields: &BTreeMap<String, Value>) -> ParseResult<Option<i64>> {
    match optional(fields.get("first_row_id")) {
        None => Ok(None),
        Some(Value::Long(id)) if *id >= 0 => Ok(Some(*id)),
        _ => Err("Invalid Iceberg first row ID".into()),
    }
}

fn optional(value: Option<&Value>) -> Option<&Value> {
    match value? {
        Value::Union(_, value) => optional(Some(value)),
        Value::Null => None,
        value => Some(value),
    }
}

fn sequence(value: Option<&Value>, inherited: i64) -> ParseResult<i64> {
    match optional(value) {
        Some(Value::Long(sequence)) if *sequence >= 0 => Ok(*sequence),
        None => Ok(inherited),
        _ => Err("Invalid Iceberg sequence number".into()),
    }
}

fn encrypted(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Union(_, inner)) => !matches!(inner.as_ref(), Value::Null),
        _ => true,
    }
}

fn deletion_vector(fields: &BTreeMap<String, Value>) -> ParseResult<(&str, std::ops::Range<u64>)> {
    let (
        Some(Value::String(target)),
        Some(Value::Long(offset)),
        Some(Value::Long(length)),
        Some(Value::Long(size)),
        Some(Value::Int(1)),
    ) = (
        optional(fields.get("referenced_data_file")),
        optional(fields.get("content_offset")),
        optional(fields.get("content_size_in_bytes")),
        fields.get("file_size_in_bytes"),
        fields.get("content"),
    )
    else {
        return Err("A deletion vector needs a target data file and byte range".into());
    };
    if *offset < 4 || *length <= 0 || !offset.checked_add(*length).is_some_and(|end| end <= *size) {
        return Err("Deletion vector range exceeds its Puffin file".into());
    }
    Ok((
        target,
        u64::try_from(*offset)?..u64::try_from(offset + length)?,
    ))
}

#[cfg(test)]
pub(super) mod versions;

#[cfg(test)]
mod tests;
