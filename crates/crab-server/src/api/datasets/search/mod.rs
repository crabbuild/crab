//! Exact retrieval from verified, bounded Lance partitions.
use super::*;
use crate::{
    api::dataset_timing::ReadTiming,
    cells::repository::dataset_jobs::{CheckpointPage, GetSearch, SearchIndex, SearchSpec},
};
use arrow_array::{FixedSizeListArray, Float32Array, RecordBatch};
use arrow_json::writer::{JsonArray, WriterBuilder};
use axum::routing::post;
use index::Error;
use lance::{Scan, worker::scan};
use serde_json::Value;
use sharded::store;

mod build;
pub(super) use build::build;

const MAX_PARTS: usize = 32;
const MAX_ROWS: usize = 16_384;
const MAX_FILE: u64 = 8 << 20;
const MAX_TOTAL: u64 = 16 << 20;
const MAX_ROOT: u64 = 32 << 10;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/datasets/search-index",
            get(status),
        )
        .route(
            "/api/repos/{owner}/{name}/datasets/retrieve",
            post(retrieve),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    rev: String,
    config: String,
    split: String,
    spec: String,
    query: QueryInput,
    k: usize,
    #[serde(default)]
    conditions: Vec<rows::Predicate>,
    columns: Option<Vec<String>>,
    unique_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum QueryInput {
    Row {
        row_idx: u64,
    },
    Vector {
        vector: Vec<f32>,
        model: String,
        revision: String,
    },
}

fn valid_vector(spec: &SearchSpec, vector: &[f32]) -> bool {
    vector.len() == spec.dimension as usize
        && vector.iter().all(|v| v.is_finite())
        && (spec.metric != "cosine" || vector.iter().any(|v| *v != 0.0))
}

fn distance(metric: &str, a: &[f32], b: &[f32]) -> f64 {
    let pairs = a.iter().zip(b).map(|(&a, &b)| (f64::from(a), f64::from(b)));
    if metric == "l2" {
        return pairs.map(|(x, y)| (x - y).powi(2)).sum();
    }
    let dot: f64 = pairs.map(|(x, y)| x * y).sum();
    if metric == "dot" {
        return -dot;
    }
    let norm = |v: &[f32]| v.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>().sqrt();
    1.0 - (dot / (norm(a) * norm(b))).clamp(-1.0, 1.0)
}

async fn load(reader: &sharded::Reader<'_>, file: &Artifact) -> Result<RecordBatch, Problem> {
    let bytes = reader
        .server
        .dataset_indexes
        .sharded
        .read(reader.repo, file, MAX_FILE)
        .await?;
    let (rows, ipc) = scan(reader, None, Scan::Unseal(&bytes)).await?;
    let batch = tokio::task::spawn_blocking(move || lance::decode(&ipc, MAX_ROWS))
        .await
        .map_err(Error::from)??;
    if batch.num_rows() as u64 != rows || rows == 0 {
        return Err(Error::Invalid.into());
    }
    Ok(batch)
}

async fn lookup(
    server: &Server,
    repo: &Repository,
    key: &index::Key,
    id: Option<String>,
) -> Result<Option<SearchIndex>, Problem> {
    let cell = app::repository_cell(server, repo)?;
    let result = cell
        .client
        .query::<GetSearch>(cell.target, None, (key.target(), id))
        .await
        .map_err(app::Error::Cell)?;
    Ok(result.output)
}

async fn status(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(selector): Query<index::Selector>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    let admission =
        read_admission::acquire_metadata(&server).map_err(|_| Problem::Capacity("metadata"))?;
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let result =
        tokio::time::timeout(DEADLINE, async {
            app::membership(&server, &principal, &repo).await?;
            let (key, data) = index::resolve_open(&server, &repo, &selector, &cancel).await?;
            data.operation.finish(Ok(())).await?;
            let found = lookup(&server, &repo, &key, None).await?;
            app::membership(&server, &principal, &repo).await?;
            Ok::<_, Problem>(found.map(
                |item| json!({"spec":item.id,"search":item.spec,"rows":item.rows,"mode":"exact"}),
            ))
        })
        .await
        .map_err(|_| Problem::Timeout)??;
    Ok(read_admission::retain(no_store(Json(result)), admission))
}

async fn retrieve(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Json(request): Json<Request>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    if !(1..=100).contains(&request.k)
        || request.conditions.len() > 8
        || request.spec.len() != 64
        || !request
            .spec
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(input("Invalid search specification or result limit"));
    }
    let admission =
        read_admission::acquire_metadata(&server).map_err(|_| Problem::Capacity("metadata"))?;
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let result = tokio::time::timeout(DEADLINE, async {
        let _permit = server
            .dataset_requests
            .try_acquire()
            .map_err(|_| Problem::Capacity("request"))?;
        let timing = ReadTiming::default();
        let page = rows::PageAdmission::new(&timing);
        page.acquire(&server).await?;
        app::membership(&server, &principal, &repo).await?;
        let selector = index::Selector {
            rev: request.rev.clone(),
            config: request.config.clone(),
            split: request.split.clone(),
        };
        let (key, data) = index::resolve_open(&server, &repo, &selector, &cancel).await?;
        let result = async {
            let item = lookup(&server, &repo, &key, Some(request.spec.clone()))
                .await?
                .ok_or(Problem::SearchPending)?;
            let reader = sharded::Reader::new(
                &server,
                &principal,
                &repo,
                &data,
                &cancel,
                &server.dataset_indexes.projections,
                Some(&page),
            );
            let pages: Vec<CheckpointPage> = server
                .dataset_indexes
                .sharded
                .json(&repo, &item.root, MAX_ROOT)
                .await?;
            if pages.is_empty() || pages.len() > MAX_PARTS || item.rows > MAX_ROWS as u64 {
                return Err(Error::Invalid.into());
            }
            let mut total = 0;
            let mut bytes = 0;
            let mut batches = Vec::new();
            for part in pages {
                if part.artifact.bytes > MAX_FILE || part.artifact.bytes + bytes > MAX_TOTAL {
                    return Err(Error::Invalid.into());
                }
                bytes += part.artifact.bytes;
                let batch = load(&reader, &part.artifact).await?;
                total += batch.num_rows() as u64;
                if total != part.end || total > item.rows {
                    return Err(Error::Invalid.into());
                }
                batches.push(batch);
            }
            if total != item.rows {
                return Err(Error::Invalid.into());
            }
            let repository = repo.id;
            tokio::task::spawn_blocking(move || rank(repository, request, item.spec, batches))
                .await
                .map_err(Error::from)?
        }
        .await;
        data.operation.finish(Ok(())).await?;
        app::membership(&server, &principal, &repo).await?;
        result
    })
    .await
    .map_err(|_| Problem::Timeout)??;
    Ok(read_admission::retain(
        no_store(([(header::CONTENT_TYPE, "application/json")], result)),
        admission,
    ))
}

