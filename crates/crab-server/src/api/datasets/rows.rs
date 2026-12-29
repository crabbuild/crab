use serde_json::Value;
use tokio::sync::Mutex;

use super::*;
use crate::api::dataset_timing::{Phase, ReadTiming};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Parameters {
    rev: String,
    config: String,
    split: String,
    offset: Option<u64>,
    cursor: Option<String>,
    columns: Option<String>,
    length: Option<usize>,
    query: Option<String>,
    column: Option<String>,
    op: Option<Operator>,
    value: Option<String>,
    conditions: Option<String>,
    sort: Option<String>,
    descending: Option<bool>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Operator {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Operator {
    pub(super) fn matches(self, left: &Value, right: &Value) -> bool {
        let (Some((kind, key)), Some((target, needle))) =
            (index::scalar(left), index::scalar(right))
        else {
            return false;
        };
        kind == target && self.holds(&key, &needle)
    }

    /// Compares two `index::scalar` keys of the same kind.
    pub(super) fn holds(self, key: &[u8], needle: &[u8]) -> bool {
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
    pub(super) fn negated(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Lt => Self::Ge,
            Self::Le => Self::Gt,
            Self::Gt => Self::Le,
            Self::Ge => Self::Lt,
        }
    }

    pub(super) fn intersects(self, lo: i64, hi: i64, n: i64) -> bool {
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Predicate {
    pub(super) column: String,
    pub(super) op: Operator,
    pub(super) value: Value,
}

pub(super) enum Selection {
    Rows,
    Search {
        term: String,
        column: Option<String>,
    },
    Filter {
        predicates: Vec<Predicate>,
        sort: Option<Sort>,
    },
    /// A Hub Viewer `where` and `orderby`. Unlike `Filter`, a missing cell
    /// is SQL NULL, and so are objects and arrays, which no condition
    /// compares. Ties sort by row position.
    Where {
        condition: Option<Condition>,
        order: Vec<Sort>,
    },
}

fn contains(value: &Value, term: &str) -> bool {
    match value {
        Value::String(v) => v.to_lowercase().contains(term),
        Value::Object(map) => map.values().any(|v| contains(v, term)),
        Value::Array(list) => list.iter().any(|v| contains(v, term)),
        _ => false,
    }
}

pub(super) fn matches_row(row: &Value, selection: &Selection) -> bool {
    match selection {
        Selection::Rows => true,
        Selection::Search { term, column } => column.as_ref().map_or_else(
            || contains(row, term),
            |name| {
                row.get(name)
                    .or_else(|| row.pointer(name))
                    .is_some_and(|v| contains(v, term))
            },
        ),
        Selection::Filter { predicates, .. } => {
            predicates.iter().all(|Predicate { column, op, value }| {
                row.get(column)
                    .or_else(|| row.pointer(column))
                    .is_some_and(|actual| op.matches(actual, value))
            })
        }
        Selection::Where { condition, .. } => {
            condition.as_ref().is_none_or(|c| c.eval(row) == Some(true))
        }
    }
}

pub(super) struct Sort {
    pub(super) column: String,
    pub(super) descending: bool,
    /// Null values sort before all others. For `Filter`, rows without the
    /// column sort last.
    pub(super) nulls_first: bool,
}

/// A predicate tree with SQL three-valued logic. Comparisons with NULL or
/// with a value of another kind are unknown, so `NOT` does not select them.
#[derive(Debug)]
pub(super) enum Condition {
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

/// The `index::scalar` key of a non-null scalar cell, or `None` for SQL NULL.
pub(super) fn cell(row: &Value, column: &str) -> Option<(i64, Vec<u8>)> {
    row.get(column)
        .and_then(index::scalar)
        .filter(|(kind, _)| *kind != 0)
}

impl Condition {
    /// The result for one row: `None` is SQL unknown.
    pub(super) fn eval(&self, row: &Value) -> Option<bool> {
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
                let (target, needle) = index::scalar(value)?;
                (kind == target).then(|| op.holds(&key, &needle))
            }
            Self::In { column, values } => {
                let (kind, key) = cell(row, column)?;
                let (target, _) = index::scalar(values.first()?)?;
                (kind == target).then(|| {
                    values
                        .iter()
                        .any(|v| index::scalar(v).is_some_and(|(_, needle)| needle == key))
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
    pub(super) fn columns<'a>(&'a self, out: &mut Vec<&'a str>) {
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
pub(super) fn variants(ch: char, case_insensitive: bool) -> Vec<char> {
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
pub(super) fn order(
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

/// The lowercased search term, or `None` when it is shorter than the three
/// characters the trigram index matches or longer than 256 bytes.
pub(super) fn search_term(query: &str) -> Option<String> {
    let term = query.trim();
    let valid = term.to_lowercase().chars().take(3).count() == 3
        && term.len() <= 256
        && !term.chars().any(char::is_control);
    valid.then(|| term.to_lowercase())
}

pub(super) async fn read(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Query(params): Query<Parameters>,
) -> Result<Response, Problem> {
    if params.query.is_some()
        || params.column.is_some()
        || params.op.is_some()
        || params.value.is_some()
        || params.conditions.is_some()
        || params.sort.is_some()
        || params.descending.is_some()
    {
        return Err(input(
            "Use the dataset search or filter endpoint for predicates",
        ));
    }
    page(server, principal, key, params, Selection::Rows).await
}

pub(super) const SEARCH_TERM: &str =
    "Pass a search query of at least three characters and at most 256 bytes";

fn valid_column(column: &str) -> bool {
    !column.is_empty() && column.len() <= 256 && !column.chars().any(char::is_control)
}

pub(super) async fn search(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Query(mut params): Query<Parameters>,
) -> Result<Response, Problem> {
    let query = params
        .query
        .take()
        .ok_or_else(|| input("Pass a nonempty query"))?;
    let term = search_term(&query);
    if params.op.is_some()
        || params.value.is_some()
        || params.conditions.is_some()
        || params.sort.is_some()
        || params.descending.is_some()
        || params
            .column
            .as_deref()
            .is_some_and(|column| !valid_column(column))
    {
        return Err(input(SEARCH_TERM));
    }
    let selection = Selection::Search {
        term: term.ok_or_else(|| input(SEARCH_TERM))?,
        column: params.column.take(),
    };
    page(server, principal, key, params, selection).await
}

pub(super) async fn filter(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Query(mut params): Query<Parameters>,
) -> Result<Response, Problem> {
    let selection = filter_selection(&mut params)?;
    page(server, principal, key, params, selection).await
}

pub(super) fn view_selection(
    view: &crate::cells::repository::dataset_exports::View,
) -> Result<Selection, Problem> {
    let filtered = view.conditions.is_some() || view.sort.is_some() || view.descending.is_some();
    if let Some(query) = &view.query {
        if filtered {
            return Err(input("Use either search or a filter"));
        }
        return Ok(Selection::Search {
            term: search_term(query).ok_or_else(|| input(SEARCH_TERM))?,
            column: None,
        });
    }
    if !filtered {
        return Ok(Selection::Rows);
    }
    filter_selection(&mut Parameters {
        conditions: view.conditions.clone(),
        sort: view.sort.clone(),
        descending: view.descending,
        ..Parameters::default()
    })
}

fn filter_selection(params: &mut Parameters) -> Result<Selection, Problem> {
    let invalid = || input("Pass up to eight typed comparisons and an optional sort column");
    let predicates = match (
        params.conditions.take(),
        params.column.take(),
        params.op,
        params.value.take(),
    ) {
        (Some(raw), None, None, None) if raw.len() <= 4096 => {
            serde_json::from_str::<Vec<Predicate>>(&raw).map_err(|_| invalid())?
        }
        (None, Some(column), Some(op), Some(raw)) if raw.len() <= 4096 => {
            vec![Predicate {
                column,
                op,
                value: serde_json::from_str(&raw).map_err(|_| invalid())?,
            }]
        }
        (None, None, None, None) => Vec::new(),
        _ => return Err(invalid()),
    };
    if params.query.is_some()
        || predicates.len() > 8
        || (params.sort.is_none() && (predicates.is_empty() || params.descending.is_some()))
        || params.sort.as_deref().is_some_and(|c| !valid_column(c))
        || predicates.iter().any(|p| {
            !valid_column(&p.column)
                || p.value.is_array()
                || p.value.is_object()
                || ((p.value.is_null() || p.value.is_boolean())
                    && !matches!(p.op, Operator::Eq | Operator::Ne))
        })
    {
        return Err(invalid());
    }
    let sort = params.sort.take().map(|column| {
        let descending = params.descending.unwrap_or(false);
        Sort {
            column,
            descending,
            nulls_first: !descending,
        }
    });
    Ok(Selection::Filter { predicates, sort })
}

#[derive(Serialize)]
pub(crate) struct Row {
    /// Position of the row in the Split.
    pub(crate) row_idx: u64,
    /// The row as a JSON object. Integers keep their exact 64-bit value.
    pub(crate) row: Value,
}

pub(super) enum Page {
    Ready {
        rows: Vec<Row>,
        next_offset: Option<u64>,
        next_cursor: Option<Option<String>>,
    },
    Pending(Response),
}

pub(super) struct PageAdmission<'a> {
    pub(super) timing: &'a ReadTiming,
    active: Mutex<Option<read_admission::Admission>>,
}

impl<'a> PageAdmission<'a> {
    pub(super) fn new(timing: &'a ReadTiming) -> Self {
        Self {
            timing,
            active: Mutex::new(None),
        }
    }

    pub(super) async fn acquire(&self, server: &Server) -> Result<(), Problem> {
        let admission = Phase::Queue
            .measure(Some(self.timing), read_admission::acquire_dataset(server))
            .await
            .map_err(|_| Problem::Capacity("page"))?;
        *self.active.lock().await = Some(admission);
        Ok(())
    }

    pub(super) async fn release(&self) {
        drop(self.active.lock().await.take());
    }
}

async fn page(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    params: Parameters,
    selection: Selection,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &key)?;
    let length = params.length.unwrap_or(100);
    if !(1..=100).contains(&length) {
        return Err(input("length must be between 1 and 100"));
    }
    let timing = ReadTiming::default();
    let measured = Some(&timing);
    // Bound the whole request while it moves between the page and
    // projection queues. The page slot can be released during setup.
    let Ok(_request) = server.dataset_requests.try_acquire() else {
        return Ok((
            [("server-timing", timing.header())],
            Problem::Capacity("request"),
        )
            .into_response());
    };
    let admission = PageAdmission::new(&timing);
    if let Err(error) = admission.acquire(&server).await {
        return Ok(([("server-timing", timing.header())], error).into_response());
    }
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let response = tokio::time::timeout(DEADLINE, async {
        let selector = index::Selector {
            rev: params.rev,
            config: params.config,
            split: params.split,
        };
        let (key, data) = Phase::Snapshot
            .measure(
                measured,
                index::resolve_open(&server, &repo, &selector, &cancel),
            )
            .await?;
        let _query = Phase::Query.start(measured);
        let result = async {
            Phase::Grant
                .measure(measured, app::membership(&server, &principal, &repo))
                .await?;
            let reader = sharded::Reader::new(
                &server,
                &principal,
                &repo,
                &data,
                &cancel,
                &server.dataset_indexes.projections,
                Some(&admission),
            );
            index::page(
                &reader,
                &key,
                selection,
                sharded::Query {
                    offset: params.offset,
                    cursor: params.cursor,
                    columns: params.columns,
                    length,
                },
            )
            .await
        }
        .await;
        Phase::Finish
            .measure(measured, data.operation.finish(Ok(())))
            .await?;
        let response = match result? {
            Page::Pending(response) => response,
            Page::Ready {
                rows,
                next_offset,
                next_cursor,
            } => {
                let mut data = json!({
                    "commit": key.commit.to_string(), "config": key.config, "split": key.split,
                    "rows": rows, "next_offset": next_offset,
                });
                // Sharded pages always expose next_cursor, including null on the last page.
                if let Some(cursor) = next_cursor {
                    data["next_cursor"] = json!(cursor);
                }
                no_store(Json(data))
            }
        };
        Phase::Grant
            .measure(measured, app::membership(&server, &principal, &repo))
            .await?;
        Ok::<_, Problem>(response)
    })
    .await
    .map_err(|_| Problem::Timeout)?;
    let response = match response {
        Ok(response) => {
            let admission = admission.active.into_inner().ok_or(index::Error::Invalid)?;
            read_admission::retain(response, admission)
        }
        Err(error @ Problem::Content(StatusCode::TOO_MANY_REQUESTS)) => {
            ([("crab-dataset-busy", "content")], error).into_response()
        }
        Err(error @ (Problem::Busy | Problem::Capacity(_))) => error.into_response(),
        Err(error) => return Err(error),
    };
    Ok(([("server-timing", timing.header())], response).into_response())
}

#[cfg(test)]
#[path = "rows_where_fixture.rs"]
pub(super) mod where_fixture;
