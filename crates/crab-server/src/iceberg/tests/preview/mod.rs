use super::*;

#[cfg(unix)]
mod scale;
use apache_avro::{Schema, Writer, types::Value as Avro};
use std::sync::Arc;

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

mod equality;
mod index;
mod positions;
mod query;

async fn preview_deletes(h: &Harness, session: &str, view: &Value) -> Vec<Vec<u32>> {
    let url = format!(
        "{}/api/repos/team/private/tables/rows?rev={}&namespace=analytics&table=events",
        h.origin,
        view["commit"].as_str().unwrap()
    );
    let response = h
        .http
        .get(url)
        .header("cookie", session)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.bytes().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let mut input = &body[..];
    let word = |bytes: &mut &[u8]| {
        let (first, rest) = bytes.split_at(4);
        *bytes = rest;
        u32::from_le_bytes(first.try_into().unwrap())
    };
    let schema = word(&mut input) as usize;
    input = &input[schema..];
    let mut masks = Vec::new();
    while !input.is_empty() {
        let len = word(&mut input) as usize;
        let count = word(&mut input);
        masks.push((0..count).map(|_| word(&mut input)).collect());
        input = &input[len..];
    }
    masks
}

fn vector_bytes(target: &str, position: u32) -> Vec<u8> {
    let mut blob = vec![0xd1, 0xd3, 0x39, 0x64];
    blob.extend_from_slice(&1_u64.to_le_bytes());
    blob.extend_from_slice(&0_u32.to_le_bytes());
    roaring::RoaringBitmap::from_iter([position])
        .serialize_into(&mut blob)
        .unwrap();
    let mut crc = flate2::Crc::new();
    crc.update(&blob);
    let mut puffin = b"PFA1".to_vec();
    puffin.extend_from_slice(&(blob.len() as u32).to_be_bytes());
    puffin.extend(blob);
    puffin.extend_from_slice(&crc.sum().to_be_bytes());
    let metadata = serde_json::to_vec(&json!({"blobs":[{
        "type":"deletion-vector-v1","fields":[2147483645],"snapshot-id":-1,
        "sequence-number":-1,"offset":4,"length":puffin.len()-4,
        "properties":{"referenced-data-file":target,"cardinality":"1"}
    }]}))
    .unwrap();
    puffin.extend_from_slice(b"PFA1");
    puffin.extend_from_slice(&metadata);
    puffin.extend_from_slice(&(metadata.len() as u32).to_le_bytes());
    puffin.extend_from_slice(&[0; 4]);
    puffin.extend_from_slice(b"PFA1");
    puffin
}

