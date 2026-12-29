//! One isolated SQL execution over server-selected Parquet groups.
mod compare;
mod exchange;
mod lineage;
mod ordered;
mod partial;
mod planner;
mod projection;
mod ranges;
#[path = "../iceberg/scan_plan.rs"]
mod scan_plan;
mod stream;
mod sum;
mod top_n;

use bytes::Bytes;
use datafusion::{
    arrow::{datatypes::DataType, ipc::writer::StreamWriter},
    common::tree_node::{Transformed, TreeNode, TreeNodeRecursion},
    error::DataFusionError,
    execution::{
        SessionStateBuilder,
        context::SQLOptions,
        disk_manager::{DiskManagerBuilder, DiskManagerMode},
        runtime_env::RuntimeEnvBuilder,
    },
    logical_expr::{Expr, ExprSchemable, JoinType, LogicalPlan, Operator},
    prelude::{SessionConfig, SessionContext},
};
use futures_util::TryStreamExt;
use std::{
    io::{Read, Write},
    process::ExitCode,
    sync::Arc,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
use scan_plan::{DONE, InputKind, Operation, ScanPlan, WorkerFailure};

const BATCH_SIZE: usize = 8192;
type Fetch = Arc<dyn Fn(u8, Option<(i64, i64)>) -> Result<Bytes> + Send + Sync>;
const MAX_RESULT: usize = 4 * 1024 * 1024;

pub(super) fn main() -> ExitCode {
    // Only an exit code crosses the error boundary. Engine diagnostics can
    // contain SQL, values or file names.
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => ExitCode::from(classify(error.as_ref()) as u8),
    }
}

