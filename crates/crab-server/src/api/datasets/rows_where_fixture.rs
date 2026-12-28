//! One Split and the `Where` selections both index paths must answer like
//! the typed in-memory model here.

use std::{cmp::Ordering, sync::Arc};

use arrow_array::{ArrayRef, BooleanArray, Int64Array, RecordBatch, StringArray};
use bytes::Bytes;
use parquet::arrow::ArrowWriter;
use serde_json::{Value, json};

use super::{Condition, Operator, Selection, Sort};

struct Model {
    n: Option<i64>,
    s: Option<&'static str>,
    b: Option<bool>,
}

const ROWS: [Model; 7] = [
    Model {
        n: Some(5),
        s: Some("apple"),
        b: Some(true),
    },
    Model {
        n: None,
        s: Some("Banana"),
        b: Some(false),
    },
    Model {
        n: Some(-3),
        s: None,
        b: None,
    },
    Model {
        n: Some(i64::MAX),
        s: Some("cherry_pie"),
        b: Some(true),
    },
    Model {
        n: Some(i64::MAX - 1),
        s: Some("APPLE%"),
        b: Some(false),
    },
    Model {
        n: Some(5),
        s: Some("banana"),
        b: None,
    },
    Model {
        n: Some(0),
        s: Some("a*b[c]?"),
        b: Some(true),
    },
];

pub(in crate::api::datasets) fn batch() -> RecordBatch {
    let column = |array: ArrayRef| array;
    RecordBatch::try_from_iter([
        (
            "n",
            column(Arc::new(Int64Array::from_iter(ROWS.iter().map(|r| r.n)))),
        ),
        (
            "s",
            column(Arc::new(StringArray::from_iter(ROWS.iter().map(|r| r.s)))),
        ),
        (
            "b",
            column(Arc::new(BooleanArray::from_iter(ROWS.iter().map(|r| r.b)))),
        ),
    ])
    .unwrap()
}

pub(in crate::api::datasets) fn parquet(batch: &RecordBatch) -> Bytes {
    let mut writer = ArrowWriter::try_new(Vec::new(), batch.schema(), None).unwrap();
    writer.write(batch).unwrap();
    Bytes::from(writer.into_inner().unwrap())
}

pub(in crate::api::datasets) struct Case {
    pub(in crate::api::datasets) name: &'static str,
    pub(in crate::api::datasets) selection: Selection,
    pub(in crate::api::datasets) skip: u64,
    pub(in crate::api::datasets) length: usize,
    /// Row positions of the window and the match count.
    pub(in crate::api::datasets) expected: (Vec<u64>, u64),
}

fn compare(column: &str, op: Operator, value: Value) -> Condition {
    Condition::Compare {
        column: column.into(),
        op,
        value,
    }
}

fn not(inner: Condition) -> Condition {
    Condition::Not(Box::new(inner))
}

fn and(a: Condition, b: Condition) -> Condition {
    Condition::And(Box::new(a), Box::new(b))
}

fn or(a: Condition, b: Condition) -> Condition {
    Condition::Or(Box::new(a), Box::new(b))
}

fn like(pattern: &str, case_insensitive: bool) -> Condition {
    Condition::Like {
        column: "s".into(),
        pattern: pattern.into(),
        case_insensitive,
    }
}

fn sort(column: &str, descending: bool, nulls_first: bool) -> Sort {
    Sort {
        column: column.into(),
        descending,
        nulls_first,
    }
}

type Test = fn(&Model) -> Option<bool>;
type Rank = fn(&Model, &Model) -> Ordering;

/// SQL ordering of optional values with NULLs last or first.
fn nulls<T: Ord>(a: Option<T>, b: Option<T>, first: bool, descending: bool) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) if first => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) if first => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) if descending => b.cmp(&a),
        (Some(a), Some(b)) => a.cmp(&b),
    }
}

/// Computes a case's expected window from the model. Ties order by row
/// position.
fn case(
    name: &'static str,
    condition: Option<Condition>,
    test: Test,
    (order, rank): (Vec<Sort>, Rank),
    (skip, length): (u64, usize),
) -> Case {
    let mut matched: Vec<usize> = (0..ROWS.len())
        .filter(|&i| test(&ROWS[i]) == Some(true))
        .collect();
    matched.sort_by(|&a, &b| rank(&ROWS[a], &ROWS[b]).then(a.cmp(&b)));
    let total = matched.len() as u64;
    let window = matched
        .into_iter()
        .skip(skip as usize)
        .take(length)
        .map(|i| i as u64)
        .collect();
    Case {
        name,
        selection: Selection::Where { condition, order },
        skip,
        length,
        expected: (window, total),
    }
}

fn unordered() -> (Vec<Sort>, Rank) {
    (Vec::new(), |_, _| Ordering::Equal)
}

