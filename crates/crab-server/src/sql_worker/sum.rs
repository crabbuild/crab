//! Exact integer SUM without allocating a decimal array for every batch.
use std::sync::Arc;

use datafusion::{
    arrow::{
        array::{Array, ArrayRef, Decimal128Array, Int32Array, Int64Array},
        datatypes::DataType,
    },
    common::{Result, ScalarValue, internal_err},
    logical_expr::{Accumulator, AggregateUDF, Volatility, create_udaf},
};

pub(super) fn integer(input: DataType) -> Arc<AggregateUDF> {
    let result = DataType::Decimal128(38, 0);
    Arc::new(create_udaf(
        "iceberg_integer_sum",
        vec![input],
        Arc::new(result.clone()),
        Volatility::Immutable,
        Arc::new(|_| Ok(Box::<Total>::default())),
        Arc::new(vec![result]),
    ))
}

#[derive(Debug, Default)]
struct Total(Option<i128>);

impl Total {
    fn add(&mut self, value: i128) {
        // Even a full two-input product contributes at most 10^10 i64s.
        *self.0.get_or_insert(0) += value;
    }
}

impl Accumulator for Total {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        let input = &values[0];
        if input.null_count() == input.len() {
            return Ok(());
        }
        macro_rules! reduce {
            ($array:ty) => {{
                let Some(a) = input.as_any().downcast_ref::<$array>() else {
                    return internal_err!("Unexpected integer SUM array");
                };
                if a.null_count() == 0 {
                    a.values().iter().map(|&x| i128::from(x)).sum()
                } else {
                    a.iter().flatten().map(i128::from).sum()
                }
            }};
        }
        self.add(match input.data_type() {
            DataType::Int32 => reduce!(Int32Array),
            DataType::Int64 => reduce!(Int64Array),
            _ => return internal_err!("Unexpected integer SUM type"),
        });
        Ok(())
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        let Some(sums) = states[0].as_any().downcast_ref::<Decimal128Array>() else {
            return internal_err!("Invalid partial integer SUM");
        };
        for sum in sums.iter().flatten() {
            self.add(sum);
        }
        Ok(())
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        Ok(ScalarValue::Decimal128(self.0, 38, 0))
    }

    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        Ok(vec![self.evaluate()?])
    }

    fn size(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}
