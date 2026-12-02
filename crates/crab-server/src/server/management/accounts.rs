#![expect(
    clippy::result_large_err,
    reason = "handlers and their helpers return rejections as ready axum responses"
)]

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;

use crate::{app::Error, auth::AccountState, server::Server};
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Subject {
    subject: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    subject: String,
    expected_revision: u64,
    suspended: bool,
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/internal/accounts/status", post(status))
        .route("/internal/accounts/state", post(change))
        .layer(DefaultBodyLimit::max(8192))
}

async fn status(
    State(server): State<Arc<Server>>,
    Json(input): Json<Subject>,
) -> Result<Json<AccountState>, Response> {
    let _permit = super::admit(&server).map_err(IntoResponse::into_response)?;
    let auth = server
        .auth
        .as_ref()
        .ok_or_else(|| Error::Invalid("Sign-in is not configured").into_response())?;
    auth.account_state(&input.subject)
        .await
        .map(Json)
        .map_err(IntoResponse::into_response)
}

async fn change(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<crate::peer::tls::PeerTlsIdentity>,
    Json(input): Json<Change>,
) -> Result<Json<Value>, Response> {
    let _permit = super::admit(&server).map_err(IntoResponse::into_response)?;
    let auth = server
        .auth
        .as_ref()
        .ok_or_else(|| Error::Invalid("Sign-in is not configured").into_response())?;
    let state = auth
        .set_account_suspended(
            peer.certificate(),
            &input.subject,
            input.expected_revision,
            input.suspended,
        )
        .await
        .map_err(IntoResponse::into_response)?;
    // Delivery failure cannot undo an acknowledged account fence. The source
    // retains its event until the independent background append is acknowledged.
    let pending = auth.account_audit_pending(&input.subject).await.ok();
    Ok(Json(
        json!({"state":state,"audit_delivery":{"pending":pending}}),
    ))
}
