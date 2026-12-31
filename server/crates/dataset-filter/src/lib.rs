//! Typed predicates shared by the viewer, scalar index and columnar scans.
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod parse;
pub use parse::parse;

/// A validated Viewer filter. A missing cell is SQL NULL.
pub struct Filter {
    pub predicate: Option<Condition>,
    pub order: Vec<Sort>,
}

pub fn scalar(value: &Value) -> Option<(i64, Vec<u8>)> {
    Some(match value {
        Value::Null => (0, Vec::new()),
        Value::Bool(value) => (1, vec![u8::from(*value)]),
        Value::Number(value) => {
            let integral = value
                .as_i64()
                .map(i128::from)
                .or_else(|| value.as_u64().map(i128::from));
            let floating = value.as_f64()?;
            // Integers that round to the same double still have distinct keys.
            // The residual is bounded by one ulp over the JSON integer domain.
            let residual = integral.map_or(0, |number| number - floating as i128);
            let residual = i64::try_from(residual).ok()?;
            let mut key = ordered_float(floating).to_be_bytes().to_vec();
            key.extend(((residual as u64) ^ (1 << 63)).to_be_bytes());
            (2, key)
        }
        Value::String(value) => (3, value.as_bytes().to_vec()),
        Value::Array(_) | Value::Object(_) => return None,
    })
}

pub fn ordered_float(value: f64) -> u64 {
    let sign = 1 << 63;
    let bits = if value == 0.0 { 0 } else { value.to_bits() };
    if bits & sign == 0 { bits ^ sign } else { !bits }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operator {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Operator {
    pub fn matches(self, left: &Value, right: &Value) -> bool {
        let (Some((kind, key)), Some((target, needle))) = (scalar(left), scalar(right)) else {
            return false;
        };
        kind == target && self.holds(&key, &needle)
    }

    /// Compares two `scalar` keys of the same kind.
    pub fn holds(self, key: &[u8], needle: &[u8]) -> bool {
        match self {
            Self::Eq => key == needle,
            Self::Ne => key != needle,
            Self::Lt => key < needle,
            Self::Le => key <= needle,
            Self::Gt => key > needle,
            Self::Ge => key >= needle,
        }
    }

    /// The operator that holds exactly when this one does not.
    pub fn negated(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Lt => Self::Ge,
            Self::Le => Self::Gt,
            Self::Gt => Self::Le,
            Self::Ge => Self::Lt,
        }
    }

    pub fn intersects(self, lo: i64, hi: i64, n: i64) -> bool {
        match self {
            Self::Eq => lo <= n && n <= hi,
            Self::Ne => lo != n || hi != n,
            Self::Lt => lo < n,
            Self::Le => lo <= n,
            Self::Ge => hi >= n,
            Self::Gt => hi > n,
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Sort {
    pub column: String,
    pub descending: bool,
    /// Null values sort before all others. For `Filter`, rows without the
    /// column sort last.
    pub nulls_first: bool,
}

/// A predicate tree with SQL three-valued logic. Comparisons with NULL or
/// with a value of another kind are unknown, so `NOT` does not select them.
#[derive(Debug, PartialEq)]
pub enum Condition {
    And(Box<Self>, Box<Self>),
    Or(Box<Self>, Box<Self>),
    Not(Box<Self>),
    IsNull(String),
    Compare {
        column: String,
        op: Operator,
        value: Value,
    },
    /// Non-null scalars of one kind.
    In {
        column: String,
        values: Vec<Value>,
    },
    /// `%` matches any sequence and `_` one character. There is no escape.
    Like {
        column: String,
        pattern: String,
        case_insensitive: bool,
    },
}

/// The `scalar` key of a non-null scalar cell, or `None` for SQL NULL.
pub fn cell(row: &Value, column: &str) -> Option<(i64, Vec<u8>)> {
    row.get(column)
        .and_then(scalar)
        .filter(|(kind, _)| *kind != 0)
}

impl Condition {
    /// The result for one row: `None` is SQL unknown.
    pub fn eval(&self, row: &Value) -> Option<bool> {
        match self {
            Self::And(a, b) => match (a.eval(row), b.eval(row)) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            },
            Self::Or(a, b) => match (a.eval(row), b.eval(row)) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            },
            Self::Not(inner) => inner.eval(row).map(|v| !v),
            Self::IsNull(column) => Some(cell(row, column).is_none()),
            Self::Compare { column, op, value } => {
                let (kind, key) = cell(row, column)?;
                let (target, needle) = scalar(value)?;
                (kind == target).then(|| op.holds(&key, &needle))
            }
            Self::In { column, values } => {
                let (kind, key) = cell(row, column)?;
                let (target, _) = scalar(values.first()?)?;
                (kind == target).then(|| {
                    values
                        .iter()
                        .any(|v| scalar(v).is_some_and(|(_, needle)| needle == key))
                })
            }
            Self::Like {
                column,
                pattern,
                case_insensitive,
            } => match row.get(column) {
                Some(Value::String(text)) => Some(like(text, pattern, *case_insensitive)),
                _ => None,
            },
        }
    }

    /// Every column the condition reads.
    pub fn columns<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Self::And(a, b) | Self::Or(a, b) => {
                a.columns(out);
                b.columns(out);
            }
            Self::Not(inner) => inner.columns(out),
            Self::IsNull(column)
            | Self::Compare { column, .. }
            | Self::In { column, .. }
            | Self::Like { column, .. } => out.push(column),
        }
    }
}

/// The characters a pattern character matches: itself and, when
/// case-insensitive, its single-character lower and upper case forms.
pub fn variants(ch: char, case_insensitive: bool) -> Vec<char> {
    fn single(mut forms: impl Iterator<Item = char>) -> Option<char> {
        match (forms.next(), forms.next()) {
            (Some(form), None) => Some(form),
            _ => None,
        }
    }
    let mut out = vec![ch];
    if case_insensitive {
        for form in [single(ch.to_lowercase()), single(ch.to_uppercase())]
            .into_iter()
            .flatten()
        {
            if !out.contains(&form) {
                out.push(form);
            }
        }
    }
    out
}

/// SQL `LIKE` over characters, with greedy `%` and backtracking.
fn like(text: &str, pattern: &str, case_insensitive: bool) -> bool {
    let text: Vec<char> = text.chars().collect();
    let pattern: Vec<char> = pattern.chars().collect();
    let (mut t, mut p) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(&'%') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == '_' || variants(c, case_insensitive).contains(&text[t]) => {
                t += 1;
                p += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    star = Some((sp, st + 1));
                    p = sp + 1;
                    t = st + 1;
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == '%')
}

/// Orders sort keys from `cell` by `order`: NULL placement, then the key
/// in the sort direction. Callers break ties by row position.
pub fn order(
    order: &[Sort],
    a: &[Option<(i64, Vec<u8>)>],
    b: &[Option<(i64, Vec<u8>)>],
) -> std::cmp::Ordering {
    use std::cmp::Ordering::{Equal, Greater, Less};
    for (sort, (x, y)) in order.iter().zip(a.iter().zip(b)) {
        let null = if sort.nulls_first { Less } else { Greater };
        let ordering = match (x, y) {
            (None, None) => Equal,
            (None, Some(_)) => null,
            (Some(_), None) => null.reverse(),
            (Some(x), Some(y)) if sort.descending => y.cmp(x),
            (Some(x), Some(y)) => x.cmp(y),
        };
        if ordering != Equal {
            return ordering;
        }
    }
    Equal
}
