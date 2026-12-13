use super::*;

fn position_file(paths: &[&str], offsets: &[i64]) -> Vec<u8> {
    use parquet::{
        data_type::{ByteArray, ByteArrayType, Int64Type},
        file::writer::SerializedFileWriter,
        schema::parser::parse_message_type,
    };
    // Reordered and renamed columns force field-ID projection.
    let schema = parse_message_type(
        "message deletes { REQUIRED INT64 offset = 2147483545; REQUIRED BINARY path (UTF8) = 2147483546; }",
    ).unwrap();
    let mut writer =
        SerializedFileWriter::new(Vec::new(), Arc::new(schema), Default::default()).unwrap();
    let mut group = writer.next_row_group().unwrap();
    let mut column = group.next_column().unwrap().unwrap();
    column
        .typed::<Int64Type>()
        .write_batch(offsets, None, None)
        .unwrap();
    column.close().unwrap();
    let names: Vec<_> = paths.iter().map(|path| ByteArray::from(*path)).collect();
    let mut column = group.next_column().unwrap().unwrap();
    column
        .typed::<ByteArrayType>()
        .write_batch(&names, None, None)
        .unwrap();
    column.close().unwrap();
    group.close().unwrap();
    writer.into_inner().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn upgrade_and_vector_replacement_cannot_resurrect_deleted_positions() {
    let h = Harness::with_ci_key("iceberg-position-upgrade").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let namespaces = format!("{prefix}/namespaces");
    let (status, _) = call(
        &h,
        &key,
        Method::POST,
        &namespaces,
        Some(json!({"namespace":["analytics"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let path = format!("{namespaces}/analytics/tables");
    let (status, table) = call(&h, &key, Method::POST, &path, Some(create("events"))).await;
    assert_eq!(status, StatusCode::OK, "{table}");
    let root = table["metadata"]["location"].as_str().unwrap();
    let a = format!("{root}/data/a.parquet");
    let b = format!("{root}/data/b.parquet");
    let deleted = format!("{root}/data/legacy.parquet");
    let left = parquet_rows(&[0, 1]);
    let right = parquet_rows(&[2, 3]);
    let legacy = position_file(&[&a, &b], &[1, 0]);
    let data_path = format!("{root}/metadata/data.avro");
    let position_path = format!("{root}/metadata/positions.avro");
    let data_bytes = manifest_records(
        &[
            (&a, 1, 0, left.len() as i64),
            (&b, 1, 0, right.len() as i64),
        ],
        2,
    );
    let legacy_bytes = manifest_records(&[(&deleted, 1, 1, legacy.len() as i64)], 2);
    let data = (data_path.as_str(), data_bytes.len() as i64, 0);
    let positions = (position_path.as_str(), legacy_bytes.len() as i64, 1);
    let put = async |location: &str, bytes: &[u8]| {
        let url = location.replacen("s3://", &format!("{}/", s3.endpoint), 1);
        let (status, answer) = text(signed(&h, Method::PUT, &url, bytes, &key)).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    };
    for (location, bytes) in [
        (&a, left),
        (&b, right),
        (&deleted, legacy),
        (&data_path, data_bytes),
        (&position_path, legacy_bytes),
    ] {
        put(location, &bytes).await;
    }
    let mut descriptors = Vec::new();
    for (name, target, pos) in [("a", &a, 1), ("b", &b, 0), ("shifted", &a, 0)] {
        let object = format!("{root}/data/{name}.puffin");
        let manifest = format!("{root}/metadata/{name}.avro");
        let bytes = vector_bytes(target, pos);
        let entries = vector_manifest(target, &object, &bytes);
        put(&object, &bytes).await;
        put(&manifest, &entries).await;
        descriptors.push((manifest, entries.len() as i64));
    }
    let vector = |i: usize| (descriptors[i].0.as_str(), descriptors[i].1, 1);
    let (a_dv, b_dv, shifted) = (vector(0), vector(1), vector(2));
    let browse = "/api/repos/team/private/tables?rev=dev&namespace=analytics&table=events";
    let mut parent = None;
    for (id, manifests, valid) in [
        (1, vec![data, positions], true),
        // Same cardinality, wrong position. The legacy file still exists
        // but readers would ignore its rows for A.
        (2, vec![data, positions, shifted], false),
        (3, vec![data, a_dv], false),
        (4, vec![data, shifted, b_dv], false),
        (5, vec![data, positions, a_dv], true),
        (6, vec![data, shifted, b_dv], false),
        (7, vec![data, a_dv, b_dv], true),
        (8, vec![data, b_dv], false),
        (9, vec![data, shifted, b_dv], false),
    ] {
        let before = h.json(browse, &alice).await;
        let mut change = append(&table, id, parent);
        let snapshot = &mut change["updates"][0]["snapshot"];
        let bytes = manifest_list(&manifests, id > 1, 1, 0);
        put(snapshot["manifest-list"].as_str().unwrap(), &bytes).await;
        if id > 1 {
            let upgrading = parent == Some(1);
            snapshot["first-row-id"] = json!(if upgrading { 0 } else { 4 });
            snapshot["added-rows"] = json!(if upgrading { 4 } else { 0 });
            snapshot["summary"]["operation"] = json!("delete");
            if upgrading {
                change["updates"].as_array_mut().unwrap().insert(
                    0,
                    json!({"action":"upgrade-format-version","format-version":3}),
                );
            }
        }
        let (status, answer) = call(
            &h,
            &key,
            Method::POST,
            &format!("{path}/events"),
            Some(change),
        )
        .await;
        let after = h.json(browse, &alice).await;
        if valid {
            assert_eq!(status, StatusCode::OK, "snapshot {id}: {answer}");
            assert_eq!(after["table"]["current_snapshot"], id.to_string());
            assert_eq!(
                preview_deletes(&h, &alice, &after).await,
                vec![vec![1], vec![0]]
            );
            parent = Some(id);
        } else {
            assert_eq!(status, StatusCode::BAD_REQUEST, "snapshot {id}: {answer}");
            assert!(
                answer["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("restore deleted positions"),
                "snapshot {id}: {answer}"
            );
            assert_eq!(before["commit"], after["commit"]);
        }
    }
    h.close().await;
}
