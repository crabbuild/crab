use serde_json::Value;

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Parameters {
    rev: String,
    config: String,
    split: String,
    offset: Option<u64>,
    length: Option<usize>,
    query: Option<String>,
    column: Option<String>,
    op: Option<Operator>,
    value: Option<String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Operator {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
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
    let Ok(admission) = read_admission::acquire_bulk(&server) else {
        return Ok(read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let response = tokio::time::timeout(DEADLINE, async {
        let selector = index::Selector {
            rev: params.rev,
            config: params.config,
            split: params.split,
        };
        let key = index::resolve(&server, &repo, &selector, &cancel).await?;
        app::membership(&server, &principal, &repo).await?;
        index::page(
            &server,
            &principal,
            &repo,
            key,
            selection,
            params.offset.unwrap_or(0),
            length,
            &cancel,
        )
        .await
    })
    .await
    .map_err(|_| Problem::Timeout)??;
    Ok(read_admission::retain(response, admission))
}
