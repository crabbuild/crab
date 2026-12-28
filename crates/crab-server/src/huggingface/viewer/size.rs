//! `/info` and `/size`, from the Parquet footers of prepared Splits.
//!
//! Each prepared Split in scope costs one `Snapshot::conversion`: one footer
//! read for a converted Split, one per Data_File for a Parquet-native one.
//! Splits without a conversion are queued and listed in `pending`, never read.
use bytes::Bytes;
use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};

use super::{
    Answer, Request,
    error::ViewerError,
    wire::{
        ConfigSize, ConfigSizeResponse, ConfigSizes, DatasetInfo, DatasetSize, DatasetSizeResponse,
        DatasetSizes, InfoResponse, Job, Ordered, SplitInfo, SplitSize, Version,
    },
};
use crate::{
    api::{
        ApiError,
        datasets::{
            Problem,
            hub::{self as datasets, Conversion, SplitState},
        },
    },
    huggingface::Hub,
};

/// The Reference_Viewer steps behind each endpoint, named in `pending` and
/// `failed`. Crab names the Split too, which the document's `Job` allows.
const INFO: &str = "config-info";
const SIZE: &str = "config-size";

/// One Split of the requested scope, in layout order.
pub(super) struct Measured<'a> {
    config: &'a str,
    split: &'a str,
    outcome: Outcome,
}

enum Outcome {
    Ready(Conversion),
    Pending,
    Failed,
}

/// A Configuration in scope and its prepared Splits, in layout order.
type Prepared<'m> = (&'m str, Vec<(&'m str, &'m Conversion)>);

/// Rows and bytes of one Split or a sum of Splits.
#[derive(Clone, Copy, Default)]
struct Totals {
    rows: u64,
    parquet: u64,
    /// Uncompressed column bytes, which stand in for the Arrow in-memory size.
    memory: u64,
}

impl Totals {
    fn of(conversion: &Conversion) -> Self {
        Self {
            rows: conversion.rows,
            parquet: conversion.files.iter().map(|file| file.bytes).sum(),
            memory: conversion.uncompressed,
        }
    }

    fn sum<'a>(splits: impl IntoIterator<Item = &'a Conversion>) -> Self {
        splits
            .into_iter()
            .map(Self::of)
            .fold(Self::default(), |sum, split| Self {
                rows: sum.rows + split.rows,
                parquet: sum.parquet + split.parquet,
                memory: sum.memory + split.memory,
            })
    }
}

pub(super) async fn info(hub: &Hub, request: &Request) -> Result<Answer, ViewerError> {
    let measured = measure(hub, request).await?;
    let mut infos = Vec::new();
    for (config, splits) in prepared(&measured) {
        let Some((_, first)) = splits.first() else {
            continue;
        };
        let features = RawValue::from_string(datasets::features(&first.schema)?).map_err(json)?;
        let totals = Totals::sum(splits.iter().map(|(_, conversion)| *conversion));
        let splits = splits
            .iter()
            .map(|(split, conversion)| {
                let totals = Totals::of(conversion);
                let info = SplitInfo {
                    name: (*split).to_owned(),
                    num_bytes: totals.memory,
                    num_examples: totals.rows,
                    dataset_name: None,
                };
                ((*split).to_owned(), info)
            })
            .collect();
        let info = DatasetInfo {
            description: String::new(),
            citation: String::new(),
            homepage: String::new(),
            license: String::new(),
            features,
            builder_name: "parquet".to_owned(),
            dataset_name: request.query.name.clone(),
            config_name: config.to_owned(),
            version: Version {
                version_str: "0.0.0".to_owned(),
                major: 0,
                minor: 0,
                patch: 0,
            },
            splits: Ordered(splits),
            download_size: totals.parquet,
            dataset_size: totals.memory,
        };
        infos.push((config.to_owned(), info));
    }
    let (pending, failed) = jobs(request, &measured, INFO);
    let dataset_info = match request.query.parameters.get("config") {
        // A Configuration-level request answers its `DatasetInfo` itself, or
        // an empty object while none of its Splits is prepared.
        Some(_) => match infos.pop() {
            Some((_, info)) => to_raw_value(&info),
            None => to_raw_value(&Ordered::<DatasetInfo>(Vec::new())),
        },
        None => to_raw_value(&Ordered(infos)),
    }
    .map_err(json)?;
    let stable = pending.is_empty() && failed.is_empty();
    let response = InfoResponse {
        dataset_info,
        partial: !pending.is_empty(),
        pending,
        failed,
    };
    answer(&response, stable)
}

