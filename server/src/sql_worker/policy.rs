//! Read-only SQL planning and dataset result encoding shared by isolated workers.
use super::{Result, sum};
use datafusion::{
    arrow::datatypes::DataType,
    common::tree_node::{Transformed, TreeNode, TreeNodeRecursion},
    error::DataFusionError,
    execution::context::SQLOptions,
    logical_expr::{Expr, ExprSchemable, JoinType, LogicalPlan, Operator},
    prelude::SessionContext,
};
use futures_util::TryStreamExt;

pub(super) const MAX_RESULT: usize = 4 * 1024 * 1024;

pub(super) async fn logical(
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

pub(super) async fn dataset_rows(
    mut stream: datafusion::physical_plan::SendableRecordBatchStream,
    max_rows: usize,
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
        if rows > max_rows {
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
pub(super) fn widen_aggregates(
    plan: LogicalPlan,
    dataset: bool,
) -> datafusion::error::Result<LogicalPlan> {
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
