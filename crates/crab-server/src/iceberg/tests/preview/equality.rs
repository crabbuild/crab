use super::*;

fn entries(files: &[(&str, &[u8], i64, i64)], equality: Option<&[i32]>) -> Vec<u8> {
    let schema = Schema::parse_str(
        r#"{
        "type":"record","name":"manifest_entry","fields":[
            {"name":"status","type":"int"},
            {"name":"sequence_number","type":"long"},
            {"name":"file_sequence_number","type":"long"},
            {"name":"data_file","type":{"type":"record","name":"data_file","fields":[
                {"name":"content","type":"int"},
                {"name":"file_path","type":"string"},
                {"name":"file_format","type":"string"},
                {"name":"partition","type":{"type":"record","name":"partition","fields":[]}},
                {"name":"record_count","type":"long"},
                {"name":"file_size_in_bytes","type":"long"},
                {"name":"equality_ids","type":["null",{"type":"array","items":"int"}]}
            ]}}
        ]
    }"#,
    )
    .unwrap();
    let mut writer = Writer::new(&schema, Vec::new());
    for &(path, bytes, rows, seq) in files {
        let ids = match equality {
            None => Avro::Union(0, Box::new(Avro::Null)),
            Some(ids) => Avro::Union(
                1,
                Box::new(Avro::Array(ids.iter().copied().map(Avro::Int).collect())),
            ),
        };
        writer
            .append(record([
                ("status", Avro::Int(0)),
                ("sequence_number", Avro::Long(seq)),
                ("file_sequence_number", Avro::Long(seq)),
                (
                    "data_file",
                    record([
                        ("content", Avro::Int(if equality.is_some() { 2 } else { 0 })),
                        ("file_path", Avro::String(path.into())),
                        ("file_format", Avro::String("PARQUET".into())),
                        ("partition", Avro::Record(Vec::new())),
                        ("record_count", Avro::Long(rows)),
                        ("file_size_in_bytes", Avro::Long(bytes.len() as i64)),
                        ("equality_ids", ids),
                    ]),
                ),
            ]))
            .unwrap();
    }
    writer.into_inner().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn upgrade_preserves_equality_matches_without_deleting_same_sequence_inserts() {
    let h = Harness::with_ci_key("iceberg-equality-upgrade").await;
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
    let put = async |location: &str, bytes: &[u8]| {
        let url = location.replacen("s3://", &format!("{}/", s3.endpoint), 1);
        let (status, body) = text(signed(&h, Method::PUT, &url, bytes, &key)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    };
    let old = format!("{root}/data/old.parquet");
    let new = format!("{root}/data/new.parquet");
    let keys = format!("{root}/data/keys.parquet");
    let older = parquet_rows(&[10, 11]);
    let insert = parquet_rows(&[10]);
    let deleted = parquet_columns("message t { REQUIRED INT64 renamed = 1; }", &[&[10]]);
    put(&old, &older).await;
    put(&new, &insert).await;

    let mut manifests = vec![entries(
        &[(&old, &older, 2, 1), (&new, &insert, 1, 2)],
        None,
    )];
    for (i, ids) in [&[1][..], &[2], &[1, 1], &[999]].into_iter().enumerate() {
        let location = format!("{keys}-{i}");
        put(&location, &deleted).await;
        manifests.push(entries(&[(&location, &deleted, 1, 2)], Some(ids)));
    }
    for position in [0, 1] {
        let object = format!("{root}/data/convert-{position}.puffin");
        let bytes = vector_bytes(&old, position);
        put(&object, &bytes).await;
        manifests.push(vector_manifest(&old, &object, &bytes));
    }
    let mut locations = Vec::new();
    for (i, bytes) in manifests.iter().enumerate() {
        let name = format!("{root}/metadata/{i}.avro");
        put(&name, bytes).await;
        locations.push(name);
    }

    let browse = "/api/repos/team/private/tables?rev=dev&namespace=analytics&table=events";
    let mut parent = None;
    for (id, delete, error) in [
        (2, Some(1usize), None),
        (9, Some(2), Some("missing a declared column")),
        (10, Some(4), Some("Unknown equality field")),
        (3, None, Some("restore deleted positions")),
        (4, Some(6), Some("restore deleted positions")),
        (5, Some(3), Some("Duplicate Iceberg equality field ID")),
        (6, Some(1), None),
        (7, None, Some("restore deleted positions")),
        (8, Some(5), None),
    ] {
        let before = h.json(browse, &alice).await;
        let mut change = append(&table, id, parent);
        let snapshot = &mut change["updates"][0]["snapshot"];
        let mut files = vec![(locations[0].as_str(), manifests[0].len() as i64, 0)];
        if let Some(i) = delete {
            files.push((locations[i].as_str(), manifests[i].len() as i64, 1));
        }
        let list = manifest_list(&files, id > 2, 2, 0);
        put(snapshot["manifest-list"].as_str().unwrap(), &list).await;
        snapshot["summary"]["operation"] = json!("delete");
        if id > 2 {
            let upgrading = parent == Some(2);
            snapshot["first-row-id"] = json!(if upgrading { 0 } else { 3 });
            snapshot["added-rows"] = json!(if upgrading { 3 } else { 0 });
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
        if let Some(message) = error {
            assert_eq!(status, StatusCode::BAD_REQUEST, "snapshot {id}: {answer}");
            assert!(
                answer["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(message),
                "snapshot {id}: {answer}"
            );
            assert_eq!(after["commit"], before["commit"]);
        } else {
            assert_eq!(status, StatusCode::OK, "snapshot {id}: {answer}");
            assert_eq!(after["table"]["current_snapshot"], id.to_string());
            assert_eq!(
                preview_deletes(&h, &alice, &after).await,
                vec![vec![], vec![0]]
            );
            parent = Some(id);
        }
    }
    // Check lineage, reassigned values and altered values independently.
    let lineage = "rewrite changed live row IDs";
    let values = "rewrite changed live row values";
    for (id, first, updates, payload, error) in [
        (11, 0, [2, 1], [10, 11], Some(lineage)),
        (13, 2, [1, 2], [10, 11], Some(lineage)),
        (14, 2, [2, 1], [11, 10], Some(values)),
        (15, 2, [2, 1], [10, 12], Some(values)),
        (
            16,
            2,
            [2, 1],
            [10, 11],
            Some("rewrite changed the live row count"),
        ),
        (12, 2, [2, 1], [10, 11], None),
        (17, 2, [2, 1], [10, 11], Some("must materialize")),
        (18, 2, [2, 1], [10, 11], Some(values)),
        (19, 2, [2, 1], [10, 11], None),
    ] {
        let before = h.json(browse, &alice).await;
        let object = format!("{root}/data/rewrite-{id}.parquet");
        // Evolve after the first successful rewrite. Old files inherit
        // seven. New files must store it, even though new writes use nine.
        let evolved = parent == Some(12);
        let allocation = if evolved { 5 } else { 3 };
        let bytes = if id == 18 || id == 19 {
            let defaults = if id == 18 { [7, 9] } else { [7, 7] };
            parquet_columns(
                "message t { REQUIRED INT64 origin = 3; REQUIRED INT64 event_id = 1; REQUIRED INT64 _row_id = 2147483540; REQUIRED INT64 _last_updated_sequence_number = 2147483539; }",
                &[&defaults, &payload, &[first, 1], &updates],
            )
        } else {
            parquet_columns(
                "message t { REQUIRED INT64 id = 1; REQUIRED INT64 _row_id = 2147483540; REQUIRED INT64 _last_updated_sequence_number = 2147483539; }",
                &[&payload, &[first, 1], &updates],
            )
        };
        put(&object, &bytes).await;
        let manifest = format!("{root}/metadata/rewrite-{id}.avro");
        let data = manifest_records(&[(&object, 1, 0, bytes.len() as i64)], 2);
        put(&manifest, &data).await;
        let list = manifest_list_at(
            &[(&manifest, data.len() as i64, 0)],
            Some(allocation),
            id,
            0,
        );
        let mut change = append(&table, id, parent);
        let snapshot = &mut change["updates"][0]["snapshot"];
        put(snapshot["manifest-list"].as_str().unwrap(), &list).await;
        snapshot["summary"]["operation"] = json!("replace");
        if id == 16 {
            snapshot
                .as_object_mut()
                .unwrap()
                .remove("parent-snapshot-id");
        }
        snapshot["first-row-id"] = json!(allocation);
        snapshot["added-rows"] = json!(2);
        if evolved {
            snapshot["schema-id"] = json!(1);
            let mut schema = table["metadata"]["schemas"][0].clone();
            schema["schema-id"] = json!(1);
            schema["fields"][0]["name"] = json!("event_id");
            schema["fields"].as_array_mut().unwrap().push(json!({
                "id":3,"name":"origin","type":"long","required":false,
                "initial-default":7,"write-default":9
            }));
            change["updates"].as_array_mut().unwrap().splice(
                0..0,
                [
                    json!({"action":"add-schema","schema":schema}),
                    json!({"action":"set-current-schema","schema-id":-1}),
                ],
            );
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
        if let Some(message) = error {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
            assert!(
                answer["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(message),
                "{answer}"
            );
            assert_eq!(after["commit"], before["commit"]);
        } else {
            assert_eq!(status, StatusCode::OK, "{answer}");
            assert_eq!(after["table"]["current_snapshot"], id.to_string());
            parent = Some(id);
        }
    }
    h.close().await;
}
