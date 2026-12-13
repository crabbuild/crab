use std::{collections::BTreeMap, sync::Arc};

use super::{Cell, Column, Plan, Rows};
use apache_avro::{Schema, types::Value};
use bytes::Bytes;
use crab_metadata::iceberg_avro::ParseResult;
use parquet::{
    column::reader::{ColumnReader, ColumnReaderImpl, get_column_reader},
    data_type::DataType,
    file::{metadata::ColumnChunkMetaData, serialized_reader::SerializedPageReader},
};

type Chunks = BTreeMap<i32, (ColumnChunkMetaData, Bytes)>;

impl Plan {
    pub(in crate::iceberg::dependencies) fn parquet(
        &self,
        offset: u64,
        count: usize,
        mut chunks: Chunks,
        rows: &mut Rows,
    ) -> ParseResult<()> {
        let mut readers = Vec::new();
        for column in &self.columns {
            let Some((chunk, bytes)) = chunks.remove(&column.id) else {
                column.absent(self.collecting)?;
                readers.push(None);
                continue;
            };
            column.parquet(chunk.column_descr())?;
            let level = chunk.column_descr().max_def_level();
            let pages = SerializedPageReader::new(Arc::new(bytes), &chunk, count, None)?;
            readers.push(Some((
                get_column_reader(chunk.column_descr_ptr(), Box::new(pages)),
                level,
            )));
        }
        let mut start = 0;
        let mut tuple = Vec::with_capacity(readers.len());
        loop {
            let size = (count - start).min(1024);
            let mut budget = 32_u64 << 20;
            let mut batch = Vec::with_capacity(readers.len());
            for (reader, field) in readers.iter_mut().zip(&self.columns) {
                let values = match reader {
                    None => {
                        let value = field.absent(self.collecting)?;
                        budget = budget
                            .checked_sub((size * size_of::<Cell>()) as u64)
                            .ok_or("Iceberg equality batch exceeds memory budget")?;
                        vec![value; size]
                    }
                    Some((reader, level)) => read(reader, field, *level, size, &mut budget)?,
                };
                batch.push(values);
            }
            if size == 0 {
                break;
            }
            for i in 0..size {
                tuple.clear();
                tuple.extend(batch.iter().map(|col| col[i].clone()));
                self.accept(offset + (start + i) as u64, &tuple, rows)?;
            }
            start += size;
        }
        Ok(())
    }

    pub(in crate::iceberg::dependencies) fn avro(
        &self,
        schema: &Schema,
        row: &Value,
        position: u64,
        rows: &mut Rows,
    ) -> ParseResult<()> {
        let mut values = BTreeMap::new();
        self.collect(schema, Some(row), &mut values)?;
        let mut tuple = Vec::new();
        for field in &self.columns {
            tuple.push(match values.remove(&field.id) {
                Some(value) => value,
                None => field.absent(self.collecting)?,
            });
        }
        self.accept(position, &tuple, rows)
    }

    fn collect(
        &self,
        schema: &Schema,
        row: Option<&Value>,
        out: &mut BTreeMap<i32, Cell>,
    ) -> ParseResult<()> {
        let Schema::Record(record) = schema else {
            return Err("Expected Avro record for equality projection".into());
        };
        for (i, field) in record.fields.iter().enumerate() {
            let id = field
                .custom_attributes
                .get("field-id")
                .and_then(|v| v.as_i64())
                .and_then(|id| i32::try_from(id).ok())
                .ok_or("Missing Avro equality projection field ID")?;
            let mut value = match row {
                Some(Value::Record(fields)) => Some(&fields.get(i).ok_or("Missing Avro field")?.1),
                None | Some(Value::Null) => None,
                _ => return Err("Invalid Avro struct".into()),
            };
            let mut schema = &field.schema;
            if let Schema::Union(union) = schema {
                let mut types = union
                    .variants()
                    .iter()
                    .filter(|s| !matches!(s, Schema::Null));
                schema = types.next().ok_or("Invalid Avro equality type")?;
                if types.next().is_some() {
                    return Err("Ambiguous Avro equality union".into());
                }
                if let Some(Value::Union(_, inner)) = value {
                    value = Some(inner.as_ref());
                }
            }
            if let Ok(index) = self.columns.binary_search_by_key(&id, |column| column.id) {
                let cell = self.columns[index].avro(schema, value)?;
                if out.insert(id, cell).is_some() {
                    return Err("Duplicate Avro equality field ID".into());
                }
            } else if matches!(schema, Schema::Record(_)) {
                self.collect(schema, value, out)?;
            }
        }
        Ok(())
    }
}

fn read(
    reader: &mut ColumnReader,
    field: &Column,
    level: i16,
    size: usize,
    budget: &mut u64,
) -> ParseResult<Vec<Cell>> {
    use ColumnReader::*;
    match reader {
        BoolColumnReader(r) => values(r, level, size, budget, |v| Ok(Cell::Boolean(v))),
        Int32ColumnReader(r) => values(r, level, size, budget, |v| Ok(Cell::Number(v.into()))),
        Int64ColumnReader(r) => values(r, level, size, budget, |v| Ok(Cell::Number(v.into()))),
        ByteArrayColumnReader(r) => values(r, level, size, budget, |v| field.bytes(v.data())),
        FixedLenByteArrayColumnReader(r) => {
            values(r, level, size, budget, |v| field.bytes(v.data()))
        }
        _ => Err("Invalid Parquet equality field".into()),
    }
}

fn values<T: DataType>(
    reader: &mut ColumnReaderImpl<T>,
    level: i16,
    size: usize,
    budget: &mut u64,
    convert: impl Fn(T::T) -> ParseResult<Cell>,
) -> ParseResult<Vec<Cell>> {
    let mut levels = Vec::new();
    let mut values = Vec::new();
    let (records, _, _) = reader.read_records(size.max(1), Some(&mut levels), None, &mut values)?;
    if records != size || (level > 0 && levels.len() != size) {
        return Err("Incorrect Parquet equality row count".into());
    }
    let mut values = values.into_iter();
    let mut output = Vec::with_capacity(size);
    if level == 0 {
        levels.resize(size, 0);
    }
    for definition in levels {
        let cell = if definition != level {
            if !(0..level).contains(&definition) {
                return Err("Invalid equality definition level".into());
            }
            Cell::Null
        } else {
            convert(values.next().ok_or("Missing Parquet equality value")?)?
        };
        *budget = budget
            .checked_sub(cell.weight())
            .ok_or("Iceberg equality batch exceeds memory budget")?;
        output.push(cell);
    }
    if values.next().is_some() {
        return Err("Excess Parquet equality values".into());
    }
    Ok(output)
}
