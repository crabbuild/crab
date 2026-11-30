use crate::{
    app::{self, Error, Result},
    auth::Principal,
    cells::{
        Address,
        directory::issue_views::{
            Collection, Input, ListViews, Outcome, ReplaceViews, Scope, Update,
        },
    },
    server::Server,
};
use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
};
use std::sync::Arc;

pub(super) async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(route): Path<(String, String)>,
) -> Result<Json<Collection>> {
    let repo = app::repository(&server, &principal, &route)?;
    let scope = Scope {
        account: app::registered_account(&server, &principal).await?,
        repository: repo.id,
    };
    app::membership(&server, &principal, &repo).await?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let views = app::query_output(
        cells
            .query::<ListViews>(Address::Directory, None, scope)
            .await,
    )?;
    app::registered_account(&server, &principal).await?;
    app::membership(&server, &principal, &repo).await?;
    Ok(Json(views))
}
pub(super) async fn replace(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(route): Path<(String, String)>,
    input: std::result::Result<Json<Update>, JsonRejection>,
) -> Result<Json<Collection>> {
    let repo = app::repository(&server, &principal, &route)?;
    let scope = Scope {
        account: app::registered_account(&server, &principal).await?,
        repository: repo.id,
    };
    app::membership(&server, &principal, &repo).await?;
    let Json(update) = input.map_err(Error::Body)?;
    update.validate().map_err(Error::Invalid)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let result = app::command_output(
        cells
            .command::<ReplaceViews>(
                Address::Directory,
                app::mutation_identity()?,
                Input { scope, update },
            )
            .await,
    )?;
    app::registered_account(&server, &principal).await?;
    app::membership(&server, &principal, &repo).await?;
    match result {
        Outcome::Saved(views) => Ok(Json(views)),
        Outcome::Conflict => Err(Error::Conflict),
    }
}

#[cfg(test)]
mod tests;
