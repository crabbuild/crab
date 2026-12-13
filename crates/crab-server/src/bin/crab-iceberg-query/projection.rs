use std::{collections::HashMap, sync::Arc};

use bytes::{Buf, Bytes};
use datafusion::{
    arrow::{
        array::BooleanArray,
        compute::{CastOptions, cast_with_options, filter_record_batch},
        datatypes::{DataType, Field, Schema, SchemaRef},
        record_batch::{RecordBatch, RecordBatchOptions},
    },
    common::ScalarValue,
    parquet::arrow::{PARQUET_FIELD_ID_META_KEY, ProjectionMask},
};
use serde::Deserialize;
use serde_json::Value;

use super::{Result, frame};

#[derive(Deserialize)]
struct Projection {
    fields: Vec<Column>,
    #[serde(rename = "identity-ids")]
    identity: Vec<i32>,
}

#[derive(Deserialize)]
struct Column {
    id: i32,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    required: bool,
    #[serde(rename = "initial-default")]
    initial: Option<Value>,
}

impl Column {
    fn field(&self) -> Result<Field> {
        let kind = match self.kind.as_str() {
            "int" => DataType::Int32,
            "long" => DataType::Int64,
            "boolean" => DataType::Boolean,
            "string" => DataType::Utf8,
            "float" => DataType::Float32,
            "double" => DataType::Float64,
            "date" => DataType::Date32,
            kind if kind.starts_with("decimal(") && kind.ends_with(')') => {
                let (precision, scale) =
                    kind[8..kind.len() - 1].split_once(',').ok_or("decimal")?;
                DataType::Decimal128(precision.trim().parse()?, scale.trim().parse()?)
            }
            _ => return Err("unsupported Iceberg type".into()),
        };
        Ok(Field::new(&self.name, kind, !self.required))
    }

    fn missing(&self, kind: &DataType) -> Result<ScalarValue> {
        match &self.initial {
            Some(Value::String(value)) => {
                let scalar = ScalarValue::try_from_string(value.clone(), kind)?;
                if scalar.is_null() {
                    return Err("invalid default".into());
                }
                Ok(scalar)
            }
            Some(Value::Bool(value)) if *kind == DataType::Boolean => {
                Ok(ScalarValue::Boolean(Some(*value)))
            }
            None if !self.required => Ok(ScalarValue::try_from(kind)?),
            _ => Err("missing required field or unsupported default".into()),
        }
    }
}

fn promotes(from: &DataType, to: &DataType) -> bool {
    match (from, to) {
        (DataType::Int32, DataType::Int64) | (DataType::Float32, DataType::Float64) => true,
        (DataType::Decimal128(p, s), DataType::Decimal128(q, t)) => p <= q && s == t,
        _ => from == to,
    }
}

// Decode the same little-endian schema, file and delete frames as tables/rows.
// Position numbers include deleted rows and reset only at a file boundary.
pub(super) fn decode(mut bytes: Bytes) -> Result<(SchemaRef, Vec<RecordBatch>)> {
    let projection: Projection = serde_json::from_slice(&frame(&mut bytes)?)?;
    let fields = projection
        .fields
        .iter()
        .map(Column::field)
        .collect::<Result<Vec<_>>>()?;
    let schema = Arc::new(Schema::new(fields));
    let mut batches = Vec::new();
    let mut allocated = 0;
    let mut physical_rows = 0;
    while !bytes.is_empty() {
        if bytes.len() < 8 {
            return Err("short file header".into());
        }
        let len = bytes.get_u32_le() as usize;
        let count = bytes.get_u32_le() as usize;
        if count > 100_000 || bytes.len() < count * 4 || bytes.len() - count * 4 < len {
            return Err("short file frame".into());
        }
        let deleted: Vec<_> = (0..count).map(|_| bytes.get_u32_le() as usize).collect();
        let (builder, expected) = super::ranges::Ranges::reader(bytes.split_to(len))?;
        if expected > 100_000 - physical_rows {
            return Err("input exceeds the row budget".into());
        }
        physical_rows += expected;
        let mut ids = HashMap::new();
        let mut seen = std::collections::HashSet::new();
        let mut selected = Vec::new();
        for (i, field) in builder.schema().fields().iter().enumerate() {
            let id = field
                .metadata()
                .get(PARQUET_FIELD_ID_META_KEY)
                .ok_or("missing field ID")?
                .parse::<i32>()?;
            if !seen.insert(id) {
                return Err("duplicate field ID".into());
            }
            if projection.fields.iter().any(|field| field.id == id) {
                ids.insert(id, selected.len());
                selected.push(i);
            }
        }
        let mask = ProjectionMask::roots(builder.parquet_schema(), selected);
        let mut offset = 0;
        for raw in builder
            .with_projection(mask)
            .with_batch_size(1024)
            .build()?
        {
            let raw = raw?;
            let mut arrays = Vec::new();
            for (column, field) in projection.fields.iter().zip(schema.fields()) {
                let target = field.data_type();
                let array = if let Some(&i) = ids.get(&column.id) {
                    let source = raw.column(i);
                    if !promotes(source.data_type(), target) {
                        return Err("unsupported physical type".into());
                    }
                    cast_with_options(
                        source,
                        target,
                        &CastOptions {
                            safe: false,
                            ..Default::default()
                        },
                    )?
                } else {
                    if projection.identity.contains(&column.id) {
                        return Err("missing identity partition column".into());
                    }
                    column.missing(target)?.to_array_of_size(raw.num_rows())?
                };
                arrays.push(array);
            }
            let options = RecordBatchOptions::new().with_row_count(Some(raw.num_rows()));
            let projected =
                RecordBatch::try_new_with_options(Arc::clone(&schema), arrays, &options)?;
            let end = offset + raw.num_rows();
            let keep =
                BooleanArray::from_iter((offset..end).map(|i| deleted.binary_search(&i).is_err()));
            let live = filter_record_batch(&projected, &keep)?;
            allocated += live.get_array_memory_size();
            if allocated > 64 * 1024 * 1024 {
                return Err("decoded projection too large".into());
            }
            batches.push(live);
            offset = end;
        }
        if offset != expected {
            return Err("incomplete physical scan".into());
        }
        if deleted.windows(2).any(|w| w[0] >= w[1]) || deleted.last().is_some_and(|i| *i >= offset)
        {
            return Err("invalid delete positions".into());
        }
    }
    Ok((schema, batches))
}
