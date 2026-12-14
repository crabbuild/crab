use serde_json::Value;
use tokio::sync::Mutex;

use super::*;
use crate::api::dataset_timing::{Phase, ReadTiming};

#[derive(Deserialize)]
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
}

#[derive(Clone, Copy, Deserialize, Serialize)]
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

pub(super) enum Selection {
    Rows,
    Search {
        term: String,
        column: Option<String>,
    },
    Filter {
        column: String,
        op: Operator,
        value: Value,
    },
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
    {
        return Err(input(
            "Use the dataset search or filter endpoint for predicates",
        ));
    }
    page(server, principal, key, params, Selection::Rows).await
}

fn valid_column(column: &str) -> bool {
    !column.is_empty() && column.len() <= 256 && !column.chars().any(char::is_control)
}

pub(super) async fn search(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Query(mut params): Query<Parameters>,
) -> Result<Response, Problem> {
    let term = params
        .query
        .take()
        .ok_or_else(|| input("Pass a nonempty query"))?;
    let term = term.trim();
    if term.to_lowercase().chars().take(3).count() < 3
        || term.len() > 256
        || term.chars().any(char::is_control)
        || params.op.is_some()
        || params.value.is_some()
        || params
            .column
            .as_deref()
            .is_some_and(|column| !valid_column(column))
    {
        return Err(input(
            "Pass a search query of at least three characters and at most 256 bytes",
        ));
    }
    let selection = Selection::Search {
        term: term.to_lowercase(),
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
    let column = params
        .column
        .take()
        .filter(|column| valid_column(column))
        .ok_or_else(|| input("Pass a column name"))?;
    let op = params
        .op
        .ok_or_else(|| input("Pass an op of eq, ne, lt, le, gt, or ge"))?;
    let value = params
        .value
        .take()
        .filter(|value| value.len() <= 4096)
        .ok_or_else(|| input("Pass a JSON scalar value"))?;
    let value: Value =
        serde_json::from_str(&value).map_err(|_| input("Pass a JSON scalar value"))?;
    if params.query.is_some()
        || value.is_array()
        || value.is_object()
        || (value.is_null() || value.is_boolean()) && !matches!(op, Operator::Eq | Operator::Ne)
    {
        return Err(input("Invalid dataset row filter"));
    }
    page(
        server,
        principal,
        key,
        params,
        Selection::Filter { column, op, value },
    )
    .await
}

#[derive(Serialize)]
pub(super) struct Row {
    pub(super) row_idx: u64,
    pub(super) row: Value,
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
            .map_err(|_| Problem::Busy)?;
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
        return Ok(([("server-timing", timing.header())], read_admission::busy()).into_response());
    };
    let admission = PageAdmission::new(&timing);
    if admission.acquire(&server).await.is_err() {
        return Ok(([("server-timing", timing.header())], read_admission::busy()).into_response());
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
                key,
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
        let response = result?;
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
        Err(error @ (Problem::Busy | Problem::Content(StatusCode::TOO_MANY_REQUESTS))) => {
            error.into_response()
        }
        Err(error) => return Err(error),
    };
    Ok(([("server-timing", timing.header())], response).into_response())
}
