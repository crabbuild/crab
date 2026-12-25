mod actions;
mod activity;
mod archive;
pub(crate) mod artifact_content;
pub(crate) mod asset_transfer;
mod assignees;
mod branches;
pub(crate) mod catalog;
pub(crate) use catalog::{HubInitialAttributes, initialize_hub_repository};
mod catalog_browse;
mod checks;
mod comment_visibility;
mod contents;
mod conversation;
mod dataset_timing;
pub(crate) mod datasets;
pub(crate) mod discussion_attachments;
mod discussion_bulk;
mod discussion_creation;
mod discussion_lock;
mod discussion_search;
mod discussion_state;
mod discussion_target;
mod duplicates;
mod edit_history;
mod fork_sync;
mod issue_dependencies;
mod issues;
mod labels;
mod links;
mod members;
mod milestones;
mod notifications;
mod organizations;
mod packages;
mod personal_work;
mod profiles;
mod projects;
mod pulls;
mod reactions;
mod releases;
pub(crate) use releases::asset_path as release_asset_path;
mod repository_deletion;
mod repository_metadata;
mod repository_name;
mod repository_transfer;
mod repository_visibility;
mod results;
mod rulesets;
mod stars;
mod statuses;
mod write;

#[cfg(test)]
mod contracts;

mod code_search;
mod community_defaults;
mod integrations;
mod query;
pub(crate) mod read_admission;
mod representation;
mod response_json;
pub(crate) mod revalidation;
pub(crate) use actions::{scheduled, settle_capture as settle_action_capture};
pub(crate) use branches::branch_ref;
pub(crate) use integrations::{Pipelines, pipelines};
pub(crate) use pulls::action_merge;
pub(crate) use pulls::authorize_merge_publication;
pub(crate) use pulls::authorize_suggestion_publication;
pub(crate) use pulls::{
    authorize_branch_update, authorize_merge_candidate, authorize_pull_branch, auto_merge,
    stacked_pulls,
};
pub(crate) use query::comparison_blobs;
use query::execute;
use representation::{asset_response, commit_json, decode_hex};
pub(crate) use representation::{decode_cursor, display_path, encode_cursor, encode_hex};

