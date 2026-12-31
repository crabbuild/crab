//! Catalog errors and their Iceberg REST responses.
//!
//! Iceberg clients choose an exception from the status code, so each variant
//! names the status its handling needs. A commit that the server knows it did
//! not publish never answers 5xx: Iceberg Java treats 5xx on a commit as an
//! unknown commit state and fails the job.

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use crab_server_iceberg_metadata::MetadataError;
use serde_json::json;

#[derive(Debug, serde::Deserialize, serde::Serialize, thiserror::Error)]
pub(crate) enum CatalogError {
    #[error("SQL concurrency quota reached. Retry after another query finishes.")]
    QuotaExceeded,
    #[error("The retained SQL input is no longer available")]
    InputExpired,
    #[error("This result expired. Run the query or comparison again.")]
    ResultExpired,
    #[error("{0}")]
    Worker(crab_server_sql_protocol::WorkerFailure),
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    NotAuthorized(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    NoSuchNamespace(String),
    #[error("{0}")]
    NoSuchTable(String),
    #[error("{0}")]
    NoSuchView(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    AlreadyExists(String),
    #[error("{0}")]
    NamespaceNotEmpty(String),
    /// A requirement failed or the branch stayed busy; clients reload and
    /// retry.
    #[error("{0}")]
    CommitFailed(String),
    /// Sent only before admission, so the client may retry on its own.
    #[error("{0}")]
    Unavailable(String),
    /// Publication may have happened before the failure.
    #[error("{0}")]
    StateUnknown(String),
    #[error("{0}")]
    Internal(String),
}

impl From<MetadataError> for CatalogError {
    fn from(error: MetadataError) -> Self {
        match error {
            MetadataError::BadRequest(message) => Self::BadRequest(message),
            MetadataError::CommitFailed(message) => Self::CommitFailed(message),
            MetadataError::NotFound(message) => Self::NotFound(message),
            MetadataError::Internal(message) => Self::Internal(message),
        }
    }
}

impl CatalogError {
    pub(crate) fn replayable(&self) -> bool {
        self.status().0.is_client_error()
    }

    fn status(&self) -> (StatusCode, &'static str) {
        match self {
            Self::ResultExpired => (StatusCode::GONE, "ResultExpiredException"),
            Self::InputExpired => (StatusCode::GONE, "InputExpiredException"),
            Self::QuotaExceeded => (StatusCode::TOO_MANY_REQUESTS, "TooManyRequestsException"),
            Self::Worker(crab_server_sql_protocol::WorkerFailure::ExecutionFailed) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "ServiceFailureException")
            }
            Self::Worker(_) | Self::BadRequest(_) => {
                (StatusCode::BAD_REQUEST, "BadRequestException")
            }
            Self::NotAuthorized(_) => (StatusCode::UNAUTHORIZED, "NotAuthorizedException"),
            Self::Forbidden(_) => (StatusCode::FORBIDDEN, "ForbiddenException"),
            Self::NoSuchNamespace(_) => (StatusCode::NOT_FOUND, "NoSuchNamespaceException"),
            Self::NoSuchTable(_) => (StatusCode::NOT_FOUND, "NoSuchTableException"),
            Self::NoSuchView(_) => (StatusCode::NOT_FOUND, "NoSuchViewException"),
            Self::NotFound(_) => (StatusCode::NOT_FOUND, "NotFoundException"),
            Self::AlreadyExists(_) => (StatusCode::CONFLICT, "AlreadyExistsException"),
            Self::NamespaceNotEmpty(_) => (StatusCode::CONFLICT, "NamespaceNotEmptyException"),
            Self::CommitFailed(_) => (StatusCode::CONFLICT, "CommitFailedException"),
            Self::Unavailable(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "ServiceUnavailableException",
            ),
            Self::StateUnknown(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "CommitStateUnknownException",
            ),
            Self::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "ServiceFailureException"),
        }
    }
}

impl IntoResponse for CatalogError {
    fn into_response(self) -> Response {
        let (status, kind) = self.status();
        let mut body = json!({
            "error": {"message": self.to_string(), "type": kind, "code": status.as_u16()}
        });
        if matches!(self, Self::ResultExpired) {
            body["error"]["reason"] = json!("RESULT_EXPIRED");
        }
        if matches!(self, Self::InputExpired) {
            body["error"]["reason"] = json!("INPUT_EXPIRED");
        }
        if matches!(self, Self::QuotaExceeded) {
            body["error"]["reason"] = json!("QUOTA_EXCEEDED");
        }
        if let Self::Worker(failure) = self {
            body["error"]["reason"] = json!(failure);
        }
        let mut response = (status, Json(body)).into_response();
        if matches!(
            status,
            StatusCode::SERVICE_UNAVAILABLE | StatusCode::TOO_MANY_REQUESTS
        ) {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_errors_preserve_rest_retry_semantics() {
        use MetadataError::*;
        for (error, code, kind) in [
            (BadRequest("input".into()), 400, "BadRequestException"),
            (NotFound("snapshot".into()), 404, "NotFoundException"),
            (CommitFailed("stale".into()), 409, "CommitFailedException"),
            (Internal("encoding".into()), 500, "ServiceFailureException"),
        ] {
            let (status, exception) = CatalogError::from(error).status();
            assert_eq!((status.as_u16(), exception), (code, kind));
        }
    }
}
