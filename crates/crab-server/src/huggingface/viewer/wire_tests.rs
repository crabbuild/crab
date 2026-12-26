use std::{collections::BTreeMap, path::Path};

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::*;

/// The recorded Reference_Viewer document. See the fixture README for its
/// source commit.
pub(in crate::huggingface) fn document() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/huggingface-viewer/openapi.json");
    let text = std::fs::read_to_string(&path).expect("read recorded OpenAPI document");
    serde_json::from_str(&text).expect("parse recorded OpenAPI document")
}

/// Checks `value` against an OpenAPI 3.1 schema subset: `$ref`, `oneOf` and
/// `anyOf` (any branch), `nullable`, `enum`, `type`, `required`, `items` and
/// `additionalProperties`. Object keys outside `properties` fail unless
/// `additionalProperties` names a schema, so every field name must appear in
/// the document.
fn check(root: &Value, schema: &Value, value: &Value, at: &str) -> Result<(), String> {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        let pointer = reference.trim_start_matches('#');
        let target = root
            .pointer(pointer)
            .ok_or_else(|| format!("{at}: unresolved {reference}"))?;
        return check(root, target, value, at);
    }
    if value.is_null() && schema.get("nullable") == Some(&Value::Bool(true)) {
        return Ok(());
    }
    for combinator in ["oneOf", "anyOf"] {
        if let Some(branches) = schema.get(combinator).and_then(Value::as_array) {
            return if branches
                .iter()
                .any(|branch| check(root, branch, value, at).is_ok())
            {
                Ok(())
            } else {
                Err(format!("{at}: {value} matches no {combinator} branch"))
            };
        }
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        return Err(format!("{at}: {value} is not in the enum"));
    }
    let matches = match schema.get("type").and_then(Value::as_str) {
        None => true,
        Some("object") => value.is_object(),
        Some("array") => value.is_array(),
        Some("string") => value.is_string(),
        Some("boolean") => value.is_boolean(),
        Some("integer") => value.is_i64() || value.is_u64(),
        Some("number") => value.is_number(),
        Some("null") => value.is_null(),
        Some(other) => return Err(format!("{at}: unhandled type {other}")),
    };
    if !matches {
        return Err(format!("{at}: {value} is not {}", schema["type"]));
    }
    if let Some(items) = value.as_array() {
        let item = schema.get("items").unwrap_or(&Value::Null);
        for (index, element) in items.iter().enumerate() {
            check(root, item, element, &format!("{at}[{index}]"))?;
        }
    }
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    for name in schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = name.as_str().unwrap_or_default();
        if !object.contains_key(name) {
            return Err(format!("{at}: missing required {name}"));
        }
    }
    let properties = schema.get("properties").and_then(Value::as_object);
    let additional = schema.get("additionalProperties").filter(|s| s.is_object());
    // A free-form object such as `dataset_info` declares no properties.
    if properties.is_none() && additional.is_none() {
        return Ok(());
    }
    for (key, field) in object {
        let at = format!("{at}.{key}");
        match (properties.and_then(|p| p.get(key)), additional) {
            (Some(property), _) | (None, Some(property)) => check(root, property, field, &at)?,
            (None, None) => return Err(format!("{at}: not in the document")),
        }
    }
    Ok(())
}

/// Checks `value` against the document's `components/schemas/{schema}`.
/// Router tests reach it through `viewer::conforms`.
pub(in crate::huggingface) fn against(
    root: &Value,
    schema: &str,
    value: impl Serialize,
) -> Result<(), String> {
    let value = serde_json::to_value(value).map_err(|error| error.to_string())?;
    let reference = format!("#/components/schemas/{schema}");
    check(root, &json!({ "$ref": reference }), &value, &reference)
}

fn feature() -> Feature {
    Feature {
        feature_idx: 0,
        name: "text".to_owned(),
        r#type: json!({ "_type": "Value", "dtype": "string" }),
    }
}

fn row() -> RowItem {
    let mut row = Map::new();
    row.insert("text".to_owned(), json!("hello"));
    row.insert("label".to_owned(), json!(u64::MAX));
    row.insert("missing".to_owned(), Value::Null);
    RowItem {
        row_idx: 0,
        row,
        truncated_cells: vec!["text".to_owned()],
    }
}

fn job() -> Job {
    Job {
        dataset: "a/b".to_owned(),
        config: "default".to_owned(),
        split: None,
        kind: "config-parquet".to_owned(),
    }
}

fn split_size() -> SplitSize {
    SplitSize {
        dataset: "a/b".to_owned(),
        config: "default".to_owned(),
        split: "train".to_owned(),
        num_bytes_parquet_files: 10,
        num_bytes_memory: 20,
        num_rows: 3,
        num_columns: 2,
        estimated_num_rows: None,
    }
}

fn config_size() -> ConfigSize {
    ConfigSize {
        dataset: "a/b".to_owned(),
        config: "default".to_owned(),
        num_bytes_original_files: Some(9),
        num_bytes_parquet_files: 10,
        num_bytes_memory: 20,
        num_rows: 3,
        num_columns: 2,
        estimated_num_rows: Some(3),
    }
}

fn column(column_type: ColumnType, column_statistics: Statistics) -> ColumnStatistics {
    ColumnStatistics {
        column_name: "c".to_owned(),
        column_type,
        column_statistics,
    }
}