fn classify(error: &(dyn std::error::Error + 'static)) -> WorkerFailure {
    let mut cause = Some(error);
    while let Some(current) = cause {
        if let Some(failure) = current.downcast_ref::<WorkerFailure>() {
            return *failure;
        }
        if let Some(error) = current.downcast_ref::<DataFusionError>() {
            match error.find_root() {
                DataFusionError::ResourcesExhausted(_) => return WorkerFailure::ResourceLimit,
                DataFusionError::Plan(_)
                | DataFusionError::SQL(..)
                | DataFusionError::SchemaError(..)
                | DataFusionError::NotImplemented(_) => return WorkerFailure::UnsupportedSql,
                _ => {}
            }
        }
        if let Some(io) = current.downcast_ref::<std::io::Error>()
            && let Some(failure) = io.get_ref().and_then(|e| e.downcast_ref::<WorkerFailure>())
        {
            return *failure;
        }
        cause = current.source();
    }
    WorkerFailure::ExecutionFailed
}

fn run() -> Result<()> {
    {
        let mut out = std::io::stdout().lock();
        out.write_all(scan_plan::WORKER_HELLO)?;
        out.flush()?;
    }
    let (sql, aliases, kind): (String, Vec<String>, scan_plan::InputKind) =
        serde_json::from_slice(&receive(64 << 10)?)?;

    #[cfg(unix)]
    {
        use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
        let limit = |resource, max: u64| {
            let current = getrlimit(resource);
            let bound = Some(max.min(current.current.unwrap_or(max)));
            setrlimit(
                resource,
                Rlimit {
                    current: bound,
                    maximum: bound,
                },
            )
        };
        limit(Resource::Core, 0)?;
        let cpu = match kind {
            InputKind::FullDataset { .. } => 240,
            InputKind::BackgroundIceberg | InputKind::BackgroundCompare => {
                scan_plan::BACKGROUND_SECONDS - 120
            }
            _ => 15,
        };
        limit(Resource::Cpu, cpu)?;
        #[cfg(target_os = "linux")]
        limit(Resource::As, 1024 * 1024 * 1024)?;
    }
    let kind = match kind {
        InputKind::BackgroundIceberg => InputKind::Iceberg,
        InputKind::BackgroundCompare => InputKind::Compare,
        other => other,
    };
    let output = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(serve(sql, aliases, kind))?;
    let mut out = std::io::stdout().lock();
    out.write_all(&[DONE])?;
    out.write_all(&output)?;
    out.flush()?;
    Ok(())
}

fn receive(limit: usize) -> Result<Bytes> {
    let mut stdin = std::io::stdin().lock();
    let mut len = [0; 4];
    stdin.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > limit {
        return Err("oversized frame".into());
    }
    let mut bytes = vec![0; len];
    stdin.read_exact(&mut bytes)?;
    Ok(bytes.into())
}

async fn serve(sql: String, aliases: Vec<String>, kind: InputKind) -> Result<Vec<u8>> {
    if !(1..=2).contains(&aliases.len()) {
        return Err("invalid input count".into());
    }
    let schemas = aliases
        .iter()
        .map(|_| receive(512 << 10))
        .collect::<Result<Vec<_>>>()?;
    // The isolated worker has one execution thread. A synchronous request
    // cannot interleave with the other side of a join on the same pipe.
    let fetch: Fetch = Arc::new(move |request, bounds| {
        let mut out = std::io::stdout().lock();
        if let Some((min, max)) = bounds {
            out.write_all(&[request | scan_plan::BOUNDS])?;
            out.write_all(&min.to_le_bytes())?;
            out.write_all(&max.to_le_bytes())?;
        } else {
            out.write_all(&[request])?;
        }
        out.flush()?;
        receive(kind.transfer_limit())
    });
    if kind == InputKind::Compare {
        return compare::run(&schemas, &sql, fetch).await;
    }
    let query = prepare(&sql, &aliases, &schemas, fetch, kind).await?;
    send_plans(&query.plans)?;
    let operation: Operation = serde_json::from_slice(&receive(1024)?)?;
    if matches!(operation, Operation::Explain) {
        return explain(query).await;
    }
    if matches!(operation, Operation::Stream) && kind == InputKind::Iceberg {
        return stream::send(query).await;
    }
    if let Operation::MergeSorted { partitions } = operation {
        let stream = ordered::merge(&query, partitions, std::path::Path::new("."))?;
        return stream::send_rows(stream, lineage::metadata(&query.plan)).await;
    }
    if matches!(operation, Operation::Execute) {
        return execute(query).await;
    }
    if matches!(operation, Operation::Partial) {
        return partial::execute(query).await;
    }
    let limit = match operation {
        Operation::Reduce { .. } => scan_plan::MAP_BYTES + 4,
        _ => MAX_RESULT,
    };
    exchange::run(query, &sql, &aliases, operation, || receive(limit)).await
}

fn send_plans(plans: &[ScanPlan]) -> Result<()> {
    let hints = serde_json::to_vec(plans)?;
    let mut out = std::io::stdout().lock();
    out.write_all(&(hints.len() as u32).to_le_bytes())?;
    out.write_all(&hints)?;
    out.flush()?;
    Ok(())
}

fn frame(input: &mut Bytes) -> Result<Bytes> {
    use bytes::Buf;
    if input.len() < 4 {
        return Err("missing frame".into());
    }
    let len = input.get_u32_le() as usize;
    if len > input.len() {
        return Err("truncated frame".into());
    }
    Ok(input.split_to(len))
}

struct Query {
    ctx: SessionContext,
    plan: LogicalPlan,
    partial: Option<LogicalPlan>,
    plans: Vec<ScanPlan>,
    dataset: bool,
}

fn context(kind: InputKind) -> Result<SessionContext> {
    let disk = if matches!(kind, InputKind::FullDataset { .. } | InputKind::Iceberg) {
        DiskManagerBuilder::default()
            .with_mode(DiskManagerMode::Directories(vec![std::env::current_dir()?]))
            .with_max_temp_directory_size(scan_plan::SPILL_BYTES)
    } else {
        DiskManagerBuilder::default().with_mode(DiskManagerMode::Disabled)
    };
    let runtime = RuntimeEnvBuilder::new()
        .with_memory_limit(128 * 1024 * 1024, 1.0)
        .with_disk_manager_builder(disk)
        .build_arc()?;
    // Remove table functions before planning. Resolving one can open a source.
    let state = SessionStateBuilder::new()
        .with_default_features()
        .with_table_functions(Default::default())
        .with_runtime_env(runtime)
        .with_config(
            SessionConfig::new()
                .with_target_partitions(1)
                .with_batch_size(BATCH_SIZE),
        )
        .build();
    Ok(SessionContext::new_with_state(state))
}

async fn prepare(
    sql: &str,
    aliases: &[String],
    schemas: &[Bytes],
    fetch: Fetch,
    kind: InputKind,
) -> Result<Query> {
    let ctx = context(kind)?;
    let dataset = kind != InputKind::Iceberg;
    let bounds = Arc::new(Default::default());
    for (i, (alias, schema)) in aliases.iter().zip(schemas).enumerate() {
        let provider = projection::table(
            schema,
            None,
            i as u8,
            fetch.clone(),
            Arc::clone(&bounds),
            kind,
        )?;
        if ctx
            .register_table(alias.as_str(), Arc::new(provider))?
            .is_some()
        {
            return Err("duplicate input".into());
        }
    }
    let mut plan = logical(&ctx, sql, aliases, dataset).await?;
    let optimized = ctx.state().optimize(&plan)?;
    let mut plans = planner::plans(&plan, &optimized, aliases)?;
    if let [scan] = plans.as_mut_slice() {
        scan.additive = partial::eligible(&plan, false);
        if dataset {
            scan.reductions = partial::reductions(&plan).unwrap_or_default();
        }
    }
    exchange::plan(&plan, &mut plans);
    // Bind only the columns the server will send. A full-schema scan can
    // reuse its validated plan, including widened aggregate inputs.
    let mut rebind = false;
    for (i, ((alias, schema), selection)) in aliases.iter().zip(schemas).zip(&plans).enumerate() {
        let provider = projection::table(
            schema,
            Some(selection),
            i as u8,
            fetch.clone(),
            Arc::clone(&bounds),
            kind,
        )?;
        let previous = ctx
            .deregister_table(alias.as_str())?
            .ok_or("unbound table")?;
        if !selection.join
            && selection.join_key.is_none()
            && previous.schema() == datafusion::catalog::TableProvider::schema(&provider)
        {
            ctx.register_table(alias.as_str(), previous)?;
        } else {
            ctx.register_table(alias.as_str(), Arc::new(provider))?;
            rebind = true;
        }
    }
    if rebind {
        plan = logical(&ctx, sql, aliases, dataset).await?;
    }
    let partial = if !dataset
        && let [scan] = plans.as_mut_slice()
        && !scan.additive
    {
        scan.ordered = top_n::keys(&plan).is_some();
        scan.top_n = top_n::order(&plan).map(|(limit, _)| limit);
        partial::averages(&plan, scan)?
    } else {
        None
    };
    Ok(Query {
        ctx,
        plan,
        partial,
        plans,
        dataset,
    })
}

async fn logical(
    ctx: &SessionContext,
    sql: &str,
    aliases: &[String],
    dataset: bool,
) -> Result<LogicalPlan> {
    let plan = ctx.state().create_logical_plan(sql).await?;
    SQLOptions::new()
        .with_allow_ddl(false)
        .with_allow_dml(false)
        .with_allow_statements(false)
        .verify_plan(&plan)?;
    validate(&plan, aliases, dataset)?;
    Ok(plan)
}

async fn explain(query: Query) -> Result<Vec<u8>> {
    use datafusion::physical_plan::ExecutionPlan;

    // Display strings can include literals and engine paths. Export only
    // operator names and tree structure, without opening an execution stream.
    fn visit(
        node: &dyn ExecutionPlan,
        depth: usize,
        steps: &mut Vec<(usize, String)>,
    ) -> Result<()> {
        if steps.len() >= 256 {
            return Err("plan too large".into());
        }
        steps.push((depth, node.name().to_owned()));
        for child in node.children() {
            visit(child.as_ref(), depth + 1, steps)?;
        }
        Ok(())
    }

    let plan = widen_aggregates(query.plan, query.dataset)?;
    let physical = query.ctx.state().create_physical_plan(&plan).await?;
    let mut steps = Vec::new();
    visit(physical.as_ref(), 0, &mut steps)?;
    Ok(serde_json::to_vec(&steps)?)
}

async fn rows(
    query: Query,
) -> Result<(
    datafusion::physical_plan::SendableRecordBatchStream,
    Option<String>,
)> {
    let Query {
        ctx, plan, dataset, ..
    } = query;
    let lineage = if dataset {
        None
    } else {
        lineage::metadata(&plan)
    };
    let plan = widen_aggregates(plan, dataset)?;
    let stream = ctx
        .execute_logical_plan(plan)
        .await?
        .execute_stream()
        .await?;
    Ok((stream, lineage))
}

async fn execute(query: Query) -> Result<Vec<u8>> {
    let dataset = query.dataset;
    let (stream, lineage) = rows(query).await?;
    if dataset {
        return dataset_rows(stream).await;
    }
    encode(stream, lineage).await
}

async fn encode(
    mut stream: datafusion::physical_plan::SendableRecordBatchStream,
    lineage: Option<String>,
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut schema = stream.schema();
    if let Some(lineage) = lineage {
        Arc::make_mut(&mut schema)
            .metadata
            .insert("crab.lineage".into(), lineage);
    }
    let mut writer = StreamWriter::try_new(ResultBuffer(&mut output), &schema)?;
    let mut rows = 0;
    while let Some(batch) = stream.try_next().await? {
        rows += batch.num_rows();
        if rows > 10_000 {
            return Err(WorkerFailure::ResultLimit.into());
        }
        writer.write(&batch)?;
    }
    writer.finish()?;
    drop(writer);
    Ok(output)
}

struct ResultBuffer<'a>(&'a mut Vec<u8>);

