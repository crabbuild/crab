use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    middleware,
    routing::get,
};

use crate::{
    app::{self, Error, Result},
    auth::Principal,
    cells::repository::stars,
    server::Server,
};

pub(super) fn routes(server: Arc<Server>) -> Router<Arc<Server>> {
    Router::new()
        .route("/api/repos/{owner}/{name}/star", get(read).put(set))
        .layer(DefaultBodyLimit::max(1024))
        .route_layer(middleware::from_fn_with_state(server, app::admit))
}

async fn read(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(route): Path<(String, String)>,
) -> Result<Json<stars::Summary>> {
    let repo = app::repository(&server, &principal, &route)?;
    // Public counts and GitHub metadata share this read. Qualified credentials
    // may read their choice; changing it requires an account session below.
    let current = app::membership(&server, &principal, &repo).await?;
    let actor = current.principal.account_authority();
    let cell = app::repository_cell(&server, &repo)?;
    let summary = app::query_output(
        cell.client
            .query::<stars::Get>(&cell.target, None, actor)
            .await,
    )?;
    let current = app::membership(&server, &principal, &repo).await?;
    if current.principal.account_authority() != actor {
        return Err(Error::SessionRequired);
    }
    Ok(Json(summary))
}

async fn set(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(route): Path<(String, String)>,
    Json(desired): Json<stars::Preference>,
) -> Result<Json<stars::Summary>> {
    let repo = app::repository(&server, &principal, &route)?;
    if desired.version > app::MAX_NUMBER {
        return Err(Error::Invalid("Star preference version is invalid"));
    }
    let current = app::membership(&server, &principal, &repo).await?;
    if !(current.principal.has_browser_session() || current.principal.is_local()) {
        return Err(Error::SessionRequired);
    }
    let actor = current
        .principal
        .account_authority()
        .ok_or(Error::SessionRequired)?;
    let cell = app::repository_cell(&server, &repo)?;
    app::command_output(
        cell.client
            .command::<stars::Set>(
                &cell.target,
                app::mutation_identity()?,
                stars::Change { actor, desired },
            )
            .await,
    )?
    .map(Json)
    .ok_or(Error::Conflict)
}

#[cfg(test)]
mod tests;
