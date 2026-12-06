use std::{io::Cursor, ops::Range};

use ::parquet::{
    basic::{ConvertedType, LogicalType, Type as Physical},
    errors::ParquetError,
    file::{
        metadata::{ParquetMetaData, ParquetMetaDataReader, RowGroupMetaData},
        properties::ReaderProperties,
        reader::{ChunkReader, Length, RowGroupReader},
        serialized_reader::SerializedRowGroupReader,
    },
    record::{Field as Cell, reader::RowIter},
    schema::types::Type,
};
use serde_json::Value;

use super::{inventory::Logical, source, *};

pub(super) const MAX_FOOTER: u64 = 4 * 1024 * 1024;
const MAX_GROUP_BYTES: i64 = 128 * 1024 * 1024;
const MAX_GROUP_ROWS: i64 = 1_048_576;
const MAX_ROW_GROUPS: usize = 4096;

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) struct Bounds {
    min: i64,
    max: i64,
}

impl Bounds {
    pub(super) fn includes(self, value: i64) -> bool {
        (self.min..=self.max).contains(&value)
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
                    let width = match physical_type {
                        Physical::INT32 => 32,
                        Physical::INT64 => 64,
                        _ => 0,
                    };
                    width > 0
                        && (logical == Some(&LogicalType::integer(width, true))
                            || logical.is_none() && column.converted_type() == ConvertedType::NONE)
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
                || !(1..=MAX_GROUP_BYTES).contains(&group.total_byte_size())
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
        let descriptor = metadata.schema_descr();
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
            selected.push((field, descriptor.column(physical).self_type_ptr()));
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
        let projection = Type::group_type_builder(descriptor.root_schema().name())
            .with_fields(selected.iter().map(|(_, ty)| ty.clone()).collect())
            .build()
            .map_err(Error::from)?;
        Ok(LoadedGroup {
            metadata: Arc::clone(&self.metadata),
            group,
            projection,
            fields: selected.into_iter().map(|(field, _)| field).collect(),
            chunks: Arc::new(Chunks {
                size: source.size,
                segments,
            }),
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
    projection: Type,
    fields: Vec<usize>,
    chunks: Arc<Chunks>,
}

impl LoadedGroup {
    fn scan(
        self,
        offset: u64,
        cancel: &CancellationToken,
        mut visit: impl FnMut(u64, Vec<(usize, Cell)>) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        let metadata = self.metadata.row_group(self.group);
        let rows = metadata.num_rows() as u64;
        if self.fields.is_empty() {
            for row in offset..rows {
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                if !visit(row, Vec::new())? {
                    break;
                }
            }
            return Ok(());
        }
        let props = Arc::new(ReaderProperties::builder().build());
        let reader = SerializedRowGroupReader::new(self.chunks, metadata, None, props)?;
        let mut records: RowIter<'_> = reader.get_row_iter(Some(self.projection))?;
        for ordinal in 0..rows {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let row = records.next().ok_or(Error::Invalid)??;
            if ordinal < offset {
                continue;
            }
            let values = row.into_columns();
            if values.len() != self.fields.len() {
                return Err(Error::Invalid);
            }
            let cells = self
                .fields
                .iter()
                .copied()
                .zip(values.into_iter().map(|(_, value)| value))
                .collect();
            if !visit(ordinal, cells)? {
                return Ok(());
            }
        }
        if records.next().is_some() {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    pub(super) fn bounds(self, cancel: &CancellationToken) -> Result<Option<Bounds>, Error> {
        let mut bounds: Option<Bounds> = None;
        self.scan(0, cancel, |_, cells| {
            if let Some(value) = cells
                .first()
                .map(|(_, value)| signed(value))
                .transpose()?
                .flatten()
            {
                let found = Bounds {
                    min: value,
                    max: value,
                };
                bounds = Some(bounds.map_or(found, |bounds| bounds.merge(found)));
            }
            Ok(true)
        })?;
        Ok(bounds)
    }

    pub(super) fn page(
        self,
        query: GroupQuery,
        schema: &Schema,
        cancel: &CancellationToken,
    ) -> Result<GroupPage, Error> {
        let mut page = GroupPage {
            rows: Vec::new(),
            next: None,
            bytes: 0,
        };
        self.scan(query.offset.saturating_sub(query.base), cancel, |row, cells| {
            if let Some((field, expected)) = query.predicate {
                let actual = cells.iter().find(|(id, _)| *id == field)
                    .map(|(_, value)| signed(value)).transpose()?.flatten();
                if actual != Some(expected) {
                    return Ok(true);
                }
            }
            let ordinal = query.base.checked_add(row).ok_or(Error::Invalid)?;
            if page.rows.len() == query.length {
                page.next = Some(ordinal);
                return Ok(false);
            }
            let mut object = serde_json::Map::new();
            for (field, cell) in cells {
                if !query.project.contains(&field) {
                    continue;
                }
                let declared = &schema.fields[field];
                let value = match cell {
                    Cell::Null if declared.nullable => Value::Null,
                    other => match declared.kind {
                        Logical::Int64 => Value::String(signed(&other)?.ok_or(Error::Invalid)?.to_string()),
                        Logical::Utf8 if matches!(&other, Cell::Str(value) if value.len() <= 1024 * 1024) => other.to_json_value(),
                        Logical::Boolean if matches!(other, Cell::Bool(_)) => other.to_json_value(),
                        Logical::Float64 if matches!(other, Cell::Float(x) if x.is_finite())
                            || matches!(other, Cell::Double(x) if x.is_finite()) => other.to_json_value(),
                        _ => return Err(Error::Input("Parquet cell is incompatible with the dataset response")),
                    },
                };
                object.insert(declared.name.clone(), value);
            }
            let row = rows::Row { row_idx: ordinal, row: Value::Object(object) };
            let size = serde_json::to_vec(&row)?.len() + 1;
            if page.bytes + size > query.bytes {
                if page.rows.is_empty() && query.full_response {
                    return Err(Error::Input("A projected dataset row exceeds the response limit"));
                }
                page.next = Some(ordinal);
                return Ok(false);
            }
            page.bytes += size;
            page.rows.push(row);
            Ok(true)
        })?;
        Ok(page)
    }
}

pub(super) struct GroupQuery {
    pub(super) offset: u64,
    pub(super) base: u64,
    pub(super) predicate: Option<(usize, i64)>,
    pub(super) project: Vec<usize>,
    pub(super) length: usize,
    pub(super) bytes: usize,
    pub(super) full_response: bool,
}

pub(super) struct GroupPage {
    pub(super) rows: Vec<rows::Row>,
    pub(super) next: Option<u64>,
    pub(super) bytes: usize,
}

fn signed(value: &Cell) -> Result<Option<i64>, Error> {
    match value {
        Cell::Null => Ok(None),
        Cell::Int(value) => Ok(Some(i64::from(*value))),
        Cell::Long(value) => Ok(Some(*value)),
        _ => Err(Error::Invalid),
    }
}
