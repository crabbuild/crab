//! An ordered limit needs at most the first N rows from each disjoint scan.
use super::{Bytes, DataType, Expr, LogicalPlan, Query, Result, encode, lineage};
use datafusion::{
    arrow::{ipc::reader::StreamReader, record_batch::RecordBatch},
    common::{Column, ExprSchema},
    logical_expr::{
        SortExpr,
        logical_plan::{FetchType, SkipType},
    },
};
use std::io::Cursor;

pub(super) fn order(plan: &LogicalPlan) -> Option<(usize, Vec<SortExpr>)> {
    bounded(plan, 1000)
}

pub(super) fn bounded(plan: &LogicalPlan, max: usize) -> Option<(usize, Vec<SortExpr>)> {
    let LogicalPlan::Limit(limit) = plan else {
        return None;
    };
    let FetchType::Literal(Some(n)) = limit.get_fetch_type().ok()? else {
        return None;
    };
    if !(1..=max).contains(&n) {
        return None;
    }
    let SkipType::Literal(0) = limit.get_skip_type().ok()? else {
        return None;
    };
    Some((n, keys(&limit.input)?))
}

pub(super) fn keys(plan: &LogicalPlan) -> Option<Vec<SortExpr>> {
    let LogicalPlan::Sort(sort) = plan else {
        return None;
    };
    let LogicalPlan::Projection(project) = sort.input.as_ref() else {
        return None;
    };
    let input = match project.input.as_ref() {
        LogicalPlan::Filter(filter) => filter.input.as_ref(),
        other => other,
    };
    if !matches!(input, LogicalPlan::TableScan(_)) || sort.expr.is_empty() {
        return None;
    }
    // Only projected columns survive IPC. Resolve qualifiers before stripping
    // them and never rerun SQL filters or projections on the candidates.
    let mut keys = Vec::new();
    for key in &sort.expr {
        let Expr::Column(column) = &key.expr else {
            return None;
        };
        let field = plan.schema().field_from_column(column).ok()?;
        if !matches!(
            field.data_type(),
            DataType::Int32 | DataType::Int64 | DataType::Utf8
        ) {
            return None;
        }
        keys.push(
            Expr::Column(Column::new_unqualified(field.name())).sort(key.asc, key.nulls_first),
        );
    }
    Some(keys)
}

pub(super) async fn merge(
    query: Query,
    parts: usize,
    mut next: impl FnMut() -> Result<Bytes>,
) -> Result<Vec<u8>> {
    let (limit, order) = order(&query.plan).ok_or("invalid ordered merge")?;
    let mut batches = Vec::new();
    let mut schema = None;
    for _ in 0..parts {
        let bytes = next()?;
        let mut cursor = Cursor::new(bytes.as_ref());
        let reader = StreamReader::try_new(&mut cursor, None)?;
        if reader.schema().fields() != query.plan.schema().as_arrow().fields()
            || schema.get_or_insert_with(|| reader.schema()) != &reader.schema()
        {
            return Err("ordered partition schema".into());
        }
        let mut remaining = limit;
        for batch in reader {
            let batch = batch?;
            remaining = remaining
                .checked_sub(batch.num_rows())
                .ok_or("too many candidates")?;
            if batch.num_rows() > 0 {
                batches.push(batch);
            }
        }
        if cursor.position() != bytes.len() as u64 {
            return Err("trailing candidate data".into());
        }
    }
    if batches.is_empty() {
        batches.push(RecordBatch::new_empty(schema.ok_or("no partitions")?));
    }
    let stream = query
        .ctx
        .read_batches(batches)?
        .sort(order)?
        .limit(0, Some(limit))?
        .execute_stream()
        .await?;
    encode(stream, lineage::metadata(&query.plan)).await
}
