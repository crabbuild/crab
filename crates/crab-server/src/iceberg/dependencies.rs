use std::{collections::BTreeMap, io::Read};

use apache_avro::{Schema, from_avro_datum, types::Value};
use bytes::Bytes;
use crab_storage::{StorageError, Store, StoreLayout};
use futures_util::{StreamExt, TryStreamExt, stream};

use super::{CatalogError, metadata::TableMetadata, tree};
use uuid::Uuid;

const MAX_AVRO_BYTES: u64 = 32 * 1024 * 1024;
const MAX_REFERENCES: usize = 100_000;
const HEAD_CONCURRENCY: usize = 16;

type Files = BTreeMap<String, u64>;

pub(super) async fn verify(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    metadata: &TableMetadata,
) -> Result<(), CatalogError> {
    let root = tree::table_location(repository, metadata.table_uuid);
    if metadata.location != root {
        return Err(invalid(&metadata.location, "Unexpected table location"));
    }
    let mut manifests = Files::new();
    let mut lists = std::collections::BTreeSet::new();
    for snapshot in &metadata.snapshots {
        if lists.insert(&snapshot.manifest_list) {
            let content = read(repository, layout, &root, &snapshot.manifest_list, None).await?;
            for (path, size) in records(content, Record::Manifest).await? {
                insert(&mut manifests, path, size)?;
            }
        }
    }

    let mut files = Files::new();
    for (path, size) in manifests {
        let content = read(repository, layout, &root, &path, Some(size)).await?;
        for (path, size) in records(content, Record::File).await? {
            insert(&mut files, path, size)?;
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

async fn read(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    root: &str,
    location: &str,
    size: Option<u64>,
) -> Result<Bytes, CatalogError> {
    let path = key(repository, layout, root, location)?;
    let (bytes, _) = layout
        .store()
        .get_with_etag_bounded(&path, MAX_AVRO_BYTES)
        .await
        .map_err(|error| load_error(location, error))?;
    if size.is_some_and(|expected| bytes.len() as u64 != expected) {
        return Err(invalid(
            location,
            "Manifest size differs from Iceberg metadata",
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
    Manifest,
    File,
}

async fn records(bytes: Bytes, record: Record) -> Result<Files, CatalogError> {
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
fn parse_container(mut bytes: &[u8], record: Record) -> ParseResult<Files> {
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
    let mut files = Files::new();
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
        let block = decode_block(codec, encoded, MAX_AVRO_BYTES as usize - expanded)?;
        expanded += block.len();
        let mut remaining = block.as_slice();
        for _ in 0..count {
            let value = from_avro_datum(&schema, &mut remaining, None)?;
            if let Some((path, size)) = reference(value, record)?
                && files
                    .insert(path, size)
                    .is_some_and(|existing| existing != size)
            {
                return Err("Conflicting Avro file sizes".into());
            }
        }
        if !remaining.is_empty() {
            return Err("Unexpected bytes after Avro records".into());
        }
        records += count;
    }
    Ok(files)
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

fn reference(value: Value, record: Record) -> ParseResult<Option<(String, u64)>> {
    fn fields(value: Value) -> ParseResult<BTreeMap<String, Value>> {
        match value {
            Value::Record(fields) => Ok(fields.into_iter().collect()),
            _ => Err("Expected an Avro record".into()),
        }
    }

    let mut fields_value = fields(value)?;
    let (path, size) = match record {
        Record::Manifest => ("manifest_path", "manifest_length"),
        Record::File => {
            match fields_value.remove("status") {
                Some(Value::Int(2)) => return Ok(None), // Deleted entries do not contribute files to this snapshot.
                Some(Value::Int(0 | 1)) => (),
                _ => return Err("Invalid Iceberg manifest entry status".into()),
            }
            fields_value = fields(
                fields_value
                    .remove("data_file")
                    .ok_or("Missing data_file")?,
            )?;
            ("file_path", "file_size_in_bytes")
        }
    };
    match (fields_value.remove(path), fields_value.remove(size)) {
        (Some(Value::String(path)), Some(Value::Long(size))) => {
            Ok(Some((path, u64::try_from(size)?)))
        }
        _ => Err("Missing Iceberg file path or size".into()),
    }
}
