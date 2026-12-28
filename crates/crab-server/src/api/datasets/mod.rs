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
pub(crate) mod hub;
mod index;
pub(super) mod jobs;
mod queries;
mod rows;
mod sharded;
pub(crate) use index::{Error as IndexError, Feature, Features, IndexService, run};
// Hub router tests prepare Splits the way the worker does.
#[cfg(test)]
pub(crate) use index::prepare_due;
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
    #[serde(skip)]
    readme: Option<String>,
    version: u64,
    card: Option<String>,
    configurations: Vec<Configuration>,
}

#[derive(Deserialize)]
pub(crate) struct Configuration {
    pub(crate) name: String,
    /// Builder_Options with the Dataset_Card keys. Manifests may omit them.
    #[serde(default)]
    options: serde_yaml::Mapping,
    pub(crate) splits: Vec<Split>,
}

#[derive(Deserialize)]
pub(crate) struct Split {
    pub(crate) name: String,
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
pub(crate) enum Problem {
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
    #[error(transparent)]
    Builder(#[from] index::OptionError),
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
            Self::Unsupported | Self::Index(index::Error::Features(_)) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_dataset_format",
            ),
            Self::Capability | Self::Builder(_) => (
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
                            // HF patterns preserve repeated matches in order.
                            // Only a hand-authored Crab manifest requires distinct paths.
                            || (matches!(manifest.definition, Definition::Manifest)
                                && files.iter().collect::<HashSet<_>>().len() != files.len())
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

    fn builders(&self) -> Vec<&'static str> {
        self.configurations
            .iter()
            .flat_map(|config| &config.splits)
            .filter_map(|split| match &split.source {
                Source::Inventory(_) => Some("parquet"),
                Source::Inline(inline) => {
                    index::format(&inline.files)
                        .ok()
                        .map(|(format, _)| match format {
                            index::Format::Parquet => "parquet",
                            index::Format::Delimited(_) => "csv",
                            index::Format::Json | index::Format::JsonLines => "json",
                            index::Format::Text => "text",
                            index::Format::Arrow => "arrow",
                        })
                }
            })
            .collect()
    }

    fn tags(&self) -> Vec<String> {
        crate::huggingface::card::discovery_tags(self.readme.as_deref(), &self.builders())
    }

