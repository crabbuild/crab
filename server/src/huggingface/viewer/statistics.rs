//! `/statistics`, from the complete profile artifact of a prepared Split.
//!
//! One `Snapshot::statistics` call reads the profile with one `GET`. Every
//! profile covers all rows, so `partial` is true only when the profile left
//! columns or field statistics out. A Split without a profile is queued and
//! answers `ResponseNotReadyError`, never estimated values.
//!
//! The profile keeps value types, nulls, numeric extrema, a numeric
//! histogram and the top categories. It has no mean, median, standard
//! deviation, string lengths or list lengths, so those statistics are `null`
//! and columns that need them are left out, as the Reference_Viewer leaves
//! out columns of types it does not summarize.
use std::collections::BTreeMap;

use bytes::Bytes;
use serde::Deserialize;
use serde_json::{Number, Value};

use super::{
    Answer, Request,
    error::ViewerError,
    wire::{
        BoolStatistics, CategoricalStatistics, ColumnStatistics, ColumnType, Distribution,
        Histogram, Statistics, StatisticsResponse,
    },
};
use crate::{
    api::{
        ApiError,
        datasets::{Problem, hub::Statistics as Profile},
    },
    huggingface::Hub,
};

/// One profile column, in the Data Studio `/profile` shape that
/// `Snapshot::statistics` returns for every receipt kind.
#[derive(Deserialize)]
struct Column {
    name: String,
    absent: u64,
    nulls: u64,
    types: Types,
    numeric: Option<Numeric>,
    categories: Vec<Category>,
}

#[derive(Deserialize)]
struct Types {
    boolean: u64,
    number: u64,
    text: u64,
    array: u64,
    object: u64,
}

#[derive(Deserialize)]
struct Numeric {
    /// Decimal strings, so 64-bit integers stay exact.
    min: String,
    max: String,
    bins: Vec<Bin>,
}

#[derive(Deserialize)]
struct Bin {
    lower: f64,
    upper: f64,
    count: u64,
}

#[derive(Deserialize)]
struct Category {
    value: Value,
    count: u64,
}

/// The one value type of a column's present cells.
enum Kind {
    Boolean,
    Number,
    Text,
}

pub(super) async fn statistics(hub: &Hub, request: &Request) -> Result<Answer, ViewerError> {
    let parameters = &request.query.parameters;
    let config = parameters
        .get("config")
        .ok_or(ViewerError::Missing("config"))?;
    let split = parameters
        .get("split")
        .ok_or(ViewerError::Missing("split"))?;
    let snapshot = &request.snapshot;
    let known = snapshot.layout().iter().any(|configuration| {
        configuration.name == *config && configuration.splits.iter().any(|s| s.name == *split)
    });
    if !known {
        return Err(ViewerError::NotFound);
    }
    let server = &hub.server;
    let Profile {
        rows,
        columns,
        partial,
    } = match snapshot.statistics(server, config, split).await {
        Ok(profile) => profile,
        Err(Problem::ParquetPending) => {
            // A full queue leaves the Split pending; the next request queues
            // it again. The error reply is never cached.
            match snapshot.queue(server, config, split).await {
                Ok(()) | Err(Problem::Busy) => return Err(Problem::ParquetPending.into()),
                Err(problem) => return Err(problem.into()),
            }
        }
        Err(problem) => return Err(problem.into()),
    };
    let mut statistics = Vec::new();
    for column in columns {
        let column: Column = serde_json::from_value(column).map_err(json)?;
        if let Some(item) = summarize(column, rows) {
            statistics.push(item);
        }
    }
    let response = StatisticsResponse {
        statistics,
        num_examples: rows,
        partial,
    };
    let body = serde_json::to_vec(&response).map_err(json)?;
    Ok(Answer {
        body: Bytes::from(body),
        stable: true,
    })
}

