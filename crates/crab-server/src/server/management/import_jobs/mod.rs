use crate::server::identity_source::{self, Source};
use crate::{
    app,
    cells::{
        Address,
        directory::{AccountsExist, LookupAccounts},
    },
    git_import::identity_preparation::{self as preparation, Error, Frame, Origin, Query, Receipt},
    server::Server,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/internal/identities/imports", post(inspect).put(prepare))
        .route("/internal/identities/imports/inventory", post(inventory))
        .route(
            "/internal/identities/imports/certificate",
            get(certificate).put(certify),
        )
        .route("/internal/identities/imports/{digest}", get(status))
        .layer(axum::extract::DefaultBodyLimit::max(8 * 1024))
}

async fn resolve(server: &Server, source: &Source, query: &Query) -> Result<Option<Uuid>, Error> {
    match &query.origin {
        Origin::Local if source.issuer().is_some() => Err(Error::Invalid(
            "Original local jobs require the original local deployment",
        )),
        Origin::Local | Origin::Organization { .. } => Ok(None),
        Origin::Account { identity } => {
            if source.issuer() != Some(identity.issuer.as_str()) {
                return Err(Error::Invalid(
                    "Import owner issuer is outside the configured source",
                ));
            }
            let cells = server
                .cells()
                .ok_or(app::Error::CellUnavailable)
                .map_err(Error::authority)?;
            let values = app::query_output(
                cells
                    .query::<LookupAccounts>(Address::Directory, None, vec![identity.clone()])
                    .await,
            )
            .map_err(Error::authority)?;
            match values.as_slice() {
                [value] => Ok(*value),
                _ => Err(Error::authority(app::Error::CellContract(
                    "Import owner lookup count is invalid",
                ))),
            }
        }
    }
}

async fn accounts(server: &Server, ids: Vec<Uuid>) -> Result<Vec<bool>, Error> {
    let cells = server
        .cells()
        .ok_or(app::Error::CellUnavailable)
        .map_err(Error::authority)?;
    let count = ids.len();
    let values = app::query_output(
        cells
            .query::<AccountsExist>(Address::Directory, None, ids)
            .await,
    )
    .map_err(Error::authority)?;
    if values.len() != count {
        return Err(Error::authority(app::Error::CellContract(
            "Import preparation account count is invalid",
        )));
    }
    Ok(values)
}

async fn report(server: &Server, source: &Source, mut query: Query) -> Result<Frame, Error> {
    query.validate()?;
    let account = resolve(server, source, &query).await?;
    let catalog = server
        .catalog()
        .ok_or(app::Error::NotFound)
        .map_err(Error::authority)?;
    let mut frame =
        preparation::inspect(catalog.root(), query, source.fingerprint(), account).await?;
    if !frame.bound_accounts.is_empty() {
        let values = accounts(server, frame.bound_accounts.clone()).await?;
        for (account, present) in frame.bound_accounts.iter().zip(values) {
            if !present {
                frame
                    .issues
                    .push(preparation::Issue::MissingBoundAccount { account: *account });
            }
        }
    }
    Ok(frame)
}

#[derive(Serialize)]
struct Report {
    source: Source,
    frame: Frame,
}

#[derive(Serialize)]
struct Inventory {
    source: Source,
    page: preparation::inventory::Page,
}

async fn inventory(
    State(server): State<Arc<Server>>,
    Json(query): Json<preparation::inventory::Query>,
) -> Result<Json<Inventory>, Error> {
    let _permit = super::admit(&server).map_err(Error::authority)?;
    let source = identity_source::configured(&server, "crab import preparation source v1")
        .map_err(Error::authority)?;
    let catalog = server
        .catalog()
        .ok_or(app::Error::NotFound)
        .map_err(Error::authority)?;
    let page = preparation::inventory::scan(
        catalog.root(),
        source.fingerprint(),
        query,
        &server.cancellation,
    )
    .await?;
    Ok(Json(Inventory { source, page }))
}

async fn inspect(
    State(server): State<Arc<Server>>,
    Json(query): Json<Query>,
) -> Result<Json<Report>, Error> {
    let _permit = super::admit(&server).map_err(Error::authority)?;
    let source = identity_source::configured(&server, "crab import preparation source v1")
        .map_err(Error::authority)?;
    let frame = report(&server, &source, query).await?;
    Ok(Json(Report { source, frame }))
}