impl Write for ResultBuffer<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_RESULT - self.0.len() {
            return Err(std::io::Error::other(WorkerFailure::ResultLimit));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn dataset_rows(
    mut stream: datafusion::physical_plan::SendableRecordBatchStream,
) -> Result<Vec<u8>> {
    use datafusion::arrow::{
        compute::cast,
        json::writer::{JsonArray, WriterBuilder},
        record_batch::RecordBatch,
    };
    let schema = stream.schema();
    let mut names = std::collections::HashSet::new();
    if schema.fields().len() > 128 || schema.fields().iter().any(|f| !names.insert(f.name())) {
        return Err("ambiguous or oversized projection".into());
    }
    let mut output = vec![0; MAX_RESULT];
    let mut remaining = &mut output[..];
    let mut writer = WriterBuilder::new()
        .with_explicit_nulls(true)
        .build::<_, JsonArray>(&mut remaining);
    let mut rows = 0;
    while let Some(batch) = stream.try_next().await? {
        rows += batch.num_rows();
        if rows > 10_000 {
            return Err("too many rows".into());
        }
        // Preserve integer precision in browser clients, including widened sums.
        let columns = schema
            .fields()
            .iter()
            .zip(batch.columns())
            .map(|(field, array)| {
                let values = match field.data_type() {
                    DataType::Int64 | DataType::UInt64 | DataType::Decimal128(..) => {
                        cast(array, &DataType::Utf8)?
                    }
                    _ => array.clone(),
                };
                Ok((field.name(), values))
            })
            .collect::<Result<Vec<_>>>()?;
        writer.write(&RecordBatch::try_from_iter(columns)?)?;
    }
    writer.finish()?;
    drop(writer);
    let length = MAX_RESULT - remaining.len();
    output.truncate(length);
    Ok(output)
}

fn validate(plan: &LogicalPlan, aliases: &[String], dataset: bool) -> Result<()> {
    let unsupported = || DataFusionError::Plan("unsupported table query".into());
    let mut scans = 0;
    plan.apply(|node| {
        match node {
            LogicalPlan::TableScan(scan)
                if aliases.iter().any(|a| a == scan.table_name.table()) =>
            {
                scans += 1
            }
            LogicalPlan::Projection(_)
            | LogicalPlan::Filter(_)
            | LogicalPlan::Aggregate(_)
            | LogicalPlan::Sort(_)
            | LogicalPlan::Limit(_)
            | LogicalPlan::SubqueryAlias(_) => (),
            LogicalPlan::Join(join) if join.join_type == JoinType::Inner => (),
            _ => return Err(unsupported()),
        }
        node.apply_expressions(|expr| {
            expr.apply(|part| {
                let allowed = match part {
                    Expr::Alias(_)
                    | Expr::Column(_)
                    | Expr::Literal(_, _)
                    | Expr::InList(_)
                    | Expr::Between(_)
                    | Expr::IsNull(_)
                    | Expr::IsNotNull(_)
                    | Expr::Not(_) => true,
                    Expr::Negative(_) | Expr::Case(_) => dataset,
                    Expr::BinaryExpr(expr) => {
                        matches!(
                            expr.op,
                            Operator::Eq
                                | Operator::NotEq
                                | Operator::Lt
                                | Operator::LtEq
                                | Operator::Gt
                                | Operator::GtEq
                                | Operator::And
                                | Operator::Or
                        ) || dataset
                            && matches!(
                                expr.op,
                                Operator::Plus
                                    | Operator::Minus
                                    | Operator::Multiply
                                    | Operator::Divide
                                    | Operator::Modulo
                            )
                    }
                    Expr::AggregateFunction(f) if !dataset && f.func.name() == "avg" => {
                        // Reject before advertising a scan or opening an exchange.
                        let LogicalPlan::Aggregate(group) = node else {
                            return Err(unsupported());
                        };
                        let [arg @ Expr::Column(_)] = f.params.args.as_slice() else {
                            return Err(unsupported());
                        };
                        !f.params.distinct
                            && matches!(
                                arg.get_type(group.input.schema().as_ref())?,
                                DataType::Int32 | DataType::Int64
                            )
                    }
                    Expr::AggregateFunction(f) => {
                        matches!(f.func.name(), "count" | "sum" | "min" | "max" | "avg")
                    }
                    _ => false,
                };
                allowed
                    .then_some(TreeNodeRecursion::Continue)
                    .ok_or_else(unsupported)
            })
        })
    })?;
    if !(1..=2).contains(&scans) {
        return Err(unsupported().into());
    }
    Ok(())
}

// DataFusion accumulates integer SUM with wrapping addition. A join can
// contribute 10^10 values. Leave ten digits for the accumulation.
fn widen_aggregates(plan: LogicalPlan, dataset: bool) -> datafusion::error::Result<LogicalPlan> {
    Ok(plan
        .transform_up(|mut node| {
            if let LogicalPlan::Aggregate(aggregate) = &mut node {
                for expr in &mut aggregate.aggr_expr {
                    let name = expr.schema_name().to_string();
                    let Expr::AggregateFunction(function) = expr else {
                        return Err(DataFusionError::Plan("unsupported aggregate".into()));
                    };
                    if !dataset && function.func.name() == "avg" {
                        // Compute integer totals before rounding to Float64. Each
                        // grouped reducer owns all rows for its key. Never merge
                        // partition averages as if they were additive totals.
                        let [arg @ Expr::Column(_)] = function.params.args.as_slice() else {
                            return Err(DataFusionError::Plan("AVG requires a column".into()));
                        };
                        let kind = arg.get_type(aggregate.input.schema().as_ref())?;
                        function.func = sum::integer(kind, true);
                        *expr = expr.clone().alias(name);
                        continue;
                    }
                    if function.func.name() != "sum" {
                        continue;
                    }
                    let [arg @ Expr::Column(_)] = function.params.args.as_mut_slice() else {
                        return Err(DataFusionError::Plan("SUM requires a column".into()));
                    };
                    let schema = aggregate.input.schema().as_ref();
                    match arg.get_type(schema)? {
                        kind @ (DataType::Int32 | DataType::Int64)
                            if aggregate.group_expr.is_empty() && !function.params.distinct =>
                        {
                            function.func = sum::integer(kind, false);
                            *expr = expr.clone().alias(name);
                        }
                        DataType::Int32 | DataType::Int64 => {
                            *arg = arg.clone().cast_to(&DataType::Decimal128(28, 0), schema)?;
                            *expr = expr.clone().alias(name);
                        }
                        DataType::Decimal128(1..=28, _) | DataType::Float32 | DataType::Float64 => {
                        }
                        _ => return Err(DataFusionError::Plan("unsupported SUM precision".into())),
                    }
                }
            }
            Ok(Transformed::yes(node.recompute_schema()?))
        })?
        .data)
}

#[cfg(test)]
mod tests;
