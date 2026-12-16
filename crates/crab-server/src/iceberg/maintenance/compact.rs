use std::{collections::BTreeMap, sync::Arc};

use apache_avro::{Schema, Writer, types::Value};
use bytes::Bytes;
use crab_metadata::iceberg_avro::{self, ParseResult};
use parquet::{
    column::writer::ColumnCloseResult,
    file::{
        metadata::ParquetMetaDataReader, properties::WriterProperties, writer::SerializedFileWriter,
    },
};
use uuid::Uuid;

use super::super::{
    CatalogError, TableMetadata, dependencies,
    manifest_cache::Index,
    metadata::{RefKind, Snapshot, Update},
    storage_failure, tree,
};
use crate::repository::Repository;

// Keep the job's bounded in-memory rewrite independent of the gateway's
// multipart limit. A run handles at most one group across the repository.
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const MANIFEST_LIMIT: u64 = 32 * 1024 * 1024;
const MAX_FILES: usize = 128;

const MANIFEST_LIST: &str = r#"{"type":"record","name":"manifest_file","fields":[
  {"name":"manifest_path","type":"string","field-id":500},
  {"name":"manifest_length","type":"long","field-id":501},
  {"name":"partition_spec_id","type":"int","field-id":502},
  {"name":"content","type":"int","field-id":517},
  {"name":"sequence_number","type":"long","field-id":515},
  {"name":"min_sequence_number","type":"long","field-id":516},
  {"name":"added_snapshot_id","type":"long","field-id":503},
  {"name":"added_files_count","type":"int","field-id":504},
  {"name":"existing_files_count","type":"int","field-id":505},
  {"name":"deleted_files_count","type":"int","field-id":506},
  {"name":"added_rows_count","type":"long","field-id":512},
  {"name":"existing_rows_count","type":"long","field-id":513},
  {"name":"deleted_rows_count","type":"long","field-id":514}
]}"#;

const MANIFEST: &str = r#"{"type":"record","name":"manifest_entry","fields":[
  {"name":"status","type":"int","field-id":0},
  {"name":"snapshot_id","type":["null","long"],"default":null,"field-id":1},
  {"name":"sequence_number","type":["null","long"],"default":null,"field-id":3},
  {"name":"file_sequence_number","type":["null","long"],"default":null,"field-id":4},
  {"name":"data_file","field-id":2,"type":{"type":"record","name":"r2","fields":[
    {"name":"content","type":"int","field-id":134},
    {"name":"file_path","type":"string","field-id":100},
    {"name":"file_format","type":"string","field-id":101},
    {"name":"partition","type":{"type":"record","name":"r102","fields":[]},"field-id":102},
    {"name":"record_count","type":"long","field-id":103},
    {"name":"file_size_in_bytes","type":"long","field-id":104}
  ]}}
]}"#;

#[derive(serde::Serialize, serde::Deserialize)]
struct File {
    path: String,
    size: i64,
    rows: i64,
    sequence: i64,
    file_sequence: i64,
}

fn field<'a>(record: &'a [(String, Value)], name: &str) -> Option<&'a Value> {
    match record
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)?
    {
        Value::Union(_, value) if **value == Value::Null => None,
        Value::Union(_, value) => Some(value),
        value => Some(value),
    }
}

fn integer(record: &[(String, Value)], name: &str) -> Option<i64> {
    match field(record, name)? {
        Value::Int(value) => Some(i64::from(*value)),
        Value::Long(value) => Some(*value),
        _ => None,
    }
}

type AvroRecord = Vec<(String, Value)>;

