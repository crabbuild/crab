use crate::cells::repository::collaboration::lifecycle::{
    LifecycleStatus, PrepareLifecycleInput, PrepareLifecycleOutcome,
};
use crate::{
    app::{self, Error, Result},
    cells::repository::agents::{InspectAdmission, SetDrain},
    cells::repository::issues::lifecycle::{GetIssueLifecycleStatus, PrepareIssueLifecycle},
    server::Server,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use std::sync::Arc;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/internal/repositories/{owner}/{name}/agent-admission",
            get(agent_admission).put(set_drain),
        )
        .route(
            "/internal/repositories/{owner}/{name}/agent-state",
            get(status::<crate::cells::repository::agents::GetState>)
                .post(prepare::<crate::cells::repository::agents::Prepare>),
        )
        .route(
            "/internal/repositories/{owner}/{name}/actions-state",
            get(status::<crate::cells::repository::actions::GetState>)
                .post(prepare::<crate::cells::repository::actions::Prepare>),
        )
        .route(
            "/internal/repositories/{owner}/{name}/file-command-state",
            get(status::<crate::cells::repository::file_commands::GetState>)
                .post(prepare::<crate::cells::repository::file_commands::Prepare>),
        )
        .route(
            "/internal/repositories/{owner}/{name}/release-asset-state",
            get(status::<crate::cells::repository::releases::asset_state::GetState>)
                .post(prepare::<crate::cells::repository::releases::asset_state::Prepare>),
        )
        .route(
            "/internal/repositories/{owner}/{name}/projection-state",
            get(status::<crate::cells::repository::projection::preparation::GetState>)
                .post(prepare::<crate::cells::repository::projection::preparation::Prepare>),
        )
        .route(
            "/internal/repositories/{owner}/{name}/project-state",
            get(status::<crate::cells::repository::projects::preparation::GetState>)
                .post(prepare::<crate::cells::repository::projects::preparation::Prepare>),
        )
        .route(
            "/internal/repositories/{owner}/{name}/issue-state",
            get(status::<GetIssueLifecycleStatus>).post(prepare::<PrepareIssueLifecycle>),
        )
        .route(
            "/internal/repositories/{owner}/{name}/pull-state",
            get(status::<crate::cells::repository::GetPullLifecycleStatus>)
                .post(prepare::<crate::cells::repository::PreparePullLifecycle>),
        )
        .route(
            "/internal/repositories/{owner}/{name}/review-state",
            get(status::<crate::cells::repository::review_dismissals::GetReviewState>)
                .post(prepare::<crate::cells::repository::review_dismissals::PrepareReviewState>),
        )
        .route(
            "/internal/repositories/{owner}/{name}/discussion-submissions/{kind}",
            get(submissions_status).post(prepare_submissions),
        )
        .layer(axum::extract::DefaultBodyLimit::max(1024))
}

async fn agent_admission(
    State(server): State<Arc<Server>>,
    Path(key): Path<(String, String)>,
) -> Result<Json<serde_json::Value>> {
    let repo = server.repositories.get(&key).ok_or(Error::NotFound)?;
    let cell = app::repository_cell(&server, &repo)?;
    let admission = app::query_output(
        cell.client
            .query::<InspectAdmission>(&cell.target, None, ())
            .await,
    )?;
    Ok(Json(
        serde_json::json!({"repository": repo.id, "owner_epoch": repo.ownership_epoch, "admission": admission}),
    ))
}

async fn set_drain(
    State(server): State<Arc<Server>>,
    Path(key): Path<(String, String)>,
    Json(input): Json<SetDrain>,
) -> Result<axum::http::StatusCode> {
    let _permit = super::admit(&server)?;
    let repo = server.repositories.get(&key).ok_or(Error::NotFound)?;
    if input.repository != repo.id || input.owner_epoch != repo.ownership_epoch {
        return Err(Error::Conflict);
    }
    let cell = app::repository_cell(&server, &repo)?;
    if !app::command_output(
        cell.client
            .command::<SetDrain>(&cell.target, app::mutation_identity()?, input)
            .await,
    )? {
        return Err(Error::Conflict);
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}

async fn status<R: crate::cells::application::Read<Input = (), Output = LifecycleStatus>>(
    State(server): State<Arc<Server>>,
    Path(key): Path<(String, String)>,
) -> Result<Json<LifecycleStatus>> {
    let repository = server.repositories.get(&key).ok_or(Error::NotFound)?;
    let cell = app::repository_cell(&server, &repository)?;
    Ok(Json(app::query_output(
        cell.client.query::<R>(&cell.target, None, ()).await,
    )?))
}

async fn prepare<
    M: crate::cells::application::Mutation<
            Input = PrepareLifecycleInput,
            Output = PrepareLifecycleOutcome,
        >,
>(
    State(server): State<Arc<Server>>,
    Path(key): Path<(String, String)>,
    Json(input): Json<PrepareLifecycleInput>,
) -> Result<Json<LifecycleStatus>> {
    let _permit = super::admit(&server)?;
    let repository = server.repositories.get(&key).ok_or(Error::NotFound)?;
    let cell = app::repository_cell(&server, &repository)?;
    match app::command_output(
        cell.client
            .command::<M>(&cell.target, app::mutation_identity()?, input)
            .await,
    )? {
        PrepareLifecycleOutcome::Applied(status) => Ok(Json(status)),
        PrepareLifecycleOutcome::Conflict(_) => Err(Error::Conflict),
    }
}

async fn submissions_status(
    State(server): State<Arc<Server>>,
    Path((owner, name, kind)): Path<(
        String,
        String,
        crate::cells::repository::collaboration::submissions::Kind,
    )>,
) -> Result<Json<LifecycleStatus>> {
    let repository = server
        .repositories
        .get(&(owner, name))
        .ok_or(Error::NotFound)?;
    let cell = app::repository_cell(&server, &repository)?;
    Ok(Json(app::query_output(
        cell.client
            .query::<crate::cells::repository::collaboration::submissions::preparation::GetPreparation>(
                &cell.target,
                None,
                kind,
            )
            .await,
    )?))
}

async fn prepare_submissions(
    State(server): State<Arc<Server>>,
    Path((owner, name, kind)): Path<(
        String,
        String,
        crate::cells::repository::collaboration::submissions::Kind,
    )>,
    Json(input): Json<PrepareLifecycleInput>,
) -> Result<Json<LifecycleStatus>> {
    let _permit = super::admit(&server)?;
    let repository = server
        .repositories
        .get(&(owner, name))
        .ok_or(Error::NotFound)?;
    let cell = app::repository_cell(&server, &repository)?;
    match app::command_output(
        cell.client
            .command::<crate::cells::repository::collaboration::submissions::preparation::Prepare>(
                &cell.target,
                app::mutation_identity()?,
                crate::cells::repository::collaboration::submissions::preparation::Input {
                    kind,
                    version: input.version,
                },
            )
            .await,
    )? {
        PrepareLifecycleOutcome::Applied(status) => Ok(Json(status)),
        PrepareLifecycleOutcome::Conflict(_) => Err(Error::Conflict),
    }
}
