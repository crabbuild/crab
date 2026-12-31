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
    cells::{directory::IdentityKey, repository::stars},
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
    let actor = principal.identity().map(|actor| IdentityKey {
        issuer: actor.issuer,
        subject: actor.subject,
    });
    let has_actor = actor.is_some();
    let cell = app::repository_cell(&server, &repo)?;
    let summary = app::query_output(
        cell.client
            .query::<stars::Get>(&cell.target, None, actor)
            .await,
    )?;
    app::membership(&server, &principal, &repo).await?;
    if has_actor && principal.identity().is_none() {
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
    app::membership(&server, &principal, &repo).await?;
    let actor = app::account(&principal)?;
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
#[path = "stars_tests.rs"]
mod tests;