fn statistics() -> StatisticsResponse {
    let numbers = Distribution {
        nan_count: 0,
        nan_proportion: 0.0,
        min: Some(0.into()),
        max: Some(9.into()),
        mean: serde_json::Number::from_f64(4.5),
        median: Some(4.into()),
        std: serde_json::Number::from_f64(2.87),
        histogram: Some(Histogram {
            hist: vec![5, 5],
            bin_edges: vec![0.into(), 5.into(), 9.into()],
        }),
    };
    let dates = Distribution {
        nan_count: 1,
        nan_proportion: 0.5,
        min: Some("2024-01-01 00:00:00".to_owned()),
        max: Some("2024-01-02 00:00:00".to_owned()),
        mean: Some("2024-01-01 12:00:00".to_owned()),
        median: Some("2024-01-01 12:00:00".to_owned()),
        std: Some("0:00:00".to_owned()),
        histogram: None,
    };
    StatisticsResponse {
        statistics: vec![
            column(ColumnType::Int, Statistics::Numerical(numbers)),
            column(ColumnType::Datetime, Statistics::Datetime(dates)),
            column(
                ColumnType::ClassLabel,
                Statistics::Categorical(CategoricalStatistics {
                    nan_count: 0,
                    nan_proportion: 0.0,
                    no_label_count: 0,
                    no_label_proportion: 0.0,
                    n_unique: 1,
                    frequencies: BTreeMap::from([("neg".to_owned(), 2)]),
                }),
            ),
            column(
                ColumnType::Bool,
                Statistics::Bool(BoolStatistics {
                    nan_count: 0,
                    nan_proportion: 0.0,
                    frequencies: BTreeMap::from([("True".to_owned(), 2)]),
                }),
            ),
        ],
        num_examples: 2,
        partial: false,
    }
}

#[test]
fn responses_match_recorded_reference_viewer_schemas() {
    let root = document();
    let cases: Vec<(&str, Result<(), String>)> = vec![
        (
            "PaginatedResponse",
            against(
                &root,
                "PaginatedResponse",
                RowsResponse {
                    features: vec![feature()],
                    rows: vec![row()],
                    num_rows_total: 1,
                    num_rows_per_page: 100,
                    partial: false,
                },
            ),
        ),
        (
            "FirstRowsResponse",
            against(
                &root,
                "FirstRowsResponse",
                FirstRowsResponse {
                    dataset: "a/b".to_owned(),
                    config: "default".to_owned(),
                    split: "train".to_owned(),
                    features: vec![feature()],
                    rows: vec![row()],
                    truncated: false,
                },
            ),
        ),
        (
            "SplitsResponse",
            against(
                &root,
                "SplitsResponse",
                SplitsResponse {
                    splits: vec![SplitItem {
                        dataset: "a/b".to_owned(),
                        config: "default".to_owned(),
                        split: "train".to_owned(),
                    }],
                    pending: vec![ConfigItem {
                        dataset: "a/b".to_owned(),
                        config: "other".to_owned(),
                    }],
                    failed: vec![FailedConfigItem {
                        dataset: "a/b".to_owned(),
                        config: "broken".to_owned(),
                        error: CustomError {
                            error: "unsupported".to_owned(),
                        },
                    }],
                },
            ),
        ),
        (
            "IsValidResponse",
            against(
                &root,
                "IsValidResponse",
                IsValid {
                    viewer: true,
                    preview: true,
                    search: false,
                    filter: false,
                    statistics: false,
                },
            ),
        ),
        (
            "ParquetResponse",
            against(
                &root,
                "ParquetResponse",
                ParquetResponse {
                    parquet_files: vec![ParquetFile {
                        dataset: "a/b".to_owned(),
                        config: "default".to_owned(),
                        split: "train".to_owned(),
                        url: "https://hub.example/datasets/a/b/resolve/refs%2Fconvert%2Fparquet/default/train/0000.parquet".to_owned(),
                        filename: "0000.parquet".to_owned(),
                        size: 10,
                    }],
                    pending: vec![job()],
                    failed: Vec::new(),
                    partial: false,
                },
            ),
        ),
        (
            "InfoResponse",
            against(
                &root,
                "InfoResponse",
                InfoResponse {
                    dataset_info: Map::from_iter([(
                        "default".to_owned(),
                        json!({ "features": {}, "splits": {} }),
                    )]),
                    pending: Vec::new(),
                    failed: vec![job()],
                    partial: true,
                },
            ),
        ),
        (
            "DatasetSizeResponse",
            against(
                &root,
                "DatasetSizeResponse",
                DatasetSizeResponse {
                    size: DatasetSizes {
                        dataset: DatasetSize {
                            dataset: "a/b".to_owned(),
                            num_bytes_original_files: None,
                            num_bytes_parquet_files: 10,
                            num_bytes_memory: 20,
                            num_rows: 3,
                            estimated_num_rows: None,
                        },
                        configs: vec![config_size()],
                        splits: vec![split_size()],
                    },
                    pending: Vec::new(),
                    failed: Vec::new(),
                    partial: false,
                },
            ),
        ),
        (
            "ConfigSizeResponse",
            against(
                &root,
                "ConfigSizeResponse",
                ConfigSizeResponse {
                    size: ConfigSizes {
                        config: config_size(),
                        splits: vec![split_size()],
                    },
                    partial: false,
                },
            ),
        ),
        (
            "StatisticsResponse",
            against(&root, "StatisticsResponse", statistics()),
        ),
    ];
    let failures: Vec<String> = cases
        .into_iter()
        .filter_map(|(name, result)| result.err().map(|error| format!("{name}: {error}")))
        .collect();
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn schema_check_rejects_fields_missing_from_the_document() {
    #[derive(Serialize)]
    struct Renamed {
        dataset: &'static str,
        configuration: &'static str,
    }
    let result = against(
        &document(),
        "ConfigItem",
        Renamed {
            dataset: "a/b",
            configuration: "default",
        },
    );
    assert!(result.is_err());
}
