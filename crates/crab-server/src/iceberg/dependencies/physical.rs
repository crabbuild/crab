//! Project lineage, position deletes and equality keys by Iceberg field ID.
//! Publication also checks ordinary pages before retaining a validation receipt.

mod pages;

use std::{ops::Range, sync::Arc};

use apache_avro::{Schema, types::Value};
use bytes::Bytes;
use crab_metadata::iceberg_avro::{self, ParseResult};
use crab_storage::Store;
use parquet::{
    basic::{ConvertedType, Type},
    column::reader::ColumnReaderImpl,
    data_type::{ByteArrayType, Int64Type},
    file::{
        metadata::{ColumnChunkMetaData, ParquetMetaData, ParquetMetaDataReader},
        serialized_reader::SerializedPageReader,
    },
};
use serde::{Deserialize, Serialize};

use super::{CatalogError, equality::Plan, invalid, lineage::Rows, source::Source};

const FILE_PATH: i32 = 2147483546;
const POSITION: i32 = 2147483545;
pub(super) const ROW_ID: i32 = 2147483540;
pub(super) const UPDATED: i32 = 2147483539;
const LIMIT: u64 = 32 << 20;
pub(super) const TAIL: u64 = 64 << 10;

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(super) enum Format {
    Parquet,
    Avro,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(super) struct Claim {
    pub format: Format,
    pub rows: u64,
    pub size: u64,
    pub file_sequence: i64,
    pub content: i32,
}

impl Claim {
    pub(super) fn read_whole(self) -> bool {
        self.format == Format::Avro || self.size <= TAIL
    }
}

struct Chunk {
    column: ColumnChunkMetaData,
    range: Range<u64>,
    rows: usize,
}

struct Group {
    rows: usize,
    equality: std::collections::BTreeMap<i32, Chunk>,
    offset: u64,
    columns: [Option<Chunk>; 2],
}

async fn read(
    store: &Store,
    object: &Source,
    location: &str,
    source: Option<&Bytes>,
    range: Range<u64>,
) -> Result<Bytes, CatalogError> {
    match source {
        Some(bytes) => Ok(bytes.slice(range.start as usize..range.end as usize)),
        None => object.read(store, location, range).await,
    }
}

pub(super) async fn footer(
    store: &Store,
    object: &Source,
    location: &str,
    source: Option<&Bytes>,
) -> Result<(Bytes, u64, Bytes), CatalogError> {
    let read = |range| read(store, object, location, source, range);
    let bad_footer = || invalid(location, "Invalid or oversized Parquet footer");
    if object.size < 12 {
        return Err(bad_footer());
    }
    let start = object.size.saturating_sub(TAIL);
    let tail = read(start..object.size).await?;
    let header = if start == 0 {
        tail.slice(..4)
    } else {
        read(0..4).await?
    };
    if header != b"PAR1"[..] || !tail.ends_with(b"PAR1") {
        return Err(bad_footer());
    }
    let end = tail.len() - 8;
    let len = u32::from_le_bytes(tail[end..end + 4].try_into().map_err(|_| bad_footer())?) as u64;
    if len > LIMIT || len > object.size - 12 {
        return Err(bad_footer());
    }
    let offset = object.size - 8 - len;
    let footer = if offset < start {
        let mut bytes = Vec::with_capacity(len as usize);
        bytes.extend_from_slice(&read(offset..start).await?);
        bytes.extend_from_slice(&tail[..end]);
        Bytes::from(bytes)
    } else {
        tail.slice((offset - start) as usize..end)
    };
    Ok((footer, offset, tail))
}

pub(super) async fn verify(
    store: &Store,
    object: &Source,
    location: &str,
    claim: Claim,
    upper: i64,
    mut lineage: Rows,
    plan: Arc<Plan>,
) -> Result<Rows, CatalogError> {
    let source = lineage.source.clone();
    let read = |range| read(store, object, location, source.as_ref(), range);
    if claim.format == Format::Avro {
        if claim.size == 0 || claim.size > LIMIT {
            return Err(invalid(location, "Invalid or oversized v3 Avro file"));
        }
        let bytes = read(0..claim.size).await?;
        return decode(location, move || {
            let mut rows = 0;
            iceberg_avro::visit_with_schema(&bytes, LIMIT as usize, |schema, value| {
                if plan.active() {
                    plan.avro(schema, &value, rows, &mut lineage)?;
                }
                match claim.content {
                    0 => {
                        let [id, updated] =
                            validate_avro_row(schema, value, upper, claim.file_sequence)?;
                        lineage.record(rows, id, updated)?;
                    }
                    1 => avro_delete(schema, value, &mut lineage)?,
                    _ => {}
                }
                rows += 1;
                Ok(())
            })?;
            if rows != claim.rows {
                return Err("Avro record count differs from manifest".into());
            }
            Ok(lineage)
        })
        .await;
    }
    let (footer, offset, tail) = footer(store, object, location, source.as_ref()).await?;
    let start = claim.size - tail.len() as u64;
    let schema = plan.clone();
    let (groups, metadata) =
        decode(location, move || inspect(&footer, offset, claim, &schema)).await?;
    // Browser previews receive their own bounded file copy. Publication is
    // the only path allowed to persist a receipt for an immutable version.
    let window = if source.is_none() {
        pages::verify(store, object, location, metadata, tail.clone()).await?
    } else {
        pages::Window::default()
    };
    let chunk_bytes = |chunk: &Chunk| {
        let range = chunk.range.clone();
        let tail = &tail;
        let window = &window;
        async move {
            if range.start >= start {
                Ok(tail.slice((range.start - start) as usize..(range.end - start) as usize))
            } else if let Some(bytes) = window.get(&range) {
                Ok(bytes)
            } else {
                read(range).await
            }
        }
    };
    for group in groups {
        // Apply equality matches first. A deleted physical row must not
        // contribute a stored ID to the snapshot uniqueness check.
        if plan.active() {
            let mut chunks = std::collections::BTreeMap::new();
            for (id, chunk) in group.equality {
                let bytes = chunk_bytes(&chunk).await?;
                chunks.insert(id, (chunk.column, bytes));
            }
            let plan = plan.clone();
            lineage = decode(location, move || {
                plan.parquet(group.offset, group.rows, chunks, &mut lineage)?;
                Ok(lineage)
            })
            .await?;
        }
        if claim.content == 1 {
            let [Some(paths), Some(positions)] = group.columns else {
                return Err(invalid(location, "Missing Parquet position delete columns"));
            };
            let names = chunk_bytes(&paths).await?;
            let offsets = chunk_bytes(&positions).await?;
            lineage = decode(location, move || {
                parquet_deletes(paths, names, positions, offsets, lineage)
            })
            .await?;
        } else if group.columns.iter().any(Option::is_some) {
            let mut chunks = [None, None];
            for (entry, column) in chunks.iter_mut().zip(group.columns) {
                if let Some(chunk) = column {
                    let bytes = chunk_bytes(&chunk).await?;
                    *entry = Some((chunk, bytes));
                }
            }
            lineage = decode(location, move || {
                parquet_lineage(
                    chunks,
                    group.offset,
                    group.rows,
                    [upper - 1, claim.file_sequence],
                    lineage,
                )
            })
            .await?;
        }
    }
    Ok(lineage)
}

fn avro_delete(schema: &Schema, row: Value, lineage: &mut Rows) -> ParseResult<()> {
    let (Schema::Record(record), Value::Record(values)) = (schema, row) else {
        return Err("Expected an Avro position delete record".into());
    };
    let mut path = None;
    let mut position = None;
    for (field, (_, value)) in record.fields.iter().zip(values) {
        let id = field
            .custom_attributes
            .get("field-id")
            .and_then(|id| id.as_i64());
        if id == Some(i64::from(FILE_PATH)) && path.is_none() {
            let Value::String(target) = value else {
                return Err("Invalid Avro position delete path".into());
            };
            path = Some(target);
        } else if id == Some(i64::from(POSITION)) && position.is_none() {
            let Value::Long(pos) = value else {
                return Err("Invalid Avro position delete offset".into());
            };
            position = Some(pos);
        } else if id == Some(i64::from(FILE_PATH)) || id == Some(i64::from(POSITION)) {
            return Err("Duplicate Avro position delete field".into());
        }
    }
    lineage.positions.add(
        &path.ok_or("Missing Avro position delete path")?,
        position.ok_or("Missing Avro position delete offset")?,
    )
}

fn parquet_deletes(
    paths: Chunk,
    names: Bytes,
    positions: Chunk,
    offsets: Bytes,
    mut lineage: Rows,
) -> ParseResult<Rows> {
    let mut remaining = paths.rows;
    let mut paths = ColumnReaderImpl::<ByteArrayType>::new(
        paths.column.column_descr_ptr(),
        Box::new(SerializedPageReader::new(
            Arc::new(names),
            &paths.column,
            paths.rows,
            None,
        )?),
    );
    let mut positions = ColumnReaderImpl::<Int64Type>::new(
        positions.column.column_descr_ptr(),
        Box::new(SerializedPageReader::new(
            Arc::new(offsets),
            &positions.column,
            positions.rows,
            None,
        )?),
    );
    let mut targets = Vec::new();
    let mut values = Vec::new();
    loop {
        targets.clear();
        values.clear();
        let (count, _, _) = paths.read_records(4096, None, None, &mut targets)?;
        let (other, _, _) = positions.read_records(4096, None, None, &mut values)?;
        if count != other || targets.len() != count || values.len() != count || count > remaining {
            return Err("Invalid Parquet position delete column lengths".into());
        }
        if count == 0 {
            return if remaining == 0 {
                Ok(lineage)
            } else {
                Err("Truncated Parquet position deletes".into())
            };
        }
        for (path, &position) in targets.iter().zip(&values) {
            lineage.positions.add(path.as_utf8()?, position)?;
        }
        remaining -= count;
    }
}

fn validate_avro_row(
    schema: &Schema,
    row: Value,
    upper: i64,
    sequence: i64,
) -> ParseResult<[Option<u64>; 2]> {
    let mut lineage = [None; 2];
    let (Schema::Record(record), Value::Record(values)) = (schema, row) else {
        return Err("Expected an Iceberg Avro record".into());
    };
    let mut seen = [false; 2];
    for (field, (_, value)) in record.fields.iter().zip(values) {
        let Some(id) = field
            .custom_attributes
            .get("field-id")
            .and_then(|id| id.as_i64())
        else {
            continue;
        };
        let (index, maximum) = match id {
            id if id == i64::from(ROW_ID) => (0, upper - 1),
            id if id == i64::from(UPDATED) => (1, sequence),
            _ => continue,
        };
        if std::mem::replace(&mut seen[index], true) {
            return Err("Duplicate Avro lineage field".into());
        }
        let value = match value {
            Value::Union(_, inner) => *inner,
            value => value,
        };
        match value {
            Value::Null => {}
            Value::Long(v) if (0..=maximum).contains(&v) => {
                lineage[index] = Some(v as u64);
            }
            _ => return Err("Invalid Avro lineage value".into()),
        }
    }
    Ok(lineage)
}

pub(super) async fn decode<T: Send + 'static>(
    location: &str,
    work: impl FnOnce() -> ParseResult<T> + Send + 'static,
) -> Result<T, CatalogError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| {
            tracing::error!(?error, "Iceberg physical file reader failed");
            CatalogError::Internal("Iceberg physical file reader failed".into())
        })?
        .map_err(|error| invalid(location, &format!("Invalid Iceberg file: {error}")))
}

