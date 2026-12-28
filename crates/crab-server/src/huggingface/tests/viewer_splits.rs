//! `/is-valid` and `/splits` through a real Hub listener.
use std::sync::Arc;

use axum::http::StatusCode;
use crab_metadata::capsule_protocol::PointerCatalog;
use crab_storage::{
    Store,
    test_support::{CountingObjectStore, ObjectReadKind},
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::{Listener, alice, serve};
use crate::{
    api::datasets::{hub, prepare_due},
    auth::Principal,
    huggingface::viewer::{conforms, document},
    tests::{git, http::Harness, xet::publish_history},
};

const SPLITS: &[u8] = br#"{"version":1,"configurations":[
    {"name":"default","splits":[
        {"name":"train","files":["train.jsonl"]},
        {"name":"broken","files":["broken.jsonl"]},
        {"name":"metadata","files":["store.sqlite"]}
    ]},
    {"name":"native","splits":[{"name":"train","files":["native.parquet"]}]},
    {"name":"waiting","splits":[
        {"name":"train","files":["first.csv"]},
        {"name":"test","files":["second.csv"]}
    ]}
]}"#;
const DATASET: &str = "team/private";

fn parquet(ids: &[i64]) -> Vec<u8> {
    use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
    let text: Vec<_> = ids.iter().map(|id| format!("row {id}")).collect();
    let batch = RecordBatch::try_from_iter([
        ("id", Arc::new(Int64Array::from(ids.to_vec())) as ArrayRef),
        ("text", Arc::new(StringArray::from(text)) as ArrayRef),
    ])
    .unwrap();
    let mut writer =
        parquet::arrow::ArrowWriter::try_new(Vec::new(), batch.schema(), None).unwrap();
    writer.write(&batch).unwrap();
    writer.into_inner().unwrap()
}

struct Fixture {
    h: Harness,
    counter: Arc<CountingObjectStore>,
    listener: Listener,
    token: String,
}

impl Fixture {
    /// Publishes `team/private`, which alice reads, with a ready, a failed
    /// and an unsupported split in `default`, an LFS Parquet split in
    /// `native` and two never-queued splits in `waiting`. Prepares the
    /// queued splits.
    async fn new() -> Self {
        let f = Self::empty().await;
        let h = &f.h;
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let stored = parquet(&[1, 2]);
        let oid: [u8; 32] = Sha256::digest(&stored).into();
        let size = stored.len() as u64;
        let lfs = crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix);
        lfs.put(&oid, bytes::Bytes::from(stored)).await.unwrap();
        // Direct fixture publication bypasses the LFS verification that gives
        // /size and /info a validator for interactive footer range reads.
        lfs.verify_size(&oid, size).await.unwrap();
        let pointer = crab_git::LfsPointer {
            oid,
            size,
            extensions: vec![],
        }
        .serialize();
        let history = git::history_with_entries(&[
            ("crab-datasets.json", 0o100644, SPLITS),
            (".gitattributes", 0o100644, b"native.parquet filter=lfs\n"),
            ("train.jsonl", 0o100644, b"{\"id\":1}\n{\"id\":2}\n"),
            ("broken.jsonl", 0o100644, b"not json\n"),
            ("store.sqlite", 0o100644, b"SQLite"),
            ("native.parquet", 0o100644, &pointer),
            ("first.csv", 0o100644, b"id\n1\n"),
            ("second.csv", 0o100644, b"id\n2\n"),
        ]);
        publish_history(
            &repo.layout,
            "refs/heads/main",
            history,
            PointerCatalog::new(),
        )
        .await;
        f.prepare(&[
            ("default", "train"),
            ("default", "broken"),
            ("native", "train"),
        ])
        .await;
        f
    }

    async fn empty() -> Self {
        let counter = Arc::new(CountingObjectStore::new(Arc::new(
            object_store::memory::InMemory::new(),
        )));
        let store = Store::new(counter.clone()).with_target_identity([7; 32]);
        let h = Harness::with_ci_key_store("huggingface-viewer-splits", store).await;
        let token = alice(&h).await;
        let listener = serve(&h).await;
        Self {
            h,
            counter,
            listener,
            token,
        }
    }

    async fn prepare(&self, splits: &[(&str, &str)]) {
        let server = &self.h.server;
        let snapshot = hub::open(server, &Principal::local(), "team", "private", None)
            .await
            .unwrap();
        for (config, split) in splits {
            snapshot.queue(server, config, split).await.unwrap();
        }
        let repo = server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        while prepare_due(server, &repo).await.unwrap() {}
    }

    async fn get(&self, path: &str) -> (StatusCode, Option<String>, Value) {
        let response = self
            .h
            .http
            .get(format!("{}{path}", self.listener.endpoint))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let code = response
            .headers()
            .get("x-error-code")
            .map(|value| value.to_str().unwrap().to_owned());
        (status, code, response.json().await.unwrap_or(Value::Null))
    }
}

