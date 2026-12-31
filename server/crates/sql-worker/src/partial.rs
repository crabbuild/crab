//! Merge scalar checkpoints. Integer averages carry sums and counts until the final merge.
use super::{DataType, Expr, ExprSchemable, LogicalPlan, Query, Result, ResultBuffer, ScanPlan};
use datafusion::{
    arrow::{
        ipc::{reader::StreamReader, writer::StreamWriter},
        record_batch::RecordBatch,
    },
    common::ScalarValue,
};

fn unalias(expr: &Expr) -> &Expr {
    match expr {
        Expr::Alias(alias) => unalias(&alias.expr),
        other => other,
    }
}

pub(super) fn eligible(plan: &LogicalPlan, join: bool) -> bool {
    // Check the original plan. A HAVING, LIMIT or expression above the
    // aggregate can change meaning when evaluated independently per split.
    let LogicalPlan::Projection(project) = plan else {
        return false;
    };
    let LogicalPlan::Aggregate(agg) = project.input.as_ref() else {
        return false;
    };
    let source = match agg.input.as_ref() {
        LogicalPlan::Filter(filter) => filter.input.as_ref(),
        input => input,
    };
    (if join {
        matches!(source, LogicalPlan::Join(_))
    } else {
        matches!(source, LogicalPlan::TableScan(scan) if scan.fetch.is_none())
    }) && agg.group_expr.is_empty()
        && additive(project, agg)
}

fn additive(
    project: &datafusion::logical_expr::Projection,
    agg: &datafusion::logical_expr::Aggregate,
) -> bool {
    !agg.aggr_expr.is_empty()
        && project.expr.iter().all(|e| matches!(unalias(e), Expr::Column(_)))
        && agg.aggr_expr.iter().all(|expr| {
            let Expr::AggregateFunction(f) = unalias(expr) else { return false };
            !f.params.distinct && match f.func.name() {
                "count" => true,
                "sum" => matches!(f.params.args.as_slice(), [arg @ Expr::Column(_)]
                    if matches!(arg.get_type(agg.input.schema().as_ref()), Ok(DataType::Int32 | DataType::Int64))),
                _ => false,
            }
        })
}

// A grouped mapper must emit the key exactly once. Other projections
// (including hidden keys and expressions over aggregates) shuffle raw rows.
pub(super) fn grouped_key(plan: &LogicalPlan) -> Option<usize> {
    let LogicalPlan::Projection(project) = plan else {
        return None;
    };
    let LogicalPlan::Aggregate(agg) = project.input.as_ref() else {
        return None;
    };
    if agg.group_expr.len() != 1 || !additive(project, agg) {
        return None;
    }
    let mut key = None;
    for (i, e) in project.expr.iter().enumerate() {
        let Expr::Column(c) = unalias(e) else {
            return None;
        };
        if agg.schema.index_of_column(c).ok()? == 0 && key.replace(i).is_some() {
            return None;
        }
    }
    key
}

