use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    middleware,
    routing::get,
};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    checks::{CheckConclusion, CheckStatus, check_conclusion, check_status},
    pulls, statuses,
};
use crate::{
    app::{self, Error, Result},
    auth::Principal,
    cells::repository::integrations::{self as stored, Reviewer},
    repository::Repository,
    server::Server,
};

mod outbound;
#[cfg(test)]
mod outbound_tests;
pub(crate) mod pipelines;
pub(crate) use pipelines::Pipelines;
use pipelines::managed::organization;

pub(super) fn routes(server: Arc<Server>) -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/settings/integrations",
            get(settings).post(edit).layer(DefaultBodyLimit::max(2048)),
        )
        .route(
            "/api/repos/{owner}/{name}/settings/integrations/{connection}/runs",
            get(run_history),
        )
        .route(
            "/api/repos/{owner}/{name}/settings/integrations/{connection}/runs/{run}/retry",
            axum::routing::post(pipelines::retry).layer(DefaultBodyLimit::max(2048)),
        )
        .route(
            "/api/repos/{owner}/{name}/settings/integrations/configure",
            axum::routing::post(pipelines::managed::configure)
                .layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .merge(organization::routes())
        .merge(pipelines::routes())
        .merge(outbound::routes())
        .route_layer(middleware::from_fn_with_state(server, app::admit))
}

async fn connections(server: &Server, repo: &Repository) -> Result<Vec<stored::Connection>> {
    let cell = app::repository_cell(server, repo)?;
    app::query_output(
        cell.client
            .query::<stored::List>(cell.target, None, ())
            .await,
    )
}

fn admin(
    server: &Server,
    principal: &Principal,
    key: &(String, String),
) -> Result<Arc<Repository>> {
    let repo = app::repository(server, principal, key)?;
    // Integration secrets are configured only from an interactive session.
    if !(principal.has_browser_session() || principal.is_local()) || !principal.can_admin(repo.id) {
        return Err(Error::NotFound);
    }
    Ok(repo)
}

fn view(
    server: &Server,
    repo: &Repository,
    connection: &stored::Connection,
    shared: &[organization::JobOption],
) -> Value {
    let pipeline = &connection.pipeline;
    let label = if connection.organization.is_some() {
        shared
            .iter()
            .find(|job| job.matches(connection))
            .map(|job| job.label.clone())
    } else {
        connection
            .managed_label
            .clone()
            .or_else(|| server.pipelines.label(repo.id, pipeline))
    };
    json!({
        "id": connection.id, "name": connection.name, "provider": pipeline.provider,
        "credential_version": connection.credential,
        "pipeline": {
            "binding": pipeline.binding, "label":label, "organization":connection.organization,
            "reviewer": pipeline.reviewer,
        },
    })
}

async fn require_admin(server: &Server, principal: &Principal, repo: &Repository) -> Result<()> {
    if !app::membership(server, principal, repo)
        .await?
        .principal
        .can_admin(repo.id)
    {
        return Err(Error::NotFound);
    }
    Ok(())
}

async fn settings(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
) -> Result<Json<Value>> {
    let repo = admin(&server, &principal, &key)?;
    let rows = connections(&server, &repo).await?;
    require_admin(&server, &principal, &repo).await?;
    let shared = organization::options(&server, &repo).await?;
    let items = rows
        .iter()
        .map(|row| view(&server, &repo, row, &shared))
        .collect::<Vec<_>>();
    Ok(Json(
        json!({"available": shared_key(&server).is_some(), "items": items,
            "policies":stored::policies::CATALOG, "shared":shared,"pipelines": server.pipelines.options(repo.id), "reviewers": Reviewer::ALL}),
    ))
}

#[derive(Serialize)]
struct RunView {
    id: Uuid,
    updated_at_ms: u64,
    oid: String,
    build: Option<stored::pipelines::BuildId>,
    attempt: u64,
    status: CheckStatus,
    conclusion: Option<CheckConclusion>,
    details_url: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    can_retry: bool,
}

async fn run_history(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, connection)): Path<(String, String, Uuid)>,
) -> Result<Json<Vec<RunView>>> {
    let repo = admin(&server, &principal, &(owner, name))?;
    let cell = app::repository_cell(&server, &repo)?;
    let recent = app::query_output(
        cell.client
            .query::<stored::RunHistory>(cell.target, None, connection)
            .await,
    )?
    .ok_or(Error::NotFound)?;
    require_admin(&server, &principal, &repo).await?;
    let items = recent
        .into_iter()
        .map(|row| {
            Ok(RunView {
                id: row.id,
                updated_at_ms: row.updated_at_ms,
                oid: row.oid,
                build: row.build,
                attempt: row.attempt,
                status: check_status(row.status)?,
                conclusion: row.conclusion.map(check_conclusion).transpose()?,
                details_url: row.details_url,
                can_retry: row.can_retry,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Json(items))
}

pub(super) fn shared_key(server: &Server) -> Option<&[u8; 32]> {
    server.auth.as_ref()?.webhook_key()
}

async fn edit(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Json(mut change): Json<stored::Change>,
) -> Result<Json<Value>> {
    let repo = admin(&server, &principal, &key)?;
    let key = shared_key(&server);
    if key.is_none() && !matches!(&change, stored::Change::Disconnect { .. }) {
        return Err(Error::Invalid(
            "CI connections require a shared authentication state key",
        ));
    }
    require_admin(&server, &principal, &repo).await?;
    if let stored::Change::Connect { pipeline, .. } = &mut change
        && !server.pipelines.authorize(repo.id, pipeline)
    {
        return Err(Error::Invalid(
            "The server operator must authorize this pipeline",
        ));
    }
    let cell = app::repository_cell(&server, &repo)?;
    let outcome = app::command_output(
        cell.client
            .command::<stored::Edit>(cell.target, app::mutation_identity()?, change)
            .await,
    )?;
    changed(&server, &repo, outcome)
}

fn changed(server: &Server, repo: &Repository, outcome: stored::Changed) -> Result<Json<Value>> {
    let key = shared_key(server);
    match outcome {
        stored::Changed::Saved(row)
            if row.organization.is_some() || row.pipeline.provider.reads_results() =>
        {
            Ok(Json(json!({"attached":true})))
        }
        stored::Changed::Saved(row) => {
            let key = key.ok_or(Error::CellContract("CI credential root is missing"))?;
            let (ci, review) = pipelines::credentials(key, repo.id, &row)?;
            Ok(Json(json!({
                "connection":view(server, repo, &row,&[]), "ci_token":ci, "review_token":review,
            })))
        }
        stored::Changed::Disconnected => Ok(Json(json!({"disconnected":true}))),
        stored::Changed::Conflict => Err(Error::Conflict),
        stored::Changed::NotFound => Err(Error::NotFound),
        stored::Changed::AtCapacity => Err(Error::Invalid(
            "A repository can have at most 16 CI connections",
        )),
        stored::Changed::Archived => Err(Error::Archived),
    }
}
