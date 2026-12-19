//! Repartition projected live rows by key before evaluating SQL.
//! No two reducers can see the same key, including the NULL group.
use super::{
    Bytes, DataType, Expr, ExprSchemable, LogicalPlan, MAX_RESULT, Operation, Query, Result,
    ScanPlan, execute, logical, partial, scan_plan::BUCKET_BYTES,
};
use datafusion::{
    arrow::{
        array::{BooleanArray, Int32Array, Int64Array, StringArray},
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
        LogicalPlan::Aggregate(agg) if partial::eligible(plan, true) => (agg.input.as_ref(), None),
        LogicalPlan::Aggregate(agg) => {
            let [key @ Expr::Column(c)] = agg.group_expr.as_slice() else {
                return;
            };
            if !matches!(
                key.get_type(agg.input.schema().as_ref()),
                Ok(DataType::Int32 | DataType::Int64 | DataType::Utf8)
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
        ([scan], LogicalPlan::TableScan(_), Some(c)) => {
            scan.exchange = Some(c.name.clone());
            scan.grouped_key = partial::grouped_key(plan);
        }
        ([a, b], LogicalPlan::Join(_), key) => {
            // The optimizer proves a direct same-type equijoin. For a grouped
            // join the grouping column must be one of those exact keys.
            if let (Some(x), Some(y)) = (&a.join_key, &b.join_key)
                && key.is_none_or(|c| x == y && c.name == *x)
            {
                a.exchange = Some(x.clone());
                b.exchange = Some(y.clone());
                // Each reducer evaluates a complete join for its keys. Only
                // additive global aggregates can then merge across reducers.
                a.additive = partial::eligible(plan, true);
                b.additive = a.additive;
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
    let scalar = query.plans.iter().all(|scan| scan.additive);
    let exchange = query.plans.iter().all(|scan| scan.exchange.is_some());
    let parts = match operation {
        Operation::Merge { partitions } if scalar || exchange => partitions,
        Operation::Map { partitions, .. } if exchange => partitions,
        Operation::Reduce { partitions, bucket } if exchange && bucket < partitions => partitions,
        _ => return Err("invalid exchange".into()),
    };
    let limit = if scalar && !exchange {
        super::scan_plan::SCALAR_SLOTS
    } else {
        super::scan_plan::EXCHANGE_SLOTS
    };
    if !(2..=limit).contains(&parts) {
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
    let grouped = query.plans.first().and_then(|scan| scan.grouped_key);
    if let Operation::Reduce { .. } = operation {
        let mut maps = (0..parts)
            .map(|_| unpack(next()?).map(Cursor::new))
            .collect::<Result<Vec<_>>>()?;
        for name in aliases {
            let schema = if grouped.is_some() {
                Arc::new(
                    super::widen_sums(query.plan.clone())?
                        .schema()
                        .as_arrow()
                        .clone(),
                )
            } else {
                query
                    .ctx
                    .deregister_table(name.as_str())?
                    .ok_or("input")?
                    .schema()
            };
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
            if let Some(key) = grouped {
                if maps
                    .iter()
                    .any(|m| m.position() != m.get_ref().len() as u64)
                {
                    return Err("trailing exchange data".into());
                }
                // The mapper already evaluated filters and widened integer
                // sums. Replaying the SQL here would count partial rows.
                batches.push(RecordBatch::new_empty(schema.clone()));
                let column = |i| {
                    Expr::Column(datafusion::common::Column::new_unqualified(
                        schema.field(i).name(),
                    ))
                };
                let sums = (0..schema.fields().len())
                    .filter(|&i| i != key)
                    .map(|i| datafusion::functions_aggregate::expr_fn::sum(column(i)))
                    .collect();
                let stream = query
                    .ctx
                    .read_batches(batches)?
                    .aggregate(vec![column(key)], sums)?
                    .execute_stream()
                    .await?;
                let result = schema.clone();
                let reordered = stream.and_then(move |batch| {
                    let mut columns = batch.columns().to_vec();
                    let group = columns.remove(0);
                    columns.insert(key, group);
                    futures_util::future::ready(
                        RecordBatch::try_new(result.clone(), columns).map_err(Into::into),
                    )
                });
                return super::encode(Box::pin(
                    datafusion::physical_plan::stream::RecordBatchStreamAdapter::new(
                        schema, reordered,
                    ),
                ))
                .await;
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
        let frame = if grouped.is_some() {
            query
                .ctx
                .execute_logical_plan(super::widen_sums(query.plan.clone())?)
                .await?
        } else {
            query.ctx.table(name.as_str()).await?
        };
        let mut stream = frame.execute_stream().await?;
        let schema = stream.schema();
        let index = match grouped {
            Some(index) => index,
            None => schema.index_of(plan.exchange.as_deref().ok_or("missing key")?)?,
        };
        let mut writers = buckets
            .iter_mut()
            .map(|bucket| StreamWriter::try_new(bucket, &schema))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        while let Some(batch) = stream.try_next().await? {
            let column = batch.column(index).as_any();
            // Mix high bits too. Sequential IDs with a common stride otherwise
            // collapse onto one reducer when the width divides that stride.
            let bucket = |v: Option<i64>| {
                let x = v.unwrap_or_default() as u64;
                let x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                let x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                (x ^ (x >> 31)) as usize % parts
            };
            let keys: Vec<_> = if let Some(a) = column.downcast_ref::<Int64Array>() {
                a.iter().map(bucket).collect()
            } else if let Some(a) = column.downcast_ref::<Int32Array>() {
                a.iter().map(|x| bucket(x.map(i64::from))).collect()
            } else if let Some(a) = column.downcast_ref::<StringArray>() {
                a.iter()
                    .map(|value| {
                        value.map_or(0, |text| {
                            let hash = blake3::hash(text.as_bytes());
                            let [a, b, c, d, ..] = *hash.as_bytes();
                            u32::from_le_bytes([a, b, c, d]) as usize % parts
                        })
                    })
                    .collect()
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
    let mut output = Vec::new();
    for mut bucket in buckets {
        bucket.file.rewind()?;
        let mut raw = vec![0; bucket.bytes];
        bucket.file.read_exact(&mut raw)?;
        let compressed = lz4_flex::block::compress(&raw);
        // Equal lengths identify an uncompressed block. Expansion is bounded
        // independently of the smaller serialized checkpoint limit.
        let data = if compressed.len() < raw.len() {
            &compressed
        } else {
            &raw
        };
        output.extend_from_slice(&((4 + data.len()) as u32).to_le_bytes());
        output.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        output.extend_from_slice(data);
    }
    Ok(output)
}

fn unpack(frame: Bytes) -> Result<Bytes> {
    let size = u32::from_le_bytes(*frame.first_chunk().ok_or("missing bucket size")?) as usize;
    let block = frame.slice(4..);
    if size == 0 || size > BUCKET_BYTES || block.len() > size {
        return Err("invalid bucket size".into());
    }
    if block.len() == size {
        return Ok(block);
    }
    let mut raw = vec![0; size];
    if lz4_flex::block::decompress_into(&block, &mut raw)? != size {
        return Err("incomplete exchange bucket".into());
    }
    Ok(Bytes::from(raw))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_expansion_is_bounded_and_exact() {
        let data = vec![0; BUCKET_BYTES];
        let frame = Bytes::from(lz4_flex::block::compress_prepend_size(&data));
        assert_eq!(unpack(frame.clone()).unwrap().len(), BUCKET_BYTES);
        assert!(unpack(frame.slice(..frame.len() - 3)).is_err());
        let oversized = Bytes::copy_from_slice(&((BUCKET_BYTES + 1) as u32).to_le_bytes());
        assert!(unpack(oversized).is_err());
        let raw = Bytes::from_static(b"\x03\0\0\0abc");
        assert_eq!(unpack(raw).unwrap().as_ref(), b"abc");
    }
}