// A checkpoint contains final column values, so only admit reductions
// whose final values merge exactly, with no dependence on partition order.
pub(super) fn reductions(plan: &LogicalPlan) -> Option<Vec<(String, super::scan_plan::Reduction)>> {
    use super::scan_plan::Reduction;
    let ordered = super::top_n::bounded(plan, 100_000)
        .map(|(limit, keys)| (Some(limit), keys))
        .or_else(|| super::top_n::keys(plan).map(|keys| (None, keys)));
    if let Some((limit, keys)) = ordered {
        let schema = plan.schema();
        if schema.fields().len() > 32
            || schema
                .fields()
                .iter()
                .any(|f| !matches!(f.data_type(), DataType::Int64 | DataType::Utf8))
        {
            return None;
        }
        // Put keys first in sort priority order. Keep every other projected
        // value attached to its candidate, including nulls and duplicate rows.
        let mut fields = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for key in keys {
            let Expr::Column(c) = key.expr else {
                return None;
            };
            let field = schema.field_with_unqualified_name(&c.name).ok()?;
            if !seen.insert(field.name()) {
                return None;
            }
            let integer = field.data_type() == &DataType::Int64;
            fields.push((
                c.name,
                Reduction::Order {
                    limit,
                    integer,
                    asc: key.asc,
                    nulls_first: key.nulls_first,
                },
            ));
        }
        for field in schema.fields() {
            if seen.insert(field.name()) {
                fields.push((field.name().clone(), Reduction::Project));
            }
        }
        return (fields.len() == schema.fields().len()).then_some(fields);
    }
    let LogicalPlan::Projection(project) = plan else {
        return None;
    };
    let LogicalPlan::Aggregate(agg) = project.input.as_ref() else {
        return None;
    };
    let source = match agg.input.as_ref() {
        LogicalPlan::Filter(f) => f.input.as_ref(),
        input => input,
    };
    if !matches!(source,LogicalPlan::TableScan(s) if s.fetch.is_none())
        || agg.group_expr.len() > 1
        || !(1..=32).contains(&project.expr.len())
    {
        return None;
    }
    let mut key_seen = false;
    let fields: Vec<_> = project
        .expr
        .iter()
        .enumerate()
        .map(|(i, expr)| {
            let Expr::Column(c) = unalias(expr) else {
                return None;
            };
            let index = agg.schema.index_of_column(c).ok()?;
            let name = project.schema.field(i).name().clone();
            if index < agg.group_expr.len() {
                if key_seen
                    || !matches!(
                        project.schema.field(i).data_type(),
                        DataType::Int64 | DataType::Utf8
                    )
                {
                    return None;
                }
                key_seen = true;
                return Some((name, Reduction::Group));
            }
            let Expr::AggregateFunction(f) =
                unalias(agg.aggr_expr.get(index - agg.group_expr.len())?)
            else {
                return None;
            };
            if f.params.distinct || f.params.filter.is_some() || !f.params.order_by.is_empty() {
                return None;
            }
            let reduction = match f.func.name() {
                "count" => Reduction::Add,
                name => {
                    let [arg @ Expr::Column(_)] = f.params.args.as_slice() else {
                        return None;
                    };
                    if !matches!(
                        arg.get_type(agg.input.schema().as_ref()),
                        Ok(DataType::Int64)
                    ) {
                        return None;
                    }
                    match name {
                        "sum" => Reduction::Add,
                        "min" => Reduction::Min,
                        "max" => Reduction::Max,
                        _ => return None,
                    }
                }
            };
            Some((name, reduction))
        })
        .collect::<Option<_>>()?;
    // A hidden key would fold distinct groups into the same output.
    (key_seen != agg.group_expr.is_empty() && fields.len() > agg.group_expr.len()).then_some(fields)
}

// Limit the new state layout to projections of independent integer
// aggregates over one scan. HAVING, joins and limits must stay local.
pub(super) fn averages(plan: &LogicalPlan, scan: &mut ScanPlan) -> Result<Option<LogicalPlan>> {
    use datafusion::{functions_aggregate::expr_fn::count, logical_expr::LogicalPlanBuilder};
    let LogicalPlan::Projection(project) = plan else {
        return Ok(None);
    };
    let LogicalPlan::Aggregate(agg) = project.input.as_ref() else {
        return Ok(None);
    };
    let input = match agg.input.as_ref() {
        LogicalPlan::Filter(filter) => filter.input.as_ref(),
        input => input,
    };
    if !agg.group_expr.is_empty()
        || !matches!(input, LogicalPlan::TableScan(t) if t.fetch.is_none())
    {
        return Ok(None);
    }
    if !agg
        .aggr_expr
        .iter()
        .any(|e| matches!(unalias(e), Expr::AggregateFunction(f) if f.func.name() == "avg"))
    {
        return Ok(None);
    }
    let mut states = Vec::new();
    let mut averages = Vec::new();
    for (i, output) in project.expr.iter().enumerate() {
        let Expr::Column(column) = unalias(output) else {
            return Ok(None);
        };
        let index = agg.schema.index_of_column(column)?;
        let expr = unalias(
            agg.aggr_expr
                .get(index)
                .ok_or("invalid aggregate position")?,
        );
        let Expr::AggregateFunction(f) = expr else {
            return Ok(None);
        };
        if f.params.distinct || f.params.filter.is_some() || !f.params.order_by.is_empty() {
            return Ok(None);
        }
        let value = match f.func.name() {
            "count" => expr.clone(),
            "avg" | "sum" => {
                let [arg @ Expr::Column(_)] = f.params.args.as_slice() else {
                    return Ok(None);
                };
                let kind = arg.get_type(agg.input.schema().as_ref())?;
                if !matches!(kind, DataType::Int32 | DataType::Int64) {
                    return Ok(None);
                }
                let sum = super::sum::integer(kind, false).call(vec![arg.clone()]);
                if f.func.name() == "avg" {
                    averages.push(i);
                    states.push(sum.alias(format!("sum_{i}")));
                    count(arg.clone())
                } else {
                    sum
                }
            }
            _ => return Ok(None),
        };
        states.push(value.alias(format!("value_{i}")));
    }
    if averages.is_empty() {
        return Ok(None);
    }
    let partial = LogicalPlanBuilder::from(agg.input.as_ref().clone())
        .aggregate(Vec::<Expr>::new(), states)?
        .build()?;
    scan.averages = averages;
    Ok(Some(partial))
}

