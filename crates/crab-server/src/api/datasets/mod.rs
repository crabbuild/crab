use std::{collections::HashSet, sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use crab_remote_git::{
    ContentClassification, EntryKind, GitPath, OperationContext, OperationKind, Revision,
};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::{ApiError, catalog, query, read_admission, representation, revalidation};
use crate::{app, auth::Principal, repository::Repository, server::Server};

mod discovery;
mod exports;
mod external;
mod index;
pub(super) mod jobs;
mod queries;
mod rows;
mod sharded;
pub(crate) use index::{IndexService, run};
#[cfg(test)]
mod qualification;
#[cfg(test)]
mod tests;

const MANIFEST: &str = "crab-datasets.json";
const DISCOVERY_WINDOW: usize = 16;
const DEADLINE: Duration = Duration::from_secs(25);

#[derive(Default, Serialize)]
#[serde(rename_all = "lowercase")]
enum Definition {
    #[default]
    Manifest,
    Readme,
    Layout,
}

#[derive(Deserialize)]
struct Manifest {
    #[serde(skip)]
    definition: Definition,
    version: u64,
    card: Option<String>,
    configurations: Vec<Configuration>,
}

#[derive(Deserialize)]
struct Configuration {
    name: String,
    splits: Vec<Split>,
}

#[derive(Deserialize)]
struct Split {
    name: String,
    #[serde(flatten)]
    source: Source,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Source {
    Inline(Inline),
    Inventory(sharded::Declaration),
}

#[derive(Deserialize)]
struct Inline {
    files: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
enum Problem {
    #[error(transparent)]
    Api(Box<ApiError>),
    #[error(transparent)]
    Access(#[from] app::Error),
    #[error("Dataset manifest is invalid")]
    Manifest(#[source] Option<serde_json::Error>),
    #[error("Invalid README.md configs. Use config_name and data_files with split and path.")]
    Card(#[source] serde_yaml::Error),
    #[error("{0}")]
    Layout(&'static str),
    #[error("Dataset read timed out")]
    Timeout,
    #[error("Dataset page capacity is busy")]
    Busy,
    #[error("Stored dataset content could not be read")]
    Content(StatusCode),
    #[error("The selected split uses a format that requires Data Studio")]
    Unsupported,
    #[error("This dataset capability is unavailable for the selected split")]
    Capability,
    #[error("Prepare this split in Data Studio before loading its Parquet conversion")]
    ParquetPending,
    #[error("{0}")]
    Conversion(String),
    #[error("Dataset query exceeds the interactive read budget")]
    Budget,
    #[error(transparent)]
    Index(#[from] index::Error),
}

impl From<crab_remote_git::Error> for Problem {
    fn from(error: crab_remote_git::Error) -> Self {
        ApiError::from(error).into()
    }
}

impl From<crate::Error> for Problem {
    fn from(error: crate::Error) -> Self {
        ApiError::from(error).into()
    }
}

impl From<ApiError> for Problem {
    fn from(error: ApiError) -> Self {
        Self::Api(Box::new(error))
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let (status, code) = match self {
            Self::Api(error) => return (*error).into_response(),
            Self::Access(error) => return error.into_response(),
            Self::Busy => return read_admission::busy().into_response(),
            Self::Manifest(_) | Self::Layout(_) | Self::Card(_) => {
                (StatusCode::UNPROCESSABLE_ENTITY, "invalid_dataset_manifest")
            }
            Self::Unsupported => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_dataset_format",
            ),
            Self::Capability => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "dataset_capability_unavailable",
            ),
            Self::ParquetPending => (StatusCode::CONFLICT, "dataset_parquet_pending"),
            Self::Budget => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "dataset_query_budget_exceeded",
            ),
            Self::Timeout => (StatusCode::GATEWAY_TIMEOUT, "dataset_timeout"),
            Self::Index(index::Error::Input(_)) | Self::Conversion(_) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "dataset_conversion_failed",
            ),
            Self::Index(_) => (StatusCode::SERVICE_UNAVAILABLE, "dataset_index_unavailable"),
            Self::Content(status) if status.is_client_error() || status.is_server_error() => {
                (status, "dataset_content_unavailable")
            }
            Self::Content(_) => (StatusCode::BAD_GATEWAY, "dataset_content_unavailable"),
        };
        (
            status,
            Json(json!({ "error": { "code": code, "message": self.to_string() } })),
        )
            .into_response()
    }
}

fn input(message: &'static str) -> Problem {
    ApiError::Input(message).into()
}

fn dataset_path(value: &str) -> Result<GitPath, Problem> {
    if value.len() > 4096 || value.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return Err(Problem::Manifest(None));
    }
    GitPath::new(value.as_bytes().to_vec()).map_err(|_| Problem::Manifest(None))
}

fn parquet_path(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("parquet"))
}

fn names<'a>(values: impl Iterator<Item = &'a str>) -> bool {
    let mut unique = HashSet::new();
    for name in values {
        if name.is_empty()
            || name.encode_utf16().count() > 100
            || name != name.trim()
            || name.chars().any(|c| c.is_ascii_control())
            || !unique.insert(name)
        {
            return false;
        }
    }
    !unique.is_empty()
}

impl Manifest {
    fn parse(text: &str) -> Result<Self, Problem> {
        let manifest: Self =
            serde_json::from_str(text).map_err(|error| Problem::Manifest(Some(error)))?;
        manifest.validate()
    }

    fn validate(self) -> Result<Self, Problem> {
        let manifest = self;
        if !matches!(manifest.version, 1 | 2)
            || !names(
                manifest
                    .configurations
                    .iter()
                    .map(|config| config.name.as_str()),
            )
        {
            return Err(Problem::Manifest(None));
        }
        if let Some(card) = &manifest.card {
            dataset_path(card)?;
        }
        for config in &manifest.configurations {
            if !names(config.splits.iter().map(|split| split.name.as_str())) {
                return Err(Problem::Manifest(None));
            }
            for split in &config.splits {
                match &split.source {
                    Source::Inline(inline) if manifest.version == 1 => {
                        let files = &inline.files;
                        if files.is_empty()
                            || files.len() > 128
                            || files.iter().collect::<HashSet<_>>().len() != files.len()
                            || files.len() > 1 && !files.iter().all(|file| parquet_path(file))
                        {
                            return Err(Problem::Manifest(None));
                        }
                        for file in files {
                            dataset_path(file)?;
                        }
                    }
                    Source::Inventory(declaration) if manifest.version == 2 => {
                        declaration.validate()?
                    }
                    _ => return Err(Problem::Manifest(None)),
                }
            }
        }
        Ok(manifest)
    }

    fn splits(&self) -> impl Iterator<Item = SplitView<'_>> {
        self.configurations.iter().flat_map(|config| {
            config.splits.iter().map(|split| {
                let (files, inventory) = match &split.source {
                    Source::Inline(inline) => (inline.files.as_slice(), None),
                    Source::Inventory(declaration) => (&[][..], Some(declaration)),
                };
                SplitView {
                    config: &config.name,
                    split: &split.name,
                    viewer: inventory.is_some() || index::format(files).is_some(),
                    files,
                    sharded: inventory.map(|_| true),
                    inventory,
                }
            })
        })
    }
}

