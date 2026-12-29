use super::*;
use arrow_array::RecordBatch;
use arrow_array::{Array, Float32Array, Float64Array, Int32Array, Int64Array};
use arrow_schema::DataType;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(in crate::api::datasets) struct Stats {
    pub(in crate::api::datasets) rows: u64,
    pub(super) fields: BTreeMap<String, Field>,
    #[serde(default, skip_serializing_if = "ClassNames::is_empty")]
    pub(super) class_names: ClassNames,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Field {
    pub(super) nulls: u64,
    numbers: u64,
    booleans: u64,
    texts: u64,
    #[serde(default, skip_serializing_if = "zero")]
    arrays: u64,
    #[serde(default, skip_serializing_if = "zero")]
    objects: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    categories: Option<BTreeMap<String, u64>>,
    // Exact frequencies for small integer domains only. Dropping the entire
    // vector on overflow prevents a partial distribution being reported as exact.
    pub(super) counts: Option<Vec<u64>>,
    range: Option<(f64, f64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exact: Option<(i64, i64)>,
}

fn zero(n: &u64) -> bool {
    *n == 0
}

impl Default for Field {
    fn default() -> Self {
        Self {
            nulls: 0,
            numbers: 0,
            booleans: 0,
            texts: 0,
            arrays: 0,
            objects: 0,
            categories: Some(BTreeMap::new()),
            counts: Some(Vec::new()),
            range: None,
            exact: None,
        }
    }
}

impl Field {
    fn category(&mut self, value: &str, count: u64) {
        let Some(map) = &mut self.categories else {
            return;
        };
        // A missing map means "unknown". Never prune from a partial dictionary.
        if value.len() > 64 || (map.len() >= 16 && !map.contains_key(value)) {
            self.categories = None;
        } else {
            *map.entry(value.to_owned()).or_default() += count;
        }
    }

    fn top(&self) -> Vec<Value> {
        let mut entries: Vec<_> = self.categories.iter().flatten().collect();
        entries.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        entries
            .into_iter()
            .take(10)
            .filter_map(|(v, n)| {
                Some(json!({"value":serde_json::from_str::<Value>(v).ok()?,"count":n}))
            })
            .collect()
    }

    fn expand(&mut self, lo: f64, hi: f64) {
        self.range = Some(self.range.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
    }

    fn integers(&mut self, values: impl Iterator<Item = i64>) -> Option<(i64, i64)> {
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        for value in values {
            lo = lo.min(value);
            hi = hi.max(value);
            if let Some(counts) = &mut self.counts {
                if (0..512).contains(&value) {
                    let i = value as usize;
                    if counts.len() <= i {
                        counts.resize(i + 1, 0);
                    }
                    counts[i] += 1;
                } else {
                    self.counts = None;
                }
            }
        }
        if lo > hi {
            return None;
        }
        self.exact = Some(self.exact.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
        self.expand(lo as f64, hi as f64);
        Some((lo, hi))
    }

    fn floats(&mut self, values: impl Iterator<Item = f64>) -> Result<(), Error> {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for value in values {
            if !value.is_finite() {
                return Err(Error::Input(
                    "Non-finite values cannot be represented in dataset JSON",
                ));
            }
            lo = lo.min(value);
            hi = hi.max(value);
        }
        if lo <= hi {
            self.expand(lo, hi);
        }
        Ok(())
    }

    pub(super) fn absent(&self, rows: u64) -> u64 {
        rows.saturating_sub(
            self.numbers + self.booleans + self.texts + self.nulls + self.arrays + self.objects,
        )
    }

    fn numeric(&self) -> Option<Value> {
        let (min, max) = self.range?;
        let mut bins = Vec::new();
        if let Some(counts) = &self.counts {
            let width = ((max - min + 1.) as usize).div_ceil(10).max(1);
            for (i, part) in counts.chunks(width).enumerate() {
                let count = part.iter().sum::<u64>();
                if count > 0 {
                    bins.push(json!({"lower":i*width,"upper":(i*width+part.len()).min(max as usize+1),"count":count}));
                }
            }
        }
        let (min, max) = self.exact.map_or_else(
            || (min.to_string(), max.to_string()),
            |(a, b)| (a.to_string(), b.to_string()),
        );
        Some(json!({"min":min,"max":max,"bins":bins}))
    }
}

impl Stats {
    pub(in crate::api::datasets) fn remap(
        &mut self,
        names: &[(String, String)],
        rows: u64,
        equality: Option<&str>,
    ) -> Result<Option<(i64, i64)>, Error> {
        let mut physical = std::mem::take(&mut self.fields);
        for (source, name) in names {
            let field = physical.remove(source).unwrap_or_default();
            self.fields.insert(name.clone(), field);
        }
        if !physical.is_empty() {
            return Err(Error::Invalid);
        }
        self.rows = rows;
        Ok(equality
            .and_then(|name| self.fields.get(name))
            .and_then(|f| f.exact))
    }

    pub(in crate::api::datasets) fn possible(
        &self,
        name: &str,
        op: rows::Operator,
        value: &Value,
    ) -> bool {
        use rows::Operator;
        let Some(f) = self.fields.get(name) else {
            return true;
        };
        if value.is_null() {
            return !matches!(op, Operator::Eq) || f.nulls > 0;
        }
        if let Some(n) = value.as_i64()
            && let Some((min, max)) = f.exact
        {
            return op.intersects(min, max, n);
        }
        if (value.is_boolean() || value.is_string())
            && matches!(op, Operator::Eq)
            && let Some(map) = &f.categories
        {
            return map.contains_key(&value.to_string());
        }
        true
    }

    pub(in crate::api::datasets) fn count_only(rows: u64) -> Self {
        Self {
            rows,
            ..Self::default()
        }
    }

    pub(in crate::api::datasets) fn observe(
        &mut self,
        batch: &RecordBatch,
    ) -> Result<BTreeMap<String, (i64, i64)>, Error> {
        let mut bounds = BTreeMap::new();
        for (field, array) in batch.schema().fields().iter().zip(batch.columns()) {
            let name = field.name();
            let summary = self.fields.entry(name.clone()).or_default();
            summary.nulls += array.logical_null_count() as u64;
            let n = (array.len() - array.logical_null_count()) as u64;
            if n == 0 {
                continue;
            }
            if let Some(values) = array.as_any().downcast_ref::<Int64Array>() {
                summary.numbers += n;
                if let Some(range) = summary.integers(values.iter().flatten()) {
                    bounds.insert(name.clone(), range);
                }
            } else if let Some(values) = array.as_any().downcast_ref::<Int32Array>() {
                summary.numbers += n;
                if let Some(range) = summary.integers(values.iter().flatten().map(i64::from)) {
                    bounds.insert(name.clone(), range);
                }
            } else {
                summary.counts = None;
                match array.data_type() {
                    DataType::Timestamp(..) | DataType::Date32 | DataType::Date64 => {
                        summary.texts += n;
                        summary.categories = None;
                    }
                    DataType::Utf8 | DataType::LargeUtf8 => {
                        use arrow_array::cast::AsArray;
                        summary.texts += n;
                        if summary.categories.is_some() {
                            let values = array.as_string_opt::<i32>();
                            let large = array.as_string_opt::<i64>();
                            for row in 0..array.len() {
                                if array.is_null(row) {
                                    continue;
                                }
                                let value = if let Some(values) = values {
                                    values.value(row)
                                } else {
                                    large.ok_or(Error::Invalid)?.value(row)
                                };
                                if value.len() > 64 {
                                    summary.categories = None;
                                    break;
                                }
                                summary.category(&serde_json::to_string(value)?, 1);
                                if summary.categories.is_none() {
                                    break;
                                }
                            }
                        }
                    }
                    DataType::Boolean => {
                        summary.booleans += n;
                        let yes = array
                            .as_any()
                            .downcast_ref::<arrow_array::BooleanArray>()
                            .ok_or(Error::Invalid)?
                            .true_count() as u64;
                        if yes > 0 {
                            summary.category("true", yes);
                        }
                        if yes < n {
                            summary.category("false", n - yes);
                        }
                    }
                    DataType::Struct(_) => summary.objects += n,
                    DataType::List(_) | DataType::LargeList(_) | DataType::FixedSizeList(..) => {
                        summary.arrays += n
                    }
                    DataType::Float64 => {
                        summary.numbers += n;
                        summary.floats(
                            array
                                .as_any()
                                .downcast_ref::<Float64Array>()
                                .ok_or(Error::Invalid)?
                                .iter()
                                .flatten(),
                        )?;
                    }
                    DataType::Float32 => {
                        summary.numbers += n;
                        summary.floats(
                            array
                                .as_any()
                                .downcast_ref::<Float32Array>()
                                .ok_or(Error::Invalid)?
                                .iter()
                                .flatten()
                                .map(f64::from),
                        )?;
                    }
                    _ => {
                        return Err(Error::Input(
                            "Columnar preparation requires supported scalar Parquet columns",
                        ));
                    }
                }
            }
        }
        self.rows += batch.num_rows() as u64;
        Ok(bounds)
    }

    pub(in crate::api::datasets) fn merge(&mut self, other: Stats) -> Result<(), Error> {
        // File profiles can be restored independently from checkpoints.
        // Only label a column when every file agrees on its entire dictionary.
        if self.rows == 0 {
            self.class_names = other.class_names;
        } else {
            self.class_names
                .retain(|name, names| other.class_names.get(name) == Some(names));
        }
        self.rows = self.rows.checked_add(other.rows).ok_or(Error::Invalid)?;
        for (name, field) in other.fields {
            let entry = self.fields.entry(name).or_default();
            entry.nulls += field.nulls;
            entry.exact = match (entry.exact, field.exact) {
                (Some((a, b)), Some((x, y))) => Some((a.min(x), b.max(y))),
                (None, range) if entry.numbers == 0 => range,
                (range, None) if field.numbers == 0 => range,
                _ => None,
            };
            entry.numbers += field.numbers;
            entry.booleans += field.booleans;
            entry.texts += field.texts;
            entry.objects += field.objects;
            entry.arrays += field.arrays;
            if let Some(items) = field.categories {
                for (key, n) in items {
                    entry.category(&key, n);
                }
            } else {
                entry.categories = None;
            }
            if let Some((lo, hi)) = field.range {
                entry.expand(lo, hi);
            }
            if let (Some(counts), Some(add)) = (&mut entry.counts, field.counts) {
                counts.resize(counts.len().max(add.len()), 0);
                for (target, increment) in counts.iter_mut().zip(add) {
                    *target += increment;
                }
            } else {
                entry.counts = None;
            }
        }
        if self.fields.len() > MAX_COLUMN_COUNT {
            return Err(Error::Input("Too many distinct Parquet fields"));
        }
        Ok(())
    }

    pub(super) fn export_schema(&self) -> crate::cells::repository::dataset_exports::Schema {
        use crate::cells::repository::dataset_exports::Field as Kind;
        self.fields
            .iter()
            .map(|(name, field)| {
                let count =
                    field.numbers + field.texts + field.booleans + field.objects + field.arrays;
                let kind = if count == 0 {
                    Kind::Null
                } else if field.texts == count {
                    Kind::Text
                } else if field.booleans == count {
                    Kind::Bool
                } else if field.numbers == count && field.exact.is_some() {
                    Kind::Int
                } else {
                    Kind::Json
                };
                (name.clone(), kind)
            })
            .collect()
    }

    pub(in crate::api::datasets) fn profile(&self) -> Vec<Value> {
        self.fields.iter().map(|(name,field)|json!({
            "name":name,"absent":field.absent(self.rows),"nulls":field.nulls,
            "types":{"boolean":field.booleans,"number":field.numbers,"text":field.texts,"array":field.arrays,"object":field.objects},
            "numeric":field.numeric(),"categories":field.top(),
        })).collect()
    }
}
