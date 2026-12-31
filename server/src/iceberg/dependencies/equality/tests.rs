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

fn nested_keys_for(region: &str) -> Vec<u8> {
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
                ("geo".into(), Value::String(region.into())),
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
    let (keys_path, keys_size) = put("k.avro", nested_keys_for("west")).await;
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
        partition: partition(1, Some(8)).into(),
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
            partition: partition(spec, value).into(),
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
        let mut verifier = Verifier::new(&schemas, &[], Default::default());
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

#[tokio::test]
async fn cached_matches_follow_replaced_delete_keys_and_schema_defaults() {
    use super::super::{manifest_cache, versions::Provider};
    use object_store::ObjectStoreExt;
    let repo = Uuid::new_v4();
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("index");
    let provider = Arc::new(Provider::default());
    let store = Store::new(provider.clone()).with_target_identity([1; 32]);
    let layout = StoreLayout::new(store, "tables".into());
    let root = tree::table_location(repo, Uuid::new_v4());
    let data_path = format!("{root}/data/d.parquet");
    let keys_path = format!("{root}/data/k.avro");
    let bytes = nested_data();
    let size = bytes.len() as u64;
    let put = async |path: &str, bytes: Vec<u8>| {
        layout
            .store()
            .put(&key(repo, &layout, &root, path).unwrap(), bytes.into())
            .await
            .unwrap();
    };
    put(&data_path, bytes).await;
    let keys = nested_keys_for("west");
    let data = DataFile {
        target: None,
        rows: 8,
        size,
        start: Start::Inherited(0),
        partition: Partition {
            spec_id: 0,
            values: BTreeMap::new(),
        }
        .into(),
        sequence: 1,
        equality_ids: vec![],
    };
    let deletes = DataFile {
        target: None,
        rows: 2,
        size: keys.len() as u64,
        start: Start::Inherited(0),
        partition: Partition {
            spec_id: 0,
            values: BTreeMap::new(),
        }
        .into(),
        sequence: 2,
        equality_ids: vec![1, 3, 4],
    };
    let live = BTreeMap::from([
        (
            data_path.clone(),
            File {
                record: &data,
                first: Some(0),
                vector: None,
                claim: Claim {
                    format: Format::Parquet,
                    rows: 8,
                    size,
                    file_sequence: 1,
                    content: 0,
                },
            },
        ),
        (
            keys_path.clone(),
            File {
                record: &deletes,
                first: None,
                vector: None,
                claim: Claim {
                    format: Format::Avro,
                    rows: 2,
                    size: deletes.size,
                    file_sequence: 2,
                    content: 2,
                },
            },
        ),
    ]);
    let check = async |default: &str| {
        let mut schemas = [schema()];
        schemas[0]["fields"][2]["initial-default"] = json!(default);
        let mut verifier = Verifier::new(
            &schemas,
            &[],
            manifest_cache::Index::open(Some(&cache)).await,
        );
        verifier
            .check(repo, &layout, &root, &live, 8)
            .await
            .unwrap();
        verifier
            .rows(&data_path)
            .unwrap()
            .matches
            .iter()
            .collect::<Vec<_>>()
    };
    put(&keys_path, keys).await;
    assert_eq!(check("west").await, [0, 3, 4, 7]);
    assert_eq!(provider.take_requests(), (2, 0));
    assert_eq!(check("west").await, [0, 3, 4, 7]);
    assert_eq!(provider.take_requests(), (1, 1));
    assert!(check("east").await.is_empty());
    let replacement = nested_keys_for("east");
    assert_eq!(replacement.len() as u64, deletes.size);
    // Replace the generation below the create-only table API.
    layout
        .store()
        .inner()
        .put(
            &key(repo, &layout, &root, &keys_path).unwrap(),
            replacement.into(),
        )
        .await
        .unwrap();
    assert!(check("west").await.is_empty());
    assert_eq!(check("east").await, [0, 3, 4, 7]);
}
