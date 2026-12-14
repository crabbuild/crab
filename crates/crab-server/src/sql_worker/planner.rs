//! Extract only restrictions DataFusion places directly on a bound scan.
use super::{
    Result,
    scan_plan::{Comparison, Literal, Predicate, ScanPlan},
};
use datafusion::{
    arrow::datatypes::DataType,
    common::{
        ExprSchema, ScalarValue,
        tree_node::{TreeNode, TreeNodeRecursion},
    },
    logical_expr::{Expr, LogicalPlan, Operator, utils::split_conjunction},
};

pub(super) fn plans(
    original: &LogicalPlan,
    optimized: &LogicalPlan,
    aliases: &[String],
) -> Result<Vec<ScanPlan>> {
    let mut plans: Vec<_> = aliases.iter().map(|_| ScanPlan::default()).collect();
    let mut uses = vec![0; aliases.len()];
    let index = |name: &str| aliases.iter().position(|a| a == name);
    // A SQL alias may shadow an input name. In that case retain references
    // on both sides so replanning cannot bind a name to a different table.
    let shadows_input = original.exists(|node| {
        Ok(matches!(node, LogicalPlan::SubqueryAlias(a) if index(a.alias.table()).is_some()))
    })?;
    // Execution resolves the original SQL again. Include columns referenced
    // even by expressions simplified away by the optimizer.
    original.apply(|node| {
        if let LogicalPlan::TableScan(scan) = node
            && let Some(i) = index(scan.table_name.table())
        {
            uses[i] += 1;
        }
        node.apply_expressions(|expr| {
            for column in expr.column_refs() {
                let owner = column.relation.as_ref().and_then(|r| index(r.table()));
                for (i, plan) in plans.iter_mut().enumerate() {
                    if shadows_input || owner.is_none_or(|j| j == i) {
                        plan.columns.insert(column.name.clone());
                    }
                }
            }
            Ok(TreeNodeRecursion::Continue)
        })
    })?;
    let join = uses.iter().sum::<usize>() > 1;
    let limited = original.exists(|node| Ok(matches!(node, LogicalPlan::Limit(_))))?;
    for plan in &mut plans {
        plan.prefetch = !limited;
        plan.join = join;
    }
    optimized.apply(|node| {
        if let LogicalPlan::Join(join) = node
            && !limited
            && !shadows_input
            && uses == [1, 1]
            && let [(Expr::Column(left), Expr::Column(right))] = join.on.as_slice()
            && let (Some(a), Some(b)) = (&left.relation, &right.relation)
            && let (Some(i), Some(j)) = (index(a.table()), index(b.table()))
            && i != j
        {
            // Only direct, same-type keys can be exchanged between inputs.
            // Aggregate or transformed keys do not describe source rows.
            let direct = |node: &LogicalPlan| {
                matches!(node, LogicalPlan::TableScan(_))
                    || matches!(node, LogicalPlan::Filter(f) if matches!(f.input.as_ref(), LogicalPlan::TableScan(_)))
            };
            if direct(&join.left)
                && direct(&join.right)
                && let Ok(l) = join.left.schema().field_from_column(left)
                && let Ok(r) = join.right.schema().field_from_column(right)
                && l.data_type() == r.data_type()
                && matches!(l.data_type(),DataType::Int32 | DataType::Int64 | DataType::Utf8)
            {
                plans[i].join_key = Some(left.name.clone());
                plans[j].join_key = Some(right.name.clone());
            }
        }
        if let LogicalPlan::TableScan(scan) = node
            && let Some(i) = index(scan.table_name.table())
        {
            plans[i].columns.extend(
                scan.projected_schema
                    .fields()
                    .iter()
                    .map(|field| field.name().clone()),
            );
        }
        // A shared alias can be scanned twice with unrelated constraints.
        // Never intersect those restrictions or push a filter through LIMIT.
        if let LogicalPlan::Filter(filter) = node
            && let LogicalPlan::TableScan(scan) = filter.input.as_ref()
            && scan.fetch.is_none()
            && let Some(i) = index(scan.table_name.table())
            && uses[i] == 1
        {
            plans[i].filters.extend(
                split_conjunction(&filter.predicate)
                    .into_iter()
                    .filter_map(predicate),
            );
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    Ok(plans)
}

fn literal(expr: &Expr) -> Option<Literal> {
    let Expr::Literal(value, _) = expr else {
        return None;
    };
    Some(match value {
        ScalarValue::Int32(Some(v)) => Literal::Integer(i64::from(*v)),
        ScalarValue::Int64(Some(v)) => Literal::Integer(*v),
        ScalarValue::Utf8(Some(v))
        | ScalarValue::Utf8View(Some(v))
        | ScalarValue::LargeUtf8(Some(v)) => Literal::String(v.clone()),
        ScalarValue::Boolean(Some(v)) => Literal::Boolean(*v),
        _ => return None,
    })
}

fn predicate(expr: &Expr) -> Option<(String, Predicate)> {
    let binary = match expr {
        // The optimizer reduces boolean equality to a column or its negation.
        Expr::Column(c) => {
            return Some((
                c.name.clone(),
                Predicate::Compare(Comparison::Eq, Literal::Boolean(true)),
            ));
        }
        Expr::Not(e) => {
            let Expr::Column(c) = e.as_ref() else {
                return None;
            };
            return Some((
                c.name.clone(),
                Predicate::Compare(Comparison::Eq, Literal::Boolean(false)),
            ));
        }
        Expr::IsNull(e) | Expr::IsNotNull(e) => {
            let Expr::Column(c) = e.as_ref() else {
                return None;
            };
            return Some((
                c.name.clone(),
                Predicate::IsNull(matches!(expr, Expr::IsNull(_))),
            ));
        }
        Expr::InList(e) if !e.negated => {
            let Expr::Column(c) = e.expr.as_ref() else {
                return None;
            };
            let values = e.list.iter().map(literal).collect::<Option<Vec<_>>>()?;
            return Some((c.name.clone(), Predicate::In(values)));
        }
        Expr::BinaryExpr(binary) if binary.op == Operator::Or => {
            // DataFusion expands small IN lists into equality disjunctions.
            let (name, left) = predicate(&binary.left)?;
            let (other, right) = predicate(&binary.right)?;
            if name != other {
                return None;
            }
            let mut values = Vec::new();
            for arm in [left, right] {
                match arm {
                    Predicate::Compare(Comparison::Eq, v) => values.push(v),
                    Predicate::In(vs) => values.extend(vs),
                    _ => return None,
                }
            }
            return Some((name, Predicate::In(values)));
        }
        Expr::BinaryExpr(binary) => binary,
        _ => return None,
    };
    let (column, op, value) = match (binary.left.as_ref(), binary.right.as_ref()) {
        (Expr::Column(c), v) => (c, binary.op, literal(v)?),
        (v, Expr::Column(c)) => (c, binary.op.swap()?, literal(v)?),
        _ => return None,
    };
    let op = match op {
        Operator::Eq => Comparison::Eq,
        Operator::NotEq => Comparison::Ne,
        Operator::Lt => Comparison::Lt,
        Operator::LtEq => Comparison::Le,
        Operator::Gt => Comparison::Gt,
        Operator::GtEq => Comparison::Ge,
        _ => return None,
    };
    Some((column.name.clone(), Predicate::Compare(op, value)))
}
