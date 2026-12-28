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
    let slots = Arc::new(tokio::sync::Semaphore::new(64));
    let protocols = crate::packages::oci::router(server.clone())
        .merge(crate::packages::protocols::router(server.clone()))
        .route_layer(middleware::from_fn_with_state(
            (slots, server.clone()),
            admit_protocol,
        ));
    application.merge(protocols).with_state(server)
}

// Bound waiters before their first catalog lookup, including authentication
// and upload bodies. Streaming reads keep their separate bulk permits.
async fn admit_protocol(
    State((slots, server)): State<(Arc<tokio::sync::Semaphore>, Arc<Server>)>,
    request: Request,
    next: middleware::Next,
) -> Response {
    let response = match slots.try_acquire() {
        Ok(_slot) => next.run(request).await,
        Err(_) => api::read_admission::busy(),
    };
    server.metrics.registry_response(response.status());
    response
}

#[cfg(test)]
mod tests;
