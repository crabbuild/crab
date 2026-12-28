//! `/parquet` through a real Hub listener, over the conversion fixture.
use axum::http::StatusCode;
use reqwest::Method;
use serde_json::{Value, json};

use super::convert::{Fixture, REVISION, etag};
use crate::huggingface::viewer::{conforms, document};

struct Reply {
    status: StatusCode,
    code: Option<String>,
    commit: Option<String>,
    body: Value,
}

impl Fixture {
    async fn viewer(&self, query: &str) -> Reply {
        let path = format!("/parquet?dataset=team/private{query}");
        let response = self.hub().request(Method::GET, &path).send().await.unwrap();
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .map(|value| value.to_str().unwrap().to_owned())
        };
        let (status, code, commit) = (
            response.status(),
            header("x-error-code"),
            header("x-crab-commit"),
        );
        Reply {
            status,
            code,
            commit,
            body: response.json().await.unwrap_or(Value::Null),
        }
    }

    async fn fetch(&self, url: &str) -> (Option<String>, Option<String>, Vec<u8>) {
        let response = self
            .h
            .http
            .get(url)
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap();
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .map(|value| value.to_str().unwrap().to_owned())
        };
        let (commit, tag) = (header("x-repo-commit"), header("etag"));
        (commit, tag, response.bytes().await.unwrap().to_vec())
    }
}

/// `(split, filename, url)` of every listed file.
fn listed(body: &Value) -> Vec<(String, String, String)> {
    body["parquet_files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            let text = |name: &str| file[name].as_str().unwrap().to_owned();
            (text("split"), text("filename"), text("url"))
        })
        .collect()
}

fn files(entries: &[(&str, &str, String)]) -> Vec<(String, String, String)> {
    entries
        .iter()
        .map(|(split, filename, url)| ((*split).to_owned(), (*filename).to_owned(), url.clone()))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn viewer_parquet_matches_the_recorded_reference_viewer_shape() {
    let f = Fixture::new().await;
    f.prepare().await;
    let reply = f.viewer("").await;
    assert_eq!(
        (
            reply.status,
            conforms(&document(), "ParquetResponse", &reply.body)
        ),
        (StatusCode::OK, Ok(()))
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn viewer_parquet_urls_download_the_listed_bytes_through_the_conversion_revision() {
    let f = Fixture::new().await;
    f.prepare().await;
    let reply = f.viewer("").await;
    let mut downloaded = Vec::new();
    for file in reply.body["parquet_files"].as_array().unwrap() {
        let (_, tag, bytes) = f.fetch(file["url"].as_str().unwrap()).await;
        downloaded.push((
            file["dataset"].as_str().unwrap().to_owned(),
            file["size"].as_u64() == Some(bytes.len() as u64),
            tag == Some(etag(&bytes)),
            bytes,
        ));
    }
    // Files follow layout order: the converted Split, then the native one.
    let derived = downloaded.first().map(|(.., bytes)| bytes.clone()).unwrap();
    let expected: Vec<_> = [derived.clone(), f.ordinary.clone(), f.stored.clone()]
        .into_iter()
        .map(|bytes| ("team/private".to_owned(), true, true, bytes))
        .collect();
    assert_eq!(
        (listed(&reply.body), downloaded, &derived[..4],),
        (
            files(&[
                (
                    "train",
                    "0000.parquet",
                    f.url(REVISION, "train/0000.parquet")
                ),
                (
                    "native",
                    "0000.parquet",
                    f.url(REVISION, "native/0000.parquet")
                ),
                (
                    "native",
                    "0001.parquet",
                    f.url(REVISION, "native/0001.parquet")
                ),
            ]),
            expected,
            b"PAR1".as_slice(),
        )
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn viewer_parquet_omits_an_unprepared_split_reports_it_pending_and_queues_it() {
    let f = Fixture::new().await;
    f.prepare().await;
    let before = f.viewer("").await;
    let repo =
        f.h.server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
    while crate::api::datasets::prepare_due(&f.h.server, &repo)
        .await
        .unwrap()
    {}
    let after = f.viewer("").await;
    let splits = |body: &Value| -> Vec<String> {
        listed(body).into_iter().map(|(split, ..)| split).collect()
    };
    assert_eq!(
        (
            splits(&before.body),
            before.body["pending"].clone(),
            splits(&after.body),
            after.body["pending"].clone(),
        ),
        (
            vec!["train".to_owned(), "native".into(), "native".into()],
            json!([{"dataset": "team/private", "config": "default", "split": null, "kind": "config-parquet"}]),
            vec![
                "train".to_owned(),
                "native".into(),
                "native".into(),
                "pending".into()
            ],
            json!([]),
        )
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn viewer_parquet_with_revision_names_the_commit_and_its_urls_download_it() {
    let f = Fixture::new().await;
    f.prepare().await;
    let reply = f.viewer(&format!("&revision={}", f.head)).await;
    let url = f.url(&format!("{REVISION}%2F{}", f.head), "native/0001.parquet");
    let downloaded = f.fetch(&url).await;
    assert_eq!(
        (
            reply.commit.as_deref(),
            listed(&reply.body).get(2).map(|(.., url)| url.clone()),
            downloaded,
        ),
        (
            Some(f.head.as_str()),
            Some(url),
            (
                Some(f.head.clone()),
                Some(etag(&f.stored)),
                f.stored.clone()
            ),
        )
    );
    f.h.close().await;
}

/// The Request_Budget row for `/parquet`: the listing reads Split states and
/// conversion records only, never a conversion or LFS Data_File body, and
/// writes nothing once every Split is prepared.
#[tokio::test(flavor = "multi_thread")]
async fn viewer_parquet_lists_files_without_reading_data_bodies() {
    let f = Fixture::new().await;
    f.prepare().await;
    // Queue the pending split before measuring a settled, uncached listing.
    f.viewer("").await;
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
    let reply = f.viewer("").await;
    let bodies: Vec<_> = f
        .counted
        .requests()
        .iter()
        .filter(|request| {
            request.location.contains("dataset-index-v2/") || request.location.contains("lfs")
        })
        .map(|request| request.location.clone())
        .collect();
    assert_eq!(
        (
            reply.status,
            listed(&reply.body).len(),
            bodies,
            f.counted.put_requests()
        ),
        (StatusCode::OK, 4, Vec::<String>::new(), 0),
        "{:?}",
        f.counted.counts()
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn viewer_parquet_config_narrows_the_listing_and_an_unknown_one_is_not_found() {
    let f = Fixture::new().await;
    f.prepare().await;
    let all = f.viewer("").await;
    let selected = f.viewer("&config=default").await;
    let unknown = f.viewer("&config=missing").await;
    assert_eq!(
        (
            listed(&selected.body) == listed(&all.body),
            unknown.status,
            unknown.code.as_deref(),
        ),
        (true, StatusCode::NOT_FOUND, Some("ResponseNotFound"))
    );
    f.h.close().await;
}
