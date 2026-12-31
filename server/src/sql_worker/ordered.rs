//! Merge already sorted Arrow runs without a second sort or a table scan.
use super::{Budgeted, Expr, Query, Result, scan_plan, top_n};
use datafusion::{
    arrow::{
        compute::SortOptions,
        ipc::{reader::StreamReader, writer::StreamWriter},
    },
    error::DataFusionError,
    execution::memory_pool::MemoryConsumer,
    physical_expr::{LexOrdering, PhysicalSortExpr, expressions::Column},
    physical_plan::{
        SendableRecordBatchStream,
        metrics::{BaselineMetrics, ExecutionPlanMetricsSet},
        sorts::streaming_merge::StreamingMergeBuilder,
        stream::RecordBatchStreamAdapter,
    },
};
use futures_util::TryStreamExt;
use scan_plan::MERGE_FAN_IN;
use std::{cell::Cell, fs::File, io::Seek, path::Path, sync::Arc};

enum Run {
    Checkpoint(usize),
    Intermediate(File),
}

pub(super) async fn merge(
    query: &Query,
    partitions: usize,
    directory: &Path,
    intermediate_bytes: usize,
    mut progress: impl FnMut() -> Result<()>,
) -> Result<SendableRecordBatchStream> {
    if !(2..=scan_plan::MAX_SLOTS).contains(&partitions)
        || !matches!(query.plans.as_slice(), [scan] if scan.ordered)
    {
        return Err("invalid ordered merge".into());
    }
    let schema = query.plan.schema();
    let mut keys = Vec::new();
    for key in top_n::keys(&query.plan).ok_or("missing order")? {
        let Expr::Column(column) = key.expr else {
            return Err("invalid sort key".into());
        };
        let index = schema.index_of_column(&column)?;
        keys.push(PhysicalSortExpr::new(
            Arc::new(Column::new(&column.name, index)),
            SortOptions {
                descending: !key.asc,
                nulls_first: key.nulls_first,
            },
        ));
    }
    let ordering = LexOrdering::new(keys).ok_or("missing sort keys")?;
    let mut files: Vec<_> = (0..partitions).map(Run::Checkpoint).collect();
    let remaining = Cell::new(intermediate_bytes);
    while files.len() > MERGE_FAN_IN {
        let mut pass = files.split_off(scan_plan::intermediate_runs(files.len()));
        let mut inputs = files.into_iter();
        while !inputs.as_slice().is_empty() {
            let group = inputs.by_ref().take(MERGE_FAN_IN);
            let mut stream = merge_group(query, &ordering, directory, group)?;
            let output = Budgeted {
                file: tempfile::tempfile_in(directory)?,
                remaining: &remaining,
            };
            let mut writer = StreamWriter::try_new(output, &stream.schema())?;
            if let Some(batch) = stream.try_next().await? {
                writer.write(&batch)?;
                // Take one credit per active group while its output is
                // private. A dead coordinator must not drive further passes.
                progress()?;
                while let Some(batch) = stream.try_next().await? {
                    writer.write(&batch)?;
                }
            }
            let mut file = writer.into_inner()?.file;
            file.rewind()?;
            pass.push(Run::Intermediate(file));
        }
        files = pass;
    }
    merge_group(query, &ordering, directory, files)
}

fn merge_group(
    query: &Query,
    ordering: &LexOrdering,
    directory: &Path,
    files: impl IntoIterator<Item = Run>,
) -> Result<SendableRecordBatchStream> {
    let schema = query.plan.schema();
    let mut streams = Vec::<SendableRecordBatchStream>::with_capacity(MERGE_FAN_IN);
    for run in files {
        let file = match run {
            Run::Checkpoint(slot) => File::open(directory.join(scan_plan::run_name(slot)))?,
            Run::Intermediate(file) => file,
        };
        let reader = StreamReader::try_new(file, None)?;
        if reader.schema().fields() != schema.as_arrow().fields() {
            return Err("ordered run schema".into());
        }
        let batches = futures_util::stream::iter(reader.map(|b| b.map_err(DataFusionError::from)));
        streams.push(Box::pin(RecordBatchStreamAdapter::new(
            Arc::new(schema.as_arrow().clone()),
            batches,
        )));
    }
    // StreamingMergeBuilder polls each file on demand. The final worker uses
    // the same memory pool as a scan and never collects the complete runs.
    let reservation =
        MemoryConsumer::new("Ordered merge").register(&query.ctx.runtime_env().memory_pool);
    Ok(StreamingMergeBuilder::new()
        .with_streams(streams)
        .with_schema(Arc::new(schema.as_arrow().clone()))
        .with_expressions(ordering)
        .with_metrics(BaselineMetrics::new(&ExecutionPlanMetricsSet::new(), 0))
        .with_batch_size(scan_plan::PAGE_ROWS)
        .with_reservation(reservation)
        .build()?)
}
