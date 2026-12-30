//! Exact and indexed retrieval from verified, bounded Lance partitions.
use super::*;
use crate::{
    api::dataset_timing::ReadTiming,
    cells::repository::dataset_jobs::{GetSearch, SearchIndex, SearchSpec},
};
use arrow_array::{FixedSizeListArray, Float32Array, RecordBatch};
use arrow_json::writer::{JsonArray, WriterBuilder};
use axum::routing::post;
use index::Error;
use lance::{Scan, worker::scan};
use serde_json::Value;
use sharded::store;

mod build;
mod directory;
mod hybrid;
mod ivf;
mod live;
mod peers;
pub(super) use live::verify;
mod remote;
pub(super) use build::build;
pub(crate) use peers::scoring_router;
pub(super) use remote::{predicate, query_table};

const MAX_PARTS: usize = 1024;
const MAX_ROWS: usize = 16_384;
const MAX_FILE: u64 = 8 << 20;
const MAX_TOTAL: u64 = 16 << 20;
const MAX_DIRECTORY: u64 = 4 << 20;
const MAX_ROOT: u64 = 2 << 20;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/datasets/lance/releases/query",
            post(live::serve).layer(axum::extract::DefaultBodyLimit::max(128 << 10)),
        )
        .route_layer(axum::middleware::from_fn(
            crate::metrics::DatasetMetrics::measure_query,
        ))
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
    text: Option<hybrid::Text>,
    k: usize,
    #[serde(default)]
    conditions: Vec<rows::Predicate>,
    columns: Option<Vec<String>>,
    unique_key: Option<String>,
    nprobes: Option<usize>,
    release: Option<uuid::Uuid>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum QueryInput {
    #[serde(skip)]
    Namespace {
        vector: Vec<f32>,
        column: Option<String>,
        metric: Option<String>,
        version: Option<u64>,
        offset: usize,
    },
    Text(hybrid::Text),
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

struct Decoder<'a> {
    server: &'a Server,
    repo: &'a Repository,
}

async fn load(
    reader: &Decoder<'_>,
    route: ivf::Route<'_>,
    spec: &SearchSpec,
    exhaustive: bool,
) -> Result<Block, Problem> {
    let cache = &reader.server.dataset_indexes.sharded;
    let block = &route.list.block;
    // Exact reads visit all lists of a source. Reuse a verified whole-file
    // GET so adding lists never multiplies their object-store requests.
    let bytes = if exhaustive {
        let file = cache.read(reader.repo, route.file, MAX_FILE).await?;
        let start = route.offset as usize;
        let end = start + block.bytes as usize;
        let data = file.get(start..end).ok_or(Error::Invalid)?;
        if blake3::hash(data).as_bytes() != &block.digest {
            return Err(Error::Invalid.into());
        }
        file.slice(start..end)
    } else {
        cache
            .read_part(reader.repo, reader.server, route.file, route.offset, block)
            .await?
    };
    let (rows, ipc) =
        lance::worker::partition(reader.server, reader.repo, Scan::Unseal(&bytes)).await?;
    if rows != route.list.rows.len() as u64 {
        return Err(Error::Invalid.into());
    }
    let spec = spec.clone();
    tokio::task::spawn_blocking(move || {
        let batch = lance::decode(&ipc, MAX_ROWS)?;
        Block::decode(batch, &spec)
    })
    .await
    .map_err(Error::from)?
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
    execute(server, principal, repo, request).await
}

fn validate(request: &Request) -> Result<(), Problem> {
    if request.lexical().is_some()
        && (request.release.is_some()
            || request.unique_key.is_some()
            || request.nprobes.is_some()
            || (request.text.is_some() && !matches!(request.query, QueryInput::Vector { .. })))
    {
        return Err(input("Text search requires an unpinned, complete profile"));
    }
    if !(1..=100).contains(&request.k)
        || request.conditions.len() > 8
        || request
            .nprobes
            .is_some_and(|count| !(1..=ivf::LIMIT).contains(&count) || request.unique_key.is_some())
        || request.spec.len() != 64
        || !request
            .spec
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(input("Invalid search specification or result limit"));
    }
    Ok(())
}

