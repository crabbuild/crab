#![expect(
    clippy::result_large_err,
    reason = "handlers and their helpers return rejections as ready axum responses"
)]

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    app::{self, Error},
    auth::{
        AccountState, AuthError,
        accounts::{original_source, preparation},
    },
    cells::{Address, directory::AccountsExist},
    server::Server,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Account {
    account: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    account: Uuid,
    expected_revision: u64,
    suspended: bool,
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/internal/accounts/original-source",
            get(original_source_status).put(qualify_original_source),
        )
        .route("/internal/accounts/status", post(status))
        .route("/internal/accounts/state", post(change))
        .route(
            "/internal/accounts/preparation/status",
            post(preparation_status),
        )
        .route("/internal/accounts/preparation/prepare", post(prepare))
        .route("/internal/accounts/preparation/certify", post(certify))
        .layer(DefaultBodyLimit::max(64 * 1024))
}

async fn status(
    State(server): State<Arc<Server>>,
    Json(input): Json<Account>,
) -> Result<Json<AccountState>, Response> {
    let _permit = super::admit(&server).map_err(IntoResponse::into_response)?;
    let auth = server
        .auth
        .as_ref()
        .ok_or_else(|| Error::Invalid("Sign-in is not configured").into_response())?;
    require_account(&server, input.account)
        .await
        .map_err(IntoResponse::into_response)?;
    auth.account_state(input.account)
        .await
        .map(Json)
        .map_err(IntoResponse::into_response)
}

async fn change(
    State(server): State<Arc<Server>>,
    Json(input): Json<Change>,
) -> Result<Json<AccountState>, Response> {
    let _permit = super::admit(&server).map_err(IntoResponse::into_response)?;
    let auth = server
        .auth
        .as_ref()
        .ok_or_else(|| Error::Invalid("Sign-in is not configured").into_response())?;
    require_account(&server, input.account)
        .await
        .map_err(IntoResponse::into_response)?;
    auth.set_account_suspended(input.account, input.expected_revision, input.suspended)
        .await
        .map(Json)
        .map_err(IntoResponse::into_response)
}

async fn require_account(server: &Server, account: Uuid) -> Result<(), AuthError> {
    if account.is_nil() {
        return Err(AuthError::Invalid);
    }
    let cells = server
        .cells()
        .ok_or_else(|| AuthError::Authority(Box::new(Error::CellUnavailable)))?;
    match app::query_output(
        cells
            .query::<AccountsExist>(Address::Directory, None, vec![account])
            .await,
    )
    .map_err(|error| AuthError::Authority(Box::new(error)))?
    .as_slice()
    {
        [true] => Ok(()),
        [false] => Err(AuthError::AccountMissing),
        _ => Err(AuthError::Invalid),
    }
}

async fn preparation_status(
    State(server): State<Arc<Server>>,
    Json(input): Json<preparation::Query>,
) -> Result<Json<preparation::Status>, Response> {
    let _permit = super::admit(&server).map_err(IntoResponse::into_response)?;
    let auth = server
        .auth
        .as_ref()
        .ok_or_else(|| AuthError::Disabled.into_response())?;
    auth.account_preparation_status(input)
        .await
        .map(Json)
        .map_err(IntoResponse::into_response)
}

async fn prepare(
    State(server): State<Arc<Server>>,
    Json(input): Json<preparation::Prepare>,
) -> Result<Json<Vec<preparation::Receipt>>, Response> {
    let _permit = super::admit(&server).map_err(IntoResponse::into_response)?;
    server
        .preparation
        .prepare_accounts(&server, input)
        .await
        .map(Json)
        .map_err(IntoResponse::into_response)
}

async fn certify(
    State(server): State<Arc<Server>>,
    Json(input): Json<preparation::Certify>,
) -> Result<Json<preparation::Certificate>, Response> {
    let _permit = super::admit(&server).map_err(IntoResponse::into_response)?;
    server
        .preparation
        .certify_accounts(&server, input)
        .await
        .map(Json)
        .map_err(IntoResponse::into_response)
}

async fn original_source_status(
    State(server): State<Arc<Server>>,
) -> Result<Json<original_source::Inspection>, Response> {
    let _permit = super::admit(&server).map_err(IntoResponse::into_response)?;
    let auth = server
        .auth
        .as_ref()
        .ok_or_else(|| Error::Invalid("Sign-in is not configured").into_response())?;
    auth.original_source_status()
        .await
        .map(Json)
        .map_err(IntoResponse::into_response)
}

async fn qualify_original_source(
    State(server): State<Arc<Server>>,
    Json(input): Json<original_source::Input>,
) -> Result<Json<original_source::Qualification>, Response> {
    let _permit = super::admit(&server).map_err(IntoResponse::into_response)?;
    let auth = server
        .auth
        .as_ref()
        .ok_or_else(|| Error::Invalid("Sign-in is not configured").into_response())?;
    auth.qualify_original_source(input)
        .await
        .map(Json)
        .map_err(IntoResponse::into_response)
}