#[derive(Serialize)]
struct SplitView<'a> {
    config: &'a str,
    split: &'a str,
    viewer: bool,
    files: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    sharded: Option<bool>,
    #[serde(skip_serializing)]
    inventory: Option<&'a sharded::Declaration>,
}

struct Dataset {
    manifest: Manifest,
    snapshot: crab_remote_git::RemoteGitSnapshot,
    operation: OperationContext,
    state_digest: String,
}

use crate::cells::repository::dataset_jobs::Artifact;

async fn open(
    server: &Server,
    repo: &Repository,
    rev: Option<Revision>,
    cancel: &CancellationToken,
) -> Result<Dataset, Problem> {
    // Dataset responses are no-store, so every page and discovery candidate
    // shares the browse probe window instead of probing origin per request.
    open_snapshot(repo.open(server, cancel).await?, rev, cancel).await
}

async fn open_snapshot(
    opened: crate::repository::BrowseRepository,
    rev: Option<Revision>,
    cancel: &CancellationToken,
) -> Result<Dataset, Problem> {
    let git = &opened.git;
    let revision = match rev {
        Some(revision) => revision,
        None => query::revision(git, None)?,
    };
    let operation = git.operation(OperationKind::Content, cancel).await?;
    let load = async {
        let snapshot = git.snapshot(&revision, &operation).await?;
        Ok((discovery::resolve(&snapshot, &operation).await?, snapshot))
    }
    .await;
    match load {
        Ok((manifest, snapshot)) => Ok(Dataset {
            manifest,
            snapshot,
            operation,
            state_digest: opened.source.journal_state_digest,
        }),
        Err(error) => {
            operation.finish(Ok(())).await?;
            Err(error)
        }
    }
}

fn exact_revision(rev: &str) -> Result<Revision, Problem> {
    match Revision::parse(rev) {
        Ok(revision @ Revision::Commit(_)) => Ok(revision),
        _ => Err(input("rev must be a full Git commit ID")),
    }
}