async fn certificate(
    State(server): State<Arc<Server>>,
) -> Result<Json<preparation::inventory::certificate::Certificate>, Error> {
    let catalog = server
        .catalog()
        .ok_or(app::Error::NotFound)
        .map_err(Error::authority)?;
    preparation::inventory::certificate::status(catalog.root())
        .await?
        .map(Json)
        .ok_or_else(|| Error::authority(app::Error::NotFound))
}

async fn certify(
    State(server): State<Arc<Server>>,
    Json(input): Json<preparation::inventory::certificate::Advance>,
) -> Result<Json<preparation::inventory::certificate::Certificate>, Error> {
    let _permit = super::admit(&server).map_err(Error::authority)?;
    Ok(Json(server.preparation.certify(&server, input).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepare {
    query: Query,
    expected: String,
    expected_source: String,
    actor: Uuid,
    reason: String,
}

async fn prepare(
    State(server): State<Arc<Server>>,
    Json(mut input): Json<Prepare>,
) -> Result<Json<Receipt>, Error> {
    let _permit = super::admit(&server).map_err(Error::authority)?;
    input.query.validate()?;
    if input.actor.is_nil() || !crate::catalog::identity::valid_reason(&input.reason) {
        return Err(Error::Invalid(
            "Preparation needs a registered operator and reason",
        ));
    }
    let source = identity_source::configured(&server, "crab import preparation source v1")
        .map_err(Error::authority)?;
    if input.expected_source != source.fingerprint() {
        return Err(Error::Conflict);
    }
    // The private transport grants authority; this UUID is durable attribution.
    // Check it before receipt replay so a missing account cannot confirm an operation.
    if accounts(&server, vec![input.actor]).await?.as_slice() != [true] {
        return Err(Error::authority(app::Error::NotFound));
    }
    let _ = resolve(&server, &source, &input.query).await?;
    let catalog = server
        .catalog()
        .ok_or(app::Error::NotFound)
        .map_err(Error::authority)?;
    if let Some(receipt) = preparation::status(catalog.root(), &input.expected).await?
        && receipt.complete
    {
        if receipt.source != input.expected_source
            || receipt.query != input.query
            || receipt.actor != input.actor
            || receipt.reason != input.reason
        {
            return Err(Error::Conflict);
        }
        return Ok(Json(receipt));
    }
    let frame = report(&server, &source, input.query).await?;
    if frame.digest != input.expected {
        return Err(Error::Conflict);
    }
    let result = tokio::select! {
        () = server.cancellation.cancelled() => return Err(Error::Cancelled),
        result = frame.prepare(catalog.root(), input.actor, input.reason, &server.cancellation) => result?,
    };
    Ok(Json(result))
}

async fn status(
    State(server): State<Arc<Server>>,
    Path(digest): Path<String>,
) -> Result<Json<Receipt>, Error> {
    let catalog = server
        .catalog()
        .ok_or(app::Error::NotFound)
        .map_err(Error::authority)?;
    preparation::status(catalog.root(), &digest)
        .await?
        .map(Json)
        .ok_or_else(|| Error::authority(app::Error::NotFound))
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            Self::Authority(error) => return (*error).into_response(),
            Self::Invalid(message) => (
                StatusCode::BAD_REQUEST,
                "invalid_identity_preparation",
                message,
            ),
            Self::Conflict | Self::Storage(crab_storage::StorageError::StateConflict { .. }) => (
                StatusCode::CONFLICT,
                "identity_preparation_changed",
                "Import preparation changed; inspect the frame again",
            ),
            Self::Cancelled => (
                StatusCode::SERVICE_UNAVAILABLE,
                "identity_preparation_interrupted",
                "Preparation was interrupted. Retry the same frame.",
            ),
            _ => (
                StatusCode::SERVICE_UNAVAILABLE,
                "identity_preparation_unavailable",
                "Import identity preparation is temporarily unavailable",
            ),
        };
        (
            status,
            Json(json!({"error":{"code":code,"message":message}})),
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests;
