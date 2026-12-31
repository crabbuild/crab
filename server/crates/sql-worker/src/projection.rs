use std::{
    collections::HashMap,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU8, Ordering},
    },
};

use bytes::Bytes;
use datafusion::{
    arrow::{
        array::{BooleanArray, Int32Array, Int64Array},
        compute::{CastOptions, cast_with_options, filter_record_batch, max, min},
        datatypes::{DataType, Field, Schema, SchemaRef},
        record_batch::{RecordBatch, RecordBatchOptions},
    },
    catalog::streaming::StreamingTable,
    common::ScalarValue,
    error::DataFusionError,
    execution::TaskContext,
    parquet::arrow::{PARQUET_FIELD_ID_META_KEY, ProjectionMask},
    physical_plan::{
        SendableRecordBatchStream, stream::RecordBatchStreamAdapter, streaming::PartitionStream,
    },
};
use serde::Deserialize;
use serde_json::Value;

use super::{
    BATCH_SIZE, Fetch, Result, ranges,
    scan_plan::{InputKind, MAX_SUM_ROWS, ScanPlan},
};

#[derive(Deserialize)]
struct Projection {
    fields: Vec<Column>,
    #[serde(rename = "identity-ids")]
    identity: Vec<i32>,
    // Only the dataset server binds validated flat Parquet source names.
    // Iceberg always requires physical field IDs, even after renames.
    #[serde(rename = "dataset-sources")]
    sources: Option<HashMap<String, i32>>,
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

pub(super) type Bounds = Arc<[OnceLock<(i64, i64)>; 2]>;

#[derive(Clone)]
struct Partition {
    schema: SchemaRef,
    projection: Arc<Projection>,
    input: u8,
    // Self-joins need independent forward-only cursors on the same input.
    cursors: Arc<AtomicU8>,
    fetch: Fetch,
    bounds: Bounds,
    join_key: Option<usize>,
    row_limit: u64,
}

impl std::fmt::Debug for Partition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Crab Iceberg scan")
    }
}

pub(super) fn table(
    bytes: &[u8],
    plan: Option<&ScanPlan>,
    input: u8,
    fetch: Fetch,
    bounds: Bounds,
    kind: InputKind,
) -> Result<StreamingTable> {
    let mut projection: Projection = serde_json::from_slice(bytes)?;
    if projection.sources.is_some() != (kind != InputKind::Iceberg) {
        return Err("invalid source binding".into());
    }
    if let Some(plan) = plan {
        projection.fields.retain(|f| plan.columns.contains(&f.name));
    }
    let fields = projection
        .fields
        .iter()
        .map(Column::field)
        .collect::<Result<Vec<_>>>()?;
    let schema = Arc::new(Schema::new(fields));
    let join_key = plan
        .and_then(|p| p.join_key.as_ref())
        .map(|name| schema.index_of(name))
        .transpose()?
        // String keys support exchange, but the range protocol is integer-only.
        .filter(|&i| {
            matches!(
                schema.field(i).data_type(),
                DataType::Int32 | DataType::Int64
            )
        });
    let partition = Partition {
        join_key,
        bounds,
        schema: schema.clone(),
        row_limit: match kind {
            // For two distinct direct inputs the server budgets the pair
            // from validated manifest counts. Self-joins retain equal caps.
            InputKind::Iceberg if plan.is_some_and(|p| p.join_key.is_some()) => MAX_SUM_ROWS,
            _ if plan.is_some_and(|p| p.join) => 100_000,
            InputKind::Iceberg
            | InputKind::BackgroundIceberg
            | InputKind::Compare
            | InputKind::BackgroundCompare => MAX_SUM_ROWS,
            InputKind::Dataset => 16 << 20,
            InputKind::FullDataset { rows } => rows,
        },
        projection: Arc::new(projection),

        input,
        fetch,
        cursors: Arc::new(AtomicU8::new(0)),
    };
    Ok(StreamingTable::try_new(schema, vec![Arc::new(partition)])?)
}

impl PartitionStream for Partition {
    fn schema(&self) -> &SchemaRef {
        &self.schema
    }

    fn execute(&self, _: Arc<TaskContext>) -> SendableRecordBatchStream {
        let mut cursor = Cursor {
            partition: self.clone(),
            id: self.cursors.fetch_add(1, Ordering::Relaxed),
            file: ranges::File::default(),
            current: None,
            physical_rows: 0,
            range: None,
        };
        let batches = std::iter::from_fn(move || {
            cursor
                .next_batch()
                .transpose()
                .map(|result| result.map_err(DataFusionError::External))
        });
        Box::pin(RecordBatchStreamAdapter::new(
            self.schema.clone(),
            futures_util::stream::iter(batches),
        ))
    }
}

