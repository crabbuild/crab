//! `/search` and `/filter`, in the paginated `/rows` shape.
//!
//! Both read one window of matches through the facade, which counts every
//! match in `num_rows_total` and returns `Problem::Budget` when the scan
//! passes the interactive Request_Budget. `where` and `orderby` pass the
//! `filter` allowlist before any row read.
use super::{Answer, Request, error::ViewerError, filter, rows};
use crate::huggingface::Hub;

pub(super) async fn search(hub: &Hub, request: &Request) -> Result<Answer, ViewerError> {
    let split = rows::split(request)?;
    let window = rows::window(&request.query)?;
    let query = request
        .query
        .parameters
        .get("query")
        .ok_or(ViewerError::Missing("query"))?;
    let (config, name) = split;
    let result = request
        .snapshot
        .search(&hub.server, config, name, query, window)
        .await;
    let page = rows::ready(hub, request, split, result).await?;
    rows::answer(hub, request, split, window, page)
}

pub(super) async fn filter(hub: &Hub, request: &Request) -> Result<Answer, ViewerError> {
    let split = rows::split(request)?;
    let window = rows::window(&request.query)?;
    let (config, name) = split;
    let server = &hub.server;
    // Column names and types for the allowlist come from the conversion
    // footers, so an invalid predicate is rejected before any row read.
    let conversion = request.snapshot.conversion(server, config, name).await;
    let schema = rows::ready(hub, request, split, conversion).await?.schema;
    let parameters = &request.query.parameters;
    let filter = filter::parse(
        parameters.get("where").map(String::as_str),
        parameters.get("orderby").map(String::as_str),
        &schema,
    )?;
    let result = request
        .snapshot
        .filter(server, config, name, &filter, window)
        .await;
    let page = rows::ready(hub, request, split, result).await?;
    rows::answer(hub, request, split, window, page)
}
