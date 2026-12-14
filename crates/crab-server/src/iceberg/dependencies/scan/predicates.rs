//! Inclusive pruning. Unknown evidence always keeps a candidate.
use crate::iceberg::{
    dependencies::{Partition, PartitionValue, optional},
    scan_plan::{Comparison, Literal, Predicate},
};
use apache_avro::types::Value as Avro;
use parquet::{
    basic::ConvertedType,
    file::{metadata::ColumnChunkMetaData, statistics::Statistics},
};
use serde_json::Value;

#[derive(Clone, Copy)]
enum Kind {
    Int,
    Long,
    String,
    Boolean,
}

impl Kind {
    fn accepts(self, v: &Literal) -> bool {
        matches!(
            (self, v),
            (Self::Int | Self::Long, Literal::Integer(_))
                | (Self::String, Literal::String(_))
                | (Self::Boolean, Literal::Boolean(_))
        )
    }

    fn decode(self, bytes: &[u8]) -> Option<Literal> {
        Some(match self {
            // Old int partitions can still be present after promotion.
            Self::Long if bytes.len() == 8 => {
                Literal::Integer(i64::from_le_bytes(bytes.try_into().ok()?))
            }
            Self::Int | Self::Long => {
                Literal::Integer(i64::from(i32::from_le_bytes(bytes.try_into().ok()?)))
            }
            Self::Boolean => Literal::Boolean(match bytes {
                [0] => false,
                [1] => true,
                _ => return None,
            }),
            Self::String => Literal::String(std::str::from_utf8(bytes).ok()?.to_owned()),
        })
    }
}

pub(super) struct Filter {
    id: i32,
    kind: Kind,
    test: Predicate,
}

impl Filter {
    pub(super) fn range(id: i32, lower: i64, upper: i64) -> [Self; 2] {
        [(Comparison::Ge, lower), (Comparison::Le, upper)].map(|(op, value)| Self {
            id,
            kind: Kind::Long,
            test: Predicate::Compare(op, Literal::Integer(value)),
        })
    }

    pub(super) fn bind(id: i32, typ: &Value, test: &Predicate) -> Option<Self> {
        let kind = match typ.as_str()? {
            "int" => Kind::Int,
            "long" => Kind::Long,
            "boolean" => Kind::Boolean,
            "string" => Kind::String,
            _ => return None,
        };
        let compatible = match test {
            Predicate::Compare(_, value) => kind.accepts(value),
            Predicate::In(values) => !values.is_empty() && values.iter().all(|v| kind.accepts(v)),
            Predicate::IsNull(_) => true,
        };
        compatible.then(|| Self {
            id,
            kind,
            test: test.clone(),
        })
    }

    fn possible(&self, min: &Literal, max: &Literal) -> bool {
        if min > max || !self.kind.accepts(min) || !self.kind.accepts(max) {
            return true;
        }
        match &self.test {
            Predicate::IsNull(_) => true,
            Predicate::In(values) => values.iter().any(|v| min <= v && v <= max),
            Predicate::Compare(op, v) => match op {
                Comparison::Eq => min <= v && v <= max,
                Comparison::Ne => min != v || max != v,
                Comparison::Lt => min < v,
                Comparison::Le => min <= v,
                Comparison::Gt => max > v,
                Comparison::Ge => max >= v,
            },
        }
    }

    fn identity(&self, field: &Value) -> bool {
        field["source-id"] == self.id && field["transform"] == "identity"
    }

    pub(super) fn partition(&self, specs: &[Value], partition: &Partition) -> bool {
        let Some(fields) = fields(specs, partition.spec_id) else {
            return true;
        };
        fields.iter().filter(|f| self.identity(f)).all(|field| {
            let Some(id) = field["field-id"]
                .as_i64()
                .and_then(|i| i32::try_from(i).ok())
            else {
                return true;
            };
            let v = match partition.values.get(&id) {
                Some(PartitionValue::Null) => return matches!(self.test, Predicate::IsNull(true)),
                Some(PartitionValue::Int(v)) => Literal::Integer(i64::from(*v)),
                Some(PartitionValue::Long(v)) => Literal::Integer(*v),
                Some(PartitionValue::String(v)) => Literal::String(v.clone()),
                Some(PartitionValue::Boolean(v)) => Literal::Boolean(*v),
                _ => return true,
            };
            !matches!(self.test, Predicate::IsNull(true)) && self.possible(&v, &v)
        })
    }

    pub(super) fn manifest(&self, specs: &[Value], spec: i32, summaries: &[Avro]) -> bool {
        let Some(fields) = fields(specs, spec).filter(|f| f.len() == summaries.len()) else {
            return true;
        };
        // Iceberg stores summaries in spec order, including non-identity
        // transforms. Do not look them up by field ID as an array index.
        fields.iter().zip(summaries).all(|(field, summary)| {
            let Avro::Record(entries) = summary else {
                return true;
            };
            if !self.identity(field) {
                return true;
            }
            let get = |key: &str| optional(entries.iter().find(|(k, _)| k == key).map(|(_, v)| v));
            if matches!(self.test, Predicate::IsNull(true)) {
                return !matches!(get("contains_null"), Some(Avro::Boolean(false)));
            }
            let bound = |name| match get(name)? {
                Avro::Bytes(bytes) => self.kind.decode(bytes),
                _ => None,
            };
            match (bound("lower_bound"), bound("upper_bound")) {
                (Some(min), Some(max)) => self.possible(&min, &max),
                _ => true,
            }
        })
    }

    pub(super) fn column(&self, id: i32, column: &ColumnChunkMetaData) -> bool {
        if self.id != id {
            return true;
        }
        let Some(stats) = column.statistics() else {
            return true;
        };
        if let Some(nulls) = stats.null_count_opt() {
            if matches!(self.test, Predicate::IsNull(true)) {
                return nulls > 0;
            }
            if nulls == column.num_values() as u64 {
                return false;
            }
        }
        if !stats.min_is_exact() || !stats.max_is_exact() {
            return true;
        }
        bounds(column, stats).is_none_or(|(min, max)| self.possible(&min, &max))
    }
}

fn fields(specs: &[Value], id: i32) -> Option<&Vec<Value>> {
    specs.iter().find(|spec| spec["spec-id"] == id)?["fields"].as_array()
}

fn bounds(column: &ColumnChunkMetaData, stats: &Statistics) -> Option<(Literal, Literal)> {
    let desc = column.column_descr();
    if let Statistics::ByteArray(s) = stats
        && desc.converted_type() == ConvertedType::UTF8
        && !stats.is_min_max_deprecated()
    {
        return Some((
            Literal::String(s.min_opt()?.as_utf8().ok()?.to_owned()),
            Literal::String(s.max_opt()?.as_utf8().ok()?.to_owned()),
        ));
    }
    if desc.logical_type_ref().is_some() || desc.converted_type() != ConvertedType::NONE {
        return None;
    }
    Some(match stats {
        Statistics::Int32(s) => (
            Literal::Integer(i64::from(*s.min_opt()?)),
            Literal::Integer(i64::from(*s.max_opt()?)),
        ),
        Statistics::Int64(s) => (
            Literal::Integer(*s.min_opt()?),
            Literal::Integer(*s.max_opt()?),
        ),
        Statistics::Boolean(s) => (
            Literal::Boolean(*s.min_opt()?),
            Literal::Boolean(*s.max_opt()?),
        ),
        _ => return None,
    })
}

#[cfg(test)]
#[path = "predicates_tests.rs"]
mod tests;
