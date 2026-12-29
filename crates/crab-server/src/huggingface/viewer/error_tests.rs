use std::path::Path;

use axum::http::{StatusCode, header};
use serde_json::{Value, json};

use super::*;
use crate::{api::ApiError, app};

/// Codes Crab adds where the recorded document has none.
const EXTENSIONS: [&str; 2] = ["UnsupportedDatasetFormat", "ResponseTimeout"];

struct Case {
    name: &'static str,
    error: fn() -> ViewerError,
    status: StatusCode,
    code: &'static str,
    retry_after: Option<&'static str>,
    message: &'static str,
}

fn problem(problem: Problem) -> ViewerError {
    problem.into()
}

fn cases() -> Vec<Case> {
    let case = |name, error, status, code, message| Case {
        name,
        error,
        status,
        code,
        retry_after: None,
        message,
    };
    vec![
        case(
            "missing parameter",
            || ViewerError::Missing("split"),
            StatusCode::UNPROCESSABLE_ENTITY,
            "MissingRequiredParameter",
            "Parameter 'split' is required",
        ),
        case(
            "invalid parameter",
            || ViewerError::Invalid("Parameter 'offset' must be positive"),
            StatusCode::UNPROCESSABLE_ENTITY,
            "MissingRequiredParameter",
            "Parameter 'offset' must be positive",
        ),
        case(
            "missing dataset",
            || ViewerError::Dataset,
            StatusCode::NOT_FOUND,
            "ResponseNotFound",
            DATASET_MESSAGE,
        ),
        case(
            "unknown config or split",
            || ViewerError::NotFound,
            StatusCode::NOT_FOUND,
            "ResponseNotFound",
            "Not found.",
        ),
        case(
            "unreadable path",
            || problem(ApiError::from(crab_remote_git::Error::PathNotFound).into()),
            StatusCode::NOT_FOUND,
            "ResponseNotFound",
            DATASET_MESSAGE,
        ),
        case(
            "missing content",
            || problem(Problem::Content(StatusCode::NOT_FOUND)),
            StatusCode::NOT_FOUND,
            "ResponseNotFound",
            DATASET_MESSAGE,
        ),
        case(
            "unauthenticated",
            || problem(app::Error::SessionRequired.into()),
            StatusCode::UNAUTHORIZED,
            "ExternalUnauthenticatedError",
            DATASET_MESSAGE,
        ),
        case(
            "bad request",
            || problem(ApiError::Input("Invalid revision").into()),
            StatusCode::UNPROCESSABLE_ENTITY,
            "MissingRequiredParameter",
            "Invalid revision",
        ),
        Case {
            retry_after: Some("10"),
            ..case(
                "parquet pending",
                || problem(Problem::ParquetPending),
                StatusCode::SERVICE_UNAVAILABLE,
                "ResponseNotReadyError",
                PREPARING_MESSAGE,
            )
        },
        Case {
            retry_after: Some("1"),
            ..case(
                "read capacity busy",
                || problem(Problem::Busy),
                StatusCode::SERVICE_UNAVAILABLE,
                "ResponseNotReadyError",
                BUSY_MESSAGE,
            )
        },
        Case {
            retry_after: Some("1"),
            ..case(
                "Lance worker busy",
                || problem(Problem::Capacity("lance_worker")),
                StatusCode::SERVICE_UNAVAILABLE,
                "ResponseNotReadyError",
                BUSY_MESSAGE,
            )
        },
        Case {
            retry_after: Some("1"),
            ..case(
                "projection busy",
                || problem(Problem::Content(StatusCode::TOO_MANY_REQUESTS)),
                StatusCode::SERVICE_UNAVAILABLE,
                "ResponseNotReadyError",
                BUSY_MESSAGE,
            )
        },
        case(
            "invalid layout",
            || problem(Problem::Layout("Too many data files")),
            StatusCode::NOT_IMPLEMENTED,
            "ConfigNamesError",
            "Too many data files",
        ),
        case(
            "unsupported format",
            || problem(Problem::Unsupported),
            StatusCode::NOT_IMPLEMENTED,
            "UnsupportedDatasetFormat",
            "The selected split uses a format that requires Data Studio",
        ),
        case(
            "conversion failed",
            || problem(Problem::Conversion("bad CSV row".into())),
            StatusCode::NOT_IMPLEMENTED,
            "DatasetGenerationError",
            "bad CSV row",
        ),
        case(
            "budget exceeded",
            || problem(Problem::Budget),
            StatusCode::UNPROCESSABLE_ENTITY,
            "TooBigContentError",
            "Dataset query exceeds the interactive read budget",
        ),
        case(
            "timeout",
            || problem(Problem::Timeout),
            StatusCode::GATEWAY_TIMEOUT,
            "ResponseTimeout",
            "Dataset read timed out",
        ),
        case(
            "index failure",
            || problem(Problem::Index(IndexError::Invalid)),
            StatusCode::INTERNAL_SERVER_ERROR,
            "UnexpectedError",
            UNEXPECTED_MESSAGE,
        ),
    ]
}

#[tokio::test]
async fn errors_map_to_reference_viewer_status_code_body_and_retry() {
    for case in cases() {
        let response = (case.error)().into_response();
        let status = response.status();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .expect("read error body");
        let body: Value = serde_json::from_slice(&body).expect("error body is JSON");
        let actual = (
            status,
            headers.get("x-error-code").cloned(),
            headers.get(header::RETRY_AFTER).cloned(),
            body,
        );
        let expected = (
            case.status,
            Some(HeaderValue::from_static(case.code)),
            case.retry_after.map(HeaderValue::from_static),
            json!({ "error": case.message }),
        );
        assert_eq!(actual, expected, "{}", case.name);
    }
}

#[test]
fn codes_are_recorded_reference_viewer_names_or_documented_extensions() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/huggingface-viewer/openapi.json");
    let text = std::fs::read_to_string(path).expect("read recorded OpenAPI document");
    let document: Value = serde_json::from_str(&text).expect("parse recorded OpenAPI document");
    let unknown: Vec<_> = cases()
        .into_iter()
        .map(|case| case.code)
        .filter(|code| !EXTENSIONS.contains(code))
        .filter(|code| {
            document
                .pointer(&format!("/components/schemas/X-Error-Code-{code}/const"))
                .and_then(Value::as_str)
                != Some(code)
        })
        .collect();
    assert!(
        unknown.is_empty(),
        "codes missing from the document: {unknown:?}"
    );
}
