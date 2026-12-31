//! Resolve output positions before the optimizer rewrites aliases and sums.
use datafusion::logical_expr::{Expr, LogicalPlan};
use std::collections::BTreeSet;

type Sources<'a> = BTreeSet<(&'a str, &'a str)>;

#[derive(Default, serde::Serialize)]
struct Lineage<'a> {
    outputs: Vec<Sources<'a>>,
    controls: Sources<'a>,
}

pub(super) fn metadata(plan: &LogicalPlan) -> Option<String> {
    let lineage = trace(plan)?;
    // Never crowd a bounded result with a very wide dependency graph.
    serde_json::to_string(&lineage)
        .ok()
        .filter(|s| s.len() <= 32 << 10)
}

fn trace(plan: &LogicalPlan) -> Option<Lineage<'_>> {
    let result = match plan {
        LogicalPlan::TableScan(scan) => Lineage {
            outputs: plan
                .schema()
                .fields()
                .iter()
                .map(|f| BTreeSet::from([(scan.table_name.table(), f.name().as_str())]))
                .collect(),
            controls: BTreeSet::new(),
        },
        LogicalPlan::Join(join) => {
            let mut left = trace(&join.left)?;
            let right = trace(&join.right)?;
            left.outputs.extend(right.outputs);
            left.controls.extend(right.controls);
            for expr in join.on.iter().flat_map(|(a, b)| [a, b]).chain(&join.filter) {
                left.controls.extend(resolve(plan, &left.outputs, expr)?);
            }
            left
        }
        LogicalPlan::Filter(filter) => {
            let mut inputs = trace(&filter.input)?;
            inputs
                .controls
                .extend(resolve(&filter.input, &inputs.outputs, &filter.predicate)?);
            inputs
        }
        LogicalPlan::Aggregate(agg) => {
            let mut inputs = trace(&agg.input)?;
            for expr in &agg.group_expr {
                inputs
                    .controls
                    .extend(resolve(&agg.input, &inputs.outputs, expr)?);
            }
            inputs.outputs = agg
                .group_expr
                .iter()
                .chain(&agg.aggr_expr)
                .map(|e| resolve(&agg.input, &inputs.outputs, e))
                .collect::<Option<_>>()?;
            inputs
        }
        LogicalPlan::Projection(projection) => {
            let mut inputs = trace(&projection.input)?;
            inputs.outputs = projection
                .expr
                .iter()
                .map(|e| resolve(&projection.input, &inputs.outputs, e))
                .collect::<Option<_>>()?;
            inputs
        }
        LogicalPlan::SubqueryAlias(a) => trace(&a.input)?,
        LogicalPlan::Limit(l) => trace(&l.input)?,
        LogicalPlan::Sort(s) => {
            let mut inputs = trace(&s.input)?;
            for sort in &s.expr {
                inputs
                    .controls
                    .extend(resolve(&s.input, &inputs.outputs, &sort.expr)?);
            }
            inputs
        }
        _ => return None,
    };
    (result.outputs.len() == plan.schema().fields().len()).then_some(result)
}

fn resolve<'a>(input: &LogicalPlan, sources: &[Sources<'a>], expr: &Expr) -> Option<Sources<'a>> {
    let mut values = Sources::new();
    for column in expr.column_refs() {
        let index = input.schema().index_of_column(column).ok()?;
        values.extend(sources.get(index)?.iter().copied());
    }
    Some(values)
}
