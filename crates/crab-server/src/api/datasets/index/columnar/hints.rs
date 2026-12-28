//! Optional negative evidence only. A missing or saturated hint always scans.
use super::*;
use arrow_array::{Array, BooleanArray, cast::AsArray};
use arrow_schema::DataType;
use rows::{Operator, Selection};

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Hints {
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<[u64; 32]>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    dictionaries: BTreeMap<String, Vec<String>>,
}

fn trigrams(text: &str) -> impl Iterator<Item = (usize, u64)> + '_ {
    text.as_bytes().windows(3).map(|b| {
        let token = u32::from_le_bytes([b[0], b[1], b[2], 0]);
        let bit = token.wrapping_mul(0x9e3779b1) >> 21;
        ((bit >> 6) as usize, 1u64 << (bit & 63))
    })
}

impl Hints {
    pub(super) fn build(batch: &RecordBatch) -> Self {
        let mut result = Self::default();
        let mut mask = [0u64; 32];
        let mut remaining = 1usize << 20;
        let mut dictionary_bytes = 1024usize;
        for (field, array) in batch.schema().fields().iter().zip(batch.columns()) {
            let mut set = std::collections::BTreeSet::new();
            match field.data_type() {
                DataType::Boolean => {
                    let Some(values) = array.as_any().downcast_ref::<BooleanArray>() else {
                        continue;
                    };
                    let count = values.true_count();
                    if count > 0 {
                        set.insert("true".into());
                    }
                    if count + values.null_count() < array.len() {
                        set.insert("false".into());
                    }
                }
                DataType::Utf8 | DataType::LargeUtf8 => {
                    let small = array.as_string_opt::<i32>();
                    let large = array.as_string_opt::<i64>();
                    let mut complete = true;
                    for row in 0..array.len() {
                        if array.is_null(row) {
                            continue;
                        }
                        let text = match (small, large) {
                            (Some(a), _) => a.value(row),
                            (_, Some(a)) => a.value(row),
                            _ => return Self::default(),
                        };
                        remaining = remaining.saturating_sub(text.len());
                        if remaining > 0 {
                            for (word, bit) in trigrams(&text.to_lowercase()) {
                                mask[word] |= bit;
                            }
                        }
                        if complete {
                            if text.len() <= 64 {
                                set.insert(Value::from(text).to_string());
                            }
                            complete = text.len() <= 64 && set.len() <= 16;
                        }
                        if !complete && remaining == 0 {
                            break;
                        }
                    }
                    if !complete {
                        continue;
                    }
                }
                DataType::Int32
                | DataType::Int64
                | DataType::Float32
                | DataType::Float64
                | DataType::Null => continue,
                // Dates and nested fields can contain searchable text too.
                _ => {
                    remaining = 0;
                    continue;
                }
            }
            let size =
                field.name().len() + set.iter().map(|s: &String| s.len() + 3).sum::<usize>() + 6;
            if size <= dictionary_bytes {
                dictionary_bytes -= size;
                result
                    .dictionaries
                    .insert(field.name().clone(), set.into_iter().collect());
            }
        }
        let populated = mask.iter().map(|v| v.count_ones()).sum::<u32>();
        if remaining > 0 && (1..1600).contains(&populated) {
            result.text = Some(mask);
        }
        result
    }

    pub(super) fn empty(&self) -> bool {
        self.text.is_none() && self.dictionaries.is_empty()
    }

    pub(super) fn possible(&self, selection: &Selection) -> bool {
        match selection {
            Selection::Search { term, .. } => self
                .text
                .as_ref()
                .is_none_or(|mask| trigrams(term).all(|(word, bit)| mask[word] & bit != 0)),
            Selection::Filter { predicates, .. } => predicates.iter().all(|p| {
                !matches!(p.op, Operator::Eq)
                    || !(p.value.is_string() || p.value.is_boolean())
                    || self
                        .dictionaries
                        .get(&p.column)
                        .is_none_or(|values| values.binary_search(&p.value.to_string()).is_ok())
            }),
            Selection::Rows | Selection::Where { .. } => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::{ArrayRef, StringArray};

    #[test]
    fn absent_terms_and_categories_skip_blocks_but_nulls_and_overflow_do_not() {
        let hints = Hints::build(
            &RecordBatch::try_from_iter(vec![(
                "label",
                Arc::new(StringArray::from(vec![Some("Café"), None])) as ArrayRef,
            )])
            .unwrap(),
        );
        let search = |s: &str| Selection::Search {
            column: None,
            term: s.to_owned(),
        };
        assert!(hints.possible(&search("afé")));
        assert!(!hints.possible(&search("zzz")));
        let filter = |value| Selection::Filter {
            sort: None,
            predicates: vec![rows::Predicate {
                column: "label".into(),
                op: Operator::Eq,
                value,
            }],
        };
        assert!(hints.possible(&filter(Value::Null)));
        assert!(!hints.possible(&filter(json!("tea"))));
        let wide = Hints::build(
            &RecordBatch::try_from_iter(vec![(
                "label",
                Arc::new(StringArray::from_iter_values(
                    (0..32).map(|i| i.to_string()),
                )) as ArrayRef,
            )])
            .unwrap(),
        );
        assert!(wide.possible(&filter(json!("31"))));
    }
}
