use super::*;

pub(super) async fn status(State(server): State<Arc<Server>>) -> Response {
    if server.native_is_alive() {
        Json(json!({"status":"ok"})).into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"status":"unavailable"})),
        )
            .into_response()
    }
}

#[cfg(test)]
#[path = "liveness_tests.rs"]
mod tests;
