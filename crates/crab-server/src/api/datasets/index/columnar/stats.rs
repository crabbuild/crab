use super::*;
use arrow_array::{Array, Float32Array, Float64Array, Int32Array, Int64Array};
use arrow_schema::DataType;

#[derive(Default, Serialize, Deserialize)]
pub(in crate::api::datasets::index) struct Stats {
    pub(in crate::api::datasets::index) rows: u64,
    pub(super) fields: BTreeMap<String, Field>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Field {
    pub(super) nulls: u64,
    numbers: u64,
    booleans: u64,
    texts: u64,
    // Exact frequencies for small integer domains only. Dropping the entire
    // vector on overflow prevents a partial distribution being reported as exact.
    pub(super) counts: Option<Vec<u64>>,
    range: Option<(f64, f64)>,
}

impl Default for Field {
    fn default() -> Self {
        Self {
            nulls: 0,
            numbers: 0,
            booleans: 0,
            texts: 0,
            counts: Some(Vec::new()),
            range: None,
        }
    }
}

impl Field {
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
        rows.saturating_sub(self.numbers + self.booleans + self.texts + self.nulls)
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
        Some(json!({"min":min.to_string(),"max":max.to_string(),"bins":bins}))
    }
}

impl Stats {
    pub(super) fn observe(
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
                    DataType::Timestamp(..)
                    | DataType::Date32
                    | DataType::Date64
                    | DataType::Utf8
                    | DataType::LargeUtf8 => summary.texts += n,
                    DataType::Boolean => summary.booleans += n,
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

    pub(super) fn merge(&mut self, other: Stats) -> Result<(), Error> {
        self.rows = self.rows.checked_add(other.rows).ok_or(Error::Invalid)?;
        for (name, field) in other.fields {
            let entry = self.fields.entry(name).or_default();
            entry.nulls += field.nulls;
            entry.numbers += field.numbers;
            entry.booleans += field.booleans;
            entry.texts += field.texts;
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

    pub(in crate::api::datasets::index) fn profile(&self) -> Vec<Value> {
        self.fields.iter().map(|(name,field)|json!({
            "name":name,"absent":field.absent(self.rows),"nulls":field.nulls,
            "types":{"boolean":field.booleans,"number":field.numbers,"text":field.texts,"array":0,"object":0},
            "numeric":field.numeric(),"categories":[],
        })).collect()
    }
}
