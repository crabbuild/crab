//! `/is-valid` and `/splits`, answered from the Snapshot layout and Split
//! states alone. Neither reads a Data_File or derived artifact.
use bytes::Bytes;
use serde::Serialize;

use super::{
    Answer, Request,
    error::ViewerError,
    wire::{ConfigItem, CustomError, FailedConfigItem, IsValid, SplitItem, SplitsResponse},
};
use crate::{
    api::{
        ApiError,
        datasets::{
            Problem,
            hub::{Scoped, SplitState},
        },
    },
    huggingface::Hub,
};

pub(super) async fn is_valid(hub: &Hub, request: &Request) -> Result<Answer, ViewerError> {
    let scoped = scope(hub, request, parameter(request, "split")).await?;
    let mut valid = IsValid {
        viewer: false,
        preview: false,
        search: false,
        filter: false,
        statistics: false,
    };
    for Scoped { state, .. } in &scoped {
        let SplitState::Ready(capabilities) = state else {
            continue;
        };
        // Viewer rows and the first-rows preview both read the page index.
        valid.viewer |= capabilities.page;
        valid.preview |= capabilities.page;
        valid.search |= capabilities.search;
        valid.filter |= capabilities.filter;
        valid.statistics |= capabilities.statistics;
    }
    answer(&valid, settled(&scoped))
}

pub(super) async fn splits(hub: &Hub, request: &Request) -> Result<Answer, ViewerError> {
    let scoped = scope(hub, request, None).await?;
    let dataset = format!("{}/{}", request.query.owner, request.query.name);
    let mut response = SplitsResponse {
        splits: Vec::with_capacity(scoped.len()),
        pending: Vec::new(),
        failed: Vec::new(),
    };
    for Scoped {
        config,
        split,
        state,
    } in &scoped
    {
        response.splits.push(SplitItem {
            dataset: dataset.clone(),
            config: (*config).to_owned(),
            split: (*split).to_owned(),
        });
        // The document lists `pending` and `failed` per Configuration, so a
        // Configuration appears once in each list, with its first failure.
        let error = match state {
            SplitState::Ready(_) => continue,
            SplitState::Pending => {
                if response
                    .pending
                    .last()
                    .is_none_or(|item| item.config != *config)
                {
                    response.pending.push(ConfigItem {
                        dataset: dataset.clone(),
                        config: (*config).to_owned(),
                    });
                }
                continue;
            }
            SplitState::Failed(message) => message.clone(),
            SplitState::Unsupported(problem) => problem.to_string(),
        };
        if response
            .failed
            .last()
            .is_none_or(|item| item.config != *config)
        {
            response.failed.push(FailedConfigItem {
                dataset: dataset.clone(),
                config: (*config).to_owned(),
                error: CustomError { error },
            });
        }
    }
    answer(&response, settled(&scoped))
}

fn parameter<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request.query.parameters.get(name).map(String::as_str)
}

/// The Splits `config` and `split` select, with their states. An unknown
/// Configuration or Split fails before any state read.
async fn scope<'a>(
    hub: &Hub,
    request: &'a Request,
    split: Option<&str>,
) -> Result<Vec<Scoped<'a>>, ViewerError> {
    let config = parameter(request, "config");
    let states = request.snapshot.state(&hub.server, config, split).await?;
    if states.is_empty() {
        return Err(ViewerError::NotFound);
    }
    Ok(states)
}

/// Only answers over ready Splits enter the response cache. Pending and failed
/// Splits change state without a new commit, and a cached answer would hide it.
fn settled(scoped: &[Scoped<'_>]) -> bool {
    scoped
        .iter()
        .all(|scoped| matches!(scoped.state, SplitState::Ready(_)))
}

fn answer(body: &impl Serialize, stable: bool) -> Result<Answer, ViewerError> {
    let body = serde_json::to_vec(body).map_err(|error| Problem::from(ApiError::from(error)))?;
    Ok(Answer {
        body: Bytes::from(body),
        stable,
    })
}
