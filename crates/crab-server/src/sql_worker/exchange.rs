//! Repartition projected live rows by integer key before evaluating SQL.
//! No two reducers can see the same key, including the NULL group.
use super::{
    Bytes, DataType, Expr, ExprSchemable, LogicalPlan, MAX_RESULT, Operation, Query, Result,
    ScanPlan, execute, logical, partial, scan_plan::BUCKET_BYTES,
};
use datafusion::{
    arrow::{
        array::{BooleanArray, Int32Array, Int64Array},
        compute::filter_record_batch,
        ipc::{reader::StreamReader, writer::StreamWriter},
        record_batch::RecordBatch,
    },
    datasource::MemTable,
};
use futures_util::TryStreamExt;
use std::{
    fs::File,
    io::{self, Cursor, Read, Seek, Write},
    sync::Arc,
};

// Each reducer owns a file containing one complete IPC stream per alias.
// Enforce capacity on writes, including IPC headers and stream terminators.
struct Bucket {
    file: File,
    bytes: usize,
}

impl Write for Bucket {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > BUCKET_BYTES - self.bytes {
            return Err(io::Error::other("exchange bucket full"));
        }
        let written = self.file.write(data)?;
        self.bytes += written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

pub(super) fn plan(plan: &LogicalPlan, scans: &mut [ScanPlan]) {
    // Sort, limits, nested aggregates, and HAVING need a global stage.
    let LogicalPlan::Projection(project) = plan else {
        return;
    };
    let input = project.input.as_ref();
    let (input, group) = match input {
        LogicalPlan::Aggregate(agg) => {
            let [key @ Expr::Column(c)] = agg.group_expr.as_slice() else {
                return;
            };
            if !matches!(
                key.get_type(agg.input.schema().as_ref()),
                Ok(DataType::Int32 | DataType::Int64)
            ) {
                return;
            }
            (agg.input.as_ref(), Some(c))
        }
        _ => (input, None),
    };
    let input = match input {
        LogicalPlan::Filter(f) => f.input.as_ref(),
        other => other,
    };
    match (scans, input, group) {
        ([scan], LogicalPlan::TableScan(_), Some(c)) => scan.exchange = Some(c.name.clone()),
        ([a, b], LogicalPlan::Join(_), key) => {
            // The optimizer proves a direct same-type equijoin. For a grouped
            // join the grouping column must be one of those exact keys.
            if let (Some(x), Some(y)) = (&a.join_key, &b.join_key)
                && key.is_none_or(|c| x == y && c.name == *x)
            {
                a.exchange = Some(x.clone());
                b.exchange = Some(y.clone());
            }
        }
        _ => {}
    }
}

pub(super) async fn run(
    mut query: Query,
    sql: &str,
    aliases: &[String],
    operation: Operation,
    mut next: impl FnMut() -> Result<Bytes>,
) -> Result<Vec<u8>> {
    let scalar = matches!(query.plans.as_slice(), [scan] if scan.additive);
    let exchange = query.plans.iter().all(|scan| scan.exchange.is_some());
    let parts = match operation {
        Operation::Merge { partitions } if scalar || exchange => partitions,
        Operation::Map { partitions, .. } if exchange => partitions,
        Operation::Reduce { partitions, bucket } if exchange && bucket < partitions => partitions,
        _ => return Err("invalid exchange".into()),
    };
    if !(2..=4).contains(&parts) {
        return Err("invalid partition count".into());
    }
    if matches!(operation, Operation::Merge { .. }) {
        if scalar {
            let mut bytes = next()?.to_vec();
            for _ in 1..parts {
                bytes = partial::merge(&bytes, &next()?)?;
            }
            return Ok(bytes);
        }
        return concatenate(parts, next);
    }
    if let Operation::Reduce { .. } = operation {
        let mut maps = (0..parts)
            .map(|_| next().map(Cursor::new))
            .collect::<Result<Vec<_>>>()?;
        for name in aliases {
            let schema = query
                .ctx
                .deregister_table(name.as_str())?
                .ok_or("input")?
                .schema();
            let mut batches = Vec::new();
            for map in &mut maps {
                let stream = StreamReader::try_new(map, None)?;
                if stream.schema() != schema {
                    return Err("exchange schema".into());
                }
                for batch in stream {
                    batches.push(batch?);
                }
            }
            let table = MemTable::try_new(schema, vec![batches])?;
            query.ctx.register_table(name.as_str(), Arc::new(table))?;
        }
        if maps
            .iter()
            .any(|m| m.position() != m.get_ref().len() as u64)
        {
            return Err("trailing exchange data".into());
        }
        // Rebind the original query so all filters run against the shuffled rows.
        query.plan = logical(&query.ctx, sql, aliases, query.dataset).await?;
        return execute(query).await;
    }
    let Operation::Map { directory, .. } = operation else {
        return Err("invalid shuffle".into());
    };
    let mut buckets = (0..parts)
        .map(|_| {
            Ok(Bucket {
                file: tempfile::tempfile_in(&directory)?,
                bytes: 0,
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    for (name, plan) in aliases.iter().zip(&query.plans) {
        let mut stream = query
            .ctx
            .table(name.as_str())
            .await?
            .execute_stream()
            .await?;
        let schema = stream.schema();
        let index = schema.index_of(plan.exchange.as_deref().ok_or("missing key")?)?;
        let mut writers = buckets
            .iter_mut()
            .map(|bucket| StreamWriter::try_new(bucket, &schema))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        while let Some(batch) = stream.try_next().await? {
            let column = batch.column(index).as_any();
            let bucket = |v: Option<i64>| v.unwrap_or_default().rem_euclid(parts as i64) as usize;
            let keys: Vec<_> = if let Some(a) = column.downcast_ref::<Int64Array>() {
                a.iter().map(bucket).collect()
            } else if let Some(a) = column.downcast_ref::<Int32Array>() {
                a.iter().map(|x| bucket(x.map(i64::from))).collect()
            } else {
                return Err("invalid exchange key".into());
            };
            for (i, w) in writers.iter_mut().enumerate() {
                let mask = BooleanArray::from_iter(keys.iter().map(|k| *k == i));
                let selected = filter_record_batch(&batch, &mask)?;
                if selected.num_rows() != 0 {
                    w.write(&selected)?;
                }
            }
        }
        for mut writer in writers {
            writer.finish()?;
        }
    }
    let mut output = Vec::with_capacity(buckets.iter().map(|b| b.bytes + 4).sum());
    for mut bucket in buckets {
        output.extend_from_slice(&(bucket.bytes as u32).to_le_bytes());
        bucket.file.rewind()?;
        let start = output.len();
        output.resize(start + bucket.bytes, 0);
        bucket.file.read_exact(&mut output[start..])?;
    }
    Ok(output)
}

fn concatenate(parts: usize, mut next: impl FnMut() -> Result<Bytes>) -> Result<Vec<u8>> {
    let mut rows = 0;
    let mut writer = None;
    let mut schema = None;
    for _ in 0..parts {
        let bytes = next()?;
        let stream = StreamReader::try_new(bytes.as_ref(), None)?;
        if schema.get_or_insert_with(|| stream.schema()) != &stream.schema() {
            return Err("partition schema".into());
        }
        if writer.is_none() {
            writer = Some(StreamWriter::try_new(Vec::new(), &stream.schema())?);
        }
        let w = writer.as_mut().ok_or("writer")?;
        for batch in stream {
            let batch: RecordBatch = batch?;
            rows += batch.num_rows();
            if rows > 10_000 {
                return Err("result row limit".into());
            }
            if batch.num_rows() != 0 {
                w.write(&batch)?;
            }
            if w.get_ref().len() > MAX_RESULT {
                return Err("result size".into());
            }
        }
    }
    Ok(writer.ok_or("no partitions")?.into_inner()?)
}
