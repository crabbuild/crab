//! Opt-in native SQL checks with real HTTP, storage and child workers.
use super::*;
use crate::server::peer_e2e_tests::{query_cluster, query_cluster_on};
use crab_storage::{Store, test_support::CountingObjectStore};
use datafusion::arrow::{
    array::{Decimal128Array, Int64Array},
    ipc::reader::StreamReader,
};
use std::time::{Duration, Instant};

fn setting(name: &str, default: usize) -> usize {
    std::env::var(name)
        .map(|v| v.parse().unwrap())
        .unwrap_or(default)
}

async fn result(h: &Harness, root: &str, cookie: &str, receipt: Value) -> reqwest::Response {
    let id = receipt["id"].as_str().unwrap();
    let history = format!("{root}/queries");
    tokio::time::timeout(Duration::from_secs(315), async {
        loop {
            let rows = h.json(&history, cookie).await;
            let row = rows
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == id)
                .unwrap();
            if row["state"] != "running" {
                assert_eq!(row["state"], "completed", "{row}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .unwrap();
    h.http
        .get(format!("{}{history}?result={id}", h.origin))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs tests/iceberg_physical.py corpus, native worker and local disk"]
async fn physical_checksum() {
    use crate::iceberg::dependencies::{self, versions::Provider};
    use object_store::{ObjectStoreExt, local::LocalFileSystem};
    use std::os::unix::fs::MetadataExt;
    let dir = std::path::PathBuf::from(std::env::var_os("CRAB_ICEBERG_PHYSICAL_DIR").unwrap());
    let files = setting("CRAB_ICEBERG_FILES", 400);
    let hosts = setting("CRAB_ICEBERG_HOSTS", 8);
    let runs = setting("CRAB_ICEBERG_RUNS", 1);
    assert!(
        (2..=16).contains(&hosts)
            && (hosts..=4096).contains(&files)
            && files.is_multiple_of(hosts)
            && runs > 0
    );
    let scratch = tempfile::tempdir_in(&dir).unwrap();
    let local = Arc::new(LocalFileSystem::new_with_prefix(scratch.path()).unwrap());
    let counter = Arc::new(CountingObjectStore::new(local.clone()));
    let store = Store::new(Arc::new(Provider::physical(counter.clone())));
    query_cluster_on(&vec![4 << 30; hosts - 1], store, async |h, _| {
        let (h, _s3, key, cookie, path) = query::tables(h).await;
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let url = format!("{path}/first");
        let (_, table) = call(&h, &key, Method::GET, &url, None).await;
        let root = table["metadata"]["location"].as_str().unwrap();
        let object = |location: &str| {
            dependencies::key(repo.id, &repo.layout, root, location).unwrap()
        };
        let mut records = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut size = 0;
        for i in 0..files {
            let name = format!("part-{i:04}.parquet");
            let path = dir.join(&name);
            let meta = path.symlink_metadata().unwrap();
            assert!(meta.is_file() && seen.insert((meta.dev(), meta.ino())));
            assert!(
                meta.blocks() * 512 >= 256 << 20
                    && (256 << 20..=270 << 20).contains(&meta.len())
            );
            let location = format!("{root}/data/{name}");
            let link = local.path_to_filesystem(&object(&location)).unwrap();
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::fs::hard_link(path, link).unwrap();
            size += meta.len();
            records.push((location, meta.len() as i64));
        }
        let records = records
            .iter()
            .map(|(path, n)| (path.as_str(), 1, 0, *n))
            .collect::<Vec<_>>();
        let manifest = format!("{root}/metadata/files.avro");
        let rows = 16 * 32768;
        let entries = manifest_records(&records, rows);
        let list = manifest_list_bytes(&manifest, entries.len() as i64, 0);
        let change = append(&table, 1, None);
        let listing = change["updates"][0]["snapshot"]["manifest-list"]
            .as_str()
            .unwrap();
        for (location, bytes) in [(manifest.as_str(), entries), (listing, list)] {
            repo.store
                .inner()
                .put(&object(location), bytes.into())
                .await
                .unwrap();
        }
        let (status, body) = call(&h, &key, Method::POST, &url, Some(change)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let root = "/api/repos/team/private/tables";
        let head = h.json(&format!("{root}?rev=dev"), &cookie).await;
        let total = files as i64 * rows;
        let mut transferred = 0u64;
        for run in 1..=runs {
            counter.reset();
            let start = Instant::now();
            let response = h
                .write(
                    Method::POST,
                    &format!("{root}/query?background=true"),
                    &cookie,
                    json!({
                        "request_id":Uuid::now_v7(),"rev":head["commit"],
                        "inputs":[{"alias":"t","namespace":["analytics"],"table":"first"}],
                        "sql":"SELECT count(event) AS n, sum(id) AS s FROM t"
                    }),
                )
                .await;
            assert_eq!(response.status(), StatusCode::ACCEPTED);
            let response = result(&h, root, &cookie, response.json().await.unwrap()).await;
            assert_eq!(
                response.headers()["x-crab-commit"],
                head["commit"].as_str().unwrap()
            );
            let inputs: Value = serde_json::from_slice(
                response.headers()["x-crab-table-inputs"].as_bytes(),
            )
            .unwrap();
            let scan = &inputs[0]["scan"];
            let bytes = response.bytes().await.unwrap();
            let mut stream = StreamReader::try_new(bytes.as_ref(), None).unwrap();
            let batch = stream.next().unwrap().unwrap();
            assert!(batch.num_rows() == 1 && stream.next().is_none());
            assert_eq!(
                batch
                    .column(0)
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .unwrap()
                    .value(0),
                total
            );
            assert_eq!(
                batch
                    .column(1)
                    .as_any()
                    .downcast_ref::<Decimal128Array>()
                    .unwrap()
                    .value(0),
                i128::from(total) * i128::from(total - 1) / 2
            );
            let elapsed = start.elapsed().as_secs_f64();
            let fetched = counter.response_bytes();
            let requests = counter.counts();
            transferred += fetched;
            eprintln!(
                "physical run={run} hosts={hosts} resident={size} fetched={fetched} cumulative={transferred} elapsed={elapsed:.3} requests={requests:?} scan={scan}"
            );
            assert!(fetched >= files as u64 * (256 << 20));
            assert_eq!(scan["read_bytes"], fetched);
            assert_eq!(scan["reads"], requests.body_requests());
            assert_eq!(scan["selected_groups"], files * 16);
            assert_eq!(scan["remote_tasks"], hosts - 1);
            assert_eq!(scan["task_replays"], 0);
        }
        h.close().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts three hosts and sustained concurrent query clients"]
async fn two_repository_load() {
    let duration = Duration::from_secs(setting("CRAB_ICEBERG_LOAD_SECONDS", 180) as u64);
    query_cluster(&[4 << 30; 2], async |h, hosts| {
        // Seed a second private namespace before either client publishes.
        let catalog = h.server.catalog.as_ref().unwrap();
        let prefix = catalog.root().repository_prefix("other").unwrap();
        let layout = catalog.root().repository_layout(prefix);
        crab_write::capsule_protocol::initialize(
            &layout,
            &"1".repeat(64),
            "refs/heads/main",
        )
        .await
        .unwrap();
        let record = catalog
            .adopt_repository(
                "other".into(),
                "private".into(),
                "other".into(),
                "Separate owner".into(),
                vec![crate::RepositoryMember {
                    subject: "bob-id".into(),
                    name: "Bob".into(),
                    access: crate::RepositoryAccess::Admin,
                }],
            )
            .await
            .unwrap();
        h.server
            .cells()
            .unwrap()
            .repository(record.id)
            .unwrap()
            .client
            .initialize(record.id)
            .await
            .unwrap();
        catalog.mark_cell_ready(record.id).await.unwrap();
        for server in std::iter::once(&h.server)
            .chain(hosts.iter().map(|p| p.server.as_ref().unwrap()))
        {
            let (document, _) = catalog.load().await.unwrap();
            let index = crate::repository::catalog::materialize(catalog, document)
                .await
                .unwrap();
            server.repositories.replace(index);
        }
        let s3 = serve(&h).await;
        let mut tenants = Vec::new();
        const ROWS: usize = 16384;
        for (i, owner) in ["team", "other"].into_iter().enumerate() {
            if i == 1 {
                *h.provider.mode.lock().await = "member".into();
            }
            let cookie = h.login().await;
            let key = create_key(&h, &cookie, "write").await;
            let warehouse = format!("{owner}/private/dev");
            let url = format!("{}/{warehouse}/README.md", s3.endpoint);
            let (status, body) = text(signed(&h, Method::PUT, &url, b"load", &key)).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let (status, cfg) = call(
                &h,
                &key,
                Method::GET,
                &format!("config?warehouse={warehouse}"),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{cfg}");
            let ns = format!(
                "{}/namespaces",
                cfg["overrides"]["prefix"].as_str().unwrap()
            );
            let (status, body) = call(
                &h,
                &key,
                Method::POST,
                &ns,
                Some(json!({"namespace":["analytics"]})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let path = format!("{ns}/analytics/tables");
            let (status, body) =
                call(&h, &key, Method::POST, &path, Some(create("events"))).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let value = 11 + i as i64;
            let files = vec![parquet_rows(&vec![value; ROWS]); 3];
            query::publish_files(
                &h,
                &s3,
                &key,
                &format!("{path}/events"),
                files,
                ROWS as i64,
                3,
            )
            .await;
            let root = format!("/api/repos/{owner}/private/tables");
            let repo = h
                .server
                .repositories
                .get(&(owner.into(), "private".into()))
                .unwrap();
            let csrf = h.json("/api/session", &cookie).await["csrf"].clone();
            let head = h.json(&format!("{root}?rev=dev"), &cookie).await;
            tenants.push((root, repo.id, cookie, csrf, head["commit"].clone(), value));
        }
        let start = Instant::now();
        let run = async |index: usize| {
            let (root, repo, cookie, csrf, commit, value) = &tenants[index];
            let mut samples = Vec::new();
            let mut replays = 0u64;
            let mut peers = 0u64;
            let mut reducers = 0u64;
            let mut saved = 0;
            while start.elapsed() < duration {
                let n = samples.len();
                if n > 0 && n.is_multiple_of(100) {
                    eprintln!("tenant={index} elapsed={:?} completed={n} replays={replays}", start.elapsed());
                }
                let background = n.is_multiple_of(10);
                let grouped = (n + index) % 2 == 1;
                let sql = if grouped {
                    "SELECT id, COUNT(*) AS n FROM t GROUP BY id"
                } else {
                    "SELECT count(*) AS n, sum(id) AS s FROM t"
                };
                let began = Instant::now();
                let request = json!({
                    "request_id": Uuid::now_v7(),
                    "rev": commit,
                    "inputs": [{"alias":"t","namespace":["analytics"],"table":"events"}],
                    "sql": sql
                });
                let url = format!("{}{root}/query?background={background}", h.origin);
                let mut response = h
                    .http
                    .post(url)
                    .header("cookie", cookie)
                    .header("origin", &h.origin)
                    .header("x-csrf-token", csrf.as_str().unwrap())
                    .header("x-crab-repository-id", repo.to_string())
                    .json(&request)
                    .send()
                    .await
                    .unwrap();
                assert!(
                    response.status().is_success(),
                    "tenant={index} completed={n} grouped={grouped} background={background} \
                     elapsed={:?} replays={replays} status={} body={}",
                    began.elapsed(), response.status(), response.text().await.unwrap()
                );
                if background {
                    assert_eq!(response.status(), StatusCode::ACCEPTED);
                    let receipt: Value = response.json().await.unwrap();
                    response = result(&h, root, cookie, receipt.clone()).await;
                    let url = format!(
                        "{}{root}/queries?result={}",
                        h.origin,
                        receipt["id"].as_str().unwrap()
                    );
                    let denied = h
                        .http
                        .get(url)
                        .header("cookie", &tenants[1 - index].2)
                        .send()
                        .await
                        .unwrap();
                    assert!(matches!(
                        denied.status(),
                        StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
                    ));
                    saved += 1;
                }
                assert_eq!(
                    response.headers()["x-crab-commit"],
                    commit.as_str().unwrap()
                );
                let inputs: Value = serde_json::from_slice(
                    response.headers()["x-crab-table-inputs"].as_bytes(),
                )
                .unwrap();
                let scan = &inputs[0]["scan"];
                replays += scan["task_replays"].as_u64().unwrap();
                peers += scan["remote_tasks"].as_u64().unwrap();
                reducers += scan["remote_reducers"].as_u64().unwrap();
                let bytes = response.bytes().await.unwrap();
                let mut stream = StreamReader::try_new(bytes.as_ref(), None).unwrap();
                let row = stream.next().unwrap().unwrap();
                assert!(row.num_rows() == 1 && stream.next().is_none());
                let long = |i: usize| {
                    row.column(i)
                        .as_any()
                        .downcast_ref::<Int64Array>()
                        .unwrap()
                        .value(0)
                };
                let rows = 3 * ROWS as i64;
                if grouped {
                    assert_eq!((long(0), long(1)), (*value, rows));
                } else {
                    assert_eq!(long(0), rows);
                    assert_eq!(
                        row.column(1)
                            .as_any()
                            .downcast_ref::<Decimal128Array>()
                            .unwrap()
                            .value(0),
                        i128::from(value * rows)
                    );
                }
                samples.push(began.elapsed().as_millis());
            }
            samples.sort_unstable();
            assert!(samples.len() >= 2 && saved > 0 && peers > 0 && reducers > 0);
            let percentile = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
            eprintln!(
                "tenant={index} seconds={} queries={} background={saved} peers={peers} reducers={reducers} replays={replays} p50_ms={} p95_ms={} p99_ms={}",
                start.elapsed().as_secs(),
                samples.len(),
                percentile(50),
                percentile(95),
                percentile(99)
            );
        };
        tokio::join!(run(0), run(1));
        h.close().await;
    })
    .await;
}
