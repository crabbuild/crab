use std::sync::Arc;

use bytes::Bytes;
use crab_metadata::capsule_protocol::PointerCatalog;
use parquet::{
    data_type::{ByteArray, ByteArrayType, Int64Type},
    file::{
        properties::WriterProperties, reader::FileReader, serialized_reader::SerializedFileReader,
        writer::SerializedFileWriter,
    },
    schema::parser::parse_message_type,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::tests::{git, http::Harness, xet::publish_history};

const MANIFEST: &[u8] = br#"{
    "version": 1,
    "configurations": [{"name":"default","splits":[
        {"name":"train","files":["first.parquet","last.parquet"]},
        {"name":"metadata","files":["store.sqlite"]}
    ]}]
}"#;

fn parquet(rows: &[(i64, &str)]) -> Vec<u8> {
    let schema = Arc::new(
        parse_message_type("message rows { REQUIRED INT64 id; REQUIRED BINARY text (UTF8); }")
            .unwrap(),
    );
    let properties = Arc::new(WriterProperties::builder().build());
    let mut writer = SerializedFileWriter::new(Vec::new(), schema, properties).unwrap();
    for row in rows {
        let mut group = writer.next_row_group().unwrap();
        let mut column = group.next_column().unwrap().unwrap();
        column
            .typed::<Int64Type>()
            .write_batch(&[row.0], None, None)
            .unwrap();
        column.close().unwrap();
        let mut column = group.next_column().unwrap().unwrap();
        column
            .typed::<ByteArrayType>()
            .write_batch(&[ByteArray::from(row.1)], None, None)
            .unwrap();
        column.close().unwrap();
        group.close().unwrap();
    }
    writer.into_inner().unwrap()
}

async fn publish(h: &Harness, name: &str) -> (String, [u8; 32]) {
    let repo = h
        .server
        .repositories
        .get(&("team".into(), name.into()))
        .unwrap();
    let ordinary = parquet(&[(1, "alpha"), (2, "Café")]);
    let stored = parquet(&[(3, "café two"), (4, "omega")]);
    let oid = Sha256::digest(&stored).into();
    let pointer = crab_git::LfsPointer {
        oid,
        size: stored.len() as u64,
        extensions: vec![],
    }
    .serialize();
    crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix)
        .put(&oid, Bytes::from(stored))
        .await
        .unwrap();
    let history = git::history_with_entries(&[
        (super::MANIFEST, 0o100644, MANIFEST),
        (".gitattributes", 0o100644, b"last.parquet filter=lfs\n"),
        ("first.parquet", 0o100644, &ordinary),
        ("last.parquet", 0o100644, &pointer),
    ]);
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        history,
        PointerCatalog::new(),
    )
    .await;
    (commit, oid)
}

