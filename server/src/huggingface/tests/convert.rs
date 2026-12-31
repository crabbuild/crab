//! The Parquet conversion revision through a real listener.

use std::sync::Arc;

use axum::http::{StatusCode, header};
use crab_metadata::capsule_protocol::PointerCatalog;
use crab_storage::{Store, test_support::CountingObjectStore};
use reqwest::Method;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::{Client, Listener, alice, serve};
use crate::tests::{git, http::Harness, xet::publish_history};

pub(super) const REVISION: &str = "refs%2Fconvert%2Fparquet";

const SPLITS: &[u8] = br#"{"version":1,"configurations":[{"name":"default","splits":[
    {"name":"train","files":["train.jsonl"]},
    {"name":"native","files":["first.parquet","last.parquet"]},
    {"name":"pending","files":["pending.csv"]}
]}]}"#;

fn parquet(ids: &[i64]) -> Vec<u8> {
    use arrow_array::{ArrayRef, Int64Array, RecordBatch};
    let batch =
        RecordBatch::try_from_iter([("id", Arc::new(Int64Array::from(ids.to_vec())) as ArrayRef)])
            .unwrap();
    let mut writer =
        parquet::arrow::ArrowWriter::try_new(Vec::new(), batch.schema(), None).unwrap();
    writer.write(&batch).unwrap();
    writer.into_inner().unwrap()
}

pub(super) fn etag(bytes: &[u8]) -> String {
    format!("\"{}\"", super::super::hub::hex(&Sha256::digest(bytes)))
}

pub(super) struct Fixture {
    pub(super) h: Harness,
    pub(super) listener: Listener,
    pub(super) token: String,
    pub(super) head: String,
    /// The Git Data_File of the native split.
    pub(super) ordinary: Vec<u8>,
    /// The LFS Data_File of the native split.
    pub(super) stored: Vec<u8>,
    /// The harness store, for request-count assertions.
    pub(super) counted: Arc<CountingObjectStore>,
}

