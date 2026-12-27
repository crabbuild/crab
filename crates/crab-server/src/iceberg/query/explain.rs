//! Estimate selected data files without executing SQL or materializing deletes.
use super::{Catalog, CatalogError, Failure, Logical, Operation, Pinned, Request, authorize, busy};
use axum::{
    Json,
    http::header,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

#[derive(Serialize)]
struct Input<'a> {
    alias: &'a str,
    snapshot: Option<String>,
    columns: Vec<&'a str>,
    filters: usize,
    estimate: super::super::dependencies::scan::Estimate,
}

pub(super) async fn plan(
    catalog: &Catalog,
    reader: Pinned<'_>,
    request: &Request,
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
) -> Result<Response, CatalogError> {
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Failure::Catalog(busy())),
        _ = tokio::time::sleep_until(deadline) => Err(Failure::Catalog(busy())),
        error = reader.expired() => Err(error.into()),
        result = async {
            let (mut logical, bindings) = Logical::bind(catalog, &reader, request).await?;
            // The protocol accepts DONE only. A worker asking for a data
            // frame fails closed before any data object can be opened.
            let bytes = logical.worker.combine(Operation::Explain, None, &[], None).await?;
            let steps: Vec<(usize, String)> = serde_json::from_slice(&bytes).map_err(|_| busy())?;
            let mut inputs = Vec::new();
            for ((source, binding), scan) in request.inputs.iter().zip(&bindings).zip(&logical.plans) {
                inputs.push(Input {
                    alias: &source.alias,
                    snapshot: binding.identity()?.2.map(|s| s.to_string()),
                    columns: binding.projected_columns(scan),
                    filters: scan.filters.len(),
                    estimate: reader.estimate(binding, scan).await?,
                });
            }
            let body = serde_json::json!({"commit":reader.commit(),"inputs":inputs,"steps":steps});
            Ok::<_,Failure>(body)
        } => result,
    };
    let body = reader.finish(result).await?;
    authorize(catalog).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}
