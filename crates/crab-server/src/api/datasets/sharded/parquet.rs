use std::{io::Cursor, ops::Range};

use ::parquet::{
    arrow::{
        ProjectionMask,
        arrow_reader::{
            ArrowReaderMetadata, ArrowReaderOptions, ParquetRecordBatchReader,
            ParquetRecordBatchReaderBuilder,
        },
    },
    basic::{ConvertedType, LogicalType, Type as Physical},
    errors::ParquetError,
    file::{
        metadata::{ParquetMetaData, ParquetMetaDataReader, RowGroupMetaData},
        reader::{ChunkReader, Length},
    },
};
use arrow_array::{
    Array, BooleanArray, Float32Array, Float64Array, Int32Array, Int64Array, StringArray,
};
use serde_json::Value;

use super::{inventory::Logical, source, *};

pub(super) const MAX_FOOTER: u64 = 4 * 1024 * 1024;
const MAX_GROUP_BYTES: i64 = 128 * 1024 * 1024;
// A wide physical group can exceed the interactive projection limit.
// Its selected column chunks still share the original 128 MiB decode budget.
const MAX_PHYSICAL_BYTES: i64 = 512 * 1024 * 1024;
const MAX_GROUP_ROWS: i64 = 16 * 1024 * 1024;
const MAX_ROW_GROUPS: usize = 4096;

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) struct Bounds {
    min: i64,
    max: i64,
}

impl Bounds {
    pub(super) fn includes(self, op: rows::Operator, value: i64) -> bool {
        op.intersects(self.min, self.max, value)
    }