pub(super) async fn size(hub: &Hub, request: &Request) -> Result<Answer, ViewerError> {
    let measured = measure(hub, request).await?;
    let dataset = format!("{}/{}", request.query.owner, request.query.name);
    let prepared = prepared(&measured);
    let mut splits = Vec::new();
    let mut configs = Vec::new();
    for (config, ready) in &prepared {
        for (split, conversion) in ready {
            let totals = Totals::of(conversion);
            splits.push(SplitSize {
                dataset: dataset.clone(),
                config: (*config).to_owned(),
                split: (*split).to_owned(),
                num_bytes_parquet_files: totals.parquet,
                num_bytes_memory: totals.memory,
                num_rows: totals.rows,
                num_columns: columns(conversion),
                estimated_num_rows: None,
            });
        }
        let totals = Totals::sum(ready.iter().map(|(_, conversion)| *conversion));
        configs.push(ConfigSize {
            dataset: dataset.clone(),
            config: (*config).to_owned(),
            num_bytes_original_files: None,
            num_bytes_parquet_files: totals.parquet,
            num_bytes_memory: totals.memory,
            num_rows: totals.rows,
            num_columns: ready
                .first()
                .map_or(0, |(_, conversion)| columns(conversion)),
            estimated_num_rows: None,
        });
    }
    let (pending, failed) = jobs(request, &measured, SIZE);
    let stable = pending.is_empty() && failed.is_empty();
    let partial = !pending.is_empty();
    if request.query.parameters.contains_key("config") {
        // `measure` found the Configuration, so `prepared` holds exactly it.
        // The document's `ConfigSizeResponse` has no `pending` or `failed`.
        let Some(config) = configs.pop() else {
            return Err(ViewerError::NotFound);
        };
        let size = ConfigSizes { config, splits };
        return answer(&ConfigSizeResponse { size, partial }, stable);
    }
    // Configurations without a prepared Split have no size yet, as in the
    // Reference_Viewer, so totals still equal the sum of the listed values.
    configs.retain(|config| {
        prepared
            .iter()
            .any(|(name, ready)| *name == config.config && !ready.is_empty())
    });
    let totals = Totals::sum(
        prepared
            .iter()
            .flat_map(|(_, ready)| ready.iter().map(|(_, conversion)| *conversion)),
    );
    let size = DatasetSizes {
        dataset: DatasetSize {
            dataset,
            num_bytes_original_files: None,
            num_bytes_parquet_files: totals.parquet,
            num_bytes_memory: totals.memory,
            num_rows: totals.rows,
            estimated_num_rows: None,
        },
        configs,
        splits,
    };
    let response = DatasetSizeResponse {
        size,
        pending,
        failed,
        partial,
    };
    answer(&response, stable)
}

/// Reads the conversion of every prepared Split in scope and queues the
/// unprepared ones. An unknown Configuration fails before any state read.
/// `/croissant` measures through this too, so it keeps the `/info` budget.
pub(super) async fn measure<'r>(
    hub: &Hub,
    request: &'r Request,
) -> Result<Vec<Measured<'r>>, ViewerError> {
    let config = request.query.parameters.get("config").map(String::as_str);
    let names: Vec<(&str, &str)> = request
        .snapshot
        .layout()
        .iter()
        .flat_map(|configuration| {
            let name = configuration.name.as_str();
            configuration
                .splits
                .iter()
                .map(move |split| (name, split.name.as_str()))
        })
        .collect();
    let selected = |name: &str| config.is_none_or(|config| config == name);
    if config.is_some() && !names.iter().any(|(name, _)| selected(name)) {
        return Err(ViewerError::NotFound);
    }
    let server = &hub.server;
    let snapshot = &request.snapshot;
    // `state` returns one entry per Split in layout order.
    let states = snapshot.state(server).await?;
    let mut measured = Vec::new();
    for ((config, split), state) in names.into_iter().zip(states) {
        if !selected(config) {
            continue;
        }
        let outcome = match state {
            SplitState::Ready(_) => match snapshot.conversion(server, config, split).await {
                Ok(conversion) => Outcome::Ready(conversion),
                Err(Problem::ParquetPending) => Outcome::Pending,
                // Sharded inventories have statistics but no conversion files.
                Err(Problem::Conversion(_) | Problem::Capability) => Outcome::Failed,
                Err(problem) => return Err(problem.into()),
            },
            SplitState::Pending => {
                // A full queue leaves the Split pending; the next request
                // queues it again.
                match snapshot.queue(server, config, split).await {
                    Ok(()) | Err(Problem::Busy) => Outcome::Pending,
                    Err(problem) => return Err(problem.into()),
                }
            }
            SplitState::Failed(_) | SplitState::Unsupported(_) => Outcome::Failed,
        };
        measured.push(Measured {
            config,
            split,
            outcome,
        });
    }
    Ok(measured)
}

/// Groups the measured Splits by Configuration, keeping every Configuration
/// in scope, with only its prepared Splits.
pub(super) fn prepared<'m>(measured: &'m [Measured<'_>]) -> Vec<Prepared<'m>> {
    let mut grouped: Vec<Prepared<'m>> = Vec::new();
    for item in measured {
        if grouped
            .last()
            .is_none_or(|(config, _)| *config != item.config)
        {
            grouped.push((item.config, Vec::new()));
        }
        if let (Outcome::Ready(conversion), Some((_, ready))) = (&item.outcome, grouped.last_mut())
        {
            ready.push((item.split, conversion));
        }
    }
    grouped
}

/// The `pending` and `failed` jobs of the measured Splits.
fn jobs(request: &Request, measured: &[Measured<'_>], kind: &str) -> (Vec<Job>, Vec<Job>) {
    let dataset = format!("{}/{}", request.query.owner, request.query.name);
    let job = |item: &Measured<'_>| Job {
        dataset: dataset.clone(),
        config: item.config.to_owned(),
        split: Some(item.split.to_owned()),
        kind: kind.to_owned(),
    };
    let mut pending = Vec::new();
    let mut failed = Vec::new();
    for item in measured {
        match item.outcome {
            Outcome::Ready(_) => {}
            Outcome::Pending => pending.push(job(item)),
            Outcome::Failed => failed.push(job(item)),
        }
    }
    (pending, failed)
}

fn columns(conversion: &Conversion) -> u64 {
    conversion.schema.fields().len() as u64
}

fn json(error: serde_json::Error) -> ViewerError {
    Problem::from(ApiError::from(error)).into()
}

fn answer(body: &impl Serialize, stable: bool) -> Result<Answer, ViewerError> {
    let body = serde_json::to_vec(body).map_err(json)?;
    Ok(Answer {
        body: Bytes::from(body),
        stable,
    })
}