fn records(bytes: &[u8]) -> Result<Option<Vec<AvroRecord>>, CatalogError> {
    let mut records = Vec::new();
    let mut exceeded = false;
    iceberg_avro::visit(bytes, MANIFEST_LIMIT as usize, |value| {
        let Value::Record(fields) = value else {
            return Err("Invalid manifest entry".into());
        };
        if records.len() == MAX_FILES {
            exceeded = true;
            return Ok(());
        }
        records.push(fields);
        Ok(())
    })
    .map_err(invalid)?;
    Ok((!exceeded).then_some(records))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Manifest {
    path: String,
    length: u64,
    sequence: i64,
}

fn descriptors(bytes: &[u8], spec: i32) -> Result<Option<Vec<Manifest>>, CatalogError> {
    let Some(manifests) = records(bytes)? else {
        return Ok(None);
    };
    let mut plan = Vec::new();
    let mut remaining = MANIFEST_LIMIT;
    for manifest in manifests {
        if integer(&manifest, "content") != Some(0)
            || integer(&manifest, "partition_spec_id") != Some(i64::from(spec))
            || field(&manifest, "key_metadata").is_some()
        {
            return Ok(None);
        }
        let Some(Value::String(path)) = field(&manifest, "manifest_path") else {
            return Err(invalid("Missing compaction manifest path"));
        };
        let Some(length) =
            integer(&manifest, "manifest_length").and_then(|size| u64::try_from(size).ok())
        else {
            return Err(invalid("Invalid compaction manifest length"));
        };
        let manifest_sequence = integer(&manifest, "sequence_number")
            .ok_or_else(|| invalid("Missing manifest sequence"))?;
        // Preflight the entire group before opening the first manifest. A
        // delete manifest or excessive metadata at the end rules out packing.
        let Some(next) = remaining.checked_sub(length) else {
            return Ok(None);
        };
        remaining = next;
        plan.push(Manifest {
            path: path.clone(),
            length,
            sequence: manifest_sequence,
        });
    }
    Ok(Some(plan))
}

fn projection(bytes: &[u8], manifest_sequence: i64) -> Result<Option<Vec<File>>, CatalogError> {
    let Some(entries) = records(bytes)? else {
        return Ok(None);
    };
    let mut files = Vec::new();
    for entry in entries {
        let status = integer(&entry, "status");
        if status == Some(2) {
            continue;
        }
        let Some(Value::Record(data)) = field(&entry, "data_file") else {
            return Err(invalid("Missing manifest data file"));
        };
        if !matches!(status, Some(0 | 1))
            || integer(data, "content") != Some(0)
            || !matches!(field(data, "file_format"), Some(Value::String(format)) if format.eq_ignore_ascii_case("parquet"))
            || !matches!(field(data, "partition"), Some(Value::Record(fields)) if fields.is_empty())
            || field(data, "key_metadata").is_some()
            || integer(data, "sort_order_id").is_some_and(|order| order != 0)
        {
            return Ok(None);
        }
        let Some(Value::String(path)) = field(data, "file_path") else {
            return Err(invalid("Missing compaction data file path"));
        };
        let size = integer(data, "file_size_in_bytes")
            .filter(|size| *size > 0)
            .ok_or_else(|| invalid("Invalid compaction data file size"))?;
        let rows = integer(data, "record_count")
            .filter(|rows| *rows > 0)
            .ok_or_else(|| invalid("Invalid compaction data file row count"))?;
        let inherited = (status == Some(1)).then_some(manifest_sequence);
        let Some(sequence) = integer(&entry, "sequence_number").or(inherited) else {
            return Ok(None);
        };
        let Some(file_sequence) = integer(&entry, "file_sequence_number").or(inherited) else {
            return Ok(None);
        };
        files.push(File {
            path: path.clone(),
            size,
            rows,
            sequence,
            file_sequence,
        });
    }
    Ok(Some(files))
}

async fn plan(
    index: &Index,
    repository: &Repository,
    table: &TableMetadata,
    snapshot: &Snapshot,
) -> Result<Option<Vec<File>>, CatalogError> {
    let key = |location: &str| {
        dependencies::key(repository.id, &repository.layout, &table.location, location)
    };
    let spec = table.default_spec_id;
    let (lists, _, _) = index
        .load(
            repository.layout.store(),
            &key(&snapshot.manifest_list)?,
            MANIFEST_LIMIT,
            ("compact-list-v1", spec),
            |error| dependencies::load_error(&snapshot.manifest_list, error),
            move |bytes| descriptors(bytes, spec),
        )
        .await?;
    let Some(manifests) = lists else {
        return Ok(None);
    };
    let mut files = BTreeMap::new();
    let mut bytes = 0u64;
    for Manifest {
        path,
        length,
        sequence,
    } in manifests
    {
        let (entries, size, _) = index
            .load(
                repository.layout.store(),
                &key(&path)?,
                length,
                ("compact-files-v1", sequence),
                |error| dependencies::load_error(&path, error),
                move |bytes| projection(bytes, sequence),
            )
            .await?;
        if size != length {
            return Err(invalid("Invalid compaction manifest length"));
        }
        let Some(entries) = entries else {
            return Ok(None);
        };
        for file in entries {
            bytes = bytes.saturating_add(file.size as u64);
            if bytes > MAX_BYTES || files.len() == MAX_FILES {
                return Ok(None);
            }
            if files.insert(file.path.clone(), file).is_some() {
                return Err(invalid("Repeated compaction data file"));
            }
        }
    }
    Ok((files.len() >= 2).then(|| files.into_values().collect()))
}

fn invalid(error: impl std::fmt::Display) -> CatalogError {
    CatalogError::BadRequest(format!("Iceberg compaction: {error}"))
}

fn pack(inputs: Vec<(Bytes, i64)>) -> Result<Option<Vec<u8>>, CatalogError> {
    let properties = |metadata: &parquet::file::metadata::FileMetaData| {
        Arc::new(
            WriterProperties::builder()
                .set_key_value_metadata(metadata.key_value_metadata().cloned())
                .build(),
        )
    };
    let mut writer = None::<SerializedFileWriter<Vec<u8>>>;
    let mut first = None::<parquet::file::metadata::ParquetMetaData>;
    for (bytes, expected_rows) in inputs {
        let metadata = ParquetMetaDataReader::new()
            .parse_and_finish(&bytes)
            .map_err(invalid)?;
        let file = metadata.file_metadata();
        if file.num_rows() != expected_rows {
            return Err(invalid("Parquet row count differs from the manifest"));
        }
        let schema = file.schema_descr().root_schema_ptr();
        let writer = match (&mut writer, &first) {
            (Some(writer), Some(first)) => {
                if first.file_metadata().schema_descr() != file.schema_descr()
                    || first.file_metadata().key_value_metadata() != file.key_value_metadata()
                {
                    return Ok(None);
                }
                writer
            }
            (slot, _) => slot.insert(
                SerializedFileWriter::new(Vec::new(), schema, properties(file)).map_err(invalid)?,
            ),
        };
        for group in metadata.row_groups() {
            let rows = u64::try_from(group.num_rows()).map_err(invalid)?;
            let mut target = writer.next_row_group().map_err(invalid)?;
            for column in group.columns() {
                if column.file_path().is_some() {
                    return Err(invalid("Parquet columns reference an external file"));
                }
                target
                    .append_column(
                        &bytes,
                        ColumnCloseResult {
                            bytes_written: u64::try_from(column.compressed_size())
                                .map_err(invalid)?,
                            rows_written: rows,
                            metadata: column.clone(),
                            bloom_filter: None,
                            column_index: None,
                            offset_index: None,
                        },
                    )
                    .map_err(invalid)?;
            }
            target.close().map_err(invalid)?;
        }
        if first.is_none() {
            first = Some(metadata);
        }
    }
    let writer = writer.ok_or_else(|| invalid("No Parquet input files"))?;
    Ok(Some(writer.into_inner().map_err(invalid)?))
}

fn record<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Record(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

fn union(value: Option<i64>) -> Value {
    match value {
        Some(value) => Value::Union(1, Box::new(Value::Long(value))),
        None => Value::Union(0, Box::new(Value::Null)),
    }
}

fn entry(file: &File, snapshot: i64, deleted: bool) -> Value {
    record([
        ("status", Value::Int(if deleted { 2 } else { 1 })),
        ("snapshot_id", union(Some(snapshot))),
        ("sequence_number", union(deleted.then_some(file.sequence))),
        (
            "file_sequence_number",
            union(deleted.then_some(file.file_sequence)),
        ),
        (
            "data_file",
            record([
                ("content", Value::Int(0)),
                ("file_path", Value::String(file.path.clone())),
                ("file_format", Value::String("PARQUET".into())),
                ("partition", Value::Record(Vec::new())),
                ("record_count", Value::Long(file.rows)),
                ("file_size_in_bytes", Value::Long(file.size)),
            ]),
        ),
    ])
}

async fn store(
    repository: &Repository,
    table: &TableMetadata,
    relative: &str,
    bytes: Vec<u8>,
) -> Result<(String, i64), CatalogError> {
    let size = i64::try_from(bytes.len()).map_err(invalid)?;
    let location = format!("{}/{relative}", table.location);
    let key = tree::storage_key(repository.id, &location)
        .ok_or_else(|| invalid("Output is outside table storage"))?;
    repository
        .store
        .put_if_absent_verified(&repository.layout.table_path(&key), bytes.into())
        .await
        .map_err(storage_failure)?;
    Ok((location, size))
}

fn manifest(
    table: &TableMetadata,
    schema: &serde_json::Value,
    snapshot: i64,
    files: &[File],
    output: &File,
) -> ParseResult<Vec<u8>> {
    let avro = Schema::parse_str(MANIFEST)?;
    let mut writer = Writer::new(&avro, Vec::new());
    writer.add_user_metadata("schema".into(), serde_json::to_vec(schema)?)?;
    writer.add_user_metadata("partition-spec".into(), b"[]")?;
    writer.add_user_metadata(
        "partition-spec-id".into(),
        table.default_spec_id.to_string(),
    )?;
    writer.add_user_metadata("format-version".into(), b"2")?;
    writer.add_user_metadata("content".into(), b"data")?;
    writer.append(entry(output, snapshot, false))?;
    for file in files {
        writer.append(entry(file, snapshot, true))?;
    }
    Ok(writer.into_inner()?)
}

fn list(
    spec: i32,
    snapshot: i64,
    sequence: i64,
    parent: i64,
    path: String,
    length: i64,
    rows: i64,
    files: i32,
) -> ParseResult<Vec<u8>> {
    let avro = Schema::parse_str(MANIFEST_LIST)?;
    let mut writer = Writer::new(&avro, Vec::new());
    writer.add_user_metadata("snapshot-id".into(), snapshot.to_string())?;
    writer.add_user_metadata("parent-snapshot-id".into(), parent.to_string())?;
    writer.add_user_metadata("sequence-number".into(), sequence.to_string())?;
    writer.add_user_metadata("format-version".into(), b"2")?;
    writer.append(record([
        ("manifest_path", Value::String(path)),
        ("manifest_length", Value::Long(length)),
        ("partition_spec_id", Value::Int(spec)),
        ("content", Value::Int(0)),
        ("sequence_number", Value::Long(sequence)),
        ("min_sequence_number", Value::Long(sequence)),
        ("added_snapshot_id", Value::Long(snapshot)),
        ("added_files_count", Value::Int(1)),
        ("existing_files_count", Value::Int(0)),
        ("deleted_files_count", Value::Int(files)),
        ("added_rows_count", Value::Long(rows)),
        ("existing_rows_count", Value::Long(0)),
        ("deleted_rows_count", Value::Long(rows)),
    ]))?;
    Ok(writer.into_inner()?)
}

pub(in crate::iceberg) async fn updates(
    index: &Index,
    repository: &Repository,
    table: &TableMetadata,
    now: i64,
) -> Result<Option<(Vec<Update>, u64)>, CatalogError> {
    if table.format_version != 2
        || table.default_sort_order_id != 0
        || !table.partition_specs.iter().any(|spec| {
            spec["spec-id"].as_i64() == Some(i64::from(table.default_spec_id))
                && spec["fields"].as_array().is_some_and(Vec::is_empty)
        })
        || table.properties.contains_key("encryption.key-id")
    {
        return Ok(None);
    }
    let Some(parent) = table
        .snapshots
        .iter()
        .find(|snap| Some(snap.snapshot_id) == table.current_snapshot_id)
    else {
        return Ok(None);
    };
    if parent
        .schema_id
        .is_some_and(|id| id != table.current_schema_id)
    {
        return Ok(None);
    }
    let schema = table
        .schemas
        .iter()
        .find(|schema| schema["schema-id"].as_i64() == Some(i64::from(table.current_schema_id)))
        .ok_or_else(|| invalid("Missing current schema"))?;
    let Some(files) = plan(index, repository, table, parent).await? else {
        return Ok(None);
    };
    let mut inputs = Vec::with_capacity(files.len());
    let mut rows = 0_i64;
    for file in &files {
        let content = dependencies::read(
            repository.id,
            &repository.layout,
            &table.location,
            &file.path,
            Some(file.size as u64),
            MAX_BYTES,
        )
        .await?;
        rows = rows
            .checked_add(file.rows)
            .ok_or_else(|| invalid("Row count overflow"))?;
        inputs.push((content, file.rows));
    }
    let Some(output) = tokio::task::spawn_blocking(move || pack(inputs))
        .await
        .map_err(|error| CatalogError::Internal(error.to_string()))??
    else {
        return Ok(None);
    };
    if output.len() as u64 > MAX_BYTES {
        return Ok(None);
    }
    repository
        .mark_iceberg_write(&table.table_uuid.to_string())
        .await
        .map_err(storage_failure)?;
    let attempt = Uuid::now_v7();
    let snapshot = i64::try_from(attempt.as_u128() & i64::MAX as u128)
        .map_err(invalid)?
        .max(1);
    let sequence = table
        .last_sequence_number
        .checked_add(1)
        .ok_or_else(|| invalid("Sequence number overflow"))?;
    let digest = blake3::hash(&output);
    let (path, size) = store(
        repository,
        table,
        &format!("data/compact-{digest}.parquet"),
        output,
    )
    .await?;
    let output = File {
        path,
        size,
        rows,
        sequence,
        file_sequence: sequence,
    };
    let content = manifest(table, schema, snapshot, &files, &output).map_err(invalid)?;
    let (path, length) = store(
        repository,
        table,
        &format!("metadata/{attempt}-m0.avro"),
        content,
    )
    .await?;
    let content = list(
        table.default_spec_id,
        snapshot,
        sequence,
        parent.snapshot_id,
        path,
        length,
        rows,
        files.len() as i32,
    )
    .map_err(invalid)?;
    let (manifest_list, _) = store(
        repository,
        table,
        &format!("metadata/snap-{snapshot}-{attempt}.avro"),
        content,
    )
    .await?;
    let snapshot: Snapshot = serde_json::from_value(serde_json::json!({
        "snapshot-id": snapshot,
        "parent-snapshot-id": parent.snapshot_id,
        "sequence-number": sequence,
        "timestamp-ms": now.max(parent.timestamp_ms),
        "manifest-list": manifest_list,
        "schema-id": table.current_schema_id,
        "summary": {
            "operation": "replace",
            "added-data-files": "1",
            "deleted-data-files": files.len().to_string(),
            "total-data-files": "1",
            "added-records": rows.to_string(),
            "deleted-records": rows.to_string(),
            "total-records": rows.to_string(),
            "total-files-size": size.to_string(),
        },
    }))
    .map_err(invalid)?;
    let main = table.refs.get("main");
    Ok(Some((
        vec![
            Update::AddSnapshot {
                snapshot: snapshot.clone(),
            },
            Update::SetSnapshotRef {
                ref_name: "main".into(),
                kind: RefKind::Branch,
                snapshot_id: snapshot.snapshot_id,
                min_snapshots_to_keep: main.and_then(|r| r.min_snapshots_to_keep),
                max_snapshot_age_ms: main.and_then(|r| r.max_snapshot_age_ms),
                max_ref_age_ms: main.and_then(|r| r.max_ref_age_ms),
            },
        ],
        files.len() as u64,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_preflights_manifest_size_and_partition_spec_before_file_reads() {
        let plan = |length| list(7, 2, 2, 1, "manifest".into(), length, 8, 2).unwrap();
        let large = plan(MANIFEST_LIMIT as i64 + 1);
        assert!(descriptors(&large, 7).unwrap().is_none());
        let small = plan(100);
        assert!(descriptors(&small, 8).unwrap().is_none());
        assert_eq!(descriptors(&small, 7).unwrap().unwrap()[0].length, 100);
    }
}
