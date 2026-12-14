//! Only additive scalar results can consume a peer's final row.
use super::{DataType, Expr, ExprSchemable, LogicalPlan, MAX_RESULT, Result};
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

pub(super) fn eligible(plan: &LogicalPlan) -> bool {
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
    matches!(source, LogicalPlan::TableScan(scan) if scan.fetch.is_none())
        && agg.group_expr.is_empty()
        && !agg.aggr_expr.is_empty()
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
    let mut bytes = vec![0; MAX_RESULT];
    let mut remaining = &mut bytes[..];
    let mut writer = StreamWriter::try_new(&mut remaining, &schema)?;
    writer.write(&batch)?;
    writer.finish()?;
    drop(writer);
    let written = MAX_RESULT - remaining.len();
    bytes.truncate(written);
    Ok(bytes)
}
