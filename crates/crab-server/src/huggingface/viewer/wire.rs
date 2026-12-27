//! Dataset Viewer response bodies.
//!
//! Field names are the Reference_Viewer names. Each type names its schema in
//! `tests/fixtures/huggingface-viewer/openapi.json`; `wire_tests.rs` checks
//! serialized values against that document, so a renamed or extra field fails
//! there instead of in a Hugging Face client.

use std::collections::BTreeMap;

use serde::{Serialize, Serializer};
use serde_json::{Map, Number, Value, value::RawValue};

/// `FeatureItem`: one column and its Hugging Face feature `type` JSON.
#[derive(Debug, Serialize)]
pub(super) struct Feature {
    pub(super) feature_idx: usize,
    pub(super) name: String,
    pub(super) r#type: Value,
}

/// `RowItem`: one row keyed by column name.
#[derive(Debug, Serialize)]
pub(super) struct RowItem {
    pub(super) row_idx: u64,
    pub(super) row: Map<String, Value>,
    pub(super) truncated_cells: Vec<String>,
}

/// `PaginatedResponse`, shared by `/rows`, `/search` and `/filter`.
#[derive(Debug, Serialize)]
pub(super) struct RowsResponse {
    pub(super) features: Vec<Feature>,
    pub(super) rows: Vec<RowItem>,
    pub(super) num_rows_total: u64,
    pub(super) num_rows_per_page: u32,
    pub(super) partial: bool,
}

/// `FirstRowsResponse`.
#[derive(Debug, Serialize)]
pub(super) struct FirstRowsResponse {
    pub(super) dataset: String,
    pub(super) config: String,
    pub(super) split: String,
    pub(super) features: Vec<Feature>,
    pub(super) rows: Vec<RowItem>,
    pub(super) truncated: bool,
}

/// `SplitItem`.
#[derive(Debug, Serialize)]
pub(super) struct SplitItem {
    pub(super) dataset: String,
    pub(super) config: String,
    pub(super) split: String,
}

/// `ConfigItem`.
#[derive(Debug, Serialize)]
pub(super) struct ConfigItem {
    pub(super) dataset: String,
    pub(super) config: String,
}

/// `CustomError`: the Viewer error body.
#[derive(Debug, Serialize)]
pub(super) struct CustomError {
    pub(super) error: String,
}

/// `FailedConfigItem`.
#[derive(Debug, Serialize)]
pub(super) struct FailedConfigItem {
    pub(super) dataset: String,
    pub(super) config: String,
    pub(super) error: CustomError,
}

/// `SplitsResponse`. The Reference_Viewer reports `pending` and `failed` per
/// Configuration, so a Configuration appears once if any of its Splits does.
#[derive(Debug, Serialize)]
pub(super) struct SplitsResponse {
    pub(super) splits: Vec<SplitItem>,
    pub(super) pending: Vec<ConfigItem>,
    pub(super) failed: Vec<FailedConfigItem>,
}

/// `IsValidResponse`.
#[derive(Debug, Serialize)]
pub(super) struct IsValid {
    pub(super) viewer: bool,
    pub(super) preview: bool,
    pub(super) search: bool,
    pub(super) filter: bool,
    pub(super) statistics: bool,
}

/// `Job`: a processing step that is pending or failed. `split` is `null` for
/// Configuration-level steps.
#[derive(Debug, Serialize)]
pub(super) struct Job {
    pub(super) dataset: String,
    pub(super) config: String,
    pub(super) split: Option<String>,
    pub(super) kind: String,
}

/// `SplitHubFile`: one Parquet file of a Split.
#[derive(Debug, Serialize)]
pub(super) struct ParquetFile {
    pub(super) dataset: String,
    pub(super) config: String,
    pub(super) split: String,
    pub(super) url: String,
    pub(super) filename: String,
    pub(super) size: u64,
}

/// `ParquetResponse`.
#[derive(Debug, Serialize)]
pub(super) struct ParquetResponse {
    pub(super) parquet_files: Vec<ParquetFile>,
    pub(super) pending: Vec<Job>,
    pub(super) failed: Vec<Job>,
    pub(super) partial: bool,
}

