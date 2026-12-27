//! `/croissant` through a real Hub listener, over the conversion fixture.

use axum::http::StatusCode;
use crab_storage::test_support::ObjectReadKind;
use reqwest::Method;
use serde_json::{Value, json};

use super::convert::Fixture;

async fn croissant(f: &Fixture) -> (StatusCode, Value) {
    let response = f
        .hub()
        .request(Method::GET, "/croissant?dataset=team/private")
        .send()
        .await
        .unwrap();
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}

#[tokio::test(flavor = "multi_thread")]
async fn croissant_record_sets_follow_prepared_splits_and_conversion_features() {
    let f = Fixture::new().await;
    f.prepare().await;
    let (status, body) = croissant(&f).await;
    let record_sets: Vec<&str> = body["recordSet"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record_set| record_set["@id"].as_str().unwrap())
        .collect();
    let fields: Vec<(&str, &str)> = body["recordSet"][1]["field"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| {
            (
                field["@id"].as_str().unwrap(),
                field["dataType"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        (
            status,
            &body["@type"],
            record_sets,
            &body["recordSet"][0]["data"],
            fields,
            &body["distribution"][1]["includes"],
        ),
        (
            StatusCode::OK,
            &json!("sc:Dataset"),
            vec!["default_splits", "default"],
            // The pending Split joins once it is prepared.
            &json!([
                {"default_splits/split_name": "train"},
                {"default_splits/split_name": "native"},
            ]),
            vec![("default/split", "sc:Text"), ("default/id", "cr:Int64")],
            &json!("default/*/*.parquet"),
        )
    );
    f.h.close().await;
}

/// The Request_Budget row for `/croissant` is the `/info` row: footer ranges
/// of converted Splits only, no full LFS Data_File read and no `PUT`.
#[tokio::test(flavor = "multi_thread")]
async fn croissant_reads_only_conversion_footers() {
    let f = Fixture::new().await;
    f.prepare().await;
    // Settle the Split the first request queues, so the counted request
    // measures reads alone.
    croissant(&f).await;
    let repo =
        f.h.server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
    while crate::api::datasets::prepare_due(&f.h.server, &repo)
        .await
        .unwrap()
    {}
    f.counted.reset();
    let (status, _) = croissant(&f).await;
    // Footers are range reads, and the conversion may already hold them.
    let bodies: Vec<_> = f
        .counted
        .requests()
        .into_iter()
        .filter(|request| {
            (request.location.ends_with("converted.parquet") || request.location.contains("lfs"))
                && request.kind == ObjectReadKind::Full
        })
        .map(|request| request.location)
        .collect();
    assert_eq!(
        (status, bodies, f.counted.put_requests()),
        (StatusCode::OK, Vec::<String>::new(), 0),
        "{:?}",
        f.counted.counts()
    );
    f.h.close().await;
}
