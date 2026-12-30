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
// multipart limit. Only one group's payloads are resident at a time.
const MAX_GROUPS: usize = 4;
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const MANIFEST_LIMIT: u64 = 32 * 1024 * 1024;
const MAX_FILES: usize = 128;
pub(super) const MAX_ENTRIES: usize = 4096;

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

#[derive(PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct File {
    pub(super) path: String,
    pub(super) size: i64,
    pub(super) rows: i64,
    pub(super) sequence: i64,
    pub(super) file_sequence: i64,
    pub(super) snapshot: Option<i64>,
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

// Project each record before decoding the next. Avro statistics and other
// nested fields can be substantially larger in memory than on disk.
fn records(
    bytes: &[u8],
    mut visit: impl FnMut(Vec<(String, Value)>) -> ParseResult<bool>,
) -> Result<bool, CatalogError> {
    let mut count = 0;
    let mut supported = true;
    iceberg_avro::visit(bytes, MANIFEST_LIMIT as usize, |value| {
        let Value::Record(fields) = value else {
            return Err("Invalid manifest entry".into());
        };
        count += 1;
        supported = supported && count <= MAX_ENTRIES + MAX_FILES && visit(fields)?;
        Ok(())
    })
    .map_err(invalid)?;
    Ok(supported)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Manifest {
    path: String,
    length: u64,
    sequence: i64,
    snapshot: Option<i64>,
}

fn descriptors(bytes: &[u8], spec: i32) -> Result<Option<Vec<Manifest>>, CatalogError> {
    let mut plan = Vec::new();
    let mut remaining = MANIFEST_LIMIT;
    let supported = records(bytes, |manifest| {
        if integer(&manifest, "content") != Some(0)
            || integer(&manifest, "partition_spec_id") != Some(i64::from(spec))
            || field(&manifest, "key_metadata").is_some()
        {
            return Ok(false);
        }
        let Some(Value::String(path)) = field(&manifest, "manifest_path") else {
            return Err("Missing compaction manifest path".into());
        };
        let Some(length) =
            integer(&manifest, "manifest_length").and_then(|size| u64::try_from(size).ok())
        else {
            return Err("Invalid compaction manifest length".into());
        };
        let manifest_sequence =
            integer(&manifest, "sequence_number").ok_or("Missing manifest sequence")?;
        // Preflight the entire group before opening the first manifest. A
        // delete manifest or excessive metadata at the end rules out packing.
        let Some(next) = remaining.checked_sub(length) else {
            return Ok(false);
        };
        remaining = next;
        plan.push(Manifest {
            path: path.clone(),
            length,
            sequence: manifest_sequence,
            snapshot: integer(&manifest, "added_snapshot_id"),
        });
        Ok(true)
    })?;
    Ok(supported.then_some(plan))
}

fn projection(
    bytes: &[u8],
    manifest_sequence: i64,
    snapshot: Option<i64>,
) -> Result<Option<Vec<File>>, CatalogError> {
    let mut files = Vec::new();
    let supported = records(bytes, |entry| {
        let status = integer(&entry, "status");
        if status == Some(2) {
            return Ok(true);
        }
        let Some(Value::Record(data)) = field(&entry, "data_file") else {
            return Err("Missing manifest data file".into());
        };
        if !matches!(status, Some(0 | 1))
            || integer(data, "content") != Some(0)
            || !matches!(field(data, "file_format"), Some(Value::String(format)) if format.eq_ignore_ascii_case("parquet"))
            || !matches!(field(data, "partition"), Some(Value::Record(fields)) if fields.is_empty())
            || field(data, "key_metadata").is_some()
            || integer(data, "sort_order_id").is_some_and(|order| order != 0)
        {
            return Ok(false);
        }
        let Some(Value::String(path)) = field(data, "file_path") else {
            return Err("Missing compaction data file path".into());
        };
        let size = integer(data, "file_size_in_bytes")
            .filter(|size| *size > 0)
            .ok_or("Invalid compaction data file size")?;
        let rows = integer(data, "record_count")
            .filter(|rows| *rows > 0)
            .ok_or("Invalid compaction data file row count")?;
        let inherited = (status == Some(1)).then_some(manifest_sequence);
        let Some(sequence) = integer(&entry, "sequence_number").or(inherited) else {
            return Ok(false);
        };
        let Some(file_sequence) = integer(&entry, "file_sequence_number").or(inherited) else {
            return Ok(false);
        };
        files.push(File {
            path: path.clone(),
            size,
            rows,
            sequence,
            file_sequence,
            snapshot: integer(&entry, "snapshot_id").or(if status == Some(1) {
                snapshot
            } else {
                None
            }),
        });
        Ok(true)
    })?;
    Ok(supported.then_some(files))
}

#[derive(Default)]
struct Plan {
    groups: Vec<Vec<File>>,
    retained: Vec<File>,
}

impl Plan {
    fn has_backlog(&self) -> bool {
        // Only a full set of successful groups leaves the untouched
        // remainder in size order. Never retry incompatible groups in a loop.
        self.groups.len() == MAX_GROUPS
            && matches!(self.retained.as_slice(), [a, b, ..] if a.size.saturating_add(b.size) <= MAX_BYTES as i64)
    }

    fn input_count(&self) -> usize {
        self.groups.iter().map(Vec::len).sum()
    }
}

fn select(files: BTreeMap<String, File>) -> Option<Plan> {
    let mut remaining: Vec<_> = files.into_values().collect();
    // Stable ties preserve path order. Once the two smallest files no
    // longer fit together, no other pair can fit either.
    remaining.sort_by_key(|file| file.size);
    let mut groups = Vec::new();
    while groups.len() < MAX_GROUPS {
        let mut bytes = 0u64;
        let count = remaining
            .iter()
            .take(MAX_FILES)
            .take_while(|file| {
                bytes = bytes.saturating_add(file.size as u64);
                bytes <= MAX_BYTES
            })
            .count();
        if count < 2 {
            break;
        }
        groups.push(remaining.drain(..count).collect());
    }
    if groups.is_empty() || remaining.iter().any(|file| file.snapshot.is_none()) {
        return None;
    }
    Some(Plan {
        groups,
        retained: remaining,
    })
}

pub(super) async fn files(
    index: &Index,
    repository: &Repository,
    table: &TableMetadata,
    snapshot: &Snapshot,
    manifest_limit: usize,
) -> Result<Option<BTreeMap<String, File>>, CatalogError> {
    let key = |location: &str| {
        dependencies::key(repository.id, &repository.layout, &table.location, location)
    };
    let spec = table.default_spec_id;
    let (lists, _, _, _) = index
        .load(
            repository.layout.store(),
            &key(&snapshot.manifest_list)?,
            MANIFEST_LIMIT,
            ("compact-list-v2", spec),
            |error| dependencies::load_error(&snapshot.manifest_list, error),
            move |bytes| descriptors(bytes, spec),
        )
        .await?;
    let Some(manifests) = lists else {
        return Ok(None);
    };
    if manifests.len() > manifest_limit {
        return Ok(None);
    }
    let mut files = BTreeMap::new();
    for Manifest {
        path,
        length,
        sequence,
        snapshot,
    } in manifests
    {
        let (entries, size, _, _) = index
            .load(
                repository.layout.store(),
                &key(&path)?,
                length,
                ("compact-files-v2", sequence, snapshot),
                |error| dependencies::load_error(&path, error),
                move |bytes| projection(bytes, sequence, snapshot),
            )
            .await?;
        if size != length {
            return Err(invalid("Invalid compaction manifest length"));
        }
        let Some(entries) = entries else {
            return Ok(None);
        };
        for file in entries {
            if files.len() == MAX_ENTRIES {
                return Ok(None);
            }
            if files.insert(file.path.clone(), file).is_some() {
                return Err(invalid("Repeated compaction data file"));
            }
        }
    }
    Ok(Some(files))
}

fn invalid(error: impl std::fmt::Display) -> CatalogError {
    CatalogError::BadRequest(format!("Iceberg compaction: {error}"))
}

struct Replacement {
    relative: String,
    bytes: Vec<u8>,
    rows: i64,
}

fn pack(inputs: Vec<(String, Bytes, i64)>) -> Result<Option<Replacement>, CatalogError> {
    // Include the ordered inputs so identical rows in distinct groups keep
    // distinct paths while a retry can reuse an already staged replacement.
    let mut digest = blake3::Hasher::new();
    digest.update(&(inputs.len() as u64).to_be_bytes());
    let mut rows = 0i64;
    let properties = |metadata: &parquet::file::metadata::FileMetaData| {
        Arc::new(
            WriterProperties::builder()
                .set_key_value_metadata(metadata.key_value_metadata().cloned())
                .build(),
        )
    };
    let mut writer = None::<SerializedFileWriter<Vec<u8>>>;
    let mut first = None::<parquet::file::metadata::ParquetMetaData>;
    for (path, bytes, expected_rows) in inputs {
        digest.update(&(path.len() as u64).to_be_bytes());
        digest.update(path.as_bytes());
        let metadata = ParquetMetaDataReader::new()
            .parse_and_finish(&bytes)
            .map_err(invalid)?;
        let file = metadata.file_metadata();
        if file.num_rows() != expected_rows {
            return Err(invalid("Parquet row count differs from the manifest"));
        }
        rows = rows
            .checked_add(expected_rows)
            .ok_or_else(|| invalid("Row count overflow"))?;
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
    let bytes = writer.into_inner().map_err(invalid)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Ok(None);
    }
    digest.update(&bytes);
    let relative = format!("data/compact-{}.parquet", digest.finalize());
    Ok(Some(Replacement {
        relative,
        bytes,
        rows,
    }))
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

fn entry(file: &File, snapshot: i64, status: i32) -> Value {
    record([
        ("status", Value::Int(status)),
        ("snapshot_id", union(Some(snapshot))),
        (
            "sequence_number",
            union((status != 1).then_some(file.sequence)),
        ),
        (
            "file_sequence_number",
            union((status != 1).then_some(file.file_sequence)),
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
    spec: i32,
    schema: &serde_json::Value,
    snapshot: i64,
    plan: &Plan,
    outputs: &[File],
) -> ParseResult<Vec<u8>> {
    let avro = Schema::parse_str(MANIFEST)?;
    let mut writer = Writer::new(&avro, Vec::new());
    writer.add_user_metadata("schema".into(), serde_json::to_vec(schema)?)?;
    writer.add_user_metadata("partition-spec".into(), b"[]")?;
    writer.add_user_metadata("partition-spec-id".into(), spec.to_string())?;
    writer.add_user_metadata("format-version".into(), b"2")?;
    writer.add_user_metadata("content".into(), b"data")?;
    for output in outputs {
        writer.append(entry(output, snapshot, 1))?;
    }
    for file in plan.groups.iter().flatten() {
        writer.append(entry(file, snapshot, 2))?;
    }
    for file in &plan.retained {
        writer.append(entry(
            file,
            file.snapshot.ok_or("Missing original snapshot")?,
            0,
        ))?;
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
    (added, rows): (usize, i64),
    plan: &Plan,
) -> ParseResult<Vec<u8>> {
    let min_sequence = plan
        .retained
        .iter()
        .fold(sequence, |min, f| min.min(f.sequence));
    let existing_rows = plan
        .retained
        .iter()
        .try_fold(0i64, |n, f| n.checked_add(f.rows))
        .ok_or("Row count overflow")?;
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
        ("min_sequence_number", Value::Long(min_sequence)),
        ("added_snapshot_id", Value::Long(snapshot)),
        ("added_files_count", Value::Int(added as i32)),
        (
            "existing_files_count",
            Value::Int(plan.retained.len() as i32),
        ),
        ("deleted_files_count", Value::Int(plan.input_count() as i32)),
        ("added_rows_count", Value::Long(rows)),
        ("existing_rows_count", Value::Long(existing_rows)),
        (
            "deleted_rows_count",
            Value::Long(if plan.groups.is_empty() { 0 } else { rows }),
        ),
    ]))?;
    Ok(writer.into_inner()?)
}

async fn rewrite_group(
    repository: &Repository,
    table: &TableMetadata,
    files: &[File],
) -> Result<Option<Replacement>, CatalogError> {
    let mut inputs = Vec::with_capacity(files.len());
    for file in files {
        let content = dependencies::read(
            repository.id,
            &repository.layout,
            &table.location,
            &file.path,
            Some(file.size as u64),
            file.size as u64,
        )
        .await?;
        inputs.push((file.path.clone(), content, file.rows));
    }
    tokio::task::spawn_blocking(move || pack(inputs))
        .await
        .map_err(|error| CatalogError::Internal(error.to_string()))?
}

pub(in crate::iceberg) struct Rewrite {
    pub updates: Vec<Update>,
    pub inputs: u64,
    pub stats: crate::cells::repository::iceberg_maintenance::IcebergRewrite,
    pub backlog: bool,
}

pub(super) fn eligible(table: &TableMetadata) -> Option<&Snapshot> {
    if table.format_version != 2
        || table.default_sort_order_id != 0
        || !table.partition_specs.iter().any(|spec| {
            spec["spec-id"].as_i64() == Some(i64::from(table.default_spec_id))
                && spec["fields"].as_array().is_some_and(Vec::is_empty)
        })
        || table.properties.contains_key("encryption.key-id")
    {
        return None;
    }
    let parent = table
        .snapshots
        .iter()
        .find(|snap| Some(snap.snapshot_id) == table.current_snapshot_id)?;
    if parent
        .schema_id
        .is_some_and(|id| id != table.current_schema_id)
    {
        return None;
    }

    Some(parent)
}

#[derive(serde::Serialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergOptimization {
    buckets: [usize; 5],
    inputs: usize,
    outputs: usize,
    rewrite_bytes: u64,
}

fn summarize(files: BTreeMap<String, File>, current: bool) -> IcebergOptimization {
    let mut summary = IcebergOptimization::default();
    for file in files.values() {
        let bucket = [1, 8, 32, 128].partition_point(|&mib| file.size >= mib * 1_048_576);
        summary.buckets[bucket] += 1;
    }
    if current && let Some(plan) = select(files) {
        summary.inputs = plan.input_count();
        summary.outputs = plan.groups.len();
        summary.rewrite_bytes = plan.groups.iter().flatten().map(|f| f.size as u64).sum();
    }
    summary
}

pub(super) async fn inspect(
    repository: &Repository,
    table: &TableMetadata,
    id: Option<i64>,
) -> Result<Option<IcebergOptimization>, CatalogError> {
    let (snapshot, _) = table.select_snapshot(id)?;
    let Some(snapshot) = snapshot else {
        return Ok(Some(IcebergOptimization::default()));
    };
    let Some(current) = eligible(table) else {
        return Ok(None);
    };
    let files = files(
        &Index::default(),
        repository,
        table,
        snapshot,
        MAX_ENTRIES + MAX_FILES,
    )
    .await?;
    Ok(files.map(|files| summarize(files, current.snapshot_id == snapshot.snapshot_id)))
}

pub(in crate::iceberg) async fn updates(
    index: &Index,
    repository: &Repository,
    table: &TableMetadata,
    now: i64,
) -> Result<Option<Rewrite>, CatalogError> {
    let Some(parent) = eligible(table) else {
        return Ok(None);
    };
    let Some(mut plan) = files(index, repository, table, parent, MAX_ENTRIES + MAX_FILES)
        .await?
        .and_then(select)
    else {
        return Ok(None);
    };
    let mut outputs = Vec::new();
    for group in std::mem::take(&mut plan.groups) {
        let Some(replacement) = rewrite_group(repository, table, &group).await? else {
            // Incompatible Parquet metadata in one group must not drop its
            // files from a sibling group's replacement snapshot.
            if group.iter().any(|file| file.snapshot.is_none()) {
                return Ok(None);
            }
            plan.retained.extend(group);
            continue;
        };
        if outputs.is_empty() {
            repository
                .mark_iceberg_write(&table.table_uuid.to_string())
                .await
                .map_err(storage_failure)?;
        }
        let (path, size) =
            store(repository, table, &replacement.relative, replacement.bytes).await?;
        outputs.push(File {
            path,
            size,
            rows: replacement.rows,
            sequence: 0,
            file_sequence: 0,
            snapshot: None,
        });
        plan.groups.push(group);
    }
    if outputs.is_empty() {
        return Ok(None);
    }
    write_snapshot(repository, table, parent, now, plan, outputs)
        .await
        .map(Some)
}

pub(super) async fn append_files(
    repository: &Repository,
    table: &TableMetadata,
    now: i64,
    retained: Vec<File>,
    added: Vec<File>,
) -> Result<Vec<Update>, CatalogError> {
    let parent = eligible(table).ok_or_else(|| invalid("Missing append parent"))?;
    let plan = Plan {
        groups: vec![],
        retained,
    };
    repository
        .mark_iceberg_write(&table.table_uuid.to_string())
        .await
        .map_err(storage_failure)?;
    Ok(write_snapshot(repository, table, parent, now, plan, added)
        .await?
        .updates)
}

// Both paths inherit sequence numbers for added files from the new
// manifest, preserving the original two sequences for every retained file.
async fn write_snapshot(
    repository: &Repository,
    table: &TableMetadata,
    parent: &Snapshot,
    now: i64,
    plan: Plan,
    outputs: Vec<File>,
) -> Result<Rewrite, CatalogError> {
    let schema = table
        .schemas
        .iter()
        .find(|schema| schema["schema-id"].as_i64() == Some(i64::from(table.current_schema_id)))
        .ok_or_else(|| invalid("Missing current schema"))?;
    let attempt = Uuid::now_v7();
    let snapshot = i64::try_from(attempt.as_u128() & i64::MAX as u128)
        .map_err(invalid)?
        .max(1);
    let sequence = table
        .last_sequence_number
        .checked_add(1)
        .ok_or_else(|| invalid("Sequence number overflow"))?;
    let rows = outputs
        .iter()
        .try_fold(0i64, |n, f| n.checked_add(f.rows))
        .ok_or_else(|| invalid("Row count overflow"))?;
    let mut total_rows = 0i64;
    let mut total_size = 0i64;
    for file in outputs.iter().chain(&plan.retained) {
        total_rows = total_rows
            .checked_add(file.rows)
            .ok_or_else(|| invalid("Row count overflow"))?;
        total_size = total_size
            .checked_add(file.size)
            .ok_or_else(|| invalid("File size overflow"))?;
    }
    let content =
        manifest(table.default_spec_id, schema, snapshot, &plan, &outputs).map_err(invalid)?;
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
        (outputs.len(), rows),
        &plan,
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
            "operation": if plan.groups.is_empty() { "append" } else { "replace" },
            "added-data-files": outputs.len().to_string(),
            "deleted-data-files": plan.input_count().to_string(),
            "total-data-files": (outputs.len() + plan.retained.len()).to_string(),
            "added-records": rows.to_string(),
            "deleted-records": if plan.groups.is_empty() { 0 } else { rows }.to_string(),
            "total-records": total_rows.to_string(),
            "total-files-size": total_size.to_string(),
        },
    }))
    .map_err(invalid)?;
    let main = table.refs.get("main");
    Ok(Rewrite {
        updates: vec![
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
        inputs: plan.input_count() as u64,
        stats: crate::cells::repository::iceberg_maintenance::IcebergRewrite {
            snapshot: snapshot.snapshot_id.to_string(),
            input_bytes: plan.groups.iter().flatten().map(|f| f.size as u64).sum(),
            output_bytes: outputs.iter().map(|f| f.size as u64).sum(),
            outputs: outputs.len(),
        },
        backlog: plan.has_backlog(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(count: usize, size: i64) -> BTreeMap<String, File> {
        (0..count)
            .map(|i| {
                let path = format!("data/{i:04}");
                (
                    path.clone(),
                    File {
                        path,
                        size,
                        rows: 1,
                        sequence: 2,
                        file_sequence: 3,
                        snapshot: Some(4),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn analysis_tracks_mib_boundaries_and_only_recommends_current_rewrites() {
        let sizes = || {
            let mut data = files(5, 1);
            for (file, mib) in data.values_mut().skip(1).zip([1, 8, 32, 128]) {
                file.size = mib * 1_048_576;
            }
            data
        };
        let old = summarize(sizes(), false);
        assert_eq!(old.buckets, [1; 5]);
        assert_eq!(old.inputs, 0);
        let current = summarize(sizes(), true);
        assert_eq!(
            (current.inputs, current.outputs, current.rewrite_bytes),
            (4, 1, 41 * 1_048_576 + 1)
        );
    }

    #[test]
    fn only_requeue_when_the_group_cap_left_another_packable_pair() {
        let count = MAX_FILES * MAX_GROUPS;
        assert!(!select(files(count + 1, 1)).unwrap().has_backlog());
        assert!(select(files(count + 2, 1)).unwrap().has_backlog());
        let mut input = files(count + 2, 1);
        input.values_mut().next_back().unwrap().size = MAX_BYTES as i64;
        assert!(!select(input).unwrap().has_backlog());
    }

    #[test]
    fn multi_group_rewrite_bounds_work_and_reports_retained_sequences() {
        let count = MAX_FILES * MAX_GROUPS;
        let plan = select(files(count + 1, 1)).unwrap();
        assert_eq!(plan.input_count(), count);
        assert_eq!(plan.retained[0].path, format!("data/{count:04}"));
        let bytes = list(
            0,
            6,
            5,
            4,
            "manifest".into(),
            123,
            (MAX_GROUPS, count as i64),
            &plan,
        )
        .unwrap();
        assert!(
            records(&bytes, |record| {
                assert_eq!(
                    integer(&record, "added_files_count"),
                    Some(MAX_GROUPS as i64)
                );
                assert_eq!(integer(&record, "deleted_files_count"), Some(count as i64));
                assert_eq!(integer(&record, "existing_rows_count"), Some(1));
                assert_eq!(integer(&record, "min_sequence_number"), Some(2));
                Ok(true)
            })
            .unwrap()
        );
    }

    #[test]
    fn identical_group_contents_have_distinct_retry_stable_paths() {
        use crate::tests::table_data::parquet_rows;
        use parquet::file::reader::{FileReader, SerializedFileReader};
        use parquet::record::RowAccessor;

        let input = Bytes::from(parquet_rows(&[7]));
        let rewrite = |group: &str| {
            pack(vec![
                (format!("{group}/a"), input.clone(), 1),
                (format!("{group}/b"), input.clone(), 1),
            ])
            .unwrap()
            .unwrap()
        };
        let first = rewrite("first");
        assert_eq!(first.relative, rewrite("first").relative);
        assert_ne!(first.relative, rewrite("second").relative);
        let reader = SerializedFileReader::new(Bytes::from(first.bytes)).unwrap();
        let rows: Vec<_> = reader
            .get_row_iter(None)
            .unwrap()
            .map(|row| row.unwrap().get_long(0).unwrap())
            .collect();
        assert_eq!(rows, [7, 7]);
    }

    #[test]
    fn replacement_manifest_preserves_both_sequences_of_untouched_files() {
        let plan = select(files(5, MAX_BYTES as i64 / 2)).unwrap();
        let mut outputs = files(2, 10).into_values().collect::<Vec<_>>();
        for file in &mut outputs {
            file.path.push_str("-new");
            file.rows = 2;
        }
        let bytes = manifest(0, &serde_json::json!({}), 6, &plan, &outputs).unwrap();
        let live = projection(&bytes, 5, Some(6)).unwrap().unwrap();
        assert_eq!(live.len(), 3);
        for file in &live[..2] {
            assert_eq!(
                (file.rows, file.sequence, file.file_sequence, file.snapshot),
                (2, 5, 5, Some(6))
            );
        }
        let retained = &live[2];
        assert_eq!(retained.path, "data/0004");
        assert_eq!(
            (retained.sequence, retained.file_sequence, retained.snapshot),
            (2, 3, Some(4))
        );
    }

    #[test]
    fn each_group_respects_byte_limit_and_leaves_singletons_untouched() {
        let plan = select(files(5, MAX_BYTES as i64 / 2)).unwrap();
        assert_eq!(plan.groups.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2]);
        assert_eq!(plan.retained.len(), 1);
        assert!(select(files(3, MAX_BYTES as i64 / 2 + 1)).is_none());
    }

    #[test]
    fn compaction_preflights_manifest_size_and_partition_spec_before_file_reads() {
        let plan = |length| {
            list(
                7,
                2,
                2,
                1,
                "manifest".into(),
                length,
                (1, 8),
                &Plan::default(),
            )
            .unwrap()
        };
        let large = plan(MANIFEST_LIMIT as i64 + 1);
        assert!(descriptors(&large, 7).unwrap().is_none());
        let small = plan(100);
        assert!(descriptors(&small, 8).unwrap().is_none());
        assert_eq!(descriptors(&small, 7).unwrap().unwrap()[0].length, 100);
    }
}
