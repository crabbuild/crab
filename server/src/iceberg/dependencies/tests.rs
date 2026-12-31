use super::*;

#[test]
fn existing_files_cannot_inherit_rewritten_manifest_sequences() {
    let manifest = Manifest {
        first_row: None,
        size: 10,
        spec_id: 0,
        sequence: 4,
        content: 0,
    };
    for (status, data, file, valid) in [
        (1, None, None, true),
        (1, Some(2), None, true),
        (0, Some(2), Some(3), true),
        (0, None, Some(3), false),
        (0, Some(2), None, false),
        (0, Some(3), Some(2), false),
        (0, Some(3), Some(5), false),
    ] {
        let value = Value::Record(vec![
            ("status".into(), Value::Int(status)),
            (
                "sequence_number".into(),
                data.map_or(Value::Null, Value::Long),
            ),
            (
                "file_sequence_number".into(),
                file.map_or(Value::Null, Value::Long),
            ),
            (
                "data_file".into(),
                Value::Record(vec![
                    ("file_path".into(), Value::String("file.parquet".into())),
                    ("file_size_in_bytes".into(), Value::Long(10)),
                ]),
            ),
        ]);
        let record = Record::File {
            vectors: false,
            manifest,
            preview: false,
        };
        assert_eq!(
            reference(value, record, &mut References::default()).is_ok(),
            valid,
            "{status} {data:?} {file:?}"
        );
    }
}

#[test]
fn partition_index_preserves_types_and_float_bits() {
    for value in [
        Value::Float(f32::NAN),
        Value::Double(-0.0),
        Value::Long(i64::MAX),
        Value::Int(0),
        Value::Null,
    ] {
        let part = PartitionValue::parse(value).unwrap();
        let encoded = serde_json::to_vec(&part).unwrap();
        assert!(serde_json::from_slice::<PartitionValue>(&encoded).unwrap() == part);
    }
}

#[test]
fn avro_partition_fields_require_unambiguous_iceberg_ids() {
    let fields = |ids: [Option<i32>; 2]| {
        let columns: Vec<_> = ids
            .into_iter()
            .enumerate()
            .map(|(index, id)| {
                let mut field =
                    serde_json::json!({"name": format!("escaped_{index}"), "type": "int"});
                if let Some(id) = id {
                    field["field-id"] = id.into();
                }
                field
            })
            .collect();
        let schema = serde_json::json!({"type":"record", "name":"entry", "fields":[
            {"name":"data_file", "type":{"type":"record", "name":"file", "fields":[
                {"name":"partition", "type":{"type":"record", "name":"tuple", "fields":columns}}
            ]}}
        ]});
        partition_fields(&Schema::parse(&schema).unwrap())
    };
    let valid = fields([Some(1001), Some(1000)]).unwrap();
    assert_eq!(valid["escaped_0"], 1001);
    assert!(fields([Some(1000), Some(1000)]).is_err());
    assert!(fields([None, Some(1000)]).is_err());
}

#[test]
fn vector_applicability_includes_spec_partition_sequence_and_cardinality() {
    let file = |spec_id, part, sequence, rows| DataFile {
        equality_ids: Vec::new(),
        target: None,
        start: Start::Inherited(0),
        size: 1,
        sequence,
        rows,
        partition: Partition {
            spec_id,
            values: BTreeMap::from([(1000, PartitionValue::Int(part))]),
        }
        .into(),
    };
    let target = file(2, 4, 7, 3);
    for (spec, partition, sequence, cardinality, valid) in [
        (2, 4, 7, 3, true),
        (2, 4, 8, 2, true),
        (1, 4, 8, 2, false),
        (2, 5, 8, 2, false),
        (2, 4, 6, 2, false),
        (2, 4, 8, 4, false),
    ] {
        let delete = file(spec, partition, sequence, cardinality);
        let vector = Vector {
            location: "vector.puffin".to_owned(),
            file_size: 8,
            range: 4..8,
            cardinality,
        };
        assert_eq!(applicable(&target, &delete, &vector).is_ok(), valid);
    }
}
