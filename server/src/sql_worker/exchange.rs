//! Repartition projected live rows by key before evaluating SQL.
//! Split rows by stable ordinal and recombine additive groups before publication.
use super::{
    Budgeted, Bytes, DataType, Expr, ExprSchemable, LogicalPlan, MAX_RESULT, Operation, Query,
    Result, ScanPlan, execute, logical, partial, scan_plan::MAP_BYTES,
};
use datafusion::{
    arrow::datatypes::SchemaRef,
    arrow::{
        array::{BooleanArray, Int32Array, Int64Array, StringArray},
        compute::filter_record_batch,
        ipc::{reader::StreamReader, writer::StreamWriter},
        record_batch::RecordBatch,
    },
    catalog::streaming::StreamingTable,
    error::DataFusionError,
    execution::TaskContext,
    physical_plan::{
        SendableRecordBatchStream, stream::RecordBatchStreamAdapter, streaming::PartitionStream,
    },
};
use futures_util::{StreamExt, TryStreamExt};
use std::{
    cell::Cell,
    io::{self, Cursor, Read, Seek},
    sync::Arc,
};

// The server starts the worker inside its private staging directory.
// Reopen a verified stream per cursor so joins cannot share a file offset.
#[derive(Debug)]
struct Input {
    schema: SchemaRef,
    source: Source,
}

#[derive(Debug)]
enum Source {
    Map(tempfile::NamedTempFile),
    Buffered(Bytes),
    Run(usize),
}

impl PartitionStream for Input {
    fn schema(&self) -> &SchemaRef {
        &self.schema
    }

    fn execute(&self, _: Arc<TaskContext>) -> SendableRecordBatchStream {
        let input: io::Result<Box<dyn Read + Send>> = match &self.source {
            Source::Map(file) => file.reopen().map(|f| Box::new(f) as _),
            Source::Buffered(bytes) => Ok(Box::new(Cursor::new(bytes.clone()))),
            Source::Run(slot) => {
                std::fs::File::open(super::scan_plan::run_name(*slot)).map(|f| Box::new(f) as _)
            }
        };
        let reader = input.map_err(DataFusionError::from).and_then(|file| {
            let reader = StreamReader::try_new(file, None)?;
            if reader.schema().fields() != self.schema.fields() {
                return Err(DataFusionError::Execution("partial group schema".into()));
            }
            Ok(reader)
        });
        let rows = match reader {
            Ok(reader) => {
                futures_util::stream::iter(reader.map(|b| b.map_err(DataFusionError::from)))
                    .left_stream()
            }
            Err(error) => futures_util::stream::once(async move { Err(error) }).right_stream(),
        };
        Box::pin(RecordBatchStreamAdapter::new(self.schema.clone(), rows))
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
                // A split group needs the projected key and mergeable states.
                // Both maps still shuffle raw rows until the join is evaluated.
                a.grouped_key = partial::grouped_key(plan);
                b.grouped_key = a.grouped_key;
                a.additive = partial::eligible(plan, true);
                b.additive = a.additive;
            }
        }
        _ => {}
    }
}

fn splittable(query: &Query) -> bool {
    if query.plans.len() != 2 {
        return false;
    }
    let LogicalPlan::Projection(project) = &query.plan else {
        return false;
    };
    matches!(
        project.input.as_ref(),
        LogicalPlan::Join(_) | LogicalPlan::Filter(_)
    ) || query.plans.iter().all(ScanPlan::scalar)
        || ScanPlan::join_group(&query.plans).is_some()
}