pub(super) fn column_range(
    column: &ColumnChunkMetaData,
    offset: u64,
    rows: i64,
) -> ParseResult<Range<u64>> {
    // byte_range asserts on negative offsets, so validate untrusted
    // footer values before constructing a page reader.
    let dictionary = column.dictionary_page_offset();
    let data = column.data_page_offset();
    let start = u64::try_from(dictionary.unwrap_or(data))?;
    let end = start
        .checked_add(u64::try_from(column.compressed_size())?)
        .ok_or("Parquet column offset overflow")?;
    if column.file_path().is_some()
        || start < 4
        || end > offset
        || !(start..=end).contains(&u64::try_from(data)?)
    {
        return Err("Invalid Parquet column range".into());
    }
    let desc = column.column_descr();
    if column.num_values() < rows
        || (desc.max_rep_level() == 0 && column.num_values() != rows)
        || (rows > 0 && start == end)
    {
        return Err("Parquet column count or length disagrees with row group".into());
    }
    Ok(start..end)
}

pub(super) fn rebase(column: &ColumnChunkMetaData, start: u64) -> ParseResult<ColumnChunkMetaData> {
    // The reader receives just this chunk, with its dictionary (if any)
    // at byte zero. Preserve the relative offset of the first data page.

    let dictionary = column.dictionary_page_offset();
    let data = column.data_page_offset();
    Ok(column
        .clone()
        .into_builder()
        .set_dictionary_page_offset(dictionary.map(|_| 0))
        .set_data_page_offset(data - start as i64)
        .build()?)
}

