//! Sort each input independently, then merge unique keys in one pass.
//! This avoids both Cartesian expansion and the SQL join cursor ceiling.
use super::{
    Fetch, InputKind, Operation, Result, ScanPlan, projection,
    scan_plan::{DIFF_BYTES, DIFF_ROW_BYTES, DIFF_ROWS},
};
use bytes::Bytes;
use datafusion::{
    arrow::{record_batch::RecordBatch, util::display::array_value_to_string},
    common::{Column, ScalarValue},
    logical_expr::Expr,
    physical_plan::SendableRecordBatchStream,
};
use futures_util::TryStreamExt;
use serde::Deserialize;
use std::{cmp::Ordering, collections::BTreeMap, sync::Arc};

#[cfg(test)]
#[path = "compare_tests.rs"]
mod tests;

#[derive(Deserialize)]
struct Schema {
    fields: Vec<Field>,
}

#[derive(Deserialize)]
struct Field {
    id: i32,
    name: String,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid comparison key")]
struct InvalidKey;

struct Cursor {
    stream: SendableRecordBatchStream,
    keys: Vec<usize>,
    batch: Option<RecordBatch>,
    row: usize,
    previous: Option<Vec<ScalarValue>>,
}

fn scalar(batch: &RecordBatch, column: usize, row: usize) -> Result<ScalarValue> {
    let value = ScalarValue::try_from_array(batch.column(column).as_ref(), row)?;
    Ok(match value {
        ScalarValue::Int32(v) => ScalarValue::Int64(v.map(i64::from)),
        ScalarValue::Float32(v) => ScalarValue::Float64(v.map(f64::from)),
        other => other,
    })
}

impl Cursor {
    async fn advance(&mut self) -> Result<bool> {
        while self
            .batch
            .as_ref()
            .is_none_or(|batch| self.row >= batch.num_rows())
        {
            self.batch = self.stream.try_next().await?;
            self.row = 0;
            if self.batch.is_none() {
                return Ok(false);
            }
        }
        let batch = self.batch.as_ref().ok_or("empty batch")?;
        let key = self
            .keys
            .iter()
            .map(|&index| scalar(batch, index, self.row))
            .collect::<Result<Vec<_>>>()?;
        if key.iter().any(ScalarValue::is_null)
            || self
                .previous
                .as_ref()
                .is_some_and(|last| last.partial_cmp(&key) != Some(Ordering::Less))
        {
            return Err(InvalidKey.into());
        }
        self.previous = Some(key);
        self.row += 1;
        Ok(true)
    }

    fn value(&self, index: usize) -> Result<Option<String>> {
        let col = self.batch.as_ref().ok_or("missing row")?.column(index);
        let row = self.row - 1;
        Ok(if col.is_null(row) {
            None
        } else {
            Some(array_value_to_string(col.as_ref(), row)?)
        })
    }

    fn current(&self, index: usize) -> Result<ScalarValue> {
        scalar(
            self.batch.as_ref().ok_or("missing row")?,
            index,
            self.row - 1,
        )
    }
}

type Fields = BTreeMap<i32, [Option<usize>; 2]>;

async fn merge(mut left: Cursor, mut right: Cursor, fields: Fields) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut unchanged = 0_u64;
    let mut changes = 0;
    let mut a = left.advance().await?;
    let mut b = right.advance().await?;
    while a || b {
        let order = if !a {
            Ordering::Greater
        } else if !b {
            Ordering::Less
        } else {
            left.previous
                .partial_cmp(&right.previous)
                .ok_or(InvalidKey)?
        };
        let added = order == Ordering::Greater;
        let removed = order == Ordering::Less;
        let mut cells = Vec::new();
        for (&id, &[before, after]) in &fields {
            let different = if added {
                after.is_some()
            } else if removed {
                before.is_some()
            } else if let (Some(i), Some(j)) = (before, after) {
                left.current(i)? != right.current(j)?
            } else {
                false
            };
            if different {
                let old = before
                    .filter(|_| !added)
                    .map(|i| left.value(i))
                    .transpose()?
                    .flatten();
                let new = after
                    .filter(|_| !removed)
                    .map(|i| right.value(i))
                    .transpose()?
                    .flatten();
                cells.push((id, old, new));
            }
        }
        if cells.is_empty() {
            unchanged += 1;
        } else {
            let source = if added { &right } else { &left };
            let keys = source
                .keys
                .iter()
                .map(|&i| source.value(i))
                .collect::<Result<Vec<_>>>()?;
            let kind = if added {
                0
            } else if removed {
                1
            } else {
                2
            };
            let offset = bytes.len();
            serde_json::to_writer(&mut bytes, &(kind, keys, cells))?;
            changes += 1;
            if changes > DIFF_ROWS
                || bytes.len() - offset > DIFF_ROW_BYTES
                || bytes.len() + 24 > DIFF_BYTES
            {
                return Ok(b"limit".to_vec());
            }
            bytes.push(b'\n');
        }
        if !added {
            a = left.advance().await?;
        }
        if !removed {
            b = right.advance().await?;
        }
    }
    bytes.extend_from_slice(unchanged.to_string().as_bytes());
    Ok(bytes)
}

pub(super) async fn run(schemas: &[Bytes], statement: &str, fetch: Fetch) -> Result<Vec<u8>> {
    let keys: Vec<i32> = serde_json::from_str(statement)?;
    if schemas.len() != 2 || keys.is_empty() {
        return Err("invalid comparison".into());
    }
    let ctx = super::context(InputKind::Iceberg)?;
    let mut fields = Fields::new();
    let mut plans = Vec::new();
    let mut frames = Vec::new();
    for (side, bytes) in schemas.iter().enumerate() {
        let schema: Schema = serde_json::from_slice(bytes)?;
        let mut plan = ScanPlan::default();
        for (index, field) in schema.fields.iter().enumerate() {
            if fields.entry(field.id).or_default()[side]
                .replace(index)
                .is_some()
                || !plan.columns.insert(field.name.clone())
            {
                return Err("ambiguous schema".into());
            }
        }
        let indices = keys
            .iter()
            .map(|id| fields.get(id).and_then(|i| i[side]).ok_or("unknown field"))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let sort = indices
            .iter()
            .map(|&i| {
                Expr::Column(Column::from_name(schema.fields[i].name.clone())).sort(true, true)
            })
            .collect();
        let provider = projection::table(
            bytes,
            Some(&plan),
            side as u8,
            fetch.clone(),
            Arc::default(),
            InputKind::Iceberg,
        )?;
        frames.push((ctx.read_table(Arc::new(provider))?.sort(sort)?, indices));
        plans.push(plan);
    }
    super::send_plans(&plans)?;
    if !matches!(
        serde_json::from_slice::<Operation>(&super::receive(1024)?)?,
        Operation::Execute
    ) {
        return Err("invalid comparison operation".into());
    }
    let mut cursors = Vec::new();
    for (frame, keys) in frames {
        cursors.push(Cursor {
            stream: frame.execute_stream().await?,
            keys,
            batch: None,
            row: 0,
            previous: None,
        });
    }
    let right = cursors.pop().ok_or("missing target")?;
    let left = cursors.pop().ok_or("missing base")?;
    match merge(left, right, fields).await {
        Err(error) if error.is::<InvalidKey>() => Ok(b"key".to_vec()),
        other => other,
    }
}