pub(super) async fn execute(query: Query) -> Result<Vec<u8>> {
    let plan = query.partial.ok_or("missing average checkpoint plan")?;
    let stream = query
        .ctx
        .execute_logical_plan(plan)
        .await?
        .execute_stream()
        .await?;
    super::encode(stream, None).await
}

pub(super) async fn finalize(query: Query, bytes: &[u8]) -> Result<Vec<u8>> {
    use datafusion::arrow::array::Float64Array;
    use std::sync::Arc;
    let batch = single(bytes)?;
    let [scan] = query.plans.as_slice() else {
        return Err("expected a single scan".into());
    };
    let lineage = super::lineage::metadata(&query.plan);
    let plan = super::widen_aggregates(query.plan, false)?;
    // The original physical schema preserves names, nullability and metadata.
    // Creating the plan does not execute a second input stream.
    let mut schema = query
        .ctx
        .state()
        .create_physical_plan(&plan)
        .await?
        .schema();
    if let Some(lineage) = lineage {
        Arc::make_mut(&mut schema)
            .metadata
            .insert("crab.lineage".into(), lineage);
    }
    let mut states = batch.columns().iter();
    let mut columns = Vec::new();
    for i in 0..schema.fields().len() {
        let value = states.next().ok_or("missing checkpoint value")?;
        if scan.averages.binary_search(&i).is_err() {
            columns.push(value.clone());
            continue;
        }
        let count = states.next().ok_or("missing average count")?;
        let average = match (
            ScalarValue::try_from_array(value, 0)?,
            ScalarValue::try_from_array(count, 0)?,
        ) {
            (ScalarValue::Decimal128(None, 38, 0), ScalarValue::Int64(Some(0))) => None,
            (ScalarValue::Decimal128(Some(sum), 38, 0), ScalarValue::Int64(Some(n))) if n > 0 => {
                Some(sum as f64 / n as f64)
            }
            _ => return Err("invalid average checkpoint".into()),
        };
        columns.push(Arc::new(Float64Array::from(vec![average])));
    }
    if states.next().is_some() {
        return Err("unexpected checkpoint value".into());
    }
    encode(&RecordBatch::try_new(schema, columns)?)
}

fn single(bytes: &[u8]) -> Result<RecordBatch> {
    let mut stream = StreamReader::try_new(bytes, None)?;
    let row = stream.next().ok_or("missing aggregate")??;
    if row.num_rows() != 1 || stream.next().is_some() {
        return Err("expected one aggregate".into());
    }
    Ok(row)
}

pub(super) fn merge(local: &[u8], remote: &[u8]) -> Result<Vec<u8>> {
    let local = single(local)?;
    let remote = single(remote)?;
    let schema = local.schema();
    if schema != remote.schema() {
        return Err("partial schema mismatch".into());
    }
    let mut columns = Vec::new();
    for (a, b) in local.columns().iter().zip(remote.columns()) {
        if !matches!(a.data_type(), DataType::Int64 | DataType::Decimal128(38, 0)) {
            return Err("non-additive type".into());
        }
        let left = ScalarValue::try_from_array(a, 0)?;
        let right = ScalarValue::try_from_array(b, 0)?;
        // SUM over no live non-null values has no contribution.
        let total = if left.is_null() {
            right
        } else if right.is_null() {
            left
        } else {
            left.add_checked(right)?
        };
        columns.push(total.to_array_of_size(1)?);
    }
    let batch = RecordBatch::try_new(schema.clone(), columns)?;
    encode(&batch)
}

fn encode(batch: &RecordBatch) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut writer = StreamWriter::try_new(ResultBuffer(&mut bytes), &batch.schema())?;
    writer.write(batch)?;
    writer.finish()?;
    drop(writer);
    Ok(bytes)
}
