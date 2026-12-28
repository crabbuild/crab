//! `/rows` and `/first-rows` through a real Hub listener.

use std::sync::Arc;

use axum::http::StatusCode;
use crab_metadata::capsule_protocol::PointerCatalog;
use crab_storage::{Store, test_support::CountingObjectStore};
use reqwest::Method;
use serde_json::Value;

use super::{Client, Listener, alice, serve};
use crate::{
    huggingface::viewer::{conforms, document},
    tests::{git, http::Harness, xet::publish_history},
};

const SPLITS: &[u8] = br#"{"version":1,"configurations":[
    {"name":"default","splits":[{"name":"train","files":["train.jsonl"]}]}
]}"#;

const TRAIN: &[u8] = b"{\"id\":1,\"text\":\"a\"}\n\
{\"id\":2,\"text\":\"b\"}\n\
{\"id\":3,\"text\":\"c\"}\n\
{\"id\":4,\"text\":\"d\"}\n\
{\"id\":5,\"text\":\"e\"}\n";

struct Fixture {
    h: Harness,
    listener: Listener,
    token: String,
    store: Arc<CountingObjectStore>,
}

struct Reply {
    status: StatusCode,
    code: Option<String>,
    text: String,
    body: Value,
}

impl Fixture {
    /// Publishes `team/private`, which alice reads, with one prepared
    /// five-row JSON Lines split.
    async fn prepared() -> Self {
        Self::with_rows(TRAIN).await
    }

    async fn with_rows(train: &[u8]) -> Self {
        let store = Arc::new(CountingObjectStore::new(Arc::new(
            object_store::memory::InMemory::new(),
        )));
        let counted = Store::new(store.clone()).with_target_identity([7; 32]);
        let h = Harness::with_ci_key_store("huggingface-viewer-rows", counted).await;
        let token = alice(&h).await;
        let listener = serve(&h).await;
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let history = git::history_with_entries(&[
            ("crab-datasets.json", 0o100644, SPLITS),
            ("train.jsonl", 0o100644, train),
        ]);
        publish_history(
            &repo.layout,
            "refs/heads/main",
            history,
            PointerCatalog::new(),
        )
        .await;
        let f = Self {
            h,
            listener,
            token,
            store,
        };
        f.get(&rows_path("")).await;
        while crate::api::datasets::prepare_due(&f.h.server, &repo)
            .await
            .unwrap()
        {}
        f
    }

    async fn get(&self, path: &str) -> Reply {
        let client = Client {
            h: &self.h,
            endpoint: &self.listener.endpoint,
            token: &self.token,
        };
        let response = client.request(Method::GET, path).send().await.unwrap();
        let status = response.status();
        let code = response
            .headers()
            .get("x-error-code")
            .map(|value| value.to_str().unwrap().to_owned());
        let text = response.text().await.unwrap();
        let body = serde_json::from_str(&text).unwrap_or(Value::Null);
        Reply {
            status,
            code,
            text,
            body,
        }
    }
}

fn rows_path(query: &str) -> String {
    format!("/rows?dataset=team/private&config=default&split=train{query}")
}

/// `(row_idx, id)` of every row in a body.
fn ids(body: &Value) -> Vec<(u64, i64)> {
    body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["row_idx"].as_u64().unwrap(),
                item["row"]["id"].as_i64().unwrap(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn filter_rejects_json_logical_fields_even_for_null_tests_and_sorting() {
    let f = Fixture::with_rows(
        br#"{"id":1,"payload":{"x":1}}
{"id":2,"payload":null}
"#,
    )
    .await;
    for clause in [
        "where=payload%20IS%20NULL",
        "orderby=payload",
        "where=payload%20LIKE%20%27x%27",
    ] {
        let response = f
            .get(&format!(
                "/filter?dataset=team/private&config=default&split=train&{clause}"
            ))
            .await;
        assert_eq!(
            response.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{clause}"
        );
    }
    let response = f.get(&rows_path("")).await;
    assert_eq!(response.body["rows"][0]["row"]["payload"]["x"], 1);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_pages_tile_the_split_in_row_order() {
    let f = Fixture::prepared().await;
    let mut tiled = Vec::new();
    for offset in [0, 2, 4] {
        let reply = f
            .get(&rows_path(&format!("&offset={offset}&length=2")))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
        conforms(&document(), "PaginatedResponse", &reply.body).unwrap();
        assert_eq!(reply.body["num_rows_total"], 5);
        tiled.extend(ids(&reply.body));
    }
    assert_eq!(tiled, vec![(0, 1), (1, 2), (2, 3), (3, 4), (4, 5)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_rejects_invalid_windows_without_object_store_requests() {
    let f = Fixture::prepared().await;
    let before = f.store.request_count();
    let mut statuses = Vec::new();
    for query in [
        "&offset=-1",
        "&offset=x",
        "&length=0",
        "&length=101",
        "&length=1.5",
    ] {
        let reply = f.get(&rows_path(query)).await;
        statuses.push((reply.status, reply.code));
    }
    assert_eq!(
        (statuses, f.store.request_count()),
        (
            vec![
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Some("MissingRequiredParameter".to_owned())
                );
                5
            ],
            before
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn first_rows_of_a_small_split_returns_every_row_untruncated() {
    let f = Fixture::prepared().await;
    let reply = f
        .get("/first-rows?dataset=team/private&config=default&split=train")
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    conforms(&document(), "FirstRowsResponse", &reply.body).unwrap();
    assert_eq!(
        (
            ids(&reply.body),
            &reply.body["truncated"],
            &reply.body["dataset"],
            &reply.body["split"]
        ),
        (
            vec![(0, 1), (1, 2), (2, 3), (3, 4), (4, 5)],
            &Value::Bool(false),
            &Value::from("team/private"),
            &Value::from("train")
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn wide_rows_truncate_only_the_preview() {
    let line = format!("{{\"text\":\"{}\"}}\n", "x".repeat(50 * 1024));
    let f = Fixture::with_rows(line.repeat(100).as_bytes()).await;
    let preview = f
        .get("/first-rows?dataset=team/private&config=default&split=train")
        .await;
    let page = f.get(&rows_path("&length=100")).await;
    assert_eq!(preview.status, StatusCode::OK);
    assert_eq!(preview.body["truncated"], true);
    assert!((10..100).contains(&preview.body["rows"].as_array().unwrap().len()));
    assert!(preview.text.len() <= 1_000_000);
    assert_eq!(page.status, StatusCode::UNPROCESSABLE_ENTITY);
    f.h.close().await;
}