fn no_store(response: impl IntoResponse) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], response).into_response()
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/repos/{owner}/{name}/datasets/sql", get(index::sql))
        .route("/api/repos/{owner}/{name}/datasets/rows", get(rows::read))
        .route(
            "/api/repos/{owner}/{name}/datasets/profile",
            get(index::read_profile),
        )
        .route(
            "/api/repos/{owner}/{name}/datasets/search",
            get(rows::search),
        )
        .route(
            "/api/repos/{owner}/{name}/datasets/filter",
            get(rows::filter),
        )
        .route_layer(axum::middleware::from_fn(
            crate::metrics::DatasetMetrics::measure_query,
        ))
        .merge(jobs::routes())
        .merge(queries::routes())
        .merge(exports::routes())
        .merge(external::routes())
        .route("/api/datasets", get(discover))
        .route("/api/repos/{owner}/{name}/datasets/splits", get(splits))
        .route(
            "/api/repos/{owner}/{name}/datasets/index",
            get(index::status),
        )
        .route(
            "/api/repos/{owner}/{name}/datasets/parquet",
            get(index::download),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevisionQuery {
    rev: String,
}

async fn splits(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Query(parameters): Query<RevisionQuery>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &key)?;
    let revision = exact_revision(&parameters.rev)?;
    let Ok(admission) = read_admission::acquire_metadata(&server) else {
        return Ok(read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let response = tokio::time::timeout(DEADLINE, async {
        let data = open(&server, &repo, Some(revision), &cancel).await?;
        let provenance = data
            .snapshot
            .entry(&dataset_path("huggingface-source.json")?, &data.operation)
            .await;
        data.operation.finish(Ok(())).await?;
        let imported = provenance?.is_some_and(|file| file.kind == EntryKind::Blob);
        app::membership(&server, &principal, &repo).await?;
        Ok::<_, Problem>(no_store(Json(json!({
            "commit": data.snapshot.commit_oid().to_string(),
            "card": data.manifest.card,
            "definition": data.manifest.definition,
            "imported": imported,
            "splits": data.manifest.splits().collect::<Vec<_>>(),
        }))))
    })
    .await
    .map_err(|_| Problem::Timeout)??;
    Ok(read_admission::retain(response, admission))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscoveryQuery {
    q: Option<String>,
    after: Option<String>,
}

#[derive(Serialize)]
struct CatalogItem {
    id: uuid::Uuid,
    owner: String,
    name: String,
    description: String,
    commit: String,
    configurations: usize,
    splits: usize,
}

fn missing_manifest(problem: &Problem) -> bool {
    let Problem::Api(api) = problem else {
        return false;
    };
    let (ApiError::Remote(error) | ApiError::Service(crate::Error::Remote(error))) = api.as_ref()
    else {
        return false;
    };
    matches!(
        revalidation::shared_cause(error),
        crab_remote_git::Error::PathNotFound | crab_remote_git::Error::EmptyRepository
    )
}

async fn discover(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<DiscoveryQuery>,
) -> Result<Response, Problem> {
    let term = query.q.as_deref().unwrap_or("").trim();
    if term.chars().count() > 200
        || term.chars().any(char::is_control)
        || query
            .after
            .as_ref()
            .is_some_and(|value| value.len() > 250 || !value.contains('/'))
    {
        return Err(input("Invalid dataset discovery query or continuation"));
    }
    let Ok(admission) = read_admission::acquire_metadata(&server) else {
        return Ok(read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let response = tokio::time::timeout(DEADLINE, async {
        let term = term.to_lowercase();
        let visible = catalog::visible_matching(&server, &principal, None, |repo| {
            let address = format!("{}/{}", repo.config.owner, repo.config.name);
            query.after.as_ref().is_none_or(|after| &address > after)
                && (address.to_lowercase().contains(&term)
                    || repo.config.description.to_lowercase().contains(&term))
        })
        .await?;
        let mut candidates: Vec<_> = visible
            .into_iter()
            .map(|row| {
                let repo = row.repository;
                (format!("{}/{}", repo.config.owner, repo.config.name), repo)
            })
            .collect();
        candidates.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        let next = (candidates.len() > DISCOVERY_WINDOW)
            .then(|| candidates[DISCOVERY_WINDOW - 1].0.clone());
        let checked = stream::iter(candidates.into_iter().take(DISCOVERY_WINDOW))
            .map(|(_, repo)| {
                let (server, cancel, principal) = (&server, &cancel, &principal);
                async move {
                    let data = match open(server, &repo, None, cancel).await {
                        Ok(data) => data,
                        Err(problem) if missing_manifest(&problem) => return Ok(None),
                        Err(problem) => return Err(problem),
                    };
                    data.operation.finish(Ok(())).await?;
                    // A grant can change while opening Git. Only return metadata
                    // after checking the current repository membership again.
                    match app::membership(server, principal, &repo).await {
                        Ok(_) => {}
                        Err(app::Error::NotFound) => return Ok(None),
                        Err(error) => return Err(error.into()),
                    }
                    Ok(Some(CatalogItem {
                        id: repo.id,
                        owner: repo.config.owner.clone(),
                        name: repo.config.name.clone(),
                        description: repo.config.description.clone(),
                        commit: data.snapshot.commit_oid().to_string(),
                        configurations: data.manifest.configurations.len(),
                        splits: data.manifest.splits().count(),
                    }))
                }
            })
            .buffered(4)
            .collect::<Vec<Result<_, Problem>>>()
            .await;
        let mut unavailable = 0;
        let items: Vec<_> = checked
            .into_iter()
            .filter_map(|result| match result {
                Ok(item) => item,
                Err(_) => {
                    unavailable += 1;
                    None
                }
            })
            .collect();
        Ok::<_, Problem>(no_store(Json(
            json!({ "items": items, "next": next, "unavailable": unavailable }),
        )))
    })
    .await
    .map_err(|_| Problem::Timeout)??;
    Ok(read_admission::retain(response, admission))
}
