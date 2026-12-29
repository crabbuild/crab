//! Merge already sorted Arrow runs without a second sort or a table scan.
use super::{Expr, Query, Result, scan_plan, top_n};
use datafusion::{
    arrow::{compute::SortOptions, ipc::reader::StreamReader},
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
use std::{fs::File, path::Path, sync::Arc};

pub(super) fn merge(
    query: &Query,
    partitions: usize,
    directory: &Path,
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
    let mut streams = Vec::<SendableRecordBatchStream>::with_capacity(partitions);
    for slot in 0..partitions {
        let file = File::open(directory.join(scan_plan::run_name(slot)))?;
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
        .with_expressions(&ordering)
        .with_metrics(BaselineMetrics::new(&ExecutionPlanMetricsSet::new(), 0))
        .with_batch_size(scan_plan::PAGE_ROWS)
        .with_reservation(reservation)
        .build()?)
}
