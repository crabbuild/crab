pub(crate) mod auth;
pub(crate) mod error;
pub(crate) mod handlers;
pub(crate) mod manifest;
pub(crate) mod path;
#[cfg(test)]
mod tests;

use std::{sync::Arc, time::Instant};

use axum::{
    Router,
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use tracing::Instrument;
use uuid::Uuid;

use crate::server::{Server, http::is_local_host};

pub(crate) fn router(server: Arc<Server>) -> Router<Arc<Server>> {
    Router::new()
        .route("/v2", get(handlers::base_v2))
        .route("/v2/", get(handlers::base_v2))
        .route(
            "/v2/token",
            get(auth::token_endpoint).post(auth::token_endpoint),
        )
        .route("/v2/{*tail}", any(handlers::dispatch))
        .layer(middleware::from_fn_with_state(server, oci_boundary))
}

async fn oci_boundary(State(server): State<Arc<Server>>, request: Request, next: Next) -> Response {
    let host = request
        .headers()
        .get("host")
        .and_then(|value| value.to_str().ok());
    let valid_host = is_local_host(host)
        || server
            .auth
            .as_ref()
            .is_some_and(|auth| auth.allows_host(host));
    if !valid_host {
        return StatusCode::FORBIDDEN.into_response();
    }
    let request_id = Uuid::now_v7().to_string();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let started = Instant::now();
    let observation = server.metrics.start_request(&method);
    let span = tracing::info_span!(
        "oci_request",
        request_id = %request_id,
        method = %method,
        path = %path,
    );
    async move {
        let mut response = next.run(request).await;
        if let Ok(value) = axum::http::HeaderValue::from_str(&request_id) {
            response.headers_mut().insert("x-request-id", value);
        }
        tracing::info!(
            event = "oci_response_ready",
            status = response.status().as_u16(),
            elapsed_us = started.elapsed().as_micros(),
            "OCI request completed"
        );
        let status = response.status();
        let (parts, body) = response.into_parts();
        Response::from_parts(
            parts,
            axum::body::Body::new(crate::metrics::ObservedBody::new(
                body,
                observation.response(status),
            )),
        )
    }
    .instrument(span)
    .await
}
