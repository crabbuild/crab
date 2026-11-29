use std::sync::Arc;

use axum::{Router, body::Body, extract::Request, http::StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use crate::server::Server;

pub(crate) async fn request(
    server: &Arc<Server>,
    method: &str,
    path: &str,
    input: Value,
) -> (StatusCode, Value) {
    let response = crate::server::management::router(Arc::clone(server), Router::new())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(input.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}
