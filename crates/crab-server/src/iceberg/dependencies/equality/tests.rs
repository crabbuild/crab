use super::super::{
    Partition, PartitionValue, Start, key,
    physical::{Claim, Format},
    tree,
};
use super::*;
use apache_avro::{Schema, Writer};
use crab_storage::{Store, StoreLayout};
use object_store::memory::InMemory;
use parquet::{
    data_type::{ByteArray, ByteArrayType, Int64Type},
    file::writer::SerializedFileWriter,
    schema::parser::parse_message_type,
};
use serde_json::json;
use uuid::Uuid;

fn schema() -> Json {
    json!({"type":"struct","fields":[
        {"id":1,"name":"id","type":"long","required":true},
        {"id":2,"name":"parent","required":false,"type":{"type":"struct","fields":[
            {"id":3,"name":"label","type":"string","required":false}
        ]}},
        {"id":4,"name":"region","type":"string","required":false,"initial-default":"west"},
        {"id":5,"name":"score","type":"double","required":false}
    ]})
}

#[test]
fn keys_require_distinct_known_primitive_ids() {
    for invalid in [vec![], vec![1, 1], vec![-1], vec![i32::MAX]] {
        assert!(
            ids(
                2,
                Some(&Value::Array(invalid.into_iter().map(Value::Int).collect()))
            )
            .is_err()
        );
    }
    assert!(ids(2, None).is_err());
    assert!(ids(0, Some(&Value::Array(vec![Value::Int(1)]))).is_err());
    for id in [5, 2, 99] {
        assert!(Column::resolve(id, &[schema()]).is_err());
    }
}

fn nested_data() -> Vec<u8> {
    let schema = parse_message_type(
        "message data {
        REQUIRED INT64 original = 1;
        OPTIONAL GROUP profile = 2 { OPTIONAL BINARY category (UTF8) = 3; }
    }",
    )
    .unwrap();
    let mut writer =
        SerializedFileWriter::new(Vec::new(), Arc::new(schema), Default::default()).unwrap();
    for _ in 0..2 {
        let mut group = writer.next_row_group().unwrap();
        let mut col = group.next_column().unwrap().unwrap();
        col.typed::<Int64Type>()
            .write_batch(&[10, 11, 10, 11], None, None)
            .unwrap();
        col.close().unwrap();
        let mut col = group.next_column().unwrap().unwrap();
        col.typed::<ByteArrayType>()
            .write_batch(
                &[ByteArray::from("x"), ByteArray::from("x")],
                Some(&[0, 1, 2, 2]),
                None,
            )
            .unwrap();
        col.close().unwrap();
        group.close().unwrap();
    }
    writer.into_inner().unwrap()
}

fn nested_keys() -> Vec<u8> {
    let schema = Schema::parse_str(
        r#"{"type":"record","name":"keys","fields":[
        {"name":"geo","type":"string","field-id":4},
        {"name":"p","field-id":2,"type":["null",{"type":"record","name":"inner","fields":[
            {"name":"s","field-id":3,"type":"string"}]}]},
        {"name":"num","field-id":1,"type":"int"}]}"#,
    )
    .unwrap();
    let mut writer = Writer::new(&schema, Vec::new());
    for (id, label) in [(10, None), (11, Some("x"))] {
        let parent = match label {
            None => Value::Union(0, Box::new(Value::Null)),
            Some(s) => Value::Union(
                1,
                Box::new(Value::Record(vec![("s".into(), Value::String(s.into()))])),
            ),
        };
        writer
            .append(Value::Record(vec![
                ("geo".into(), Value::String("west".into())),
                ("p".into(), parent),
                ("num".into(), Value::Int(id)),
            ]))
            .unwrap();
    }
    writer.into_inner().unwrap()
}

#[tokio::test]
async fn composite_keys_project_across_formats_and_respect_scope_and_sequence() {
    let repo = Uuid::new_v4();
    let layout = StoreLayout::new(Store::new(Arc::new(InMemory::new())), "tables".into());
    let root = tree::table_location(repo, Uuid::new_v4());
    let put = async |name: &str, bytes: Vec<u8>| {
        let path = format!("{root}/data/{name}");
        let len = bytes.len() as u64;
        layout
            .store()
            .put(&key(repo, &layout, &root, &path).unwrap(), bytes.into())
            .await
            .unwrap();
        (path, len)
    };
    let (data_path, data_size) = put("d.parquet", nested_data()).await;
    let (keys_path, keys_size) = put("k.avro", nested_keys()).await;
    let partition = |spec_id, value: Option<i32>| Partition {
        spec_id,
        values: value
            .map(|v| (1000, PartitionValue::Int(v)))
            .into_iter()
            .collect(),
    };
    let data = DataFile {
        target: None,
        rows: 8,
        size: data_size,
        start: Start::Explicit(0),
        partition: partition(1, Some(8)),
        sequence: 2,
        equality_ids: Vec::new(),
    };
    let schemas = [schema(), json!({"type":"struct","fields":[]})];
    for (spec, value, sequence, applies) in [
        (0, None, 3, true),
        (1, Some(8), 3, true),
        (1, Some(9), 3, false),
        (2, Some(8), 3, false),
        (0, None, 2, false),
        (1, Some(8), 1, false),
    ] {
        let keys = DataFile {
            target: None,
            rows: 2,
            size: keys_size,
            start: Start::Inherited(0),
            partition: partition(spec, value),
            sequence,
            equality_ids: vec![1, 3, 4],
        };
        let live = BTreeMap::from([
            (
                data_path.clone(),
                File {
                    record: &data,
                    first: Some(0),
                    claim: Claim {
                        format: Format::Parquet,
                        rows: 8,
                        size: data_size,
                        file_sequence: 2,
                        content: 0,
                    },
                    vector: None,
                },
            ),
            (
                keys_path.clone(),
                File {
                    record: &keys,
                    first: None,
                    claim: Claim {
                        format: Format::Avro,
                        rows: 2,
                        size: keys_size,
                        file_sequence: sequence,
                        content: 2,
                    },
                    vector: None,
                },
            ),
        ]);
        let mut verifier = Verifier::new(&schemas, &[]);
        verifier
            .check(repo, &layout, &root, &live, 8)
            .await
            .unwrap();
        let actual = verifier
            .rows(&data_path)
            .unwrap()
            .matches
            .iter()
            .collect::<Vec<_>>();
        assert_eq!(
            actual,
            if applies { vec![0, 3, 4, 7] } else { vec![] },
            "spec {spec} value {value:?} sequence {sequence}"
        );
    }
}

#[test]
fn missing_identity_column_uses_partition_before_default_and_rejects_conflicts() {
    let mut field = Column::resolve(4, &[schema()]).unwrap();
    let specs =
        [json!({"spec-id":7,"fields":[{"source-id":4,"field-id":1000,"transform":"identity"}]})];
    let partition = Partition {
        spec_id: 7,
        values: BTreeMap::from([(1000, PartitionValue::String("east".into()))]),
    };
    let initial = field.absent(false).unwrap();
    field.bind_identity(&specs, &partition).unwrap();
    assert!(field.conflicts(&initial));
    assert_eq!(
        field.absent(false).unwrap(),
        Cell::Binary(bytes::Bytes::from_static(b"east"))
    );
}
