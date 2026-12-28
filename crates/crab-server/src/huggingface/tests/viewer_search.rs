//! `/search` and `/filter` through a real Hub listener.
use std::sync::Arc;

use axum::http::StatusCode;
use crab_metadata::capsule_protocol::PointerCatalog;
use crab_storage::{Store, test_support::CountingObjectStore};
use reqwest::Method;
use serde_json::{Value, json};

use super::{Client, Listener, alice, serve};
use crate::{
    huggingface::viewer::{conforms, document},
    tests::{git, http::Harness, xet::publish_history},
};

const SPLITS: &[u8] = br#"{"version":1,"configurations":[
    {"name":"default","splits":[{"name":"train","files":["train.jsonl"]}]}
]}"#;

const TRAIN: &[u8] = b"{\"id\":1,\"text\":\"red apple\"}\n\
{\"id\":2,\"text\":\"green pear\"}\n\
{\"id\":3,\"text\":\"red cherry\"}\n";

struct Fixture {
    h: Harness,
    listener: Listener,
    token: String,
}

struct Reply {
    status: StatusCode,
    code: Option<String>,
    text: String,
    body: Value,
}

impl Fixture {
    /// Publishes `team/private`, which alice reads, with one JSON Lines split.
    async fn new() -> Self {
        let counted = Arc::new(CountingObjectStore::new(Arc::new(
            object_store::memory::InMemory::new(),
        )));
        let store = Store::new(counted).with_target_identity([7; 32]);
        let h = Harness::with_ci_key_store("huggingface-viewer-search", store).await;
        let token = alice(&h).await;
        let listener = serve(&h).await;
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let history = git::history_with_entries(&[
            ("crab-datasets.json", 0o100644, SPLITS),
            ("train.jsonl", 0o100644, TRAIN),
        ]);
        publish_history(
            &repo.layout,
            "refs/heads/main",
            history,
            PointerCatalog::new(),
        )
        .await;
        Self { h, listener, token }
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

    /// Prepares what Viewer requests queued.
    async fn prepare_queued(&self) {
        let repo = self
            .h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        while crate::api::datasets::prepare_due(&self.h.server, &repo)
            .await
            .unwrap()
        {}
    }

    /// Queues the split with one request and prepares it.
    async fn prepared() -> Self {
        let f = Self::new().await;
        f.get(&search_path("&query=red")).await;
        f.prepare_queued().await;
        f
    }
}

fn search_path(query: &str) -> String {
    format!("/search?dataset=team/private&config=default&split=train{query}")
}

fn filter_path(query: &str) -> String {
    format!("/filter?dataset=team/private&config=default&split=train{query}")
}

/// `(row_idx, id)` of every row in a paginated body.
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
async fn search_of_an_unprepared_split_is_not_ready_until_the_queued_preparation_runs() {
    let f = Fixture::new().await;
    let first = f.get(&search_path("&query=red")).await;
    f.prepare_queued().await;
    let settled = f.get(&search_path("&query=red")).await;
    assert_eq!(
        (first.status, first.code.as_deref(), settled.status),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some("ResponseNotReadyError"),
            StatusCode::OK
        ),
        "{}",
        settled.text
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn search_returns_matching_rows_in_the_paginated_shape() {
    let f = Fixture::prepared().await;
    let reply = f.get(&search_path("&query=red")).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    conforms(&document(), "PaginatedResponse", &reply.body).unwrap();
    assert_eq!(
        (ids(&reply.body), reply.body["num_rows_total"].as_u64()),
        (vec![(0, 1), (2, 3)], Some(2))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn filter_returns_rows_that_satisfy_where_in_orderby_order() {
    let f = Fixture::prepared().await;
    let reply = f
        .get(&filter_path("&where=id%20%3E%201&orderby=id%20DESC"))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    conforms(&document(), "PaginatedResponse", &reply.body).unwrap();
    assert_eq!(
        (ids(&reply.body), reply.body["num_rows_total"].as_u64()),
        (vec![(2, 3), (1, 2)], Some(2))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn filter_rejects_predicates_outside_the_allowlist() {
    let f = Fixture::prepared().await;
    let function = f.get(&filter_path("&where=length(text)%20%3E%201")).await;
    let unknown = f.get(&filter_path("&where=missing%20%3D%201")).await;
    assert_eq!(
        (
            function.status,
            function.code.as_deref(),
            unknown.status,
            unknown.code.as_deref()
        ),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("MissingRequiredParameter"),
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("MissingRequiredParameter")
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn search_rejects_invalid_windows_and_requires_a_query() {
    let f = Fixture::new().await;
    let replies = [
        f.get(&search_path("&query=red&length=101")).await,
        f.get(&search_path("&query=red&offset=-1")).await,
        f.get(&search_path("&query=red&length=ten")).await,
        f.get(&search_path("")).await,
    ];
    let statuses: Vec<_> = replies
        .iter()
        .map(|reply| (reply.status, reply.code.as_deref()))
        .collect();
    assert_eq!(
        statuses,
        vec![
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Some("MissingRequiredParameter")
            );
            4
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn search_and_filter_of_unknown_splits_are_not_found() {
    let f = Fixture::new().await;
    let search = f
        .get("/search?dataset=team/private&config=default&split=other&query=red")
        .await;
    let filter = f
        .get("/filter?dataset=team/private&config=other&split=train")
        .await;
    assert_eq!(
        (
            search.status,
            filter.status,
            json!(search.code),
            json!(filter.code)
        ),
        (
            StatusCode::NOT_FOUND,
            StatusCode::NOT_FOUND,
            json!("ResponseNotFound"),
            json!("ResponseNotFound")
        )
    );
}
