//! The paginated `/rows` shape that `/rows`, `/search` and `/filter` share.
//!
//! `split` and `window` validate parameters before any Split read, so a bad
//! `offset` or `length` never costs an object-store request. `ready` queues a
//! Split that is not prepared yet, and `answer` encodes a facade page.
use bytes::Bytes;

use super::{
    Answer, Query, Request, encode,
    error::ViewerError,
    truncate,
    wire::{Feature, FirstRowsResponse, RowItem, RowsResponse},
};
use crate::{
    api::{
        ApiError,
        datasets::{
            Features, IndexError, Problem,
            hub::{MAX_WINDOW, Page, Window},
        },
    },
    huggingface::Hub,
};

/// The requested `config` and `split`, which must name a Split of the layout.
pub(super) fn split(request: &Request) -> Result<(&str, &str), ViewerError> {
    let parameters = &request.query.parameters;
    let config = parameters
        .get("config")
        .ok_or(ViewerError::Missing("config"))?;
    let split = parameters
        .get("split")
        .ok_or(ViewerError::Missing("split"))?;
    let known = request.snapshot.layout().iter().any(|configuration| {
        configuration.name == *config && configuration.splits.iter().any(|s| s.name == *split)
    });
    if !known {
        return Err(ViewerError::NotFound);
    }
    Ok((config, split))
}

/// The `offset` and `length` window, defaulting to the first `MAX_WINDOW`
/// rows. Negative, non-integer, zero-length and over-long values are 422.
pub(super) fn window(query: &Query) -> Result<Window, ViewerError> {
    let parameters = &query.parameters;
    let offset = match parameters.get("offset") {
        Some(text) => text
            .parse::<u64>()
            .map_err(|_| ViewerError::Invalid("Parameter 'offset' must be positive"))?,
        None => 0,
    };
    let length = match parameters.get("length") {
        Some(text) => text
            .parse::<usize>()
            .ok()
            .filter(|length| *length > 0)
            .ok_or(ViewerError::Invalid("Parameter 'length' must be positive"))?,
        None => MAX_WINDOW,
    };
    if length > MAX_WINDOW {
        return Err(ViewerError::Invalid(
            "Parameter 'length' must not be greater than 100",
        ));
    }
    Ok(Window { offset, length })
}

/// Passes `result` through, queuing the Split when it is not prepared yet.
/// The not-ready reply is never cached, so the next request reads again.
pub(super) async fn ready<T>(
    hub: &Hub,
    request: &Request,
    (config, split): (&str, &str),
    result: Result<T, Problem>,
) -> Result<T, ViewerError> {
    match result {
        Ok(value) => Ok(value),
        // A full queue leaves the Split pending; the next request queues it again.
        Err(Problem::ParquetPending) => {
            match request.snapshot.queue(&hub.server, config, split).await {
                Ok(()) | Err(Problem::Busy) => Err(Problem::ParquetPending.into()),
                Err(problem) => Err(problem.into()),
            }
        }
        Err(problem) => Err(problem.into()),
    }
}

pub(super) async fn rows(hub: &Hub, request: &Request) -> Result<Answer, ViewerError> {
    let split = self::split(request)?;
    let window = window(&request.query)?;
    let (config, name) = split;
    let result = request
        .snapshot
        .page(&hub.server, config, name, window)
        .await;
    let page = ready(hub, request, split, result).await?;
    answer(hub, request, split, window, page)
}

/// The first `MAX_WINDOW` rows, truncated to the Reference_Viewer size limit.
pub(super) async fn first_rows(hub: &Hub, request: &Request) -> Result<Answer, ViewerError> {
    let split = self::split(request)?;
    let (config, name) = split;
    let window = Window {
        offset: 0,
        length: MAX_WINDOW,
    };
    let result = request
        .snapshot
        .page(&hub.server, config, name, window)
        .await;
    let page = ready(hub, request, split, result).await?;
    let (features, wire) = features(&page)?;
    let assets = encode::Assets::new(hub, request, config, name)?;
    let complete = page.rows.len() as u64 >= page.total;
    let rows = page
        .rows
        .into_iter()
        .map(|row| encode::row(&features, row.row, row.row_idx, &assets))
        .collect();
    let query = &request.query;
    let response = FirstRowsResponse {
        dataset: format!("{}/{}", query.owner, query.name),
        config: config.to_owned(),
        split: name.to_owned(),
        features: wire,
        rows: Vec::new(),
        truncated: false,
    };
    let response = truncate::first_rows(response, &features, rows, complete)?;
    let body = serde_json::to_vec(&response).map_err(json)?;
    Ok(Answer {
        body: Bytes::from(body),
        stable: encode::stable(&features),
    })
}

/// The page's Hugging Face features and their Viewer `features` list.
fn features(page: &Page) -> Result<(Features, Vec<Feature>), ViewerError> {
    let features = Features::from_arrow(&page.schema)
        .map_err(|error| Problem::Index(IndexError::from(error)))?;
    // `to_json` holds each column's Viewer `type`; the column order comes
    // from `features`, so the unordered map loses nothing.
    let mut types: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&features.to_json()).map_err(json)?;
    let wire = features
        .columns()
        .iter()
        .enumerate()
        .map(|(feature_idx, (name, _))| Feature {
            feature_idx,
            name: name.clone(),
            r#type: types.remove(name).unwrap_or_default(),
        })
        .collect();
    Ok((features, wire))
}

/// Encodes a facade page as the Reference_Viewer `PaginatedResponse`.
pub(super) fn answer(
    hub: &Hub,
    request: &Request,
    (config, split): (&str, &str),
    window: Window,
    page: Page,
) -> Result<Answer, ViewerError> {
    let (features, wire) = features(&page)?;
    let assets = encode::Assets::new(hub, request, config, split)?;
    let response = RowsResponse {
        features: wire,
        rows: page
            .rows
            .into_iter()
            .map(|row| RowItem {
                row_idx: row.row_idx,
                row: encode::row(&features, row.row, row.row_idx, &assets),
                truncated_cells: Vec::new(),
            })
            .collect(),
        num_rows_total: page.total,
        num_rows_per_page: window.length as u32,
        // Facade totals count every row or match of the complete Split.
        partial: false,
    };
    let body = serde_json::to_vec(&response).map_err(json)?;
    Ok(Answer {
        body: Bytes::from(body),
        stable: encode::stable(&features),
    })
}

fn json(error: serde_json::Error) -> ViewerError {
    Problem::from(ApiError::from(error)).into()
}