fn inspect(
    footer: &[u8],
    offset: u64,
    claim: Claim,
    plan: &Plan,
) -> ParseResult<(Vec<Group>, ParquetMetaData)> {
    let metadata = ParquetMetaDataReader::decode_metadata(footer)?;
    let file = metadata.file_metadata();
    let mut rows = 0_u64;
    let mut groups = Vec::new();
    for group in metadata.row_groups() {
        let count = u64::try_from(group.num_rows())?;
        rows = rows
            .checked_add(count)
            .ok_or("Parquet row count overflow")?;
        let mut columns = [None, None];
        let mut equality = std::collections::BTreeMap::new();
        let mut budget = 64_u64 << 20;
        for column in group.columns() {
            let Range { start, end } = column_range(column, offset, group.num_rows())?;
            let desc = column.column_descr();
            let info = desc.self_type().get_basic_info();
            if !info.has_id() {
                if plan.active() {
                    return Err("Missing Parquet field ID for equality projection".into());
                }
                continue;
            }
            let projected = plan.wants(info.id());
            let (index, expected) = match (claim.content, info.id()) {
                _ if projected => (0, desc.physical_type()),
                (0, ROW_ID) => (0, Type::INT64),
                (0, UPDATED) | (1, POSITION) => (1, Type::INT64),
                (1, FILE_PATH) => (0, Type::BYTE_ARRAY),
                _ => continue,
            };
            if (!projected && (columns[index].is_some() || desc.path().parts().len() != 1))
                || desc.max_rep_level() != 0
                || desc.physical_type() != expected
                || (claim.content == 1 && desc.max_def_level() != 0)
                || (!projected
                    && expected == Type::BYTE_ARRAY
                    && desc.converted_type() != ConvertedType::UTF8)
                || end - start > LIMIT
                || u64::try_from(column.uncompressed_size())? > LIMIT
            {
                return Err("Invalid or oversized Parquet lineage or delete projection".into());
            }
            let id = info.id();
            let column = rebase(column, start)?;
            let chunk = Chunk {
                column,
                range: start..end,
                rows: usize::try_from(count)?,
            };
            if projected {
                budget = budget
                    .checked_sub((end - start).max(chunk.column.uncompressed_size() as u64))
                    .ok_or("Iceberg equality column group exceeds memory budget")?;
                if equality.insert(id, chunk).is_some() {
                    return Err("Duplicate Parquet equality field ID".into());
                }
            } else {
                columns[index] = Some(chunk);
            }
        }
        if plan.active() || claim.content == 1 || columns.iter().any(Option::is_some) {
            groups.push(Group {
                rows: usize::try_from(count)?,
                equality,
                offset: rows - count,
                columns,
            });
        }
    }
    if rows != claim.rows || i64::try_from(rows)? != file.num_rows() {
        return Err("Parquet record count differs from manifest or row groups".into());
    }
    Ok((groups, metadata))
}