fn vector_manifest(target: &str, location: &str, puffin: &[u8]) -> Vec<u8> {
    let size = puffin.len() as i64;
    let length = i64::from(u32::from_be_bytes(puffin[4..8].try_into().unwrap())) + 8;
    let schema = Schema::parse_str(
        r#"{
        "type":"record","name":"manifest_entry","fields":[
            {"name":"status","type":"int"},
            {"name":"data_file","type":{"type":"record","name":"data_file","fields":[
                {"name":"content","type":"int"},
                {"name":"file_path","type":"string"},
                {"name":"file_format","type":"string"},
                {"name":"partition","type":{"type":"record","name":"partition","fields":[]}},
                {"name":"record_count","type":"long"},
                {"name":"file_size_in_bytes","type":"long"},
                {"name":"referenced_data_file","type":"string"},
                {"name":"content_offset","type":"long"},
                {"name":"content_size_in_bytes","type":"long"}
            ]}}
        ]
    }"#,
    )
    .unwrap();
    let mut writer = Writer::new(&schema, Vec::new());
    writer
        .append(record([
            ("status", Avro::Int(1)),
            (
                "data_file",
                record([
                    ("content", Avro::Int(1)),
                    ("file_path", Avro::String(location.into())),
                    ("file_format", Avro::String("PUFFIN".into())),
                    ("partition", Avro::Record(Vec::new())),
                    ("record_count", Avro::Long(1)),
                    ("file_size_in_bytes", Avro::Long(size)),
                    ("referenced_data_file", Avro::String(target.into())),
                    ("content_offset", Avro::Long(4)),
                    ("content_size_in_bytes", Avro::Long(length)),
                ]),
            ),
        ]))
        .unwrap();
    writer.into_inner().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn v3_vectors_and_time_travel_are_scoped_to_each_snapshot() {
    let h = Harness::with_ci_key("iceberg-v3-history").await;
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
    let data = format!("{root}/data/a.parquet");
    let parquet = parquet_rows(&[17]);
    let miscounted = format!("{root}/data/two.parquet");
    let two = parquet_rows(&[1, 2]);
    let miscounted_manifest = format!("{root}/metadata/miscounted.avro");
    let wrong = manifest_bytes(&[(&miscounted, 1, 0, two.len() as i64)]);
    let wrong_count = (miscounted_manifest.as_str(), wrong.len() as i64, 0);
    let positions = format!("{root}/data/positions.parquet");
    let position_path = format!("{root}/metadata/positions.avro");
    let position_files = manifest_bytes(&[(&positions, 1, 1, parquet.len() as i64)]);
    let new_delete = (position_path.as_str(), position_files.len() as i64, 1);
    let manifest = format!("{root}/metadata/data.avro");
    let entries = manifest_bytes(&[(&data, 1, 0, parquet.len() as i64)]);
    let data_entry = (manifest.as_str(), entries.len() as i64, 0);
    // The replacement sorts before the original but is second in the
    // manifest. Its stored ID collides with the first file's inherited ID.
    let updated = format!("{root}/data/0.parquet");
    let updated_bytes = parquet_columns(
        "message table { REQUIRED INT64 id = 1; REQUIRED INT64 _row_id = 2147483540; }",
        &[&[18], &[0]],
    );
    let moved = format!("{root}/metadata/moved.avro");
    let moved_bytes = manifest_bytes(&[
        (&data, 1, 0, parquet.len() as i64),
        (&updated, 1, 0, updated_bytes.len() as i64),
    ]);
    let moved_entry = (moved.as_str(), moved_bytes.len() as i64, 0);
    let puffin = vector_bytes(&data, 0);
    let deletes = format!("{root}/data/deletes.puffin");
    let vector = vector_manifest(&data, &deletes, &puffin);
    let aliased = vector_manifest(&updated, &deletes, &puffin);
    let alias_path = format!("{root}/metadata/alias.avro");
    let alias_entry = (alias_path.as_str(), aliased.len() as i64, 1);
    let mismatch = format!("{root}/data/mismatch.puffin");
    let mismatched = vector_bytes(&updated, 0);
    let mismatch_path = format!("{root}/metadata/mismatch.avro");
    let mismatch_bytes = vector_manifest(&data, &mismatch, &mismatched);
    let mismatch_entry = (mismatch_path.as_str(), mismatch_bytes.len() as i64, 1);
    let corrupt = format!("{root}/data/corrupt.puffin");
    let mut damaged = puffin.clone();
    damaged[10] ^= 1;
    let bad_path = format!("{root}/metadata/bad.avro");
    let bad = vector_manifest(&data, &corrupt, &damaged);
    let bad_entry = (bad_path.as_str(), bad.len() as i64, 1);
    let first = format!("{root}/metadata/dv1.avro");
    let second = format!("{root}/metadata/dv2.avro");
    let dv = (first.as_str(), vector.len() as i64, 1);
    let duplicate = (second.as_str(), vector.len() as i64, 1);
    for (location, bytes) in [
        (&updated, updated_bytes),
        (&alias_path, aliased),
        (&moved, moved_bytes),
        (&positions, parquet.clone()),
        (&position_path, position_files),
        (&data, parquet),
        (&miscounted, two),
        (&miscounted_manifest, wrong),
        (&manifest, entries),
        (&deletes, puffin),
        (&mismatch, mismatched),
        (&mismatch_path, mismatch_bytes),
        (&corrupt, damaged),
        (&bad_path, bad),
        (&first, vector.clone()),
        (&second, vector),
    ] {
        let url = location.replacen("s3://", &format!("{}/", s3.endpoint), 1);
        let (status, answer) = text(signed(&h, Method::PUT, &url, &bytes, &key)).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let browse = "/api/repos/team/private/tables?rev=dev&namespace=analytics&table=events";
    let mut original = Value::Null;
    for (id, manifests, expected) in [
        (1, vec![data_entry], StatusCode::OK),
        (2, vec![dv], StatusCode::BAD_REQUEST),
        (3, vec![data_entry, dv, duplicate], StatusCode::BAD_REQUEST),
        (6, vec![data_entry, bad_entry], StatusCode::BAD_REQUEST),
        (
            16,
            vec![data_entry, mismatch_entry],
            StatusCode::BAD_REQUEST,
        ),
        (7, vec![data_entry, dv], StatusCode::BAD_REQUEST),
        (8, vec![data_entry, dv], StatusCode::BAD_REQUEST),
        (9, vec![wrong_count], StatusCode::BAD_REQUEST),
        (10, vec![new_delete], StatusCode::BAD_REQUEST),
        (11, vec![moved_entry], StatusCode::BAD_REQUEST),
        (14, vec![moved_entry], StatusCode::BAD_REQUEST),
        (
            15,
            vec![moved_entry, dv, alias_entry],
            StatusCode::BAD_REQUEST,
        ),
        (4, vec![data_entry, dv], StatusCode::OK),
        (5, vec![data_entry, duplicate], StatusCode::OK),
    ] {
        let parent = match id {
            1 => None,
            5 => Some(4),
            _ => Some(1),
        };
        let mut change = append(&table, id, parent);
        let list = change["updates"][0]["snapshot"]["manifest-list"]
            .as_str()
            .unwrap();
        let url = list.replacen("s3://", &format!("{}/", s3.endpoint), 1);
        let (status, answer) = text(signed(
            &h,
            Method::PUT,
            &url,
            &manifest_list(
                &manifests,
                !matches!(id, 1 | 7),
                if id == 10 { id } else { 1 },
                i32::from(id == 14),
            ),
            &key,
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        if id > 1 {
            let snapshot = &mut change["updates"][0]["snapshot"];
            // The first v3 snapshot assigns row IDs to the reused v2 manifest.
            snapshot["first-row-id"] = json!(i64::from(id == 5));
            snapshot["added-rows"] = json!(match id {
                5 | 8 => 0,
                11 | 15 => 2,
                _ => 1,
            });
            snapshot["summary"]["operation"] = json!("delete");
            if id != 5 {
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
        assert_eq!(status, expected, "{answer}");
        if id == 1 {
            original = h.json(browse, &alice).await;
        } else if expected == StatusCode::BAD_REQUEST {
            assert!(
                answer["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(match id {
                        7 => "missing its first row ID",
                        8 => "row allocation",
                        9 => "Parquet record count",
                        10 => "New v3 position deletes",
                        11 => "Duplicate live Iceberg row ID",
                        14 => "Unknown Iceberg partition spec ID",
                        15 => "Overlapping deletion vector ranges",
                        16 => "Puffin deletion vector disagrees with manifest",
                        _ => "deletion vector",
                    }),
                "{answer}"
            );
            assert_eq!(h.json(browse, &alice).await["commit"], original["commit"]);
        }
    }
    let mut schema = table["metadata"]["schemas"][0].clone();
    schema["schema-id"] = json!(1);
    schema["fields"][0]["name"] = json!("event_id");
    let (status, answer) = call(
        &h,
        &key,
        Method::POST,
        &format!("{path}/events"),
        Some(json!({"updates":[
            {"action":"add-schema","schema":schema}, {"action":"set-current-schema","schema-id":-1}
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let latest = h.json(browse, &alice).await;
    assert_eq!(latest["table"]["schema"]["fields"][0]["name"], "event_id");
    let old = h.json(&format!("{browse}&snapshot=1"), &alice).await;
    assert_eq!(old["table"]["schema"]["fields"][0]["name"], "id");
    let commit = latest["commit"].as_str().unwrap();
    let rows = format!(
        "{}/api/repos/team/private/tables/rows?rev={commit}&namespace=analytics&table=events",
        h.origin
    );
    for (suffix, name, deleted) in [
        ("", "event_id", 1),
        ("&snapshot=5", "id", 1),
        ("&snapshot=1", "id", 0),
    ] {
        let body = h
            .http
            .get(format!("{rows}{suffix}"))
            .header("cookie", &alice)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let end = 4 + u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
        let schema: Value = serde_json::from_slice(&body[4..end]).unwrap();
        assert_eq!(schema["fields"][0]["name"], name);
        assert_eq!(
            u32::from_le_bytes(body[end + 4..end + 8].try_into().unwrap()),
            deleted
        );
    }
    let absent = h
        .http
        .get(format!("{rows}&snapshot=2"))
        .header("cookie", &alice)
        .send()
        .await
        .unwrap();
    assert_eq!(absent.status(), StatusCode::NOT_FOUND);
    let restore = json!({"request_id":Uuid::now_v7(),"reference":"refs/heads/dev","expected_head":commit,
        "change":{"kind":"restore_snapshot","namespace":"analytics","name":"events","snapshot":"1"}});
    for _ in 0..2 {
        h.write(
            Method::POST,
            "/api/repos/team/private/tables",
            &alice,
            restore.clone(),
        )
        .await
        .error_for_status()
        .unwrap();
    }
    let restored = h.json(browse, &alice).await;
    assert_eq!(restored["table"]["current_snapshot"], "1");
    assert_eq!(restored["table"]["schema"]["fields"][0]["name"], "event_id");
    assert_eq!(restored["table"]["snapshot_count"], 3);
    assert_eq!(
        history(&h, &alice, "dev")
            .await
            .iter()
            .filter(|message| message.starts_with("Restore Iceberg table"))
            .count(),
        1
    );
    // A deleted original can share its ID with its replacement. Removing
    // that mask in the following snapshot would expose both rows again.
    let mut head = restored["commit"].clone();
    for (id, parent, manifests) in [(12, 1, vec![moved_entry, dv]), (13, 12, vec![moved_entry])] {
        let mut change = append(&table, id, Some(parent));
        let snapshot = &mut change["updates"][0]["snapshot"];
        snapshot["first-row-id"] = json!(if id == 12 { 1 } else { 2 });
        snapshot["added-rows"] = json!(i64::from(id == 12));
        snapshot["summary"]["operation"] = json!("overwrite");
        let url = snapshot["manifest-list"].as_str().unwrap().replacen(
            "s3://",
            &format!("{}/", s3.endpoint),
            1,
        );
        let bytes = manifest_list(&manifests, true, 1, 0);
        let (status, answer) = text(signed(&h, Method::PUT, &url, &bytes, &key)).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let (status, answer) = call(
            &h,
            &key,
            Method::POST,
            &format!("{path}/events"),
            Some(change),
        )
        .await;
        let visible = h.json(browse, &alice).await;
        if id == 12 {
            assert_eq!(status, StatusCode::OK, "{answer}");
            assert_eq!(visible["table"]["current_snapshot"], "12");
            head = visible["commit"].clone();
        } else {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
            assert!(
                answer["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("Duplicate live Iceberg row ID"),
                "{answer}"
            );
            assert_eq!(visible["commit"], head);
        }
    }
    h.close().await;
}

fn manifest_list_bytes(path: &str, size: i64, content: i32) -> Vec<u8> {
    manifest_list(&[(path, size, content)], false, 1, 0)
}

fn manifest_list(
    entries: &[(&str, i64, i32)],
    lineage: bool,
    sequence: i64,
    spec_id: i32,
) -> Vec<u8> {
    manifest_list_at(entries, lineage.then_some(0), sequence, spec_id)
}

fn manifest_list_at(
    entries: &[(&str, i64, i32)],
    first: Option<i64>,
    sequence: i64,
    spec_id: i32,
) -> Vec<u8> {
    let schema = Schema::parse_str(
        r#"{
        "type":"record","name":"manifest_file","fields":[
            {"name":"manifest_path","type":"string"},
            {"name":"manifest_length","type":"long"},
            {"name":"content","type":"int"},
            {"name":"partition_spec_id","type":"int"},
            {"name":"sequence_number","type":"long"},
            {"name":"added_snapshot_id","type":"long"},
            {"name":"first_row_id","type":["null","long"]}
        ]
    }"#,
    )
    .unwrap();
    let mut writer = Writer::new(&schema, Vec::new());
    for &(path, size, content) in entries {
        writer
            .append(record([
                ("manifest_path", Avro::String(path.to_owned())),
                ("manifest_length", Avro::Long(size)),
                ("content", Avro::Int(content)),
                ("partition_spec_id", Avro::Int(spec_id)),
                ("sequence_number", Avro::Long(sequence)),
                ("added_snapshot_id", Avro::Long(sequence)),
                (
                    "first_row_id",
                    if let Some(first) = first
                        && content == 0
                    {
                        Avro::Union(1, Box::new(Avro::Long(first)))
                    } else {
                        Avro::Union(0, Box::new(Avro::Null))
                    },
                ),
            ]))
            .unwrap();
    }
    writer.into_inner().unwrap()
}

fn manifest_bytes(entries: &[(&str, i32, i32, i64)]) -> Vec<u8> {
    manifest_records(entries, 1)
}

pub(in crate::iceberg) fn manifest_records(
    entries: &[(&str, i32, i32, i64)],
    rows: i64,
) -> Vec<u8> {
    let schema = Schema::parse_str(
        r#"{
        "type":"record","name":"manifest_entry","fields":[
            {"name":"status","type":"int"},
            {"name":"data_file","type":{"type":"record","name":"data_file","fields":[
                {"name":"content","type":"int"},
                {"name":"file_path","type":"string"},
                {"name":"file_format","type":"string"},
                {"name":"partition","type":{"type":"record","name":"partition","fields":[]}},
                {"name":"record_count","type":"long"},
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
                        ("partition", Avro::Record(Vec::new())),
                        ("record_count", Avro::Long(rows)),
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

pub(in crate::iceberg) fn parquet_rows(ids: &[i64]) -> Vec<u8> {
    parquet_columns("message table { REQUIRED INT64 id = 1; }", &[ids])
}

fn parquet_columns(schema: &str, columns: &[&[i64]]) -> Vec<u8> {
    parquet_groups(schema, &[columns])
}

fn parquet_groups(schema: &str, groups: &[&[&[i64]]]) -> Vec<u8> {
    use parquet::{
        data_type::Int64Type, file::writer::SerializedFileWriter,
        schema::parser::parse_message_type,
    };
    let schema = parse_message_type(schema).unwrap();
    let mut writer =
        SerializedFileWriter::new(Vec::new(), Arc::new(schema), Default::default()).unwrap();
    for &columns in groups {
        let mut group = writer.next_row_group().unwrap();
        for values in columns {
            let mut column = group.next_column().unwrap().unwrap();
            column
                .typed::<Int64Type>()
                .write_batch(values, None, None)
                .unwrap();
            column.close().unwrap();
        }
        group.close().unwrap();
    }
    writer.into_inner().unwrap()
}

async fn compacted_rows(h: &Harness, cookie: &str, revision: &str) -> (usize, Vec<i64>) {
    use parquet::{
        file::reader::{FileReader, SerializedFileReader},
        record::RowAccessor,
    };
    let path = |suffix, revision| {
        format!(
            "/api/repos/team/private/tables{suffix}?rev={revision}&namespace=analytics&table=events"
        )
    };
    let view = h.json(&path("", revision), cookie).await;
    let body = h
        .http
        .get(format!(
            "{}{}",
            h.origin,
            path("/rows", view["commit"].as_str().unwrap())
        ))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let schema = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
    let mut offset = 4 + schema;
    let mut files = 0;
    let mut rows = Vec::new();
    while offset < body.len() {
        let length = u32::from_le_bytes(body[offset..offset + 4].try_into().unwrap()) as usize;
        let kind = u32::from_le_bytes(body[offset + 4..offset + 8].try_into().unwrap());
        assert_eq!(kind, 0);
        offset += 8;
        let parquet = SerializedFileReader::new(body.slice(offset..offset + length)).unwrap();
        rows.extend(
            parquet
                .get_row_iter(None)
                .unwrap()
                .map(|row| row.unwrap().get_long(0).unwrap()),
        );
        offset += length;
        files += 1;
    }
    rows.sort_unstable();
    (files, rows)
}

#[tokio::test(flavor = "multi_thread")]
async fn native_compaction_stages_two_groups_in_one_replacement_snapshot() {
    use crate::iceberg::{
        maintenance::compact,
        manifest_cache::Index,
        metadata::{TableMetadata, Update},
    };

    let h = Harness::with_ci_key("iceberg-multi-group").await;
    let repo = h.server.repositories.values()[0].clone();
    let id = Uuid::now_v7();
    let request = serde_json::from_value(create("events")).unwrap();
    let mut table = TableMetadata::create(repo.id, id, &request, 1_000).unwrap();
    let path = |name: &str| repo.layout.table_path(&format!("{id}/{name}"));
    let parquet = bytes::Bytes::from(parquet_rows(&[7]));
    let mut names = Vec::new();
    for i in 0..256 {
        let name = format!("data/{i}.parquet");
        repo.store.put(&path(&name), parquet.clone()).await.unwrap();
        names.push(format!("{}/{name}", table.location));
    }
    let entries: Vec<_> = names
        .iter()
        .map(|name| (name.as_str(), 1, 0, parquet.len() as i64))
        .collect();
    let manifest = manifest_bytes(&entries);
    let list = manifest_list_bytes(
        &format!("{}/metadata/m.avro", table.location),
        manifest.len() as i64,
        0,
    );
    repo.store
        .put(&path("metadata/m.avro"), manifest.into())
        .await
        .unwrap();
    repo.store
        .put(&path("metadata/list.avro"), list.into())
        .await
        .unwrap();
    table.snapshots.push(
        serde_json::from_value(json!({
            "snapshot-id":1, "sequence-number":1, "timestamp-ms":2_000,
            "manifest-list":format!("{}/metadata/list.avro", table.location),
            "summary":{"operation":"append"}, "schema-id":0
        }))
        .unwrap(),
    );
    table.current_snapshot_id = Some(1);
    table.last_sequence_number = 1;

    let index = Index::open(None).await;
    let rewrite = compact::updates(&index, &repo, &table, 3_000)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rewrite.inputs, 256);
    assert!(!rewrite.backlog);
    let [
        Update::AddSnapshot { snapshot },
        Update::SetSnapshotRef { snapshot_id, .. },
    ] = rewrite.updates.as_slice()
    else {
        panic!("expected one replacement and main ref update")
    };
    assert_eq!(snapshot.snapshot_id, *snapshot_id);
    assert_eq!(snapshot.summary["added-data-files"], "2");
    assert_eq!(snapshot.summary["total-records"], "256");
    // Re-plan from the actual staged list and manifest. Both output paths
    // must survive even though their Parquet payloads are byte-identical.
    table.current_snapshot_id = Some(*snapshot_id);
    table.last_sequence_number = snapshot.sequence_number;
    table.snapshots.push(snapshot.clone());
    let rewrite = compact::updates(&index, &repo, &table, 4_000)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rewrite.inputs, 2);
    h.close().await;
}

async fn assert_scheduled_compaction(h: Harness) {
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let (status, result) = call(
        &h,
        &key,
        Method::POST,
        &format!("{prefix}/namespaces"),
        Some(json!({"namespace":["analytics"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let path = format!("{prefix}/namespaces/analytics/tables");
    let (status, table) = call(&h, &key, Method::POST, &path, Some(create("events"))).await;
    assert_eq!(status, StatusCode::OK, "{table}");
    let root = table["metadata"]["location"].as_str().unwrap();
    let change = append(&table, 1, None);
    let list = change["updates"][0]["snapshot"]["manifest-list"]
        .as_str()
        .unwrap();
    let manifest = format!("{list}.manifest");
    let first = format!("{root}/data/first.parquet");
    let second = format!("{root}/data/second.parquet");
    let first_bytes = parquet_rows(&[7]);
    let second_bytes = parquet_rows(&[13]);
    let entries = manifest_bytes(&[
        (&first, 1, 0, first_bytes.len() as i64),
        (&second, 1, 0, second_bytes.len() as i64),
    ]);
    let manifest_list = manifest_list_bytes(&manifest, entries.len() as i64, 0);
    for (location, bytes) in [
        (first.as_str(), first_bytes),
        (second.as_str(), second_bytes),
        (&manifest, entries),
        (list, manifest_list),
    ] {
        let url = location.replacen("s3://", &format!("{}/", s3.endpoint), 1);
        let (status, answer) = text(signed(&h, Method::PUT, &url, &bytes, &key)).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let (status, answer) = call(
        &h,
        &key,
        Method::POST,
        &format!("{path}/events"),
        Some(change),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let token: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            &alice,
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut remote = url::Url::parse(&format!("{}/git/team/private.git", h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote.set_password(token["token"].as_str()).unwrap();
    let checkout = tempfile::tempdir().unwrap();
    crate::tests::git::success(checkout.path(), &["init", "-q"]).await;
    crate::tests::git::success(
        checkout.path(),
        &["fetch", remote.as_str(), "refs/heads/dev"],
    )
    .await;
    crate::tests::git::success(
        checkout.path(),
        &[
            "push",
            remote.as_str(),
            "FETCH_HEAD:refs/tags/before-compaction",
        ],
    )
    .await;
    let repo = h.server.repositories.values()[0].clone();
    let settings = "/api/repos/team/private/tables/maintenance";
    h.write(
        Method::PUT,
        settings,
        &alice,
        json!({
            "reference":"refs/heads/dev",
            "retention":null,
            "compact":true,
        }),
    )
    .await
    .error_for_status()
    .unwrap();
    let (one, two) = tokio::join!(
        super::super::maintenance::run_repository(&h.server, &repo),
        super::super::maintenance::run_repository(&h.server, &repo),
    );
    one.unwrap();
    two.unwrap();
    let status = h.json(settings, &alice).await;
    assert_eq!(status["history"].as_array().unwrap().len(), 1);
    assert_eq!(status["history"][0]["compacted_files"], 2, "{status}");
    assert_eq!(compacted_rows(&h, &alice, "dev").await, (1, vec![7, 13]));
    assert_eq!(
        compacted_rows(&h, &alice, "refs/tags/before-compaction").await,
        (2, vec![7, 13])
    );
    let after = repo.ref_oid("refs/heads/dev").await.unwrap();
    super::super::maintenance::run_repository(&h.server, &repo)
        .await
        .unwrap();
    assert_eq!(repo.ref_oid("refs/heads/dev").await.unwrap(), after);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn scheduled_compaction_rewrites_files_and_preserves_tagged_rows() {
    assert_scheduled_compaction(Harness::with_ci_key("iceberg-compaction").await).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated RustFS bucket"]
async fn rustfs_scheduled_compaction_rewrites_files_and_preserves_tagged_rows() {
    let store = crate::tests::http::rustfs_store("iceberg-compaction");
    assert_scheduled_compaction(Harness::with_ci_key_store("iceberg-compaction", store).await)
        .await;
}
