use std::collections::BTreeMap;

use apache_avro::{Schema, to_avro_datum, types::Value};
use blake3::Hasher;
use crab_metadata::iceberg_avro::{self, ParseResult};

use super::{Comparison, Input, MAX_AVRO_BYTES, ROW_ID, Shape, UPDATED, scalar};

impl Comparison {
    pub(super) fn avro(&mut self, file: &Input, bytes: &[u8], ids: bool) -> ParseResult<()> {
        let mut pos = 0;
        let mut columns = BTreeMap::new();
        let mut projected = BTreeMap::new();
        let mut row_id = None;
        iceberg_avro::visit_with_schema(bytes, MAX_AVRO_BYTES as usize, |schema, value| {
            let (Schema::Record(record), Value::Record(values)) = (schema, value) else {
                return Err("Expected Avro record for Iceberg rewrite".into());
            };
            if pos == 0 {
                let mut fields = BTreeMap::new();
                for (index, field) in record.fields.iter().enumerate() {
                    let id = i32::try_from(
                        field
                            .custom_attributes
                            .get("field-id")
                            .and_then(|v| v.as_i64())
                            .ok_or("Missing Avro rewrite field ID")?,
                    )?;
                    match id {
                        ROW_ID => row_id = Some(index),
                        UPDATED => (),
                        _ if self.columns.contains_key(&id) => {
                            if projected.insert(id, index).is_some() {
                                return Err("Duplicate Avro rewrite field ID".into());
                            }
                        }
                        _ => {
                            if columns.insert(id, index).is_some() {
                                return Err("Duplicate Avro rewrite field ID".into());
                            }
                            fields.insert(id, field);
                        }
                    }
                }
                if fields.is_empty() && projected.is_empty() {
                    return Err("Empty Avro rewrite schema".into());
                }
                self.require_shape(if fields.is_empty() {
                    Shape::Scalars
                } else {
                    Shape::Avro(serde_json::to_vec(&fields)?)
                })?;
            }
            let mut row = Hasher::new();
            for (id, field) in &self.columns {
                let cell = if let Some(&index) = projected.get(id) {
                    let value = &values.get(index).ok_or("Missing Avro rewrite value")?.1;
                    let (ty, value) = scalar::unpack(&record.fields[index].schema, Some(value))?;
                    field.avro(ty, value)?
                } else {
                    field.missing_value(self.new_file)?
                };
                field.digest(&cell, &mut row)?;
            }
            for &index in columns.values() {
                let value = &values.get(index).ok_or("Missing Avro rewrite value")?.1;
                encode(&mut row, &record.fields[index].schema, value)?;
            }
            let stored = if let Some(index) = row_id {
                let value = &values.get(index).ok_or("Missing Avro rewrite ID")?.1;
                match if let Value::Union(_, v) = value {
                    v.as_ref()
                } else {
                    value
                } {
                    Value::Long(v) => Some(u64::try_from(*v)?),
                    Value::Null => None,
                    _ => return Err("Invalid Avro rewrite ID".into()),
                }
            } else {
                None
            };
            let mut statement = self.statement(file.before)?;
            file.accept(&mut statement, ids, pos, stored, row)?;
            pos += 1;
            Ok(())
        })?;
        if pos != file.claim.rows {
            return Err("Avro rewrite record count differs from manifest".into());
        }
        Ok(())
    }
}

// Avro maps decode to unordered hash tables. Sort their keys even inside
// unions, lists and structs, and preserve the order of all other children.
fn encode(row: &mut Hasher, schema: &Schema, value: &Value) -> ParseResult<()> {
    match (schema, value) {
        (Schema::Record(record), Value::Record(fields)) => {
            if fields.len() != record.fields.len() {
                return Err("Invalid Avro rewrite record".into());
            }
            for (field, (_, item)) in record.fields.iter().zip(fields) {
                encode(row, &field.schema, item)?;
            }
        }
        (Schema::Array(array), Value::Array(items)) => {
            row.update(&(items.len() as u64).to_le_bytes());
            for item in items {
                encode(row, &array.items, item)?;
            }
        }
        (Schema::Map(map), Value::Map(items)) => {
            row.update(&(items.len() as u64).to_le_bytes());
            for (key, item) in items.iter().collect::<BTreeMap<_, _>>() {
                row.update(&(key.len() as u64).to_le_bytes())
                    .update(key.as_bytes());
                encode(row, &map.types, item)?;
            }
        }
        (Schema::Union(union), Value::Union(index, item)) => {
            row.update(&index.to_le_bytes());
            let variant = union
                .variants()
                .get(*index as usize)
                .ok_or("Invalid Avro rewrite union")?;
            encode(row, variant, item)?;
        }
        (Schema::Ref { .. }, _) => return Err("Unsupported Avro reference in rewrite".into()),
        _ => {
            let data = to_avro_datum(schema, value.clone())?;
            row.update(&(data.len() as u64).to_le_bytes()).update(&data);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{Claim, Data, Format, Source};
    use super::*;
    use crab_storage::Store;
    use object_store::{memory::InMemory, path::Path};
    use std::sync::Arc;

    fn data(rows: &[(i64, i64)]) -> Vec<u8> {
        let schema = Schema::parse_str(
            r#"{"type":"record","name":"data","fields":[
            {"name":"props","field-id":1,"type":{"type":"map","values":"long"}},
            {"name":"row_id","field-id":2147483540,"type":"long"}
        ]}"#,
        )
        .unwrap();
        let mut writer = apache_avro::Writer::new(&schema, Vec::new());
        for &(id, v) in rows {
            writer
                .append(Value::Record(vec![
                    (
                        "props".into(),
                        Value::Map(
                            [("a".into(), Value::Long(v)), ("b".into(), Value::Long(2))].into(),
                        ),
                    ),
                    ("row_id".into(), Value::Long(id)),
                ]))
                .unwrap();
        }
        writer.into_inner().unwrap()
    }

    #[test]
    fn maps_stay_with_their_ids_and_upgrade_preserves_duplicate_multiplicities() {
        let store = Store::new(Arc::new(InMemory::new()));
        let before = data(&[(0, 1), (1, 1), (2, 3)]);
        for (ids, values, valid) in [
            (true, [(2, 3), (0, 1), (1, 1)], true),
            (true, [(2, 1), (0, 3), (1, 1)], false),
            (false, [(2, 1), (0, 3), (1, 1)], true),
            (false, [(2, 1), (0, 3), (1, 3)], false),
        ] {
            let mut comparison = Comparison::new().unwrap();
            let mut file = Input {
                path: "rows".into(),
                source: Arc::new(Source::new(&store, Path::from("rows"), before.len() as u64)),
                claim: Claim {
                    format: Format::Avro,
                    size: before.len() as u64,
                    rows: 3,
                    file_sequence: 1,
                    content: 0,
                },
                partition: [0; 32],
                scope: Arc::new(super::super::Partition {
                    spec_id: 0,
                    values: BTreeMap::new(),
                }),
                data: Data {
                    rows: Arc::default(),
                    count: 3,
                    first: Some(3),
                    sequence: 1,
                    deleted: Arc::default(),
                },
                before: true,
            };
            comparison.avro(&file, &before, ids).unwrap();
            file.before = false;
            let result = comparison
                .avro(&file, &data(&values), ids)
                .and_then(|()| comparison.finish());
            assert_eq!(
                result.is_ok(),
                valid,
                "ids={ids} values={values:?} {result:?}"
            );
        }
    }
}