fn approved_query(
    request: &Request,
    manifest: &crate::cells::repository::lance_releases::Manifest,
) -> bool {
    let probes = request.nprobes.filter(|&n| n < ivf::LIMIT);
    usize::from(manifest.k) == request.k
        && manifest.nprobes.map(usize::from) == probes
        && request.conditions.is_empty()
        && matches!(
            request.query,
            QueryInput::Vector { .. } | QueryInput::Namespace { offset: 0, .. }
        )
}

async fn execute(
    server: Arc<Server>,
    principal: Principal,
    repo: Arc<Repository>,
    request: Request,
) -> Result<Response, Problem> {
    let content_type = if matches!(&request.query, QueryInput::Namespace { .. }) {
        "application/vnd.apache.arrow.file"
    } else {
        "application/json"
    };
    validate(&request)?;
    let admission =
        read_admission::acquire_metadata(&server).map_err(|_| Problem::Capacity("metadata"))?;
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let release = request.release;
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
            if let QueryInput::Namespace { version, .. } = &request.query {
                let table = data.lance(&key).ok_or(app::Error::NotFound)?;
                if version.is_some_and(|v| v.to_string() != table.table_version) {
                    return Err(Problem::LanceConflict);
                }
            }
            let item = lookup(&server, &repo, &key, Some(request.spec.clone()))
                .await?
                .ok_or(Problem::SearchPending)?;
            if let Some(id) = release {
                let pointer = lance::resolve_release(&server, &repo, &principal, Some(id))
                    .await?
                    .ok_or(Problem::LanceConflict)?;
                let manifest = pointer
                    .members()
                    .find(|m| m.data.config == request.config && m.data.split == request.split)
                    .ok_or(Problem::LanceConflict)?;
                // The runner scores unfiltered top-k vectors. A row seed excludes
                // itself and a smaller probe budget can change the winning hit.
                if !approved_query(&request, manifest)
                    || manifest.data.commit != request.rev
                    || manifest.data.config != request.config
                    || manifest.data.split != request.split
                    || manifest.data.spec != item.id
                    || manifest.search != item.spec
                    || manifest.rows != item.rows
                    || manifest.root_blake3
                        != blake3::Hash::from_bytes(item.root.digest).to_hex().as_str()
                {
                    return Err(Problem::LanceConflict);
                }
            }
            search(
                &Decoder {
                    server: &server,
                    repo: &repo,
                },
                item,
                request,
                None,
            )
            .await
        }
        .await;
        data.operation.finish(Ok(())).await?;
        if let Some(id) = release {
            lance::resolve_release(&server, &repo, &principal, Some(id))
                .await?
                .ok_or(Problem::LanceConflict)?;
        }
        app::membership(&server, &principal, &repo).await?;
        result
    })
    .await
    .map_err(|_| Problem::Timeout)??;
    Ok(read_admission::retain(
        no_store(([(header::CONTENT_TYPE, content_type)], result)),
        admission,
    ))
}

async fn search(
    reader: &Decoder<'_>,
    item: SearchIndex,
    request: Request,
    generation: Option<u64>,
) -> Result<Vec<u8>, Problem> {
    let Decoder { server, repo } = *reader;
    let root = server
        .dataset_indexes
        .sharded
        .read(repo, &item.root, MAX_DIRECTORY)
        .await?;
    let spec = item.spec.clone();
    let directory = tokio::task::spawn_blocking(move || -> Result<_, Error> {
        directory::Root::decode(&root, &spec, item.rows)
    })
    .await
    .map_err(Error::from)??;
    let mut partitions = directory.open(reader, &request).await?;
    let lexical = hybrid::prepare(reader, &mut partitions, &request, &item.spec, item.rows).await?;
    let exhaustive = request.nprobes.is_none_or(|p| p == ivf::LIMIT)
        && request.lexical().is_none()
        && request.conditions.is_empty();
    let mut request = request;
    let mut selected = select(
        &mut request,
        &item.spec,
        &partitions,
        item.rows,
        lexical,
        |route| load(reader, route, &item.spec, exhaustive),
    )
    .await?;
    if !selected.query.is_empty() {
        selected.scores = peers::dispatch(server, &selected, &item.spec.metric).await;
    }
    let repository = repo.id;
    tokio::task::spawn_blocking(move || rank(repository, request, item.spec, selected, generation))
        .await
        .map_err(Error::from)?
}

