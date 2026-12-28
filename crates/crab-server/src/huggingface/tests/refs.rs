//! `list_repo_refs` through a real listener.
use std::sync::Arc;

use axum::http::StatusCode;
use crab_metadata::capsule_protocol::PointerCatalog;
use crab_storage::Store;
use reqwest::Method;
use serde_json::{Value, json};

use super::{Client, Listener, alice, serve};
use crate::{
    auth::Principal,
    tests::{git, http::Harness, xet::publish_history},
};

const SPLITS: &[u8] = br#"{"version":1,"configurations":[{"name":"default","splits":[
    {"name":"pending","files":["pending.csv"]},
    {"name":"train","files":["train.jsonl"]}
]}]}"#;

struct Fixture {
    h: Harness,
    listener: Listener,
    token: String,
    head: String,
}

impl Fixture {
    /// Publishes `entries` to the default branch of `team/private`, which alice reads.
    async fn new(entries: &[(&str, u32, &[u8])]) -> Self {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
            .with_target_identity([7; 32]);
        let h = Harness::with_ci_key_store("huggingface", store).await;
        let token = alice(&h).await;
        let listener = serve(&h).await;
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let history = git::history_with_entries(entries);
        let head = publish_history(
            &repo.layout,
            "refs/heads/main",
            history,
            PointerCatalog::new(),
        )
        .await;
        Self {
            h,
            listener,
            token,
            head,
        }
    }

    async fn dataset() -> Self {
        Self::new(&[
            ("crab-datasets.json", 0o100644, SPLITS),
            ("pending.csv", 0o100644, b"id\n1\n"),
            ("train.jsonl", 0o100644, b"{\"id\":1}\n{\"id\":2}\n"),
        ])
        .await
    }

    /// Prepares only the train split.
    async fn prepare(&self) {
        let server = &self.h.server;
        let snapshot =
            crate::api::datasets::hub::open(server, &Principal::local(), "team", "private", None)
                .await
                .unwrap();
        snapshot.queue(server, "default", "train").await.unwrap();
        let repo = server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        while crate::api::datasets::prepare_due(server, &repo)
            .await
            .unwrap()
        {}
    }

    async fn converts(&self, kind: &str) -> (StatusCode, Value) {
        let hub = Client {
            h: &self.h,
            endpoint: &self.listener.endpoint,
            token: &self.token,
        };
        let path = format!("/api/{kind}/team/private/refs?include_prs=1");
        let (status, refs) = hub.json(Method::GET, &path, Value::Null).await;
        (status, refs["converts"].clone())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dataset_refs_list_the_parquet_conversion_at_the_head_once_a_split_is_prepared() {
    let f = Fixture::dataset().await;
    let before = f.converts("datasets").await;
    f.prepare().await;
    let after = f.converts("datasets").await;
    let parquet = json!([{
        "name": "parquet",
        "ref": "refs/convert/parquet",
        "targetCommit": f.head,
    }]);
    assert_eq!(
        (before, after),
        ((StatusCode::OK, json!([])), (StatusCode::OK, parquet))
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn model_refs_list_no_conversion_of_a_prepared_dataset() {
    let f = Fixture::dataset().await;
    f.prepare().await;
    assert_eq!(f.converts("models").await, (StatusCode::OK, json!([])));
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dataset_refs_without_a_resolvable_layout_list_no_conversion() {
    let readme = b"---\nconfigs:\n---\n";
    let f = Fixture::new(&[("README.md", 0o100644, readme)]).await;
    assert_eq!(f.converts("datasets").await, (StatusCode::OK, json!([])));
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ordinary_readme_preserves_dataset_refs_without_conversions() {
    let f = Fixture::new(&[("README.md", 0o100644, b"# Notes")]).await;
    assert_eq!(f.converts("datasets").await, (StatusCode::OK, json!([])));
    f.h.close().await;
}
