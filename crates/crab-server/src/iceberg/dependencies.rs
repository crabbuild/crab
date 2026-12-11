use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
};

use apache_avro::{Schema, from_avro_datum, types::Value};
use bytes::Bytes;
use crab_storage::{StorageError, Store, StoreLayout};
use futures_util::{StreamExt, TryStreamExt, stream};

use super::{CatalogError, metadata::TableMetadata, tree};
use uuid::Uuid;

const MAX_AVRO_BYTES: u64 = 32 * 1024 * 1024;
const PREVIEW_FILE_LIMIT: usize = 64;
const PREVIEW_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
const PREVIEW_STORED_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
const MAX_REFERENCES: usize = 100_000;
const HEAD_CONCURRENCY: usize = 16;

type Files = BTreeMap<String, u64>;

#[derive(Default)]
struct References {
    files: Files,
    data_files: BTreeSet<String>,
    vector_targets: BTreeSet<String>,
    preview_blocked: bool,
    preview_manifests: BTreeMap<String, Manifest>,
    preview_data: BTreeMap<String, DataFile>,
    preview_vectors: BTreeMap<String, (DataFile, Vector)>,
}

pub(super) async fn verify(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    metadata: &TableMetadata,
) -> Result<(), CatalogError> {
    let root = tree::table_location(repository, metadata.table_uuid);
    let mut manifests = Files::new();
    let mut lists = BTreeSet::new();
    for snapshot in &metadata.snapshots {
        if lists.insert(&snapshot.manifest_list) {
            let content = read(
                repository,
                layout,
                &root,
                &snapshot.manifest_list,
                None,
                MAX_AVRO_BYTES,
            )
            .await?;
            for (path, size) in records(content, Record::Manifest { preview: false })
                .await?
                .files
            {
                insert(&mut manifests, path, size)?;
            }
        }
    }

    let mut files = Files::new();
    let mut data_files = BTreeSet::new();
    let mut vector_targets = BTreeSet::new();
    for (path, size) in manifests {
        let content = read(repository, layout, &root, &path, Some(size), MAX_AVRO_BYTES).await?;
        let references = records(
            content,
            Record::File {
                vectors: metadata.format_version == 3,
                preview: None,
            },
        )
        .await?;
        for (path, size) in references.files {
            insert(&mut files, path, size)?;
        }
        data_files.extend(references.data_files);
        vector_targets.extend(references.vector_targets);
        if vector_targets.len() > MAX_REFERENCES {
            return Err(CatalogError::BadRequest(
                "Too many deletion vector targets in one table".into(),
            ));
        }
    }
    for target in vector_targets {
        if !data_files.contains(&target) {
            return Err(invalid(
                &target,
                "Deletion vector target is missing from the table manifests",
            ));
        }
    }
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

#[derive(Clone, Copy)]
struct Manifest {
    size: u64,
    spec_id: i32,
    sequence: i64,
    content: i32,
}

#[derive(PartialEq)]
struct Partition {
    spec_id: i32,
    values: Option<BTreeMap<String, Value>>,
}

struct DataFile {
    size: u64,
    sequence: i64,
    partition: Partition,
}

pub(super) struct PreviewFile {
    pub(super) size: u64,
    pub(super) vector: Option<Vector>,
}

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
    for (location, descriptor) in manifests.preview_manifests {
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
                preview: Some(descriptor),
            },
        )
        .await?;
        if entries.preview_blocked {
            return Err(super::preview::unsupported(
                "The snapshot has legacy delete files or data outside the supported Parquet format",
            ));
        }
        for (path, data) in entries.preview_data {
            if files.insert(path, data).is_some() {
                return Err(super::preview::unsupported(
                    "The snapshot references a data file more than once",
                ));
            }
        }
        for (target, vector) in entries.preview_vectors {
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
            "A deletion vector targets a file outside the current snapshot",
        ));
    }
    files
        .into_iter()
        .map(|(path, data)| {
            let vector = if let Some((delete, vector)) = vectors.remove(&path) {
                if delete.sequence < data.sequence || delete.partition != data.partition {
                    return Err(super::preview::unsupported(
                        "A deletion vector does not match the target sequence or partition",
                    ));
                }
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
        preview: Option<Manifest>,
    },
}

async fn records(bytes: Bytes, record: Record) -> Result<References, CatalogError> {
    tokio::task::spawn_blocking(move || parse_container(&bytes, record))
        .await
        .map_err(|error| {
            tracing::error!(?error, "Iceberg manifest reader failed");
            CatalogError::Internal("Iceberg manifest reader failed".into())
        })?
        .map_err(|error| {
            CatalogError::BadRequest(format!("Invalid Iceberg Avro metadata: {error}"))
        })
}

type ParseResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

// Read the container framing here so file, record, and expanded block limits
// apply before handing engine-supplied records to Avro's value decoder.
fn parse_container(mut bytes: &[u8], record: Record) -> ParseResult<References> {
    bytes = bytes
        .strip_prefix(b"Obj\x01")
        .ok_or("Missing Avro container header")?;
    let Value::Map(mut header) = from_avro_datum(&Schema::map(Schema::Bytes), &mut bytes, None)?
    else {
        return Err("Invalid Avro container header".into());
    };
    let Some(Value::Bytes(schema)) = header.remove("avro.schema") else {
        return Err("Avro container has no schema".into());
    };
    let schema = Schema::parse_str(std::str::from_utf8(&schema)?)?;
    let codec = match header.get("avro.codec") {
        None => b"null".as_slice(),
        Some(Value::Bytes(codec)) => codec.as_slice(),
        _ => return Err("Invalid Avro codec".into()),
    };
    let mut sync = [0; 16];
    bytes.read_exact(&mut sync)?;
    let byte_limit = if matches!(
        record,
        Record::Manifest { preview: true }
            | Record::File {
                preview: Some(_),
                ..
            }
    ) {
        PREVIEW_MANIFEST_BYTES
    } else {
        MAX_AVRO_BYTES
    } as usize;
    let mut references = References::default();
    let mut records = 0;
    let mut expanded = 0;
    while !bytes.is_empty() {
        let count = long(&mut bytes)?;
        let size = long(&mut bytes)?;
        if count == 0 || count > MAX_REFERENCES - records {
            return Err("Avro record limit exceeded".into());
        }
        let (encoded, rest) = bytes.split_at_checked(size).ok_or("Truncated Avro block")?;
        bytes = rest
            .strip_prefix(&sync)
            .ok_or("Invalid Avro block marker")?;
        let block = decode_block(codec, encoded, byte_limit - expanded)?;
        expanded += block.len();
        let mut remaining = block.as_slice();
        for _ in 0..count {
            let value = from_avro_datum(&schema, &mut remaining, None)?;
            if let Some((path, size)) = reference(value, record, &mut references)?
                && let Some(existing) = references.files.insert(path, size)
                && existing != size
            {
                return Err("Conflicting or repeated Avro file references".into());
            }
        }
        if !remaining.is_empty() {
            return Err("Unexpected bytes after Avro records".into());
        }
        records += count;
    }
    Ok(references)
}

fn long(bytes: &mut &[u8]) -> ParseResult<usize> {
    match from_avro_datum(&Schema::Long, bytes, None)? {
        Value::Long(value) => Ok(usize::try_from(value)?),
        _ => Err("Invalid Avro block length".into()),
    }
}

fn decode_block(codec: &[u8], input: &[u8], limit: usize) -> ParseResult<Vec<u8>> {
    let bounded = |reader: &mut dyn Read| -> ParseResult<Vec<u8>> {
        let mut output = Vec::new();
        reader.take(limit as u64 + 1).read_to_end(&mut output)?;
        Ok(output)
    };
    let output = match codec {
        b"null" if input.len() <= limit => input.to_vec(),
        b"deflate" => bounded(&mut flate2::read::DeflateDecoder::new(input))?,
        b"zstandard" => {
            let mut decoder = zstd::stream::read::Decoder::new(input)?;
            decoder.window_log_max(25)?;
            bounded(&mut decoder)?
        }
        b"snappy" => {
            let (body, checksum) = input
                .split_at_checked(input.len().saturating_sub(4))
                .ok_or("Invalid Snappy framing")?;
            if checksum.len() != 4 || snap::raw::decompress_len(body)? > limit {
                return Err("Invalid or oversized Snappy block".into());
            }
            let output = snap::raw::Decoder::new().decompress_vec(body)?;
            let mut crc = flate2::Crc::new();
            crc.update(&output);
            if crc.sum().to_be_bytes() != checksum {
                return Err("Invalid Snappy checksum".into());
            }
            output
        }
        _ => return Err("Unsupported or oversized Avro block".into()),
    };
    if output.len() > limit {
        return Err("Avro decompression limit exceeded".into());
    }
    Ok(output)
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
        Record::Manifest { preview } => {
            let (path, size) = path(&entry, "manifest_path", "manifest_length")?;
            if preview {
                let content = int(&entry, "content")?;
                references.preview_blocked |= content > 1 || encrypted(entry.get("key_metadata"));
                let manifest = Manifest {
                    size,
                    content,
                    spec_id: int(&entry, "partition_spec_id")?,
                    sequence: sequence(entry.get("sequence_number"), 0)?,
                };
                if references
                    .preview_manifests
                    .insert(path.clone(), manifest)
                    .is_some()
                {
                    return Err("Repeated Iceberg manifest".into());
                }
            }
            Ok(Some((path, size)))
        }
        Record::File { vectors, preview } => {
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
            let content = if preview.is_some() {
                int(&file, "content")?
            } else if matches!(file.get("content"), Some(Value::Int(0))) {
                0
            } else {
                1
            };
            let vector = if is_vector {
                if !vectors {
                    if preview.is_some() {
                        references.preview_blocked = true;
                        return Ok(None);
                    }
                    return Err("Deletion vectors require Iceberg format version 3".into());
                }
                let (target, range) = deletion_vector(&file)?;
                if !references.vector_targets.insert(target.to_owned()) {
                    return Err(
                        "Two deletion vectors in a manifest target the same data file".into(),
                    );
                }
                if preview.is_some() {
                    let Some(Value::Long(cardinality)) = file.get("record_count") else {
                        return Err("Deletion vector is missing its record count".into());
                    };
                    Some((
                        target.to_owned(),
                        Vector {
                            location: path.clone(),
                            range,
                            cardinality: u64::try_from(*cardinality)?,
                        },
                    ))
                } else {
                    None
                }
            } else {
                None
            };
            if vectors && content == 0 {
                references.data_files.insert(path.clone());
            }
            if let Some(manifest) = preview {
                if encrypted(file.get("key_metadata")) {
                    references.preview_blocked = true;
                }
                let values = file.remove("partition").map(fields).transpose()?;
                let partition = Partition {
                    spec_id: manifest.spec_id,
                    values,
                };
                let sequence_field = entry.get("sequence_number");
                if status == 0 && sequence_field.is_some() && optional(sequence_field).is_none() {
                    return Err("Existing Iceberg file has no data sequence number".into());
                }
                let sequence = sequence(
                    sequence_field,
                    if status == 1 { manifest.sequence } else { 0 },
                )?;
                let data = DataFile {
                    size,
                    sequence,
                    partition,
                };
                if let Some((target, vector)) = vector.filter(|_| manifest.content == 1) {
                    references.preview_vectors.insert(target, (data, vector));
                } else if manifest.content == 0 && content == 0 && is_parquet {
                    if references.preview_data.insert(path.clone(), data).is_some() {
                        return Err("Repeated Iceberg data file".into());
                    }
                } else {
                    references.preview_blocked = true;
                }
            }
            Ok(Some((path, size)))
        }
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