use std::sync::Arc;
use std::time::Instant;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use crab_remote_git::{
    Blob, CorruptionStage, Error, GitPath, PageRequest, Revision, RevisionError,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    auth::Principal,
    repository::projection,
    repository::{MaintenanceSchedule, MaintenanceTrigger},
    server::Server,
};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Action {
    Refs,
    Commit,
    Commits,
    Tree,
    #[serde(rename = "tree-attribution")]
    TreeAttribution,
    Search,
    Blob,
    Asset,
    File,
    #[serde(rename = "file-preview")]
    FilePreview,
    Changes,
    Diff,
    Blame,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttributionSource<'a> {
    Projected(&'a str),
    Canonical,
    Indexing,
}

fn attribution_source<'a>(
    source: &'a crate::cells::repository::projection::SourceIdentity,
    state: &crate::cells::repository::projection::ProjectionStateView,
    path_state_available: bool,
) -> AttributionSource<'a> {
    if state.source_token.as_deref() == Some(source.source_token.as_str()) {
        AttributionSource::Projected(&source.source_token)
    } else if source.path_state_hash.is_some() && path_state_available {
        AttributionSource::Canonical
    } else {
        AttributionSource::Indexing
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Parameters {
    rev: Option<String>,
    base: Option<String>,
    path: Option<String>,
    path_hex: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
    q: Option<String>,
    merge_base: bool,
    upstream: Option<uuid::Uuid>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ApiError {
    #[error("{0}")]
    Input(&'static str),
    #[error("remote Git operation failed")]
    Remote(#[from] Error),
    #[error("repository service failed")]
    Service(#[from] crate::Error),
    #[error("JSON response encoding failed")]
    Json(#[from] serde_json::Error),
    #[error("stored file read failed")]
    Artifact(#[from] crab_read::ReadError),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if let Self::Service(crate::Error::Maintenance(error)) = &self {
            tracing::error!(error = ?error, "repository maintenance request failed");
        }
        if let Self::Service(crate::Error::Worker(error)) = &self {
            tracing::error!(error = %error, "repository maintenance task failed");
        }
        if let Self::Service(crate::Error::RepositoryOwner(error)) = &self {
            tracing::warn!(?error, "repository owner could not be reached");
        }
        let (status, code, message) = match &self {
            Self::Input(message) => (StatusCode::BAD_REQUEST, "invalid_request", *message),
            Self::Remote(error) | Self::Service(crate::Error::Remote(error)) => {
                match revalidation::shared_cause(error) {
                    Error::EmptyRepository => (
                        StatusCode::NOT_FOUND,
                        "empty_repository",
                        "This repository has no commits yet",
                    ),
                    Error::PathNotFound
                    | Error::SnapshotUnavailable
                    | Error::Revision {
                        reason: RevisionError::NotFound | RevisionError::NotReachable,
                    } => (
                        StatusCode::NOT_FOUND,
                        "not_found",
                        "The requested path or revision is not available",
                    ),
                    Error::Revision {
                        reason: RevisionError::NoMergeBase,
                    } => (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "no_merge_base",
                        "The selected branches do not share a Git ancestor",
                    ),
                    Error::InvalidCursor { .. } => (
                        StatusCode::CONFLICT,
                        "stale_cursor",
                        "This page has changed. Reload the first page to continue",
                    ),
                    Error::InvalidPath { .. }
                    | Error::InvalidLimit { .. }
                    | Error::Revision { .. }
                    | Error::EntryNotBlob { .. }
                    | Error::PathComponentNotTree { .. } => (
                        StatusCode::BAD_REQUEST,
                        "invalid_request",
                        "Invalid path, revision, or entry kind",
                    ),
                    Error::BlameUnsupported { .. } => (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "blame_unsupported",
                        "Blame requires an ordinary UTF-8 text file",
                    ),
                    Error::LimitExceeded { .. } => (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "read_limit",
                        "This request exceeds the repository read budget",
                    ),
                    Error::Timeout { .. } => (
                        StatusCode::GATEWAY_TIMEOUT,
                        "timeout",
                        "The repository read timed out. Try a smaller request",
                    ),
                    Error::Cancelled => (
                        StatusCode::SERVICE_UNAVAILABLE,
                        "cancelled",
                        "The read was cancelled",
                    ),
                    Error::RepositoryIndexing { .. } | Error::PathStateIndexing { .. } => (
                        StatusCode::SERVICE_UNAVAILABLE,
                        "indexing",
                        "Repository metadata is still being indexed. Retry shortly",
                    ),
                    Error::Corrupt {
                        stage: CorruptionStage::PathState,
                    } => (
                        StatusCode::SERVICE_UNAVAILABLE,
                        "path_state_corrupt",
                        "Repository attribution metadata is being rebuilt. Retry shortly",
                    ),
                    _ => (
                        StatusCode::BAD_GATEWAY,
                        "remote_read",
                        "Repository data could not be read. Check storage and repository health",
                    ),
                }
            }
            Self::Service(crate::Error::BrowseIndexes(_)) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "path_state_corrupt",
                "Repository attribution metadata is being rebuilt. Retry shortly",
            ),
            Self::Service(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "indexing_failed",
                "Repository indexing could not finish. Check storage permissions and server logs, then retry",
            ),
            Self::Json(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "encoding",
                "The response could not be encoded",
            ),
            Self::Artifact(error) => {
                tracing::warn!(?error, "stored file read failed");
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "artifact_unavailable",
                    "The stored file could not be read. Check repository storage and retry",
                )
            }
        };
        (
            status,
            Json(json!({"error": {"code": code, "message": message}})),
        )
            .into_response()
    }
}

enum Payload {
    Json(Value),
    Asset(Blob),
    Blame(crab_remote_git::SharedBlame, u64),
    Response(Response, std::time::Duration),
}

/// How long the browser's first root attribution request waits for the page
/// that this server's running build publishes. Pages arrive seconds after an
/// import; a build that takes longer leaves the request on the 202 retry.
const FIRST_PAGE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

pub(crate) async fn read(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, action)): Path<(String, String, Action)>,
    Query(params): Query<Parameters>,
    headers: HeaderMap,
) -> Response {
    let Some(entry) = server
        .repositories
        .get(&(owner, name))
        .filter(|entry| principal.can_read(entry.id))
    else {
        return (
            StatusCode::NOT_FOUND,
            Json(
                json!({"error": {"code":"repository_not_found", "message":"Repository not found"}}),
            ),
        )
            .into_response();
    };
    let (response, building) =
        read_once(&server, &principal, &entry, action, &params, &headers).await;
    let Some(mut building) = building else {
        return response;
    };
    // The 202 holds this attempt's read admission, so waiting holds none.
    drop(response);
    tokio::select! {
        () = server.cancellation.cancelled() => return indexing(),
        _ = tokio::time::timeout(FIRST_PAGE_WAIT, building.changed()) => {}
    }
    read_once(&server, &principal, &entry, action, &params, &headers)
        .await
        .0
}

/// Runs one admitted read. A first-page request that finds this server's
/// build running also returns a receiver that wakes when the build publishes.
async fn read_once(
    server: &Arc<Server>,
    principal: &Principal,
    entry: &Arc<crate::repository::Repository>,
    action: Action,
    params: &Parameters,
    headers: &HeaderMap,
) -> (Response, Option<tokio::sync::watch::Receiver<u64>>) {
    let started = Instant::now();
    let Ok(admission) = read_admission::acquire(server, action) else {
        return (read_admission::busy(), None);
    };
    let cancellation = server.cancellation.child_token();
    let _cancel_on_drop = cancellation.clone().drop_guard();
    let mut open_ms = 0.0;
    let mut read_ms = 0.0;
    let mut encode_ms = 0.0;
    let mut generation = None;
    let mut building = None;
    let result = async {
        let limit = params.limit.unwrap_or(100);
        if !(1..=200).contains(&limit) {
            return Err(ApiError::Input("limit must be between 1 and 200"));
        }
        let path = match (&params.path, &params.path_hex) {
            (Some(_), Some(_)) => return Err(ApiError::Input("use path or path_hex, not both")),
            (_, Some(value)) => GitPath::new(decode_hex(value)?)?,
            (Some(value), _) => GitPath::new(value.as_bytes().to_vec())?,
            _ => GitPath::root(),
        };
        if params.base.is_some() && !path.is_root() && matches!(action, Action::Commits) {
            return Err(ApiError::Input("base cannot be combined with path history"));
        }
        let cursor = params
            .cursor
            .as_deref()
            .map(|value| decode_cursor(&server.cursor_key, entry.id, value))
            .transpose()?;
        let page = PageRequest::new(limit, cursor)?;
        let search_query = if matches!(action, Action::Search) {
            let query = params
                .q
                .as_deref()
                .map(str::trim)
                .filter(|query| !query.is_empty())
                .ok_or(ApiError::Input("q must contain a file name or path"))?;
            if query.chars().count() > 128 || query.chars().any(char::is_control) {
                return Err(ApiError::Input(
                    "q must contain at most 128 non-control characters",
                ));
            }
            Some(query)
        } else {
            None
        };
        if params.merge_base
            && (!matches!(action, Action::Changes | Action::Diff) || params.base.is_none())
        {
            return Err(ApiError::Input(
                "Merge-base comparison requires an explicit base revision",
            ));
        }
        let upstream = if let Some(id) = params.upstream {
            let branch = |value: Option<&str>| {
                value.and_then(|value| {
                    value
                        .strip_prefix("refs/heads/")
                        .and_then(|short| branches::branch_ref(short).ok())
                        .filter(|branch| branch == value)
                })
            };
            let revision = |value: Option<&str>| value.is_some_and(|value| {
                matches!(Revision::parse(value), Ok(Revision::Commit(_))) || branch(Some(value)).is_some()
            });
            if !(matches!(action, Action::Changes) && params.merge_base
                    || matches!(action, Action::Commits) && path.is_root())
                || !revision(params.base.as_deref()) || !revision(params.rev.as_deref()) {
                return Err(ApiError::Input("Fork comparisons require two branch refs or commit IDs"));
            }
            let Some(source) = entry.fork_source(server).filter(|source| source.id == id) else {
                return Ok(crate::app::Error::NotFound.into_response());
            };
            if let Err(error) = crate::app::require_related_read(server, principal, entry, &source).await {
                return Ok(error.into_response());
            }
            Some(source)
        } else {
            None
        };
        // Subscribed before the probe, so a page published after it ends a wait.
        let probes = matches!(action, Action::TreeAttribution)
            .then(|| entry.browse_probes.subscribe());
        let timer = Instant::now();
        let conditional = matches!(action, Action::Blob | Action::FilePreview)
            && (headers.contains_key(axum::http::header::IF_NONE_MATCH)
                || headers.contains_key(axum::http::header::IF_RANGE));
        let opened = if conditional || params.merge_base || upstream.is_some() {
            entry.revalidate(server, &cancellation).await
        } else {
            entry.open_read(server, &cancellation).await
        };
        open_ms = timer.elapsed().as_secs_f64() * 1000.0;
        let opened = opened?;
        let repository = &opened.git;
        generation = Some(repository.generation());
        let mut first_page = None;
        let projection_source = if matches!(action, Action::TreeAttribution) {
            let (projection_source, unindexed) = if let Some(router) = server.cells() {
                // Attribution must identify the same immutable snapshot as the
                // directory reader, even if refs advance during this request.
                let source = &opened.source;
                projection::validate_source(entry, source, &cancellation).await?;
                let state = projection::state(&router, entry.id).await?;
                let attribution_source =
                    attribution_source(source, &state, repository.path_state_available());
                let ready = matches!(attribution_source, AttributionSource::Projected(_));
                let lag_generations = state
                    .generation
                    .map_or(source.manifest_generation, |generation| {
                        source.manifest_generation.saturating_sub(generation)
                    });
                server
                    .metrics
                    .update_projection_state(ready, lag_generations, 0.0, 0);
                match attribution_source {
                    AttributionSource::Projected(source_token) => {
                        (Some(source_token.to_owned()), false)
                    }
                    AttributionSource::Canonical => {
                        entry
                            .schedule_maintenance(server, MaintenanceTrigger::Repair)
                            .await?;
                        (None, false)
                    }
                    AttributionSource::Indexing => (None, true),
                }
            } else {
                (None, !repository.path_state_available())
            };
            if unindexed {
                let schedule = entry
                    .schedule_maintenance(server, MaintenanceTrigger::Repair)
                    .await?;
                // While complete attribution builds, only the default root's first
                // page can be answered early; every other request keeps the 202 contract.
                let first_page_request = path.is_root()
                    && page.after().is_none()
                    && page.limit() == crate::repository::FIRST_PAGE_ENTRIES;
                if first_page_request {
                    first_page = opened.first_page().await;
                }
                if first_page.is_none() {
                    // A build running here publishes the page seconds after an
                    // import, so the browser's first request waits for it.
                    if first_page_request
                        && matches!(
                            schedule,
                            MaintenanceSchedule::Started | MaintenanceSchedule::Running
                        )
                    {
                        building = probes;
                    }
                    return Ok(indexing());
                }
            }
            projection_source
        } else {
            None
        };
        let timer = Instant::now();
        let payload = if let Some(source) = upstream {
            server.catch_up(&source).await?;
            let opened_source = source.revalidate(server, &cancellation).await?;
            let comparison = if matches!(action, Action::Commits) {
                query::fork_commits(repository, &opened_source.git, params, &page, &cancellation).await
                    .map(|page| json!({"items":page.items.iter().map(commit_json).collect::<Vec<_>>(),
                        "next":page.next.map(|cursor| encode_cursor(&server.cursor_key, entry.id, cursor))}))
            } else {
                query::fork_comparison(repository, &opened_source.git, params, &cancellation).await
            };
            if let Err(error) = crate::app::require_related_read(server, principal, entry, &source).await {
                return Ok(error.into_response());
            }
            comparison.map(Payload::Json)
        } else {
            execute(
                server,
                repository,
                entry.id,
                action,
                params,
                path,
                page,
                search_query,
                &cancellation,
                projection_source.as_deref(),
                first_page.as_deref(),
                headers,
            )
            .await
        };
        read_ms = timer.elapsed().as_secs_f64() * 1000.0;
        let payload = payload?;
        let encoding = Instant::now();
        let bytes = match payload {
            Payload::Json(value) => {
                let bytes = serde_json::to_vec(&value);
                encode_ms = encoding.elapsed().as_secs_f64() * 1000.0;
                bytes?
            }
            Payload::Asset(blob) => return Ok(asset_response(blob)),
            Payload::Response(response, elapsed) => {
                encode_ms = elapsed.as_secs_f64() * 1000.0;
                read_ms = (read_ms - encode_ms).max(0.0);
                return Ok(response);
            }
            Payload::Blame(blame, generation) => {
                let bytes =
                    response_json::blame(&server.runtime, &cancellation, blame, generation).await;
                encode_ms = encoding.elapsed().as_secs_f64() * 1000.0;
                let bytes = bytes?;
                return Ok(([("content-type", "application/json")], bytes).into_response());
            }
        };
        if bytes.len() > 8 * 1024 * 1024 {
            return Err(ApiError::Remote(Error::LimitExceeded {
                limit: "HTTP response bytes",
                actual: bytes.len() as u64,
                maximum: 8 * 1024 * 1024,
            }));
        }
        Ok(([("content-type", "application/json")], bytes).into_response())
    }
    .await;
    if matches!(
        &result,
        Err(ApiError::Remote(Error::Corrupt {
            stage: CorruptionStage::PathState,
        })) | Err(ApiError::Service(crate::Error::Remote(Error::Corrupt {
            stage: CorruptionStage::PathState,
        }))) | Err(ApiError::Remote(Error::PathStateIndexing { .. }))
            | Err(ApiError::Service(crate::Error::BrowseIndexes(_)))
    ) && let Err(error) = entry
        .schedule_maintenance(server, MaintenanceTrigger::Repair)
        .await
    {
        tracing::warn!(error = %error, "failed to schedule path-state repair");
    }
    let response = match result {
        Ok(value) => value,
        Err(error) => error.into_response(),
    };
    let response = read_admission::retain(response, admission);
    let total = started.elapsed().as_secs_f64() * 1000.0;
    let response = (
        [
            (
                "server-timing",
                format!(
                    "open;dur={open_ms:.3}, read;dur={read_ms:.3}, encode;dur={encode_ms:.3}, total;dur={total:.3}"
                ),
            ),
            (
                "x-crab-generation",
                generation
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
            ),
        ],
        response,
    )
        .into_response();
    (response, building)
}

/// Attribution is still building for this request; the browser retries.
fn indexing() -> Response {
    (
        StatusCode::ACCEPTED,
        [("retry-after", "2")],
        Json(json!({"state":"indexing", "retry_after_ms": 2000})),
    )
        .into_response()
}

pub(crate) fn routes(server: Arc<Server>) -> axum::Router<Arc<Server>> {
    let core = axum::Router::new()
        .merge(profiles::routes(Arc::clone(&server)))
        .merge(notifications::routes(Arc::clone(&server)))
        .merge(stars::routes(Arc::clone(&server)))
        .merge(organizations::routes(Arc::clone(&server)))
        .merge(members::routes())
        .merge(milestones::routes(Arc::clone(&server)))
        .merge(activity::routes(Arc::clone(&server)))
        .merge(integrations::routes(Arc::clone(&server)))
        .merge(crate::auth::deploy_tokens::routes(Arc::clone(&server)))
        .merge(conversation::routes(Arc::clone(&server)))
        .merge(datasets::routes())
        .merge(discussion_lock::routes(Arc::clone(&server)))
        .merge(edit_history::routes(Arc::clone(&server)))
        .merge(duplicates::routes(Arc::clone(&server)))
        .merge(issue_dependencies::routes(Arc::clone(&server)))
        .merge(comment_visibility::routes(Arc::clone(&server)))
        .merge(discussion_state::routes(Arc::clone(&server)))
        .merge(discussion_bulk::routes(Arc::clone(&server)))
        .merge(discussion_attachments::routes())
        .merge(links::routes(Arc::clone(&server)))
        .merge(projects::routes(Arc::clone(&server)))
        .merge(results::routes(Arc::clone(&server)))
        .merge(reactions::routes(Arc::clone(&server)))
        .merge(assignees::routes(Arc::clone(&server)))
        .merge(branches::routes())
        .merge(fork_sync::routes(Arc::clone(&server)))
        .merge(rulesets::routes())
        .merge(organizations::properties::repository_routes())
        .merge(checks::routes(Arc::clone(&server)))
        .merge(contents::routes())
        .merge(issues::routes(Arc::clone(&server)))
        .merge(discussion_search::routes(Arc::clone(&server)))
        .merge(labels::routes(Arc::clone(&server)))
        .merge(releases::routes(Arc::clone(&server)))
        .merge(pulls::routes(Arc::clone(&server)))
        .merge(statuses::routes(Arc::clone(&server)))
        .route(
            "/api/repos/{owner}/{name}/actions/workflows/{workflow}/plan",
            axum::routing::post(actions::preview)
                .layer(axum::extract::DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/repos/{owner}/{name}/actions/workflows/{workflow}/dispatch",
            axum::routing::post(actions::dispatch)
                .layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/repos/{owner}/{name}/actions/submissions/{submission}",
            axum::routing::get(actions::receipt),
        )
        .route(
            "/api/repos/{owner}/{name}/actions/runs/{run}/rerun",
            axum::routing::post(actions::rerun).layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/repos/{owner}/{name}/actions/runs/{run}/cancel",
            axum::routing::post(actions::cancel),
        )
        .route(
            "/api/repos/{owner}/{name}/actions/runs/{run}/artifacts/{artifact}",
            axum::routing::get(actions::artifact),
        )
        .route(
            "/api/repos/{owner}/{name}/actions/runs/{run}/jobs/{job}/logs",
            axum::routing::get(actions::logs),
        )
        .route(
            "/api/repos/{owner}/{name}/actions/runs",
            axum::routing::get(actions::history),
        )
        .route(
            "/api/repos/{owner}/{name}/actions/skipped",
            axum::routing::get(actions::skipped),
        )
        .route(
            "/api/repos/{owner}/{name}/actions/caches",
            axum::routing::get(actions::caches),
        )
        .route(
            "/api/repos/{owner}/{name}/actions/caches/{cache}",
            axum::routing::delete(actions::remove_cache),
        )
        .route(
            "/api/repos/{owner}/{name}/actions/runs/{run}",
            axum::routing::get(actions::run),
        )
        .route(
            "/api/repos/{owner}/{name}/actions/workflows",
            axum::routing::get(actions::workflows),
        )
        .route(
            "/api/repos/{owner}/{name}/code-search",
            axum::routing::get(code_search::search),
        )
        .route(
            "/api/code-search",
            axum::routing::get(code_search::workspace::search),
        )
        .route(
            "/api/personal-work",
            axum::routing::get(personal_work::list),
        )
        .route(
            "/api/discussion-search",
            axum::routing::get(personal_work::search),
        )
        .route("/api/repos", axum::routing::get(catalog::list))
        .merge(catalog::namespace_routes(Arc::clone(&server)))
        .merge(repository_metadata::routes(Arc::clone(&server)))
        .merge(repository_name::routes(Arc::clone(&server)))
        .merge(repository_transfer::routes(Arc::clone(&server)))
        .merge(repository_deletion::routes(Arc::clone(&server)))
        .merge(repository_visibility::routes(Arc::clone(&server)))
        .route(
            "/api/repos/{owner}/{name}/archive",
            axum::routing::get(archive::download),
        )
        .route(
            "/downloads/{delivery}/{repository}/{epoch}/{commit}/{path_hex}",
            axum::routing::get(artifact_content::serve),
        )
        .route(
            "/api/repos/{owner}/{name}/lfs-content",
            axum::routing::get(artifact_content::download)
                .layer(Extension(artifact_content::Kind::Lfs)),
        )
        .route(
            "/api/repos/{owner}/{name}/crab-content",
            axum::routing::get(artifact_content::download)
                .layer(Extension(artifact_content::Kind::Crab)),
        )
        .route(
            "/api/repos/{owner}/{name}/{action}",
            axum::routing::get(read),
        );
    if server.billing.is_some() {
        return core;
    }
    core.merge(packages::routes(server))
        .merge(crate::iceberg::browser::routes())
        .merge(crate::iceberg::maintenance::routes())
}

#[cfg(test)]
mod tests;
