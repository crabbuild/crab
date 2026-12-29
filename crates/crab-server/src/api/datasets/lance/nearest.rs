//! Native retrieval over a Git-pinned table, optionally replayed against a PR base.
use super::*;
use axum::{extract::DefaultBodyLimit, routing::post};

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new().route(
        "/api/repos/{owner}/{name}/datasets/lance/nearest",
        post(nearest).layer(DefaultBodyLimit::max(128 << 10)),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    target: index::Selector,
    base: Option<String>,
    field: String,
    key: String,
    vector: Vec<f32>,
    k: usize,
}

#[derive(Deserialize, Serialize)]
struct Ranking {
    metric: String,
    probes: usize,
    partitions: usize,
    key_type: String,
    indexed_fragments: usize,
    fragments: usize,
    hits: Vec<Hit>,
}

#[derive(Deserialize, Serialize)]
struct Hit {
    key: String,
    row_idx: Option<u64>,
    distance: f32,
}

#[derive(Serialize)]
struct Snapshot {
    commit: String,
    rows: u64,
    table_version: String,
    ranking: Ranking,
}

async fn nearest(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Json(request): Json<Request>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    let Request {
        mut target,
        base,
        field,
        key,
        vector,
        k,
    } = request;
    if !(1..=100).contains(&k)
        || !(1..=4096).contains(&vector.len())
        || !vector.iter().all(|x| x.is_finite())
        || field == key
        || [&field, &key].iter().any(|name| {
            name.is_empty()
                || name.len() > 256
                || name.starts_with('_')
                || name.contains(['.', '`'])
                || name.chars().any(char::is_control)
        })
    {
        return Err(input(
            "Use distinct top-level columns, 1–4096 finite components and 1–100 results",
        ));
    }
    let admission = read_admission::acquire_metadata(&server).map_err(|_| Problem::Busy)?;
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let review = base.is_some();
    let payload =
        serde_json::to_vec(&json!({"field":field,"key":key,"vector":vector,"k":k,"review":review}))
            .map_err(Error::from)?;
    let response = tokio::time::timeout(DEADLINE, async {
        let search = async |selector: &index::Selector| -> Result<Snapshot, Problem> {
            let (binding, data) = index::resolve_open(&server, &repo, selector, &cancel).await?;
            let result = async {
                let table = data.lance(&binding).ok_or(Problem::Capability)?;
                let (rows, bytes) = run(
                    &server,
                    &principal,
                    &repo,
                    &data,
                    table,
                    &cancel,
                    Scan::Nearest(&payload),
                )
                .await?;
                let ranking: Ranking = serde_json::from_slice(&bytes).map_err(Error::from)?;
                let mut keys = HashSet::new();
                if ranking.hits.len() > k
                    || !(1..=ranking.partitions.min(32)).contains(&ranking.probes)
                    || ranking.indexed_fragments == 0
                    || ranking.indexed_fragments > ranking.fragments
                    || ranking.hits.iter().any(|hit| {
                        hit.row_idx.is_some() != review
                            || hit.row_idx.is_some_and(|idx| idx >= rows)
                            || (review && !keys.insert(&hit.key))
                    })
                {
                    return Err(Error::Invalid.into());
                }
                Ok(Snapshot {
                    commit: binding.commit.to_string(),
                    rows,
                    table_version: table.table_version.clone(),
                    ranking,
                })
            }
            .await;
            data.operation.finish(Ok(())).await?;
            result
        };
        let head = search(&target).await?;
        let baseline = if let Some(rev) = base {
            target.rev = rev;
            let previous = search(&target).await?;
            if previous.ranking.metric != head.ranking.metric
                || previous.ranking.key_type != head.ranking.key_type
            {
                return Err(input(
                    "Compare snapshots with the same index metric and key type",
                ));
            }
            Some(previous)
        } else {
            None
        };
        app::membership(&server, &principal, &repo).await?;
        Ok(no_store(Json(json!({"repository":repo.id,"config":target.config,"split":target.split,"base":baseline,"head":head}))))
    })
    .await
    .map_err(|_| Problem::Timeout)??;
    Ok(read_admission::retain(response, admission))
}
