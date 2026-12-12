use std::collections::{BTreeMap, BTreeSet};

use apache_avro::types::Value;
use bytes::Bytes;
use crab_metadata::iceberg_avro::{self, ParseResult};
use crab_storage::{StorageError, Store, StoreLayout};
use futures_util::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};

use super::{CatalogError, metadata::TableMetadata, tree};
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
    files: Files,
    preview_blocked: bool,
    manifests: BTreeMap<String, Manifest>,
    data: BTreeMap<String, DataFile>,
    vectors: BTreeMap<String, (DataFile, Vector)>,
    inherited_rows: i64,
    explicit_ranges: Vec<(i64, i64)>,
}

struct VerifiedManifest {
    descriptor: Manifest,
    references: References,
}

// Read shared manifests once, but never use a different snapshot's files to
// resolve deletes. A replacement vector is independent of earlier snapshots.
fn check_snapshot<'a>(
    snapshot: &super::metadata::Snapshot,
    paths: &BTreeMap<String, Manifest>,
    index: &'a BTreeMap<String, VerifiedManifest>,
    checked: &mut BTreeSet<(String, String, u64)>,
) -> Result<Vec<(&'a Vector, u64)>, CatalogError> {
    let mut data = BTreeMap::new();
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
        if let Some(first) = snapshot.first_row_id {
            let upper = first
                .checked_add(snapshot.added_rows.unwrap_or_default())
                .ok_or_else(|| invalid(path, "Invalid snapshot row allocation"))?;
            if entries.explicit_ranges.iter().any(|&(_, end)| end > upper) {
                return Err(invalid(path, "Data file exceeds snapshot row allocation"));
            }
            ranges.extend_from_slice(&entries.explicit_ranges);
            if let Some(start) = descriptor.first_row {
                let end = start
                    .checked_add(entries.inherited_rows)
                    .filter(|end| *end <= upper)
                    .ok_or_else(|| invalid(path, "Manifest exceeds snapshot row allocation"))?;
                if descriptor.content != 0
                    || (descriptor.sequence == snapshot.sequence_number && start < first)
                {
                    return Err(invalid(path, "Invalid manifest first row ID"));
                }
                if start < end {
                    ranges.push((start, end));
                }
            } else if entries.inherited_rows > 0 {
                return Err(invalid(path, "Data manifest is missing its first row ID"));
            }
        }
        for (file, record) in &entries.data {
            if data.insert(file, record).is_some() {
                return Err(invalid(file, "Duplicate live data file"));
            }
        }
        for (target, pair) in &entries.vectors {
            if vectors.insert(target, (path, pair)).is_some() {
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
    let mut pending = Vec::new();
    for (target, (manifest, (delete, vector))) in vectors {
        let Some(file) = data.get(target) else {
            return Err(invalid(
                target,
                "A deletion vector targets a file outside its snapshot",
            ));
        };
        applicable(file, delete, vector)?;
        if checked.insert((manifest.clone(), target.clone(), file.rows)) {
            pending.push((vector, file.rows));
        }
    }
    Ok(pending)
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

pub(super) async fn verify(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    metadata: &TableMetadata,
    cache: Option<&std::path::Path>,
) -> Result<(), CatalogError> {
    let root = tree::table_location(repository, metadata.table_uuid);
    let mut index = BTreeMap::<String, VerifiedManifest>::new();
    let mut checked = BTreeSet::new();
    let mut remaining = MAX_REFERENCES;
    let mut files = Files::new();
    let vectors = metadata.format_version == 3;
    for snapshot in &metadata.snapshots {
        let content = read(
            repository,
            layout,
            &root,
            &snapshot.manifest_list,
            None,
            MAX_AVRO_BYTES,
        )
        .await?;
        let paths = indexed(content, Record::Manifest { preview: false }, cache)
            .await?
            .manifests;
        for (path, &descriptor) in &paths {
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
            let content = read(
                repository,
                layout,
                &root,
                path,
                Some(descriptor.size),
                MAX_AVRO_BYTES,
            )
            .await?;
            let mut references = indexed(
                content,
                Record::File {
                    vectors,
                    manifest: descriptor,
                    preview: false,
                },
                cache,
            )
            .await?;
            // Multiple manifests can name the same paths. Bound the retained
            // summaries as well as the unique object inventory.
            remaining = remaining
                .checked_sub(references.data.len() + references.vectors.len())
                .ok_or_else(|| invalid(path, "Too many live Iceberg manifest entries"))?;
            for (location, length) in std::mem::take(&mut references.files) {
                insert(&mut files, location, length)?;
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
            let pending = check_snapshot(snapshot, &paths, &index, &mut checked)?;
            for (vector, rows) in pending {
                if vector.size() > MAX_AVRO_BYTES {
                    return Err(invalid(&vector.location, "Deletion vector exceeds 32 MiB"));
                }
                let bytes = vector.read(repository, layout, &root).await?;
                let cardinality = vector.cardinality;
                if !tokio::task::spawn_blocking(move || {
                    super::preview::decode_vector(&bytes, cardinality, rows, |_| {}).is_some()
                })
                .await
                .map_err(|_| CatalogError::Internal("Deletion vector reader failed".into()))?
                {
                    return Err(invalid(
                        &vector.location,
                        "Corrupt deletion vector or position outside the data file",
                    ));
                }
            }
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

    // A fresh listing proves presence after GC or restore. Never substitute
    // cached manifest results for the current object inventory.
    if files.len() >= 2 * HEAD_CONCURRENCY {
        let prefix = layout.table_path(&metadata.table_uuid.to_string());
        let mut wanted = files
            .iter()
            .map(|(location, size)| Ok((key(repository, layout, &root, location)?, *size)))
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
        .map(|(location, size)| {
            let root = &root;
            async move {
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
            }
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
    values: BTreeMap<String, PartitionValue>,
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

#[derive(Serialize, Deserialize)]
struct DataFile {
    rows: u64,
    size: u64,
    sequence: i64,
    partition: Partition,
}

pub(super) struct PreviewFile {
    pub(super) size: u64,
    pub(super) vector: Option<Vector>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Vector {
    location: String,
    range: std::ops::Range<u64>,
    pub(super) cardinality: u64,
}

impl Vector {
    pub(super) fn size(&self) -> u64 {
        self.range.end - self.range.start
    }

    pub(super) async fn read(
        &self,
        repository: Uuid,
        layout: &StoreLayout<Store>,
        root: &str,
    ) -> Result<Bytes, CatalogError> {
        let path = key(repository, layout, root, &self.location)?;
        let bytes = layout
            .store()
            .range_get(&path, self.range.clone())
            .await
            .map_err(|error| load_error(&self.location, error))?;
        if bytes.len() as u64 != self.size() {
            return Err(invalid(
                &self.location,
                "Incomplete Iceberg deletion vector range",
            ));
        }
        Ok(bytes)
    }
}

pub(super) async fn preview_files(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    root: &str,
    manifest_list: &str,
    format_version: u8,
) -> Result<BTreeMap<String, PreviewFile>, CatalogError> {
    let list = read(
        repository,
        layout,
        root,
        manifest_list,
        None,
        PREVIEW_MANIFEST_BYTES,
    )
    .await?;
    let mut stored_bytes = list.len() as u64;
    let manifests = records(list, Record::Manifest { preview: true }).await?;
    if manifests.preview_blocked {
        return Err(super::preview::unsupported(
            "The snapshot uses encrypted or unsupported manifests",
        ));
    }
    let limit = || {
        super::preview::unsupported("The snapshot exceeds the 64-manifest or 64-file browser limit")
    };
    if manifests.files.len() > PREVIEW_FILE_LIMIT {
        return Err(limit());
    }
    let mut files = BTreeMap::new();
    let mut vectors = BTreeMap::new();
    for (location, descriptor) in manifests.manifests {
        let size = descriptor.size;
        if size > PREVIEW_MANIFEST_BYTES || size > PREVIEW_STORED_MANIFEST_BYTES - stored_bytes {
            return Err(super::preview::unsupported(
                "The snapshot exceeds the manifest byte limit",
            ));
        }
        stored_bytes += size;
        let manifest = read(
            repository,
            layout,
            root,
            &location,
            Some(size),
            PREVIEW_MANIFEST_BYTES,
        )
        .await?;
        let entries = records(
            manifest,
            Record::File {
                vectors: format_version == 3,
                manifest: descriptor,
                preview: true,
            },
        )
        .await?;
        if entries.preview_blocked {
            return Err(super::preview::unsupported(
                "The snapshot has legacy delete files or data outside the supported Parquet format",
            ));
        }
        for (path, data) in entries.data {
            if files.insert(path, data).is_some() {
                return Err(super::preview::unsupported(
                    "The snapshot references a data file more than once",
                ));
            }
        }
        for (target, vector) in entries.vectors {
            if vectors.insert(target, vector).is_some() {
                return Err(super::preview::unsupported(
                    "Multiple deletion vectors target one data file",
                ));
            }
        }
        if files.len() > PREVIEW_FILE_LIMIT || vectors.len() > PREVIEW_FILE_LIMIT {
            return Err(limit());
        }
    }
    if vectors.keys().any(|target| !files.contains_key(target)) {
        return Err(super::preview::unsupported(
            "A deletion vector targets a file outside the selected snapshot",
        ));
    }
    files
        .into_iter()
        .map(|(path, data)| {
            let vector = if let Some((delete, vector)) = vectors.remove(&path) {
                applicable(&data, &delete, &vector)?;
                Some(vector)
            } else {
                None
            };
            Ok((
                path,
                PreviewFile {
                    size: data.size,
                    vector,
                },
            ))
        })
        .collect()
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

fn key(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    root: &str,
    location: &str,
) -> Result<object_store::path::Path, CatalogError> {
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
    let key = tree::storage_key(repository, location)
        .filter(|key| key.len() <= 1024)
        .ok_or_else(|| invalid(location, "Invalid Iceberg storage key"))?;
    Ok(layout.table_path(&key))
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

fn load_error(location: &str, error: StorageError) -> CatalogError {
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

#[derive(Clone, Copy)]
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

async fn records(bytes: Bytes, record: Record) -> Result<References, CatalogError> {
    indexed(bytes, record, None).await
}

async fn indexed(
    bytes: Bytes,
    record: Record,
    cache: Option<&std::path::Path>,
) -> Result<References, CatalogError> {
    let path = cache.map(std::path::Path::to_owned);
    tokio::task::spawn_blocking(move || {
        let Some(path) = path else {
            return parse_container(&bytes, record);
        };
        let key = super::manifest_cache::key(
            &bytes,
            match record {
                Record::Manifest { .. } => None,
                Record::File {
                    vectors, manifest, ..
                } => Some((vectors, manifest)),
            },
        )?;
        let mut db = super::manifest_cache::open(&path);
        if let Some(hit) = db
            .as_ref()
            .and_then(|db| super::manifest_cache::lookup(db, &key))
        {
            return Ok(hit);
        }
        let refs = parse_container(&bytes, record)?;
        if let Some(db) = db.as_mut() {
            super::manifest_cache::save(db, &key, &refs);
        }
        Ok(refs)
    })
    .await
    .map_err(|error| {
        tracing::error!(?error, "Iceberg manifest reader failed");
        CatalogError::Internal("Iceberg manifest reader failed".into())
    })?
    .map_err(|error| CatalogError::BadRequest(format!("Invalid Iceberg Avro metadata: {error}")))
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
    let mut references = References::default();
    iceberg_avro::visit(bytes, limit, |value| {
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
            let first = row_id(&file)?;
            if content != 0 && first.is_some() {
                return Err("Delete files cannot assign row IDs".into());
            }
            if let Some(start) = first {
                let end = start
                    .checked_add(i64::try_from(rows)?)
                    .ok_or("Iceberg file row ID overflow")?;
                if start < end {
                    references.explicit_ranges.push((start, end));
                }
            } else if content == 0 {
                references.inherited_rows = references
                    .inherited_rows
                    .checked_add(i64::try_from(rows)?)
                    .ok_or("Iceberg row ID overflow")?;
            }
            let sequence_field = entry.get("sequence_number");
            if status == 0 && sequence_field.is_some() && optional(sequence_field).is_none() {
                return Err("Existing Iceberg file has no data sequence number".into());
            }
            let inherited = if status == 1 { manifest.sequence } else { 0 };
            let file_sequence = sequence(entry.get("file_sequence_number"), manifest.sequence)?;
            let sequence = sequence(sequence_field, inherited)?;
            if sequence > file_sequence || file_sequence > manifest.sequence {
                return Err("Invalid Iceberg data or file sequence number".into());
            }
            let partition = Partition {
                spec_id: manifest.spec_id,
                values: fields(file.remove("partition").ok_or("Missing partition")?)?
                    .into_iter()
                    .map(|(name, value)| Ok((name, PartitionValue::parse(value)?)))
                    .collect::<ParseResult<_>>()?,
            };
            let data = DataFile {
                size,
                rows,
                sequence,
                partition,
            };
            references.preview_blocked |= encrypted(file.get("key_metadata"));
            if is_vector {
                if !vectors {
                    return Err("Deletion vectors require Iceberg format version 3".into());
                }
                let (target, range) = deletion_vector(&file)?;
                let vector = Vector {
                    location: path.clone(),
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
            } else if content == 0 {
                references.preview_blocked |= !is_parquet;
                if references.data.insert(path.clone(), data).is_some() {
                    return Err("Repeated Iceberg data file".into());
                }
            } else {
                references.preview_blocked = true;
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
mod tests {
    use super::*;

    #[test]
    fn partition_index_preserves_types_and_float_bits() {
        for value in [
            Value::Float(f32::NAN),
            Value::Double(-0.0),
            Value::Long(i64::MAX),
            Value::Int(0),
            Value::Null,
        ] {
            let part = PartitionValue::parse(value).unwrap();
            let encoded = serde_json::to_vec(&part).unwrap();
            assert!(serde_json::from_slice::<PartitionValue>(&encoded).unwrap() == part);
        }
    }

    #[test]
    fn vector_applicability_includes_spec_partition_sequence_and_cardinality() {
        let file = |spec_id, part, sequence, rows| DataFile {
            size: 1,
            sequence,
            rows,
            partition: Partition {
                spec_id,
                values: BTreeMap::from([("region".to_owned(), PartitionValue::Int(part))]),
            },
        };
        let target = file(2, 4, 7, 3);
        for (spec, partition, sequence, cardinality, valid) in [
            (2, 4, 7, 3, true),
            (2, 4, 8, 2, true),
            (1, 4, 8, 2, false),
            (2, 5, 8, 2, false),
            (2, 4, 6, 2, false),
            (2, 4, 8, 4, false),
        ] {
            let delete = file(spec, partition, sequence, cardinality);
            let vector = Vector {
                location: "vector.puffin".to_owned(),
                range: 4..8,
                cardinality,
            };
            assert_eq!(applicable(&target, &delete, &vector).is_ok(), valid);
        }
    }
}
