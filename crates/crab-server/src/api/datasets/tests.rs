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

pub(super) const SHARDED_MANIFEST: &[u8] = br#"{"version":2,"configurations":[{"name":"default","splits":[{"name":"train","format":"parquet","schema":"schema.json","inventory":"inventory.json"}]}]}"#;
const SHARDED_SCHEMA: &[u8] = br#"{"version":1,"equality":1,"fields":[
    {"id":1,"name":"key","type":"int64","nullable":false,"source":["id"]},
    {"id":2,"name":"label","type":"utf8","nullable":false,"source":["text"]},
    {"id":3,"name":"description","type":"utf8","nullable":true,"source":["description"]}
]}"#;

fn parquet(rows: &[(i64, &str)]) -> Vec<u8> {
    parquet_groups(rows, 1)
}

fn parquet_groups(rows: &[(i64, &str)], size: usize) -> Vec<u8> {
    let schema = Arc::new(
        parse_message_type("message rows { REQUIRED INT64 id; REQUIRED BINARY text (UTF8); }")
            .unwrap(),
    );
    let properties = Arc::new(WriterProperties::builder().build());
    let mut writer = SerializedFileWriter::new(Vec::new(), schema, properties).unwrap();
    for batch in rows.chunks(size) {
        let mut group = writer.next_row_group().unwrap();
        let mut column = group.next_column().unwrap().unwrap();
        column
            .typed::<Int64Type>()
            .write_batch(
                &batch.iter().map(|row| row.0).collect::<Vec<_>>(),
                None,
                None,
            )
            .unwrap();
        column.close().unwrap();
        let mut column = group.next_column().unwrap().unwrap();
        column
            .typed::<ByteArrayType>()
            .write_batch(
                &batch
                    .iter()
                    .map(|row| ByteArray::from(row.1))
                    .collect::<Vec<_>>(),
                None,
                None,
            )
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
    publish_repo(&repo).await
}

async fn publish_repo(repo: &crate::repository::Repository) -> (String, [u8; 32]) {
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

async fn dataset_read_token(h: &Harness) -> String {
    let cookie = h.login().await;
    let token: Value = h
        .write(
            reqwest::Method::POST,
            "/api/git-token",
            &cookie,
            json!({"owner":"team", "repository":"private", "access":"read"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    token["token"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn dataset_read_token_can_query_a_pinned_spec_but_cannot_start_jobs() {
    use reqwest::StatusCode;

    let h = Harness::new(false).await;
    let (commit, _) = publish(&h, "private").await;
    let token = dataset_read_token(&h).await;
    let root = format!("{}/api/repos/team/private/datasets", h.origin);
    let query = json!({
        "rev": commit, "config": "default", "split": "train", "spec": "a".repeat(64),
        "k": 1, "query": {"row_idx": 0}, "columns": ["id"], "unique_key": "id"
    });
    let post = |path: &str| h.http.post(format!("{root}/{path}")).json(&query);
    assert_eq!(
        post("retrieve").send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    for (path, expected) in [
        ("retrieve", StatusCode::CONFLICT),
        ("jobs", StatusCode::UNAUTHORIZED),
    ] {
        let response = post(path)
            .basic_auth("crab", Some(&token))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{path}");
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn external_dataset_reads_pin_inventory_and_stream_private_parquet() {
    let h = Harness::new(false).await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let first = parquet(&[(1, "first")]);
    let last = parquet(&[(2, "last")]);
    let (native, catalog) = native_parquet(&repo.layout, &first).await;
    let commit = publish_sharded(&repo.layout, "refs/heads/main", &native, &last, catalog).await;
    let token = dataset_read_token(&h).await;
    let root = format!("{}/api/repos/team/private/datasets", h.origin);
    let source = format!("{root}/source?split=train");
    assert_eq!(
        h.http.get(&source).send().await.unwrap().status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    let page = |url: String| {
        let request = h.http.get(url).basic_auth("crab", Some(&token));
        async move {
            request
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    let first_page = page(format!("{source}&rev=main")).await;
    assert_eq!(first_page["commit"], commit);
    assert_eq!(first_page["next"], json!({"page":1,"offset":0}));
    assert_eq!(
        first_page["files"][0],
        format!("{commit}/crab/66697273742e70617271756574.parquet")
    );
    let last_page = page(format!("{source}&rev={commit}&page=1")).await;
    assert!(last_page["next"].is_null());
    assert_eq!(
        last_page["files"][0],
        format!("{commit}/git/6c6173742e70617271756574.parquet")
    );
    assert_eq!(
        h.http
            .get(format!("{source}&rev=main&page=1"))
            .basic_auth("crab", Some(&token))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::BAD_REQUEST
    );

    for (page, bytes) in [(first_page, first), (last_page, last)] {
        let url = format!("{root}/content/{}", page["files"][0].as_str().unwrap());
        let head = h
            .http
            .head(&url)
            .basic_auth("crab", Some(&token))
            .send()
            .await
            .unwrap();
        assert_eq!(head.status(), reqwest::StatusCode::OK);
        assert_eq!(head.headers()["content-length"], bytes.len().to_string());
        let range = h
            .http
            .get(url)
            .basic_auth("crab", Some(&token))
            .header("range", "bytes=-4")
            .send()
            .await
            .unwrap();
        assert_eq!(range.status(), reqwest::StatusCode::PARTIAL_CONTENT);
        assert_eq!(range.bytes().await.unwrap(), &bytes[bytes.len() - 4..]);
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires python with datasets, fsspec HTTP, pandas, polars, and torch"]
async fn hugging_face_reads_a_private_git_and_lfs_split() {
    let h = Harness::new(false).await;
    let (commit, _) = publish(&h, "private").await;
    let token = dataset_read_token(&h).await;
    let example = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packages/ui/src/features/repository/datasets/python-example.py"
    ));
    let checks = r#"
assert data.with_format("pandas")[:]["id"].tolist() == [1, 2, 3, 4]
assert data.with_format("polars")[:]["id"].to_list() == [1, 2, 3, 4]
assert data.with_format("torch")[:]["id"].tolist() == [1, 2, 3, 4]
stream = load_dataset("parquet", data_files=files, split="train", storage_options=storage_options, streaming=True)
assert [row["id"] for row in stream] == [1, 2, 3, 4]
"#;
    run_python_example(&h, &commit, &token, example, checks).await;
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires python with lancedb, pyarrow, requests and fsspec HTTP"]
async fn lancedb_reopens_a_private_paginated_split_in_source_order() {
    let h = Harness::new(false).await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let (first, catalog) = native_parquet(&repo.layout, &parquet(&[(2, "first")])).await;
    let last = parquet(&[(1, "last")]);
    let commit = publish_sharded(&repo.layout, "refs/heads/main", &first, &last, catalog).await;
    let token = dataset_read_token(&h).await;
    let example = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packages/ui/src/features/repository/datasets/python-lancedb.py"
    ));
    let checks = r#"
reopened = lancedb.connect(destination).open_table("data")
assert reopened.to_arrow().column("id").to_pylist() == [2, 1]
assert json.loads((destination / "source.json").read_text()) == {
    "repository": repository, "rev": os.environ["DATASET_TEST_COMMIT"],
    "config": "default", "split": "train",
}
"#;
    run_python_example(&h, &commit, &token, example, checks).await;
    h.close().await;
}

async fn run_python_example(h: &Harness, commit: &str, token: &str, example: &str, checks: &str) {
    let mut script = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packages/ui/src/features/repository/datasets/python-source.py"
    ))
    .replace(
        "# Dataset selection",
        r#"
from base64 import b64encode
import os
repository = {"owner": "team", "name": "private"}
endpoint = os.environ["DATASET_TEST_SERVER"] + "/api/repos/team/private/datasets"
params = {"rev": os.environ["DATASET_TEST_COMMIT"], "config": "default", "split": "train"}
token = os.environ["DATASET_TEST_TOKEN"]
auth = ("crab", token)
secret = b64encode(f"crab:{token}".encode()).decode("ascii")
headers = {"Authorization": f"Basic {secret}"}
"#,
    );
    script.push_str(example);
    script.push_str(checks);
    let scratch = tempfile::tempdir().unwrap();
    let result = tokio::process::Command::new("python")
        .args(["-B", "-c", &script])
        .current_dir(scratch.path())
        .env("HF_HOME", scratch.path())
        .env("DATASET_TEST_SERVER", &h.origin)
        .env("DATASET_TEST_COMMIT", commit)
        .env("DATASET_TEST_TOKEN", token)
        .output()
        .await
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

struct ManagedPreparation {
    repo: Arc<crate::repository::Repository>,
    status: String,
    source: object_store::path::Path,
}

async fn submit_managed(
    h: &Harness,
    organization: uuid::Uuid,
    cookie: &str,
    name: &str,
) -> ManagedPreparation {
    use uuid::Uuid;

    let creation = format!("/api/organizations/{organization}/repositories/creation");
    let created = h
        .write(
            reqwest::Method::POST,
            &creation,
            cookie,
            json!({"request_id":Uuid::now_v7(), "name":name, "description":""}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let id = serde_json::from_value(created["id"].clone()).unwrap();
    let repo = h.server.repositories.by_id(id).unwrap();
    let (rev, oid) = publish_repo(&repo).await;
    let session = h.json("/api/session", cookie).await;
    let response = h.http.post(format!(
        "{}/api/repos/{}/{}/datasets/jobs", h.origin, repo.config.owner, repo.config.name
    ))
        .header("origin", &h.origin)
        .header("cookie", cookie)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .header("x-crab-repository-id", repo.id.to_string())
        .json(&json!({"operation":"prepare", "rev":rev, "config":"default", "split":"train", "request_id":Uuid::now_v7()}))
        .send().await.unwrap();
    let status = response.status();
    if status != reqwest::StatusCode::ACCEPTED {
        panic!(
            "Preparation returned {status}: {}",
            response.text().await.unwrap()
        );
    }
    let status = response.headers()["location"].to_str().unwrap().to_owned();
    let source = crab_lfs::LfsObjectStore::object_path_for_prefix(&repo.config.prefix, &oid);
    ManagedPreparation {
        repo,
        status,
        source,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn managed_preparation_waits_for_organization_capacity() {
    use crate::cells::{
        Address,
        organization::dataset_admission::{Release, Reserve},
        repository::dataset_jobs::{Due, FenceTicket},
    };

    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let h =
        Harness::new_with_store_and_prefix(false, false, store, "dataset-tenant-admission").await;
    h.initialize_directory().await;
    let (organization, _, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let cookie = h.login().await;
    let ManagedPreparation {
        repo: running,
        status: running_status,
        ..
    } = submit_managed(&h, organization, &cookie, "alpha").await;
    let ManagedPreparation {
        repo: waiting,
        status: waiting_status,
        ..
    } = submit_managed(&h, organization, &cookie, "beta").await;
    let cell = crate::app::repository_cell(&h.server, &running).unwrap();
    let work = cell
        .client
        .query::<Due>(cell.target, None, super::index::scope(&running))
        .await
        .unwrap()
        .output
        .unwrap();
    let organization = Address::Organization(organization);
    let identity = || crate::app::mutation_identity().unwrap();
    let ticket = cell
        .client
        .command::<Reserve>(organization, identity(), work.target)
        .await
        .unwrap()
        .output
        .unwrap();

    assert!(
        !super::index::prepare_due(&h.server, &waiting)
            .await
            .unwrap()
    );
    assert_eq!(h.json(&waiting_status, &cookie).await["state"], "queued");

    cell.client
        .command::<FenceTicket>(cell.target, identity(), ticket.clone())
        .await
        .unwrap();
    cell.client
        .command::<Release>(organization, identity(), ticket)
        .await
        .unwrap();
    assert!(
        super::index::prepare_due(&h.server, &waiting)
            .await
            .unwrap()
    );
    assert_eq!(h.json(&waiting_status, &cookie).await["state"], "ready");
    assert!(
        super::index::prepare_due(&h.server, &running)
            .await
            .unwrap()
    );
    assert_eq!(h.json(&running_status, &cookie).await["state"], "ready");
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dispatcher_serves_another_organization_before_returning_to_a_backlog() {
    use crab_storage::test_support::{CountingObjectStore, ObjectReadKind};
    use std::time::Duration;

    let counter = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let store = crab_storage::Store::new(counter.clone());
    let h = Harness::new_with_store_and_prefix(false, false, store, "dataset-dispatch").await;
    h.initialize_directory().await;
    let (first, _, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let (second, _, _) = crate::tests::http::organizations::bootstrap(&h).await;
    assert!(first < second);
    let cookie = h.login().await;
    let first_job = submit_managed(&h, first, &cookie, "alpha").await;
    let backlog = submit_managed(&h, first, &cookie, "beta").await;
    let other = submit_managed(&h, second, &cookie, "solo").await;
    let _foreground = h
        .server
        .dataset_requests
        .try_acquire_many(h.server.dataset_requests.available_permits() as u32)
        .unwrap();
    let _other_work = h
        .server
        .maintenance_admission
        .try_acquire_many(h.server.maintenance_admission.available_permits() as u32)
        .unwrap();
    let maintenance = &h.server.dataset_indexes.compute;
    assert_eq!(maintenance.available_permits(), 2);
    // Use one execution slot so reads expose dispatch order without relying
    // on the wall-clock duration of any repository's preparation work.
    let spare = maintenance.acquire().await.unwrap();
    counter.reset();
    let started = std::time::Instant::now();
    let worker = tokio::spawn(super::run(Arc::clone(&h.server)));
    tokio::time::timeout(Duration::from_secs(30), async {
        for job in [&first_job, &backlog, &other] {
            loop {
                let state = h.json(&job.status, &cookie).await;
                match state["state"].as_str().unwrap() {
                    "ready" => break,
                    "queued" | "running" | "retrying" => {
                        tokio::time::sleep(Duration::from_millis(40)).await
                    }
                    _ => panic!("Unexpected preparation outcome: {state}"),
                }
            }
        }
    })
    .await
    .unwrap();
    eprintln!(
        "Two tenants, three jobs: {:?}, {:?}, {} PUTs, {} response bytes",
        started.elapsed(),
        counter.counts(),
        counter.put_requests(),
        counter.response_bytes()
    );
    drop(_foreground);
    drop(_other_work);
    let requests = counter.requests();
    let first_body = |job: &ManagedPreparation| {
        requests
            .iter()
            .position(|request| {
                request.kind != ObjectReadKind::Head && request.location == job.source.as_ref()
            })
            .unwrap()
    };
    let (a, b, c) = (
        first_body(&first_job),
        first_body(&backlog),
        first_body(&other),
    );
    assert!(
        a.min(b) < c && c < a.max(b),
        "Second organization should run between the first organization's jobs"
    );
    drop(spare);
    h.close().await;
    worker.await.unwrap().unwrap();
}

async fn ready(h: &Harness, root: &str, query: &str, cookie: &str) -> Value {
    request_preparation(h, root, query, cookie)
        .await
        .error_for_status()
        .unwrap();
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

pub(super) async fn request_preparation(
    h: &Harness,
    root: &str,
    query: &str,
    cookie: &str,
) -> reqwest::Response {
    let fields: std::collections::HashMap<_, _> =
        url::form_urlencoded::parse(query.as_bytes()).collect();
    h.write(reqwest::Method::POST, &format!("{root}/jobs"), cookie, json!({
        "operation":"prepare", "rev":fields["rev"], "config":fields["config"], "split":fields["split"], "request_id":uuid::Uuid::now_v7()
    })).await
}

#[tokio::test(flavor = "multi_thread")]
async fn discovery_ranks_before_opening_manifests_and_continues_across_empty_pages() {
    let h = Harness::new(false).await;
    for i in 0..super::DISCOVERY_WINDOW {
        h.add_repository(&format!("a-private-{i:02}")).await;
    }
    publish(&h, "private").await;
    publish(&h, "a-private-15").await;
    let alice = h.login().await;
    let ranked = "/api/datasets?q=PRIVATE&sort=relevance";
    let first = h.json(ranked, &alice).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    assert_eq!(first["items"][0]["name"], "private");
    let next = first["next"].as_str().unwrap();
    let last = h.json(&format!("{ranked}&after={next}"), &alice).await;
    assert_eq!(last["items"][0]["name"], "a-private-15");
    assert!(last["next"].is_null());
    assert_eq!(first["partial"], true);
    // Both windows have now populated the projection. A different sort
    // must find both datasets before pagination, including the late hit.
    let warm = h
        .json("/api/datasets?sort=updated&tag=format:parquet", &alice)
        .await;
    assert_eq!(warm["matches"], 2);
    assert_eq!(warm["counts"]["format:parquet"], 2);
    assert_eq!(warm["partial"], false);
    assert!(warm["next"].is_null());
    let empty = h
        .json("/api/datasets?sort=updated&tag=format:csv", &alice)
        .await;
    assert_eq!(empty["items"], json!([]));
    assert_eq!(empty["matches"], 0);
    assert!(empty["next"].is_null());
    // Expiring the probes must restore the cold budget even when every
    // repository still has a projection in memory.
    for repo in h.server.repositories.values() {
        repo.expire_browse_probe().await;
    }
    let updated = "/api/datasets?sort=updated&tag=format:csv";
    let cold = h.json(updated, &alice).await;
    assert_eq!(cold["items"], json!([]));
    let next = cold["next"].as_str().unwrap();
    let last = h.json(&format!("{updated}&after={next}"), &alice).await;
    assert!(last["next"].is_null());
    assert_eq!(last["items"], json!([]));
    for params in [
        "tag=format:csv&".repeat(17),
        "sort=unknown".into(),
        "q=test&q=other".into(),
    ] {
        let response = h
            .http
            .get(format!("{}/api/datasets?{params}", h.origin))
            .header("cookie", &alice)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "{params}"
        );
    }
    h.close().await;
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
    let filtered = h.json("/api/datasets?tag=format%3Acsv", &alice).await;
    assert_eq!(filtered["items"], json!([]));
    assert_eq!(
        filtered["facets"],
        json!(["format:parquet", "modality:tabular"])
    );
    let combined = h
        .json(
            "/api/datasets?tag=format:csv&tag=format:parquet&tag=modality:tabular&sort=relevance",
            &alice,
        )
        .await;
    assert_eq!(combined["items"], catalog["items"]);
    assert_eq!(combined["counts"]["format:parquet"], 2);
    let excluded = h
        .json("/api/datasets?tag=format:csv&tag=modality:tabular", &alice)
        .await;
    assert_eq!(excluded["items"], json!([]));
    assert_eq!(
        excluded["counts"],
        json!({"format:parquet":2,"modality:tabular":0})
    );
    let anonymous = h.json("/api/datasets", "").await;
    assert_eq!(anonymous["items"], json!([]));
    assert_eq!(anonymous["facets"], json!([]));
    assert_eq!(anonymous["counts"], json!({}));

    let root = "/api/repos/team/private/datasets";
    let train = format!("rev={commit}&config=default&split=train");
    let splits = h.json(&format!("{root}/splits?rev={commit}"), &alice).await;
    assert_eq!(splits["commit"], commit);
    assert_eq!(splits["splits"][0]["viewer"], true);
    assert_eq!(splits["splits"][1]["viewer"], false);

    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let cell = crate::app::repository_cell(&h.server, &repo).unwrap();
    let scope = crate::cells::repository::dataset_jobs::Scope {
        repository: repo.id,
        ownership_epoch: repo.ownership_epoch,
        placement_generation: repo.identity.placement_generation(),
    };
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    for (cookie, can_schedule) in [(&bob, false), (&alice, true)] {
        let pending = h
            .http
            .get(format!("{}{root}/search?{train}&query=café", h.origin))
            .header("cookie", cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(pending.status(), reqwest::StatusCode::ACCEPTED);
        let before = cell
            .client
            .query::<crate::cells::repository::dataset_jobs::Due>(cell.target, None, scope)
            .await
            .unwrap();
        assert!(before.output.is_none());
        let launch = request_preparation(&h, root, &train, cookie).await;
        assert_eq!(
            launch.status(),
            if can_schedule {
                reqwest::StatusCode::ACCEPTED
            } else {
                reqwest::StatusCode::FORBIDDEN
            }
        );
        let due = cell
            .client
            .query::<crate::cells::repository::dataset_jobs::Due>(cell.target, None, scope)
            .await
            .unwrap();
        assert_eq!(
            due.output.map(|work| work.target.split.commit),
            can_schedule.then(|| commit.clone())
        );
    }
    let worker = tokio::spawn(super::run(Arc::clone(&h.server)));
    let index = ready(&h, root, &train, &alice).await;
    assert_eq!(
        index,
        json!({"state":"ready","commit":commit,"rows":4,"converted_parquet":false})
    );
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
async fn explicit_preparation_replays_commands_and_fences_cancelled_workers() {
    use crate::cells::repository::dataset_jobs::{
        self, Advance, Claim, ClaimRequest, LeaseUpdate, Update,
    };
    let h = Harness::new(false).await;
    let (rev, _) = publish(&h, "private").await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let root = "/api/repos/team/private/datasets/jobs";
    let id = uuid::Uuid::now_v7();
    let request = |id: uuid::Uuid| json!({"operation":"prepare","rev":rev,"config":"default","split":"train","request_id":id});
    let first = h
        .write(reqwest::Method::POST, root, &cookie, request(id))
        .await;
    assert_eq!(first.status(), reqwest::StatusCode::ACCEPTED);
    let location = first.headers()["location"].to_str().unwrap().to_owned();
    let view: Value = first.json().await.unwrap();
    assert_eq!(view["state"], "queued");
    let replay = h
        .write(reqwest::Method::POST, root, &cookie, request(id))
        .await;
    assert_eq!(replay.status(), reqwest::StatusCode::ACCEPTED);
    assert_eq!(replay.json::<Value>().await.unwrap()["id"], view["id"]);

    let cell = crate::app::repository_cell(&h.server, &repo).unwrap();
    let scope = super::index::scope(&repo);
    let target = cell
        .client
        .query::<dataset_jobs::Due>(cell.target, None, scope)
        .await
        .unwrap()
        .output
        .unwrap()
        .target;
    let claim = || {
        cell.client.command::<Claim>(
            cell.target,
            crate::app::mutation_identity().unwrap(),
            ClaimRequest {
                target: target.clone(),
                ticket: None,
            },
        )
    };
    let before = claim().await.unwrap().output.unwrap();
    assert_eq!(h.json(&location, &cookie).await["state"], "running");
    let cancel_path = format!("{location}/cancel");
    let conflict = h
        .write(
            reqwest::Method::POST,
            &cancel_path,
            &cookie,
            json!({"request_id":id}),
        )
        .await;
    assert_eq!(conflict.status(), reqwest::StatusCode::CONFLICT);
    let cancel_id = uuid::Uuid::now_v7();
    let cancel = || {
        h.write(
            reqwest::Method::POST,
            &cancel_path,
            &cookie,
            json!({"request_id":cancel_id}),
        )
    };
    assert_eq!(
        cancel()
            .await
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["state"],
        "cancelled"
    );
    assert_eq!(h.json(&location, &cookie).await["state"], "cancelled");
    let renewed = cell
        .client
        .command::<Advance>(
            cell.target,
            crate::app::mutation_identity().unwrap(),
            LeaseUpdate {
                target: target.clone(),
                attempt: before.attempt,
                update: Update::Renew,
            },
        )
        .await
        .unwrap();
    assert!(!renewed.output);

    let replay = h
        .write(reqwest::Method::POST, root, &cookie, request(id))
        .await;
    assert_eq!(
        replay
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["state"],
        "cancelled"
    );
    let restart = h
        .write(
            reqwest::Method::POST,
            root,
            &cookie,
            request(uuid::Uuid::now_v7()),
        )
        .await;
    assert_eq!(
        restart
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["state"],
        "queued"
    );
    let after = claim().await.unwrap().output.unwrap();
    assert!(after.attempt > before.attempt);
    assert_eq!(
        cancel()
            .await
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["state"],
        "running"
    );
    h.close().await;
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
    let alice = h.login().await;
    let root = "/api/repos/team/private/datasets";
    let query = format!("rev={commit}&config=default&split=train");
    let pending = h
        .http
        .get(format!("{}{root}/source?{query}", h.origin))
        .header("cookie", &alice)
        .send()
        .await
        .unwrap();
    assert_eq!(pending.status(), reqwest::StatusCode::CONFLICT);
    let worker = tokio::spawn(super::run(Arc::clone(&h.server)));
    let index = ready(&h, root, &query, &alice).await;
    assert_eq!(index["converted_parquet"], true);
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
    assert_eq!(index["converted_bytes"], export.len());
    let source = h.json(&format!("{root}/source?{query}"), &alice).await;
    let converted = h
        .http
        .get(format!(
            "{}{root}/content/{}",
            h.origin,
            source["files"][0].as_str().unwrap()
        ))
        .header("cookie", &alice)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(export, converted);
    use crate::cells::repository::dataset_jobs::{self, Receipt, Status};
    let cell = crate::app::repository_cell(&h.server, &repo).unwrap();
    let target = dataset_jobs::Target {
        scope: super::index::scope(&repo),
        split: dataset_jobs::Split {
            search: None,
            commit: commit.to_string(),
            config: "default".into(),
            split: "train".into(),
        },
    };
    let Some(Status::Complete(Receipt::Ready {
        parquet: Some(file),
        ..
    })) = cell
        .client
        .query::<dataset_jobs::Get>(cell.target, None, target)
        .await
        .unwrap()
        .output
    else {
        panic!("converted split has no Parquet receipt");
    };
    assert_eq!(
        (file.sha256, file.artifact.bytes),
        (Sha256::digest(&export).into(), export.len() as u64)
    );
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

#[tokio::test(flavor = "multi_thread")]
async fn sharded_viewer_reuses_native_ranges_and_binds_continuations_to_revision() {
    use crate::tests::auth_state::{DelayedAuth, PausedPut};
    use crab_storage::{
        Store,
        test_support::{CountingObjectStore, ObjectReadKind},
    };
    use tracing::instrument::WithSubscriber;

    let origin = Arc::new(DelayedAuth::default());
    let counter = Arc::new(CountingObjectStore::new(origin.clone()));
    let h = Harness::new_with_store(false, false, Store::new(counter.clone())).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let first = parquet(&[(1, "alpha"), (9_007_199_254_740_993, "large id")]);
    let (native, catalog) = native_parquet(&repo.layout, &first).await;
    let (last, last_catalog) = native_parquet(&repo.layout, &parquet(&[(10, "before")])).await;
    let mut old_catalog = catalog.clone();
    old_catalog.apply(&last_catalog).unwrap();
    let native_objects: Vec<_> = old_catalog
        .xorbs()
        .keys()
        .map(|hash| repo.layout.xorb_path(hash))
        .collect();
    let native_shards: Vec<_> = old_catalog
        .shards()
        .keys()
        .map(|hash| repo.layout.shard_path(hash))
        .collect();
    let old = publish_sharded(&repo.layout, "refs/heads/main", &native, &last, old_catalog).await;
    let trace = tracing_subscriber::fmt()
        .with_env_filter("crab_server::api::datasets::index=debug")
        .with_test_writer()
        .finish();
    let root = "/api/repos/team/private/datasets";
    let selectors = format!("rev={old}&config=default&split=train");
    let prefix = repo.layout.read_retention_prefix();
    let claims = || async {
        repo.store
            .list_prefix(&prefix)
            .await
            .unwrap()
            .iter()
            .filter(|object| object.location.as_ref().ends_with("/claim"))
            .count()
    };
    let before_preparation = claims().await;
    let worker = tokio::spawn(super::run(Arc::clone(&h.server)).with_subscriber(trace));
    let index = ready(&h, root, &selectors, &cookie).await;
    assert_eq!(index["sharded"], true);
    assert_eq!(index["rows"], 3);
    assert_eq!(index["equality_field"], 1);
    let prior = claims().await;
    assert_eq!(
        prior,
        before_preparation + 1,
        "native shards share the preparation catalog"
    );
    let path = format!("{root}/rows?{selectors}&length=1&columns=1");
    let page_capacity = h.server.dataset_reads.available_permits();
    let request_capacity = h.server.dataset_requests.available_permits();
    let (entered, entered_capture) = tokio::sync::oneshot::channel();
    let (complete_capture, release) = tokio::sync::oneshot::channel();
    *origin.next_create_prefix.lock().unwrap() = Some(PausedPut {
        path: prefix.clone(),
        entered,
        release,
    });
    let page = {
        let pending = h.json(&path, &cookie);
        tokio::pin!(pending);
        tokio::select! {
            entered = entered_capture => entered.unwrap(),
            _ = &mut pending => panic!("page finished before catalog registration"),
            () = tokio::time::sleep(std::time::Duration::from_secs(5)) => panic!("page did not reach catalog registration"),
        }
        assert_eq!(h.server.dataset_reads.available_permits(), page_capacity);
        assert_eq!(
            h.server.dataset_requests.available_permits(),
            request_capacity - 1
        );
        complete_capture.send(()).unwrap();
        pending.await
    };
    assert_eq!(page["rows"], json!([{"row_idx":0,"row":{"key":"1"}}]));
    assert_eq!(page["next_offset"], 1);
    assert_eq!(claims().await, prior + 1);
    let cursor = page["next_cursor"].as_str().unwrap();
    counter.reset();
    let continued = h.json(&format!("{path}&cursor={cursor}"), &cookie).await;
    assert_eq!(
        continued["rows"],
        json!([{"row_idx":1,"row":{"key":"9007199254740993"}}])
    );
    assert!(
        counter.requests().iter().all(|request| {
            request.kind == ObjectReadKind::Head
                || !native_objects
                    .iter()
                    .chain(&native_shards)
                    .any(|path| request.location == path.as_ref())
        }),
        "paging within a native shard should reuse the verified recipe and xorb ranges"
    );
    let mut ordinary_transfers = Vec::new();
    for _ in 0..h.server.transfer_admission.available_permits() {
        ordinary_transfers.push(
            h.server
                .acquire_transfer(&h.server.cancellation)
                .await
                .unwrap(),
        );
    }
    assert_eq!(h.server.transfer_admission.available_permits(), 0);
    let across_shards = h
        .json(
            &format!("{root}/rows?{selectors}&length=3&columns=1"),
            &cookie,
        )
        .await;
    for permit in ordinary_transfers {
        permit.release().await;
    }
    assert_eq!(
        across_shards["rows"],
        json!([
            {"row_idx":0,"row":{"key":"1"}},
            {"row_idx":1,"row":{"key":"9007199254740993"}},
            {"row_idx":2,"row":{"key":"10"}}
        ])
    );
    assert_eq!(
        claims().await,
        prior + 1,
        "sequential pages across both native shards share the retained catalog"
    );
    let first_request = h.server.cancellation.child_token();
    let view = repo.revalidate(&h.server, &first_request).await.unwrap();
    let held = crate::api::artifact_content::ProjectedRead::open(
        &h.server,
        &repo,
        &first_request,
        &h.server.dataset_indexes.projections,
        &view.source.journal_state_digest,
        None,
    )
    .await
    .unwrap();
    let claim_count = claims().await;
    let wrong_size = std::str::from_utf8(&native).unwrap().replace(
        &format!("size {}\n", first.len()),
        &format!("size {}\n", first.len() + 1),
    );
    let wrong_size = crab_read::ArtifactPointer::parse(wrong_size.as_bytes()).unwrap();
    assert!(matches!(
        held.bind(wrong_size).await,
        Err(crab_read::ReadError::CorruptObject { .. })
    ));
    first_request.cancel();
    let cancelled = crab_read::ArtifactPointer::parse(&native).unwrap();
    assert!(matches!(
        held.bind(cancelled).await,
        Err(crab_read::ReadError::Cancelled)
    ));
    let shared = h.json(&path, &cookie).await;
    assert_eq!(shared["rows"], page["rows"]);
    assert_eq!(claims().await, claim_count, "a live view shares its claim");

    let wrong_projection = h
        .http
        .get(format!(
            "{}{root}/rows?{selectors}&length=1&columns=2&cursor={cursor}",
            h.origin
        ))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_projection.status(), reqwest::StatusCode::BAD_REQUEST);

    // The next revision can publish while every old source-body read fails.
    // A selective query for the replacement also excludes the native shard.
    for object in &native_objects {
        counter.block_body_reads_for(object);
    }
    counter.reset();
    let new = publish_sharded(
        &repo.layout,
        "refs/heads/next",
        &native,
        &parquet(&[(20, "after")]),
        catalog,
    )
    .await;
    let view = repo
        .revalidate(&h.server, &h.server.cancellation)
        .await
        .unwrap();
    let fresh = crate::api::artifact_content::ProjectedRead::open(
        &h.server,
        &repo,
        &h.server.cancellation,
        &h.server.dataset_indexes.projections,
        &view.source.journal_state_digest,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        claims().await,
        claim_count + 1,
        "a new view needs its own claim"
    );
    drop((held, fresh));
    let selected = format!("rev={new}&config=default&split=train");
    assert_eq!(ready(&h, root, &selected, &cookie).await["rows"], 3);
    let filtered = h
        .json(
            &format!("{root}/filter?{selected}&column=key&op=eq&value=20&columns=2"),
            &cookie,
        )
        .await;
    assert_eq!(
        filtered["rows"],
        json!([{"row_idx":2,"row":{"label":"after"}}])
    );
    assert_eq!(filtered["next_cursor"], Value::Null);
    assert!(counter.requests().iter().all(|request| {
        request.kind == ObjectReadKind::Head
            || !native_objects
                .iter()
                .any(|path| request.location == path.as_ref())
    }));
    for object in &native_objects {
        counter.unblock_body_reads_for(object);
    }
    let range = encoded_conditions(json!([
        {"column":"key","op":"ge","value":10},
        {"column":"key","op":"lt","value":"9007199254740993"},
    ]));
    let matching = h
        .json(
            &format!("{root}/filter?{selectors}&{range}&columns=2"),
            &cookie,
        )
        .await;
    assert_eq!(
        matching["rows"],
        json!([{"row_idx":2,"row":{"label":"before"}}])
    );
    let deep = h
        .json(
            &format!("{root}/rows?{selectors}&offset=2&columns=2,3"),
            &cookie,
        )
        .await;
    assert_eq!(
        deep["rows"],
        json!([{"row_idx":2,"row":{"label":"before"}}])
    );
    let wrong_revision = h
        .http
        .get(format!(
            "{}{root}/rows?{selected}&length=1&columns=1&cursor={cursor}",
            h.origin
        ))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_revision.status(), reqwest::StatusCode::BAD_REQUEST);
    let unauthorized = h
        .http
        .get(format!("{}{path}", h.origin))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), reqwest::StatusCode::UNAUTHORIZED);

    h.close().await;
    worker.await.unwrap().unwrap();
    for claim in repo.store.list_prefix(&prefix).await.unwrap() {
        if claim.location.as_ref().ends_with("/claim") {
            assert!(
                crab_coordination::read_retention::load_read_retention_root(
                    repo.store.inner(),
                    &claim.location,
                )
                .await
                .unwrap()
                .is_none()
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sharded_preparation_resumes_after_a_completed_page_without_reopening_it() {
    use crate::cells::repository::dataset_jobs::CHECKPOINT_SHARDS;
    use crab_storage::{
        Store,
        test_support::{CountingObjectStore, ObjectReadKind},
    };
    use object_store::path::Path;

    let counter = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let h = Harness::new_with_store(false, false, Store::new(counter.clone())).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let (first, mut catalog) = native_parquet(&repo.layout, &parquet(&[(1, "checkpointed")])).await;
    let first_objects: Vec<_> = catalog
        .xorbs()
        .keys()
        .map(|hash| repo.layout.xorb_path(hash))
        .collect();
    let (last, tail_catalog) = native_parquet(&repo.layout, &parquet(&[(2, "resumed")])).await;
    let remaining_objects: Vec<_> = tail_catalog
        .xorbs()
        .keys()
        .map(|hash| repo.layout.xorb_path(hash))
        .collect();
    catalog.apply(&tail_catalog).unwrap();
    let paths = (0..=CHECKPOINT_SHARDS)
        .map(|index| format!("shard-{index:04}.parquet"))
        .collect::<Vec<_>>();
    let shards = paths
        .iter()
        .map(|path| json!({"path":path}))
        .collect::<Vec<_>>();
    let page = serde_json::to_vec(&json!({"version":1,"shards":shards})).unwrap();
    let mut entries = vec![
        (super::MANIFEST, 0o100644, SHARDED_MANIFEST),
        ("schema.json", 0o100644, SHARDED_SCHEMA),
        (
            "inventory.json",
            0o100644,
            br#"{"version":1,"pages":["page.json"]}"#.as_slice(),
        ),
        ("page.json", 0o100644, page.as_slice()),
    ];
    entries.extend(paths.iter().enumerate().map(|(index, path)| {
        let bytes = if index == CHECKPOINT_SHARDS as usize {
            &last
        } else {
            &first
        };
        (path.as_str(), 0o100644, bytes.as_slice())
    }));
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        git::history_with_entries(&entries),
        catalog,
    )
    .await;
    let root = "/api/repos/team/private/datasets";
    let query = format!("rev={commit}&config=default&split=train");
    let response = request_preparation(&h, root, &query, &cookie).await;
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);
    for path in &remaining_objects {
        counter.block_body_reads_for(path);
    }
    counter.reset();
    assert!(
        super::index::prepare_due(&h.server, &repo)
            .await
            .is_ok_and(|worked| worked)
    );
    assert!(counter.requests().iter().any(|request| {
        request.kind != ObjectReadKind::Head
            && remaining_objects
                .iter()
                .any(|path| path.as_ref() == request.location)
    }));

    // The retry must get the completed prefix from the Cell checkpoint.
    // Disable both the old shard body and its cross-job reuse lookup.
    let reuse = counter
        .requests()
        .into_iter()
        .find(|request| request.location.contains("/verified/"))
        .map(|request| Path::from(request.location))
        .unwrap();
    for path in first_objects.iter().chain(std::iter::once(&reuse)) {
        counter.block_body_reads_for(path);
    }
    for path in &remaining_objects {
        counter.unblock_body_reads_for(path);
    }
    counter.reset();
    let worker = tokio::spawn(super::run(Arc::clone(&h.server)));
    assert_eq!(
        ready(&h, root, &query, &cookie).await["rows"],
        CHECKPOINT_SHARDS + 1
    );
    assert!(counter.requests().iter().all(|request| {
        request.kind == ObjectReadKind::Head
            || first_objects
                .iter()
                .chain(std::iter::once(&reuse))
                .all(|path| path.as_ref() != request.location)
    }));

    for path in &first_objects {
        counter.unblock_body_reads_for(path);
    }
    let page = h
        .json(
            &format!(
                "{root}/rows?{query}&offset={}&length=2&columns=1",
                CHECKPOINT_SHARDS - 1
            ),
            &cookie,
        )
        .await;
    assert_eq!(
        page["rows"],
        json!([
            {"row_idx":CHECKPOINT_SHARDS - 1,"row":{"key":"1"}},
            {"row_idx":CHECKPOINT_SHARDS,"row":{"key":"2"}}
        ])
    );
    h.close().await;
    worker.await.unwrap().unwrap();
}

async fn publish_sharded(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    reference: &str,
    native: &[u8],
    last: &[u8],
    catalog: PointerCatalog,
) -> String {
    let inventory = br#"{"version":1,"pages":["first.json","last.json"]}"#;
    let history = git::history_with_entries(&[
        (super::MANIFEST, 0o100644, SHARDED_MANIFEST),
        ("schema.json", 0o100644, SHARDED_SCHEMA),
        ("inventory.json", 0o100644, inventory),
        (
            "first.json",
            0o100644,
            br#"{"version":1,"shards":[{"path":"first.parquet"}]}"#,
        ),
        (
            "last.json",
            0o100644,
            br#"{"version":1,"shards":[{"path":"last.parquet"}]}"#,
        ),
        ("first.parquet", 0o100644, native),
        ("last.parquet", 0o100644, last),
    ]);
    publish_history(layout, reference, history, catalog).await
}

async fn native_parquet(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    bytes: &[u8],
) -> (Vec<u8>, PointerCatalog) {
    let scratch = tempfile::tempdir().unwrap();
    let input = scratch.path().join("shard.parquet");
    std::fs::write(&input, bytes).unwrap();
    crate::tests::xet::stage_native_file(layout, &input, scratch.path()).await
}

#[tokio::test(flavor = "multi_thread")]
async fn columnar_lfs_serves_boundaries_profiles_filters_and_exact_counts_without_source_reads() {
    use arrow_array::{Int64Array, RecordBatch, StringArray, TimestampMicrosecondArray};
    use crab_storage::{Store, test_support::CountingObjectStore};
    let counter = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let h = Harness::new_with_store(false, false, Store::new(counter.clone())).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let n = 100_002;
    let batch = RecordBatch::try_from_iter(vec![
        (
            "payment_type",
            Arc::new(Int64Array::from_iter_values((0..n).map(|i| i % 2))) as arrow_array::ArrayRef,
        ),
        (
            "pickup",
            Arc::new(TimestampMicrosecondArray::from_iter_values(0..n)) as arrow_array::ArrayRef,
        ),
        (
            "label",
            Arc::new(StringArray::from_iter_values(
                (0..n).map(|i| if i == 65536 { "Café" } else { "other" }),
            )) as arrow_array::ArrayRef,
        ),
    ])
    .unwrap();
    let mut writer =
        parquet::arrow::ArrowWriter::try_new(Vec::new(), batch.schema(), None).unwrap();
    writer.write(&batch).unwrap();
    let bytes = writer.into_inner().unwrap();
    let oid = Sha256::digest(&bytes).into();
    let pointer = crab_git::LfsPointer {
        oid,
        size: bytes.len() as u64,
        extensions: vec![],
    }
    .serialize();
    crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix)
        .put(&oid, Bytes::from(bytes))
        .await
        .unwrap();
    let history = git::history_with_entries(&[
        (super::MANIFEST, 0o100644, MANIFEST),
        (".gitattributes", 0o100644, b"*.parquet filter=lfs\n"),
        ("first.parquet", 0o100644, &pointer),
        ("last.parquet", 0o100644, &pointer),
    ]);
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        history,
        PointerCatalog::new(),
    )
    .await;
    let root = "/api/repos/team/private/datasets";
    let query = format!("rev={commit}&config=default&split=train");
    let worker = tokio::spawn(super::run(Arc::clone(&h.server)));
    let index = ready(&h, root, &query, &cookie).await;
    assert_eq!(index["columnar"], true);
    assert_eq!(index["rows"], 2 * n);
    let path = crab_lfs::LfsObjectStore::object_path_for_prefix(&repo.config.prefix, &oid);
    counter.block_body_reads_for(&path);
    counter.reset();
    h.server
        .dataset_indexes
        .sharded
        .evict_for_qualification()
        .await;
    let missing = h
        .json(
            &format!("{root}/filter?{query}&column=label&op=eq&value=%22absent%22"),
            &cookie,
        )
        .await;
    assert_eq!(missing["rows"], json!([]));
    // The two identical files share one index. Negative category evidence
    // should require exactly the root and file index on a cold cache.
    let reads = counter
        .requests()
        .iter()
        .filter(|r| r.location.contains("dataset-shards-v1/"))
        .count();
    assert_eq!(reads, 2);
    eprintln!(
        "Pruned columnar filter: {reads} derived reads, {:?}, {} bytes",
        counter.counts(),
        counter.response_bytes()
    );
    h.server
        .dataset_indexes
        .sharded
        .evict_for_qualification()
        .await;
    counter.reset();
    let boundary = h
        .json(
            &format!("{root}/rows?{query}&offset=100001&length=2"),
            &cookie,
        )
        .await;
    assert_eq!(boundary["rows"][0]["row"]["payment_type"], 1);
    assert_eq!(boundary["rows"][1]["row"]["payment_type"], 0);
    assert_eq!(boundary["rows"][1]["row_idx"], n);
    assert_eq!(boundary["next_offset"], n + 1);
    assert!(
        counter
            .requests()
            .iter()
            .filter(|r| r.location.contains("dataset-shards-v1/"))
            .count()
            <= 4
    );
    counter.reset();
    let end = h
        .json(&format!("{root}/rows?{query}&offset=200003"), &cookie)
        .await;
    assert_eq!(end["rows"][0]["row_idx"], 2 * n - 1);
    assert_eq!(end["next_offset"], Value::Null);
    let filter = h
        .json(
            &format!(
                "{root}/filter?{query}&column=payment_type&op=eq&value=0&offset=65535&length=1"
            ),
            &cookie,
        )
        .await;
    assert_eq!(filter["rows"][0]["row_idx"], 65536);
    assert_eq!(
        filter["rows"][0]["row"]["pickup"],
        "1970-01-01T00:00:00.065536"
    );
    let and = encoded_conditions(json!([
        {"column":"payment_type","op":"eq","value":0},
        {"column":"label","op":"eq","value":"Café"},
    ]));
    let matching = h
        .json(
            &format!("{root}/filter?{query}&{and}&offset=65535&length=1"),
            &cookie,
        )
        .await;
    assert_eq!(matching["rows"][0]["row_idx"], 65536);
    let search = h
        .json(
            &format!("{root}/search?{query}&query=CAF%C3%89&offset=65534&length=1"),
            &cookie,
        )
        .await;
    assert_eq!(search["rows"][0]["row_idx"], 65536);
    let profile = h.json(&format!("{root}/profile?{query}"), &cookie).await;
    assert_eq!(profile["columns"][1]["types"]["number"], 2 * n);
    let sql = "SELECT payment_type, count(*) AS trips FROM data GROUP BY payment_type ORDER BY payment_type";
    let url = format!("{root}/sql?{query}&query={}", urlencoding::encode(sql));
    let results = h.json(&url, &cookie).await;
    assert_eq!(
        results["rows"],
        json!([{"payment_type":0,"trips":n},{"payment_type":1,"trips":n}])
    );
    assert!(
        !counter
            .requests()
            .iter()
            .any(|r| r.location.contains("dataset-shards-v1/") || r.location == path.as_ref())
    );
    assert!(
        !h.http
            .get(format!("{}{url}", h.origin))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let invalid = h
        .http
        .get(format!(
            "{}{root}/sql?{query}&query=SELECT+count(*)+FROM+data+WHERE+false",
            h.origin
        ))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    h.close().await;
    worker.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn sharded_lfs_uses_verified_ranges_and_reuses_page_reads() {
    exercise_lfs_inventory(parquet(&[(10, "a"), (20, "b")]), LfsFixture::Small).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "large local fixture with one 640 MiB physical LFS object shared by 16,384 paths"]
async fn sharded_lfs_ten_tib_logical_inventory() {
    let schema = Arc::new(
        parse_message_type("message rows { REQUIRED INT64 id; REQUIRED BINARY text (UTF8); }")
            .unwrap(),
    );
    let props = WriterProperties::builder()
        .set_dictionary_enabled(false)
        .build();
    let mut writer = SerializedFileWriter::new(Vec::new(), schema, Arc::new(props)).unwrap();
    let labels = vec![ByteArray::from(vec![b'a'; 2560]); 8192];
    let ids = (0..8192)
        .map(|i| if i == 8191 { 20 } else { 10 })
        .collect::<Vec<i64>>();
    for _ in 0..32 {
        let mut group = writer.next_row_group().unwrap();
        let mut col = group.next_column().unwrap().unwrap();
        col.typed::<Int64Type>()
            .write_batch(&ids, None, None)
            .unwrap();
        col.close().unwrap();
        let mut col = group.next_column().unwrap().unwrap();
        col.typed::<ByteArrayType>()
            .write_batch(&labels, None, None)
            .unwrap();
        col.close().unwrap();
        group.close().unwrap();
    }
    let body = writer.into_inner().unwrap();
    assert!(body.len() >= 640 << 20);
    exercise_lfs_inventory(body, LfsFixture::Large).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the original January 2016 yellow taxi Parquet file in CRAB_TEST_TAXI_FILE"]
async fn sharded_lfs_wide_taxi_group_uses_projection_for_last_trip_and_payment_counts() {
    let body = std::fs::read(std::env::var_os("CRAB_TEST_TAXI_FILE").unwrap()).unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(&body)),
        "ce6e01b31ec0bae7514e47058e85933ecaf7d75030b024bb368a82f1ebdb2544"
    );
    exercise_lfs_inventory(body, LfsFixture::Taxi).await;
}

#[derive(Clone, Copy, PartialEq)]
enum LfsFixture {
    Small,
    Large,
    Taxi,
}

async fn exercise_lfs_inventory(body: Vec<u8>, fixture: LfsFixture) {
    let (count, rows, expected_ranges, last_value): (usize, u64, usize, &str) = match fixture {
        LfsFixture::Small => (129, 2, 4, "20"),
        LfsFixture::Large => (16_384, 32 * 8192, 2, "20"),
        LfsFixture::Taxi => (1, 10_905_067, 3, "1"),
    };
    use crab_storage::{
        Store,
        test_support::{CountingObjectStore, ObjectReadKind},
    };
    let counter = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let store = Store::new(counter.clone()).with_target_identity([7; 32]);
    let h = Harness::new_with_store(false, false, store).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let size = body.len() as u64;
    let oid = Sha256::digest(&body).into();
    let pointer = crab_git::LfsPointer {
        oid,
        size,
        extensions: vec![],
    }
    .serialize();
    let lfs = crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix);
    lfs.put(&oid, Bytes::from(body)).await.unwrap();
    lfs.verify_size(&oid, size).await.unwrap();
    let mut schema: Value = serde_json::from_slice(SHARDED_SCHEMA).unwrap();
    match fixture {
        LfsFixture::Small => {}
        LfsFixture::Large => {
            schema.as_object_mut().unwrap().remove("equality");
        }
        LfsFixture::Taxi => {
            schema["fields"] = json!([{"id":1,"name":"key","type":"int64","nullable":true,"source":["payment_type"]}]);
        }
    }
    let schema = serde_json::to_vec(&schema).unwrap();
    let paths = (0..count)
        .map(|i| format!("data-{i:05}.parquet"))
        .collect::<Vec<_>>();
    let pages = paths
        .chunks(1024)
        .enumerate()
        .map(|(i, paths)| {
            let shards = paths.iter().map(|p| json!({"path":p})).collect::<Vec<_>>();
            (
                format!("page-{i}.json"),
                serde_json::to_vec(&json!({"version":1,"shards":shards})).unwrap(),
            )
        })
        .collect::<Vec<_>>();
    let names = pages.iter().map(|(name, _)| name).collect::<Vec<_>>();
    let inventory = serde_json::to_vec(&json!({"version":1,"pages":names})).unwrap();
    let file = |body| git::Item::File(0o100644, body);
    let mut entries = vec![
        (super::MANIFEST.as_bytes(), file(SHARDED_MANIFEST)),
        (b"schema.json", file(&schema)),
        (b"inventory.json", file(&inventory)),
        (b".gitattributes", file(b"*.parquet filter=lfs\n")),
    ];
    entries.extend(
        pages
            .iter()
            .map(|(name, page)| (name.as_bytes(), file(page))),
    );
    entries.extend(paths.iter().map(|name| (name.as_bytes(), file(&pointer))));
    let mut builder = git::HistoryBuilder::new();
    let tree = builder.tree(&entries);
    builder.commit(&tree, &[], "Sharded LFS fixture");
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        builder.finish(),
        PointerCatalog::new(),
    )
    .await;
    let root = "/api/repos/team/private/datasets";
    let query = format!("rev={commit}&config=default&split=train");
    let source = lfs.object_path_for(&oid);
    let reads = || {
        counter
            .requests()
            .into_iter()
            .filter(|r| r.location == source.as_ref())
            .map(|r| r.kind)
            .collect::<Vec<_>>()
    };
    request_preparation(&h, root, &query, &cookie)
        .await
        .error_for_status()
        .unwrap();
    counter.reset();
    let started = std::time::Instant::now();
    for _ in 0..count.div_ceil(1024) {
        assert!(super::index::prepare_due(&h.server, &repo).await.unwrap());
    }
    let index = h.json(&format!("{root}/index?{query}"), &cookie).await;
    let total = count as u64 * rows;
    assert_eq!(index["rows"], total, "{index}");
    eprintln!(
        "logical_bytes={} rows={total} prepare={:?} source_reads={:?}",
        size * count as u64,
        started.elapsed(),
        reads()
    );
    if fixture != LfsFixture::Small {
        let prefix = repo
            .layout
            .repo_path(&format!("v2/derived/dataset-shards-v1/{}", repo.id));
        let metadata = repo.store.list_prefix(&prefix).await.unwrap();
        let retained: u64 = metadata.iter().map(|m| m.size).sum();
        eprintln!(
            "derived_objects={} retained_bytes={retained}",
            metadata.len()
        );
        assert!(retained > 0 && retained < size / 100);
    }
    assert!(!reads().contains(&ObjectReadKind::Full));
    assert_eq!(
        reads()
            .iter()
            .filter(|k| **k == ObjectReadKind::Range)
            .count(),
        expected_ranges
    );
    counter.reset();
    h.server
        .dataset_indexes
        .sharded
        .evict_for_qualification()
        .await;
    let url = format!(
        "{root}/rows?{query}&offset={}&length=1&columns=1",
        total - 1
    );
    let started = std::time::Instant::now();
    let get_page = || {
        h.http
            .get(format!("{}{url}", h.origin))
            .header("cookie", &cookie)
            .send()
    };
    let cold = get_page().await.unwrap();
    assert_eq!(cold.status(), reqwest::StatusCode::OK);
    let usage = cold.headers()["crab-dataset-storage"].to_str().unwrap();
    let bytes = usage
        .strip_prefix("get=5, head=1, range=1, bytes=")
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(bytes > 0 && bytes <= counter.response_bytes());
    let page: Value = serde_json::from_slice(&cold.bytes().await.unwrap()).unwrap();
    assert_eq!(
        page["rows"],
        json!([{"row_idx":total-1,"row":{"key":last_value}}])
    );
    assert_eq!(reads(), [ObjectReadKind::Head, ObjectReadKind::Range]);
    let data_reads = || {
        counter
            .requests()
            .into_iter()
            .filter(|r| r.location.contains("dataset-shards-v1/") || r.location.contains("lfs/"))
            .count()
    };
    eprintln!(
        "cold={:?} data_reads={} response_bytes={}",
        started.elapsed(),
        data_reads(),
        counter.response_bytes()
    );
    assert!(data_reads() <= 7);
    counter.reset();
    let warm = get_page().await.unwrap();
    assert_eq!(
        warm.headers()["crab-dataset-storage"],
        "get=0, head=0, range=0, bytes=0"
    );
    let warm: Value = serde_json::from_slice(&warm.bytes().await.unwrap()).unwrap();
    assert_eq!(warm, page);
    eprintln!("warm store reads={:?}", counter.counts());
    if fixture == LfsFixture::Small {
        assert!(counter.counts().heads <= 3);
        assert!(counter.counts().body_requests() <= 3);
    }
    assert_eq!(data_reads(), 0);
    let metrics = h.server.metrics.render(Default::default());
    assert!(metrics.lines().any(
        |line| line.starts_with("crab_dataset_storage_requests_total{")
            && line.contains("stage=\"page\"")
            && line.contains("method=\"range\"")
            && line.ends_with(" 1")
    ));
    let sql = h
        .json(
            &format!("{root}/sql?{query}&query=SELECT+count(*)+AS+n+FROM+data"),
            &cookie,
        )
        .await;
    assert_eq!(sql["rows"], json!([{"n":total}]));
    let profile = h.json(&format!("{root}/profile?{query}"), &cookie).await;
    assert_eq!(profile["rows"], total);
    if fixture == LfsFixture::Large {
        for target in [100_u64 << 30, 1_u64 << 40] {
            let offset = target.div_ceil(size) * rows - 1;
            h.server
                .dataset_indexes
                .sharded
                .evict_for_qualification()
                .await;
            counter.reset();
            let page = h
                .json(
                    &format!("{root}/rows?{query}&offset={offset}&length=1&columns=1"),
                    &cookie,
                )
                .await;
            assert_eq!(page["rows"], json!([{"row_idx":offset,"row":{"key":"20"}}]));
            assert_eq!(reads(), [ObjectReadKind::Head, ObjectReadKind::Range]);
            assert!(data_reads() <= 7);
        }
    } else {
        assert_eq!(profile["columns"][0]["types"]["number"], total);
        let grouped = h
            .json(
                &format!(
                    "{root}/sql?{query}&query=SELECT+key,count(*)+AS+n+FROM+data+GROUP+BY+key"
                ),
                &cookie,
            )
            .await;
        let expected = if fixture == LfsFixture::Taxi {
            json!([{"key":1,"n":7180903},{"key":2,"n":3672469},{"key":3,"n":38285},{"key":4,"n":13409},{"key":5,"n":1}])
        } else {
            json!([{"key":10,"n":count},{"key":20,"n":count}])
        };
        assert_eq!(grouped["rows"], expected);
        let empty = h
            .json(
                &format!("{root}/filter?{query}&column=key&op=eq&value=21"),
                &cookie,
            )
            .await;
        assert_eq!(empty["rows"], json!([]));
        assert!(reads().is_empty());
    }
    if fixture == LfsFixture::Small {
        for (sql, expected) in [
            (
                "SELECT count(*) AS n FROM data WHERE key > 10",
                json!(count),
            ),
            (
                "SELECT SUM(key) AS n FROM data WHERE key <= 10",
                json!(10 * count),
            ),
            ("SELECT MIN(key) AS n FROM data WHERE key != 10", json!(20)),
            ("SELECT MAX(key) AS n FROM data WHERE key < 10", Value::Null),
        ] {
            let url = format!("{root}/sql?{query}&query={}", urlencoding::encode(sql));
            assert_eq!(h.json(&url, &cookie).await["rows"], json!([{"n":expected}]));
        }
        for (op, value) in [("lt", 10), ("gt", 20)] {
            let miss = format!("{root}/filter?{query}&column=key&op={op}&value={value}&columns=1");
            assert_eq!(h.json(&miss, &cookie).await["rows"], json!([]));
        }
        assert!(reads().is_empty());
        for (op, value, first) in [
            ("lt", 20, 0),
            ("le", 10, 0),
            ("ge", 20, 1),
            ("gt", 10, 1),
            ("ne", 10, 1),
        ] {
            let url = format!(
                "{root}/filter?{query}&column=key&op={op}&value={value}&columns=2&length=1"
            );
            let response = h.json(&url, &cookie).await;
            assert_eq!(response["rows"][0]["row_idx"], first, "{op}");
        }
        let filtered = format!("{root}/filter?{query}&column=key&op=eq&value=20&columns=1");
        let first = h.json(&filtered, &cookie).await;
        let last = first["rows"].as_array().unwrap().last().unwrap()["row_idx"]
            .as_u64()
            .unwrap();
        assert!(first["next_offset"].as_u64().unwrap() > last);
        let token = first["next_cursor"].as_str().unwrap();
        let invalid = h
            .http
            .get(format!(
                "{}{}&cursor={token}",
                h.origin,
                filtered.replace("op=eq", "op=ge")
            ))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(invalid.status(), reqwest::StatusCode::BAD_REQUEST);
        let second = h.json(&format!("{filtered}&cursor={token}"), &cookie).await;
        assert_eq!(second["rows"][0]["row_idx"], last + 2);
    }
    h.server
        .dataset_indexes
        .sharded
        .evict_for_qualification()
        .await;
    counter.reset();
    let invalid = h
        .http
        .get(format!("{}{url}", h.origin))
        .send()
        .await
        .unwrap();
    assert!(!invalid.status().is_success());
    assert_eq!(data_reads(), 0);
    if fixture == LfsFixture::Small {
        repo.store
            .put_overwrite(&source, Bytes::from(vec![0; size as usize]))
            .await
            .unwrap();
        counter.reset();
        let response = h
            .http
            .get(format!("{}{url}", h.origin))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(reads(), [ObjectReadKind::Head]);
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn new_revision_reuses_verified_pages_and_invalidates_only_changed_inputs() {
    use crab_storage::{Store, test_support::CountingObjectStore};
    let count = 48;
    let counter = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let h = Harness::new_with_store(false, false, Store::new(counter.clone())).await;
    h.initialize_directory().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let cookie = h.login().await;
    let mut files: Vec<_> = (0..count)
        .map(|i| (format!("p-{i}.parquet"), parquet(&[(i, "row")])))
        .collect();
    let inventory=serde_json::to_vec(&json!({"version":1,"shards":files.iter().map(|(path,_)|json!({"path":path})).collect::<Vec<_>>()})).unwrap();
    let root = "/api/repos/team/private/datasets";
    for (stage, last) in [("main", 47), ("readme", 47), ("changed", 49)] {
        if stage == "changed" {
            files.last_mut().unwrap().1 = parquet(&[(last, "new")]);
        }
        let mut entries = vec![
            (super::MANIFEST, 0o100644, SHARDED_MANIFEST),
            ("schema.json", 0o100644, SHARDED_SCHEMA),
            (
                "inventory.json",
                0o100644,
                br#"{"version":1,"pages":["page.json"]}"#.as_slice(),
            ),
            ("page.json", 0o100644, inventory.as_slice()),
            ("README.md", 0o100644, stage.as_bytes()),
        ];
        entries.extend(
            files
                .iter()
                .map(|(name, body)| (name.as_str(), 0o100644, body.as_slice())),
        );
        let commit = publish_history(
            &repo.layout,
            &format!("refs/heads/{stage}"),
            git::history_with_entries(&entries),
            PointerCatalog::new(),
        )
        .await;
        repo.invalidate().await;
        let query = format!("rev={commit}&config=default&split=train");
        request_preparation(&h, root, &query, &cookie)
            .await
            .error_for_status()
            .unwrap();
        h.server
            .dataset_indexes
            .sharded
            .evict_for_qualification()
            .await;
        counter.reset();
        assert!(super::index::prepare_due(&h.server, &repo).await.unwrap());
        let reads = counter
            .requests()
            .into_iter()
            .filter(|r| r.location.contains("dataset-shards-v1/"))
            .count();
        eprintln!("{stage} dataset reads={reads}");
        if stage == "readme" {
            assert_eq!(reads, 5);
        } else if stage == "changed" {
            assert!(reads <= 35);
        }
        let rows = h
            .json(
                &format!("{root}/rows?{query}&offset=47&length=1&columns=1"),
                &cookie,
            )
            .await;
        assert_eq!(rows["rows"][0]["row"]["key"], last.to_string());
        let sql = h
            .json(
                &format!("{root}/sql?{query}&query=SELECT+MAX(key)+AS+n+FROM+data"),
                &cookie,
            )
            .await;
        assert_eq!(sql["rows"], json!([{"n":last}]));
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn replica_verifies_distinct_lfs_shards_before_ordered_publication() {
    replica_fixture(false).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "build the debug crab-server binary first"]
async fn sql_projects_and_prunes_distributed_lfs_shards() {
    replica_fixture(true).await
}

async fn replica_fixture(query_worker: bool) {
    use crate::cells::repository::dataset_jobs::Due;
    use crab_storage::{Store, test_support::CountingObjectStore};
    use object_store::throttle::ThrottledStore;
    use std::time::Duration;
    let origin = Arc::new(ThrottledStore::new(
        object_store::memory::InMemory::new(),
        Default::default(),
    ));
    let counter = Arc::new(CountingObjectStore::new(origin.clone()));
    let store = Store::new(counter.clone()).with_target_identity([7; 32]);
    let h = Harness::new_with_store(false, false, store.clone()).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let name = ("team".to_string(), "private".to_string());
    let repo = h.server.repositories.get(&name).unwrap();
    let mut replica = crate::server::Server::for_test(
        std::collections::BTreeMap::from([(name, repo.clone())]).into(),
        store,
        4,
    );
    replica.cells = h.server.cells();
    let lfs = crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix);
    let mut sources = std::collections::HashSet::new();
    let mut files = Vec::new();
    for i in 0..12 {
        let body = parquet(&[(i * 2, "even"), (i * 2 + 1, "odd")]);
        let size = body.len() as u64;
        let oid = Sha256::digest(&body).into();
        lfs.put(&oid, Bytes::from(body)).await.unwrap();
        lfs.verify_size(&oid, size).await.unwrap();
        sources.insert(lfs.object_path_for(&oid).to_string());
        let pointer = crab_git::LfsPointer {
            oid,
            size,
            extensions: vec![],
        }
        .serialize();
        files.push((format!("part-{i}.parquet"), pointer));
    }
    let inventory = serde_json::to_vec(&json!({"version":1,"shards":files.iter().map(|(path,_)|json!({"path":path})).collect::<Vec<_>>()})).unwrap();
    let mut entries = vec![
        (super::MANIFEST, 0o100644, SHARDED_MANIFEST),
        ("schema.json", 0o100644, SHARDED_SCHEMA),
        (
            "inventory.json",
            0o100644,
            br#"{"version":1,"pages":["page.json"]}"#.as_slice(),
        ),
        ("page.json", 0o100644, &inventory),
        (".gitattributes", 0o100644, b"*.parquet filter=lfs\n"),
    ];
    entries.extend(
        files
            .iter()
            .map(|(name, body)| (name.as_str(), 0o100644, body.as_slice())),
    );
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        git::history_with_entries(&entries),
        PointerCatalog::new(),
    )
    .await;
    let root = "/api/repos/team/private/datasets";
    let query = format!("rev={commit}&config=default&split=train");
    request_preparation(&h, root, &query, &cookie)
        .await
        .error_for_status()
        .unwrap();
    let cell = crate::app::repository_cell(&replica, &repo).unwrap();
    let scope = super::index::scope(&repo);
    let helper = async {
        loop {
            let work = cell
                .client
                .query::<Due>(cell.target, None, scope)
                .await
                .unwrap()
                .output;
            if let Some(offer) = work.and_then(|w| w.offer) {
                assert_eq!(
                    offer
                        .batches
                        .iter()
                        .map(|(_, paths)| paths.len())
                        .collect::<Vec<_>>(),
                    [4, 4]
                );
                return super::index::prepare_due(&replica, &repo).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    // Keep the coordinator busy while the second scheduler discovers its offer.
    origin.config_mut(|c| c.wait_put_per_call = Duration::from_millis(15));
    counter.reset();
    let (published, assisted) = tokio::join!(
        super::index::prepare_due(&h.server, &repo),
        tokio::time::timeout(Duration::from_secs(10), helper)
    );
    origin.config_mut(|c| c.wait_put_per_call = Duration::ZERO);
    assert!(published.unwrap() && assisted.unwrap());
    let reads = || {
        use crab_storage::test_support::ObjectReadKind;
        let mut heads = 0;
        let mut ranges = 0;
        for request in counter
            .requests()
            .iter()
            .filter(|r| sources.contains(&r.location))
        {
            match request.kind {
                ObjectReadKind::Head => heads += 1,
                ObjectReadKind::Range => ranges += 1,
                ObjectReadKind::Full => panic!("unexpected whole-file read"),
            }
        }
        (heads, ranges)
    };
    eprintln!(
        "12 distinct LFS files, two workers, source (heads,ranges)={:?}",
        reads()
    );
    assert_eq!(reads(), (12, 48));
    let rows = h
        .json(
            &format!("{root}/rows?{query}&offset=11&length=2&columns=1"),
            &cookie,
        )
        .await;
    assert_eq!(rows["rows"][0]["row"]["key"], "11");
    assert_eq!(rows["rows"][1]["row"]["key"], "12");
    if query_worker {
        let url = |sql: &str| format!("{root}/sql?{query}&query={}", urlencoding::encode(sql));
        for (sql, expected, requests) in [
            (
                "SELECT label, AVG(key) AS mean FROM data WHERE key < 16 GROUP BY label ORDER BY label",
                json!([{"label":"even","mean":7.0},{"label":"odd","mean":8.0}]),
                (8, 16),
            ),
            (
                "SELECT label, key + 1 AS next_key, description FROM data WHERE key BETWEEN 21 AND 22 AND label = 'odd' ORDER BY key DESC LIMIT 5",
                json!([{"label":"odd","next_key":"22","description":null}]),
                (2, 2),
            ),
            (
                "SELECT label, AVG(key) AS mean, SUM(key) AS total FROM data WHERE key IN (2, 21) GROUP BY label ORDER BY label",
                json!([{"label":"even","mean":2.0,"total":"2"},{"label":"odd","mean":21.0,"total":"21"}]),
                (2, 2),
            ),
            (
                "SELECT label FROM data WHERE key > 100 ORDER BY label",
                json!([]),
                (0, 0),
            ),
            (
                "SELECT label FROM data LIMIT 1",
                json!([{"label":"even"}]),
                (1, 1),
            ),
            ("SELECT count(*) AS n FROM data", json!([{"n":24}]), (0, 0)),
        ] {
            h.server
                .dataset_indexes
                .sharded
                .evict_for_qualification()
                .await;
            counter.reset();
            let result = h.json(&url(sql), &cookie).await;
            eprintln!(
                "SQL {sql} source (heads,ranges)={:?} result={result}",
                reads()
            );
            assert_eq!(result["rows"], expected, "{sql}");
            assert_eq!(reads(), requests, "{sql}");
        }
        let ordered = url("SELECT key FROM data ORDER BY key DESC LIMIT 2");
        h.server
            .dataset_indexes
            .sharded
            .evict_for_qualification()
            .await;
        counter.reset();
        let result = h.json(&format!("{ordered}&scan=full"), &cookie).await;
        assert_eq!(result["rows"], json!([{"key":"23"},{"key":"22"}]));
        assert_eq!(reads(), (12, 24));

        for sql in [
            "SELECT label FROM data ORDER BY label",
            "SELECT * FROM other",
            "DELETE FROM data",
            "SELECT * FROM data; SELECT * FROM data",
        ] {
            let response = h
                .http
                .get(format!("{}{}", h.origin, url(sql)))
                .header("cookie", &cookie)
                .send()
                .await
                .unwrap();
            assert!(
                response.status().is_client_error(),
                "{sql} {}",
                response.status()
            );
        }
    }
    h.close().await;
}

fn encoded_conditions(conditions: Value) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair("conditions", &conditions.to_string())
        .finish()
}

#[tokio::test(flavor = "multi_thread")]
async fn imported_manifest_takes_priority_over_upstream_readme_mappings() {
    let h = Harness::new(false).await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let history = git::history_with_entries(&[
        (super::MANIFEST, 0o100644, MANIFEST),
        (
            "README.md",
            0o100644,
            b"---\nconfigs:\n- config_name: upstream\n  data_files: original/*.parquet\n---\n",
        ),
        (
            "huggingface-source.json",
            0o100644,
            br#"{"dataset":"team/reviews"}"#,
        ),
    ]);
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        history,
        PointerCatalog::new(),
    )
    .await;
    let cookie = h.login().await;
    let splits = h
        .json(
            &format!("/api/repos/team/private/datasets/splits?rev={commit}"),
            &cookie,
        )
        .await;
    assert_eq!(splits["definition"], "manifest");
    assert_eq!(splits["imported"], true);
    assert_eq!(splits["splits"][0]["config"], "default");
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn split_summaries_page_private_jobs_without_probing_missing_receipts() {
    use crate::tests::auth_state::DelayedAuth;
    use crab_storage::{Store, test_support::CountingObjectStore};

    let counter = Arc::new(CountingObjectStore::new(Arc::new(DelayedAuth::default())));
    let h = Harness::new_with_store(false, false, Store::new(counter.clone())).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let limit = super::dataset_jobs::SUMMARY_LIMIT;
    let splits = (0..=limit)
        .map(|i| json!({"name": format!("s{i}"), "files":["data.jsonl"]}))
        .collect::<Vec<_>>();
    let manifest =
        json!({"version":1, "configurations":[{"name":"default", "splits":splits}]}).to_string();
    let history = git::history_with_entries(&[
        (super::MANIFEST, 0o100644, manifest.as_bytes()),
        ("data.jsonl", 0o100644, b"{\"id\":1}\n"),
    ]);
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        history,
        PointerCatalog::new(),
    )
    .await;
    let root = "/api/repos/team/private/datasets";
    let url = format!("{root}/splits?rev={commit}&summary_offset=");
    let denied = h
        .http
        .get(format!("{}{url}0", h.origin))
        .send()
        .await
        .unwrap();
    assert!(denied.status().is_client_error());
    let params = format!("rev={commit}&config=default&split=s0");
    request_preparation(&h, root, &params, &cookie)
        .await
        .error_for_status()
        .unwrap();
    counter.reset();
    let first = h.json(&format!("{url}0"), &cookie).await;
    assert_eq!(first["commit"], commit.to_string());
    assert_eq!(first["summaries"].as_array().unwrap().len(), limit);
    assert_eq!(first["summaries"][0]["state"], "queued");
    assert_eq!(
        first["summaries"][1],
        json!({"state":null, "rows":null, "converted_bytes":null, "config":"default", "split":"s1"})
    );
    let last = h.json(&format!("{url}{limit}"), &cookie).await;
    assert_eq!(last["summaries"].as_array().unwrap().len(), 1);
    assert_eq!(last["summaries"][0]["split"], format!("s{limit}"));
    assert!(
        counter
            .requests()
            .iter()
            .all(|request| !request.location.ends_with("ready.json"))
    );
    let worker = tokio::spawn(super::run(h.server.clone()));
    let index = ready(&h, root, &params, &cookie).await;
    let done = h.json(&format!("{url}0"), &cookie).await;
    assert_eq!(
        done["summaries"][0],
        json!({"state":"ready","rows":1,"converted_bytes":index["converted_bytes"],"config":"default","split":"s0"})
    );
    worker.abort();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn layout_prepares_without_a_manifest_and_sorts_filtered_source_ordinals() {
    let h = Harness::new(false).await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let history = git::history_with_entries(&[
        (
            "train-00001-of-00002.parquet",
            0o100644,
            &parquet(&[(8, "A"), (10, "B")]),
        ),
        (
            "train-00000-of-00002.parquet",
            0o100644,
            &parquet(&[(2, "A"), (9, "A")]),
        ),
        ("dev.jsonl", 0o100644, b"{\"id\":1}\n"),
        ("package.json", 0o100644, b"{}"),
        ("unrelated.parquet", 0o100644, b"unrelated"),
    ]);
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        history,
        PointerCatalog::new(),
    )
    .await;
    let cookie = h.login().await;
    let root = "/api/repos/team/private/datasets";
    let data = h
        .json(&format!("{root}/splits?rev={commit}"), &cookie)
        .await;
    assert_eq!(data["definition"], "layout");
    assert_eq!(
        data["splits"][0]["files"],
        json!([
            "train-00000-of-00002.parquet",
            "train-00001-of-00002.parquet"
        ])
    );
    assert_eq!(data["splits"][1]["split"], "validation");
    let worker = tokio::spawn(super::run(h.server.clone()));
    let params = format!("rev={commit}&config=default&split=train");
    ready(&h, root, &params, &cookie).await;
    let conditions = json!([
        {"column":"id","op":"ge","value":3},
        {"column":"text","op":"eq","value":"A"},
    ]);
    let encoded = encoded_conditions(conditions);
    let filter = format!("{root}/filter?{params}&{encoded}&sort=id&descending=false&length=1");
    let first = h.json(&filter, &cookie).await;
    assert_eq!(
        first["rows"],
        json!([{"row_idx":2,"row":{"id":8,"text":"A"}}])
    );
    assert_eq!(first["next_offset"], 1);
    let second = h.json(&format!("{filter}&offset=1"), &cookie).await;
    assert_eq!(second["rows"][0]["row_idx"], 1);
    assert_eq!(second["next_offset"], Value::Null);
    worker.abort();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn card_builder_options_type_conversions_and_unsupported_keys_are_named() {
    let h = Harness::new(false).await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let card = b"---\nconfigs:\n- config_name: typed\n  data_files: typed.jsonl\n  features:\n  - name: id\n    dtype: int32\n  - name: label\n    dtype: string\n- config_name: tuned\n  data_files: tuned.csv\n  num_proc: 4\n- config_name: native\n  data_files: native.parquet\n  features:\n  - name: id\n    dtype: int32\n---\n";
    let history = git::history_with_entries(&[
        ("README.md", 0o100644, card),
        (
            "typed.jsonl",
            0o100644,
            b"{\"id\":1,\"label\":\"a\"}\n{\"id\":2,\"label\":\"b\"}\n",
        ),
        ("tuned.csv", 0o100644, b"id,label\n1,a\n"),
        ("native.parquet", 0o100644, &parquet(&[(1, "one")])),
    ]);
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        history,
        PointerCatalog::new(),
    )
    .await;
    let cookie = h.login().await;
    let root = "/api/repos/team/private/datasets";
    let splits = h
        .json(&format!("{root}/splits?rev={commit}"), &cookie)
        .await;
    assert_eq!(splits["splits"][1]["config"], "tuned");
    assert_eq!(splits["splits"][1]["viewer"], false);
    assert_eq!(splits["splits"][2]["viewer"], false);
    let native = format!("rev={commit}&config=native&split=train");
    let response = request_preparation(&h, root, &native, &cookie).await;
    assert_eq!(response.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        response.json::<Value>().await.unwrap()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("`features`")
    );
    let tuned = format!("rev={commit}&config=tuned&split=train");
    let rejected = request_preparation(&h, root, &tuned, &cookie).await;
    assert_eq!(rejected.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    let error = rejected.json::<Value>().await.unwrap();
    assert_eq!(error["error"]["code"], "dataset_capability_unavailable");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("`num_proc`")
    );
    let worker = tokio::spawn(super::run(Arc::clone(&h.server)));
    let typed = format!("rev={commit}&config=typed&split=train");
    assert_eq!(ready(&h, root, &typed, &cookie).await["rows"], 2);
    let export = h
        .http
        .get(format!("{}{root}/parquet?{typed}", h.origin))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let schema = parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(export)
        .unwrap()
        .schema()
        .clone();
    assert_eq!(
        schema.field_with_name("id").unwrap().data_type(),
        &arrow_schema::DataType::Int32
    );
    worker.abort();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn server_review_counts_reordered_rows_and_duplicates_beyond_browser_limit() {
    use crab_storage::test_support::CountingObjectStore;
    let counter = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let h = Harness::new_with_store(false, false, crab_storage::Store::new(counter.clone())).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let worker = tokio::spawn(super::run(h.server.clone()));
    let root = "/api/repos/team/private/datasets";
    let mut commits = Vec::new();
    for head in [false, true] {
        let content = (0..10002_u64)
            .map(|i| {
                let id = if head { 10002 - i } else { i };
                format!(
                    "{}\n",
                    json!({"id":9007199254740992_u64+id,"value":if head&&id==1{2}else{1},"sample":[{"note":"private"}]})
                )
            })
            .collect::<String>();
        let commit = publish_history(
            &repo.layout,
            if head {
                "refs/heads/topic"
            } else {
                "refs/heads/main"
            },
            git::history_with_entries(&[("train.jsonl", 0o100644, content.as_bytes())]),
            PointerCatalog::new(),
        )
        .await;
        // Direct fixture publication bypasses the server's Git write invalidation.
        repo.invalidate().await;
        ready(
            &h,
            root,
            &format!("rev={commit}&config=default&split=train"),
            &cookie,
        )
        .await;
        commits.push(commit);
    }
    let query = format!(
        "{root}/review?rev={}&config=default&split=train",
        commits[1]
    );
    counter.reset();
    let compare = h
        .json(
            &format!("{query}&base={}&keys=%5B%22id%22%5D", commits[0]),
            &cookie,
        )
        .await;
    assert_eq!(
        compare["result"]["counts"],
        json!({"added":1,"removed":1,"modified":1,"unchanged":10000})
    );
    assert_eq!(
        compare["result"]["examples"][1],
        json!({"kind":"modified","base":2,"head":10002})
    );
    let downloads = counter
        .requests()
        .iter()
        .filter(|r| r.location.contains("dataset-index-v2/"))
        .count();
    assert!(downloads <= 2, "At most one index per revision");
    eprintln!(
        "Keyed comparison: {downloads} index reads, {:?}, {} response bytes",
        counter.counts(),
        counter.response_bytes()
    );
    let duplicates = h
        .json(&format!("{query}&keys=%5B%22value%22%5D"), &cookie)
        .await;
    assert_eq!(duplicates["result"]["duplicates"], 10000);
    assert_eq!(
        duplicates["result"]["examples"].as_array().unwrap().len(),
        20
    );
    counter.reset();
    let detailed = h
        .json(&format!("{query}&keys=%5B%5D&detailed=true"), &cookie)
        .await;
    assert_eq!(detailed["rows"], 10002);
    assert_eq!(detailed["commit"], commits[1]);
    assert_eq!(
        detailed["result"],
        json!({
            "counts":{},
            "shapes":[["sample",null,"note","text"],["sample",null,"object"]]
        })
    );
    let reads = counter
        .requests()
        .iter()
        .filter(|r| r.location.contains("dataset-index-v2/"))
        .count();
    assert!(
        reads <= 2,
        "At most one profile and one index per monitoring scan"
    );
    eprintln!(
        "Detailed monitoring: {reads} index reads, {:?}, {} response bytes",
        counter.counts(),
        counter.response_bytes()
    );
    for key in ["value", "missing"] {
        let response = h
            .http
            .get(format!(
                "{}{query}&base={}&keys=%5B%22{key}%22%5D",
                h.origin, commits[0]
            ))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    }
    h.close().await;
    worker.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn nested_fields_export_source_rows_and_revocation_blocks_downloads() {
    use crab_storage::test_support::CountingObjectStore;
    use reqwest::{Method, StatusCode};
    let counter = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let h = Harness::new_with_store(false, false, crab_storage::Store::new(counter.clone())).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let body = b"{\"meta\":{\"lang\":\"en\"}}\n{\"meta\":{\"lang\":\"fr\"}}\n";
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        git::history_with_entries(&[("train.jsonl", 0o100644, body)]),
        PointerCatalog::new(),
    )
    .await;
    let root = "/api/repos/team/private/datasets";
    let params = format!("rev={commit}&config=default&split=train");
    let worker = tokio::spawn(super::run(h.server.clone()));
    ready(&h, root, &params, &cookie).await;
    let rows = h
        .json(
            &format!("{root}/filter?{params}&column=%2Fmeta%2Flang&op=eq&value=%22fr%22"),
            &cookie,
        )
        .await;
    assert_eq!(
        rows["rows"],
        json!([{"row_idx":1,"row":{"meta":{"lang":"fr"}}}])
    );
    let request = json!({"request_id":uuid::Uuid::now_v7(),"rev":commit,"config":"default","split":"train","offset":1,"count":1});
    let exports = format!("{root}/exports");
    counter.reset();
    let res = h
        .write(Method::POST, &exports, &cookie, request.clone())
        .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let id = res.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let download = format!("{exports}/{id}");
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let response = h.json(&exports, &cookie).await;
            match response["items"][0]["state"].as_str() {
                Some("ready") => break,
                Some("queued" | "running") => {
                    tokio::time::sleep(std::time::Duration::from_millis(60)).await
                }
                _ => panic!("unexpected export state: {response}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        h.write(Method::POST, &exports, &cookie, request)
            .await
            .status(),
        StatusCode::ACCEPTED
    );
    let response = h.write(Method::POST, &download, &cookie, json!({})).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.text().await.unwrap(),
        "{\"meta\":{\"lang\":\"fr\"}}\n"
    );
    assert_eq!(h.json(&exports, &cookie).await["items"][0]["releases"], 1);
    assert_eq!(
        counter
            .requests()
            .iter()
            .filter(|r| r.location.contains("dataset-exports-v1/"))
            .count(),
        1
    );
    eprintln!(
        "One export: {:?}, {} PUTs, {} response bytes",
        counter.counts(),
        counter.put_requests(),
        counter.response_bytes()
    );
    assert_eq!(
        h.write(Method::DELETE, &download, &cookie, json!({}))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        h.write(Method::POST, &download, &cookie, json!({}))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    h.close().await;
    worker.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn selected_shard_categories_skip_unrelated_shards_and_keep_display_names() {
    use crab_storage::test_support::CountingObjectStore;
    let counter = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let h = Harness::new_with_store(false, false, crab_storage::Store::new(counter.clone())).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let mut schema = serde_json::from_slice::<Value>(SHARDED_SCHEMA).unwrap();
    schema["profile"] = json!([2]);
    let entries = git::history_with_entries(&[
        (super::MANIFEST, 0o100644, SHARDED_MANIFEST),
        (
            "schema.json",
            0o100644,
            &serde_json::to_vec(&schema).unwrap(),
        ),
        (
            "inventory.json",
            0o100644,
            br#"{"version":1,"pages":["page.json"]}"#,
        ),
        (
            "page.json",
            0o100644,
            br#"{"version":1,"shards":[{"path":"a.parquet"},{"path":"b.parquet"}]}"#,
        ),
        ("a.parquet", 0o100644, &parquet(&[(1, "A"), (2, "A")])),
        ("b.parquet", 0o100644, &parquet(&[(3, "B")])),
    ]);
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        entries,
        PointerCatalog::new(),
    )
    .await;
    let root = "/api/repos/team/private/datasets";
    let params = format!("rev={commit}&config=default&split=train");
    let worker = tokio::spawn(super::run(h.server.clone()));
    let status = ready(&h, root, &params, &cookie).await;
    assert_eq!(status["columns"][1]["indexed"], true);
    let profile = h.json(&format!("{root}/profile?{params}"), &cookie).await;
    assert_eq!(
        profile["columns"][1]["categories"][0],
        json!({"value":"A","count":2})
    );
    h.server
        .dataset_indexes
        .sharded
        .evict_for_qualification()
        .await;
    counter.reset();
    let empty = h
        .json(
            &format!("{root}/filter?{params}&column=label&op=eq&value=%22Z%22&columns=1"),
            &cookie,
        )
        .await;
    assert_eq!(empty["rows"], json!([]));
    let requests = counter
        .requests()
        .iter()
        .filter(|r| r.location.contains("dataset-shards-v1/"))
        .count();
    eprintln!(
        "Pruned sharded filter: {requests} derived reads, {:?}, {} bytes",
        counter.counts(),
        counter.response_bytes()
    );
    assert_eq!(requests, 2);
    let matched = h
        .json(
            &format!("{root}/filter?{params}&column=label&op=eq&value=%22B%22&columns=1"),
            &cookie,
        )
        .await;
    assert_eq!(matched["rows"], json!([{"row_idx":2,"row":{"key":"3"}}]));
    h.close().await;
    worker.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn background_exports_keep_all_sorted_matches_and_exact_ids() {
    use crab_storage::test_support::CountingObjectStore;
    use reqwest::{Method, StatusCode};
    let counter = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let h = Harness::new_with_store(false, false, crab_storage::Store::new(counter.clone())).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let start = 9_007_199_254_740_993_u64;
    let body = (0..10_003)
        .map(|i| format!("{}\n", json!({"id":start+i,"label":"=test"})))
        .collect::<String>();
    let commit = publish_history(
        &repo.layout,
        "refs/heads/main",
        git::history_with_entries(&[("train.jsonl", 0o100644, body.as_bytes())]),
        PointerCatalog::new(),
    )
    .await;
    let root = "/api/repos/team/private/datasets";
    let worker = tokio::spawn(super::run(h.server.clone()));
    ready(
        &h,
        root,
        &format!("rev={commit}&config=default&split=train"),
        &cookie,
    )
    .await;
    let exports = format!("{root}/exports");
    let request = |view: Value| json!({"request_id":uuid::Uuid::now_v7(),"rev":commit,"config":"default","split":"train","view":view});
    let invalid = request(json!({"format":"csv","conditions":"[]","query":"test"}));
    assert!(
        h.write(Method::POST, &exports, &cookie, invalid)
            .await
            .status()
            .is_client_error()
    );
    let conditions=json!([{"column":"id","op":"gt","value":start},{"column":"id","op":"lt","value":start+10002}]).to_string();
    for format in ["jsonl", "csv", "parquet"] {
        let plan =
            request(json!({"format":format,"conditions":conditions,"sort":"id","descending":true}));
        counter.reset();
        let res = h.write(Method::POST, &exports, &cookie, plan.clone()).await;
        assert_eq!(res.status(), StatusCode::ACCEPTED);
        let url = format!("{exports}/{}", plan["request_id"].as_str().unwrap());
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            loop {
                let history = h.json(&exports, &cookie).await;
                let job = &history["items"][0];
                match job["state"].as_str() {
                    Some("ready") => {
                        assert_eq!(job["matched"], 10001);
                        assert_eq!(job["format"], format);
                        assert!(job.get("conditions").is_none());
                        break;
                    }
                    Some("queued" | "running") => {
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await
                    }
                    _ => panic!("unexpected job: {job}"),
                }
            }
        })
        .await
        .unwrap();
        let response = h.write(Method::POST, &url, &cookie, json!({})).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.bytes().await.unwrap();
        let ids: Vec<u64> = match format {
            "jsonl" => std::str::from_utf8(&bytes)
                .unwrap()
                .lines()
                .map(|s| {
                    serde_json::from_str::<Value>(s).unwrap()["id"]
                        .as_u64()
                        .unwrap()
                })
                .collect(),
            "csv" => csv::Reader::from_reader(bytes.as_ref())
                .records()
                .map(|r| {
                    let r = r.unwrap();
                    assert_eq!(&r[1], "'=test");
                    r[0].parse().unwrap()
                })
                .collect(),
            _ => {
                use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
                ParquetRecordBatchReaderBuilder::try_new(bytes)
                    .unwrap()
                    .build()
                    .unwrap()
                    .flat_map(|batch| {
                        let batch = batch.unwrap();
                        let col = batch
                            .column_by_name("id")
                            .unwrap()
                            .as_any()
                            .downcast_ref::<arrow_array::Int64Array>()
                            .unwrap();
                        col.values().iter().map(|&id| id as u64).collect::<Vec<_>>()
                    })
                    .collect()
            }
        };
        assert_eq!(ids.len(), 10001);
        assert!(ids.into_iter().eq((start + 1..=start + 10001).rev()));
        assert_eq!(
            counter
                .requests()
                .iter()
                .filter(|r| r.location.contains("dataset-exports-v1/"))
                .count(),
            1
        );
        eprintln!(
            "{format} export: {:?}, {} PUTs, {} response bytes",
            counter.counts(),
            counter.put_requests(),
            counter.response_bytes()
        );
        assert_eq!(
            h.write(Method::DELETE, &url, &cookie, json!({}))
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            h.write(Method::POST, &url, &cookie, json!({}))
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    h.close().await;
    worker.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn partitioned_exports_share_one_schema_across_disjoint_source_fields() {
    use reqwest::{Method, StatusCode};
    let h = Harness::new_with_store(
        false,
        false,
        crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new())),
    )
    .await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let mut body = "{\"early\":\"=hello\",\"value\":9007199254740993}\n".repeat(50_000);
    body.push_str("{\"/literal/id\":\"real\",\"late\":true,\"value\":{\"nested\":1}}\n");
    let rev = publish_history(
        &repo.layout,
        "refs/heads/main",
        git::history_with_entries(&[("train.jsonl", 0o100644, body.as_bytes())]),
        PointerCatalog::new(),
    )
    .await;
    let worker = tokio::spawn(super::run(h.server.clone()));
    let root = "/api/repos/team/private/datasets";
    ready(
        &h,
        root,
        &format!("rev={rev}&config=default&split=train"),
        &cookie,
    )
    .await;
    let path = format!("{root}/exports");
    for format in ["csv", "parquet"] {
        let id = uuid::Uuid::now_v7();
        let request = json!({"request_id":id,"rev":rev,"config":"default","split":"train","view":{"partitioned":true,"format":format}});
        assert_eq!(
            h.write(Method::POST, &path, &cookie, request)
                .await
                .status(),
            StatusCode::ACCEPTED
        );
        tokio::time::timeout(std::time::Duration::from_secs(120), async {
            loop {
                let history = h.json(&path, &cookie).await;
                let job = &history["items"][0];
                match job["state"].as_str() {
                    Some("ready") => {
                        assert_eq!(job["parts"].as_array().unwrap().len(), 2);
                        break;
                    }
                    Some("queued" | "running") => {
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await
                    }
                    _ => panic!("unexpected export {job}"),
                }
            }
        })
        .await
        .unwrap();
        let mut first_schema = None;
        for part in 1..=2 {
            let response = h
                .write(
                    Method::POST,
                    &format!("{path}/{id}?part={part}"),
                    &cookie,
                    json!({}),
                )
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response.bytes().await.unwrap();
            if format == "csv" {
                let mut csv = csv::Reader::from_reader(bytes.as_ref());
                assert_eq!(
                    csv.headers().unwrap().iter().collect::<Vec<_>>(),
                    ["/literal/id", "early", "late", "value"]
                );
                let first = csv.records().next().unwrap().unwrap();
                let expected = if part == 1 {
                    ["", "'=hello", "", "9007199254740993"]
                } else {
                    ["real", "", "true", r#"{"nested":1}"#]
                };
                assert_eq!(first.iter().collect::<Vec<_>>(), expected);
            } else {
                let file = SerializedFileReader::new(bytes).unwrap();
                let schema = file.metadata().file_metadata().schema();
                assert_eq!(first_schema.get_or_insert_with(|| schema.clone()), schema);
                let row = file
                    .get_row_iter(None)
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .to_json_value();
                assert_eq!(
                    row["early"],
                    if part == 1 {
                        json!("=hello")
                    } else {
                        Value::Null
                    }
                );
                assert_eq!(
                    row["late"],
                    if part == 2 { json!(true) } else { Value::Null }
                );
                assert!(row.get("/value/nested").is_none());
                assert_eq!(
                    row["/literal/id"],
                    if part == 1 {
                        Value::Null
                    } else {
                        json!("real")
                    }
                );
                let value: Value = serde_json::from_str(row["value"].as_str().unwrap()).unwrap();
                assert_eq!(
                    value,
                    if part == 1 {
                        json!(9_007_199_254_740_993i64)
                    } else {
                        json!({"nested":1})
                    }
                );
            }
        }
    }
    h.close().await;
    worker.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn partitioned_export_reads_over_100k_matches_and_64_mib_in_source_order() {
    use crab_storage::test_support::CountingObjectStore;
    use reqwest::{Method, StatusCode};
    let counter = Arc::new(CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let h = Harness::new_with_store(false, false, crab_storage::Store::new(counter.clone())).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let shard = |start: i64| {
        let schema = Arc::new(
            parse_message_type("message rows { REQUIRED INT64 id; REQUIRED BINARY text (UTF8); }")
                .unwrap(),
        );
        let mut writer = SerializedFileWriter::new(
            Vec::new(),
            schema,
            Arc::new(WriterProperties::builder().build()),
        )
        .unwrap();
        for chunk in (start..start + 50_001).collect::<Vec<_>>().chunks(1000) {
            let mut group = writer.next_row_group().unwrap();
            let mut ids = group.next_column().unwrap().unwrap();
            ids.typed::<Int64Type>()
                .write_batch(chunk, None, None)
                .unwrap();
            ids.close().unwrap();
            let mut labels = group.next_column().unwrap().unwrap();
            labels
                .typed::<ByteArrayType>()
                .write_batch(
                    &vec![
                        ByteArray::from(vec![b'a'; if start == 0 { 1400 } else { 700 }]);
                        chunk.len()
                    ],
                    None,
                    None,
                )
                .unwrap();
            labels.close().unwrap();
            group.close().unwrap();
        }
        writer.into_inner().unwrap()
    };
    let (a, mut catalog) = native_parquet(&repo.layout, &shard(0)).await;
    let (b, second) = native_parquet(&repo.layout, &shard(50_001)).await;
    catalog.apply(&second).unwrap();
    let rev = publish_sharded(&repo.layout, "refs/heads/main", &a, &b, catalog).await;
    let worker = tokio::spawn(super::run(h.server.clone()));
    let root = "/api/repos/team/private/datasets";
    let params = format!("rev={rev}&config=default&split=train");
    let index = ready(&h, root, &params, &cookie).await;
    assert_eq!(index["rows"], 100002);
    counter.reset();
    let path = format!("{root}/exports");
    let id = uuid::Uuid::now_v7();
    let request = json!({"request_id":id,"rev":rev,"config":"default","split":"train","view":{"partitioned":true,"format":"jsonl","columns":"1,2","conditions":r#"[{"column":"key","op":"gt","value":0}]"#}});
    let res = h.write(Method::POST, &path, &cookie, request).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let url = format!("{path}/{id}");
    tokio::time::timeout(std::time::Duration::from_secs(180), async {
        loop {
            let history = h.json(&path, &cookie).await;
            let job = &history["items"][0];
            match job["state"].as_str() {
                Some("ready") => {
                    assert_eq!(job["matched"], 100001);
                    assert_eq!(job["parts"].as_array().unwrap().len(), 4);
                    assert_eq!(job["view"]["columns"], "1,2");
                    assert_eq!(job["parts"][1]["offset"], 25000);
                    assert_eq!(job["parts"][1]["count"], 25000);
                    assert_eq!(job["parts"][2]["offset"], 50000);
                    break;
                }
                Some("queued" | "running") => {
                    assert_eq!(job["parts"], json!([]));
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                }
                _ => panic!("unexpected job: {job}"),
            }
        }
    })
    .await
    .unwrap();
    assert!(
        h.write(Method::POST, &url, &cookie, json!({}))
            .await
            .status()
            .is_client_error()
    );
    let mut total = 0;
    let mut next = 1;
    for i in 1..=4 {
        let response = h
            .write(Method::POST, &format!("{url}?part={i}"), &cookie, json!({}))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.bytes().await.unwrap();
        total += body.len();
        for row in std::str::from_utf8(&body).unwrap().lines() {
            let item = serde_json::from_str::<Value>(row).unwrap();
            assert_eq!(item["key"], next.to_string());
            assert_eq!(
                item["label"].as_str().unwrap().len(),
                if next < 50001 { 1400 } else { 700 }
            );
            assert!(item.get("description").is_none());
            next += 1;
        }
    }
    assert_eq!(next, 100002);
    assert!(total > 64 << 20);
    assert_eq!(
        counter
            .requests()
            .iter()
            .filter(|r| r.location.contains("dataset-exports-v1/"))
            .count(),
        4
    );
    eprintln!(
        "Partitioned export: {total} bytes, {:?}, {} PUTs, {} response bytes",
        counter.counts(),
        counter.put_requests(),
        counter.response_bytes()
    );
    assert_eq!(
        h.write(Method::DELETE, &url, &cookie, json!({}))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        h.write(Method::POST, &format!("{url}?part=1"), &cookie, json!({}))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    h.close().await;
    worker.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "build the debug crab-server binary first"]
async fn distributed_query_divides_two_single_shard_pages_between_lanes() {
    use reqwest::{Method, StatusCode};
    let counter = Arc::new(crab_storage::test_support::CountingObjectStore::new(
        Arc::new(object_store::memory::InMemory::new()),
    ));
    let h = Harness::new_with_store(false, false, crab_storage::Store::new(counter.clone())).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let shard = |start| {
        parquet(
            &(start..start + 75)
                .map(|id| (id, if id % 2 == 0 { "even" } else { "odd" }))
                .collect::<Vec<_>>(),
        )
    };
    let (a, mut catalog) = native_parquet(&repo.layout, &shard(0)).await;
    let (b, second) = native_parquet(&repo.layout, &shard(75)).await;
    catalog.apply(&second).unwrap();
    let rev = publish_sharded(&repo.layout, "refs/heads/main", &a, &b, catalog).await;
    let worker = tokio::spawn(super::run(h.server.clone()));
    let root = "/api/repos/team/private/datasets";
    ready(
        &h,
        root,
        &format!("rev={rev}&config=default&split=train"),
        &cookie,
    )
    .await;
    let path = format!("{root}/queries");
    for sql in [
        "SELECT key FROM data ORDER BY key LIMIT 100001",
        "SELECT key FROM data ORDER BY key LIMIT 3 OFFSET 1",
        "SELECT label FROM data ORDER BY key",
        "SELECT COUNT(*) FROM data GROUP BY label",
        "SELECT label, COUNT(*) FROM data GROUP BY label LIMIT 1",
    ] {
        let request = json!({"request_id":uuid::Uuid::now_v7(),"rev":rev,"config":"default","split":"train","query":sql});
        assert_eq!(
            h.write(Method::POST, &path, &cookie, request)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    for (sql, expected) in [
        (
            "SELECT key, label FROM data WHERE key < 147 ORDER BY label ASC, key DESC LIMIT 3",
            json!([{"key":"146","label":"even"},{"key":"144","label":"even"},{"key":"142","label":"even"}]),
        ),
        (
            "SELECT key, description FROM data ORDER BY description NULLS LAST, key DESC LIMIT 2",
            json!([{"key":"149","description":null},{"key":"148","description":null}]),
        ),
        (
            "SELECT COUNT(*) AS n, SUM(key) AS total FROM data",
            json!([{"n":"150","total":"11175"}]),
        ),
        (
            "SELECT COUNT(*) AS n, label AS category, SUM(key) AS total FROM data WHERE key >= 2 GROUP BY label",
            json!([{"category":"even","n":"74","total":"5550"},{"category":"odd","n":"74","total":"5624"}]),
        ),
        (
            "SELECT description, MAX(key) AS last_id FROM data GROUP BY description",
            json!([{"description":null,"last_id":"149"}]),
        ),
        (
            "SELECT label, COUNT(*) AS n FROM data WHERE key < 0 GROUP BY label",
            json!([]),
        ),
    ] {
        let id = uuid::Uuid::now_v7();

        let request =
            json!({"request_id":id,"rev":rev,"config":"default","split":"train","query":sql});
        let response = h.write(Method::POST, &path, &cookie, request).await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        tokio::time::timeout(std::time::Duration::from_secs(120), async {
            loop {
                let view = h.json(&format!("{path}/{id}"), &cookie).await;
                if view["state"] != "running" {
                    assert_eq!(view["rows"], expected, "{view}");
                    assert!(view.get("object").is_none());
                    if sql.contains("AS category") {
                        assert_eq!(view["result_rows"], 2);
                        assert!(view["expires"].is_i64());
                    }
                    assert_eq!(view["completed_lanes"], 3);
                    assert_eq!(view["total_lanes"], 3);
                    // Each lane fits one 64-group slice only with balanced ownership.
                    assert_eq!(view["checkpoints"], 3);
                    break;
                }
                assert!(view["rows"].is_null());
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        })
        .await
        .unwrap();
    }
    let history = h
        .json(
            &format!("{path}?rev={rev}&config=default&split=train"),
            &cookie,
        )
        .await;
    let grouped = history
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["query"].as_str().unwrap().contains("AS category"))
        .unwrap();
    let id = grouped["id"].as_str().unwrap();
    counter.reset();
    for format in ["csv", "parquet", "jsonl"] {
        let url = format!("{}{path}/{id}/export?format={format}", h.origin);
        let response = h
            .http
            .get(url)
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert!(
            response.headers()["content-disposition"]
                .to_str()
                .unwrap()
                .ends_with(format)
        );
        let bytes = response.bytes().await.unwrap();
        match format {
            "csv" => assert_eq!(&bytes[..], b"category,n,total\neven,74,5550\nodd,74,5624\n"),
            "parquet" => {
                let file = SerializedFileReader::new(bytes).unwrap();
                assert_eq!(file.metadata().file_metadata().num_rows(), 2);
                assert_eq!(
                    file.get_row_iter(None)
                        .unwrap()
                        .next()
                        .unwrap()
                        .unwrap()
                        .to_json_value(),
                    json!({"category":"even","n":"74","total":"5550"})
                );
            }
            _ => assert_eq!(
                std::str::from_utf8(&bytes)
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str::<Value>(line).unwrap())
                    .collect::<Vec<_>>(),
                [
                    json!({"category":"even","n":"74","total":"5550"}),
                    json!({"category":"odd","n":"74","total":"5624"})
                ]
            ),
        }
    }
    let reads = counter
        .requests()
        .into_iter()
        .filter(|r| r.location.contains("sql-results/v1/"))
        .collect::<Vec<_>>();
    assert_eq!(reads.len(), 3);
    let object = object_store::path::Path::from(reads[0].location.clone());
    let ciphertext = repo
        .store
        .get_immutable_bounded(&object, 1 << 20)
        .await
        .unwrap();
    assert!(!ciphertext.windows(8).any(|s| s == b"category"));
    repo.store.delete(&object).await.unwrap();
    let response = h
        .http
        .get(format!("{}{path}/{id}/export?format=jsonl", h.origin))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert!(!response.status().is_success());
    assert!(response.headers().get("content-disposition").is_none());
    h.close().await;
    worker.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "build the debug crab-server binary first"]
async fn spilled_query_previews_and_exports_every_merged_group() {
    let rows = spilled_result(
        "SELECT COUNT(*) AS n, key, SUM(key) AS total FROM data GROUP BY key",
        12_000,
    )
    .await;
    let mut keys = std::collections::BTreeSet::new();
    for row in rows {
        let key = row["key"].as_str().unwrap().parse::<i64>().unwrap();
        assert_eq!(
            row,
            json!({"key":key.to_string(),"n":"2","total":(2*key).to_string()})
        );
        assert!(keys.insert(key));
    }
    assert!(keys.into_iter().eq(0..12_000));
}

async fn spilled_result(sql: &str, count: usize) -> Vec<Value> {
    use reqwest::{Method, StatusCode};
    let counter = Arc::new(crab_storage::test_support::CountingObjectStore::new(
        Arc::new(object_store::memory::InMemory::new()),
    ));
    let h = Harness::new_with_store(false, false, crab_storage::Store::new(counter.clone())).await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let shard =
        |label| parquet_groups(&(0..12_000).map(|i| (i, label)).collect::<Vec<_>>(), 12_000);
    let (a, mut catalog) = native_parquet(&repo.layout, &shard("a")).await;
    let (b, second) = native_parquet(&repo.layout, &shard("b")).await;
    catalog.apply(&second).unwrap();
    let rev = publish_sharded(&repo.layout, "refs/heads/main", &a, &b, catalog).await;
    let worker = tokio::spawn(super::run(h.server.clone()));
    let root = "/api/repos/team/private/datasets";
    ready(
        &h,
        root,
        &format!("rev={rev}&config=default&split=train"),
        &cookie,
    )
    .await;
    let path = format!("{root}/queries");

    let id = uuid::Uuid::now_v7();
    let request = json!({"request_id":id,"rev":rev,"config":"default","split":"train","query":sql});
    assert_eq!(
        h.write(Method::POST, &path, &cookie, request)
            .await
            .status(),
        StatusCode::ACCEPTED
    );
    let view = tokio::time::timeout(std::time::Duration::from_secs(120), async {
        loop {
            let view = h.json(&format!("{path}/{id}"), &cookie).await;
            if view["state"] != "running" {
                break view;
            }
            assert!(view["rows"].is_null());
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(view["state"], "complete", "{view}");
    assert_eq!(view["result_rows"], count);
    assert_eq!(view["rows"].as_array().unwrap().len(), 256);
    counter.reset();
    let again = h.json(&format!("{path}/{id}"), &cookie).await;
    assert_eq!(again["rows"], view["rows"]);
    let reads = counter
        .requests()
        .into_iter()
        .filter(|r| r.location.contains("sql-results/v1/"))
        .map(|r| r.kind)
        .collect::<Vec<_>>();
    assert_eq!(reads, [crab_storage::test_support::ObjectReadKind::Range]);
    counter.reset();
    let download = h
        .http
        .get(format!("{}{path}/{id}/export?format=jsonl", h.origin))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let rows = serde_json::Deserializer::from_slice(&download)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(rows.len(), count);
    assert_eq!(view["rows"].as_array().unwrap(), &rows[..256]);
    assert_eq!(
        counter
            .requests()
            .iter()
            .filter(|r| r.location.contains("sql-results/v1/"))
            .count(),
        1
    );
    h.close().await;
    worker.await.unwrap().unwrap();
    rows
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "build the debug crab-server binary first"]
async fn spilled_query_orders_all_rows_and_limits_across_shards() {
    for (suffix, n) in [("", 24_000), (" LIMIT 12345", 12_345)] {
        let sql = format!(
            "SELECT key, description FROM data ORDER BY description NULLS FIRST, key DESC{suffix}"
        );
        let rows = spilled_result(&sql, n).await;
        for (i, row) in rows.into_iter().enumerate() {
            assert_eq!(
                row,
                json!({"key":(11_999-i/2).to_string(),"description":null})
            );
        }
    }
}
