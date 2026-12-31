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

pub(super) use crab_server_dataset_filter::{Condition, Operator, Sort, cell, order, variants};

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
