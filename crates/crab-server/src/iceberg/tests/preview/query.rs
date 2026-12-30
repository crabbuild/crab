use super::*;
use crate::iceberg::{Catalog, Namespace, TableName, snapshot::Pinned};

async fn setup() -> (Harness, Listener, Key, String, String) {
    tables(Harness::with_ci_key("iceberg-query").await).await
}

pub(super) async fn tables(h: Harness) -> (Harness, Listener, Key, String, String) {
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let prefix = catalog(&h, &s3, &key, "dev").await;
    let namespaces = format!("{prefix}/namespaces");
    let (status, _) = call(
        &h,
        &key,
        Method::POST,
        &namespaces,
        Some(json!({"namespace":["analytics"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let path = format!("{namespaces}/analytics/tables");
    for name in ["first", "second"] {
        let (status, table) = call(&h, &key, Method::POST, &path, Some(create(name))).await;
        assert_eq!(status, StatusCode::OK, "{table}");
    }
    (h, s3, key, alice, path)
}

#[tokio::test(flavor = "multi_thread")]
async fn sql_reuses_a_claim_between_reads_and_expires_without_another_request() {
    let (h, _s3, _key, _alice, _path) = setup().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let catalog = Catalog {
        server: h.server.clone(),
        repository: repo.clone(),
        principal: crate::auth::Principal::local(),
        reference: "refs/heads/dev".into(),
    };
    let prefix = repo.layout.read_retention_prefix();
    let claims = || async {
        let objects = repo.store.list_prefix(&prefix).await.unwrap();
        crab_remote::repository_gc::reader_claims(&repo.layout, &objects, None)
            .await
            .unwrap()
            .into_keys()
            .collect::<Vec<_>>()
    };
    let before = claims().await;
    let first = Pinned::open(&catalog).await.unwrap();
    first.keep_warm();
    first.finish(Ok(())).await.unwrap();
    let warm = claims().await;
    assert_eq!(warm.len(), before.len() + 1);
    let next = Pinned::open(&catalog).await.unwrap();
    assert!(!next.shared());
    assert_eq!(claims().await, warm);
    next.finish(Ok(())).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(6), async {
        while claims().await != before {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_readers_share_only_the_exact_live_git_view() {
    let (h, _s3, key, _alice, path) = setup().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let catalog = Catalog {
        server: h.server.clone(),
        repository: repo.clone(),
        principal: crate::auth::Principal::local(),
        reference: "refs/heads/dev".into(),
    };
    let prefix = repo.layout.read_retention_prefix();
    let claims = || async {
        let objects = repo.store.list_prefix(&prefix).await.unwrap();
        crab_remote::repository_gc::reader_claims(&repo.layout, &objects, None)
            .await
            .unwrap()
            .len()
    };
    let before = claims().await;
    let (a, b) = tokio::try_join!(Pinned::open(&catalog), Pinned::open(&catalog)).unwrap();
    assert_eq!(claims().await, before + 1);
    a.finish(Ok(())).await.unwrap();
    let (status, _) = call(&h, &key, Method::DELETE, &format!("{path}/second"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let next = Pinned::open(&catalog).await.unwrap();
    assert_ne!(b.commit(), next.commit());
    assert_eq!(claims().await, before + 2);
    b.finish(Ok(())).await.unwrap();
    next.finish(Ok(())).await.unwrap();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_retained_view_survives_a_drop_between_table_lookups() {
    let (h, _s3, key, _alice, path) = setup().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let catalog = Catalog {
        server: Arc::clone(&h.server),
        repository: Arc::clone(&repo),
        principal: crate::auth::Principal::local(),
        reference: "refs/heads/dev".into(),
    };
    let prefix = repo.layout.read_retention_prefix();
    let claims = || async {
        // Released records remain in storage until GC sweeps them.
        let objects = repo.store.list_prefix(&prefix).await.unwrap();
        crab_remote::repository_gc::reader_claims(&repo.layout, &objects, None)
            .await
            .unwrap()
            .len()
    };
    let before = claims().await;
    let pinned = Pinned::open(&catalog).await.unwrap();
    let table = |name| TableName::new(Namespace::top("analytics").unwrap(), name).unwrap();
    let first = pinned.rows(&table("first"), None).await.ok().unwrap();
    let (status, _) = call(&h, &key, Method::DELETE, &format!("{path}/second"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(claims().await, before + 1);
    let second = pinned.rows(&table("second"), None).await;
    let second = pinned.finish(second).await.unwrap();
    assert_ne!(first.table, second.table);
    let fresh = Pinned::open(&catalog).await.unwrap();
    let missing = fresh.rows(&table("second"), None).await;
    assert!(matches!(
        fresh.finish(missing).await,
        Err(crate::iceberg::CatalogError::NoSuchTable(_))
    ));
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while claims().await != before {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the native SQL worker"]
async fn rejected_average_exposes_only_the_reason_and_the_next_query_reads_live_rows() {
    use datafusion::arrow::{array::Float64Array, ipc::reader::StreamReader};

    let provider = Arc::new(crate::iceberg::dependencies::versions::Provider::tables(
        None,
    ));
    let store = crab_storage::Store::new(provider.clone());
    let (h, s3, key, alice, path) =
        tables(Harness::with_ci_key_store("iceberg-sql-diagnostic", store).await).await;
    populate(&h, &s3, &key, &path, "first", &[[1, 2, 3], [2, 6, 9]]).await;
    let submit = async |sql: &str| {
        let body = json!({
            "request_id": Uuid::now_v7(), "rev": "dev",
            "inputs": [{"alias":"t","namespace":["analytics"],"table":"first"}],
            "sql": sql
        });
        h.write(
            Method::POST,
            "/api/repos/team/private/tables/query",
            &alice,
            body,
        )
        .await
    };
    provider.take_requests();
    let response = submit("SELECT avg(DISTINCT id) AS private_label FROM t").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["reason"], "UNSUPPORTED_SQL");
    assert!(!body.to_string().contains("private_label"));
    assert_eq!(provider.take_requests(), (0, 0));

    let response = submit("SELECT avg(id) FROM t WHERE id > 2").await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.bytes().await.unwrap();
    let mut rows = StreamReader::try_new(bytes.as_ref(), None).unwrap();
    let row = rows.next().unwrap().unwrap();
    let average = row
        .column(0)
        .as_any()
        .downcast_ref::<Float64Array>()
        .unwrap();
    assert_eq!(average.value(0), 6.0);
    assert!(rows.next().is_none());
    let report = h.server.metrics.render(Default::default());
    assert!(!report.contains("private_label"));
    for (phase, outcome, count) in [
        ("planning", "error", 1),
        ("planning", "ok", 1),
        ("execution", "error", 1),
        ("execution", "ok", 1),
        ("publication", "ok", 2),
    ] {
        let expected = format!(
            r#"crab_iceberg_sql_phase_seconds_count{{phase="{phase}",outcome="{outcome}"}} {count}"#
        );
        assert!(report.lines().any(|line| line == expected), "{expected}");
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "build the debug crab-server binary first"]
async fn native_join_replays_the_pinned_revision_after_a_drop() {
    use crate::iceberg::dependencies::versions::Provider;
    use datafusion::arrow::{
        array::{Decimal128Array, Int64Array},
        ipc::reader::StreamReader,
    };
    let provider = Arc::new(Provider::tables(None));
    let store = crab_storage::Store::new(provider.clone());
    let (h, s3, key, alice, path) =
        tables(Harness::with_ci_key_store("iceberg-query-plan", store).await).await;
    let put = async |location: &str, bytes: &[u8]| {
        let url = location.replacen("s3://", &format!("{}/", s3.endpoint), 1);
        let (status, body) = text(signed(&h, Method::PUT, &url, bytes, &key)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    };
    for (name, ids) in [("first", [7, 11]), ("second", [11, 13])] {
        let url = format!("{path}/{name}");
        let (_, table) = call(&h, &key, Method::GET, &url, None).await;
        let root = table["metadata"]["location"].as_str().unwrap();
        let location = format!("{root}/data/rows.parquet");
        let data = parquet_columns("message t { REQUIRED INT64 old_name = 1; }", &[&ids]);
        put(&location, &data).await;
        let manifest = format!("{root}/metadata/rows.avro");
        let entries = manifest_records(&[(&location, 1, 0, data.len() as i64)], 2);
        put(&manifest, &entries).await;
        let change = append(&table, 1, None);
        let list = change["updates"][0]["snapshot"]["manifest-list"]
            .as_str()
            .unwrap();
        put(
            list,
            &manifest_list_bytes(&manifest, entries.len() as i64, 0),
        )
        .await;
        let (status, body) = call(&h, &key, Method::POST, &url, Some(change)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let session = h.json("/api/session", &alice).await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let submit = async |body: &Value| {
        h.http
            .post(format!("{}/api/repos/team/private/tables/query", h.origin))
            .header("cookie", &alice)
            .header("origin", &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header("x-crab-repository-id", repo.id.to_string())
            .json(body)
            .send()
            .await
            .unwrap()
    };
    let mut request = json!({
        "request_id":Uuid::now_v7(), "rev":"dev",
        "inputs":[{"alias":"a","namespace":["analytics"],"table":"first"},
                  {"alias":"b","namespace":["analytics"],"table":"second","snapshot":"1"}],
        "sql":"SELECT count(*) AS n, sum(a.id) AS total FROM a JOIN b ON a.id=b.id WHERE b.id > 0"
    });
    let original = h
        .json("/api/repos/team/private/tables?rev=dev", &alice)
        .await;
    provider.take_requests();
    let preview = h
        .write(
            Method::POST,
            "/api/repos/team/private/tables/query?explain=true",
            &alice,
            request.clone(),
        )
        .await;
    assert_eq!(preview.status(), StatusCode::OK);
    assert_eq!(preview.headers()["cache-control"], "no-store");
    assert_eq!(provider.take_requests(), (0, 0), "planning read data files");
    let plan = preview.json::<Value>().await.unwrap();
    assert_eq!(plan["commit"], original["commit"]);
    assert!(
        plan["steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step[1].as_str().unwrap().contains("Join"))
    );
    assert_eq!(plan["inputs"].as_array().unwrap().len(), 2);
    for input in plan["inputs"].as_array().unwrap() {
        assert_eq!(input["columns"], json!(["id"]));
        assert_eq!(input["estimate"]["rows"], "2");
        assert_eq!(input["estimate"]["files"], 1);
        assert!(
            input["estimate"]["bytes"]
                .as_str()
                .unwrap()
                .parse::<u64>()
                .unwrap()
                > 0
        );
    }
    assert_eq!(
        h.json(
            "/api/repos/team/private/tables/queries?statements=true",
            &alice
        )
        .await,
        json!([])
    );
    for attempt in 0..2 {
        let response = submit(&request).await;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.bytes().await.unwrap();
        assert_eq!(
            status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        assert_eq!(
            headers["x-crab-commit"],
            original["commit"].as_str().unwrap()
        );
        let mut rows = StreamReader::try_new(bytes.as_ref(), None).unwrap();
        let lineage: Value =
            serde_json::from_str(&rows.schema().metadata()["crab.lineage"]).unwrap();
        assert_eq!(lineage["outputs"], json!([[], [["a", "id"]]]));
        assert_eq!(lineage["controls"], json!([["a", "id"], ["b", "id"]]));
        let row = rows.next().unwrap().unwrap();
        let count = row
            .column(0)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .value(0);
        let sum = row
            .column(1)
            .as_any()
            .downcast_ref::<Decimal128Array>()
            .unwrap()
            .value(0);
        assert_eq!((row.num_rows(), count, sum), (1, 1, 11));
        assert!(rows.next().is_none());
        if attempt == 0 {
            let (status, _) = call(&h, &key, Method::DELETE, &format!("{path}/second"), None).await;
            assert_eq!(status, StatusCode::NO_CONTENT);
        }
    }
    request["sql"] = json!("select count(*) from b");
    assert_eq!(submit(&request).await.status(), StatusCode::CONFLICT);
    request["request_id"] = json!(Uuid::now_v7());
    assert_eq!(submit(&request).await.status(), StatusCode::NOT_FOUND);
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "build the debug crab-server binary first"]
async fn two_replicas_reduce_once_after_losing_a_completed_task() {
    use datafusion::arrow::{
        array::{Decimal128Array, Float64Array, Int64Array},
        ipc::reader::StreamReader,
    };
    use std::sync::atomic::Ordering;
    crate::server::peer_e2e_tests::query_cluster(&[2 << 30], async |h, hosts| {
        let peer = hosts[0].server.as_ref().unwrap();
        let lose = &hosts[0].lose_partial;
        let (h, s3, key, alice, path) = tables(h).await;
        populate(&h, &s3, &key, &path, "first", &[[2, 5, 7], [1, 3, 11]]).await;
        let session = h.json("/api/session", &alice).await;
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        for (sql, expected, average) in [
            (
                "SELECT count(*) AS n, sum(id) AS s FROM t WHERE id > 2",
                (4, 26),
                None,
            ),
            (
                "SELECT count(*) AS n, sum(id) AS s, avg(id) AS a FROM t WHERE id >= 2",
                (5, 28),
                Some(28.0 / 5.0),
            ),
        ] {
            let request = json!({
                "request_id": Uuid::now_v7(),
                "rev": "dev",
                "inputs": [{"alias": "t", "namespace": ["analytics"], "table": "first"}],
                "sql": sql
            });
            for (busy, lost) in [(false, false), (true, false), (false, true), (false, false)] {
                let permit =
                    busy.then(|| peer.iceberg.queries.clone().try_acquire_owned().unwrap());
                lose.store(lost, Ordering::Release);
                let response = h
                    .http
                    .post(format!("{}/api/repos/team/private/tables/query", h.origin))
                    .header("cookie", &alice)
                    .header("origin", &h.origin)
                    .header("x-csrf-token", session["csrf"].as_str().unwrap())
                    .header("x-crab-repository-id", repo.id.to_string())
                    .json(&request)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let inputs: Value =
                    serde_json::from_slice(response.headers()["x-crab-table-inputs"].as_bytes())
                        .unwrap();
                let scan = &inputs[0]["scan"];
                assert_eq!(scan["remote_groups"], u64::from(!busy && !lost), "{scan}");
                assert_eq!(scan["task_replays"], u64::from(busy || lost), "{scan}");
                assert_eq!(scan["reads"], 2, "{scan}");
                assert!(!lose.load(Ordering::Acquire));
                let bytes = response.bytes().await.unwrap();
                let mut rows = StreamReader::try_new(bytes.as_ref(), None).unwrap();
                let row = rows.next().unwrap().unwrap();
                let n = row
                    .column(0)
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .unwrap()
                    .value(0);
                let sum = row
                    .column(1)
                    .as_any()
                    .downcast_ref::<Decimal128Array>()
                    .unwrap()
                    .value(0);
                assert_eq!((row.num_rows(), n, sum), (1, expected.0, expected.1));
                if let Some(value) = average {
                    // One file contributes three rows, the other only two.
                    let avg = row
                        .column(2)
                        .as_any()
                        .downcast_ref::<Float64Array>()
                        .unwrap();
                    assert_eq!(avg.value(0), value);
                }
                assert!(rows.next().is_none());
                drop(permit);
            }
        }
        h.close().await;
    })
    .await;
}

#[cfg(unix)]
async fn populate(
    h: &Harness,
    s3: &Listener,
    key: &Key,
    path: &str,
    name: &str,
    files_in: &[[i64; 3]],
) {
    let files = files_in.iter().map(|ids| parquet_rows(ids)).collect();
    publish_files(h, s3, key, &format!("{path}/{name}"), files, 3, usize::MAX).await;
}

#[cfg(unix)]
pub(super) async fn publish_files(
    h: &Harness,
    s3: &Listener,
    key: &Key,
    url: &str,
    files: Vec<Vec<u8>>,
    rows: i64,
    per_manifest: usize,
) {
    let put = async |location: &str, bytes: &[u8]| {
        let url = location.replacen("s3://", &format!("{}/", s3.endpoint), 1);
        let (status, body) = text(signed(h, Method::PUT, &url, bytes, key)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    };
    let (_, table) = call(h, key, Method::GET, url, None).await;
    let root = table["metadata"]["location"].as_str().unwrap();
    let mut paths = Vec::new();
    for (name, data) in files.iter().enumerate() {
        let location = format!("{root}/data/{name}.parquet");
        put(&location, data).await;
        paths.push((location, data.len() as i64));
    }
    let mut manifests = Vec::new();
    for (i, chunk) in paths.chunks(per_manifest).enumerate() {
        let records = chunk
            .iter()
            .map(|(location, size)| (location.as_str(), 1, 0, *size))
            .collect::<Vec<_>>();
        let manifest = format!("{root}/metadata/input-{i}.avro");
        let entries = manifest_records(&records, rows);
        put(&manifest, &entries).await;
        manifests.push((manifest, entries.len() as i64));
    }
    let change = append(&table, 1, None);
    let list = change["updates"][0]["snapshot"]["manifest-list"]
        .as_str()
        .unwrap();
    let descriptors = manifests
        .iter()
        .map(|(path, size)| (path.as_str(), *size, 0))
        .collect::<Vec<_>>();
    put(list, &manifest_list(&descriptors, false, 1, 0)).await;
    let (status, body) = call(h, key, Method::POST, url, Some(change)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "build the debug crab-server binary first"]
async fn comparison_pages_changes_beyond_preview_limit_and_releases_results() {
    let (h, s3, key, alice, path) = setup().await;
    let browse = "/api/repos/team/private/tables?rev=dev&namespace=analytics&table=first";
    let base = h.json(browse, &alice).await;
    let ids = (1..=100_001_i64).rev().collect::<Vec<_>>();
    publish_files(
        &h,
        &s3,
        &key,
        &format!("{path}/first"),
        vec![parquet_rows(&ids)],
        100_001,
        1,
    )
    .await;
    let target = h.json(browse, &alice).await;
    let session = h.json("/api/session", &alice).await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let url = format!("{}/api/repos/team/private/tables/compare", h.origin);
    let id = Uuid::now_v7();
    let send = |request: reqwest::RequestBuilder| {
        request
            .header("cookie", &alice)
            .header("origin", &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header("x-crab-repository-id", repo.id.to_string())
    };
    let response = send(h.http.post(&url))
        .json(&json!({
            "request_id":id,"namespace":["analytics"],"table":"first","keys":[1],
            "from":{"commit":base["commit"]},"to":{"commit":target["commit"],"snapshot":"1"}
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let summary: Value = response.json().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(
        summary["counts"],
        json!({"Added":100001,"Modified":0,"Removed":0,"Unchanged":0})
    );
    let page = format!("{url}?id={id}&page=4000&filter=Added");
    let last: Value = send(h.http.get(&page))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        last["rows"],
        json!([[0, ["100001"], [[1, null, "100001"], [2, null, null]]]])
    );
    let close = send(h.http.delete(format!("{url}?id={id}")))
        .send()
        .await
        .unwrap();
    assert_eq!(close.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        send(h.http.get(&page)).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let request = Uuid::now_v7();
    let ack: Value = send(h.http.post(&url)).json(&json!({
        "background":true,"request_id":request,"namespace":["analytics"],"table":"first","keys":[1],
        "from":{"commit":base["commit"]},"to":{"commit":target["commit"],"snapshot":"1"}
    })).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let run = ack["id"].as_str().unwrap();
    let receipt = format!("/api/repos/team/private/tables/queries/{run}");
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let state = h.json(&receipt, &alice).await;
            if state["state"] != "running" {
                assert_eq!(state["state"], "completed", "{state}");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    let saved = format!("{url}?id={request}&run={run}");
    let fetch = |suffix: &str| send(h.http.get(format!("{saved}{suffix}"))).send();
    assert_eq!(
        fetch("&page=4000&filter=Added").await.unwrap().status(),
        StatusCode::OK
    );
    let cell = crate::app::repository_cell(&h.server, &repo).unwrap();
    cell.client
        .command::<crate::cells::repository::iceberg_history::Age>(
            &cell.target,
            crate::app::mutation_identity().unwrap(),
            (run.parse().unwrap(), 1),
        )
        .await
        .unwrap();
    // The cached comparison must obey expiry on summary, page and export.
    for suffix in ["", "&page=4000&filter=Added", "&download=true"] {
        assert_eq!(fetch(suffix).await.unwrap().status(), StatusCode::GONE);
    }
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "build the debug worker first, starts five Cell hosts"]
async fn five_replicas_scan_disjoint_groups_and_over_a_thousand_manifests() {
    use datafusion::arrow::{array::Decimal128Array, ipc::reader::StreamReader};
    crate::server::peer_e2e_tests::query_cluster(&[2 << 30; 4], async |h, _| {
        let (h, s3, key, alice, path) = tables(h).await;
        let session = h.json("/api/session", &alice).await;
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let groups: Vec<_> = (0..10).map(|i| [3 * i, 3 * i + 1, 3 * i + 2]).collect();
        let columns: Vec<_> = groups.iter().map(|g| [g.as_slice()]).collect();
        let refs: Vec<_> = columns.iter().map(|c| c.as_slice()).collect();
        let data = parquet_groups("message t { REQUIRED INT64 id = 1; }", &refs);
        publish_files(&h, &s3, &key, &format!("{path}/first"), vec![data], 30, 1).await;
        let files = (0..1025).map(|i| parquet_rows(&[i])).collect();
        publish_files(&h, &s3, &key, &format!("{path}/second"), files, 1, 1).await;
        for (name, files, groups, sum) in [("first", 1, 10, 435), ("second", 1025, 1025, 524800)] {
            let response = h
                .http
                .post(format!("{}/api/repos/team/private/tables/query", h.origin))
                .header("cookie", &alice)
                .header("origin", &h.origin)
                .header("x-csrf-token", session["csrf"].as_str().unwrap())
                .header("x-crab-repository-id", repo.id.to_string())
                .json(&json!({
                    "request_id": Uuid::now_v7(), "rev":"dev",
                    "inputs":[{"alias":"t","namespace":["analytics"],"table":name}],
                    "sql":"SELECT sum(id) AS s FROM t"
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{name}");
            let inputs: Value =
                serde_json::from_slice(response.headers()["x-crab-table-inputs"].as_bytes())
                    .unwrap();
            let scan = &inputs[0]["scan"];
            assert_eq!(scan["remote_tasks"], 4, "{scan}");
            assert_eq!(scan["selected_files"], files, "{scan}");
            if files > 1 {
                assert_eq!(scan["manifests"], files, "peers must not replan: {scan}");
            }
            assert_eq!(scan["selected_groups"], groups, "{scan}");
            assert_eq!(scan["reads"], if files == 1 { 5 } else { files }, "{scan}");
            let bytes = response.bytes().await.unwrap();
            let mut rows = StreamReader::try_new(bytes.as_ref(), None).unwrap();
            let row = rows.next().unwrap().unwrap();
            assert_eq!(
                row.column(0)
                    .as_any()
                    .downcast_ref::<Decimal128Array>()
                    .unwrap()
                    .value(0),
                sum
            );
            assert!(rows.next().is_none());
        }
        h.close().await;
    })
    .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "build the debug worker first"]
async fn distributed_ordered_limits_merge_once_and_offset_stays_local() {
    use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
    crate::server::peer_e2e_tests::query_cluster(&[2 << 30; 2], async |h, _| {
        let (h, s3, key, alice, path) = tables(h).await;
        populate(
            &h,
            &s3,
            &key,
            &path,
            "first",
            &[[9, 6, 2], [8, 8, 3], [1, 7, 5]],
        )
        .await;
        for (sql, peers, expected) in [
            (
                "SELECT id AS x FROM t WHERE id < 9 ORDER BY x DESC LIMIT 3",
                2,
                vec![8, 8, 7],
            ),
            ("SELECT id FROM t ORDER BY id LIMIT 2", 2, vec![1, 2]),
            (
                "SELECT id FROM t ORDER BY id LIMIT 2 OFFSET 1",
                0,
                vec![2, 3],
            ),
        ] {
            let response = h
                .write(
                    Method::POST,
                    "/api/repos/team/private/tables/query",
                    &alice,
                    json!({
                        "request_id":Uuid::now_v7(), "rev":"dev", "sql":sql,
                        "inputs":[{"alias":"t","namespace":["analytics"],"table":"first"}],
                    }),
                )
                .await
                .error_for_status()
                .unwrap();
            let inputs: Value =
                serde_json::from_slice(response.headers()["x-crab-table-inputs"].as_bytes())
                    .unwrap();
            let scan = &inputs[0]["scan"];
            assert_eq!(scan["remote_tasks"], peers, "{inputs}");
            assert_eq!(scan["remote_reducers"], 0);
            assert_eq!(scan["reads"], 3);
            let bytes = response.bytes().await.unwrap();
            let mut ids = Vec::new();
            for batch in StreamReader::try_new(bytes.as_ref(), None).unwrap() {
                let batch = batch.unwrap();
                let column = batch
                    .column(0)
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .unwrap();
                ids.extend(column.iter().map(Option::unwrap));
            }
            assert_eq!(ids, expected, "{sql}");
        }
        h.close().await;
    })
    .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "build the debug worker first; waits for the real query lease"]
async fn three_replicas_exchange_rows_and_resume_a_stopped_coordinator() {
    use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
    use std::time::Duration;
    crate::server::peer_e2e_tests::query_cluster(&[2 << 30; 2], async |h, hosts| {
        let (h, s3, key, alice, path) = tables(h).await;
        populate(
            &h,
            &s3,
            &key,
            &path,
            "first",
            &[[1, 1, 2], [3, 3, 5], [1, 2, 3]],
        )
        .await;
        populate(
            &h,
            &s3,
            &key,
            &path,
            "second",
            &[[3, 5, 8], [1, 1, 7], [2, 7, 9]],
        )
        .await;
        let session = h.json("/api/session", &alice).await;
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let submit = |body: &Value| {
            h.http
                .post(format!("{}/api/repos/team/private/tables/query", h.origin))
                .header("cookie", &alice)
                .header("origin", &h.origin)
                .header("x-csrf-token", session["csrf"].as_str().unwrap())
                .header("x-crab-repository-id", repo.id.to_string())
                .json(body)
                .send()
        };
        let mut request = json!({
            "request_id":Uuid::now_v7(),"rev":"dev",
            "inputs":[{"alias":"t","namespace":["analytics"],"table":"first"},
                      {"alias":"u","namespace":["analytics"],"table":"second"}],
            "sql":"SELECT t.id, count(*) FROM t JOIN u ON t.id=u.id GROUP BY t.id"
        });
        let response = submit(&request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let inputs: Value =
            serde_json::from_slice(response.headers()["x-crab-table-inputs"].as_bytes()).unwrap();
        for input in inputs.as_array().unwrap() {
            assert_eq!(input["scan"]["remote_tasks"], 2, "{inputs}");
            assert_eq!(input["scan"]["remote_reducers"], 2, "{inputs}");
            assert!(input["scan"]["exchange_bytes"].as_u64().unwrap() > 0);
        }
        let bytes = response.bytes().await.unwrap();
        let mut groups = Vec::new();
        for row in StreamReader::try_new(bytes.as_ref(), None).unwrap() {
            let row = row.unwrap();
            let values = |i| {
                row.column(i)
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .unwrap()
                    .values()
                    .iter()
                    .copied()
            };
            groups.extend(values(0).zip(values(1)));
        }
        groups.sort();
        assert_eq!(groups, [(1, 6), (2, 2), (3, 3), (5, 1)]);
        request["inputs"].as_array_mut().unwrap().pop();
        request["sql"] = json!("SELECT count(*) FROM t");
        request["request_id"] = json!(Uuid::now_v7());
        let stopped = hosts.pop().unwrap();
        crate::iceberg::scheduler::interrupt_after_one_partition(
            stopped.server.as_ref().unwrap(),
            repo.id,
            request.clone(),
        )
        .await;
        stopped.stop(cellule::sdk::ShutdownMode::Preserve).await;
        // Only the Repository owner scans this ledger during maintenance.
        // The HTTP harness holds that Cell while the other peer runs tasks.
        let survivor = h.server.clone();
        assert!(survivor.local_repository_owner(&repo).await.unwrap());
        survivor
            .node_healthy
            .store(true, std::sync::atomic::Ordering::Release);
        let recovery = tokio::spawn(crate::iceberg::maintenance::run(survivor.clone()));
        tokio::time::sleep(Duration::from_secs(108)).await;
        let response = submit(&request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let inputs: Value =
            serde_json::from_slice(response.headers()["x-crab-table-inputs"].as_bytes()).unwrap();
        assert_eq!(inputs[0]["scan"]["reused_tasks"], 3, "{inputs}");
        let bytes = response.bytes().await.unwrap();
        let row = StreamReader::try_new(bytes.as_ref(), None)
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(
            row.column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
                .value(0),
            9
        );
        survivor.cancellation.cancel();
        recovery.await.unwrap().unwrap();
        h.close().await;
    })
    .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "build the debug worker first"]
async fn constrained_peer_declines_before_opening_a_worker() {
    use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
    crate::server::peer_e2e_tests::query_cluster(&[1 << 30], async |h, hosts| {
        let (h, s3, key, alice, path) = tables(h).await;
        populate(&h, &s3, &key, &path, "first", &[[1, 1, 2], [3, 3, 5]]).await;
        let session = h.json("/api/session", &alice).await;
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        assert_eq!(hosts[0].server.as_ref().unwrap().iceberg_task_bytes(), 0);
        let response = h
            .http
            .post(format!("{}/api/repos/team/private/tables/query", h.origin))
            .header("cookie", &alice)
            .header("origin", &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header("x-crab-repository-id", repo.id.to_string())
            .json(&json!({"request_id":Uuid::now_v7(),"rev":"dev",
                   "inputs":[{"alias":"t","namespace":["analytics"],"table":"first"}],
                   "sql":"SELECT count(*) FROM t"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let inputs: Value =
            serde_json::from_slice(response.headers()["x-crab-table-inputs"].as_bytes()).unwrap();
        assert_eq!(inputs[0]["scan"]["task_replays"], 1, "{inputs}");
        assert_eq!(inputs[0]["scan"]["remote_tasks"], 0, "{inputs}");
        let bytes = response.bytes().await.unwrap();
        let row = StreamReader::try_new(bytes.as_ref(), None)
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(
            row.column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
                .value(0),
            6
        );
        h.close().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_claims_keep_pins_when_a_retry_rejoins_a_full_pool() {
    use crate::{
        cells::repository::iceberg_query::{Action, Attempt, MAX_ACTIVE, Outcome},
        iceberg::{CatalogError, query::change},
    };
    let h = Harness::with_ci_key("iceberg-concurrency").await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let new_attempt = || Attempt {
        request: Uuid::now_v7(),
        lease: Uuid::now_v7(),
    };
    let claim = |attempt, commit: &str| {
        change(
            &h.server,
            &repo,
            attempt,
            Action::Claim {
                digest: "same".into(),
                commit: Some(commit.into()),
            },
        )
    };
    let first = new_attempt();
    claim(first, "original").await.unwrap();
    change(&h.server, &repo, first, Action::Release)
        .await
        .unwrap();
    let mut live = vec![];
    for _ in 1..MAX_ACTIVE {
        let current = new_attempt();
        claim(current, "moved").await.unwrap();
        live.push(current);
    }
    let retry = Attempt {
        lease: Uuid::now_v7(),
        ..first
    };
    assert_eq!(
        claim(retry, "moved").await.unwrap(),
        Outcome::Claimed(Some("original".into()))
    );
    assert!(matches!(
        claim(new_attempt(), "new").await,
        Err(CatalogError::Unavailable(_))
    ));
    assert!(
        change(&h.server, &repo, first, Action::Release)
            .await
            .is_err()
    );
    for attempt in live {
        change(&h.server, &repo, attempt, Action::Release)
            .await
            .unwrap();
    }
    assert!(matches!(
        claim(first, "new").await,
        Err(CatalogError::Unavailable(_))
    ));
    change(&h.server, &repo, retry, Action::Release)
        .await
        .unwrap();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn map_barrier_routes_and_reclaims_buckets_only_under_the_winning_lease() {
    use crate::{
        app,
        auth::Identity,
        cells::repository::iceberg_query::{Action, Attempt, Inspect, Job, MAX_PART, Select},
        iceberg::{query::change, scheduler::shuffle},
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let provider = std::sync::Arc::new(crate::iceberg::dependencies::versions::Provider::shuffle());
    let h = Harness::with_ci_key_store(
        "iceberg-checkpoints",
        crab_storage::Store::new(provider.clone()),
    )
    .await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let owner = Attempt {
        request: Uuid::now_v7(),
        lease: Uuid::now_v7(),
    };
    let stale = Attempt {
        lease: Uuid::now_v7(),
        ..owner
    };
    let apply = |action| change(&h.server, &repo, owner, action);
    apply(Action::Claim {
        digest: "d".into(),
        commit: Some("pin".into()),
    })
    .await
    .unwrap();
    apply(Action::Start(Job {
        paged: false,
        background: false,
        actor: Identity {
            issuer: "test".into(),
            subject: "actor".into(),
            name: "Actor".into(),
        },
        ownership: 1,
        placement: 1,
        request: "{}".into(),
        commit: "pin".into(),
        partitions: 3,
        exchange: Some("e".repeat(64)),
        pages: Vec::new(),
        fingerprint: "a".repeat(64),
    }))
    .await
    .unwrap();
    let done = |slot, buckets| Action::Complete {
        spill: None,
        slot,
        buckets,
        metrics: "[]".into(),
    };
    let small = vec![
        STANDARD.encode(b"first"),
        STANDARD.encode(b"second"),
        STANDARD.encode(b"third"),
    ];
    let large = vec![
        STANDARD.encode(vec![1; MAX_PART]),
        STANDARD.encode(vec![2; MAX_PART]),
        STANDARD.encode(vec![3; MAX_PART]),
    ];
    apply(done(0, small.clone())).await.unwrap();
    assert!(apply(done(3, vec![small[0].clone()])).await.is_err());
    apply(done(0, large.clone())).await.unwrap();
    let oversized = STANDARD.encode(vec![3; MAX_PART + 1]);
    assert!(
        apply(done(1, vec![oversized, small[1].clone(), small[2].clone()]))
            .await
            .is_err()
    );
    apply(done(1, large.clone())).await.unwrap();
    let data = vec![9; MAX_PART + 1];
    let spill = shuffle::store(&repo, owner.request, &[b"first", &data, b"third"])
        .await
        .unwrap();
    assert_eq!(provider.take_requests(), (1, 0)); // conditional PUT readback
    apply(Action::Complete {
        slot: 2,
        spill: Some(spill),
        buckets: vec![],
        metrics: "[]".into(),
    })
    .await
    .unwrap();
    // Rejected cleanup must roll back every staged chunk deletion.
    assert!(
        change(&h.server, &repo, stale, Action::Release)
            .await
            .is_err()
    );
    let cell = app::repository_cell(&h.server, &repo).unwrap();
    // A successful sibling commits the outer command. A stale cleanup
    // must still leave all the winning attempt's chunks readable below.
    use crate::cells::repository::iceberg_query::{Change, Input, Outcome};
    let sibling = Attempt {
        request: Uuid::now_v7(),
        lease: Uuid::now_v7(),
    };
    let batch = vec![
        Input {
            attempt: stale,
            action: Action::Release,
        },
        Input {
            attempt: sibling,
            action: Action::Claim {
                digest: "other".into(),
                commit: Some("pin".into()),
            },
        },
        Input {
            attempt: sibling,
            action: Action::Release,
        },
    ];
    let outcomes = cell
        .client
        .command::<Change>(&cell.target, app::mutation_identity().unwrap(), batch)
        .await
        .unwrap()
        .output;
    assert_eq!(
        outcomes,
        [
            Outcome::Expired,
            Outcome::Claimed(Some("pin".into())),
            Outcome::Accepted
        ]
    );
    let read = async |select| {
        app::query_output(
            cell.client
                .query::<Inspect>(&cell.target, None, (owner, select))
                .await,
        )
        .unwrap()
    };
    for (b, select) in [Select::Stage(0), Select::Task(4)].into_iter().enumerate() {
        let stage = read(select).await.unwrap();
        let parts = stage.parts.into_iter().collect::<Option<Vec<_>>>().unwrap();
        assert_eq!(parts[0].data, small[b]);
        assert_eq!(parts[1].data, large[b]);
        assert_eq!(parts[1].bytes, MAX_PART * 3);
    }
    assert!(read(Select::Task(6)).await.is_none());
    apply(Action::Defer).await.unwrap();
    assert!(read(Select::Task(4)).await.is_none());
    let next = Attempt {
        lease: Uuid::now_v7(),
        ..owner
    };
    assert!(matches!(
        change(&h.server, &repo, next, Action::Resume)
            .await
            .unwrap(),
        crate::cells::repository::iceberg_query::Outcome::Resumed(_)
    ));
    assert!(apply(Action::Release).await.is_err());
    let resumed = app::query_output(
        cell.client
            .query::<Inspect>(&cell.target, None, (next, Select::Task(4)))
            .await,
    )
    .unwrap()
    .unwrap();
    assert_eq!(resumed.parts[1].as_ref().unwrap().data, large[1]);
    let (id, offset, block) = resumed.parts[2]
        .as_ref()
        .unwrap()
        .external
        .as_ref()
        .unwrap();
    assert_eq!(
        shuffle::read(&repo, next.request, *id, *offset, block)
            .await
            .unwrap(),
        data
    );
    assert_eq!(provider.take_requests(), (1, 0)); // one range GET, no HEAD
    assert!(
        shuffle::read(&repo, next.request, *id, 0, block)
            .await
            .is_err()
    );
    change(&h.server, &repo, next, Action::Release)
        .await
        .unwrap();
    assert!(
        app::query_output(
            cell.client
                .query::<Inspect>(&cell.target, None, (next, Select::Task(4)))
                .await
        )
        .unwrap()
        .is_none()
    );
    let prefix = repo.layout.table_upload_prefix().join("shuffle-v1");
    assert!(repo.store.list_prefix(&prefix).await.unwrap().is_empty());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn native_timing_is_attempt_local_and_excluded_from_the_replay_receipt() {
    use crate::{
        app,
        cells::repository::iceberg_query::{Action, Attempt, Change, Input},
    };
    let h = Harness::with_ci_key("iceberg-timing").await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let cell = app::repository_cell(&h.server, &repo).unwrap();
    let identity = app::mutation_identity().unwrap();
    let attempt = Attempt {
        request: Uuid::now_v7(),
        lease: Uuid::now_v7(),
    };
    let execute = async || {
        let inputs = vec![Input {
            attempt,
            action: Action::Claim {
                digest: "query".into(),
                commit: Some("original".into()),
            },
        }];
        let (receipt, timing) = cell
            .client
            .timed_command::<Change>(&cell.target, identity, inputs)
            .await
            .unwrap();
        assert!(
            !timing.ingress.is_zero() && !timing.transaction.is_zero() && !timing.gate.is_zero(),
            "{timing:?}"
        );
        receipt
    };
    let original = execute().await;
    assert_eq!(original, execute().await);
    cell.client
        .command::<Change>(
            &cell.target,
            app::mutation_identity().unwrap(),
            vec![Input {
                attempt,
                action: Action::Release,
            }],
        )
        .await
        .unwrap();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retry_pins_survive_a_burst_and_rejected_siblings() {
    use crate::{
        app,
        cells::repository::iceberg_query::{Action, Attempt, Change, Input, Outcome},
    };
    let h = Harness::with_ci_key("iceberg-retry").await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let cell = app::repository_cell(&h.server, &repo).unwrap();
    let send = async |batch| {
        cell.client
            .command::<Change>(&cell.target, app::mutation_identity().unwrap(), batch)
            .await
            .unwrap()
            .output
    };
    let claim = |attempt, digest: &str, commit: &str| Input {
        attempt,
        action: Action::Claim {
            digest: digest.into(),
            commit: Some(commit.into()),
        },
    };
    let release = |attempt| Input {
        attempt,
        action: Action::Release,
    };
    let new_attempt = || Attempt {
        request: Uuid::now_v7(),
        lease: Uuid::now_v7(),
    };
    let first = new_attempt();
    for i in 0..33 {
        let attempts = [
            if i == 0 { first } else { new_attempt() },
            new_attempt(),
            new_attempt(),
            new_attempt(),
        ];
        let claims = attempts.map(|a| claim(a, "query", "original"));
        let results = send(claims.into()).await;
        assert!(
            results
                .iter()
                .all(|r| matches!(r,Outcome::Claimed(Some(c)) if c=="original"))
        );
        assert!(
            send(attempts.map(release).into())
                .await
                .iter()
                .all(|r| *r == Outcome::Accepted)
        );
    }
    let retry = Attempt {
        lease: Uuid::now_v7(),
        ..first
    };
    assert_eq!(
        send(vec![
            claim(retry, "other", "new"),
            claim(retry, "query", "new"),
            release(first),
            release(retry)
        ])
        .await,
        [
            Outcome::Conflict,
            Outcome::Claimed(Some("original".into())),
            Outcome::Expired,
            Outcome::Accepted
        ]
    );
    // Mixed batches must invalidate the live scan at a release and
    // preserve an accepted attempt across a rejected duplicate.
    let a = new_attempt();
    let b = new_attempt();
    let next = Attempt {
        lease: Uuid::now_v7(),
        ..a
    };
    assert_eq!(
        send(vec![
            claim(a, "a", "one"),
            claim(a, "a", "one"),
            claim(b, "b", "two"),
            release(a)
        ])
        .await,
        [
            Outcome::Claimed(Some("one".into())),
            Outcome::Busy,
            Outcome::Claimed(Some("two".into())),
            Outcome::Accepted
        ]
    );
    assert_eq!(
        send(vec![
            claim(next, "a", "moved"),
            release(b),
            release(next),
            claim(a, "a", "moved")
        ])
        .await,
        [
            Outcome::Claimed(Some("one".into())),
            Outcome::Accepted,
            Outcome::Accepted,
            Outcome::Claimed(Some("one".into()))
        ]
    );
    assert_eq!(send(vec![release(a)]).await, [Outcome::Accepted]);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn compute_requires_a_current_member_and_revocation_fences_peer_reads() {
    let (h, _s3, _key, alice, _) = setup().await;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let root = "/api/repos/team/private/tables";
    let access = format!("{root}/compute");
    let detail = format!("{root}?rev=dev&namespace=analytics&table=first");
    let query = format!("{root}/query");
    let view = h.json(&detail, &bob).await;
    assert_eq!(view["can_compute"], false);
    let request = json!({"request_id":Uuid::now_v7(),"rev":view["commit"],"inputs":[{"alias":"data","namespace":["analytics"],"table":"first"}],"sql":"SELECT * FROM data"});
    assert_eq!(
        h.write(Method::POST, &query, &bob, request.clone())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let policy = h.json(&access, &alice).await;
    let unknown = json!({"revision":policy["revision"],"subject":"not-a-member","grant":true});
    assert_eq!(
        h.write(Method::PUT, &access, &alice, unknown)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    for weight in [0, 9] {
        assert_eq!(h.write(Method::PUT,&access,&alice,json!({"revision":policy["revision"],"subject":"bob-id","grant":true,"weight":weight})).await.status(),StatusCode::BAD_REQUEST);
    }
    let grant = json!({"revision":policy["revision"],"subject":"bob-id","grant":true,"weight":3});
    assert_eq!(
        h.write(Method::PUT, &access, &bob, grant.clone())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let granted: Value = h
        .write(Method::PUT, &access, &alice, grant.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        h.write(Method::PUT, &access, &alice, grant).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(granted["weights"]["bob-id"], 3);
    assert_eq!(h.json(&detail, &bob).await["can_compute"], true);
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let peer = crate::auth::Principal::table_query(
        repo.id,
        crate::auth::Identity {
            issuer: h.provider.issuer.clone(),
            subject: "bob-id".into(),
            name: "Bob".into(),
        },
    );
    let check = async || crate::iceberg::query::access::require(&h.server, &repo, &peer).await;
    assert!(!check().await.unwrap().can_write(repo.id));
    let remove = json!({"revision":granted["revision"],"subject":"bob-id","grant":false});
    h.write(Method::PUT, &access, &alice, remove)
        .await
        .error_for_status()
        .unwrap();
    assert!(
        h.json(&access, &alice).await["weights"]
            .get("bob-id")
            .is_none()
    );
    assert!(check().await.is_err());
    assert_eq!(
        h.write(Method::POST, &query, &bob, request).await.status(),
        StatusCode::FORBIDDEN
    );
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires agent-browser, the built UI and native SQL worker"]
async fn browser_queries_pinned_rows_with_a_compute_grant() {
    use crate::tests::http::browser::Browser;
    let (h, s3, key, alice, path) = setup().await;
    populate(&h, &s3, &key, &path, "first", &[[41, 42, 43]]).await;
    let access = "/api/repos/team/private/tables/compute";
    let policy = h.json(access, &alice).await;
    h.write(
        Method::PUT,
        access,
        &alice,
        json!({"revision":policy["revision"],"subject":"bob-id","grant":true}),
    )
    .await
    .error_for_status()
    .unwrap();
    *h.provider.mode.lock().await = "member".into();
    let browser = Browser::new("iceberg-sql");
    let url = format!(
        "{}/team/private/tables/dev?namespace=analytics&table=first",
        h.origin
    );
    browser.run(&["open", &url]).await;
    browser.sign_in().await;
    browser.run(&["wait", "--text", "Current schema"]).await;
    browser
        .run(&[
            "find", "role", "tab", "click", "--name", "Preview", "--exact",
        ])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Preview on server",
            "--exact",
        ])
        .await;
    browser
        .run(&[
            "wait",
            "--fn",
            r#"Array.from(document.querySelectorAll('[aria-label="Server preview"] .data-grid tbody tr'), r => r.cells[1].textContent).sort().join(',') === '41,42,43'"#,
        ])
        .await;
    browser
        .run(&["find", "role", "tab", "click", "--name", "SQL", "--exact"])
        .await;
    browser.run(&["wait", "--text", "Run on server"]).await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Run on server",
            "--exact",
        ])
        .await;
    browser.run(&["wait", "--text", "Query profile"]).await;
    browser
        .run(&[
            "wait",
            "--fn",
            r#"Array.from(document.querySelectorAll('[aria-label="SQL workbench"] .data-grid tbody tr'), r => r.cells[1].textContent).sort().join(',') === '41,42,43'"#,
        ])
        .await;
    browser
        .run(&[
            "wait",
            "--fn",
            r#"document.querySelector('[aria-label="SQL workbench"] a[title^="Open or copy"]').href.match(/tables\/[a-f0-9]{40}\?/) && !performance.getEntriesByType('resource').some(r => r.name.includes('/tables/rows'))"#,
        ])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Run in background",
            "--exact",
        ])
        .await;
    browser.run(&["wait", "--text", "Submitted."]).await;
    // Refresh only after a running receipt arrives. The workbench deliberately
    // has no automatic polling after a background submission.
    browser
        .run(&[
            "wait",
            "--fn",
            r#"(() => {
        const buttons = [...document.querySelectorAll("button")];
        if (buttons.some(b => b.textContent.trim() === "View result")) return true;
        if (document.querySelector('[aria-label="SQL workbench"] li :is([data-state="running"],[data-state="queued"])'))
            buttons.find(b => b.textContent.trim() === "Refresh history")?.click();
        return false;
    })()"#,
        ])
        .await;
    browser
        .run(&["eval", "performance.clearResourceTimings()"])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "View result",
            "--exact",
        ])
        .await;
    browser
        .run(&[
            "wait",
            "--fn",
            r#"(() => {
                const rows = document.querySelectorAll('[aria-label="SQL workbench"] li .data-grid tbody tr');
                const reads = performance.getEntriesByType("resource")
                    .map(r => new URL(r.name))
                    .filter(u => u.pathname.endsWith("/tables/queries") && u.searchParams.has("result"));
                return Array.from(rows, r => r.cells[1].textContent).sort().join(",") === "41,42,43"
                    && reads.length === 1 && reads[0].searchParams.get("page") === "first";
            })()"#,
        ])
        .await;
    drop(browser);
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the native SQL worker"]
async fn arrow_pages_repeat_without_rescanning_and_match_the_sealed_export() {
    use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
    use object_store::ObjectStoreExt;
    let provider = Arc::new(crate::iceberg::dependencies::versions::Provider::tables(
        None,
    ));
    let store = crab_storage::Store::new(provider.clone());
    let (mut h, s3, key, alice, path) =
        tables(Harness::with_ci_key_store("iceberg-paged-sql", store).await).await;
    let ids = (0..9_501_i64).collect::<Vec<_>>();
    publish_files(
        &h,
        &s3,
        &key,
        &format!("{path}/first"),
        vec![parquet_rows(&ids)],
        9501,
        1,
    )
    .await;
    let root = "/api/repos/team/private/tables";
    let ack = h.write(Method::POST,&format!("{root}/query?background=true"),&alice,json!({
        "request_id":Uuid::now_v7(),"rev":"dev","inputs":[{"alias":"t","namespace":["analytics"],"table":"first"}],"sql":"SELECT id FROM t ORDER BY id"
    })).await.error_for_status().unwrap().json::<Value>().await.unwrap();
    let id = ack["id"].as_str().unwrap();
    let run = tokio::time::timeout(std::time::Duration::from_secs(45), async {
        loop {
            let run = h.json(&format!("{root}/queries/{id}"), &alice).await;
            if run["state"] != "running" {
                break run;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(run["state"], "completed", "{run}");
    assert!(run["result_bytes"].as_u64().unwrap() > 64 << 10);
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let prefix = repo.layout.repo_path("sql-results/v1");
    let objects = repo.store.list_prefix(&prefix).await.unwrap();
    assert_eq!(objects.len(), 1);
    let object = &objects[0];
    let encrypted = repo
        .store
        .range_get(&object.location, 0..object.size)
        .await
        .unwrap();
    assert_eq!(provider.take_output_requests().0, 1);
    for _ in 0..24 {
        let response = h.write(Method::POST,&format!("{root}/query"),&alice,json!({
            "request_id":Uuid::now_v7(),"rev":"dev","inputs":[{"alias":"t","namespace":["analytics"],"table":"first"}],
            "sql":"SELECT count(*) FROM t"
        })).await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    let recent = h.json(&format!("{root}/queries"), &alice).await;
    assert_eq!(recent.as_array().unwrap().len(), 24);
    assert!(!recent.as_array().unwrap().iter().any(|row| row["id"] == id));
    assert_eq!(
        h.json(&format!("{root}/queries/{id}"), &alice).await["commit"],
        run["commit"]
    );
    let (status, _) = call(&h, &key, Method::DELETE, &format!("{path}/first"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    provider.take_requests();
    let fetch = async |suffix: &str| {
        h.http
            .get(format!("{}{root}/queries?result={id}{suffix}", h.origin))
            .header("cookie", &alice)
            .send()
            .await
            .unwrap()
    };
    let export = fetch("")
        .await
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let schema = StreamReader::try_new(export.as_ref(), None)
        .unwrap()
        .schema();
    let decode = |data: &[u8]| {
        let reader = StreamReader::try_new(data, None).unwrap();
        assert_eq!(reader.schema(), schema);
        reader
            .flat_map(|row| {
                row.unwrap()
                    .column(0)
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .unwrap()
                    .values()
                    .to_vec()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(decode(&export), ids);
    let mut page = "first".to_owned();
    let mut rows = Vec::new();
    for n in 0..10 {
        let suffix = format!("&page={page}");
        let response = fetch(&suffix).await.error_for_status().unwrap();
        assert_eq!(response.headers()["cache-control"], "no-store");
        let next = response
            .headers()
            .get("x-crab-next-page")
            .map(|v| v.to_str().unwrap().to_owned());
        let size = response.headers()["x-crab-result-bytes"]
            .to_str()
            .unwrap()
            .parse::<usize>()
            .unwrap();
        let bytes = response.bytes().await.unwrap();
        assert_eq!(size, bytes.len());
        if n == 1 {
            assert_eq!(fetch(&suffix).await.bytes().await.unwrap(), bytes);
            let mut bad = page.clone().into_bytes();
            bad[5] = if bad[5] == b'A' { b'B' } else { b'A' };
            assert_eq!(
                fetch(&format!("&page={}", String::from_utf8(bad).unwrap()))
                    .await
                    .status(),
                StatusCode::BAD_REQUEST
            );
        }
        let values = decode(&bytes);
        assert_eq!(values.len(), if n == 9 { 501 } else { 1000 });
        rows.extend(values);
        if n == 9 {
            assert!(next.is_none());
        } else {
            page = next.unwrap();
        }
    }
    assert_eq!(rows, ids);
    assert_eq!(provider.take_requests(), (0, 0));
    // One export, ten pages and one repeated page. No invalid cursor GET.
    assert_eq!(provider.take_output_requests(), (0, 12));
    assert_ne!(&encrypted[..export.len()], export.as_ref());
    let mut damaged = encrypted.to_vec();
    damaged[32] ^= 1;
    // Simulate provider damage below Crab’s create-only write boundary.
    repo.store
        .inner()
        .put(&object.location, damaged.into())
        .await
        .unwrap();
    assert!(fetch("").await.status().is_server_error());
    assert_eq!(fetch("&page=first").await.status(), StatusCode::OK);
    h.server
        .node_healthy
        .store(true, std::sync::atomic::Ordering::Release);
    let dispatch = tokio::spawn(crate::iceberg::query::dispatch(
        h.server.clone(),
        h.sql_work.take().unwrap(),
    ));

    // Age the real receipt, keeping the same authenticated cursor and run.
    let cell = crate::app::repository_cell(&h.server, &repo).unwrap();
    let age = |days| {
        cell.client
            .command::<crate::cells::repository::iceberg_history::Age>(
                &cell.target,
                crate::app::mutation_identity().unwrap(),
                (id.parse().unwrap(), days),
            )
    };
    assert_eq!(age(1).await.unwrap().output, (true, true));
    for suffix in ["".to_owned(), "&page=first".into(), format!("&page={page}")] {
        let response = fetch(&suffix).await;
        assert_eq!(response.status(), StatusCode::GONE);
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"]["reason"],
            "RESULT_EXPIRED"
        );
    }
    assert_eq!(
        h.json(&format!("{root}/queries/{id}"), &alice).await["state"],
        "result_expired"
    );
    // The alarm must reclaim the private object without another submission.
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while age(0).await.unwrap().output.0 {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(provider.take_requests(), (0, 0));
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while !repo.store.list_prefix(&prefix).await.unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    let deleted = h
        .write(
            Method::DELETE,
            &format!("{root}/queries?result={id}"),
            &alice,
            Value::Null,
        )
        .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        fetch(&format!("&page={page}")).await.status(),
        StatusCode::NOT_FOUND
    );
    h.server.cancellation.cancel();
    dispatch.await.unwrap().unwrap();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn queued_statement_expires_at_the_original_request_deadline_without_a_worker() {
    use std::time::Duration;
    let (h, _s3, _key, alice, _path) = setup().await;
    let root = "/api/repos/team/private/tables";
    let slots = &h.server.iceberg.background;
    let hold = slots
        .try_acquire_many(slots.available_permits() as u32)
        .unwrap();
    let issued = crate::cells::unix_now_ms().unwrap() - 15 * 60_000 + 15_000;
    let request = uuid::Builder::from_unix_timestamp_millis(issued as u64, &[7; 10]).into_uuid();
    let response = h.write(Method::POST,&format!("{root}/query?background=true&recover=true"),&alice,
        serde_json::json!({"request_id":request,"rev":"dev","inputs":[{"alias":"t","namespace":["analytics"],"table":"first"}],"sql":"SELECT id FROM t"})).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let run = response.json::<Value>().await.unwrap();
    let url = format!("{root}/queries/{}", run["id"].as_str().unwrap());
    assert_eq!(h.json(&url, &alice).await["state"], "queued");
    tokio::time::timeout(Duration::from_secs(35), async {
        loop {
            let status = h.json(&url, &alice).await;
            if status["state"] != "queued" {
                assert_eq!(status["state"], "interrupted");
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .unwrap();
    drop(hold);
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the native worker and repository alarm"]
async fn durable_sql_queue_runs_the_pinned_commit_after_capacity_returns() {
    use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
    use std::time::Duration;
    let (mut h, s3, key, alice, path) = setup().await;
    populate(&h, &s3, &key, &path, "first", &[[2, 3, 5]]).await;
    h.server
        .node_healthy
        .store(true, std::sync::atomic::Ordering::Release);
    let slots = h.server.iceberg.background.clone();
    let hold = slots
        .clone()
        .try_acquire_many_owned(slots.available_permits() as u32)
        .unwrap();
    let root = "/api/repos/team/private/tables";
    let url = format!("{root}/query?background=true&recover=true");
    let submit = async |request| {
        h.write(Method::POST,&url,&alice,json!({
        "request_id":request,"rev":"dev","inputs":[{"alias":"t","namespace":["analytics"],"table":"first"}],
        "sql":"SELECT count(*) FROM t"
    })).await
    };
    let accept = async |request| {
        let response = submit(request).await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        response.json::<Value>().await.unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let request = Uuid::now_v7();
    let id = accept(request).await;
    let status = format!("{root}/queries/{id}");
    let before = h.json(&status, &alice).await;
    assert_eq!(before["state"], "queued");
    let second = accept(Uuid::now_v7()).await;
    assert_eq!(
        submit(Uuid::now_v7()).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(accept(request).await, id);
    let cancel = h
        .write(
            Method::DELETE,
            &format!("{root}/queries/{second}"),
            &alice,
            Value::Null,
        )
        .await;
    assert_eq!(cancel.json::<Value>().await.unwrap()["state"], "cancelled");
    let (removed, _) = call(&h, &key, Method::DELETE, &format!("{path}/first"), None).await;
    assert_eq!(removed, StatusCode::NO_CONTENT);
    // No submit task or worker remains. Start the dispatcher after the branch
    // moves so only the durable queued capture can provide the original rows.
    drop(hold);
    let recovery = tokio::spawn(crate::iceberg::query::dispatch(
        h.server.clone(),
        h.sql_work.take().unwrap(),
    ));
    let done = tokio::time::timeout(Duration::from_secs(55), async {
        loop {
            let run = h.json(&status, &alice).await;
            if !matches!(run["state"].as_str(), Some("queued" | "running")) {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(done["state"], "completed", "{done}");
    assert_eq!(done["commit"], before["commit"]);
    let bytes = h
        .http
        .get(format!("{}{root}/queries?result={id}", h.origin))
        .header("cookie", &alice)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let batch = StreamReader::try_new(bytes.as_ref(), None)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(
        batch
            .column(0)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .value(0),
        3
    );
    h.server.cancellation.cancel();
    recovery.await.unwrap().unwrap();
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the native worker and the real 90-second lease"]
async fn sql_alarm_reopens_the_accepted_commit_after_coordinator_loss() {
    use datafusion::arrow::{array::Float64Array, ipc::reader::StreamReader};
    use std::time::Duration;

    let (mut h, s3, key, alice, path) = setup().await;
    populate(&h, &s3, &key, &path, "first", &[[1, 2, 9]]).await;
    // The HTTP harness skips serve's readiness transition. Recovery only
    // admits work after the local Cell host has started serving.
    h.server
        .node_healthy
        .store(true, std::sync::atomic::Ordering::Release);
    assert!(h.server.accepts_new_cells());
    let recovery = tokio::spawn(crate::iceberg::query::dispatch(
        h.server.clone(),
        h.sql_work.take().unwrap(),
    ));
    h.server
        .iceberg
        .stop_after_sql_acceptance
        .store(true, std::sync::atomic::Ordering::Release);
    let root = "/api/repos/team/private/tables";
    let url = format!("{root}/query?background=true&recover=true");
    let body = json!({"request_id":Uuid::now_v7(),"rev":"dev","inputs":[{"alias":"t","namespace":["analytics"],"table":"first"}],"sql":"SELECT avg(id) FROM t"});
    let submit = async || {
        let response = h.write(Method::POST, &url, &alice, body.clone()).await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        response.json::<Value>().await.unwrap()
    };
    let ack = submit().await;
    let id = ack["id"].as_str().unwrap();
    let status = format!("{root}/queries/{id}");
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let active = async || {
        let objects = repo
            .store
            .list_prefix(&repo.layout.read_retention_prefix())
            .await
            .unwrap();
        crab_remote::repository_gc::reader_claims(&repo.layout, &objects, None)
            .await
            .unwrap()
    };
    let accepted = h.json(&status, &alice).await;
    assert_eq!(accepted["state"], "running");
    let (removed, _) = call(&h, &key, Method::DELETE, &format!("{path}/first"), None).await;
    assert_eq!(removed, StatusCode::NO_CONTENT);
    assert_eq!(submit().await, ack);
    // Both process-local readers are gone. Only the private durable capture
    // may still protect the dropped table during the coordinator outage.
    tokio::time::sleep(Duration::from_secs(6)).await;
    let claims = active().await;
    assert_eq!(claims.len(), 1);
    tokio::time::sleep(Duration::from_secs(83)).await;
    let done = tokio::time::timeout(Duration::from_secs(31), async {
        loop {
            let run = h.json(&status, &alice).await;
            if run["state"] != "running" {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(done["state"], "completed", "{done}");
    assert_eq!(done["commit"], accepted["commit"]);
    let response = h
        .http
        .get(format!("{}{root}/queries?result={id}", h.origin))
        .header("cookie", &alice)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        response.headers()["x-crab-commit"],
        accepted["commit"].as_str().unwrap()
    );
    let bytes = response.bytes().await.unwrap();
    let row = StreamReader::try_new(bytes.as_ref(), None)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(
        row.column(0)
            .as_any()
            .downcast_ref::<Float64Array>()
            .unwrap()
            .value(0),
        4.0
    );
    tokio::time::timeout(Duration::from_secs(8), async {
        while !active().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    h.server.cancellation.cancel();
    recovery.await.unwrap().unwrap();
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the native SQL worker"]
async fn background_retries_keep_one_private_result_and_recheck_access() {
    use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
    let (h, s3, key, alice, path) = setup().await;
    populate(&h, &s3, &key, &path, "first", &[[2, 3, 5]]).await;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let root = "/api/repos/team/private/tables";
    let access = format!("{root}/compute");
    let policy = h.json(&access, &alice).await;
    let grant: Value = h
        .write(
            Method::PUT,
            &access,
            &alice,
            json!({"revision":policy["revision"],"subject":"bob-id","grant":true}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let history = format!("{root}/queries");
    let url = format!("{root}/query?background=true&recover=true");
    let body = json!({"request_id":Uuid::now_v7(),"rev":"dev","inputs":[{"alias":"data","namespace":["analytics"],"table":"first"}],"sql":"SELECT count(*) FROM data"});
    let first = h.write(Method::POST, &url, &bob, body.clone()).await;
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    let ack: Value = first.json().await.unwrap();
    let id = ack["id"].as_str().unwrap();
    let rows = tokio::time::timeout(std::time::Duration::from_secs(50), async {
        loop {
            let runs = h.json(&history, &bob).await;
            assert_eq!(runs[0]["id"], id);
            if runs[0]["state"] != "running" {
                break runs;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(rows[0]["state"], "completed", "{rows}");
    assert!(!rows.to_string().contains("SELECT"));
    let recovery = format!("{history}?statements=true");
    let statements = h.json(&recovery, &bob).await;
    assert_eq!(statements[0]["statement"]["sql"], body["sql"]);
    assert_eq!(statements[0]["statement"]["inputs"][0]["table"], "first");
    assert_eq!(h.json(&recovery, &alice).await, json!([]));
    let result_url = format!("{}{history}?result={id}", h.origin);
    let download = |cookie: &str| h.http.get(&result_url).header("cookie", cookie).send();
    let response = download(&bob).await.unwrap().error_for_status().unwrap();
    assert_eq!(
        response.headers()["x-crab-commit"],
        rows[0]["commit"].as_str().unwrap()
    );
    let metrics: Value =
        serde_json::from_slice(response.headers()["x-crab-table-inputs"].as_bytes()).unwrap();
    assert!(metrics[0]["scan"]["reads"].as_u64().unwrap() <= 8);
    let bytes = response.bytes().await.unwrap();
    let batch = StreamReader::try_new(bytes.as_ref(), None)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(
        batch
            .column(0)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .value(0),
        3
    );
    let retry: Value = h
        .write(Method::POST, &url, &bob, body.clone())
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(retry, ack);
    assert_eq!(h.json(&history, &bob).await, rows);
    assert_eq!(h.json(&history, &alice).await, json!([]));
    assert_eq!(
        download(&alice).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let page = |cookie: &str| {
        h.http
            .get(format!("{result_url}&page=first"))
            .header("cookie", cookie)
            .send()
    };
    assert_eq!(page(&alice).await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(page(&bob).await.unwrap().bytes().await.unwrap(), bytes);
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let cell = crate::app::repository_cell(&h.server, &repo).unwrap();
    let favorite = async |value: bool| {
        h.write(
            Method::PUT,
            &format!("{history}?result={id}&favorite={value}"),
            &bob,
            Value::Null,
        )
        .await
    };
    assert_eq!(favorite(true).await.status(), StatusCode::NO_CONTENT);
    let age = |days| {
        cell.client
            .command::<crate::cells::repository::iceberg_history::Age>(
                &cell.target,
                crate::app::mutation_identity().unwrap(),
                (id.parse().unwrap(), days),
            )
    };
    assert_eq!(age(7).await.unwrap().output, (true, true));
    assert_eq!(page(&bob).await.unwrap().status(), StatusCode::GONE);
    assert_eq!(
        download(&alice).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let favorite_runs = h.json(&recovery, &bob).await;
    assert_eq!(favorite_runs[0]["statement"], statements[0]["statement"]);
    assert_eq!(favorite_runs[0]["state"], "result_expired");
    assert_eq!(favorite(false).await.status(), StatusCode::NO_CONTENT);
    assert_eq!(h.json(&recovery, &bob).await, json!([]));
    assert_eq!(
        download(&bob).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while age(0).await.unwrap().output != (false, false) {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    let mut changed = body;
    changed["sql"] = json!("SELECT id FROM data");
    assert_eq!(
        h.write(Method::POST, &url, &bob, changed).await.status(),
        StatusCode::CONFLICT
    );
    h.write(
        Method::PUT,
        &access,
        &alice,
        json!({"revision":grant["revision"],"subject":"bob-id","grant":false}),
    )
    .await
    .error_for_status()
    .unwrap();
    assert_eq!(page(&bob).await.unwrap().status(), StatusCode::FORBIDDEN);
    assert_eq!(
        download(&bob).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        h.http
            .get(format!("{}{recovery}", h.origin))
            .header("cookie", &bob)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn replacement_coordinator_publishes_once_to_the_original_background_run() {
    use crate::{
        app,
        auth::Identity,
        cells::repository::{
            iceberg_history::{Completion, History, State, Submission},
            iceberg_query::{Action, Attempt, Job, Outcome, Restart},
        },
        iceberg::query::change,
    };
    let h = Harness::with_ci_key("iceberg-background").await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let original = Attempt {
        request: Uuid::now_v7(),
        lease: Uuid::now_v7(),
    };
    let successor = Attempt {
        lease: Uuid::now_v7(),
        ..original
    };
    let submit = |owner, action| change(&h.server, &repo, owner, action);
    submit(
        original,
        Action::Begin {
            digest: "digest".into(),
            commit: Some("pin".into()),
            submission: Submission {
                comparison: None,
                restart: Some(Restart {
                    reader: None,
                    actor: Identity {
                        issuer: "test".into(),
                        subject: "actor".into(),
                        name: "Actor".into(),
                    },
                    ownership: 1,
                    placement: 1,
                }),
                background: true,
                statement: Some(
                    serde_json::from_value(json!({
                        "request_id": original.request, "rev": "dev", "sql": "SELECT id FROM data",
                        "inputs": [{"alias":"data","namespace":["sales"],"table":"orders"}]
                    }))
                    .unwrap(),
                ),
                owner: "actor".into(),
                statement_hash: "hash".into(),
            },
        },
    )
    .await
    .unwrap();
    submit(original, Action::Defer).await.unwrap();
    let replacement = Attempt {
        lease: Uuid::now_v7(),
        ..original
    };
    let Outcome::Restart {
        scope,
        commit,
        statement,
        remaining_ms,
    } = submit(replacement, Action::Resume).await.unwrap()
    else {
        panic!("expected recovery before plan registration");
    };
    assert_eq!(scope.actor.subject, "actor");
    assert_eq!(commit, "pin");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&statement).unwrap()["request_id"],
        original.request.to_string()
    );
    assert!((1..=720_000).contains(&remaining_ms));
    assert!(submit(original, Action::Renew).await.is_err());
    submit(
        replacement,
        Action::Start(Job {
            paged: false,
            background: true,
            actor: Identity {
                issuer: "test".into(),
                subject: "actor".into(),
                name: "Actor".into(),
            },
            ownership: 1,
            placement: 1,
            request: "{}".into(),
            commit: "pin".into(),
            partitions: 2,
            exchange: None,
            pages: Vec::new(),
            fingerprint: "a".repeat(64),
        }),
    )
    .await
    .unwrap();
    submit(replacement, Action::Defer).await.unwrap();
    assert!(matches!(
        submit(successor, Action::Resume).await.unwrap(),
        Outcome::RecoverBackground(_)
    ));
    let publish = |ipc: &str| Action::Finish {
        defer: false,
        done: Completion {
            object: None,
            state: State::Completed,
            inputs: Some("[]".into()),
            result_bytes: 1,
            ipc: Some(ipc.into()),
        },
    };
    assert!(submit(original, publish("YQ==")).await.is_err());
    submit(successor, publish("Yg==")).await.unwrap();
    assert!(submit(successor, publish("YQ==")).await.is_err());
    let cell = app::repository_cell(&h.server, &repo).unwrap();
    let (runs, bytes) = app::query_output(
        cell.client
            .query::<History>(
                &cell.target,
                None,
                ("actor".into(), Some(original.lease), false),
            )
            .await,
    )
    .unwrap();
    assert_eq!(runs.len(), 1);
    assert!(
        matches!(bytes, Some(crate::cells::repository::iceberg_outputs::Stored::Inline(value)) if value == "Yg==")
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn finished_results_are_private_pinned_and_deleted_with_their_blocks() {
    use crate::{
        cells::repository::{
            iceberg_history::{BLOCK, Completion, History, ResultBlocks, State, Submission},
            iceberg_query::{Action, Attempt},
        },
        iceberg::query::{change, read},
    };
    let h = Harness::with_ci_key("iceberg-private-results").await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let submit = |attempt, action| change(&h.server, &repo, attempt, action);
    let first = Attempt {
        request: Uuid::now_v7(),
        lease: Uuid::now_v7(),
    };
    let block = "A".repeat(BLOCK / 3 * 4);
    let read_blocks =
        |owner: &str| read::<ResultBlocks>(&h.server, &repo, (owner.to_owned(), first.lease, 0));
    let edit = |owner: &str, favorite| Action::EditHistory {
        owner: owner.to_owned(),
        favorite,
    };
    for i in 0..=25 {
        let attempt = if i == 0 {
            first
        } else {
            Attempt {
                request: Uuid::now_v7(),
                lease: Uuid::now_v7(),
            }
        };
        let owner = if i == 1 { "another" } else { "actor" };
        submit(
            attempt,
            Action::Begin {
                digest: i.to_string(),
                commit: Some("pin".into()),
                submission: Submission {
                    background: true,
                    restart: None,
                    comparison: None,
                    statement: None,
                    owner: owner.into(),
                    statement_hash: "hash".into(),
                },
            },
        )
        .await
        .unwrap();
        if i == 0 {
            let stage = || Action::StageResult {
                start: 0,
                blocks: vec![block.clone(), "YQ==".into()],
            };
            assert!(
                submit(
                    Attempt {
                        lease: Uuid::now_v7(),
                        ..attempt
                    },
                    stage()
                )
                .await
                .is_err()
            );
            submit(attempt, stage()).await.unwrap();
            assert!(read_blocks("actor").await.unwrap().is_empty());
            assert!(submit(attempt, edit("actor", None)).await.is_err());
        }
        let done = Completion {
            object: None,
            state: State::Completed,
            inputs: Some("[]".into()),
            result_bytes: if i == 0 { BLOCK + 1 } else { 1 },
            ipc: (i != 0).then(|| "YQ==".into()),
        };
        submit(attempt, Action::Finish { done, defer: false })
            .await
            .unwrap();
        if i == 0 {
            submit(first, edit("actor", Some(true))).await.unwrap();
        }
    }
    let (other, _) = read::<History>(&h.server, &repo, ("another".into(), None, false))
        .await
        .unwrap();
    assert_eq!(other.len(), 1);
    assert!(read_blocks("another").await.unwrap().is_empty());
    assert!(submit(first, edit("another", None)).await.is_err());
    assert_eq!(read_blocks("actor").await.unwrap(), [block, "YQ==".into()]);
    submit(first, edit("actor", None)).await.unwrap();
    assert!(read_blocks("actor").await.unwrap().is_empty());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mixed_history_writes_keep_accepted_siblings_and_fence_stale_finishes() {
    use crate::{
        app,
        cells::repository::{
            iceberg_history::{Completion, History, State, Submission},
            iceberg_query::{Action, Attempt, Change, Input, Outcome},
        },
    };
    let h = Harness::with_ci_key("iceberg-history-batch").await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let cell = app::repository_cell(&h.server, &repo).unwrap();
    let new_attempt = || Attempt {
        request: Uuid::now_v7(),
        lease: Uuid::now_v7(),
    };
    let (a, b) = (new_attempt(), new_attempt());
    let begin = |attempt: Attempt| {
        let statement = serde_json::from_value(json!({
            "request_id": attempt.request,
            "rev": "dev",
            "sql": "SELECT id FROM data",
            "inputs": [{
                "alias": "data",
                "namespace": ["sales"],
                "table": "orders",
                "snapshot": "9223372036854775806"
            }]
        }))
        .unwrap();
        Input {
            attempt,
            action: Action::Begin {
                digest: "digest".into(),
                commit: Some("pin".into()),
                submission: Submission {
                    comparison: None,
                    restart: None,
                    owner: "actor".into(),
                    statement: Some(statement),
                    background: false,
                    statement_hash: "hash".into(),
                },
            },
        }
    };
    let finish = |attempt| Input {
        attempt,
        action: Action::Finish {
            defer: false,
            done: Completion {
                object: None,
                state: State::Completed,
                inputs: None,
                result_bytes: 0,
                ipc: None,
            },
        },
    };
    let stale = Attempt {
        lease: Uuid::now_v7(),
        ..a
    };
    let outcomes = cell
        .client
        .command::<Change>(
            &cell.target,
            app::mutation_identity().unwrap(),
            vec![begin(a), finish(stale), begin(b), finish(a)],
        )
        .await
        .unwrap()
        .output;
    assert_eq!(
        outcomes,
        [
            Outcome::Claimed(Some("pin".into())),
            Outcome::Expired,
            Outcome::Claimed(Some("pin".into())),
            Outcome::Accepted,
        ]
    );
    let (runs, _) = cell
        .client
        .query::<History>(&cell.target, None, ("actor".into(), None, false))
        .await
        .unwrap()
        .output;
    assert_eq!(runs.len(), 2);
    assert!(runs[0].id == b.lease && runs[0].state == State::Running);
    assert!(runs[1].id == a.lease && runs[1].state == State::Completed);
    assert!(runs.iter().all(|run| run.statement.is_none()));
    for (owner, count) in [("other", 0), ("actor", 2)] {
        let (runs, _) = cell
            .client
            .query::<History>(&cell.target, None, (owner.into(), None, true))
            .await
            .unwrap()
            .output;
        assert_eq!(runs.len(), count);
        for run in runs {
            let statement = serde_json::to_value(run.statement).unwrap();
            assert_eq!(statement["sql"], "SELECT id FROM data");
            assert_eq!(statement["inputs"][0]["snapshot"], "9223372036854775806");
        }
    }
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "build the debug worker first, starts ten Cell hosts and reads over 16 GiB"]
async fn scalar_checksum_beyond_sixteen_gib() {
    scalar_checksum(false).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "build the debug worker first, starts two Cell hosts and reads over 32 GiB"]
async fn scalar_checksum_beyond_thirty_two_gib_in_background() {
    scalar_checksum(true).await;
}

#[cfg(unix)]
async fn scalar_checksum(background: bool) {
    use datafusion::arrow::{
        array::{Decimal128Array, Int64Array},
        ipc::reader::StreamReader,
    };
    use object_store::ObjectStoreExt;

    let peers = if background { 1 } else { 9 };
    let files = if background { 600 } else { 270 };
    let groups = files * 4;
    crate::server::peer_e2e_tests::query_cluster(&vec![2 << 30; peers], async |h, _| {
        let (h, _s3, key, alice, path) = tables(h).await;
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let url = format!("{path}/first");
        let (_, table) = call(&h, &key, Method::GET, &url, None).await;
        let root = table["metadata"]["location"].as_str().unwrap();
        let put = async |location: &str, bytes: bytes::Bytes| {
            let path =
                crate::iceberg::dependencies::key(repo.id, &repo.layout, root, location).unwrap();
            repo.store.inner().put(&path, bytes.into()).await.unwrap();
        };

        // Distinct keys share immutable Bytes in the in-memory test store.
        // The server still requests and decodes every physical column range.
        const N: i64 = 2 << 20;
        let data = tokio::task::spawn_blocking(|| {
            let ids: Vec<_> = (0..N).collect();
            let columns = [ids.as_slice()];
            bytes::Bytes::from(parquet_groups(
                "message t { REQUIRED INT64 id = 1; }",
                &[columns.as_slice(); 4],
            ))
        })
        .await
        .unwrap();
        let paths: Vec<_> = (0..files)
            .map(|i| format!("{root}/data/{i}.parquet"))
            .collect();
        for location in &paths {
            put(location, data.clone()).await;
        }
        let records = paths
            .iter()
            .map(|path| (path.as_str(), 1, 0, data.len() as i64))
            .collect::<Vec<_>>();
        let manifest = format!("{root}/metadata/files.avro");
        let entries = manifest_records(&records, N * 4);
        let list = manifest_list_bytes(&manifest, entries.len() as i64, 0);
        put(&manifest, entries.into()).await;
        let change = append(&table, 1, None);
        put(
            change["updates"][0]["snapshot"]["manifest-list"]
                .as_str()
                .unwrap(),
            list.into(),
        )
        .await;
        let (status, body) = call(&h, &key, Method::POST, &url, Some(change)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let session = h.json("/api/session", &alice).await;
        let start = std::time::Instant::now();
        let mut url = format!("{}/api/repos/team/private/tables/query", h.origin);
        let mut sql = String::from("SELECT count(*) AS n, sum(id) AS s FROM t");
        if background {
            url.push_str("?background=true");
            sql.push_str(" WHERE id > 0");
        }
        let response = h
            .http
            .post(url)
            .header("cookie", &alice)
            .header("origin", &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header("x-crab-repository-id", repo.id.to_string())
            .timeout(std::time::Duration::from_secs(60))
            .json(&json!({"request_id":Uuid::now_v7(),"rev":"dev",
                "inputs":[{"alias":"t","namespace":["analytics"],"table":"first"}],
                "sql":sql}))
            .send()
            .await
            .unwrap();
        let response = if background {
            assert_eq!(response.status(), StatusCode::ACCEPTED);
            let receipt: Value = response.json().await.unwrap();
            let id = receipt["id"].as_str().unwrap();
            let history = "/api/repos/team/private/tables/queries";
            tokio::time::timeout(
                std::time::Duration::from_secs(crate::iceberg::scan_plan::BACKGROUND_SECONDS + 45),
                async {
                    loop {
                        let runs = h.json(history, &alice).await;
                        assert_eq!(runs[0]["id"], id);
                        if runs[0]["state"] != "running" {
                            assert_eq!(runs[0]["state"], "completed", "{runs}");
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    }
                },
            )
            .await
            .unwrap();
            h.http
                .get(format!("{}{history}?result={id}", h.origin))
                .header("cookie", &alice)
                .send()
                .await
                .unwrap()
        } else {
            response
        };
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{}",
            response.text().await.unwrap()
        );
        let inputs: Value =
            serde_json::from_slice(response.headers()["x-crab-table-inputs"].as_bytes()).unwrap();
        let scan = &inputs[0]["scan"];
        let bytes = response.bytes().await.unwrap();
        eprintln!("Elapsed {:?}, scan {scan}", start.elapsed());
        assert!(
            scan["read_bytes"].as_u64().unwrap() > (if background { 32u64 } else { 16u64 }) << 30
        );
        assert_eq!(scan["remote_tasks"], peers);
        assert_eq!(scan["task_replays"], 0);
        assert_eq!(scan["selected_groups"], groups);
        let mut rows = StreamReader::try_new(bytes.as_ref(), None).unwrap();
        let batch = rows.next().unwrap().unwrap();
        assert_eq!(batch.num_rows(), 1);
        assert!(rows.next().is_none());
        assert_eq!(
            batch
                .column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
                .value(0),
            (N - i64::from(background)) * groups
        );
        assert_eq!(
            batch
                .column(1)
                .as_any()
                .downcast_ref::<Decimal128Array>()
                .unwrap()
                .value(0),
            i128::from(N * (N - 1) / 2) * i128::from(groups)
        );
        h.close().await;
    })
    .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn successive_compactions_preserve_every_row_across_the_file_limit() {
    let (h, s3, key, alice, path) = setup().await;
    let (status, table) = call(&h, &key, Method::POST, &path, Some(create("events"))).await;
    assert_eq!(status, StatusCode::OK, "{table}");
    let files = (0..130).map(|i| parquet_rows(&[i])).collect();
    let url = format!("{path}/events");
    publish_files(&h, &s3, &key, &url, files, 1, 130).await;
    let repo = h.server.repositories.values()[0].clone();
    let settings = "/api/repos/team/private/tables/maintenance";
    // The first pass rewrites two groups (128 + 2 files) atomically.
    // The next can combine their outputs without losing a row.
    for (inputs, count) in [(130, 2), (2, 1)] {
        h.write(
            Method::PUT,
            settings,
            &alice,
            json!({"reference":"refs/heads/dev","compact":true}),
        )
        .await
        .error_for_status()
        .unwrap();
        crate::iceberg::maintenance::run_repository(&h.server, &repo)
            .await
            .unwrap();
        let (_, result) = call(&h, &key, Method::GET, &url, None).await;
        let summary = &result["metadata"]["snapshots"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["summary"];
        let operations = h
            .json("/api/repos/team/private/tables/operations", &alice)
            .await;
        let stats = &operations["maintenance"]["history"][0]["rewrite"];
        assert_eq!(stats["outputs"], count);
        assert_eq!(
            stats["output_bytes"].as_u64().unwrap().to_string(),
            summary["total-files-size"]
        );
        assert!(stats["input_bytes"].as_u64().unwrap() > 0);
        assert_eq!(summary["total-data-files"], count.to_string(), "{summary}");
        assert_eq!(summary["deleted-data-files"], inputs.to_string());
        assert_eq!(summary["added-data-files"], count.to_string());
        assert_eq!(summary["total-records"], "130");
        assert_eq!(
            compacted_rows(&h, &alice, "dev").await,
            (count, (0..130).collect())
        );
        h.write(Method::PUT, settings, &alice, json!({"compact":false}))
            .await
            .error_for_status()
            .unwrap();
    }
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn sql_alarm_refuses_a_reader_with_an_unacknowledged_provider_revision() {
    use crate::{
        cells::repository::iceberg_query::{Action, Attempt, Reader},
        iceberg::query::{change, read, recover},
    };
    use crab_coordination::read_retention::ReadRetentionLease;
    let (h, s3, key, alice, path) = setup().await;
    populate(&h, &s3, &key, &path, "first", &[[1, 2, 9]]).await;
    h.server
        .node_healthy
        .store(true, std::sync::atomic::Ordering::Release);
    h.server
        .iceberg
        .stop_after_sql_acceptance
        .store(true, std::sync::atomic::Ordering::Release);
    let root = "/api/repos/team/private/tables";
    let request = Uuid::now_v7();
    let ack = h.write(Method::POST, &format!("{root}/query?background=true&recover=true"), &alice,
        json!({"request_id":request,"rev":"dev","inputs":[{"alias":"t","namespace":["analytics"],"table":"first"}],"sql":"SELECT id FROM t"}))
        .await.error_for_status().unwrap().json::<Value>().await.unwrap();
    let lease = Uuid::parse_str(ack["id"].as_str().unwrap()).unwrap();
    let attempt = Attempt { request, lease };
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let claim = read::<Reader>(&h.server, &repo, attempt)
        .await
        .unwrap()
        .unwrap();
    // A successful CAS followed by owner loss leaves the provider ahead of
    // the Cell. Recovery cannot adopt that version or release its successor.
    let layout = &repo.layout;
    let renewed = ReadRetentionLease::renew_acknowledged(
        Arc::clone(layout.store().inner()),
        layout.read_retention_claim_path(&claim.owner),
        layout.repo_prefix(),
        &claim.revision,
    )
    .await
    .unwrap();
    change(&h.server, &repo, attempt, Action::Defer)
        .await
        .unwrap();
    recover(&h.server, &repo, request).await;
    let status = h.json(&format!("{root}/queries/{lease}"), &alice).await;
    assert_eq!(status["state"], "failed", "{status}");
    ReadRetentionLease::release_acknowledged(
        Arc::clone(layout.store().inner()),
        layout.read_retention_claim_path(&claim.owner),
        &renewed.revision().unwrap(),
    )
    .await
    .unwrap();
    h.close().await;
}

#[cfg(unix)]
fn monitor_settings() -> Value {
    json!({"revision":Uuid::nil(),"rev":"refs/heads/dev","namespace":"analytics","table":"first","policy":{
        "owner":"Data","classification":"internal","share_results":false,"admin_sql_only":true,
        "rule":{"reference":"refs/heads/dev","namespace":"analytics","table":"first","column":"id","min_rows":5,"max_null_percent":0,"unique":true,"hours":24}
    }})
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn monitor_save_uses_the_current_schema_after_a_column_rename() {
    let provider = Arc::new(crate::iceberg::dependencies::versions::Provider::tables(
        None,
    ));
    let store = crab_storage::Store::new(provider.clone());
    let (h, s3, key, alice, path) =
        tables(Harness::with_ci_key_store("iceberg-monitor-schema", store).await).await;
    populate(&h, &s3, &key, &path, "first", &[[1, 2, 3]]).await;
    let url = format!("{path}/first");
    let (_, table) = call(&h, &key, Method::GET, &url, None).await;
    let id = table["metadata"]["table-uuid"].as_str().unwrap();
    let controls = format!("/api/repos/team/private/tables/controls?id={id}");
    let mut settings = monitor_settings();
    h.write(Method::PUT, &controls, &alice, settings.clone())
        .await
        .error_for_status()
        .unwrap();
    let before = h.json(&controls, &alice).await;
    settings["revision"] = before["revision"].clone();

    let mut schema = table["metadata"]["schemas"][0].clone();
    schema["schema-id"] = json!(1);
    schema["fields"][0]["name"] = json!("event_id");
    let (status, answer) = call(
        &h,
        &key,
        Method::POST,
        &url,
        Some(json!({"updates":[
            {"action":"add-schema","schema":schema}, {"action":"set-current-schema","schema-id":-1}
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    provider.take_requests();
    let response = h
        .write(Method::PUT, &controls, &alice, settings.clone())
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("scheduled column is missing")
    );
    assert_eq!(h.json(&controls, &alice).await, before);

    settings["policy"]["rule"]["column"] = json!("event_id");
    h.write(Method::PUT, &controls, &alice, settings)
        .await
        .error_for_status()
        .unwrap();
    let saved = h.json(&controls, &alice).await;
    assert_eq!(saved["policy"]["rule"]["column"], "event_id");
    assert_eq!(
        provider.take_requests(),
        (0, 0),
        "policy changes read table data"
    );
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the native SQL worker"]
async fn native_monitor_records_duplicate_alerts_and_plans_small_files() {
    let provider = Arc::new(crate::iceberg::dependencies::versions::Provider::tables(
        None,
    ));
    let store = crab_storage::Store::new(provider.clone());
    let (h, s3, key, alice, path) =
        tables(Harness::with_ci_key_store("iceberg-native-monitor", store).await).await;
    populate(&h, &s3, &key, &path, "first", &[[1, 2, 3], [2, 6, 9]]).await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let base = "/api/repos/team/private/tables";
    let table = h
        .json(
            &format!("{base}?rev=dev&namespace=analytics&table=first"),
            &alice,
        )
        .await;
    let commit = table["commit"].as_str().unwrap();
    let id = table["table"]["uuid"].as_str().unwrap();
    let path = format!("{base}/controls?id={id}");
    let mut settings = monitor_settings();
    h.write(Method::PUT, &path, &alice, settings.clone())
        .await
        .error_for_status()
        .unwrap();
    assert_eq!(
        h.write(Method::PUT, &path, &alice, settings.clone())
            .await
            .status(),
        StatusCode::CONFLICT
    );
    crate::iceberg::maintenance::run_repository(&h.server, &repo)
        .await
        .unwrap();
    let status = h.json(&path, &alice).await;
    let check = &status["history"][0];
    assert_eq!(check["rows"], "6", "{status}");
    assert_eq!(check["commit"], commit);
    assert_eq!(check["duplicates"], "1");
    assert_eq!(check["alerts"].as_array().unwrap().len(), 1);
    assert_eq!(status["audit"].as_array().unwrap().len(), 1);
    let detail = format!("{base}?rev=dev&namespace=analytics&table=first");
    assert_eq!(h.json(&detail, &alice).await["table"]["alerts"], 1);
    provider.take_requests();
    let plan = h
        .json(
            &format!("{base}/optimization?rev={commit}&namespace=analytics&table=first"),
            &alice,
        )
        .await;
    assert_eq!(plan["buckets"], json!([2, 0, 0, 0, 0]), "{plan}");
    assert_eq!(
        provider.take_requests(),
        (0, 0),
        "file analysis opened data objects"
    );
    assert_eq!(plan["inputs"], 2);
    assert_eq!(plan["outputs"], 1);
    let monitors = format!("{base}/monitors");
    let dashboard = h.json(&monitors, &alice).await;
    assert_eq!(dashboard[0][0], id);
    assert_eq!(dashboard[0][1]["history"][0], *check);
    assert_eq!(dashboard[0][1]["audit"], json!([]));
    assert_eq!(
        provider.take_requests(),
        (0, 0),
        "dashboard read table files"
    );
    let access = format!("{base}/compute");
    let policy = h.json(&access, &alice).await;
    h.write(
        Method::PUT,
        &access,
        &alice,
        json!({"revision":policy["revision"],"subject":"bob-id","grant":true}),
    )
    .await
    .error_for_status()
    .unwrap();
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let detail = h.json(&detail, &bob).await;
    assert_eq!(detail["can_compute"], false);
    assert_eq!(detail["table"]["alerts"], 0);
    let operations = format!("{base}/operations");
    let summary = h.json(&operations, &alice).await;
    assert_eq!(summary["monitors"], 1);
    assert_eq!(summary["failing"], 1);
    assert_eq!(
        h.http
            .get(format!("{}{operations}", h.origin))
            .header("cookie", &bob)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let restricted = h.json(&path, &bob).await;
    assert_eq!(restricted["audit"], json!([]));
    assert_eq!(restricted["history"], json!([]));
    assert_eq!(h.json(&monitors, &bob).await, json!([]));
    assert_eq!(restricted["policy"]["rule"], Value::Null);
    let request = json!({"request_id":Uuid::now_v7(),"rev":commit,"inputs":[{"alias":"data","namespace":["analytics"],"table":"first"}],"sql":"SELECT * FROM data"});
    assert_eq!(
        h.write(Method::POST, &format!("{base}/query"), &bob, request)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    settings["revision"] = status["revision"].clone();
    settings["policy"]["rule"]["unique"] = json!(false);
    settings["policy"]["share_results"] = json!(true);
    h.write(Method::PUT, &path, &alice, settings.clone())
        .await
        .error_for_status()
        .unwrap();
    // A newly shared policy must not surface the previous private alert.
    let pending = h.json(&monitors, &bob).await;
    assert_eq!(pending[0][1]["history"], json!([]));
    crate::iceberg::maintenance::run_repository(&h.server, &repo)
        .await
        .unwrap();
    let shared = h.json(&path, &bob).await;
    assert_eq!(shared["history"].as_array().unwrap().len(), 2, "{shared}");
    let latest = &shared["history"][0];
    assert_eq!(latest["rows"], "6", "{shared}");
    assert_eq!(latest["duplicates"], Value::Null);
    assert_eq!(latest["alerts"], json!([]));
    assert_eq!(shared["audit"], json!([]));
    let visible = h.json(&monitors, &bob).await;
    assert_eq!(visible[0][1]["history"], json!([latest]));
    assert_eq!(visible[0][1]["audit"], json!([]));
    settings["revision"] = shared["revision"].clone();
    settings["policy"]["rule"] = Value::Null;
    h.write(Method::PUT, &path, &alice, settings)
        .await
        .error_for_status()
        .unwrap();
    assert_eq!(h.json(&monitors, &alice).await, json!([]));
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a native SQL worker"]
async fn weighted_queue_promotes_the_higher_share_first_then_drains_both_accounts() {
    use std::time::Duration;
    let (mut h, s3, key, alice, path) = setup().await;
    populate(&h, &s3, &key, &path, "first", &[[2, 3, 5]]).await;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let root = "/api/repos/team/private/tables";
    let access = format!("{root}/compute");
    let revision = h.json(&access, &alice).await;
    h.write(
        Method::PUT,
        &access,
        &alice,
        json!({"revision":revision["revision"],"subject":"bob-id","grant":true,"weight":4}),
    )
    .await
    .error_for_status()
    .unwrap();
    let slots = h.server.iceberg.background.clone();
    let mut held = slots
        .clone()
        .try_acquire_many_owned(slots.available_permits() as u32)
        .unwrap();
    let submit = async |who: &str| {
        let ack=h.write(Method::POST,&format!("{root}/query?background=true&recover=true"),who,json!({
            "request_id":Uuid::now_v7(),"rev":"dev","inputs":[{"alias":"t","namespace":["analytics"],"table":"first"}],"sql":"SELECT id FROM t"
        })).await.error_for_status().unwrap().json::<Value>().await.unwrap();
        let url = format!("{root}/queries/{}", ack["id"].as_str().unwrap());
        assert_eq!(h.json(&url, who).await["state"], "queued");
        url
    };
    let first = submit(&alice).await;
    let second = submit(&bob).await;
    drop(held.split(1).unwrap());
    h.server
        .node_healthy
        .store(true, std::sync::atomic::Ordering::Release);
    let dispatch = tokio::spawn(crate::iceberg::query::dispatch(
        h.server.clone(),
        h.sql_work.take().unwrap(),
    ));
    let wait = async |url: &str, who: &str| {
        tokio::time::timeout(Duration::from_secs(70), async {
            loop {
                let run = h.json(url, who).await;
                if !matches!(run["state"].as_str(), Some("queued" | "running")) {
                    assert_eq!(run["state"], "completed", "{run}");
                    break run["finished_ms"].as_i64().unwrap();
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        })
        .await
        .unwrap()
    };
    let (low, high) = tokio::join!(wait(&first, &alice), wait(&second, &bob));
    assert!(high < low, "expected higher weight to win the only slot");
    h.server.cancellation.cancel();
    dispatch.await.unwrap().unwrap();
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the native SQL worker"]
async fn streamed_sql_pages_match_a_multi_object_export_and_delete_without_rescanning() {
    use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
    use std::time::Duration;
    let provider = Arc::new(crate::iceberg::dependencies::versions::Provider::tables(
        None,
    ));
    let store = crab_storage::Store::new(provider.clone());
    let (mut h, s3, key, alice, path) =
        tables(Harness::with_ci_key_store("iceberg-stream", store).await).await;
    let ids = (0..300_001i64).collect::<Vec<_>>();
    publish_files(
        &h,
        &s3,
        &key,
        &format!("{path}/first"),
        vec![parquet_rows(&ids)],
        ids.len() as i64,
        1,
    )
    .await;
    let root = "/api/repos/team/private/tables";
    let sql = "SELECT id, id AS b, id AS c, id AS d, id AS e, id AS f, id AS g, id AS h FROM t ORDER BY id";
    let statement = || json!({"request_id":Uuid::now_v7(),"rev":"dev","inputs":[{"alias":"t","namespace":["analytics"],"table":"first"}],"sql":sql});
    let foreground = h
        .write(Method::POST, &format!("{root}/query"), &alice, statement())
        .await;
    assert!(!foreground.status().is_success());
    let ack = h
        .write(
            Method::POST,
            &format!("{root}/query?background=true&recover=true"),
            &alice,
            statement(),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let id = ack["id"].as_str().unwrap();
    let run = tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let run = h.json(&format!("{root}/queries/{id}"), &alice).await;
            if !matches!(run["state"].as_str(), Some("queued" | "running")) {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(run["state"], "completed", "{run}");
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let prefix = repo.layout.repo_path("sql-results/v1");
    assert_eq!(repo.store.list_prefix(&prefix).await.unwrap().len(), 2);
    assert_eq!(provider.take_output_requests().0, 2);
    let (removed, _) = call(&h, &key, Method::DELETE, &format!("{path}/first"), None).await;
    assert_eq!(removed, StatusCode::NO_CONTENT);
    provider.take_requests();
    let url = format!("{root}/queries?result={id}");
    let get = async |suffix: &str| {
        h.http
            .get(format!("{}{url}{suffix}", h.origin))
            .header("cookie", &alice)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
    };
    let bytes = get("").await.bytes().await.unwrap();
    assert_eq!(bytes.len() as u64, run["result_bytes"].as_u64().unwrap());
    assert!(bytes.len() > 16 << 20);
    let decode = |data: &[u8]| {
        let mut values = Vec::new();
        for result in StreamReader::try_new(data, None).unwrap() {
            let batch = result.unwrap();
            assert_eq!(batch.num_columns(), 8);
            values.extend_from_slice(
                batch
                    .column(7)
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .unwrap()
                    .values(),
            );
        }
        values
    };
    assert_eq!(decode(&bytes), ids);
    let mut cursor = "first".to_string();
    let mut values = Vec::new();
    let mut pages = 0;
    loop {
        let suffix = format!("&page={cursor}");
        let response = get(&suffix).await;
        let next = response.headers().get("x-crab-next-page").cloned();
        let data = response.bytes().await.unwrap();
        if pages == 260 {
            assert_eq!(get(&suffix).await.bytes().await.unwrap(), data);
        }
        let page = decode(&data);
        assert!((1..=1000).contains(&page.len()));
        values.extend(page);
        pages += 1;
        let Some(next) = next else {
            break;
        };
        cursor = next.to_str().unwrap().to_string();
    }
    assert_eq!(values, ids);
    assert_eq!(provider.take_output_requests(), (0, pages + 3));
    assert_eq!(provider.take_requests(), (0, 0));
    h.server
        .node_healthy
        .store(true, std::sync::atomic::Ordering::Release);
    let dispatch = tokio::spawn(crate::iceberg::query::dispatch(
        h.server.clone(),
        h.sql_work.take().unwrap(),
    ));
    assert_eq!(
        h.write(Method::DELETE, &url, &alice, Value::Null)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    tokio::time::timeout(Duration::from_secs(30), async {
        while !repo.store.list_prefix(&prefix).await.unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    h.server.cancellation.cancel();
    dispatch.await.unwrap().unwrap();
    h.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts two native Cell hosts and the SQL worker"]
async fn distributed_background_groups_stream_multiple_reducer_chunks_without_a_rescan() {
    use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
    use std::time::Duration;
    let provider = Arc::new(crate::iceberg::dependencies::versions::Provider::shuffle());
    let store = crab_storage::Store::new(provider.clone());
    crate::server::peer_e2e_tests::query_cluster_on(&[2<<30],store,false,async |h,_|{
        let (h,s3,key,alice,path)=tables(h).await;
        let ids=(0..300_000i64).collect::<Vec<_>>();
        let files=ids.chunks(150_000).map(parquet_rows).collect();
        publish_files(&h,&s3,&key,&format!("{path}/first"),files,150_000,1).await;
        let root="/api/repos/team/private/tables";
        let sql="SELECT id, id AS b, id AS c, id AS d, id AS e, id AS f, id AS g, count(*) AS n FROM t GROUP BY id";
        let run=background_query(&h,&alice,sql,json!([{"alias":"t","namespace":["analytics"],"table":"first"}]),1,1).await;
        let id=run["id"].as_str().unwrap();
        let repo=h.server.repositories.get(&("team".into(),"private".into())).unwrap();
        let prefix=repo.layout.table_upload_prefix().join("shuffle-v1");
        tokio::time::timeout(Duration::from_secs(10),async{
            while !repo.store.list_prefix(&prefix).await.unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }).await.unwrap();
        // Four reducer chunks need a verification and one merge read each.
        // Up to two external maps add one verification and two bucket reads each.
        let (gets,heads)=provider.take_requests();
        assert!(matches!(gets,8|11|14),"shuffle GETs {gets}");
        assert_eq!(heads,0);
        assert_eq!(provider.take_output_requests().0,2);
        let bytes=h.http.get(format!("{}{root}/queries?result={id}",h.origin))
            .header("cookie",&alice).send().await.unwrap().error_for_status().unwrap().bytes().await.unwrap();
        assert_eq!(provider.take_output_requests(),(0,2));
        assert_eq!(provider.take_requests(),(0,0));
        assert_eq!(bytes.len() as u64,run["result_bytes"].as_u64().unwrap());
        assert!(bytes.len()>16<<20);
        let mut values=Vec::new();
        for batch in StreamReader::try_new(bytes.as_ref(),None).unwrap(){
            let batch=batch.unwrap();
            let column=|i|batch.column(i).as_any().downcast_ref::<Int64Array>().unwrap().values();
            assert!(column(7).iter().all(|n|*n==1));
            values.extend_from_slice(column(0));
        }
        values.sort_unstable();
        assert_eq!(values,ids);
        h.close().await;
    }).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts native workers and spills sorted Arrow runs"]
async fn distributed_external_sort_interleaves_runs_across_chunks_and_keeps_duplicates() {
    use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
    let provider = Arc::new(crate::iceberg::dependencies::versions::Provider::shuffle());
    let store = crab_storage::Store::new(provider.clone());
    crate::server::peer_e2e_tests::query_cluster_on(&[2 << 30], store, false, async |h, _| {
        let (h, s3, key, alice, path) = tables(h).await;
        let ids = (0..150_000i64).collect::<Vec<_>>();
        let files = vec![parquet_rows(&ids), parquet_rows(&ids)];
        publish_files(&h, &s3, &key, &format!("{path}/first"), files, 150_000, 1).await;
        let sql = "SELECT id AS x, id AS b, id AS c, id AS d, id AS e, id AS f, id AS g, id AS h FROM t ORDER BY x DESC";
        let inputs = json!([{"alias":"t","namespace":["analytics"],"table":"first"}]);
        let run = background_query(&h, &alice, sql, inputs, 1, 0).await;
        let id = run["id"].as_str().unwrap();
        // Two runs of two chunks each, one readback and one merge GET per chunk.
        assert_eq!(provider.take_requests(), (8, 0));
        assert_eq!(provider.take_output_requests().0, 2);
        let bytes = h.http.get(format!("{}/api/repos/team/private/tables/queries?result={id}", h.origin))
            .header("cookie", &alice).send().await.unwrap().error_for_status().unwrap().bytes().await.unwrap();
        assert!(bytes.len() > 16 << 20);
        assert_eq!(provider.take_output_requests(), (0, 2));
        assert_eq!(provider.take_requests(), (0, 0));
        let reader = StreamReader::try_new(bytes.as_ref(), None).unwrap();
        assert!(reader.schema().metadata().contains_key("crab.lineage"));
        let mut values = Vec::new();
        for batch in reader {
            let batch = batch.unwrap();
            let column = batch.column(0).as_any().downcast_ref::<Int64Array>().unwrap();
            values.extend_from_slice(column.values());
        }
        assert!(values.into_iter().eq(ids.into_iter().rev().flat_map(|id| [id, id])));
        h.close().await;
    }).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts three native SQL hosts"]
async fn distributed_skew_splits_the_dominant_file_beside_an_intact_neighbor() {
    use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
    crate::server::peer_e2e_tests::query_cluster(&[2 << 30; 2], async |h, _| {
        let (h, s3, key, alice, path) = tables(h).await;
        let ids = (0..60i64).collect::<Vec<_>>();
        let groups: Vec<_> = ids.chunks(1).map(|g| [g]).collect();
        let refs: Vec<_> = groups.iter().map(|g| g.as_slice()).collect();
        let large = parquet_groups("message t { REQUIRED INT64 id = 1; }", &refs);
        let files = vec![parquet_rows(&[100; 60]), large];
        publish_files(&h, &s3, &key, &format!("{path}/first"), files, 60, 1).await;
        let response = h.write(Method::POST, "/api/repos/team/private/tables/query", &alice, json!({
            "request_id":Uuid::now_v7(), "rev":"dev", "sql":"SELECT id FROM t ORDER BY id LIMIT 120",
            "inputs":[{"alias":"t","namespace":["analytics"],"table":"first"}]
        })).await.error_for_status().unwrap();
        let inputs: Value = serde_json::from_slice(response.headers()["x-crab-table-inputs"].as_bytes()).unwrap();
        let scan = &inputs[0]["scan"];
        assert_eq!(scan["remote_tasks"], 2, "{scan}");
        assert_eq!(scan["files"], 2);
        assert_eq!(scan["groups"], 61);
        assert_eq!(scan["selected_groups"], 61);
        assert_eq!(scan["selected_rows"], 120);
        assert_eq!(scan["manifests"], 2);
        assert_eq!(scan["reads"], 4);
        let bytes = response.bytes().await.unwrap();
        let mut values = Vec::new();
        for batch in StreamReader::try_new(bytes.as_ref(), None).unwrap() {
            let batch = batch.unwrap();
            values.extend_from_slice(batch.column(0).as_any().downcast_ref::<Int64Array>().unwrap().values());
        }
        assert!(values.into_iter().eq(ids.into_iter().chain([100; 60])));
        h.close().await;
    }).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts native workers and verifies hot and cold join pairs"]
async fn distributed_hot_join_exceeds_one_reducer_and_preserves_cold_pairs() {
    use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
    let provider = Arc::new(crate::iceberg::dependencies::versions::Provider::shuffle());
    let store = crab_storage::Store::new(provider.clone());
    crate::server::peer_e2e_tests::query_cluster_on(&[2 << 30], store, false, async |h, _| {
        let (h, s3, key, alice, path) = tables(h).await;
        for name in ["first", "second"] {
            let mut ids = vec![0; 400];
            ids[0] = 1;
            let files = vec![parquet_rows(&ids), parquet_rows(&ids)];
            publish_files(&h, &s3, &key, &format!("{path}/{name}"), files, 400, 1).await;
        }
        let inputs = json!([{"alias":"t","namespace":["analytics"],"table":"first"},
                            {"alias":"u","namespace":["analytics"],"table":"second"}]);
        let columns = (0..16)
            .map(|i| format!("t.id AS k{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("SELECT {columns} FROM t JOIN u ON t.id=u.id");
        let run = background_query(&h, &alice, &sql, inputs, 1, 1).await;
        let id = run["id"].as_str().unwrap();
        // One key alone exceeds the unchanged 64 MiB reducer limit.
        // Each half fits in five 8 MiB chunks, verified and merged once.
        assert_eq!(provider.take_requests(), (20, 0));
        let bytes = h
            .http
            .get(format!(
                "{}/api/repos/team/private/tables/queries?result={id}",
                h.origin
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
        assert!(bytes.len() > 64 << 20);
        let mut counts = [0usize; 2];
        for batch in StreamReader::try_new(bytes.as_ref(), None).unwrap() {
            let batch = batch.unwrap();
            let values = batch
                .column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap();
            for key in values.iter() {
                counts[key.unwrap() as usize] += 1;
            }
        }
        assert_eq!(counts, [798 * 798, 4]);
        h.close().await;
    })
    .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts four SQL hosts and forces a mapper and reducer reassignment"]
async fn distributed_join_shares_two_hot_buckets_while_a_peer_is_busy() {
    use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
    let provider = Arc::new(crate::iceberg::dependencies::versions::Provider::shuffle());
    let store = crab_storage::Store::new(provider.clone());
    crate::server::peer_e2e_tests::query_cluster_on(
        &[2 << 30; 3],
        store,
        false,
        async |h, hosts| {
            let (h, s3, key, alice, path) = tables(h).await;
            for name in ["first", "second"] {
                // 0, 1, 2 and 9 hash to four distinct buckets at this width.
                let mut ids = vec![0; 75];
                ids.extend([1; 75]);
                ids.extend([2, 9]);
                let files = (0..4).map(|_| parquet_rows(&ids)).collect();
                publish_files(&h, &s3, &key, &format!("{path}/{name}"), files, 152, 1).await;
            }
            let peer = hosts[0].server.as_ref().unwrap();
            let permit = peer.iceberg.queries.clone().try_acquire_owned().unwrap();
            assert_eq!(peer.iceberg.queries.available_permits(), 0);
            let inputs = json!([{"alias":"t","namespace":["analytics"],"table":"first"},
                            {"alias":"u","namespace":["analytics"],"table":"second"}]);
            let sql = "SELECT t.id FROM t JOIN u ON t.id=u.id";
            // All three remote slots must finish on two available peers at both
            // barriers, with neither a coordinator replay nor local fallback.
            let run = background_query(&h, &alice, sql, inputs, 3, 3).await;
            drop(permit);
            // Four halves exceed the inline limit. Without sharing, only two
            // buckets spill. Each chunk requires one verification and one merge GET.
            assert_eq!(provider.take_requests(), (8, 0));
            let id = run["id"].as_str().unwrap();
            let bytes = h
                .http
                .get(format!(
                    "{}/api/repos/team/private/tables/queries?result={id}",
                    h.origin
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
            let mut counts = [0usize; 10];
            for batch in StreamReader::try_new(bytes.as_ref(), None).unwrap() {
                let batch = batch.unwrap();
                let column = batch
                    .column(0)
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .unwrap();
                for key in column.iter() {
                    counts[key.unwrap() as usize] += 1;
                }
            }
            assert_eq!(counts, [90_000, 90_000, 16, 0, 0, 0, 0, 0, 0, 16]);
            h.close().await;
        },
    )
    .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts four native hosts and combines two split join groups"]
async fn distributed_hot_join_recombines_two_groups_and_keeps_both_helpers_keys() {
    use datafusion::arrow::{
        array::{Decimal128Array, Int64Array},
        ipc::reader::StreamReader,
    };
    let provider = Arc::new(crate::iceberg::dependencies::versions::Provider::shuffle());
    let store = crab_storage::Store::new(provider.clone());
    crate::server::peer_e2e_tests::query_cluster_on(&[2 << 30; 3], store, false, async |h, _| {
        let (h, s3, key, alice, path) = tables(h).await;
        // Keys 0, 1, 2 and 9 occupy four distinct buckets. The larger
        // side is different for each hot key. Both helpers have cold work.
        for (name, zeros) in [("first", 100), ("second", 80)] {
            let mut ids = vec![0; zeros];
            ids.resize(180, 1);
            ids.extend([2, 9]);
            let files = vec![parquet_rows(&ids); 4];
            publish_files(&h, &s3, &key, &format!("{path}/{name}"), files, 182, 1).await;
        }
        let inputs = json!([{"alias":"t","namespace":["analytics"],"table":"first"},
                            {"alias":"u","namespace":["analytics"],"table":"second"}]);
        let sql = "SELECT count(*) AS n, t.id AS k, sum(u.id) AS total FROM t JOIN u ON t.id=u.id GROUP BY t.id";
        let run = background_query(&h, &alice, sql, inputs, 3, 3).await;
        assert_eq!(h.server.iceberg.group_splits.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert_eq!(provider.take_requests(), (0, 0));
        let id = run["id"].as_str().unwrap();
        let bytes = h.http.get(format!("{}/api/repos/team/private/tables/queries?result={id}", h.origin))
            .header("cookie", &alice).send().await.unwrap().error_for_status().unwrap().bytes().await.unwrap();
        let mut actual = Vec::new();
        for batch in StreamReader::try_new(bytes.as_ref(), None).unwrap() {
            let batch = batch.unwrap();
            let values = |i| batch.column(i).as_any().downcast_ref::<Int64Array>().unwrap();
            let sums = batch.column(2).as_any().downcast_ref::<Decimal128Array>().unwrap();
            for ((k,n),sum) in values(1).iter().zip(values(0)).zip(sums) {
                actual.push((k.unwrap(), n.unwrap(), sum.unwrap()));
            }
        }
        actual.sort();
        assert_eq!(actual, [(0,128000,0),(1,128000,128000),(2,16,32),(9,16,144)]);
        h.close().await;
    }).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts five native hosts and sorts private Arrow checkpoints"]
async fn distributed_external_sort_merges_five_runs_and_expands_narrow_slots() {
    use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
    let provider = Arc::new(crate::iceberg::dependencies::versions::Provider::shuffle());
    let store = crab_storage::Store::new(provider.clone());
    crate::server::peer_e2e_tests::query_cluster_on(
        &[2 << 30; 4],
        store,
        false,
        async |h, hosts| {
            let (h, s3, key, alice, path) = tables(h).await;
            for (name, width, rows, fields) in
                [("first", 5usize, 5000usize, 1), ("second", 2, 150_000, 60)]
            {
                let files = (0..width)
                    .map(|i| {
                        let values = (0..rows)
                            .rev()
                            .map(|v| (v * width + i) as i64)
                            .collect::<Vec<_>>();
                        parquet_rows(&values)
                    })
                    .collect();
                publish_files(
                    &h,
                    &s3,
                    &key,
                    &format!("{path}/{name}"),
                    files,
                    rows as i64,
                    1,
                )
                .await;
                let inputs = json!([{"alias":"t","namespace":["analytics"],"table":name}]);
                let columns = (0..fields)
                    .map(|i| format!("id AS k{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!("SELECT {columns} FROM t ORDER BY k0");
                // The fifth run must be reassigned without changing its slot or
                // the number of runs consumed by the final ordered merge.
                let busy = (width == 5).then(|| {
                    hosts[0]
                        .server
                        .as_ref()
                        .unwrap()
                        .iceberg
                        .queries
                        .clone()
                        .try_acquire_owned()
                        .unwrap()
                });
                // Kill the child during its first intermediate write. Replay
                // must use the same verified inputs without extra shuffle GETs.
                let interrupt = &h.server.iceberg.interrupt_merge;
                interrupt.store(width == 5, std::sync::atomic::Ordering::Release);
                let run = background_query(&h, &alice, &sql, inputs, width - 1, 0).await;
                assert!(!interrupt.load(std::sync::atomic::Ordering::Acquire));
                drop(busy);
                let id = run["id"].as_str().unwrap();
                // The five inline runs use no shuffle storage for intermediate passes.
                // Each larger run needs nine chunks, above the old eight-chunk cap.
                assert_eq!(
                    provider.take_requests(),
                    (if width == 5 { 0 } else { 36 }, 0)
                );
                let bytes = h
                    .http
                    .get(format!(
                        "{}/api/repos/team/private/tables/queries?result={id}",
                        h.origin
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
                if width == 2 {
                    assert!(bytes.len() > 128 << 20);
                }
                let mut next = 0;
                for batch in StreamReader::try_new(bytes.as_ref(), None).unwrap() {
                    let batch = batch.unwrap();
                    let values = batch
                        .column(0)
                        .as_any()
                        .downcast_ref::<Int64Array>()
                        .unwrap();
                    for value in values.iter() {
                        assert_eq!(value, Some(next));
                        next += 1;
                    }
                }
                assert_eq!(next as usize, rows * width);
            }
            h.close().await;
        },
    )
    .await;
}

#[cfg(unix)]
async fn background_query(
    h: &Harness,
    alice: &str,
    sql: &str,
    inputs: Value,
    peers: usize,
    reducers: usize,
) -> Value {
    use std::time::Duration;
    let root = "/api/repos/team/private/tables";
    let ack = h
        .write(
            Method::POST,
            &format!("{root}/query?background=true&recover=true"),
            alice,
            json!({
                "request_id":Uuid::now_v7(),"rev":"dev","sql":sql,"inputs":inputs
            }),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let id = ack["id"].as_str().unwrap();
    let run = tokio::time::timeout(Duration::from_secs(150), async {
        loop {
            let run = h.json(&format!("{root}/queries/{id}"), alice).await;
            if !matches!(run["state"].as_str(), Some("queued" | "running")) {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(run["state"], "completed", "{run}");
    let inputs: Value = serde_json::from_str(run["inputs"].as_str().unwrap()).unwrap();
    assert_eq!(inputs[0]["scan"]["remote_tasks"], peers, "{inputs}");
    assert_eq!(inputs[0]["scan"]["task_replays"], 0, "{inputs}");
    assert_eq!(inputs[0]["scan"]["remote_reducers"], reducers, "{inputs}");

    run
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts two native Cell hosts and the SQL worker"]
async fn distributed_background_join_and_partial_groups_preserve_duplicates_and_empty_buckets() {
    use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
    crate::server::peer_e2e_tests::query_cluster(&[2 << 30], async |h, _| {
        let (h, s3, key, alice, path) = tables(h).await;
        for name in ["first", "second"] {
            populate(&h, &s3, &key, &path, name, &[[7, 7, 7], [7, 7, 7]]).await;
        }
        let input = json!({"alias":"t","namespace":["analytics"],"table":"first"});
        let joined = json!([input,{"alias":"u","namespace":["analytics"],"table":"second"}]);
        for (sql, inputs, expected) in [
            (
                "SELECT t.id FROM t JOIN u ON t.id=u.id",
                joined,
                vec![7; 36],
            ),
            (
                "SELECT count(*) AS n, id FROM t GROUP BY id",
                json!([input]),
                vec![6],
            ),
            (
                "SELECT t.id FROM t JOIN u ON t.id=u.id WHERE t.id < 0",
                json!([input,{"alias":"u","namespace":["analytics"],"table":"second"}]),
                vec![],
            ),
        ] {
            let run = background_query(&h, &alice, sql, inputs, 1, 1).await;
            let id = run["id"].as_str().unwrap();
            let bytes = h
                .http
                .get(format!(
                    "{}/api/repos/team/private/tables/queries?result={id}",
                    h.origin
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
            let mut values = Vec::new();
            for batch in StreamReader::try_new(bytes.as_ref(), None).unwrap() {
                let batch = batch.unwrap();
                values.extend_from_slice(
                    batch
                        .column(0)
                        .as_any()
                        .downcast_ref::<Int64Array>()
                        .unwrap()
                        .values(),
                );
            }
            assert_eq!(values, expected, "{sql}");
        }
        h.close().await;
    })
    .await;
}
