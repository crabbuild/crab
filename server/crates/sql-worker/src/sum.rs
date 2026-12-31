//! Exact integer SUM and AVG state without allocating a decimal array for every batch.
use std::sync::Arc;

use datafusion::{
    arrow::{
        array::{Array, ArrayRef, Decimal128Array, Int32Array, Int64Array, UInt64Array},
        datatypes::DataType,
    },
    common::{Result, ScalarValue, internal_err},
    logical_expr::{Accumulator, AggregateUDF, Volatility, create_udaf},
};

pub(super) fn integer(input: DataType, average: bool) -> Arc<AggregateUDF> {
    let decimal = DataType::Decimal128(38, 0);
    let (name, result, state) = if average {
        (
            "iceberg_integer_avg",
            DataType::Float64,
            vec![decimal, DataType::UInt64],
        )
    } else {
        ("iceberg_integer_sum", decimal.clone(), vec![decimal])
    };
    Arc::new(create_udaf(
        name,
        vec![input],
        Arc::new(result),
        Volatility::Immutable,
        Arc::new(move |_| {
            Ok(Box::new(Total {
                sum: None,
                count: average.then_some(0),
            }))
        }),
        Arc::new(state),
    ))
}

#[derive(Debug)]
struct Total {
    sum: Option<i128>,
    count: Option<u64>,
}

impl Total {
    fn add(&mut self, value: i128) {
        // Even a full two-input product contributes at most 10^10 i64s.
        *self.sum.get_or_insert(0) += value;
    }
}

impl Accumulator for Total {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        let input = &values[0];
        if input.null_count() == input.len() {
            return Ok(());
        }
        if let Some(count) = &mut self.count {
            *count += (input.len() - input.null_count()) as u64;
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
        if let Some(count) = &mut self.count {
            let Some(counts) = states
                .get(1)
                .and_then(|a| a.as_any().downcast_ref::<UInt64Array>())
            else {
                return internal_err!("Invalid partial integer AVG");
            };
            if counts.len() != sums.len() || counts.null_count() != 0 {
                return internal_err!("Invalid partial integer AVG counts");
            }
            *count += counts.values().iter().sum::<u64>();
        }
        for sum in sums.iter().flatten() {
            self.add(sum);
        }
        Ok(())
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        Ok(match self.count {
            Some(0) => ScalarValue::Float64(None),
            Some(n) => ScalarValue::Float64(self.sum.map(|sum| sum as f64 / n as f64)),
            None => ScalarValue::Decimal128(self.sum, 38, 0),
        })
    }

    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        let mut state = vec![ScalarValue::Decimal128(self.sum, 38, 0)];
        if let Some(count) = self.count {
            state.push(ScalarValue::UInt64(Some(count)));
        }
        Ok(state)
    }

    fn size(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}