async fn ready(h: &Harness, root: &str, query: &str, cookie: &str) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let response = h
                .http
                .get(format!("{}{root}/index?{query}", h.origin))
                .header("cookie", cookie)
                .send()
                .await
                .unwrap();
            if response.status() == reqwest::StatusCode::ACCEPTED {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
            return response
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
        }
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn discovery_and_viewer_share_repository_grants_and_pinned_shard_order() {
    let h = Harness::new(false).await;
    h.add_repository("library").await;
    h.add_repository("empty").await;
    let (commit, source_oid) = publish(&h, "private").await;
    publish(&h, "library").await;
    let alice = h.login().await;
    let catalog = h.json("/api/datasets", &alice).await;
    assert_eq!(
        catalog["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["library", "private"],
    );
    assert_eq!(
        h.json("/api/datasets?q=library", &alice).await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        h.json("/api/datasets?after=team%2Flibrary", &alice).await["items"][0]["name"],
        "private"
    );
    let anonymous = h.json("/api/datasets", "").await;
    assert_eq!(anonymous["items"], json!([]));

    let root = "/api/repos/team/private/datasets";
    let train = format!("rev={commit}&config=default&split=train");
    let splits = h.json(&format!("{root}/splits?rev={commit}"), &alice).await;
    assert_eq!(splits["commit"], commit);
    assert_eq!(splits["splits"][0]["viewer"], true);
    assert_eq!(splits["splits"][1]["viewer"], false);

    let pending = h
        .http
        .get(format!("{}{root}/search?{train}&query=café", h.origin))
        .header("cookie", &alice)
        .send()
        .await
        .unwrap();
    assert_eq!(pending.status(), reqwest::StatusCode::ACCEPTED);
    let worker = tokio::spawn(super::run(Arc::clone(&h.server)));
    let index = ready(&h, root, &train, &alice).await;
    assert_eq!(
        index,
        json!({"state":"ready","commit":commit,"rows":4,"converted_parquet":false})
    );
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    // A cold viewer read must load the published index without opening any
    // shard, even when the original payload is temporarily unavailable.
    crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix)
        .delete(&source_oid)
        .await
        .unwrap();

    let profile = h.json(&format!("{root}/profile?{train}"), &alice).await;
    assert_eq!(profile["commit"], commit);
    assert_eq!(profile["rows"], 4);
    let id = &profile["columns"][0];
    assert_eq!(id["name"], "id");
    assert_eq!(id["numeric"]["min"], "1");
    assert_eq!(id["numeric"]["max"], "4");
    assert_eq!(
        id["numeric"]["bins"]
            .as_array()
            .unwrap()
            .iter()
            .map(|bin| bin["count"].as_u64().unwrap())
            .sum::<u64>(),
        4
    );
    let first = h
        .json(&format!("{root}/rows?{train}&offset=1&length=2"), &alice)
        .await;
    assert_eq!(
        first["rows"],
        json!([
            {"row_idx":1,"row":{"id":2,"text":"Café"}},
            {"row_idx":2,"row":{"id":3,"text":"café two"}}
        ])
    );
    assert_eq!(first["next_offset"], 3);
    let last = h
        .json(&format!("{root}/rows?{train}&offset=3"), &alice)
        .await;
    assert_eq!(last["next_offset"], Value::Null);
    assert_eq!(last["rows"][0]["row"]["id"], 4);

    let search = h
        .json(
            &format!("{root}/search?{train}&query=CAF%C3%89&column=text&length=1"),
            &alice,
        )
        .await;
    assert_eq!(search["rows"][0]["row_idx"], 1);
    assert_eq!(search["next_offset"], 2);
    let filtered = h
        .json(
            &format!("{root}/filter?{train}&column=id&op=gt&value=2"),
            &alice,
        )
        .await;
    assert_eq!(filtered["rows"][0]["row"]["id"], 3);
    assert_eq!(filtered["rows"][1]["row"]["id"], 4);

    for (query, status) in [
        ("rev=main", reqwest::StatusCode::BAD_REQUEST),
        (
            "rev=ffffffffffffffffffffffffffffffffffffffff",
            reqwest::StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(
            h.http
                .get(format!("{}{root}/splits?{query}", h.origin))
                .header("cookie", &alice)
                .send()
                .await
                .unwrap()
                .status(),
            status
        );
    }

    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let catalog = h.server.catalog().unwrap();
    let mut members = catalog.membership("team", "private").await.unwrap().members;
    members.retain(|member| member.subject != "bob-id");
    catalog
        .set_members("team", "private", members, false)
        .await
        .unwrap();
    let remaining = h.json("/api/datasets", &bob).await;
    assert!(
        remaining["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["name"] != "private")
    );
    for route in ["rows", "profile"] {
        assert_eq!(
            h.http
                .get(format!("{}{root}/{route}?{train}", h.origin))
                .header("cookie", &bob)
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::NOT_FOUND,
        );
    }
    h.close().await;
    worker.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn background_conversion_publishes_parquet_and_serves_indexed_rows() {
    let h = Harness::new(false).await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let history = git::history_with_entries(&[
        (super::MANIFEST, 0o100644, br#"{"version":1,"configurations":[{"name":"default","splits":[
            {"name":"train","files":["reviews.jsonl"]},{"name":"labels","files":["labels.csv"]}
        ]}]}"#),
        ("reviews.jsonl", 0o100644, b"{\"id\":1,\"review\":\"Early CAF\xc3\x89\",\"tags\":[1,2],\"serial\":9007199254740992}\n{\"id\":3,\"review\":\"Later review\",\"serial\":9007199254740993}\n"),
        ("labels.csv", 0o100644, b"id,label\n1,\"approved, verified\"\n"),
    ]);
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        history,
        PointerCatalog::new(),
    )
    .await;
    let worker = tokio::spawn(super::run(Arc::clone(&h.server)));
    let alice = h.login().await;
    let root = "/api/repos/team/private/datasets";
    let query = format!("rev={commit}&config=default&split=train");
    assert_eq!(
        ready(&h, root, &query, &alice).await["converted_parquet"],
        true
    );
    let profile = h.json(&format!("{root}/profile?{query}"), &alice).await;
    let tags = &profile["columns"][3];
    assert_eq!(tags["name"], "tags");
    assert_eq!(tags["absent"], 1);
    assert_eq!(tags["nulls"], 0);
    assert_eq!(tags["types"]["array"], 1);
    let serial = &profile["columns"][2]["numeric"];
    assert_eq!(serial["min"], "9007199254740992");
    assert_eq!(serial["max"], "9007199254740993");
    assert_eq!(serial["bins"][0]["count"], 2);
    let review = &profile["columns"][1];
    assert_eq!(
        review["categories"],
        json!([{"value":"Early CAFÉ","count":1},{"value":"Later review","count":1}])
    );
    let filter = h
        .json(
            &format!("{root}/filter?{query}&column=id&op=ge&value=2"),
            &alice,
        )
        .await;
    assert_eq!(
        filter["rows"],
        json!([{"row_idx":1,"row":{"id":3,"review":"Later review","serial":9007199254740993u64}}])
    );
    let search = h
        .json(&format!("{root}/search?{query}&query=CAF%C3%89"), &alice)
        .await;
    assert_eq!(search["rows"][0]["row"]["tags"], json!([1, 2]));
    let export = h
        .http
        .get(format!("{}{root}/parquet?{query}", h.origin))
        .header("cookie", &alice)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let parquet = SerializedFileReader::new(export).unwrap();
    assert_eq!(
        parquet
            .get_row_iter(None)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .to_json_value()["id"],
        1
    );
    let csv = format!("rev={commit}&config=default&split=labels");
    assert_eq!(ready(&h, root, &csv, &alice).await["rows"], 1);
    let filtered = h
        .json(
            &format!("{root}/filter?{csv}&column=label&op=eq&value=%22approved%2C%20verified%22"),
            &alice,
        )
        .await;
    assert_eq!(filtered["rows"][0]["row"]["id"], "1");
    h.close().await;
    worker.await.unwrap().unwrap();
}
