//! Public transport composition and the shared security boundary.

use super::Server;
use crate::{api, assets, auth, git, git_import, github};
use axum::{
    Json, Router,
    extract::{Request, State},
    middleware,
    response::Response,
    routing::get,
};
use serde_json::{Value, json};
use std::sync::Arc;

mod boundary;
pub(crate) use boundary::{HandlerTiming, is_local_host};
mod moved;
pub(crate) mod owner;

pub(crate) async fn livez() -> Json<Value> {
    Json(json!({"status": "ok"}))
}

/// Go module discovery uses repository page paths, so it answers before the
/// browser application claims them.
async fn fallback(State(server): State<Arc<Server>>, request: Request) -> Response {
    match git::go_import::page(&server, &request) {
        Some(page) => page,
        None => assets::serve(request).await,
    }
}

pub(crate) fn router(server: Arc<Server>) -> Router {
    let native = Router::new()
        .merge(api::routes(Arc::clone(&server)))
        .merge(git_import::routes(Arc::clone(&server)))
        .merge(git::routes())
        .merge(auth::routes())
        .merge(auth::scim::routes(Arc::clone(&server)));
    // GitHub API operations re-enter the native routes in process through the
    // same boundary, so repository admission and policy keep one owner.
    let dispatch = github::Dispatch(
        native
            .clone()
            .layer(middleware::from_fn_with_state(
                Arc::clone(&server),
                boundary::protect,
            ))
            .with_state(Arc::clone(&server)),
    );
    let application = native.merge(github::routes(dispatch));
    let application = if server.billing.is_some() {
        application
    } else {
        application.merge(crate::iceberg::routes())
    };
    let application = application
        .route("/livez", get(livez))
        .fallback(fallback)
        // Wrap every domain router and fallback in the same identity/mutation
        // boundary; applying this inside one owner would leave siblings exposed.
        .layer(middleware::from_fn_with_state(
            Arc::clone(&server),
            boundary::protect,
        ))
        .merge(crate::billing::http::webhook_route());
    if server.billing.is_some() {
        return application.with_state(server);
    }
    // Native package protocols own their auth challenges and upload limits.
    application
        .merge(crate::packages::oci::router(Arc::clone(&server)))
        .merge(crate::packages::protocols::router(Arc::clone(&server)))
        .with_state(server)
}

#[cfg(test)]
mod tests;