const ALL: (u64, usize) = (0, 100);

/// Every operator, its negation where SQL defines one, and multi-column order.
pub(in crate::api::datasets) fn cases() -> Vec<Case> {
    let near = i64::MAX - 1;
    let n_in = |values| Condition::In {
        column: "n".into(),
        values,
    };
    vec![
        case(
            "eq",
            Some(compare("n", Operator::Eq, json!(5))),
            |r| r.n.map(|n| n == 5),
            unordered(),
            ALL,
        ),
        case(
            "ne",
            Some(compare("n", Operator::Ne, json!(5))),
            |r| r.n.map(|n| n != 5),
            unordered(),
            ALL,
        ),
        case(
            "exact 64-bit gt",
            Some(compare("n", Operator::Gt, json!(near))),
            |r| r.n.map(|n| n > i64::MAX - 1),
            unordered(),
            ALL,
        ),
        case(
            "exact 64-bit eq",
            Some(compare("n", Operator::Eq, json!(near))),
            |r| r.n.map(|n| n == i64::MAX - 1),
            unordered(),
            ALL,
        ),
        case(
            "not lt",
            Some(not(compare("n", Operator::Lt, json!(0)))),
            |r| r.n.map(|n| n >= 0),
            unordered(),
            ALL,
        ),
        case(
            "is null",
            Some(Condition::IsNull("s".into())),
            |r| Some(r.s.is_none()),
            unordered(),
            ALL,
        ),
        case(
            "is not null",
            Some(not(Condition::IsNull("s".into()))),
            |r| Some(r.s.is_some()),
            unordered(),
            ALL,
        ),
        case(
            "in",
            Some(n_in(vec![json!(5), json!(-3)])),
            |r| r.n.map(|n| n == 5 || n == -3),
            unordered(),
            ALL,
        ),
        case(
            "not in",
            Some(not(n_in(vec![json!(5)]))),
            |r| r.n.map(|n| n != 5),
            unordered(),
            ALL,
        ),
        case(
            "like",
            Some(like("a%", false)),
            |r| r.s.map(|s| s.starts_with('a')),
            unordered(),
            ALL,
        ),
        case(
            "ilike",
            Some(like("A%", true)),
            |r| r.s.map(|s| s.to_lowercase().starts_with('a')),
            unordered(),
            ALL,
        ),
        case(
            "like underscore",
            Some(like("cherry_pi_", false)),
            |r| r.s.map(|s| s == "cherry_pie"),
            unordered(),
            ALL,
        ),
        case(
            "like glob metacharacters",
            Some(like("a*b[c]_", false)),
            |r| r.s.map(|s| s == "a*b[c]?"),
            unordered(),
            ALL,
        ),
        case(
            "not ilike",
            Some(not(like("%an%", true))),
            |r| r.s.map(|s| !s.to_lowercase().contains("an")),
            unordered(),
            ALL,
        ),
        case(
            "or with is null",
            Some(or(
                compare("b", Operator::Eq, json!(true)),
                Condition::IsNull("n".into()),
            )),
            |r| Some(r.b == Some(true) || r.n.is_none()),
            unordered(),
            ALL,
        ),
        case(
            "and with unknown",
            Some(and(
                compare("b", Operator::Eq, json!(false)),
                like("%AN%", true),
            )),
            |r| match (
                r.b.map(|b| !b),
                r.s.map(|s| s.to_lowercase().contains("an")),
            ) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            },
            unordered(),
            ALL,
        ),
        case(
            "not or with unknown",
            Some(not(or(
                compare("b", Operator::Eq, json!(true)),
                compare("n", Operator::Eq, json!(5)),
            ))),
            |r| match (r.b, r.n.map(|n| n == 5)) {
                (Some(true), _) | (_, Some(true)) => Some(false),
                (Some(false), Some(false)) => Some(true),
                _ => None,
            },
            unordered(),
            ALL,
        ),
        case(
            "unsorted window",
            Some(not(Condition::IsNull("s".into()))),
            |r| Some(r.s.is_some()),
            unordered(),
            (2, 2),
        ),
        case(
            "order nulls last",
            None,
            |_| Some(true),
            (vec![sort("n", false, false)], |a, b| {
                nulls(a.n, b.n, false, false)
            }),
            ALL,
        ),
        case(
            "order desc nulls first then asc",
            None,
            |_| Some(true),
            (
                vec![sort("b", true, true), sort("n", false, false)],
                |a, b| nulls(a.b, b.b, true, true).then(nulls(a.n, b.n, false, false)),
            ),
            ALL,
        ),
        case(
            "filtered sorted window",
            Some(not(Condition::IsNull("n".into()))),
            |r| Some(r.n.is_some()),
            (vec![sort("s", false, false)], |a, b| {
                nulls(a.s, b.s, false, false)
            }),
            (1, 3),
        ),
    ]
}