fn rank(
    repository: uuid::Uuid,
    request: Request,
    spec: SearchSpec,
    batches: Vec<RecordBatch>,
) -> Result<Vec<u8>, Problem> {
    let columns = request.columns.as_ref().unwrap_or(&spec.columns);
    if columns.len() > spec.columns.len()
        || columns.iter().any(|name| !spec.columns.contains(name))
        || request
            .unique_key
            .as_ref()
            .is_some_and(|key| !columns.contains(key))
        || request
            .conditions
            .iter()
            .any(|c| !spec.columns.contains(&c.column) || c.value.is_array() || c.value.is_object())
    {
        return Err(input("Unknown search column or invalid condition"));
    }
    let mut vectors = Vec::new();
    let mut records = Vec::new();
    let mut decoded = 0;
    for batch in &batches {
        let list = batch
            .column_by_name(&spec.field)
            .and_then(|c| c.as_any().downcast_ref::<FixedSizeListArray>())
            .ok_or(Error::Invalid)?;
        let values = list
            .values()
            .as_any()
            .downcast_ref::<Float32Array>()
            .ok_or(Error::Invalid)?;
        if list.value_length() != spec.dimension as i32 {
            return Err(Error::Invalid.into());
        }
        vectors.extend(values.values().chunks_exact(spec.dimension as usize));
        if spec.columns.is_empty() {
            records.resize(records.len() + batch.num_rows(), json!({}));
        } else {
            let projected = batch
                .project(&(1..batch.num_columns()).collect::<Vec<_>>())
                .map_err(Error::from)?;
            let mut writer = WriterBuilder::new()
                .with_explicit_nulls(true)
                .build::<_, JsonArray>(Vec::new());
            writer.write(&projected).map_err(Error::from)?;
            writer.finish().map_err(Error::from)?;
            let json = writer.into_inner();
            decoded += json.len();
            if decoded > MAX_TOTAL as usize {
                return Err(Problem::Budget);
            }
            records.extend(serde_json::from_slice::<Vec<Value>>(&json).map_err(Error::from)?);
        }
    }
    let row_count = records.len();
    if vectors.len() != row_count {
        return Err(Error::Invalid.into());
    }
    // A duplicate outside the filtered top k would make a judgment ambiguous
    // when rows move between revisions. Check the entire prepared split.
    if let Some(column) = request.unique_key.as_deref()
        && !unique_keys(&records, column)
    {
        return Err(input("Expected a unique integer or non-empty text key"));
    }
    let (query, exclude) = match &request.query {
        QueryInput::Row { row_idx } => (
            *vectors
                .get(*row_idx as usize)
                .ok_or_else(|| input("Query row is outside this split"))?,
            Some(*row_idx),
        ),
        QueryInput::Vector {
            vector,
            model,
            revision,
        } if *model == spec.model && *revision == spec.revision && valid_vector(&spec, vector) => {
            (vector.as_slice(), None)
        }
        _ => {
            return Err(input(
                "Query vector does not match this model, revision or dimension",
            ));
        }
    };
    let selection = rows::Selection::Filter {
        predicates: request.conditions,
        sort: None,
    };
    let mut hits = Vec::new();
    for (i, (vector, mut row)) in vectors.into_iter().zip(records).enumerate() {
        if exclude == Some(i as u64) || !rows::matches_row(&row, &selection) {
            continue;
        }
        row.as_object_mut()
            .ok_or(Error::Invalid)?
            .retain(|name, _| columns.contains(name));
        hits.push((distance(&spec.metric, query, vector), i, row));
    }
    hits.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let rows: Vec<_> = hits
        .into_iter()
        .take(request.k)
        .map(|(distance, i, row)| json!({"row_idx":i,"distance":distance,"row":row}))
        .collect();
    let mut result = json!({
        "commit":request.rev, "config":request.config, "split":request.split,
        "spec":request.spec, "mode":"exact", "search":spec, "rows":rows
    });
    if let Some(column) = request.unique_key {
        result["unique_key"] = json!({"column":column, "rows":row_count, "repository":repository});
    }
    let body = serde_json::to_vec(&result).map_err(Error::from)?;
    if body.len() > 4 << 20 {
        return Err(Problem::Budget);
    }
    Ok(body)
}

fn unique_keys(records: &[Value], column: &str) -> bool {
    let mut seen = HashSet::with_capacity(records.len());
    let text = records.first().is_some_and(|row| row[column].is_string());
    records.iter().all(|row| {
        let key = &row[column];
        let valid = if text {
            key.as_str().is_some_and(|s| !s.is_empty())
        } else {
            key.is_i64()
        };
        valid && seen.insert(key)
    })
}

#[cfg(test)]
mod tests;