    pub(super) fn merge(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Summary {
    pub(super) end: u64,
    pub(super) bounds: Option<Bounds>,
}

pub(super) struct Footer {
    metadata: Arc<ParquetMetaData>,
    physical: Vec<Option<usize>>,
    start: u64,
}

impl Footer {
    pub(super) fn native(&self, schema: &Schema, source: &source::Source) -> Option<Native> {
        // A matching set of names is insufficient: a mapping could swap
        // two like-typed fields, or metadata could reinterpret class IDs.
        if self
            .physical
            .iter()
            .enumerate()
            .any(|(i, slot)| *slot != Some(i))
        {
            return None;
        }
        let expected = page::logical_schema(schema);
        let arrow =
            ArrowReaderMetadata::try_new(self.metadata.clone(), ArrowReaderOptions::new()).ok()?;
        if arrow.schema().fields() != expected.fields()
            || hub::features(arrow.schema()).ok()? != hub::features(&expected).ok()?
        {
            return None;
        }
        let uncompressed = self.groups().iter().try_fold(0u64, |total, group| {
            total.checked_add(u64::try_from(group.total_byte_size()).ok()?)
        })?;
        Some(Native {
            sha256: source.download_hash()?,
            bytes: source.size,
            uncompressed,
        })
    }

    pub(super) async fn fetch(
        reader: &source::Reader<'_>,
        source: &mut source::Source,
    ) -> Result<Bytes, Problem> {
        let header = source.read(reader, 0..4).await?;
        let size = source.size;
        let start = size.saturating_sub(64 * 1024).max(4);
        let tail = source.read(reader, start..size).await?;
        let trailer = &tail[tail.len() - 8..];
        let length =
            u32::from_le_bytes(trailer[..4].try_into().map_err(|_| Error::Invalid)?) as u64;
        if &header[..] != b"PAR1"
            || &trailer[4..] != b"PAR1"
            || length == 0
            || length > MAX_FOOTER
            || length > size - 12
        {
            return Err(Error::Input("Invalid or oversized Parquet footer").into());
        }
        let end = tail.len() - 8;
        if length as usize <= end {
            return Ok(tail.slice(end - length as usize..end));
        }
        source.read(reader, size - 8 - length..size - 8).await
    }

    pub(super) fn parse(bytes: &Bytes, size: u64, schema: &Schema) -> Result<Self, Error> {
        let start = size
            .checked_sub(8 + bytes.len() as u64)
            .filter(|offset| *offset >= 4)
            .ok_or(Error::Invalid)?;
        let metadata = Arc::new(ParquetMetaDataReader::decode_metadata(bytes)?);
        let descriptor = metadata.file_metadata().schema_descr();
        if descriptor.num_columns() > 1024
            || metadata.num_row_groups() == 0
            || metadata.num_row_groups() > MAX_ROW_GROUPS
        {
            return Err(Error::Input(
                "Parquet shard exceeds the schema or row group limit",
            ));
        }
        let mut physical = Vec::with_capacity(schema.fields.len());
        for field in &schema.fields {
            let mut columns = descriptor
                .columns()
                .iter()
                .enumerate()
                .filter(|(_, column)| column.path().parts() == field.source);
            let column = columns.next();
            if columns.next().is_some() {
                return Err(Error::Input("Parquet field path is ambiguous"));
            }
            let Some((slot, column)) = column else {
                if field.nullable {
                    physical.push(None);
                    continue;
                }
                return Err(Error::Input(
                    "Required dataset field is missing from a Parquet shard",
                ));
            };
            let identity = column.self_type().get_basic_info();
            let logical = column.logical_type_ref();
            let physical_type = column.physical_type();
            let compatible = match field.kind {
                Logical::Int64 => {
                    // Parquet writers may express signed integers through
                    // ConvertedType alone. Match the width that Arrow decodes.
                    let signed = |width, annotation| {
                        logical == Some(&LogicalType::integer(width, true))
                            || logical.is_none()
                                && (column.converted_type() == ConvertedType::NONE
                                    || column.converted_type() == annotation)
                    };
                    match physical_type {
                        Physical::INT32 => signed(32, ConvertedType::INT_32),
                        Physical::INT64 => signed(64, ConvertedType::INT_64),
                        _ => false,
                    }
                }
                Logical::Utf8 => {
                    physical_type == Physical::BYTE_ARRAY
                        && (logical == Some(&LogicalType::String)
                            || logical.is_none() && column.converted_type() == ConvertedType::UTF8)
                }
                Logical::Boolean => physical_type == Physical::BOOLEAN && logical.is_none(),
                Logical::Float64 => {
                    matches!(physical_type, Physical::FLOAT | Physical::DOUBLE) && logical.is_none()
                }
            };
            if !compatible
                || column.max_rep_level() != 0
                || !field.nullable && column.max_def_level() > 0
                || identity.has_id() && u32::try_from(identity.id()).ok() != Some(field.id)
            {
                return Err(Error::Input(
                    "Parquet field does not match the dataset schema",
                ));
            }
            physical.push(Some(slot));
        }
        let mut rows = 0i64;
        for group in metadata.row_groups() {
            if !(1..=MAX_GROUP_ROWS).contains(&group.num_rows())
                || !(1..=MAX_PHYSICAL_BYTES).contains(&group.total_byte_size())
                || group.num_columns() != descriptor.num_columns()
            {
                return Err(Error::Input(
                    "Parquet row group exceeds the interactive dataset limits",
                ));
            }
            for column in group.columns() {
                let start_offset = column
                    .dictionary_page_offset()
                    .unwrap_or(column.data_page_offset());
                let end_offset = start_offset.checked_add(column.compressed_size());
                if column.file_path().is_some()
                    || start_offset < 4
                    || column.compressed_size() <= 0
                    || column.uncompressed_size() <= 0
                    || column.uncompressed_size() > MAX_GROUP_BYTES
                    || column.data_page_offset() < start_offset
                    || !end_offset
                        .is_some_and(|end| end > column.data_page_offset() && end as u64 <= start)
                {
                    return Err(Error::Input("Invalid Parquet column chunk range"));
                }
            }
            rows = rows.checked_add(group.num_rows()).ok_or(Error::Invalid)?;
        }
        if rows != metadata.file_metadata().num_rows() {
            return Err(Error::Input("Inconsistent Parquet row count"));
        }
        Ok(Self {
            metadata,
            physical,
            start,
        })
    }

    pub(super) fn groups(&self) -> &[RowGroupMetaData] {
        self.metadata.row_groups()
    }

    pub(super) async fn read(
        &self,
        reader: &source::Reader<'_>,
        source: &mut source::Source,
        group: usize,
        fields: &[usize],
        bytes_left: &mut u64,
    ) -> Result<LoadedGroup, Problem> {
        let metadata = self.groups().get(group).ok_or(Error::Invalid)?;
        let mut ranges = Vec::new();
        let mut selected = Vec::new();
        let mut decoded = 0u64;
        for &field in fields {
            let Some(physical) = self.physical[field] else {
                continue;
            };
            let column = metadata.column(physical);
            // parse checked signed offsets, chunk bounds, and external paths.
            let (start, length) = column.byte_range();
            let range = start..start + length;
            if range.end > self.start {
                return Err(Error::Invalid.into());
            }
            *bytes_left = bytes_left.checked_sub(length).ok_or(Problem::Budget)?;
            decoded = decoded
                .checked_add(column.uncompressed_size() as u64)
                .ok_or(Error::Invalid)?;
            if decoded > MAX_GROUP_BYTES as u64 {
                return Err(Problem::Budget);
            }
            ranges.push(range);
            selected.push((physical, field));
        }
        ranges.sort_unstable_by_key(|range| range.start);
        let mut merged: Vec<Range<u64>> = Vec::new();
        for range in &ranges {
            if let Some(last) = merged.last_mut() {
                if range.start < last.end {
                    return Err(Error::Invalid.into());
                }
                if range.start == last.end {
                    last.end = range.end;
                    continue;
                }
            }
            merged.push(range.clone());
        }
        let mut segments = Vec::with_capacity(ranges.len());
        let mut ranges = ranges.into_iter().peekable();
        for merged in merged {
            let bytes = source.read(reader, merged.clone()).await?;
            while ranges.peek().is_some_and(|range| range.end <= merged.end) {
                let range = ranges.next().ok_or(Error::Invalid)?;
                let start = (range.start - merged.start) as usize;
                let end = (range.end - merged.start) as usize;
                segments.push((range, bytes.slice(start..end)));
            }
        }
        // Arrow emits columns in file order even when the request or logical
        // schema orders them differently. Keep the corresponding field IDs.
        selected.sort_unstable();
        Ok(LoadedGroup {
            metadata: Arc::clone(&self.metadata),
            group,
            selected,
            chunks: Chunks {
                size: source.size,
                segments,
            },
        })
    }
}

struct Chunks {
    size: u64,
    segments: Vec<(Range<u64>, Bytes)>,
}

impl Length for Chunks {
    fn len(&self) -> u64 {
        self.size
    }
}

impl ChunkReader for Chunks {
    type T = Cursor<Bytes>;

    fn get_read(&self, start: u64) -> Result<Self::T, ParquetError> {
        let (range, bytes) = self
            .segments
            .iter()
            .find(|(range, _)| range.contains(&start))
            .ok_or_else(|| {
                ParquetError::EOF("Parquet read outside verified column range".to_owned())
            })?;
        Ok(Cursor::new(bytes.slice((start - range.start) as usize..)))
    }

    fn get_bytes(&self, start: u64, length: usize) -> Result<Bytes, ParquetError> {
        let bytes = self.get_read(start)?.into_inner();
        if length > bytes.len() {
            return Err(ParquetError::EOF(
                "Parquet column range is truncated".to_owned(),
            ));
        }
        Ok(bytes.slice(..length))
    }
}

pub(super) struct LoadedGroup {
    metadata: Arc<ParquetMetaData>,
    group: usize,
    selected: Vec<(usize, usize)>,
    chunks: Chunks,
}

impl LoadedGroup {
    pub(super) fn worker_frame(
        &self,
        footer: Option<&Bytes>,
        limit: usize,
    ) -> Result<Vec<u8>, Problem> {
        use bytes::BufMut;
        let length = 16
            + footer.map_or(0, |b| 4 + b.len())
            + self
                .chunks
                .segments
                .iter()
                .map(|(_, b)| 12 + b.len())
                .sum::<usize>();
        if length > limit {
            return Err(Problem::Budget);
        }
        let mut frame = Vec::with_capacity(length);
        if let Some(bytes) = footer {
            frame.put_u64_le(self.chunks.size);
            frame.put_u32_le(bytes.len() as u32);
            frame.extend_from_slice(bytes);
        } else {
            frame.put_u64_le(0);
        }
        frame.put_u32_le(self.group as u32);
        frame.put_u32_le(0); // No Iceberg position deletes on a Git dataset.
        for (range, bytes) in &self.chunks.segments {
            frame.put_u64_le(range.start);
            frame.put_u32_le(bytes.len() as u32);
            frame.extend_from_slice(bytes);
        }
        Ok(frame)
    }

    fn batches(self, offset: u64) -> Result<(Vec<usize>, ParquetRecordBatchReader), Error> {
        let descriptor = self.metadata.file_metadata().schema_descr();
        let mask = ProjectionMask::leaves(descriptor, self.selected.iter().map(|&(slot, _)| slot));
        let text = self
            .selected
            .iter()
            .any(|&(slot, _)| descriptor.column(slot).physical_type() == Physical::BYTE_ARRAY);
        // Reuse only the verified footer and projected chunks. Ignore optional
        // producer-provided Arrow overrides of the validated physical types.
        let metadata = ArrowReaderMetadata::try_new(
            self.metadata,
            ArrowReaderOptions::new().with_skip_arrow_metadata(true),
        )?;
        let reader = ParquetRecordBatchReaderBuilder::new_with_metadata(self.chunks, metadata)
            .with_row_groups(vec![self.group])
            .with_projection(mask)
            .with_offset(usize::try_from(offset).map_err(|_| Error::Invalid)?)
            .with_batch_size(if text { 32 } else { 8192 })
            .build()?;
        Ok((
            self.selected.into_iter().map(|(_, field)| field).collect(),
            reader,
        ))
    }

    pub(super) fn summarize(
        self,
        names: &[(String, String)],
        equality: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<(Option<Bounds>, index::Stats), Error> {
        let rows = self.metadata.row_group(self.group).num_rows() as u64;
        let mut stats = index::Stats::default();
        if !self.selected.is_empty() {
            let (_, reader) = self.batches(0)?;
            for batch in reader {
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let batch = batch?;
                if batch.num_columns() > names.len() {
                    return Err(Error::Invalid);
                }
                stats.observe(&batch)?;
            }
            if stats.rows != rows {
                return Err(Error::Invalid);
            }
        }
        let bounds = stats
            .remap(names, rows, equality)?
            .map(|(min, max)| Bounds { min, max });
        Ok((bounds, stats))
    }

    pub(super) fn page(
        self,
        query: GroupQuery,
        schema: &Schema,
        cancel: &CancellationToken,
    ) -> Result<GroupPage, Error> {
        let mut page = GroupPage {
            hits: 0,
            rows: Vec::new(),
            next: None,
            bytes: 0,
        };
        let expected = self.metadata.row_group(self.group).num_rows() as u64;
        let mut row = query.offset.saturating_sub(query.base);
        let (fields, reader) = self.batches(row)?;
        let mut predicates = Vec::new();
        for test in &query.predicate {
            let Some(slot) = fields.iter().position(|&f| f == test.field) else {
                return Ok(page);
            };
            predicates.push((slot, test));
        }
        for batch in reader {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let batch = batch?;
            if batch.num_columns() != fields.len() || row + batch.num_rows() as u64 > expected {
                return Err(Error::Invalid);
            }
            for i in 0..batch.num_rows() {
                let ordinal = query.base.checked_add(row).ok_or(Error::Invalid)?;
                row += 1;
                let mut matches = true;
                for &(slot, test) in &predicates {
                    let array = batch.column(slot).as_ref();
                    let field = &schema.fields[test.field];
                    let actual = if matches!(field.kind, Logical::Int64) {
                        signed(array, i)?.map_or(Value::Null, Value::from)
                    } else {
                        cell(array, i, field)?
                    };
                    if !test.op.matches(&actual, &test.value) {
                        matches = false;
                        break;
                    }
                }
                if !matches {
                    continue;
                }
                let counting = query
                    .viewer
                    .as_ref()
                    .is_some_and(|(s, _)| !matches!(s.as_ref(), rows::Selection::Rows));
                if !counting && page.rows.len() == query.length {
                    page.next = Some(ordinal);
                    return Ok(page);
                }
                let mut object = serde_json::Map::new();
                for (&field, column) in fields.iter().zip(batch.columns()) {
                    if query.project.contains(&field) {
                        let declared = &schema.fields[field];
                        // Browser clients need decimal strings for 64-bit IDs.
                        // Viewer filtering and serialization both need exact integers.
                        let value = if query.viewer.is_some()
                            && !column.is_null(i)
                            && matches!(declared.kind, Logical::Int64)
                        {
                            signed(column.as_ref(), i)?.map_or(Value::Null, Value::from)
                        } else {
                            cell(column.as_ref(), i, declared)?
                        };
                        object.insert(declared.name.clone(), value);
                    }
                }
                let record = rows::Row {
                    row_idx: ordinal,
                    row: Value::Object(object),
                };
                if let Some((selection, skip)) = &query.viewer {
                    if !rows::matches_row(&record.row, selection) {
                        continue;
                    }
                    page.hits += 1;
                    if counting && (page.hits <= *skip || page.rows.len() == query.length) {
                        continue;
                    }
                }
                let size = serde_json::to_vec(&record)?.len() + 1;
                if page.bytes + size > query.bytes {
                    if page.rows.is_empty() && query.full_response {
                        return Err(Error::Input(
                            "A projected dataset row exceeds the response limit",
                        ));
                    }
                    page.next = Some(ordinal);
                    return Ok(page);
                }
                page.bytes += size;
                page.rows.push(record);
            }
        }
        if row != expected {
            return Err(Error::Invalid);
        }
        Ok(page)
    }
}

#[derive(Clone, serde::Serialize)]
pub(super) struct FieldFilter {
    pub(super) field: usize,
    pub(super) op: rows::Operator,
    pub(super) value: Value,
}

pub(super) struct GroupQuery {
    pub(super) viewer: Option<(Arc<rows::Selection>, u64)>,
    pub(super) offset: u64,
    pub(super) base: u64,
    pub(super) predicate: Vec<FieldFilter>,
    pub(super) project: Vec<usize>,
    pub(super) length: usize,
    pub(super) bytes: usize,
    pub(super) full_response: bool,
}

pub(super) struct GroupPage {
    pub(super) hits: u64,
    pub(super) rows: Vec<rows::Row>,
    pub(super) next: Option<u64>,
    pub(super) bytes: usize,
}

fn signed(column: &dyn Array, row: usize) -> Result<Option<i64>, Error> {
    if column.is_null(row) {
        return Ok(None);
    }
    if let Some(values) = column.as_any().downcast_ref::<Int64Array>() {
        return Ok(Some(values.value(row)));
    }
    let values = column
        .as_any()
        .downcast_ref::<Int32Array>()
        .ok_or(Error::Invalid)?;
    Ok(Some(i64::from(values.value(row))))
}

fn cell(column: &dyn Array, row: usize, field: &inventory::Field) -> Result<Value, Error> {
    if column.is_null(row) {
        return field.nullable.then_some(Value::Null).ok_or(Error::Invalid);
    }
    let values = column.as_any();
    match field.kind {
        Logical::Int64 => Ok(Value::String(
            signed(column, row)?.ok_or(Error::Invalid)?.to_string(),
        )),
        Logical::Boolean => Ok(Value::Bool(
            values
                .downcast_ref::<BooleanArray>()
                .ok_or(Error::Invalid)?
                .value(row),
        )),
        Logical::Utf8 => {
            let text = values
                .downcast_ref::<StringArray>()
                .ok_or(Error::Invalid)?
                .value(row);
            if text.len() > 1024 * 1024 {
                return Err(Error::Input(
                    "A projected dataset string exceeds the response limit",
                ));
            }
            Ok(Value::String(text.to_owned()))
        }
        Logical::Float64 => {
            let value = if let Some(double) = values.downcast_ref::<Float64Array>() {
                double.value(row)
            } else {
                f64::from(
                    values
                        .downcast_ref::<Float32Array>()
                        .ok_or(Error::Invalid)?
                        .value(row),
                )
            };
            serde_json::Number::from_f64(value)
                .map(Value::Number)
                .ok_or(Error::Input(
                    "Non-finite values cannot be represented in dataset JSON",
                ))
        }
    }
}