fn parquet_lineage(
    chunks: [Option<(Chunk, Bytes)>; 2],
    offset: u64,
    count: usize,
    bounds: [i64; 2],
    mut lineage: Rows,
) -> ParseResult<Rows> {
    let mut readers = Vec::new();
    for (index, chunk) in chunks.into_iter().enumerate() {
        let Some((chunk, bytes)) = chunk else {
            continue;
        };
        let pages = SerializedPageReader::new(Arc::new(bytes), &chunk.column, chunk.rows, None)?;
        let reader =
            ColumnReaderImpl::<Int64Type>::new(chunk.column.column_descr_ptr(), Box::new(pages));
        readers.push((index, chunk.column.column_descr().max_def_level(), reader));
    }
    // Columns can have different page boundaries and independent nulls.
    // Reconcile both by physical row before applying the snapshot mask.
    let mut levels = Vec::new();
    let mut values = Vec::new();
    let mut batch = Vec::new();
    let mut start = 0;
    loop {
        let size = (count - start).min(8192);
        batch.clear();
        batch.resize(size, [None; 2]);
        for (index, level, reader) in &mut readers {
            levels.clear();
            values.clear();
            let (rows, _, _) =
                reader.read_records(size.max(1), Some(&mut levels), None, &mut values)?;
            if rows != size || (*level != 0 && levels.len() != size) {
                return Err("Incorrect Parquet lineage row count".into());
            }
            if *level == 0 {
                levels.resize(size, 0);
            }
            let mut dense = values.iter();
            for (pair, &definition) in batch.iter_mut().zip(&levels) {
                if definition != *level {
                    if definition != 0 {
                        return Err("Invalid Parquet lineage definition level".into());
                    }
                    continue;
                }
                let value = *dense.next().ok_or("Missing Parquet lineage value")?;
                if !(0..=bounds[*index]).contains(&value) {
                    return Err(
                        "Parquet lineage value exceeds row allocation or file sequence".into(),
                    );
                }
                pair[*index] = Some(value as u64);
            }
            if dense.next().is_some() {
                return Err("Excess Parquet lineage values".into());
            }
        }
        if size == 0 {
            return Ok(lineage);
        }
        for (i, &[id, updated]) in batch.iter().enumerate() {
            lineage.record(offset + (start + i) as u64, id, updated)?;
        }
        start += size;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use object_store::{memory::InMemory, path::Path};
    use parquet::{file::writer::SerializedFileWriter, schema::parser::parse_message_type};

    #[tokio::test]
    async fn avro_checks_both_lineage_fields_and_the_row_count() {
        let schema = Schema::parse_str(
            r#"{"type":"record","name":"row","fields":[
            {"name":"a","type":"long","field-id":2147483540},
            {"name":"b","type":"long","field-id":2147483539}
        ]}"#,
        )
        .unwrap();
        let mut writer = apache_avro::Writer::new(&schema, Vec::new());
        writer
            .append(Value::Record(vec![
                ("a".into(), Value::Long(4)),
                ("b".into(), Value::Long(3)),
            ]))
            .unwrap();
        let bytes = writer.into_inner().unwrap();
        let store = Store::new(Arc::new(InMemory::new()));
        let path = Path::from("lineage.avro");
        let size = bytes.len() as u64;
        store.put(&path, bytes.into()).await.unwrap();
        for (upper, file_sequence, rows, valid) in [
            (5, 3, 1, true),
            (4, 3, 1, false),
            (5, 2, 1, false),
            (5, 3, 2, false),
        ] {
            let claim = Claim {
                format: Format::Avro,
                rows,
                size,
                file_sequence,
                content: 0,
            };
            let result = verify(
                &store,
                &super::super::source::Source::new(&store, path.clone(), claim.size),
                path.as_ref(),
                claim,
                upper,
                Rows::default(),
                Default::default(),
            )
            .await;
            assert_eq!(
                result.is_ok(),
                valid,
                "{upper} {file_sequence} {rows}: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn large_files_only_read_the_tail_header_and_lineage_chunk() {
        use crab_storage::StorageReadKind;
        use parquet::file::properties::WriterProperties;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let schema = parse_message_type(
            "message table { REQUIRED INT64 lineage = 2147483540; REQUIRED INT64 value = 1; }",
        )
        .unwrap();
        let props = WriterProperties::builder()
            .set_dictionary_enabled(false)
            .build();
        let mut writer =
            SerializedFileWriter::new(Vec::new(), Arc::new(schema), Arc::new(props)).unwrap();
        let mut group = writer.next_row_group().unwrap();
        let values: Vec<i64> = (0..20_000).collect();
        for _ in 0..2 {
            let mut column = group.next_column().unwrap().unwrap();
            column
                .typed::<Int64Type>()
                .write_batch(&values, None, None)
                .unwrap();
            column.close().unwrap();
        }
        group.close().unwrap();
        let bytes = writer.into_inner().unwrap();
        let claim = Claim {
            format: Format::Parquet,
            rows: values.len() as u64,
            size: bytes.len() as u64,
            file_sequence: 1,
            content: 0,
        };
        let store = Store::new(Arc::new(InMemory::new()));
        let path = Path::from("large.parquet");
        store.put(&path, bytes.into()).await.unwrap();
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = reads.clone();
        let store = store.with_read_request_observer(Arc::new(move |kind| {
            assert!(matches!(kind, StorageReadKind::Range));
            counted.fetch_add(1, Ordering::Relaxed);
        }));
        verify(
            &store,
            &super::super::source::Source::new(&store, path.clone(), claim.size),
            path.as_ref(),
            claim,
            20_000,
            Rows::default(),
            Default::default(),
        )
        .await
        .unwrap();
        assert_eq!(reads.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn stored_lineage_is_checked_by_field_id_and_nulls_inherit() {
        let store = Store::new(Arc::new(InMemory::new()));
        for (id, sequence, valid) in [
            (1, 7, true),
            (2, 7, false),
            (-1, 7, false),
            (1, 8, false),
            (1, -1, false),
        ] {
            let path = Path::from(format!("lineage-{id}-{sequence}.parquet"));
            let schema = parse_message_type(
                "message table { OPTIONAL INT64 a = 2147483540; OPTIONAL INT64 b = 2147483539; }",
            )
            .unwrap();
            let mut writer =
                SerializedFileWriter::new(Vec::new(), Arc::new(schema), Default::default())
                    .unwrap();
            let mut group = writer.next_row_group().unwrap();
            for value in [id, sequence] {
                let mut column = group.next_column().unwrap().unwrap();
                column
                    .typed::<Int64Type>()
                    .write_batch(&[value], Some(&[0, 1]), None)
                    .unwrap();
                column.close().unwrap();
            }
            group.close().unwrap();
            let bytes = writer.into_inner().unwrap();
            let claim = Claim {
                format: Format::Parquet,
                rows: 2,
                size: bytes.len() as u64,
                file_sequence: 7,
                content: 0,
            };
            store.put(&path, bytes.into()).await.unwrap();
            let result = verify(
                &store,
                &super::super::source::Source::new(&store, path.clone(), claim.size),
                path.as_ref(),
                claim,
                2,
                Rows::default(),
                Default::default(),
            )
            .await;
            assert_eq!(result.is_ok(), valid, "{id} {sequence}: {result:?}");
        }
    }
}