fn project(batch: &RecordBatch, spec: &SearchSpec) -> Result<Vec<u8>, Error> {
    let projected = batch.project(&(1..=spec.columns.len()).collect::<Vec<_>>())?;
    let mut writer = WriterBuilder::new()
        .with_explicit_nulls(true)
        .build::<_, JsonArray>(Vec::new());
    writer.write(&projected)?;
    writer.finish()?;
    Ok(writer.into_inner())
}

struct Block {
    batch: RecordBatch,
    records: Vec<Value>,
    decoded: usize,
}

impl Block {
    fn decode(batch: RecordBatch, spec: &SearchSpec) -> Result<Self, Problem> {
        use arrow_array::Array;
        let schema = batch.schema();
        if batch.num_columns() != spec.columns.len() + 1
            || schema.field(0).name() != &spec.field
            || spec
                .columns
                .iter()
                .enumerate()
                .any(|(i, name)| schema.field(i + 1).name() != name)
        {
            return Err(Error::Invalid.into());
        }
        let list = batch
            .column(0)
            .as_any()
            .downcast_ref::<FixedSizeListArray>()
            .ok_or(Error::Invalid)?;
        let floats = list
            .values()
            .as_any()
            .downcast_ref::<Float32Array>()
            .ok_or(Error::Invalid)?;
        if list.value_length() != spec.dimension as i32
            || list.null_count() != 0
            || floats.null_count() != 0
            || floats
                .values()
                .chunks_exact(spec.dimension as usize)
                .any(|v| !valid_vector(spec, v))
        {
            return Err(Error::Invalid.into());
        }
        let (records, decoded) = if spec.columns.is_empty() {
            (vec![json!({}); batch.num_rows()], 0)
        } else {
            let json = project(&batch, spec)?;
            if json.len() > MAX_TOTAL as usize {
                return Err(Problem::Budget);
            }
            (
                serde_json::from_slice(&json).map_err(Error::from)?,
                json.len(),
            )
        };
        if batch.num_rows() != records.len() {
            return Err(Error::Invalid.into());
        }
        Ok(Self {
            batch,
            records,
            decoded,
        })
    }
}

fn vector(batch: &RecordBatch, i: usize) -> Result<&[f32], Error> {
    let list = batch
        .column(0)
        .as_any()
        .downcast_ref::<FixedSizeListArray>()
        .ok_or(Error::Invalid)?;
    let floats = list
        .values()
        .as_any()
        .downcast_ref::<Float32Array>()
        .ok_or(Error::Invalid)?;
    let dim = list.value_length() as usize;
    floats
        .values()
        .get(i * dim..(i + 1) * dim)
        .ok_or(Error::Invalid)
}

struct Candidates {
    query: Vec<f32>,
    selection: rows::Selection,
    total: u64,
    ordinals: Vec<usize>,
    batches: Vec<RecordBatch>,
    records: Vec<Value>,
    lists_read: usize,
    scores: Vec<Option<Vec<f64>>>,
    lexical: std::collections::HashMap<usize, f64>,
}