/// The Reference_Viewer statistics of one column, or `None` when the profile
/// cannot state them exactly.
fn summarize(column: Column, rows: u64) -> Option<ColumnStatistics> {
    let nan_count = column.nulls + column.absent;
    let nan_proportion = proportion(nan_count, rows);
    let (column_type, column_statistics) = match kind(&column.types)? {
        Kind::Number => numerical(&column, nan_count, nan_proportion)?,
        Kind::Boolean => {
            let frequencies = frequencies(&column.categories, column.types.boolean, |value| {
                let name = |value: bool| if value { "True" } else { "False" };
                value.as_bool().map(|value| name(value).to_owned())
            })?;
            let item = BoolStatistics {
                nan_count,
                nan_proportion,
                frequencies,
            };
            (ColumnType::Bool, Statistics::Bool(item))
        }
        // Only a column whose every value is among the top categories is a
        // label column. Text columns need length statistics the profile lacks.
        Kind::Text => {
            let frequencies = frequencies(&column.categories, column.types.text, |value| {
                value.as_str().map(str::to_owned)
            })?;
            let item = CategoricalStatistics {
                nan_count,
                nan_proportion,
                no_label_count: 0,
                no_label_proportion: 0.0,
                n_unique: frequencies.len() as u64,
                frequencies,
            };
            (ColumnType::StringLabel, Statistics::Categorical(item))
        }
    };
    Some(ColumnStatistics {
        column_name: column.name,
        column_type,
        column_statistics,
    })
}

/// The single value type of a column. Mixed, list, object and all-null
/// columns have none the profile can summarize.
fn kind(types: &Types) -> Option<Kind> {
    if types.array > 0 || types.object > 0 {
        return None;
    }
    match (types.boolean > 0, types.number > 0, types.text > 0) {
        (true, false, false) => Some(Kind::Boolean),
        (false, true, false) => Some(Kind::Number),
        (false, false, true) => Some(Kind::Text),
        _ => None,
    }
}

fn numerical(
    column: &Column,
    nan_count: u64,
    nan_proportion: f64,
) -> Option<(ColumnType, Statistics)> {
    let numeric = column.numeric.as_ref()?;
    // Integer extrema print without a fraction or exponent. The profile keeps
    // no Arrow type, so a float column with integral extrema reads as `int`.
    let integer = |text: &str| text.parse::<i64>().is_ok() || text.parse::<u64>().is_ok();
    let column_type = if integer(&numeric.min) && integer(&numeric.max) {
        ColumnType::Int
    } else {
        ColumnType::Float
    };
    let min: Number = serde_json::from_str(&numeric.min).ok()?;
    let max: Number = serde_json::from_str(&numeric.max).ok()?;
    let histogram = histogram(numeric, column.types.number);
    let item = Distribution {
        nan_count,
        nan_proportion,
        min: Some(min),
        max: Some(max),
        mean: None,
        median: None,
        std: None,
        histogram,
    };
    Some((column_type, Statistics::Numerical(item)))
}

/// The profile bins as a histogram, only when they tile `[min, max]` and
/// count every numeric value. Otherwise the histogram is `null`.
fn histogram(numeric: &Numeric, values: u64) -> Option<Histogram<Number>> {
    let (first, last) = (numeric.bins.first()?, numeric.bins.last()?);
    let min = numeric.min.parse::<f64>().ok()?;
    let max = numeric.max.parse::<f64>().ok()?;
    let contiguous = numeric
        .bins
        .windows(2)
        .all(|pair| pair[0].upper == pair[1].lower);
    let counted: u64 = numeric.bins.iter().map(|bin| bin.count).sum();
    if !contiguous || first.lower != min || last.upper != max || counted != values {
        return None;
    }
    let bin_edges = std::iter::once(first.lower)
        .chain(numeric.bins.iter().map(|bin| bin.upper))
        .map(Number::from_f64)
        .collect::<Option<Vec<_>>>()?;
    Some(Histogram {
        hist: numeric.bins.iter().map(|bin| bin.count).collect(),
        bin_edges,
    })
}

/// Category counts by key, only when they account for all `values`.
fn frequencies(
    categories: &[Category],
    values: u64,
    key: impl Fn(&Value) -> Option<String>,
) -> Option<BTreeMap<String, u64>> {
    let mut frequencies = BTreeMap::new();
    for category in categories {
        *frequencies.entry(key(&category.value)?).or_insert(0) += category.count;
    }
    (frequencies.values().sum::<u64>() == values).then_some(frequencies)
}

/// A share rounded to five decimals, as the Reference_Viewer writes it.
fn proportion(count: u64, rows: u64) -> f64 {
    if rows == 0 {
        return 0.0;
    }
    (count as f64 / rows as f64 * 1e5).round() / 1e5
}

fn json(error: serde_json::Error) -> ViewerError {
    Problem::from(ApiError::from(error)).into()
}
