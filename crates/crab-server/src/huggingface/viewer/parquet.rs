//! `/parquet`, listing the Conversion_Revision files of prepared Splits.
//!
//! URLs come from `convert::resolve_urls`, the builder behind the Hub's own
//! `/api/datasets/{o}/{n}/parquet`, so both list the same downloadable files.
//! The listing reads Split states and conversion records only: no data `GET`.
use axum::http::StatusCode;
use bytes::Bytes;

use super::{
    Answer, Request,
    error::ViewerError,
    wire::{Job, ParquetFile, ParquetResponse},
};
use crate::{
    api::{ApiError, datasets::Problem},
    huggingface::{Hub, HubError, convert},
};

/// The Reference_Viewer step that produces a Configuration's Parquet files.
const KIND: &str = "config-parquet";

pub(super) async fn parquet(hub: &Hub, request: &Request) -> Result<Answer, ViewerError> {
    let query = &request.query;
    let config = query.parameters.get("config").map(String::as_str);
    let configured = hub
        .server
        .huggingface
        .as_ref()
        .is_some_and(|listener| listener.url.is_some());
    let listed = convert::resolve_urls(
        hub,
        &request.snapshot,
        (query.owner.as_str(), query.name.as_str()),
        query.revision.is_some(),
        &request.base,
        config.unwrap_or_default(),
    )
    .await
    .map_err(unavailable)?;
    if config.is_some() && !listed.matched {
        return Err(ViewerError::NotFound);
    }
    let dataset = format!("{}/{}", query.owner, query.name);
    let jobs = |splits: &[(String, String)]| {
        let mut jobs: Vec<Job> = Vec::new();
        // The document reports `config-parquet` per Configuration, so a
        // Configuration appears once however many of its Splits wait.
        for (config, _) in splits {
            if jobs.last().is_none_or(|job| job.config != *config) {
                jobs.push(Job {
                    dataset: dataset.clone(),
                    config: config.clone(),
                    split: None,
                    kind: KIND.to_owned(),
                });
            }
        }
        jobs
    };
    let response = ParquetResponse {
        pending: jobs(&listed.pending),
        failed: jobs(&listed.failed),
        parquet_files: listed
            .files
            .into_iter()
            .map(|file| ParquetFile {
                dataset: dataset.clone(),
                config: file.config,
                split: file.split,
                url: file.url,
                filename: file.filename,
                size: file.bytes,
            })
            .collect(),
        // Conversions cover every row, unlike the Reference_Viewer's
        // truncated ones for very large datasets.
        partial: false,
    };
    // Omitted Splits can become prepared without a new commit. A base taken
    // from the Host header differs per client and is not in the cache key,
    // so caching it would hand one client's host to another.
    let stable = configured && response.pending.is_empty() && response.failed.is_empty();
    let body =
        serde_json::to_vec(&response).map_err(|error| Problem::from(ApiError::from(error)))?;
    Ok(Answer {
        body: Bytes::from(body),
        stable,
    })
}

/// The Viewer answer for a Hub listing failure, by its status: busy stays
/// retryable, a vanished repository is missing, anything else is unexpected.
fn unavailable(error: HubError) -> ViewerError {
    match error.status {
        StatusCode::NOT_FOUND => ViewerError::Dataset,
        status => Problem::Content(status).into(),
    }
}