/// `InfoResponse`. `dataset_info` is a `DatasetInfo`, or an `Ordered` map of
/// them keyed by Configuration for dataset-level requests.
#[derive(Debug, Serialize)]
pub(super) struct InfoResponse<T> {
    pub(super) dataset_info: T,
    pub(super) pending: Vec<Job>,
    pub(super) failed: Vec<Job>,
    pub(super) partial: bool,
}

/// A `datasets.DatasetInfo` dump for one Configuration, with the fields the
/// Reference_Viewer writes for Parquet-built Configurations.
#[derive(Debug, Serialize)]
pub(super) struct DatasetInfo {
    pub(super) description: String,
    pub(super) citation: String,
    pub(super) homepage: String,
    pub(super) license: String,
    /// `Features.to_dict()` JSON, embedded as written so column and struct
    /// field order survive without relying on `serde_json` key order.
    pub(super) features: Box<RawValue>,
    pub(super) builder_name: String,
    pub(super) dataset_name: String,
    pub(super) config_name: String,
    pub(super) version: Version,
    pub(super) splits: Ordered<SplitInfo>,
    pub(super) download_size: u64,
    pub(super) dataset_size: u64,
}

/// `datasets.Version`.
#[derive(Debug, Serialize)]
pub(super) struct Version {
    pub(super) version_str: String,
    pub(super) major: u32,
    pub(super) minor: u32,
    pub(super) patch: u32,
}

/// `datasets.SplitInfo`. `dataset_name` is `null` for Parquet-built
/// Configurations, as in the Reference_Viewer.
#[derive(Debug, Serialize)]
pub(super) struct SplitInfo {
    pub(super) name: String,
    pub(super) num_bytes: u64,
    pub(super) num_examples: u64,
    pub(super) dataset_name: Option<String>,
}

/// A JSON object whose keys keep insertion order, such as Splits in layout
/// order. `serde_json::Map` sorts keys unless `preserve_order` is enabled.
#[derive(Debug)]
pub(super) struct Ordered<T>(pub(super) Vec<(String, T)>);

impl<T: Serialize> Serialize for Ordered<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(key, value)| (key, value)))
    }
}

/// `DatasetSize`.
#[derive(Debug, Serialize)]
pub(super) struct DatasetSize {
    pub(super) dataset: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) num_bytes_original_files: Option<u64>,
    pub(super) num_bytes_parquet_files: u64,
    pub(super) num_bytes_memory: u64,
    pub(super) num_rows: u64,
    pub(super) estimated_num_rows: Option<u64>,
}

/// `ConfigSize`.
#[derive(Debug, Serialize)]
pub(super) struct ConfigSize {
    pub(super) dataset: String,
    pub(super) config: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) num_bytes_original_files: Option<u64>,
    pub(super) num_bytes_parquet_files: u64,
    pub(super) num_bytes_memory: u64,
    pub(super) num_rows: u64,
    pub(super) num_columns: u64,
    pub(super) estimated_num_rows: Option<u64>,
}

/// `SplitSize`.
#[derive(Debug, Serialize)]
pub(super) struct SplitSize {
    pub(super) dataset: String,
    pub(super) config: String,
    pub(super) split: String,
    pub(super) num_bytes_parquet_files: u64,
    pub(super) num_bytes_memory: u64,
    pub(super) num_rows: u64,
    pub(super) num_columns: u64,
    pub(super) estimated_num_rows: Option<u64>,
}

/// The `size` object of `DatasetSizeResponse`.
#[derive(Debug, Serialize)]
pub(super) struct DatasetSizes {
    pub(super) dataset: DatasetSize,
    pub(super) configs: Vec<ConfigSize>,
    pub(super) splits: Vec<SplitSize>,
}

