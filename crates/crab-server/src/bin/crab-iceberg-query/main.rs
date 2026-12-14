//! One isolated SQL execution over server-selected Parquet groups.
mod partial;
mod planner;
mod projection;
mod ranges;
#[path = "../../iceberg/scan_plan.rs"]
mod scan_plan;
mod sum;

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
use scan_plan::{DONE, MAX_TRANSFER, ScanPlan};

const BATCH_SIZE: usize = 8192;
type Fetch = Arc<dyn Fn(u8, Option<(i64, i64)>) -> Result<Bytes> + Send + Sync>;
const MAX_RESULT: usize = 4 * 1024 * 1024;

fn main() -> ExitCode {
    // Only an exit code crosses the error boundary. Engine diagnostics can
    // contain SQL, values or file names.
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(2),
    }
}

fn run() -> Result<()> {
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
        limit(Resource::Cpu, 15)?;
        #[cfg(target_os = "linux")]
        limit(Resource::As, 1024 * 1024 * 1024)?;
    }
    let output = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(serve())?;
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

async fn serve() -> Result<Vec<u8>> {
    let (sql, aliases): (String, Vec<String>) = serde_json::from_slice(&receive(64 << 10)?)?;
    if !(1..=2).contains(&aliases.len()) {
        return Err("invalid input count".into());
    }
    let schemas = aliases
        .iter()
        .map(|_| receive(512 << 10))
        .collect::<Result<Vec<_>>>()?;
    // The isolated worker has one execution thread. A synchronous request
    // cannot interleave with the other side of a join on the same pipe.
    let partial = Arc::new(std::sync::OnceLock::new());
    let incoming = partial.clone();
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
        let bytes = receive(MAX_TRANSFER)?;
        if bytes.starts_with(&scan_plan::PARTIAL) {
            incoming
                .set(bytes.slice(8..))
                .map_err(|_| "duplicate partial")?;
            return Ok(Bytes::new());
        }
        Ok(bytes)
    });
    let query = prepare(&sql, &aliases, &schemas, fetch).await?;
    let hints = serde_json::to_vec(&query.plans)?;
    {
        let mut out = std::io::stdout().lock();
        out.write_all(&(hints.len() as u32).to_le_bytes())?;
        out.write_all(&hints)?;
        out.flush()?;
    }
    let additive = matches!(query.plans.as_slice(), [plan] if plan.additive);
    let output = execute(query).await?;
    match partial.get() {
        Some(bytes) if additive => partial::merge(&output, bytes),
        Some(_) => Err("unexpected partial".into()),
        None => Ok(output),
    }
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
    plans: Vec<ScanPlan>,
}

async fn prepare(sql: &str, aliases: &[String], schemas: &[Bytes], fetch: Fetch) -> Result<Query> {
    let runtime = RuntimeEnvBuilder::new()
        .with_memory_limit(128 * 1024 * 1024, 1.0)
        .with_disk_manager_builder(
            DiskManagerBuilder::default().with_mode(DiskManagerMode::Disabled),
        )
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
    let ctx = SessionContext::new_with_state(state);
    let bounds = Arc::new(Default::default());
    for (i, (alias, schema)) in aliases.iter().zip(schemas).enumerate() {
        let provider =
            projection::table(schema, None, i as u8, fetch.clone(), Arc::clone(&bounds))?;
        if ctx
            .register_table(alias.as_str(), Arc::new(provider))?
            .is_some()
        {
            return Err("duplicate input".into());
        }
    }
    let mut plan = logical(&ctx, sql, aliases).await?;
    let optimized = ctx.state().optimize(&plan)?;
    let mut plans = planner::plans(&plan, &optimized, aliases)?;
    if let [scan] = plans.as_mut_slice() {
        scan.additive = partial::eligible(&plan);
    }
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
        )?;
        let previous = ctx
            .deregister_table(alias.as_str())?
            .ok_or("unbound table")?;
        if selection.join_key.is_none()
            && previous.schema() == datafusion::catalog::TableProvider::schema(&provider)
        {
            ctx.register_table(alias.as_str(), previous)?;
        } else {
            ctx.register_table(alias.as_str(), Arc::new(provider))?;
            rebind = true;
        }
    }
    if rebind {
        plan = logical(&ctx, sql, aliases).await?;
    }
    Ok(Query { ctx, plan, plans })
}

async fn logical(ctx: &SessionContext, sql: &str, aliases: &[String]) -> Result<LogicalPlan> {
    let plan = ctx.state().create_logical_plan(sql).await?;
    SQLOptions::new()
        .with_allow_ddl(false)
        .with_allow_dml(false)
        .with_allow_statements(false)
        .verify_plan(&plan)?;
    validate(&plan, aliases)?;
    Ok(plan)
}

async fn execute(query: Query) -> Result<Vec<u8>> {
    let Query { ctx, plan, .. } = query;
    let plan = widen_sums(plan)?;
    let mut stream = ctx
        .execute_logical_plan(plan)
        .await?
        .execute_stream()
        .await?;
    let mut output = vec![0; MAX_RESULT];
    let mut remaining = &mut output[..];
    let mut writer = StreamWriter::try_new(&mut remaining, stream.schema().as_ref())?;
    let mut rows = 0;
    while let Some(batch) = stream.try_next().await? {
        rows += batch.num_rows();
        if rows > 10_000 {
            return Err("too many rows".into());
        }
        writer.write(&batch)?;
    }
    writer.finish()?;
    drop(writer);
    let length = MAX_RESULT - remaining.len();
    output.truncate(length);
    Ok(output)
}

fn validate(plan: &LogicalPlan, aliases: &[String]) -> Result<()> {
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
                    Expr::BinaryExpr(expr) => matches!(
                        expr.op,
                        Operator::Eq
                            | Operator::NotEq
                            | Operator::Lt
                            | Operator::LtEq
                            | Operator::Gt
                            | Operator::GtEq
                            | Operator::And
                            | Operator::Or
                    ),
                    Expr::AggregateFunction(f) => {
                        matches!(f.func.name(), "count" | "sum" | "min" | "max")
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

// DataFusion accumulates integer SUM with wrapping addition. Two 100k-row
// scans can contribute 10^10 values. Leave ten digits for the accumulation.
fn widen_sums(plan: LogicalPlan) -> datafusion::error::Result<LogicalPlan> {
    Ok(plan
        .transform_up(|mut node| {
            if let LogicalPlan::Aggregate(aggregate) = &mut node {
                for expr in &mut aggregate.aggr_expr {
                    let name = expr.schema_name().to_string();
                    let Expr::AggregateFunction(function) = expr else {
                        return Err(DataFusionError::Plan("unsupported aggregate".into()));
                    };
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
                            function.func = sum::integer(kind);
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
