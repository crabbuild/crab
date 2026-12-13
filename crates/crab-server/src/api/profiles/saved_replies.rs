use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    app::{self, Error, Result},
    auth::Principal,
    cells::{
        Address,
        directory::saved_replies::{
            DeleteInput, DeleteOutcome, DeleteSavedReply, ListSavedReplies, PutInput, PutOutcome,
            PutSavedReply, ReplyEdit, SavedReply,
        },
    },
    server::Server,
};

#[derive(Serialize)]
pub(super) struct Replies {
    items: Vec<SavedReply>,
}

pub(super) async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Replies>> {
    let identity = app::account(&principal)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let items = app::query_output(
        cells
            .query::<ListSavedReplies>(Address::Directory, None, identity)
            .await,
    )?;
    app::account(&principal)?;
    Ok(Json(Replies { items }))
}

pub(super) async fn put(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    input: std::result::Result<Json<ReplyEdit>, JsonRejection>,
) -> Result<Json<SavedReply>> {
    let identity = app::account(&principal)?;
    let Json(edit) = input.map_err(Error::Body)?;
    edit.validate().map_err(Error::Invalid)?;
    if id.is_nil() {
        return Err(Error::Invalid("Saved reply ID is invalid"));
    }
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let output = app::command_output(
        cells
            .command::<PutSavedReply>(
                Address::Directory,
                app::mutation_identity()?,
                PutInput { identity, id, edit },
            )
            .await,
    )?;
    app::account(&principal)?;
    match output {
        PutOutcome::Saved(reply) => Ok(Json(reply)),
        PutOutcome::Conflict => Err(Error::Conflict),
        PutOutcome::Missing => Err(Error::NotFound),
        PutOutcome::Limit => Err(Error::Invalid("An account can save up to 24 replies")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeleteRequest {
    version: u64,
}

pub(super) async fn delete(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    input: std::result::Result<Json<DeleteRequest>, JsonRejection>,
) -> Result<Json<()>> {
    let identity = app::account(&principal)?;
    let Json(input) = input.map_err(Error::Body)?;
    if id.is_nil() || !(1..=app::MAX_NUMBER).contains(&input.version) {
        return Err(Error::Invalid("Saved reply ID or version is invalid"));
    }
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let output = app::command_output(
        cells
            .command::<DeleteSavedReply>(
                Address::Directory,
                app::mutation_identity()?,
                DeleteInput {
                    identity,
                    id,
                    version: input.version,
                },
            )
            .await,
    )?;
    app::account(&principal)?;
    match output {
        DeleteOutcome::Deleted => Ok(Json(())),
        DeleteOutcome::Conflict => Err(Error::Conflict),
        DeleteOutcome::Missing => Err(Error::NotFound),
    }
}

#[cfg(test)]
#[path = "saved_replies_tests.rs"]
mod tests;
