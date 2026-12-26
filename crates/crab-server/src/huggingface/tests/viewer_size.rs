//! `/info` and `/size` through a real Hub listener, over the conversion fixture.

use axum::http::StatusCode;
use crab_storage::test_support::ObjectReadKind;
use reqwest::Method;
use serde_json::{Value, json};

use super::convert::Fixture;
use crate::huggingface::viewer::{conforms, document};

struct Reply {
    status: StatusCode,
    code: Option<String>,
    text: String,
    body: Value,
}

async fn viewer(f: &Fixture, endpoint: &str, query: &str) -> Reply {
    let path = format!("/{endpoint}?dataset=team/private{query}");
    let response = f.hub().request(Method::GET, &path).send().await.unwrap();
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
async fn prepare_queued(f: &Fixture) {
    let repo =
        f.h.server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
    while crate::api::datasets::prepare_due(&f.h.server, &repo)
        .await
        .unwrap()
    {}
}

fn pending(kind: &str) -> Value {
    json!([{"dataset": "team/private", "config": "default", "split": "pending", "kind": kind}])
}

/// `(rows, parquet bytes, memory bytes)` of one `/size` entry.
fn totals(entry: &Value) -> (u64, u64, u64) {
    let number = |name: &str| entry[name].as_u64().unwrap();
    (
        number("num_rows"),
        number("num_bytes_parquet_files"),
        number("num_bytes_memory"),
    )
}

fn sum<'a>(entries: impl IntoIterator<Item = &'a Value>) -> (u64, u64, u64) {
    entries
        .into_iter()
        .map(totals)
        .fold((0, 0, 0), |sum, entry| {
            (sum.0 + entry.0, sum.1 + entry.1, sum.2 + entry.2)
        })
}

#[tokio::test(flavor = "multi_thread")]
async fn size_counts_prepared_split_rows_from_footers_and_lists_the_unprepared_one_as_pending() {
    let f = Fixture::new().await;
    f.prepare().await;
    let reply = viewer(&f, "size", "").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    conforms(&document(), "DatasetSizeResponse", &reply.body).unwrap();
    let size = &reply.body["size"];
    let splits: Vec<(&str, u64, u64, u64)> = size["splits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|split| {
            (
                split["split"].as_str().unwrap(),
                split["num_rows"].as_u64().unwrap(),
                split["num_bytes_parquet_files"].as_u64().unwrap(),
                split["num_columns"].as_u64().unwrap(),
            )
        })
        .collect();
    let native = (f.ordinary.len() + f.stored.len()) as u64;
    assert_eq!(
        (
            &splits[1..],
            splits[0].1,
            &reply.body["pending"],
            reply.body["partial"].as_bool()
        ),
        (
            &[("native", 5, native, 1)][..],
            2,
            &pending("config-size"),
            Some(true)
        )
    );
}

/// Feature: huggingface-datasets-compatibility, Property 15 (example): sizes
/// aggregate consistently.
#[tokio::test(flavor = "multi_thread")]
async fn size_dataset_totals_equal_config_totals_equal_split_sums() {
    let f = Fixture::new().await;
    f.prepare().await;
    let body = viewer(&f, "size", "").await.body;
    let size = &body["size"];
    let configs = size["configs"].as_array().unwrap();
    let splits = size["splits"].as_array().unwrap();
    assert_eq!(
        (totals(&size["dataset"]), sum(configs), totals(&configs[0])),
        (sum(splits), sum(splits), sum(splits))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn size_for_a_config_answers_the_config_shape_and_unknown_configs_are_not_found() {
    let f = Fixture::new().await;
    f.prepare().await;
    let reply = viewer(&f, "size", "&config=default").await;
    conforms(&document(), "ConfigSizeResponse", &reply.body).unwrap();
    let missing = viewer(&f, "size", "&config=other").await;
    assert_eq!(
        (
            totals(&reply.body["size"]["config"]).0,
            reply.body["partial"].as_bool(),
            missing.status,
            missing.code.as_deref()
        ),
        (
            7,
            Some(true),
            StatusCode::NOT_FOUND,
            Some("ResponseNotFound")
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn info_reports_features_splits_and_sizes_per_configuration() {
    let f = Fixture::new().await;
    f.prepare().await;
    let reply = viewer(&f, "info", "").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    conforms(&document(), "InfoResponse", &reply.body).unwrap();
    let info = &reply.body["dataset_info"]["default"];
    let split = |name: &str| info["splits"][name]["num_examples"].as_u64();
    // Splits keep layout order in the body text.
    let order = reply.text.find(r#""train":{"#) < reply.text.find(r#""native":{"#);
    assert_eq!(
        (
            &info["features"],
            info["config_name"].as_str(),
            split("train"),
            split("native"),
            order,
            &reply.body["pending"],
            reply.body["partial"].as_bool(),
        ),
        (
            &json!({"id": {"dtype": "int64", "_type": "Value"}}),
            Some("default"),
            Some(2),
            Some(5),
            true,
            &pending("config-info"),
            Some(true),
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn info_for_a_config_answers_its_dataset_info_directly() {
    let f = Fixture::new().await;
    f.prepare().await;
    let reply = viewer(&f, "info", "&config=default").await;
    conforms(&document(), "InfoResponse", &reply.body).unwrap();
    assert_eq!(
        reply.body["dataset_info"]["config_name"].as_str(),
        Some("default")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn size_queues_the_pending_split_and_settles_once_it_is_prepared() {
    let f = Fixture::new().await;
    f.prepare().await;
    assert_eq!(viewer(&f, "size", "").await.body["partial"], true);
    prepare_queued(&f).await;
    let settled = viewer(&f, "size", "").await.body;
    assert_eq!(
        (
            &settled["partial"],
            &settled["pending"],
            totals(&settled["size"]["dataset"]).0
        ),
        (&json!(false), &json!([]), 8)
    );
}

/// The Request_Budget row for `/size`: one footer range per converted Split,
/// no full LFS Data_File read, no `PUT`, and a repeated settled request reads
/// no footer or Data_File again.
#[tokio::test(flavor = "multi_thread")]
async fn size_reads_only_footers_and_a_repeated_settled_request_reads_nothing() {
    let f = Fixture::new().await;
    f.prepare().await;
    viewer(&f, "size", "").await;
    prepare_queued(&f).await;
    f.counted.reset();
    viewer(&f, "size", "").await;
    let requests = f.counted.requests();
    let derived: Vec<_> = requests
        .iter()
        .filter(|request| request.location.ends_with("converted.parquet"))
        .map(|request| request.kind)
        .collect();
    let lfs_full = requests
        .iter()
        .filter(|request| request.location.contains("lfs") && request.kind == ObjectReadKind::Full)
        .count();
    let first = (
        derived,
        lfs_full,
        f.counted.put_requests(),
        f.counted.counts(),
    );
    f.counted.reset();
    let repeated = viewer(&f, "size", "").await;
    // `open` still revalidates the revision before the cache lookup, so only
    // footer and Data_File reads must disappear on a hit.
    let reread = f
        .counted
        .requests()
        .iter()
        .filter(|request| {
            request.location.ends_with("converted.parquet") || request.location.contains("lfs")
        })
        .count();
    assert_eq!(
        (first.0, first.1, first.2, reread, repeated.status),
        (
            vec![ObjectReadKind::Range, ObjectReadKind::Range],
            0,
            0,
            0,
            StatusCode::OK
        ),
        "{:?}",
        first.3
    );
}
