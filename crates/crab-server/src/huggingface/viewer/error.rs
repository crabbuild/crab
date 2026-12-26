//! Dataset Viewer error responses.
//!
//! Every Viewer failure leaves through `ViewerError::into_response`, which
//! picks the HTTP status, the `X-Error-Code` header and the `CustomError` body.
//! Code names come from the recorded Reference_Viewer OpenAPI document under
//! `tests/fixtures/huggingface-viewer/`. `UnsupportedDatasetFormat` and
//! `ResponseTimeout` are Crab extensions: the document has no code for an
//! unsupported Split format or a read deadline.
use axum::{
    Json,
    http::{HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

use super::wire::CustomError;
use crate::api::datasets::{IndexError, Problem};

const X_ERROR_CODE: HeaderName = HeaderName::from_static("x-error-code");
/// Matches `read_admission::busy`, so Hub and Viewer clients back off alike.
const BUSY_RETRY: HeaderValue = HeaderValue::from_static("1");
/// Parquet preparation takes seconds to minutes; this is the document's example.
const PREPARING_RETRY: HeaderValue = HeaderValue::from_static("10");

// Reference_Viewer messages, copied from the recorded document's examples.
const DATASET_MESSAGE: &str = "The dataset does not exist, or is not accessible without authentication (private or gated). Please check the spelling of the dataset name or retry with authentication.";
const BUSY_MESSAGE: &str =
    "The server is busier than usual and the response is not ready yet. Please retry later.";
const PREPARING_MESSAGE: &str = "The response is not ready yet. Please retry later.";
const UNEXPECTED_MESSAGE: &str = "Unexpected error.";

#[derive(Debug, thiserror::Error)]
pub(super) enum ViewerError {
    /// A required query parameter is absent or empty.
    #[error("Parameter '{0}' is required")]
    Missing(&'static str),
    /// A query parameter is present but invalid, for example a negative `offset`.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "Row endpoints that validate windows are not mounted yet"
        )
    )]
    #[error("{0}")]
    Invalid(&'static str),
    /// The dataset is missing or the caller cannot read it. Both share one
    /// body so a response never reveals that a private repository exists.
    #[error("{}", DATASET_MESSAGE)]
    Dataset,
    /// The Configuration or Split does not exist in a readable dataset.
    #[error("Not found.")]
    NotFound,
    #[error(transparent)]
    Problem(#[from] Problem),
}

#[derive(Debug)]
struct Reply {
    status: StatusCode,
    code: &'static str,
    message: String,
    retry_after: Option<HeaderValue>,
}

impl Reply {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            retry_after: None,
        }
    }

    fn not_ready(message: &str, retry_after: HeaderValue) -> Self {
        Self {
            retry_after: Some(retry_after),
            ..Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "ResponseNotReadyError",
                message,
            )
        }
    }

    fn unexpected() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "UnexpectedError",
            UNEXPECTED_MESSAGE,
        )
    }
}

impl ViewerError {
    /// Returns the reply and, for a `Problem`, its debug form for the log.
    fn reply(self) -> (Reply, Option<String>) {
        let problem = match self {
            Self::Missing(_) | Self::Invalid(_) => {
                // The document lists only MissingRequiredParameter for 422 on
                // `/rows`, including its invalid offset and length examples.
                let reply = Reply::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "MissingRequiredParameter",
                    self.to_string(),
                );
                return (reply, None);
            }
            Self::Dataset | Self::NotFound => {
                let reply = Reply::new(StatusCode::NOT_FOUND, "ResponseNotFound", self.to_string());
                return (reply, None);
            }
            Self::Problem(problem) => problem,
        };
        let detail = format!("{problem:?}");
        let message = problem.to_string();
        let reply = match problem {
            Problem::Busy | Problem::Content(StatusCode::TOO_MANY_REQUESTS) => {
                Reply::not_ready(BUSY_MESSAGE, BUSY_RETRY)
            }
            Problem::ParquetPending => Reply::not_ready(PREPARING_MESSAGE, PREPARING_RETRY),
            Problem::Manifest(_) | Problem::Layout(_) | Problem::Card(_) => {
                Reply::new(StatusCode::NOT_IMPLEMENTED, "ConfigNamesError", message)
            }
            Problem::Unsupported
            | Problem::Capability
            | Problem::Builder(_)
            | Problem::Index(IndexError::Features(_)) => Reply::new(
                StatusCode::NOT_IMPLEMENTED,
                "UnsupportedDatasetFormat",
                message,
            ),
            Problem::Conversion(_) | Problem::Index(IndexError::Input(_)) => Reply::new(
                StatusCode::NOT_IMPLEMENTED,
                "DatasetGenerationError",
                message,
            ),
            Problem::Budget => Reply::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "TooBigContentError",
                message,
            ),
            Problem::Timeout => Reply::new(StatusCode::GATEWAY_TIMEOUT, "ResponseTimeout", message),
            Problem::Index(_) => Reply::unexpected(),
            Problem::Content(status) => by_status(status, None, message),
            // Access and API errors already apply the browser API's
            // "unreadable equals missing" status rules; reuse them so the
            // Viewer cannot disagree with the Hub about what exists.
            problem @ (Problem::Api(_) | Problem::Access(_)) => {
                let response = problem.into_response();
                let retry_after = response.headers().get(header::RETRY_AFTER).cloned();
                by_status(response.status(), retry_after, message)
            }
        };
        (reply, Some(detail))
    }
}

fn by_status(status: StatusCode, retry_after: Option<HeaderValue>, message: String) -> Reply {
    match status {
        StatusCode::UNAUTHORIZED => Reply::new(
            StatusCode::UNAUTHORIZED,
            "ExternalUnauthenticatedError",
            DATASET_MESSAGE,
        ),
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
            Reply::new(StatusCode::NOT_FOUND, "ResponseNotFound", DATASET_MESSAGE)
        }
        StatusCode::BAD_REQUEST => Reply::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "MissingRequiredParameter",
            message,
        ),
        StatusCode::UNPROCESSABLE_ENTITY => Reply::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "TooBigContentError",
            message,
        ),
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => {
            Reply::not_ready(BUSY_MESSAGE, retry_after.unwrap_or(BUSY_RETRY))
        }
        StatusCode::GATEWAY_TIMEOUT => {
            Reply::new(StatusCode::GATEWAY_TIMEOUT, "ResponseTimeout", message)
        }
        _ => Reply::unexpected(),
    }
}

impl IntoResponse for ViewerError {
    fn into_response(self) -> Response {
        let (reply, detail) = self.reply();
        if reply.status == StatusCode::INTERNAL_SERVER_ERROR {
            // The only error log for a Viewer request. The request span
            // carries `request_id`; route spans add the endpoint and commit.
            tracing::error!(
                code = reply.code,
                error = detail.as_deref().unwrap_or_default(),
                "viewer request failed"
            );
        }
        let mut response = (
            reply.status,
            [(X_ERROR_CODE, HeaderValue::from_static(reply.code))],
            Json(CustomError {
                error: reply.message,
            }),
        )
            .into_response();
        if let Some(retry_after) = reply.retry_after {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, retry_after);
        }
        response
    }
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
