//! One isolated SQL execution over verified, in-memory Crab table frames.
mod projection;
mod ranges;
#[path = "../../iceberg/scan_plan.rs"]
mod scan_plan;

use scan_plan::{Comparison, ScanPlan};

use bytes::Bytes;
use datafusion::{
    arrow::{datatypes::DataType, ipc::writer::StreamWriter},
    common::tree_node::{Transformed, TreeNode, TreeNodeRecursion},
    datasource::MemTable,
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

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_INPUT: u64 = 68 * 1024 * 1024;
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
    let mut input = Vec::new();
    std::io::stdin()
        .take(MAX_INPUT + 1)
        .read_to_end(&mut input)?;
    if input.len() as u64 > MAX_INPUT {
        return Err("input too large".into());
    }
    let output = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(execute(
            input.into(),
            std::env::args().nth(1).as_deref() == Some("--plan"),
        ))?;
    std::io::stdout().lock().write_all(&output)?;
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

async fn execute(mut input: Bytes, planning: bool) -> Result<Vec<u8>> {
    let (sql, aliases): (String, Vec<String>) = serde_json::from_slice(&frame(&mut input)?)?;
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
                .with_batch_size(1024),
        )
        .build();
    let ctx = SessionContext::new_with_state(state);
    for alias in &aliases {
        let (schema, batches) = projection::decode(frame(&mut input)?)?;
        let provider = MemTable::try_new(schema, vec![batches])?;
        if ctx
            .register_table(alias.as_str(), Arc::new(provider))?
            .is_some()
        {
            return Err("duplicate input".into());
        }
    }
    if !input.is_empty() {
        return Err("unexpected bytes".into());
    }
    let plan = ctx.state().create_logical_plan(&sql).await?;
    SQLOptions::new()
        .with_allow_ddl(false)
        .with_allow_dml(false)
        .with_allow_statements(false)
        .verify_plan(&plan)?;
    validate(&plan, &aliases)?;
    if planning {
        return Ok(serde_json::to_vec(&scan_plan(&plan)?)?);
    }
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

// Work from the resolved, unoptimized statement. A self-join, subquery or
// alias may bind the same field more than once under different predicates.
fn scan_plan(plan: &LogicalPlan) -> Result<ScanPlan> {
    let mut columns = std::collections::BTreeSet::new();
    let mut filters = Vec::new();
    let mut simple = true;
    plan.apply(|node| {
        match node {
            LogicalPlan::Join(_) | LogicalPlan::SubqueryAlias(_) => simple = false,
            LogicalPlan::Filter(filter)
                if matches!(filter.input.as_ref(), LogicalPlan::TableScan(_)) =>
            {
                predicates(&filter.predicate, &mut filters);
            }
            _ => (),
        }
        node.apply_expressions(|expr| {
            columns.extend(expr.column_refs().into_iter().map(|col| col.name.clone()));
            Ok(TreeNodeRecursion::Continue)
        })
    })?;
    if !simple {
        return Ok(ScanPlan::default());
    }
    Ok(ScanPlan {
        columns: Some(columns),
        filters,
    })
}

fn predicates(expr: &Expr, out: &mut Vec<(String, Comparison, i64)>) {
    use datafusion::common::ScalarValue;
    let Expr::BinaryExpr(expr) = expr else { return };
    if expr.op == Operator::And {
        predicates(&expr.left, out);
        predicates(&expr.right, out);
        return;
    }
    let (column, op, value) = match (expr.left.as_ref(), expr.right.as_ref()) {
        (Expr::Column(c), Expr::Literal(v, _)) => (c, Some(expr.op), v),
        (Expr::Literal(v, _), Expr::Column(c)) => (c, expr.op.swap(), v),
        _ => return,
    };
    let op = match op {
        Some(Operator::Eq) => Comparison::Eq,
        Some(Operator::NotEq) => Comparison::Ne,
        Some(Operator::Lt) => Comparison::Lt,
        Some(Operator::LtEq) => Comparison::Le,
        Some(Operator::Gt) => Comparison::Gt,
        Some(Operator::GtEq) => Comparison::Ge,
        _ => return,
    };
    if let ScalarValue::Int64(Some(value)) = value {
        out.push((column.name.clone(), op, *value));
    }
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
