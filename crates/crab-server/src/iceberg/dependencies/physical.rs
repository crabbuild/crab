//! Physical evidence for v3 publication. Read the footer and lineage columns,
//! never ordinary Parquet column data outside the initial tail read.

use std::{ops::Range, sync::Arc};

use apache_avro::{Schema, types::Value};
use bytes::Bytes;
use crab_metadata::iceberg_avro::{self, ParseResult};
use crab_storage::Store;
use object_store::path::Path;
use parquet::{
    basic::Type,
    column::reader::ColumnReaderImpl,
    data_type::Int64Type,
    file::{
        metadata::{ColumnChunkMetaData, ParquetMetaDataReader},
        serialized_reader::SerializedPageReader,
    },
};
use serde::{Deserialize, Serialize};

use super::{CatalogError, invalid, lineage::Rows, load_error};

const ROW_ID: i32 = 2147483540;
const UPDATED: i32 = 2147483539;
const LIMIT: u64 = 32 << 20;
const TAIL: u64 = 64 << 10;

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
    maximum: i64,
    row_offset: Option<u64>,
}

pub(super) async fn verify(
    store: &Store,
    path: &Path,
    location: &str,
    claim: Claim,
    upper: i64,
    mut lineage: Rows,
) -> Result<Rows, CatalogError> {
    let read = |range: Range<u64>| async move {
        let len = range.end - range.start;
        let bytes = if range == (0..claim.size) {
            store
                .get_with_etag_bounded(path, claim.size)
                .await
                .map(|(bytes, _)| bytes)
        } else {
            store.range_get(path, range).await
        }
        .map_err(|e| load_error(location, e))?;
        if bytes.len() as u64 != len {
            return Err(invalid(location, "Truncated Iceberg file"));
        }
        Ok(bytes)
    };
    if claim.format == Format::Avro {
        if claim.size == 0 || claim.size > LIMIT {
            return Err(invalid(location, "Invalid or oversized v3 Avro file"));
        }
        let bytes = read(0..claim.size).await?;
        return decode(location, move || {
            let mut rows = 0;
            iceberg_avro::visit_with_schema(&bytes, LIMIT as usize, |schema, value| {
                if claim.content == 0
                    && let Some(id) = validate_avro_row(schema, value, upper, claim.file_sequence)?
                {
                    lineage.record(rows, id)?;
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
    let bad_footer = || invalid(location, "Invalid or oversized Parquet footer");
    if claim.size < 12 {
        return Err(bad_footer());
    }
    let start = claim.size.saturating_sub(TAIL);
    let tail = read(start..claim.size).await?;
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
    if len > LIMIT || len > claim.size - 12 {
        return Err(bad_footer());
    }
    let offset = claim.size - 8 - len;
    let footer = if offset < start {
        let mut bytes = Vec::with_capacity(len as usize);
        bytes.extend_from_slice(&read(offset..start).await?);
        bytes.extend_from_slice(&tail[..end]);
        Bytes::from(bytes)
    } else {
        tail.slice((offset - start) as usize..end)
    };
    let chunks = decode(location, move || inspect(&footer, offset, claim, upper)).await?;
    for chunk in chunks {
        let bytes = if chunk.range.start >= start {
            tail.slice((chunk.range.start - start) as usize..(chunk.range.end - start) as usize)
        } else {
            read(chunk.range.clone()).await?
        };
        lineage = decode(location, move || validate_column(bytes, chunk, lineage)).await?;
    }
    Ok(lineage)
}

fn validate_avro_row(
    schema: &Schema,
    row: Value,
    upper: i64,
    sequence: i64,
) -> ParseResult<Option<u64>> {
    let mut row_id = None;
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
                if index == 0 {
                    row_id = Some(v as u64);
                }
            }
            _ => return Err("Invalid Avro lineage value".into()),
        }
    }
    Ok(row_id)
}

async fn decode<T: Send + 'static>(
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

fn inspect(footer: &[u8], offset: u64, claim: Claim, upper: i64) -> ParseResult<Vec<Chunk>> {
    let metadata = ParquetMetaDataReader::decode_metadata(footer)?;
    let file = metadata.file_metadata();
    let mut rows = 0_u64;
    let mut chunks = Vec::new();
    for group in metadata.row_groups() {
        let count = u64::try_from(group.num_rows())?;
        rows = rows
            .checked_add(count)
            .ok_or("Parquet row count overflow")?;
        let mut seen = [false; 2];
        for column in group.columns() {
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
            if column.num_values() < group.num_rows()
                || (desc.max_rep_level() == 0 && column.num_values() != group.num_rows())
                || (count > 0 && start == end)
            {
                return Err("Parquet column count or length disagrees with row group".into());
            }
            let info = desc.self_type().get_basic_info();
            if claim.content != 0 || !info.has_id() {
                continue;
            }
            let (index, maximum) = match info.id() {
                ROW_ID => (0, upper - 1),
                UPDATED => (1, claim.file_sequence),
                _ => continue,
            };
            if std::mem::replace(&mut seen[index], true)
                || desc.path().parts().len() != 1
                || desc.max_rep_level() != 0
                || desc.physical_type() != Type::INT64
                || end - start > LIMIT
                || u64::try_from(column.uncompressed_size())? > LIMIT
            {
                return Err("Invalid or oversized Parquet lineage column".into());
            }
            // The reader receives just this chunk, with its dictionary (if any)
            // at byte zero. Preserve the relative offset of the first data page.
            let column = column
                .clone()
                .into_builder()
                .set_dictionary_page_offset(dictionary.map(|_| 0))
                .set_data_page_offset(data - start as i64)
                .build()?;
            chunks.push(Chunk {
                column,
                range: start..end,
                rows: usize::try_from(count)?,
                maximum,
                row_offset: (index == 0).then_some(rows - count),
            });
        }
    }
    if rows != claim.rows || i64::try_from(rows)? != file.num_rows() {
        return Err("Parquet record count differs from manifest or row groups".into());
    }
    Ok(chunks)
}

fn validate_column(bytes: Bytes, chunk: Chunk, mut lineage: Rows) -> ParseResult<Rows> {
    let pages = SerializedPageReader::new(Arc::new(bytes), &chunk.column, chunk.rows, None)?;
    let mut reader =
        ColumnReaderImpl::<Int64Type>::new(chunk.column.column_descr_ptr(), Box::new(pages));
    let mut levels = Vec::new();
    let mut values = Vec::new();
    let mut remaining = chunk.rows;
    loop {
        levels.clear();
        values.clear();
        let (rows, _, _) = reader.read_records(8192, Some(&mut levels), None, &mut values)?;
        let offset = chunk.rows - remaining;
        remaining = remaining
            .checked_sub(rows)
            .ok_or("Excess Parquet lineage rows")?;
        // Nulls inherit from the manifest. Only explicit values are decoded.
        if values
            .iter()
            .any(|&value| value < 0 || value > chunk.maximum)
        {
            return Err("Parquet lineage value exceeds row allocation or file sequence".into());
        }
        if let Some(first) = chunk.row_offset {
            // Definition levels retain null positions. Dense values alone
            // would shift a stored ID onto the wrong deletion-vector bit.
            let mut ids = values.iter();
            for index in 0..rows {
                if chunk.column.column_descr().max_def_level() > 0 {
                    match levels.get(index) {
                        Some(0) => continue,
                        Some(1) => {}
                        _ => return Err("Invalid Parquet lineage definition level".into()),
                    }
                }
                let id = *ids.next().ok_or("Missing Parquet row ID")?;
                lineage.record(first + (offset + index) as u64, id as u64)?;
            }
            if ids.next().is_some() {
                return Err("Excess Parquet row IDs".into());
            }
        }
        if rows == 0 {
            return if remaining == 0 {
                Ok(lineage)
            } else {
                Err("Truncated Parquet lineage column".into())
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use object_store::memory::InMemory;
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
            let result = verify(&store, &path, path.as_ref(), claim, upper, Rows::default()).await;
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
        verify(&store, &path, path.as_ref(), claim, 20_000, Rows::default())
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
            let result = verify(&store, &path, path.as_ref(), claim, 2, Rows::default()).await;
            assert_eq!(result.is_ok(), valid, "{id} {sequence}: {result:?}");
        }
    }
}