struct Group {
    reader: datafusion::parquet::arrow::arrow_reader::ParquetRecordBatchReader,
    ids: HashMap<i32, usize>,
    deleted: Vec<usize>,
    expected: usize,
    offset: usize,
}

struct Cursor {
    partition: Partition,
    id: u8,
    file: ranges::File,
    current: Option<Group>,
    physical_rows: u64,
    range: Option<(i64, i64)>,
}

impl Cursor {
    fn open(&mut self, bytes: Bytes) -> Result<Group> {
        let projection = &self.partition.projection;
        let ranges::Group {
            builder,
            rows: expected,
            deleted,
        } = self.file.group(bytes)?;
        if expected as u64 > self.partition.row_limit - self.physical_rows {
            return Err("input exceeds the row budget".into());
        }
        self.physical_rows += expected as u64;
        let mut ids = HashMap::new();
        let mut seen = std::collections::HashSet::new();
        let mut selected = Vec::new();
        for (i, field) in builder.schema().fields().iter().enumerate() {
            let id = if let Some(sources) = &projection.sources {
                let Some(&id) = sources.get(field.name()) else {
                    continue;
                };
                id
            } else {
                field
                    .metadata()
                    .get(PARQUET_FIELD_ID_META_KEY)
                    .ok_or("missing field ID")?
                    .parse::<i32>()?
            };
            if !seen.insert(id) {
                return Err("duplicate field ID".into());
            }
            if projection.fields.iter().any(|field| field.id == id) {
                ids.insert(id, selected.len());
                selected.push(i);
            }
        }
        let mask = ProjectionMask::roots(builder.parquet_schema(), selected);
        let reader = builder
            .with_projection(mask)
            .with_batch_size(BATCH_SIZE)
            .build()?;
        Ok(Group {
            reader,
            ids,
            deleted,
            expected,
            offset: 0,
        })
    }

    fn next_batch(&mut self) -> Result<Option<RecordBatch>> {
        loop {
            let Some(file) = &mut self.current else {
                if self.id > 1 {
                    return Err("too many scans".into());
                }
                let idx = usize::from(self.partition.input);
                let bounds = if self.physical_rows == 0 && self.partition.join_key.is_some() {
                    self.partition.bounds[1 - idx].get().copied()
                } else {
                    None
                };
                let bytes = (self.partition.fetch)(self.partition.input | (self.id << 1), bounds)?;
                if bytes.is_empty() {
                    // Only exhaustion makes a range complete. The scan sees a
                    // superset of rows that can survive SQL residuals.
                    if let Some(range) = self.range {
                        let _ = self.partition.bounds[idx].set(range);
                    }
                    return Ok(None);
                }
                self.current = Some(self.open(bytes)?);
                continue;
            };
            let Some(raw) = file.reader.next() else {
                if file.offset != file.expected {
                    return Err("incomplete physical scan".into());
                }
                self.current = None;
                continue;
            };
            let raw = raw?;
            let schema = &self.partition.schema;
            let projection = &self.partition.projection;
            let ids = &file.ids;
            let offset = file.offset;
            let deleted = &file.deleted;
            let mut arrays = Vec::new();
            for (column, field) in projection.fields.iter().zip(schema.fields()) {
                let target = field.data_type();
                let array = if let Some(&i) = ids.get(&column.id) {
                    let source = raw.column(i);
                    if !promotes(source.data_type(), target) {
                        return Err("unsupported physical type".into());
                    }
                    if source.data_type() == target {
                        arrays.push(source.clone());
                        continue;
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
                RecordBatch::try_new_with_options(Arc::clone(schema), arrays, &options)?;
            let end = offset + raw.num_rows();
            let first = deleted.partition_point(|i| *i < offset);
            let live = if deleted.get(first).is_none_or(|i| *i >= end) {
                projected
            } else {
                let keep = BooleanArray::from_iter(
                    (offset..end).map(|i| deleted.binary_search(&i).is_err()),
                );
                filter_record_batch(&projected, &keep)?
            };
            if end > file.expected || live.get_array_memory_size() > 64 * 1024 * 1024 {
                return Err("invalid or oversized Iceberg batch".into());
            }
            if let Some(index) = self.partition.join_key {
                let column = live.column(index).as_any();
                let bounds = if let Some(a) = column.downcast_ref::<Int64Array>() {
                    min(a).zip(max(a))
                } else if let Some(a) = column.downcast_ref::<Int32Array>() {
                    min(a)
                        .zip(max(a))
                        .map(|(a, b)| (i64::from(a), i64::from(b)))
                } else {
                    return Err("invalid join key".into());
                };
                if let Some((lo, hi)) = bounds {
                    self.range = Some(self.range.map_or((lo, hi), |(a, b)| (lo.min(a), hi.max(b))));
                }
            }
            file.offset = end;
            return Ok(Some(live));
        }
    }
}