async fn select<'a, F: Future<Output = Result<Block, Problem>>>(
    request: &mut Request,
    spec: &SearchSpec,
    partitions: &'a [ivf::Partition],
    total: u64,
    lexical: std::collections::HashMap<usize, f64>,
    mut fetch: impl FnMut(ivf::Route<'a>) -> F,
) -> Result<Candidates, Problem> {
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
    let mut routes = ivf::routes(partitions, spec, total)?;
    let first = *routes.first().ok_or(Error::Invalid)?;
    let mut seed = None;
    let (query, exclude) = match &request.query {
        QueryInput::Text(_) => (vec![], None),
        QueryInput::Namespace {
            vector,
            column,
            metric,
            ..
        } if column.as_ref().is_none_or(|name| name == &spec.field)
            && metric.as_ref().is_none_or(|name| name == &spec.metric)
            && valid_vector(spec, vector) =>
        {
            (vector.clone(), None)
        }
        QueryInput::Vector {
            vector,
            model,
            revision,
        } if *model == spec.model && *revision == spec.revision && valid_vector(spec, vector) => {
            (vector.clone(), None)
        }
        QueryInput::Row { row_idx } => {
            let (route, pos) = routes
                .iter()
                .find_map(|route| {
                    route
                        .indices()
                        .position(|i| i as u64 == *row_idx)
                        .map(|i| (*route, i))
                })
                .ok_or_else(|| input("Query row is outside this split"))?;
            let block = fetch(route).await?;
            let query = vector(&block.batch, pos)?.to_vec();
            seed = Some((route.list, block));
            (query, Some(*row_idx as usize))
        }
        _ => {
            return Err(input(
                "Query vector does not match this model, revision or dimension",
            ));
        }
    };
    let selection = rows::Selection::Filter {
        predicates: std::mem::take(&mut request.conditions),
        sort: None,
    };
    routes.retain(|r| {
        r.indices().enumerate().any(|(i, ordinal)| {
            r.list.fields.matches.as_ref().is_none_or(|mask| mask[i])
                && (!query.is_empty() || lexical.contains_key(&ordinal))
        })
    });
    let probes = request.nprobes.filter(|&n| n < ivf::LIMIT);
    if let Some(limit) = probes {
        ivf::order(&mut routes, &query, &spec.metric, exclude, &selection);
        // Sparse filters must never turn a one-probe request into a full scan.
        routes.truncate(limit);
    }
    if routes
        .iter()
        .map(|route| route.list.block.bytes)
        .sum::<u64>()
        > MAX_TOTAL
    {
        return Err(Problem::Budget);
    }
    // An empty Namespace result must retain the exact Arrow schema.
    if routes.is_empty() && matches!(request.query, QueryInput::Namespace { .. }) {
        routes.push(first);
    }
    let mut result = Candidates {
        query,
        selection,
        total,
        ordinals: vec![],
        batches: vec![],
        records: vec![],
        scores: vec![],
        lexical,
        lists_read: usize::from(seed.is_some()),
    };
    let mut decoded = 0;
    // One owner can use three sandbox slots. Preserve route order even when
    // slower storage reads finish last, and drop outstanding work on error.
    let mut pending = futures_util::stream::FuturesOrdered::new();
    let mut routes = routes.into_iter();
    loop {
        while pending.len() < 3 {
            let Some(route) = routes.next() else { break };
            let cached = seed.take_if(|(list, _)| std::ptr::eq(*list, route.list));
            let read = cached.is_none().then(|| fetch(route));
            pending.push_back(async move {
                let (block, extra) = match (cached, read) {
                    (Some((_, block)), _) => (block, 0),
                    (_, Some(read)) => (read.await?, 1),
                    _ => return Err(Problem::from(Error::Invalid)),
                };
                Ok((route, block, extra))
            });
        }
        let Some(entry) = pending.next().await else {
            break;
        };
        let (route, block, extra) = entry?;
        result.lists_read += extra;
        if route.list.rows.len() != block.batch.num_rows() {
            return Err(Error::Invalid.into());
        }
        decoded += block.decoded;
        if decoded > MAX_TOTAL as usize {
            return Err(Problem::Budget);
        }
        result.ordinals.extend(route.indices());
        result.records.extend(block.records);
        result.batches.push(block.batch);
    }
    Ok(result)
}

