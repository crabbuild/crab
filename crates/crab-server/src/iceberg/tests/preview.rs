use super::*;
use apache_avro::{Schema, Writer, types::Value as Avro};

#[tokio::test(flavor = "multi_thread")]
async fn browser_rows_follow_the_pinned_manifest_and_refuse_delete_files() {
    let h = Harness::with_ci_key("iceberg-preview").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let (status, _) = call(
        &h,
        &key,
        Method::POST,
        &format!("{prefix}/namespaces"),
        Some(json!({"namespace":["analytics"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let path = format!("{prefix}/namespaces/analytics/tables");
    let (status, mut table) = call(&h, &key, Method::POST, &path, Some(create("events"))).await;
    assert_eq!(status, StatusCode::OK, "{table}");
    table["identifier"] = json!({"namespace":["analytics"],"name":"events"});
    let browse = "/api/repos/team/private/tables?rev=dev&namespace=analytics&table=events";
    let rows_at = |view: &Value| {
        format!(
            "{}/api/repos/team/private/tables/rows?rev={}&namespace=analytics&table=events",
            h.origin,
            view["commit"].as_str().unwrap()
        )
    };
    let table_base = table["metadata"]["location"].as_str().unwrap();
    let append_one = append(&table, 1, None);
    let append_two = append(&table, 2, Some(1));
    let empty = h.json(browse, &alice).await;
    let commit_path = format!("{path}/events");
    let mut pinned = None;
    let data = b"PAR1 browser decodes these bytes PAR1";
    for (commit, content) in [(&append_one, 0), (&append_two, 1)] {
        let list = commit["updates"][0]["snapshot"]["manifest-list"]
            .as_str()
            .unwrap();
        let manifest = format!("{list}.manifest");
        let data_path = format!("{table_base}/data/{content}.parquet");
        let superseded = format!("{table_base}/data/superseded.parquet");
        let entries = manifest_bytes(&[
            (&superseded, 2, content, 1),
            (&data_path, 1, content, data.len() as i64),
        ]);
        let objects = [
            (data_path, data.to_vec()),
            (manifest.clone(), entries.clone()),
            (
                list.to_owned(),
                manifest_list_bytes(&manifest, entries.len() as i64, content),
            ),
        ];
        for (location, bytes) in objects {
            let url = location.replacen("s3://", &format!("{}/", s3.endpoint), 1);
            let (status, answer) = text(signed(&h, Method::PUT, &url, &bytes, &key)).await;
            assert_eq!(status, StatusCode::OK, "{answer}");
        }
        let (status, answer) =
            call(&h, &key, Method::POST, &commit_path, Some(commit.clone())).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        if content == 0 {
            pinned = Some(rows_at(&h.json(browse, &alice).await));
        }
    }
    let pinned = pinned.unwrap();
    let response = |url: String| h.http.get(url).header("cookie", &alice).send();
    let current = response(rows_at(&h.json(browse, &alice).await))
        .await
        .unwrap();
    assert_eq!(current.status(), StatusCode::BAD_REQUEST);
    assert!(current.text().await.unwrap().contains("delete"));
    let old = response(pinned.clone())
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(old.headers()[reqwest::header::CACHE_CONTROL], "no-store");
    let body = old.bytes().await.unwrap();
    let schema_len = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
    let schema: Value = serde_json::from_slice(&body[4..4 + schema_len]).unwrap();
    assert_eq!(schema["fields"][0]["name"], "id");
    let mut expected = (data.len() as u32).to_le_bytes().to_vec();
    expected.extend_from_slice(&0_u32.to_le_bytes());
    expected.extend_from_slice(data);
    assert_eq!(&body[4 + schema_len..], expected);
    let empty = response(rows_at(&empty))
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let schema_len = u32::from_le_bytes(empty[..4].try_into().unwrap()) as usize;
    assert_eq!(empty.len(), 4 + schema_len);
    let anonymous = h.http.get(pinned).send().await.unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    h.close().await;
}

fn manifest_list_bytes(path: &str, size: i64, content: i32) -> Vec<u8> {
    let schema = Schema::parse_str(
        r#"{
        "type":"record","name":"manifest_file","fields":[
            {"name":"manifest_path","type":"string"},
            {"name":"manifest_length","type":"long"},
            {"name":"content","type":"int"}
        ]
    }"#,
    )
    .unwrap();
    let mut writer = Writer::new(&schema, Vec::new());
    writer
        .append(record([
            ("manifest_path", Avro::String(path.to_owned())),
            ("manifest_length", Avro::Long(size)),
            ("content", Avro::Int(content)),
        ]))
        .unwrap();
    writer.into_inner().unwrap()
}

fn manifest_bytes(entries: &[(&str, i32, i32, i64)]) -> Vec<u8> {
    let schema = Schema::parse_str(
        r#"{
        "type":"record","name":"manifest_entry","fields":[
            {"name":"status","type":"int"},
            {"name":"data_file","type":{"type":"record","name":"data_file","fields":[
                {"name":"content","type":"int"},
                {"name":"file_path","type":"string"},
                {"name":"file_format","type":"string"},
                {"name":"file_size_in_bytes","type":"long"}
            ]}}
        ]
    }"#,
    )
    .unwrap();
    let mut writer = Writer::new(&schema, Vec::new());
    for (path, status, content, size) in entries {
        writer
            .append(record([
                ("status", Avro::Int(*status)),
                (
                    "data_file",
                    record([
                        ("content", Avro::Int(*content)),
                        ("file_path", Avro::String((*path).to_owned())),
                        ("file_format", Avro::String("PARQUET".to_owned())),
                        ("file_size_in_bytes", Avro::Long(*size)),
                    ]),
                ),
            ]))
            .unwrap();
    }
    writer.into_inner().unwrap()
}

fn record<const N: usize>(fields: [(&str, Avro); N]) -> Avro {
    Avro::Record(
        fields
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect(),
    )
}
