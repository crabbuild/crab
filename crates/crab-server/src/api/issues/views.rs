use crate::{
    app::{self, Error, Result},
    auth::Principal,
    cells::{
        Address,
        directory::issue_views::{
            Collection, Input, ListViews, Outcome, ReplaceViews, Scope, Update,
        },
        repository::issues::views as shared_views,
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
        identity: app::account(&principal)?,
        repository: repo.id,
    };
    app::membership(&server, &principal, &repo).await?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let views = app::query_output(
        cells
            .query::<ListViews>(Address::Directory, None, scope)
            .await,
    )?;
    app::account(&principal)?;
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
        identity: app::account(&principal)?,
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
    app::account(&principal)?;
    app::membership(&server, &principal, &repo).await?;
    match result {
        Outcome::Saved(views) => Ok(Json(views)),
        Outcome::Conflict => Err(Error::Conflict),
    }
}

pub(super) async fn shared(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(route): Path<(String, String)>,
) -> Result<Json<Collection>> {
    let repo = app::repository(&server, &principal, &route)?;
    app::account(&principal)?;
    if principal.is_public_reader(repo.id) {
        return Err(Error::NotFound);
    }
    let cell = app::repository_cell(&server, &repo)?;
    let views = app::query_output(
        cell.client
            .query::<shared_views::List>(&cell.target, None, ())
            .await,
    )?;
    let grant = app::membership(&server, &principal, &repo).await?;
    if grant.principal.is_public_reader(repo.id) {
        return Err(Error::NotFound);
    }
    Ok(Json(views))
}

pub(super) async fn replace_shared(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(route): Path<(String, String)>,
    input: std::result::Result<Json<Update>, JsonRejection>,
) -> Result<Json<Collection>> {
    let repo = app::repository(&server, &principal, &route)?;
    app::account(&principal)?;
    let grant = app::membership(&server, &principal, &repo).await?;
    if !grant.principal.can_maintain(repo.id) {
        return Err(Error::Cell(crate::cells::Error::AccessDenied));
    }
    let Json(update) = input.map_err(Error::Body)?;
    update.validate().map_err(Error::Invalid)?;
    let cell = app::repository_cell(&server, &repo)?;
    let result = app::command_output(
        cell.client
            .command::<shared_views::Replace>(&cell.target, app::mutation_identity()?, update)
            .await,
    )?;
    let grant = app::membership(&server, &principal, &repo).await?;
    if !grant.principal.can_maintain(repo.id) {
        return Err(Error::Cell(crate::cells::Error::AccessDenied));
    }
    match result {
        Some(Outcome::Saved(views)) => Ok(Json(views)),
        Some(Outcome::Conflict) => Err(Error::Conflict),
        None => Err(Error::Archived),
    }
}

#[cfg(test)]
#[path = "views_tests.rs"]
mod tests;