pub(super) async fn run(
    mut query: Query,
    sql: &str,
    aliases: &[String],
    operation: Operation,
    mut next: impl FnMut() -> Result<Bytes>,
) -> Result<Vec<u8>> {
    let scalar = query.plans.iter().all(|scan| scan.scalar());
    let exchange = query.plans.iter().all(|scan| scan.exchange.is_some());
    let independent = matches!(query.plans.as_slice(), [p] if p.independent() && !p.ordered);
    let parts = match operation {
        Operation::Merge { partitions } if independent || exchange => partitions,
        Operation::Map { partitions, .. } if exchange => partitions,
        Operation::MergeGroups { partitions, .. } if exchange && query.plans.len() == 2 => {
            partitions
        }
        Operation::Reduce {
            partitions,
            bucket,
            stream,
            ..
        } if exchange && bucket < partitions && (!stream || !scalar) => partitions,
        _ => return Err("invalid exchange".into()),
    };
    if !(2..=super::scan_plan::MAX_SLOTS).contains(&parts) {
        return Err("invalid partition count".into());
    }
    if matches!(operation, Operation::Merge { .. }) {
        if scalar {
            let mut bytes = next()?.to_vec();
            for _ in 1..parts {
                bytes = partial::merge(&bytes, &next()?)?;
            }
            if query.partial.is_some() {
                return partial::finalize(query, &bytes).await;
            }
            return Ok(bytes);
        }
        if independent {
            return super::top_n::merge(query, parts, next).await;
        }
        return concatenate(parts, next);
    }
    if let Operation::MergeGroups { stream, .. } = operation {
        let key = ScanPlan::join_group(&query.plans).ok_or("non-additive join group")?;
        let schema = Arc::new(
            super::widen_aggregates(query.plan.clone(), query.dataset)?
                .schema()
                .as_arrow()
                .clone(),
        );
        let inputs = (0..parts)
            .map(|slot| {
                let source = if stream {
                    Source::Run(slot)
                } else {
                    Source::Buffered(next()?)
                };
                Ok(Arc::new(Input {
                    schema: schema.clone(),
                    source,
                }) as Arc<dyn PartitionStream>)
            })
            .collect::<Result<Vec<_>>>()?;
        return combine_groups(query, key, schema, inputs, stream).await;
    }
    let grouped = match query.plans.as_slice() {
        [scan] => scan.grouped_key,
        _ => None,
    };
    if let Operation::Reduce {
        stream: paged,
        bucket,
        split,
        ..
    } = operation
    {
        if let Some(split) = split
            && (!splittable(&query) || split.hot >= parts || split.side > 1)
        {
            return Err("invalid join split".into());
        }
        // Never materialize all mapper outputs in a MemTable. Even if every
        // mapper sends almost its whole allowance to us, expand one at a time.
        let remaining = Cell::new(parts * MAP_BYTES);
        let mut writers = Vec::new();
        for name in aliases {
            let schema = if grouped.is_some() {
                Arc::new(
                    super::widen_aggregates(query.plan.clone(), query.dataset)?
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
            let output = Budgeted {
                file: tempfile::NamedTempFile::new_in(".")?,
                remaining: &remaining,
            };
            writers.push((schema.clone(), StreamWriter::try_new(output, &schema)?));
        }
        // The helper reads its own disjoint keys first. Both reducers
        // then see the hot maps in slot order and keep opposite rows on
        // one side. The other side stays complete, preserving every pair.
        let helper = split.is_some_and(|s| s.hot != bucket);
        let mut ordinal = 0;
        for index in 0..if helper { 2 * parts } else { parts } {
            let mut map = Cursor::new(unpack(next()?)?);
            for (side, (schema, writer)) in writers.iter_mut().enumerate() {
                let stream = StreamReader::try_new(&mut map, None)?;
                if &stream.schema() != schema {
                    return Err("exchange schema".into());
                }
                for batch in stream {
                    let mut batch = batch?;
                    if split.is_some_and(|s| s.side == side) && (!helper || index >= parts) {
                        let take = BooleanArray::from_iter(
                            (0..batch.num_rows()).map(|i| (ordinal + i) % 2 == usize::from(helper)),
                        );
                        ordinal += batch.num_rows();
                        batch = filter_record_batch(&batch, &take)?;
                    }
                    if batch.num_rows() > 0 {
                        writer.write(&batch)?;
                    }
                }
            }
            if map.position() != map.get_ref().len() as u64 {
                return Err("trailing exchange data".into());
            }
        }
        for (name, (schema, writer)) in aliases.iter().zip(writers) {
            let file = writer.into_inner()?.file;
            let input = Input {
                schema: schema.clone(),
                source: Source::Map(file),
            };
            if let Some(key) = grouped {
                return combine_groups(query, key, schema, vec![Arc::new(input)], paged).await;
            }
            let table = Arc::new(StreamingTable::try_new(
                schema.clone(),
                vec![Arc::new(input)],
            )?);
            query.ctx.register_table(name.as_str(), table)?;
        }
        // Rebind the original query so all filters run against the shuffled rows.
        query.plan = logical(&query.ctx, sql, aliases, query.dataset).await?;
        return if paged {
            super::stream::send(query).await
        } else {
            execute(query).await
        };
    }
    let Operation::Map { directory, .. } = operation else {
        return Err("invalid shuffle".into());
    };
    let remaining = Cell::new(MAP_BYTES);
    let mut buckets = (0..parts)
        .map(|_| {
            Ok(Budgeted {
                file: tempfile::tempfile_in(&directory)?,
                remaining: &remaining,
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let mut counts = Vec::new();
    let split = splittable(&query);
    for (name, plan) in aliases.iter().zip(&query.plans) {
        let mut rows = vec![0u32; parts];
        let frame = if grouped.is_some() {
            query
                .ctx
                .execute_logical_plan(super::widen_aggregates(query.plan.clone(), query.dataset)?)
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
                    if split {
                        rows[i] = rows[i]
                            .checked_add(u32::try_from(selected.num_rows())?)
                            .ok_or("join bucket row limit")?;
                    }
                    w.write(&selected)?;
                }
            }
        }
        if split {
            counts.extend(rows);
        }
        for mut writer in writers {
            writer.finish()?;
        }
    }
    let mut output = Vec::new();
    for mut bucket in buckets {
        bucket.file.rewind()?;
        let mut raw = vec![0; bucket.file.metadata()?.len() as usize];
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
    for count in counts {
        output.extend_from_slice(&count.to_le_bytes());
    }
    Ok(output)
}

// These rows already include filters and widened integer sums. Applying
// the SQL again would count partials or repeat the join.
async fn combine_groups(
    query: Query,
    key: usize,
    schema: SchemaRef,
    inputs: Vec<Arc<dyn PartitionStream>>,
    paged: bool,
) -> Result<Vec<u8>> {
    let table = Arc::new(StreamingTable::try_new(schema.clone(), inputs)?);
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
        .read_table(table)?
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
    let rows = Box::pin(RecordBatchStreamAdapter::new(schema, reordered));
    let lineage = super::lineage::metadata(&query.plan);
    if paged {
        super::stream::send_rows(rows, lineage).await
    } else {
        super::encode(rows, lineage).await
    }
}

fn unpack(frame: Bytes) -> Result<Bytes> {
    let size = u32::from_le_bytes(*frame.first_chunk().ok_or("missing bucket size")?) as usize;
    let block = frame.slice(4..);
    if size == 0 || size > MAP_BYTES || block.len() > size {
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
    use std::io::Write;

    #[test]
    fn buckets_share_scratch_and_reject_overflow_before_writing() {
        let remaining = Cell::new(10);
        let bucket = || Budgeted {
            file: Vec::new(),
            remaining: &remaining,
        };
        let (mut hot, mut cold) = (bucket(), bucket());
        hot.write_all(&[1; 9]).unwrap();
        assert!(cold.write_all(&[2; 2]).is_err());
        cold.write_all(&[3]).unwrap();
        assert_eq!(cold.file, [3]);
        assert!(hot.write_all(&[4]).is_err());
    }

    #[test]
    fn bucket_expansion_is_bounded_and_exact() {
        let data = vec![0; MAP_BYTES];
        let frame = Bytes::from(lz4_flex::block::compress_prepend_size(&data));
        assert_eq!(unpack(frame.clone()).unwrap().len(), MAP_BYTES);
        assert!(unpack(frame.slice(..frame.len() - 3)).is_err());
        let oversized = Bytes::copy_from_slice(&((MAP_BYTES + 1) as u32).to_le_bytes());
        assert!(unpack(oversized).is_err());
        let raw = Bytes::from_static(b"\x03\0\0\0abc");
        assert_eq!(unpack(raw).unwrap().as_ref(), b"abc");
    }
}