    fn splits(&self) -> impl Iterator<Item = SplitView<'_>> {
        self.configurations.iter().flat_map(|config| {
            // Splits with unsupported options stay listed without the viewer, so
            // the worker never admits them and selection reports the key.
            let options = index::Options::parse(&config.options);
            config.splits.iter().map(move |split| {
                let (files, inventory) = match &split.source {
                    Source::Inline(inline) => (inline.files.as_slice(), None),
                    Source::Inventory(declaration) => (&[][..], Some(declaration)),
                };
                let format = if inventory.is_some() {
                    Some(index::Format::Parquet)
                } else {
                    index::format(files).ok().map(|(format, _)| format)
                };
                SplitView {
                    config: &config.name,
                    split: &split.name,
                    viewer: format.is_some()
                        && options
                            .as_ref()
                            .is_ok_and(|o| o.validate_source(format).is_ok()),
                    format,
                    files,
                    sharded: inventory.map(|_| true),
                    inventory,
                    options: &config.options,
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
    #[serde(skip_serializing)]
    format: Option<index::Format>,
    files: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    sharded: Option<bool>,
    #[serde(skip_serializing)]
    inventory: Option<&'a sharded::Declaration>,
    #[serde(skip_serializing)]
    options: &'a serde_yaml::Mapping,
}

impl SplitView<'_> {
    fn options(&self) -> Result<index::Options, Problem> {
        let options = index::Options::parse(self.options)?;
        options.validate_source(self.format)?;
        Ok(options)
    }
}

struct Dataset {
    manifest: Manifest,
    snapshot: crab_remote_git::RemoteGitSnapshot,
    operation: OperationContext,
    state_digest: String,
}

use crate::cells::repository::dataset_jobs::{self, Artifact};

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
    summary_offset: Option<usize>,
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
        if let Some(offset) = parameters.summary_offset {
            data.operation.finish(Ok(())).await?;
            let commit = data.snapshot.commit_oid();
            let splits = data
                .manifest
                .splits()
                .skip(offset)
                .take(dataset_jobs::SUMMARY_LIMIT)
                .map(|split| dataset_jobs::Split {
                    commit: commit.to_string(),
                    config: split.config.to_owned(),
                    split: split.split.to_owned(),
                })
                .collect();
            let cell = app::repository_cell(&server, &repo)?;
            let page = cell
                .client
                .query::<dataset_jobs::Summaries>(cell.target, None, (index::scope(&repo), splits))
                .await
                .map_err(app::Error::Cell)?;
            app::membership(&server, &principal, &repo).await?;
            return Ok(no_store(Json(json!({
                "commit": commit.to_string(), "offset": offset, "summaries": page.output,
            }))));
        }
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
            "tags": data.manifest.tags(),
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
    tag: Option<String>,
    q: Option<String>,
    after: Option<String>,
}

#[derive(Serialize)]
struct CatalogItem {
    tags: Vec<String>,
    id: uuid::Uuid,
    owner: String,
    name: String,
    description: String,
    commit: String,
    configurations: usize,
    splits: usize,
}

/// The root Dataset_Card and resolved layout of a pinned snapshot, for Hub
/// repository info.
pub(crate) struct Card {
    /// The root README.md, when it is an ordinary UTF-8 blob within the
    /// inline text limit.
    pub(crate) readme: Option<String>,
    /// The `datasets` builder of each resolved Split with one supported
    /// format, in layout order. `None` when no Configuration resolves.
    pub(crate) builders: Option<Vec<&'static str>>,
}

/// Reads the card and resolves the layout of `snapshot`, reading README.md
/// once. A layout the Discovery_Resolver rejects or cannot find sets
/// `builders` to `None`; storage failures return the error.
pub(crate) async fn card(
    snapshot: &crab_remote_git::RemoteGitSnapshot,
    op: &OperationContext,
) -> Result<Card, Problem> {
    let (readme, manifest) = discovery::with_card(snapshot, op).await?;
    let manifest = match manifest {
        Ok(manifest) => Some(manifest),
        Err(Problem::Manifest(_) | Problem::Card(_) | Problem::Layout(_)) => None,
        Err(problem) if missing_manifest(&problem) => None,
        Err(problem) => return Err(problem),
    };
    let builders = manifest.as_ref().map(Manifest::builders);
    Ok(Card { readme, builders })
}

pub(crate) fn missing_manifest(problem: &Problem) -> bool {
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
    if query.tag.as_ref().is_some_and(|tag| {
        tag.len() > 128 || !tag.contains(':') || tag.chars().any(char::is_control)
    }) || term.chars().count() > 200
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
                        tags: data.manifest.tags(),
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
        // Compute choices only from this authorized window. Filtering never
        // expands the scan, even when a whole page has no matches.
        let mut facets = std::collections::BTreeSet::new();
        let items: Vec<_> = checked
            .into_iter()
            .filter_map(|result| match result {
                Ok(Some(item)) => {
                    facets.extend(item.tags.iter().cloned());
                    query
                        .tag
                        .as_ref()
                        .is_none_or(|tag| item.tags.contains(tag))
                        .then_some(item)
                }
                Ok(None) => None,
                Err(_) => {
                    unavailable += 1;
                    None
                }
            })
            .collect();
        Ok::<_, Problem>(no_store(Json(
            json!({ "items": items, "facets": facets, "next": next, "unavailable": unavailable }),
        )))
    })
    .await
    .map_err(|_| Problem::Timeout)??;
    Ok(read_admission::retain(response, admission))
}