impl Fixture {
    /// Publishes a converted, a Parquet-native (Git and LFS) and an
    /// unprepared split to `team/private`, which alice reads.
    pub(super) async fn new() -> Self {
        let counted = Arc::new(CountingObjectStore::new(Arc::new(
            object_store::memory::InMemory::new(),
        )));
        let store = Store::new(counted.clone()).with_target_identity([7; 32]);
        let h = Harness::with_ci_key_store("huggingface", store).await;
        let token = alice(&h).await;
        let listener = serve(&h).await;
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let ordinary = parquet(&[1, 2]);
        let stored = parquet(&[3, 4, 5]);
        let oid: [u8; 32] = Sha256::digest(&stored).into();
        let lfs = crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix);
        lfs.put(&oid, bytes::Bytes::from(stored.clone()))
            .await
            .unwrap();
        lfs.verify_size(&oid, stored.len() as u64).await.unwrap();
        let pointer = crab_git::LfsPointer {
            oid,
            size: stored.len() as u64,
            extensions: vec![],
        }
        .serialize();
        let history = git::history_with_entries(&[
            ("crab-datasets.json", 0o100644, SPLITS),
            (".gitattributes", 0o100644, b"last.parquet filter=lfs\n"),
            ("train.jsonl", 0o100644, b"{\"id\":1}\n{\"id\":2}\n"),
            ("first.parquet", 0o100644, &ordinary),
            ("last.parquet", 0o100644, &pointer),
            ("pending.csv", 0o100644, b"id\n1\n"),
        ]);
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
            ordinary,
            stored,
            counted,
        }
    }

    pub(super) fn hub(&self) -> Client<'_> {
        Client {
            h: &self.h,
            endpoint: &self.listener.endpoint,
            token: &self.token,
        }
    }

    /// Lists the converted and native split folders, which are missing until
    /// prepared but queue their splits, and prepares them. The pending split
    /// stays unprepared.
    pub(super) async fn prepare(&self) {
        let repo = self
            .h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        for folder in ["/default/train", "/default/native"] {
            assert_eq!(self.tree(folder).await.0, StatusCode::NOT_FOUND);
        }
        while crate::api::datasets::prepare_due(&self.h.server, &repo)
            .await
            .unwrap()
        {}
    }

    async fn tree(&self, query: &str) -> (StatusCode, Vec<(String, String)>) {
        let path = format!("/api/datasets/team/private/tree/{REVISION}{query}");
        let (status, tree) = self.hub().json(Method::GET, &path, Value::Null).await;
        let listed = tree
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| {
                        (
                            entry["type"].as_str().unwrap().to_owned(),
                            entry["path"].as_str().unwrap().to_owned(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        (status, listed)
    }

    async fn download(&self, method: Method, file: &str, range: Option<&str>) -> reqwest::Response {
        let path = format!("/datasets/team/private/resolve/{REVISION}/default/{file}");
        let mut request = self.hub().request(method, &path);
        if let Some(range) = range {
            request = request.header(header::RANGE, range);
        }
        request.send().await.unwrap()
    }
}

fn names(entries: &[(&str, &str)]) -> Vec<(String, String)> {
    entries
        .iter()
        .map(|(kind, path)| ((*kind).to_owned(), (*path).to_owned()))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn conversion_tree_lists_only_prepared_splits_as_numbered_parquet_files() {
    let f = Fixture::new().await;
    f.prepare().await;
    let recursive = f.tree("?recursive=true").await;
    let root = f.tree("").await;
    let split = f.tree("/default/native").await;
    assert_eq!(
        [recursive, root, split],
        [
            (
                StatusCode::OK,
                names(&[
                    ("directory", "default"),
                    ("directory", "default/native"),
                    ("file", "default/native/0000.parquet"),
                    ("file", "default/native/0001.parquet"),
                    ("directory", "default/train"),
                    ("file", "default/train/0000.parquet"),
                ])
            ),
            (StatusCode::OK, names(&[("directory", "default")])),
            (
                StatusCode::OK,
                names(&[
                    ("file", "default/native/0000.parquet"),
                    ("file", "default/native/0001.parquet"),
                ])
            ),
        ]
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn conversion_paths_info_names_files_by_their_sha256() {
    let f = Fixture::new().await;
    f.prepare().await;
    let response = f
        .hub()
        .request(
            Method::POST,
            &format!("/api/datasets/team/private/paths-info/{REVISION}"),
        )
        .form(&[
            ("paths", "default/native/0001.parquet"),
            ("paths", "default/train"),
            ("paths", "default/pending/0000.parquet"),
        ])
        .send()
        .await
        .unwrap();
    let items: Value = response.json().await.unwrap();
    let described: Vec<_> = items
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["path"].as_str().unwrap().to_owned(),
                item["lfs"]["oid"].as_str().map(|oid| format!("\"{oid}\"")),
                item["size"].as_u64(),
            )
        })
        .collect();
    assert_eq!(
        described,
        [
            (
                "default/native/0001.parquet".to_owned(),
                Some(etag(&f.stored)),
                Some(f.stored.len() as u64)
            ),
            ("default/train".to_owned(), None, None),
        ]
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn parquet_native_split_downloads_its_source_files_with_ranges_and_sha256_etags() {
    let f = Fixture::new().await;
    f.prepare().await;
    let mut observed = Vec::new();
    for (file, source) in [
        ("native/0000.parquet", &f.ordinary),
        ("native/0001.parquet", &f.stored),
    ] {
        f.counted.reset();
        let whole = f.download(Method::GET, file, None).await;
        let tagged = whole.headers()[header::ETAG].to_str().unwrap().to_owned();
        let body = whole.bytes().await.unwrap();
        let ranged = f.download(Method::GET, file, Some("bytes=4-9")).await;
        let status = ranged.status();
        let part = ranged.bytes().await.unwrap();
        // Reading the Git shard must not inspect the other shard's LFS footer.
        if file == "native/0000.parquet" {
            assert!(
                f.counted
                    .requests()
                    .iter()
                    .all(|r| !r.location.contains("lfs"))
            );
        }
        observed.push((
            tagged == etag(source),
            body.as_ref() == source.as_slice(),
            status,
            part.as_ref() == &source[4..10],
        ));
    }
    let expected = (true, true, StatusCode::PARTIAL_CONTENT, true);
    assert_eq!(observed, [expected, expected]);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn converted_split_downloads_the_derived_file_with_ranges_and_its_sha256_etag() {
    let f = Fixture::new().await;
    f.prepare().await;
    let head = f.download(Method::HEAD, "train/0000.parquet", None).await;
    let headers = head.headers().clone();
    let whole = f
        .download(Method::GET, "train/0000.parquet", None)
        .await
        .bytes()
        .await
        .unwrap();
    let ranged = f
        .download(Method::GET, "train/0000.parquet", Some("bytes=-8"))
        .await;
    let status = ranged.status();
    let tail = ranged.bytes().await.unwrap();
    assert_eq!(
        (
            headers[header::ETAG].to_str().unwrap().to_owned(),
            headers["x-repo-commit"].to_str().unwrap().to_owned(),
            headers[header::CONTENT_LENGTH].to_str().unwrap().to_owned(),
            status,
            tail.as_ref() == &whole[whole.len() - 8..],
            &whole[..4],
        ),
        (
            etag(&whole),
            f.head.clone(),
            whole.len().to_string(),
            StatusCode::PARTIAL_CONTENT,
            true,
            b"PAR1".as_slice(),
        )
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unreadable_dataset_conversion_fails_exactly_like_a_missing_one() {
    let f = Fixture::new().await;
    let mut answers = Vec::new();
    for name in ["private", "missing"] {
        for path in [
            format!("/api/datasets/team/{name}/tree/{REVISION}"),
            format!("/datasets/team/{name}/resolve/{REVISION}/default/train/0000.parquet"),
        ] {
            let response =
                f.h.http
                    .get(format!("{}{path}", f.listener.endpoint))
                    .send()
                    .await
                    .unwrap();
            let status = response.status();
            let code = response.headers().get("x-error-code").cloned();
            let body = response.bytes().await.unwrap();
            answers.push((status, code, body));
        }
    }
    assert_eq!(
        (&answers[..2], answers[0].0),
        (&answers[2..], StatusCode::NOT_FOUND)
    );
    f.h.close().await;
}

impl Fixture {
    async fn listing(&self, query: &str) -> (StatusCode, Value) {
        let path = format!("/api/datasets/team/private/parquet{query}");
        self.hub().json(Method::GET, &path, Value::Null).await
    }

    pub(super) fn url(&self, revision: &str, file: &str) -> String {
        format!(
            "{}/datasets/team/private/resolve/{revision}/default/{file}",
            self.listener.endpoint
        )
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn parquet_listings_group_prepared_split_urls_by_config_and_split() {
    let f = Fixture::new().await;
    f.prepare().await;
    let native = [
        f.url(REVISION, "native/0000.parquet"),
        f.url(REVISION, "native/0001.parquet"),
    ];
    let splits = serde_json::json!({
        "native": native,
        "train": [f.url(REVISION, "train/0000.parquet")],
    });
    let listed = [
        f.listing("").await,
        f.listing("/default").await,
        f.listing("/default/native").await,
    ];
    assert_eq!(
        listed,
        [
            (StatusCode::OK, serde_json::json!({ "default": splits })),
            (StatusCode::OK, splits.clone()),
            (StatusCode::OK, serde_json::json!(native)),
        ]
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn parquet_listing_omits_an_unprepared_split_and_queues_it() {
    let f = Fixture::new().await;
    f.prepare().await;
    let (_, before) = f.listing("/default/pending").await;
    let repo =
        f.h.server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
    while crate::api::datasets::prepare_due(&f.h.server, &repo)
        .await
        .unwrap()
    {}
    let (_, after) = f.listing("/default/pending").await;
    assert_eq!(
        (before, after),
        (
            serde_json::json!([]),
            serde_json::json!([f.url(REVISION, "pending/0000.parquet")])
        )
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pinned_parquet_listing_names_the_commit_and_its_urls_download() {
    let f = Fixture::new().await;
    f.prepare().await;
    let by_branch = f.listing("/default/native?revision=main").await;
    let by_commit = f
        .listing(&format!("/default/native?revision={}", f.head))
        .await;
    let expected = [
        f.url(&format!("{REVISION}%2F{}", f.head), "native/0000.parquet"),
        f.url(&format!("{REVISION}%2F{}", f.head), "native/0001.parquet"),
    ];
    let mut downloaded = Vec::new();
    for url in &expected {
        let response =
            f.h.http
                .get(url)
                .bearer_auth(&f.token)
                .send()
                .await
                .unwrap();
        let commit = response.headers()["x-repo-commit"]
            .to_str()
            .unwrap()
            .to_owned();
        let tag = response.headers()[header::ETAG]
            .to_str()
            .unwrap()
            .to_owned();
        downloaded.push((commit, tag, response.bytes().await.unwrap().to_vec()));
    }
    assert_eq!(
        (by_branch.clone(), by_commit, downloaded),
        (
            (StatusCode::OK, serde_json::json!(expected)),
            by_branch,
            vec![
                (f.head.clone(), etag(&f.ordinary), f.ordinary.clone()),
                (f.head.clone(), etag(&f.stored), f.stored.clone()),
            ]
        )
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn parquet_listing_of_an_unknown_config_or_split_is_not_found() {
    let f = Fixture::new().await;
    let statuses = [
        f.listing("/missing").await.0,
        f.listing("/default/missing").await.0,
        f.listing("/default/train").await.0,
    ];
    assert_eq!(
        statuses,
        [StatusCode::NOT_FOUND, StatusCode::NOT_FOUND, StatusCode::OK]
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unreadable_dataset_parquet_listing_fails_exactly_like_a_missing_one() {
    let f = Fixture::new().await;
    let mut answers = Vec::new();
    for name in ["private", "missing"] {
        let url = format!("{}/api/datasets/team/{name}/parquet", f.listener.endpoint);
        let response = f.h.http.get(url).send().await.unwrap();
        let status = response.status();
        let code = response.headers().get("x-error-code").cloned();
        answers.push((status, code, response.bytes().await.unwrap()));
    }
    assert_eq!(
        (&answers[0], answers[0].0),
        (&answers[1], StatusCode::NOT_FOUND)
    );
    f.h.close().await;
}
