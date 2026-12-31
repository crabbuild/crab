//! `/statistics` through a real Hub listener, over the conversion fixture.
use axum::http::StatusCode;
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

async fn statistics(f: &Fixture, query: &str) -> Reply {
    let path = format!("/statistics?dataset=team/private&config=default{query}");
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

/// `(column_name, column_type, nan_count, min, max, histogram total)` of
/// every column in a `/statistics` body.
fn summary(body: &Value) -> Vec<(String, String, Value, Value, Value, u64)> {
    body["statistics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|column| {
            let stats = &column["column_statistics"];
            let total = stats["histogram"]["hist"]
                .as_array()
                .map_or(0, |hist| hist.iter().map(|n| n.as_u64().unwrap()).sum());
            (
                column["column_name"].as_str().unwrap().to_owned(),
                column["column_type"].as_str().unwrap().to_owned(),
                stats["nan_count"].clone(),
                stats["min"].clone(),
                stats["max"].clone(),
                total,
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn statistics_of_a_converted_split_summarize_every_row_of_its_profile() {
    let f = Fixture::new().await;
    f.prepare().await;
    let reply = statistics(&f, "&split=train").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    conforms(&document(), "StatisticsResponse", &reply.body).unwrap();
    assert_eq!(
        (
            reply.body["num_examples"].as_u64(),
            &reply.body["partial"],
            summary(&reply.body)
        ),
        (
            Some(2),
            &json!(false),
            vec![(
                "id".to_owned(),
                "int".to_owned(),
                json!(0),
                json!(1),
                json!(2),
                2
            )]
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn statistics_of_a_parquet_native_split_report_its_exact_integer_extrema() {
    let f = Fixture::new().await;
    f.prepare().await;
    let reply = statistics(&f, "&split=native").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    conforms(&document(), "StatisticsResponse", &reply.body).unwrap();
    let columns = summary(&reply.body);
    assert_eq!(
        (
            reply.body["num_examples"].as_u64(),
            columns
                .iter()
                .map(|column| (&column.0[..], &column.1[..], &column.3, &column.4))
                .collect::<Vec<_>>()
        ),
        (Some(5), vec![("id", "int", &json!(1), &json!(5))])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn statistics_of_an_unprepared_split_are_not_ready_until_the_queued_preparation_runs() {
    let f = Fixture::new().await;
    f.prepare().await;
    let first = statistics(&f, "&split=pending").await;
    prepare_queued(&f).await;
    let settled = statistics(&f, "&split=pending").await;
    assert_eq!(
        (
            first.status,
            first.code.as_deref(),
            settled.status,
            settled.body["num_examples"].as_u64(),
            &settled.body["partial"]
        ),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some("ResponseNotReadyError"),
            StatusCode::OK,
            Some(1),
            &json!(false)
        ),
        "{}",
        settled.text
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn statistics_require_a_split_and_unknown_splits_are_not_found() {
    let f = Fixture::new().await;
    let missing = statistics(&f, "").await;
    let unknown = statistics(&f, "&split=other").await;
    assert_eq!(
        (
            missing.status,
            missing.code.as_deref(),
            unknown.status,
            unknown.code.as_deref()
        ),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("MissingRequiredParameter"),
            StatusCode::NOT_FOUND,
            Some("ResponseNotFound")
        )
    );
}