fn split(config: &str, split: &str) -> Value {
    json!({"dataset": DATASET, "config": config, "split": split})
}

fn capabilities(enabled: bool) -> Value {
    json!({
        "viewer": enabled,
        "preview": enabled,
        "search": enabled,
        "filter": enabled,
        "statistics": enabled,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn splits_list_every_split_and_group_pending_and_failed_by_configuration() {
    let f = Fixture::new().await;
    let (status, _, mut body) = f.get(&format!("/splits?dataset={DATASET}")).await;
    let schema = conforms(&document(), "SplitsResponse", &body);
    // The failure message comes from the JSON reader; its prefix is enough.
    let error = body["failed"][0]["error"]["error"].take();
    assert_eq!(
        (
            status,
            schema,
            error
                .as_str()
                .is_some_and(|e| e.starts_with("Invalid JSON")),
            body
        ),
        (
            StatusCode::OK,
            Ok(()),
            true,
            json!({
                "splits": [
                    split("default", "train"),
                    split("default", "broken"),
                    split("default", "metadata"),
                    split("native", "train"),
                    split("waiting", "train"),
                    split("waiting", "test"),
                ],
                "pending": [{"dataset": DATASET, "config": "waiting"}],
                "failed": [{"dataset": DATASET, "config": "default", "error": {"error": null}}],
            })
        )
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn splits_with_config_list_only_that_configuration() {
    let f = Fixture::new().await;
    let (status, _, body) = f
        .get(&format!("/splits?dataset={DATASET}&config=waiting"))
        .await;
    assert_eq!(
        (status, body),
        (
            StatusCode::OK,
            json!({
                "splits": [split("waiting", "train"), split("waiting", "test")],
                "pending": [{"dataset": DATASET, "config": "waiting"}],
                "failed": [],
            })
        )
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn is_valid_reports_only_capabilities_a_ready_split_answers() {
    let f = Fixture::new().await;
    let root = document();
    let mut answers = Vec::new();
    for scope in ["", "&config=waiting", "&config=native&split=train"] {
        let (status, _, body) = f.get(&format!("/is-valid?dataset={DATASET}{scope}")).await;
        answers.push((status, conforms(&root, "IsValidResponse", &body), body));
    }
    let ok = |enabled| (StatusCode::OK, Ok(()), capabilities(enabled));
    assert_eq!(answers, [ok(true), ok(false), ok(true)]);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_config_or_split_is_not_found() {
    let f = Fixture::new().await;
    let mut answers = Vec::new();
    for query in [
        "/splits?dataset=team/private&config=missing",
        "/is-valid?dataset=team/private&config=missing",
        "/is-valid?dataset=team/private&config=native&split=missing",
    ] {
        let (status, code, _) = f.get(query).await;
        answers.push((status, code));
    }
    let missing = (StatusCode::NOT_FOUND, Some("ResponseNotFound".to_owned()));
    assert_eq!(answers, [missing.clone(), missing.clone(), missing]);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn scoped_metadata_skips_receipts_for_other_configurations_and_splits() {
    let f = Fixture::new().await;
    for endpoint in ["splits", "is-valid", "size", "info"] {
        f.counter.reset();
        let (status, _, body) = f
            .get(&format!("/{endpoint}?dataset={DATASET}&config=native"))
            .await;
        assert_eq!(status, StatusCode::OK, "{endpoint}: {body}");
        assert!(
            !f.counter
                .requests()
                .iter()
                .any(|read| read.location.ends_with("ready.json")),
            "{endpoint}"
        );
    }
    f.counter.reset();
    let (status, _, _) = f
        .get(&format!(
            "/is-valid?dataset={DATASET}&config=waiting&split=test"
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        f.counter
            .requests()
            .iter()
            .filter(|read| read.location.ends_with("ready.json"))
            .count(),
        1
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn split_metadata_reads_no_data_file_or_derived_artifact() {
    let f = Fixture::new().await;
    f.counter.reset();
    for path in ["/splits", "/is-valid"] {
        let (status, _, _) = f.get(&format!("{path}?dataset={DATASET}")).await;
        assert_eq!(status, StatusCode::OK);
    }
    // Never-queued splits look for a legacy `ready.json` receipt; that is a
    // state read, not data.
    let data: Vec<_> = f
        .counter
        .requests()
        .into_iter()
        .filter(|request| {
            request.location.contains("lfs/")
                || (request.location.contains("dataset-index-v2/")
                    && !request.location.ends_with("ready.json"))
        })
        .map(|request| (request.location, request.kind))
        .collect::<Vec<(String, ObjectReadKind)>>();
    assert_eq!(data, []);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_splits_answer_is_not_cached_after_preparation() {
    let f = Fixture::new().await;
    let path = format!("/splits?dataset={DATASET}&config=waiting");
    let before = f.get(&path).await.2["pending"].clone();
    f.prepare(&[("waiting", "train"), ("waiting", "test")])
        .await;
    let after = f.get(&path).await.2["pending"].clone();
    assert_eq!(
        (before, after),
        (
            json!([{"dataset": DATASET, "config": "waiting"}]),
            json!([])
        )
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn inventory_preview_and_last_page_use_logical_fields_and_exact_ids() {
    let f = Fixture::empty().await;
    let repo =
        f.h.server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
    let last = 9_007_199_254_740_993_i64;
    let history = git::history_with_entries(&[
        ("crab-datasets.json",0o100644,br#"{"version":2,"configurations":[{"name":"default","splits":[{"name":"train","format":"parquet","schema":"schema.json","inventory":"inventory.json"}]}]}"#),
        ("schema.json",0o100644,br#"{"version":1,"fields":[{"id":1,"name":"key","type":"int64","nullable":true,"source":["id"]},{"id":2,"name":"optional","type":"utf8","nullable":true,"source":["missing"]},{"id":3,"name":"title","type":"utf8","nullable":true,"source":["text"]}]}"#),
        ("inventory.json",0o100644,br#"{"version":1,"pages":["page.json"]}"#),
        ("page.json",0o100644,br#"{"version":1,"shards":[{"path":"first.parquet"},{"path":"last.parquet"}]}"#),
        ("first.parquet",0o100644,&parquet(&[1,2])),
        ("last.parquet",0o100644,&parquet(&[last])),
    ]);
    let rev = history.oids[0].clone();
    publish_history(
        &repo.layout,
        "refs/heads/main",
        history,
        PointerCatalog::new(),
    )
    .await;
    f.prepare(&[("default", "train")]).await;
    let query = format!("dataset={DATASET}&config=default&split=train&revision={rev}");
    let (status, _, listing) = f
        .get(&format!("/parquet?dataset={DATASET}&revision={rev}"))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listing["parquet_files"], json!([]));
    assert_eq!(listing["failed"].as_array().unwrap().len(), 1);
    let (_, _, valid) = f.get(&format!("/is-valid?{query}")).await;
    assert_eq!(
        valid,
        json!({"viewer":true,"preview":true,"search":true,"filter":true,"statistics":true})
    );
    for (operation, matches) in [
        ("search?query=ROW&offset=2", 3),
        (
            "filter?where=key%20%3E%201%20AND%20optional%20IS%20NULL&orderby=key%20DESC",
            2,
        ),
        ("filter?where=key%20%3D%209007199254740993", 1),
    ] {
        let (status, _, body) = f.get(&format!("/{operation}&{query}&length=1")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        conforms(&document(), "PaginatedResponse", &body).unwrap();
        assert_eq!(body["num_rows_total"], matches);
        assert_eq!(body["rows"][0]["row_idx"], 2);
        assert_eq!(body["rows"][0]["row"]["key"], last);
    }
    let (status, _, _) = f.get(&format!("/filter?{query}&where=id%20%3D%201")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    for path in [
        format!("/first-rows?{query}"),
        format!("/rows?{query}&offset=2&length=1"),
    ] {
        let (status, _, body) = f.get(&path).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let rows = body["rows"].as_array().unwrap();
        assert_eq!(rows.len(), if path.starts_with("/rows") { 1 } else { 3 });
        assert_eq!(body["features"][0]["name"], "key");
        let item = rows.last().unwrap();
        assert_eq!(item["row_idx"], 2);
        assert_eq!(
            item["row"],
            json!({"key":last,"optional":null,"title":format!("row {last}")})
        );
    }
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn identity_inventory_lists_pinned_downloads_without_reading_shard_bodies() {
    let f = Fixture::empty().await;
    let repo =
        f.h.server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
    let first = parquet(&[1, 2]);
    let last = parquet(&[3]);
    let history = git::history_with_entries(&[
        ("crab-datasets.json",0o100644,br#"{"version":2,"configurations":[{"name":"default","splits":[{"name":"train","format":"parquet","schema":"schema.json","inventory":"inventory.json"}]}]}"#),
        ("schema.json",0o100644,br#"{"version":1,"fields":[{"id":1,"name":"id","type":"int64","nullable":false,"source":["id"]},{"id":2,"name":"text","type":"utf8","nullable":false,"source":["text"]}]}"#),
        ("inventory.json",0o100644,br#"{"version":1,"pages":["page.json"]}"#),
        ("page.json",0o100644,br#"{"version":1,"shards":[{"path":"first.parquet"},{"path":"last.parquet"}]}"#),
        ("first.parquet",0o100644,&first),
        ("last.parquet",0o100644,&last),
    ]);
    let rev = history.oids[0].clone();
    publish_history(
        &repo.layout,
        "refs/heads/main",
        history,
        PointerCatalog::new(),
    )
    .await;
    f.prepare(&[("default", "train")]).await;
    f.counter.reset();
    let (status, _, listing) = f
        .get(&format!("/parquet?dataset={DATASET}&revision={rev}"))
        .await;
    assert_eq!(status, StatusCode::OK, "{listing}");
    let files = listing["parquet_files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "{listing}");
    assert!(
        f.counter
            .requests()
            .iter()
            .filter(|r| r.location.contains("dataset-shards-v1/"))
            .count()
            <= 2
    );
    assert_eq!(f.counter.put_requests(), 0);
    for (file, expected) in files.iter().zip([first, last]) {
        let url = file["url"].as_str().unwrap();
        assert_eq!(file["size"], expected.len());
        let response =
            f.h.http
                .get(url)
                .bearer_auth(&f.token)
                .send()
                .await
                .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["x-repo-commit"].to_str().unwrap(), rev);
        let tag = super::convert::etag(&expected);
        assert_eq!(response.headers()["etag"].to_str().unwrap(), tag);
        assert_eq!(response.bytes().await.unwrap().as_ref(), expected);
    }
    f.h.close().await;
}