fn rank(
    repository: uuid::Uuid,
    request: Request,
    spec: SearchSpec,
    selected: Candidates,
    generation: Option<u64>,
) -> Result<Vec<u8>, Problem> {
    let Candidates {
        query,
        selection,
        total,
        ordinals,
        batches,
        records,
        lists_read,
        scores,
        lexical,
    } = selected;
    let columns = request.columns.as_ref().unwrap_or(&spec.columns);
    // Exact judgment queries include every list, even outside the filter.
    if let Some(column) = request.unique_key.as_deref()
        && (records.len() as u64 != total || !unique_keys(&records, column))
    {
        return Err(input("Expected a unique integer or non-empty text key"));
    }
    let exclude = match &request.query {
        QueryInput::Row { row_idx } => Some(*row_idx as usize),
        _ => None,
    };
    let mut hits = Vec::new();
    let mut rows = records.into_iter().enumerate();
    for (leaf, batch) in batches.iter().enumerate() {
        for offset in 0..batch.num_rows() {
            let (i, row) = rows.next().ok_or(Error::Invalid)?;
            if Some(ordinals[i]) == exclude || !rows::matches_row(&row, &selection) {
                continue;
            }
            if query.is_empty() {
                if let Some(score) = lexical.get(&ordinals[i]) {
                    hits.push((-*score, i, row));
                }
                continue;
            }
            // Failed or incomplete peer work is retried once, locally, from the
            // same verified batch. Never merge a partial list.
            let score = match scores.get(leaf).and_then(Option::as_ref) {
                Some(values) => *values.get(offset).ok_or(Error::Invalid)?,
                None => distance(&spec.metric, &query, vector(batch, offset)?),
            };
            hits.push((score, i, row));
        }
    }
    // Arrow projection uses compact positions. JSON, exclusion and ties use
    // the original split ordinals even after a subset of lists was loaded.
    hits.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(ordinals[a.1].cmp(&ordinals[b.1])));

    if let Some(text) = request.lexical() {
        hybrid::fuse(&mut hits, &ordinals, &lexical, text, request.text.is_some());
    }
    let candidates = hits.len();
    if let QueryInput::Namespace { offset, .. } = request.query {
        let start = offset.min(hits.len());
        let end = (start + request.k).min(hits.len());
        return remote::encode(columns, &batches, &hits[start..end]);
    }
    hits.truncate(request.k);
    for (_, _, row) in &mut hits {
        row.as_object_mut()
            .ok_or(Error::Invalid)?
            .retain(|name, _| columns.contains(name));
    }
    let rows: Vec<_> = hits
        .into_iter()
        .map(|(distance, i, row)| json!({"row_idx":ordinals[i],"distance":distance,"row":row}))
        .collect();
    let mut result = json!({
        "commit":request.rev, "config":request.config, "split":request.split,
        "spec":request.spec, "mode":"exact", "search":spec, "rows":rows
    });
    if let Some(text) = request.lexical() {
        result["mode"] = json!(if request.text.is_some() {
            "rrf-60-v1"
        } else {
            "bm25"
        });
        result["reranker"] = json!(text.reranker);
        result["lists_read"] = json!(lists_read);
    }
    if let Some(generation) = generation {
        result["repository"] = json!(repository);
        result["generation"] = json!(generation);
        result["release"] = json!(request.release);
        result["peer_lists"] = json!(scores.iter().flatten().count());
    }
    if let Some(probes) = request.nprobes {
        result["mode"] = json!("ivf_flat");
        result["nprobes"] = json!(probes);
        result["candidates"] = json!(candidates);
        result["indexed_rows"] = json!(total);
        result["lists_read"] = json!(lists_read);
    }
    if let Some(column) = request.unique_key {
        result["unique_key"] = json!({"column":column, "rows":total, "repository":repository});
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