/// `DatasetSizeResponse`, the `/size` body without `config`.
#[derive(Debug, Serialize)]
pub(super) struct DatasetSizeResponse {
    pub(super) size: DatasetSizes,
    pub(super) pending: Vec<Job>,
    pub(super) failed: Vec<Job>,
    pub(super) partial: bool,
}

/// The `size` object of `ConfigSizeResponse`.
#[derive(Debug, Serialize)]
pub(super) struct ConfigSizes {
    pub(super) config: ConfigSize,
    pub(super) splits: Vec<SplitSize>,
}

/// `ConfigSizeResponse`, the `/size` body with `config`. The document has no
/// `pending` or `failed` here.
#[derive(Debug, Serialize)]
pub(super) struct ConfigSizeResponse {
    pub(super) size: ConfigSizes,
    pub(super) partial: bool,
}

/// `StatisticsResponse`.
#[derive(Debug, Serialize)]
pub(super) struct StatisticsResponse {
    pub(super) statistics: Vec<ColumnStatistics>,
    pub(super) num_examples: u64,
    pub(super) partial: bool,
}

/// `StatisticsPerColumnItem`.
#[derive(Debug, Serialize)]
pub(super) struct ColumnStatistics {
    pub(super) column_name: String,
    pub(super) column_type: ColumnType,
    pub(super) column_statistics: Statistics,
}

/// `ColumnType`.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ColumnType {
    Float,
    Int,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the profile records no class labels yet")
    )]
    ClassLabel,
    StringLabel,
    #[expect(
        dead_code,
        reason = "text statistics need length data the profile lacks"
    )]
    StringText,
    Bool,
    #[expect(
        dead_code,
        reason = "list statistics need length data the profile lacks"
    )]
    List,
    #[expect(dead_code, reason = "media columns have no profile statistics yet")]
    Audio,
    #[expect(dead_code, reason = "media columns have no profile statistics yet")]
    Image,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the profile records no datetime type yet")
    )]
    Datetime,
}

/// `SupportedStatistics`. Variants serialize without a tag, as the document's
/// `anyOf` expects.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(super) enum Statistics {
    /// `NumericalStatisticsItem`. `Number` keeps integer columns' `min`,
    /// `max` and bin edges as JSON integers, as the Reference_Viewer writes them.
    Numerical(Distribution<Number>),
    /// `DatetimeStatisticsItem`, with ISO 8601 strings.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the profile records no datetime type yet")
    )]
    Datetime(Distribution<String>),
    Categorical(CategoricalStatistics),
    Bool(BoolStatistics),
}

/// The shared shape of `NumericalStatisticsItem` and `DatetimeStatisticsItem`.
#[derive(Debug, Serialize)]
pub(super) struct Distribution<T> {
    pub(super) nan_count: u64,
    pub(super) nan_proportion: f64,
    pub(super) min: Option<T>,
    pub(super) max: Option<T>,
    pub(super) mean: Option<T>,
    pub(super) median: Option<T>,
    pub(super) std: Option<T>,
    pub(super) histogram: Option<Histogram<T>>,
}

/// `Histogram` and `DatetimeHistogram`.
#[derive(Debug, Serialize)]
pub(super) struct Histogram<T> {
    pub(super) hist: Vec<u64>,
    pub(super) bin_edges: Vec<T>,
}

/// `CategoricalStatisticsItem`.
#[derive(Debug, Serialize)]
pub(super) struct CategoricalStatistics {
    pub(super) nan_count: u64,
    pub(super) nan_proportion: f64,
    pub(super) no_label_count: u64,
    pub(super) no_label_proportion: f64,
    pub(super) n_unique: u64,
    pub(super) frequencies: BTreeMap<String, u64>,
}

/// `BoolStatisticsItem`. Keys are `"True"` and `"False"`.
#[derive(Debug, Serialize)]
pub(super) struct BoolStatistics {
    pub(super) nan_count: u64,
    pub(super) nan_proportion: f64,
    pub(super) frequencies: BTreeMap<String, u64>,
}

#[cfg(test)]
#[path = "wire_tests.rs"]
pub(super) mod tests;
