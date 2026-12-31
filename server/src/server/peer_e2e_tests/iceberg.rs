use std::{
    fs::OpenOptions,
    future::pending,
    io::Write as _,
    net::TcpListener,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

use axum::{
    body::{Body, HttpBody as _, to_bytes},
    extract::{Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::FutureExt;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::Notify,
};
use uuid::Uuid;

use super::process::{
    ProcessFixture, get_session, git, git_authenticated, issue_git_token, login, provision, run,
    stop,
};
use crate::tests::{
    git::success as local_git,
    s3::{Key, signed_client},
};

const REPOSITORY: &str = "/api/repos/team/private";
const BEFORE_PUBLISH: u8 = 1;
const AFTER_PUBLISH: u8 = 2;
const DURING_SCAN: u8 = 3;
const STORAGE_UNAVAILABLE: u8 = 4;
const COMPACTION_OUTPUT: u8 = 5;
const COMPACTION_PUBLISH: u8 = 6;
const REPLAY_MISSING: u8 = 7;
const DURING_EXPORT: u8 = 8;

struct StorageGate {
    upstream: String,
    http: reqwest::Client,
    pause: AtomicU8,
    hit: Notify,
}

async fn proxy(State(gate): State<Arc<StorageGate>>, request: Request) -> Response {
    if gate.pause.load(Ordering::Acquire) == STORAGE_UNAVAILABLE {
        gate.hit.notify_one();
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if gate.pause.load(Ordering::Acquire) == REPLAY_MISSING
        && request.method() == Method::GET
        && request.uri().path().contains("/table-catalog-replay/")
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (parts, body) = request.into_parts();
    let target = parts
        .uri
        .path_and_query()
        .map_or("/", |target| target.as_str());
    // The second chunk starts only after the first conditional PUT and its
    // acknowledgement. All reducer receipts must already be durable.
    if parts.method == Method::PUT
        && parts.uri.path().contains("/sql-results/v1/")
        && parts.uri.path().ends_with("-1")
        && gate
            .pause
            .compare_exchange(DURING_EXPORT, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    {
        gate.hit.notify_one();
        return pending().await;
    }
    // Only compaction writes this output. Once that PUT starts, the
    // maintenance commit holds the branch turn through its visibility CAS.
    if parts.method == Method::PUT
        && parts.uri.path().contains("/data/compact-")
        && parts.uri.path().ends_with(".parquet")
    {
        if gate
            .pause
            .compare_exchange(COMPACTION_OUTPUT, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            gate.hit.notify_one();
            return pending().await;
        }
        let _ = gate.pause.compare_exchange(
            COMPACTION_PUBLISH,
            AFTER_PUBLISH,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
    // Keyed receive commits through the coordinator's Prepared → Committed CAS.
    // The preceding ref-head writes only stage the new Git head.
    let visibility = parts.method == Method::PUT
        && parts.uri.path().contains("/v2/transactions/records/")
        && parts.headers.contains_key(header::IF_MATCH);
    if parts.method == Method::GET
        && parts.uri.path().ends_with(".parquet")
        && gate
            .pause
            .compare_exchange(DURING_SCAN, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    {
        gate.hit.notify_one();
        return pending().await;
    }
    let has_body = matches!(parts.method, Method::PUT | Method::POST);
    let needs_empty_length = has_body
        && body.size_hint().exact() == Some(0)
        && !parts.headers.contains_key(header::CONTENT_LENGTH);
    let request = gate
        .http
        .request(parts.method, format!("{}{target}", gate.upstream))
        .headers(parts.headers);
    let mut after = false;
    let request = if visibility && gate.pause.load(Ordering::Acquire) != 0 {
        use crab_metadata::capsule_protocol::{CapsuleTransactionRecord, CapsuleTransactionStatus};
        let bytes = to_bytes(body, 64 * 1024).await.unwrap();
        if CapsuleTransactionRecord::decode(&bytes)
            .is_ok_and(|record| record.status() == CapsuleTransactionStatus::Committed)
        {
            if gate
                .pause
                .compare_exchange(BEFORE_PUBLISH, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                gate.hit.notify_one();
                return pending().await;
            }
            after = gate.pause.load(Ordering::Acquire) == AFTER_PUBLISH;
        }
        request.body(bytes)
    } else if needs_empty_length {
        request.header(header::CONTENT_LENGTH, "0")
    } else if has_body && body.size_hint().exact() != Some(0) {
        request.body(reqwest::Body::wrap_stream(body.into_data_stream()))
    } else {
        request
    };
    let response = request.send().await;
    if after
        && response
            .as_ref()
            .is_ok_and(|response| response.status().is_success())
        && gate
            .pause
            .compare_exchange(AFTER_PUBLISH, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    {
        gate.hit.notify_one();
        return pending().await;
    }
    match response {
        Ok(response) => {
            let mut headers = response.headers().clone();
            headers.remove(header::TRANSFER_ENCODING);
            headers.remove(header::CONNECTION);
            (
                response.status(),
                headers,
                Body::from_stream(response.bytes_stream()),
            )
                .into_response()
        }
        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}

async fn hold_publication(
    gate: &Arc<StorageGate>,
    request: reqwest::RequestBuilder,
    pause: u8,
) -> tokio::task::JoinHandle<reqwest::Result<reqwest::Response>> {
    gate.pause.store(pause, Ordering::Release);
    let state = Arc::clone(gate);
    let mut client = tokio::spawn(async move {
        loop {
            let response = request.try_clone().unwrap().send().await;
            if state.pause.load(Ordering::Acquire) == 0
                || response
                    .as_ref()
                    .is_ok_and(|response| !response.status().is_server_error())
            {
                return response;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
    tokio::time::timeout(Duration::from_secs(150), async {
        tokio::select! {
            biased;
            () = gate.hit.notified() => (),
            response = &mut client => {
                let response = response.unwrap().unwrap();
                let status = response.status();
                let body = response.text().await.unwrap();
                panic!("Iceberg returned {status} before the visibility gate: {body}");
            }
        }
    })
    .await
    .expect("Iceberg visibility PUT never reached the gate");
    client
}

fn request(
    http: &reqwest::Client,
    origin: &str,
    cookie: &str,
    session: &Value,
    method: Method,
    path: &str,
) -> reqwest::RequestBuilder {
    http.request(method, format!("{origin}{path}"))
        .header(header::ORIGIN, origin)
        .header(header::COOKIE, cookie)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
}

fn table_request(
    http: &reqwest::Client,
    key: &Key,
    origin: &str,
    prefix: &str,
    id: &str,
    body: &'static [u8],
) -> reqwest::RequestBuilder {
    signed_client(
        http,
        "execute-api",
        Method::POST,
        &format!("{origin}/api/iceberg/v1/{prefix}/namespaces/recovery/tables"),
        body,
        key,
        &[("idempotency-key", id)],
    )
}

async fn retry_table(
    http: &reqwest::Client,
    key: &Key,
    origin: &str,
    prefix: &str,
    id: &str,
    body: &'static [u8],
) -> Value {
    tokio::time::timeout(Duration::from_secs(150), async {
        loop {
            if let Ok(response) = table_request(http, key, origin, prefix, id, body)
                .send()
                .await
                && !response.status().is_server_error()
            {
                let status = response.status();
                let value: Value = response.json().await.unwrap();
                assert_eq!(status, StatusCode::OK, "{value}");
                return value;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("Iceberg owner replay did not finish")
}

async fn engine_phase(
    fixture: &ProcessFixture,
    key: &Key,
    origin: &str,
    s3: &str,
    peer: &str,
    phase: &str,
) {
    let peer_origin = if fixture.first.origin == origin {
        &fixture.second.origin
    } else {
        &fixture.first.origin
    };
    let output = Command::new(std::env::var_os("CRAB_ICEBERG_PYTHON").unwrap())
        .args(["-u", "-B"])
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/qualify_iceberg.py"))
        .arg(phase)
        .current_dir(fixture.local.path())
        .env("AWS_ACCESS_KEY_ID", &key.id)
        .env("AWS_SECRET_ACCESS_KEY", &key.secret)
        .env_remove("AWS_SESSION_TOKEN")
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .env("CRAB_ICEBERG_SERVER", origin)
        .env("CRAB_ICEBERG_PEER_SERVER", peer_origin)
        .env(
            "CRAB_ICEBERG_PUBLIC_HOST",
            fixture.first.origin.strip_prefix("http://").unwrap(),
        )
        .env("CRAB_ICEBERG_S3", s3)
        .env("CRAB_ICEBERG_PEER_S3", peer)
        .env("SPARK_LOCAL_IP", "127.0.0.1")
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    let details = [output.stdout, output.stderr].concat();
    let details = String::from_utf8_lossy(&details)
        .replace(&key.id, "[key id]")
        .replace(&key.secret, "[secret]");
    assert!(output.status.success(), "Iceberg {phase} failed: {details}");
    eprintln!("{details}");
}

async fn wait_for_maintenance(
    fixture: &ProcessFixture,
    cookie: &str,
    repository: &str,
    peer: &str,
    expected_runs: usize,
    timeout_secs: u64,
) -> Value {
    let host = fixture.first.origin.strip_prefix("http://").unwrap();
    tokio::time::timeout(Duration::from_secs(timeout_secs), async {
        loop {
            let response = fixture
                .client
                .get(format!("{peer}{REPOSITORY}/tables/maintenance"))
                .header(header::HOST, host)
                .header(header::COOKIE, cookie)
                .header("x-crab-repository-id", repository)
                .send()
                .await
                .unwrap();
            let status = response.status();
            // The surviving peer may still be acquiring the Repository Cell.
            if status == StatusCode::SERVICE_UNAVAILABLE {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            let response: Value = response.json().await.unwrap();
            assert!(status.is_success(), "{status}: {response}");
            let history = response["history"].as_array().unwrap();
            if history.len() >= expected_runs {
                assert_eq!(history.len(), expected_runs, "{response}");
                assert!(
                    history.iter().all(|run| run["error"].is_null()),
                    "{response}"
                );
                return response;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .unwrap()
}

async fn qualify_restore(fixture: &ProcessFixture, key: &Key, s3: &str) {
    let raw = std::fs::read_to_string(&fixture.first.config).unwrap();
    let mut config: toml::Value = toml::from_str(&raw).unwrap();
    let source = config["storage"]["url"].as_str().unwrap();
    let artifacts = fixture.local.path().join("table-backup");
    std::fs::create_dir(&artifacts).unwrap();
    // Reuse the full-root copy proof with provider credentials. Keep its
    // isolated destination alive until a fresh server has scanned the rows.
    let mut backup = Command::new(std::env::var_os("CRAB_ICEBERG_PYTHON").unwrap())
        .args(["-u", "-B", "-c"])
        .arg(
            r#"
import json, os, sys
from pathlib import Path
from project_root_backup import copy_root
artifacts = Path(sys.argv[2])
restored, _, cleanup = copy_root(sys.argv[1], artifacts, os.environ)
try:
    inventory = json.loads((artifacts / "source-inventory.json").read_text())
    assert any("/tables/" in key and key.endswith(".parquet") for key in inventory)
    assert any("/tables/" in key and key.endswith(".avro") for key in inventory)
    assert any("/tables/" in key and key.endswith(".metadata.json") for key in inventory)
    print(f"RESTORED {restored}", flush=True)
    sys.stdin.readline()
finally:
    cleanup()
"#,
        )
        .arg(source)
        .arg(&artifacts)
        .current_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests"))
        .env("AWS_ENDPOINT_URL_S3", &fixture.storage_endpoint)
        .stdout(Stdio::piped())
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(backup.stdout.take().unwrap()).lines();
    let restored = tokio::time::timeout(Duration::from_secs(480), async {
        while let Some(line) = stdout.next_line().await.unwrap() {
            if let Some(url) = line.strip_prefix("RESTORED ") {
                return url.to_owned();
            }
            eprintln!("{line}");
        }
        panic!("The Iceberg backup exited before producing its restore URL");
    })
    .await
    .unwrap();
    let fresh_cache = fixture.local.path().join("restored-without-cache");
    assert!(!fresh_cache.exists());
    config["storage"]["url"] = toml::Value::String(restored);
    config["cells"]["data_dir"] = toml::Value::String(fresh_cache.to_str().unwrap().to_owned());
    std::fs::write(&fixture.first.config, toml::to_string(&config).unwrap()).unwrap();
    let server = fixture.start(&fixture.first).await;
    engine_phase(fixture, key, &fixture.first.origin, s3, s3, "merged").await;
    stop(server).await;
    drop(backup.stdin.take());
    assert!(backup.wait().await.unwrap().success());
    eprintln!("Iceberg tables read through a fresh server after full-root backup and restore");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a built Crab Server, isolated RustFS, and the pinned Iceberg engines"]
async fn rustfs_iceberg_release_gate() {
    iceberg_gate(Gate::Engines).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated RustFS, the Iceberg OpenAPI document, PyIceberg and DuckDB"]
async fn rustfs_iceberg_catalog_contract() {
    iceberg_gate(Gate::Catalog("contract")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated RustFS and the pinned Apache REST Compatibility Kit"]
async fn rustfs_iceberg_apache_compatibility() {
    iceberg_gate(Gate::Catalog("compatibility")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a built Crab Server and isolated RustFS"]
async fn rustfs_iceberg_data_review() {
    iceberg_gate(Gate::Catalog("data-review")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a built Crab Server and isolated RustFS"]
async fn rustfs_iceberg_transaction_recovery() {
    iceberg_gate(Gate::Recovery).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires an isolated RustFS, PyIceberg and the native query binaries"]
async fn rustfs_iceberg_query_coordinator_loss() {
    iceberg_gate(Gate::Query).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires an isolated RustFS, PyIceberg and a built Crab Server"]
async fn rustfs_iceberg_mixed_compaction_failover() {
    iceberg_gate(Gate::Mixed).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated RustFS and the crab-server binary"]
async fn supervised_server_rejoins_after_storage_lease_fencing() {
    let (gate, endpoint, _proxy) = storage_gate().await;
    let fixture = ProcessFixture::new("supervised-rejoin").await;
    let replica = &fixture.first;
    let catalog: Value =
        serde_json::from_str(&run(fixture.command(replica).args(["repository", "list"])).await)
            .unwrap();
    let repository = catalog["repositories"][0]["id"].as_str().unwrap();
    let log_path = fixture.local.path().join("supervised.log");
    let mut supervisor = fixture
        .command(replica)
        .env("AWS_ENDPOINT_URL_S3", endpoint)
        .env("RUST_LOG", "warn")
        .arg("supervise")
        .stderr(std::fs::File::create(&log_path).unwrap())
        .spawn()
        .unwrap();
    let verify = async {
        let ready = || async {
            tokio::time::timeout(Duration::from_secs(90), async {
                loop {
                    if fixture
                        .client
                        .get(format!("{}/api/session", replica.origin))
                        .send()
                        .await
                        .is_ok_and(|response| response.status().is_success())
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            })
            .await
            .unwrap();
        };
        ready().await;
        // A ready listener alone does not prove recovery. Confirm a durable
        // reservation before the outage, then replay it on the replacement.
        let origin = replica.origin.as_str();
        let client = &fixture.client;
        let (cookie, session, token) = prepare_writer(&fixture, &["alice-id"]).await;
        let source = fixture.local.path().join("git");
        run(git()
            .args(["init", "--initial-branch=main", "--object-format=sha1"])
            .arg(&source))
        .await;
        std::fs::create_dir_all(source.join(".github/workflows")).unwrap();
        std::fs::write(
            source.join(".github/workflows/ci.yml"),
            "on: workflow_dispatch\njobs: {build: {runs-on: ubuntu-latest, steps: [{run: echo build}]}}",
        ).unwrap();
        local_git(&source, &["add", ".github"]).await;
        local_git(&source, &["commit", "-m", "Queue build before partition"]).await;
        let commit = local_git(&source, &["rev-parse", "HEAD"]).await;
        let remote = format!("{origin}/git/team/private.git");
        run(git_authenticated(token["token"].as_str().unwrap())
            .current_dir(&source)
            .args(["push", &remote, "HEAD:refs/heads/main"]))
        .await;
        let write = |path: &str| {
            request(client, origin, &cookie, &session, Method::POST, path)
                .header("x-crab-repository-id", repository)
        };
        let submission = json!({"submission_id":Uuid::now_v7(),"expected_commit":commit});
        let dispatch = async || {
            let response = write(&format!("{REPOSITORY}/actions/workflows/ci.yml/dispatch"))
                .json(&submission)
                .send()
                .await
                .unwrap();
            let status = response.status();
            let body: Value = response.json().await.unwrap();
            assert_eq!(status, StatusCode::ACCEPTED, "{}", body["error"]);
            body
        };
        let accepted = dispatch().await;
        let id = accepted["run"]["key"]["run"].as_str().unwrap();
        let history = format!("{REPOSITORY}/actions/runs");
        let detail = format!("{history}/{id}");
        let read = async |path: &str| {
            client
                .get(format!("{origin}{path}"))
                .header(header::COOKIE, &cookie)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        };
        let queued = tokio::time::timeout(Duration::from_secs(45), async {
            loop {
                let view = read(&detail).await;
                if view["permits_pending"] == false && view["reserved_jobs"] == json!(["build[0]"])
                {
                    break view;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(queued["run"]["commit"], commit);
        assert_eq!(queued["execution_enabled"], false);
        gate.pause.store(STORAGE_UNAVAILABLE, Ordering::Release);
        tokio::time::timeout(Duration::from_secs(15), gate.hit.notified())
            .await
            .unwrap();
        // Only the child loses authority. Keep storage unavailable until the
        // supervisor has reaped it and begun waiting for a safe replacement.
        tokio::time::timeout(Duration::from_secs(140), async {
            loop {
                assert!(supervisor.try_wait().unwrap().is_none());
                let log = std::fs::read_to_string(&log_path).unwrap();
                if log.contains("serving lease expiry not confirmed") {
                    assert!(log.contains("waiting to recover fenced Crab Server"));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            tokio::net::TcpStream::connect(replica.origin.trim_start_matches("http://"))
                .await
                .is_err()
        );
        gate.pause.store(0, Ordering::Release);
        ready().await;
        assert_eq!(read(&detail).await, queued);
        assert_eq!(dispatch().await, accepted);
        assert_eq!(read(&history).await["runs"].as_array().unwrap().len(), 1);
        let response = write(&format!("{detail}/cancel"))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        tokio::time::timeout(Duration::from_secs(45), async {
            loop {
                let view = read(&detail).await;
                if view["status"] == "cancelled" {
                    assert_eq!(view["reserved_jobs"], json!([]));
                    assert_eq!(view["executor_jobs"], json!([]));
                    break;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
        .await
        .unwrap();
    };
    let outcome = std::panic::AssertUnwindSafe(verify).catch_unwind().await;
    // Dropping the supervisor alone can leave its serving child behind.
    gate.pause.store(0, Ordering::Release);
    if outcome.is_ok() || supervisor.try_wait().unwrap().is_none() {
        stop(supervisor).await;
    }
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

async fn prepare_writer(fixture: &ProcessFixture, subjects: &[&str]) -> (String, Value, Value) {
    let replica = &fixture.first;
    let origin = replica.origin.as_str();
    let client = &fixture.client;
    run(fixture
        .command(replica)
        .args(["cells", "initialize-directory"]))
    .await;
    fixture.prepare_account_audit(replica).await;
    run(fixture
        .command(replica)
        .args(["accounts", "prepare-credentials"]))
    .await;
    for subject in subjects {
        provision(client, origin, subject).await;
    }
    let cookie = login(client, origin, "/team/private").await;
    let session = get_session(client, origin, &cookie).await;
    let token = issue_git_token(
        request(
            client,
            origin,
            &cookie,
            &session,
            Method::POST,
            "/api/git-token",
        )
        .json(&json!({"owner":"team","repository":"private","access":"write"})),
    )
    .await;
    (cookie, session, token)
}

async fn storage_gate() -> (
    Arc<StorageGate>,
    String,
    tokio_util::task::AbortOnDropHandle<()>,
) {
    let gate = Arc::new(StorageGate {
        upstream: std::env::var("AWS_ENDPOINT_URL_S3").unwrap(),
        http: reqwest::Client::builder().no_proxy().build().unwrap(),
        pause: AtomicU8::new(0),
        hit: Notify::new(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let proxy = axum::Router::new()
        .fallback(proxy)
        .with_state(Arc::clone(&gate));
    let handle = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
        axum::serve(listener, proxy).await.unwrap()
    }));
    (gate, endpoint, handle)
}

async fn transaction_recovery(
    fixture: &ProcessFixture,
    gate: &Arc<StorageGate>,
    key: &Key,
    prefix: &str,
    token: &str,
) {
    let a = fixture.first.origin.as_str();
    let b = fixture.second.origin.as_str();
    let mut owner = fixture.start(&fixture.first).await;
    let peer = fixture.start(&fixture.second).await;
    let tables = [("orders", Uuid::now_v7()), ("refunds", Uuid::now_v7())];
    let changes = tables.map(|(name, uuid)| {
        json!({
            "identifier":{"namespace":["recovery"],"name":name},
            "requirements":[{"type":"assert-create"}],
            "updates":[
                {"action":"assign-uuid","uuid":uuid},
                {"action":"add-schema","schema":{"type":"struct","schema-id":0,
                    "fields":[{"id":1,"name":"id","type":"long","required":true}]}},
                {"action":"set-current-schema","schema-id":-1},
                {"action":"add-spec","spec":{"spec-id":0,"fields":[]}},
                {"action":"set-default-spec","spec-id":-1},
                {"action":"add-sort-order","sort-order":{"order-id":0,"fields":[]}},
                {"action":"set-default-sort-order","sort-order-id":-1}
            ]
        })
    });
    let body = serde_json::to_vec(&json!({"table-changes":changes})).unwrap();
    let id = Uuid::now_v7().to_string();
    let submit = |origin: &str, body: &[u8]| {
        signed_client(
            &fixture.client,
            "execute-api",
            Method::POST,
            &format!("{origin}/api/iceberg/v1/{prefix}/transactions/commit"),
            body,
            key,
            &[("idempotency-key", &id)],
        )
    };
    let lost = hold_publication(gate, submit(a, &body), AFTER_PUBLISH).await;
    owner.kill().await.unwrap();
    assert!(lost.await.unwrap().is_err());

    // Advance the branch on the new owner. Rebuilding either assert-create
    // against this head would conflict, even though both pointers landed.
    retry_table(&fixture.client, key, b, prefix, &Uuid::now_v7().to_string(),
        br#"{"name":"later","schema":{"type":"struct","fields":[{"id":1,"name":"id","type":"long","required":true}]}}"#,
    ).await;
    gate.pause.store(REPLAY_MISSING, Ordering::Release);
    let missing = submit(b, &body).send().await.unwrap();
    assert_eq!(missing.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        missing.json::<Value>().await.unwrap()["error"]["type"],
        "CommitStateUnknownException"
    );
    gate.pause.store(0, Ordering::Release);

    let recovered = fixture.start(&fixture.first).await;
    let (left, right) = tokio::join!(submit(a, &body).send(), submit(b, &body).send());
    for response in [left, right] {
        assert_eq!(response.unwrap().status(), StatusCode::NO_CONTENT);
    }
    let changed = serde_json::to_vec(&json!({"table-changes":[changes[0]]})).unwrap();
    let conflict = submit(b, &changed).send().await.unwrap();
    assert_eq!(conflict.status(), StatusCode::BAD_REQUEST);
    let checkout = fixture.local.path().join("transaction");
    run(git_authenticated(token)
        .args([
            "clone",
            "--branch",
            "dev",
            &format!("{b}/git/team/private.git"),
        ])
        .arg(&checkout))
    .await;
    // Seed, namespace, both table creations together, then the later write.
    assert_eq!(
        local_git(&checkout, &["rev-list", "--count", "HEAD"]).await,
        "4"
    );
    for (name, uuid) in tables {
        let path = format!("HEAD^:.iceberg/recovery/{name}.json");
        let pointer: Value =
            serde_json::from_str(&local_git(&checkout, &["show", &path]).await).unwrap();
        assert_eq!(pointer["table-uuid"], uuid.to_string());
        let loaded = signed_client(
            &fixture.client,
            "execute-api",
            Method::GET,
            &format!("{b}/api/iceberg/v1/{prefix}/namespaces/recovery/tables/{name}"),
            b"",
            key,
            &[],
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
        assert_eq!(pointer["metadata-location"], loaded["metadata-location"]);
    }
    stop(recovered).await;
    stop(peer).await;
}

enum Gate {
    Catalog(&'static str),
    Engines,
    Recovery,
    Query,
    Mixed,
}

async fn iceberg_gate(scenario: Gate) {
    let (gate, endpoint, _proxy) = storage_gate().await;
    let mut fixture = ProcessFixture::new("iceberg-release").await;
    let listeners: [TcpListener; 2] =
        std::array::from_fn(|_| TcpListener::bind("127.0.0.1:0").unwrap());
    let [s3_a, s3_b] = listeners
        .each_ref()
        .map(|listener| listener.local_addr().unwrap());
    for (replica, address) in [(&fixture.first, s3_a), (&fixture.second, s3_b)] {
        writeln!(
            OpenOptions::new()
                .append(true)
                .open(&replica.config)
                .unwrap(),
            "\n[s3]\nlisten = \"{address}\"\nurl = \"http://{address}\""
        )
        .unwrap();
    }
    drop(listeners);
    let [s3_a, s3_b] = [s3_a, s3_b].map(|address| format!("http://{address}"));
    let [a, b] = [&fixture.first, &fixture.second].map(|replica| replica.origin.clone());
    let (a, b) = (a.as_str(), b.as_str());
    let repositories: Value = serde_json::from_str(
        &run(fixture.command(&fixture.first).args(["repository", "list"])).await,
    )
    .unwrap();
    let repository = repositories["repositories"][0]["id"].as_str().unwrap();
    let first = fixture.start(&fixture.first).await;
    let (cookie, session, token) = prepare_writer(&fixture, &["alice-id", "bob-id"]).await;
    let token = token["token"].as_str().unwrap();
    let days = if matches!(scenario, Gate::Mixed)
        && std::env::var("CRAB_ICEBERG_MIXED_ENDURANCE").as_deref() == Ok("24h")
    {
        2
    } else {
        1
    };
    let credential: Value = request(
        &fixture.client,
        a,
        &cookie,
        &session,
        Method::POST,
        "/api/s3-access-keys",
    )
    .json(
        &json!({"name":"Iceberg qualification","scope":"write","expires_in_days":days,
            "request_id":Uuid::now_v7(),"expected_sign_in_id":session["sign_in_id"]}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let key = Key {
        id: credential["credential"]["access_key_id"]
            .as_str()
            .unwrap()
            .into(),
        secret: credential["credential"]["secret_access_key"]
            .as_str()
            .unwrap()
            .into(),
    };
    let source = fixture.local.path().join("git");
    run(git()
        .args(["init", "--initial-branch=main", "--object-format=sha1"])
        .arg(&source))
    .await;
    std::fs::write(source.join("README.md"), "Iceberg release qualification\n").unwrap();
    local_git(&source, &["add", "README.md"]).await;
    local_git(
        &source,
        &["commit", "-m", "Seed Iceberg qualification repository"],
    )
    .await;
    let remote = |origin: &str| format!("{origin}/git/team/private.git");
    run(git_authenticated(token).current_dir(&source).args([
        "push",
        &remote(a),
        "HEAD:refs/heads/main",
        "HEAD:refs/heads/dev",
        "HEAD:refs/heads/maintenance",
    ]))
    .await;
    if let Gate::Catalog(phase) = scenario {
        engine_phase(&fixture, &key, a, &s3_a, &s3_b, phase).await;
        stop(first).await;
        return;
    }
    let config: Value = signed_client(
        &fixture.client,
        "execute-api",
        Method::GET,
        &format!("{a}/api/iceberg/v1/config?warehouse=team/private/dev"),
        b"",
        &key,
        &[],
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let prefix = config["overrides"]["prefix"].as_str().unwrap();
    signed_client(
        &fixture.client,
        "execute-api",
        Method::POST,
        &format!("{a}/api/iceberg/v1/{prefix}/namespaces"),
        br#"{"namespace":["recovery"]}"#,
        &key,
        &[],
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    stop(first).await;
    if matches!(scenario, Gate::Query | Gate::Mixed) {
        let raw = std::fs::read_to_string(&fixture.second.config).unwrap();
        std::fs::write(
            &fixture.second.config,
            raw.replace(
                &format!("public_url = \"{b}\""),
                &format!("public_url = \"{a}\""),
            ),
        )
        .unwrap();
        fixture.storage_endpoint = endpoint;
        let mut owner = fixture.start(&fixture.first).await;
        if matches!(scenario, Gate::Mixed) {
            engine_phase(&fixture, &key, a, &s3_a, &s3_b, "prepare-maintenance").await;
            let branch = "refs/heads/maintenance";
            run(git_authenticated(token)
                .current_dir(&source)
                .args(["fetch", &remote(a), branch]))
            .await;
            run(git_authenticated(token).current_dir(&source).args([
                "push",
                &remote(a),
                "FETCH_HEAD:refs/tags/maintenance-before",
            ]))
            .await;
            let mut peer = fixture.start(&fixture.second).await;
            let marker = |name: &str| fixture.local.path().join(name);
            let failover = async {
                tokio::time::timeout(Duration::from_secs(120), async {
                    while !marker("mixed-ready").exists() {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                })
                .await
                .expect("mixed traffic did not start");
                gate.pause.store(COMPACTION_OUTPUT, Ordering::Release);
                let configure = async |settings: Value| {
                    request(
                        &fixture.client,
                        a,
                        &cookie,
                        &session,
                        Method::PUT,
                        &format!("{REPOSITORY}/tables/maintenance"),
                    )
                    .header("x-crab-repository-id", repository)
                    .json(&settings)
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                };
                let compact = json!({"reference":branch, "compact":true});
                configure(compact.clone()).await;
                tokio::time::timeout(Duration::from_secs(150), gate.hit.notified())
                    .await
                    .expect("missing compaction output PUT");
                owner.kill().await.unwrap();
                std::fs::write(marker("mixed-peer"), []).unwrap();
                let takeover = std::time::Instant::now();
                let pending = wait_for_maintenance(&fixture, &cookie, repository, b, 0, 90).await;
                eprintln!(
                    "Mixed peer first maintenance read after kill {:?}",
                    takeover.elapsed()
                );
                assert_eq!(pending["recovering"], true, "{pending}");
                assert!(pending["running_since_ms"].is_i64(), "{pending}");
                eprintln!("Interrupted compaction output, peer owns the repository");

                // The survivor must rebuild the interrupted run. Lose its
                // acknowledgement after publication and recover on the original node.
                gate.pause.store(COMPACTION_PUBLISH, Ordering::Release);
                owner = fixture.start(&fixture.first).await;
                tokio::time::timeout(Duration::from_secs(300), gate.hit.notified())
                    .await
                    .expect("missing recovered compaction publication");
                peer.kill().await.unwrap();
                std::fs::write(marker("mixed-return"), []).unwrap();
                let failback = std::time::Instant::now();
                eprintln!("Interrupted compaction after durable publication");
                let resuming = wait_for_maintenance(&fixture, &cookie, repository, a, 0, 90).await;
                eprintln!(
                    "Mixed return first maintenance read after kill {:?}",
                    failback.elapsed()
                );
                assert_eq!(resuming["recovering"], true, "{resuming}");
                let finished = wait_for_maintenance(&fixture, &cookie, repository, a, 1, 330).await;
                let recovered = &finished["history"][0];
                assert_eq!(recovered["started_ms"], pending["running_since_ms"]);
                assert_eq!(recovered["reference"], branch);
                assert!(
                    recovered["compacted_files"].as_u64().unwrap() >= 2,
                    "{recovered}"
                );
                // Accumulate new files under concurrent traffic before each
                // rewrite. Re-enable the schedule to avoid a daily wait.
                for round in 2..=3 {
                    std::fs::write(marker(&format!("mixed-round-{round}")), []).unwrap();
                    tokio::time::timeout(Duration::from_secs(150), async {
                        while !marker(&format!("mixed-loaded-{round}")).exists() {
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                    })
                    .await
                    .expect("mixed load did not recover");
                    configure(json!({"compact":false})).await;
                    configure(compact.clone()).await;
                    let state =
                        wait_for_maintenance(&fixture, &cookie, repository, a, round, 150).await;
                    let rewrite = &state["history"][0];
                    assert_eq!(rewrite["reference"], branch);
                    assert!(
                        rewrite["compacted_files"].as_u64().unwrap() >= 2,
                        "{rewrite}"
                    );
                    eprintln!("Completed mixed compaction round {round}");
                }
                std::fs::write(marker("mixed-finished"), []).unwrap();
            };
            let traffic = engine_phase(&fixture, &key, a, &s3_a, &s3_b, "mixed");
            let limit = match std::env::var("CRAB_ICEBERG_MIXED_ENDURANCE").as_deref() {
                Ok("24h") => 24 * 3600 + 600,
                Ok("1h") => 4200,
                _ => 1500,
            };
            tokio::time::timeout(Duration::from_secs(limit), async {
                tokio::join!(traffic, failover)
            })
            .await
            .expect("mixed workload did not drain");
            stop(owner).await;
            return;
        }
        engine_phase(&fixture, &key, a, &s3_a, &s3_b, "prepare-query").await;
        // Repository HTTP requests follow the Cell owner. After the first
        // crash B owns the repository and A rejoins as a worker. Gate each
        // owner separately so killing a forwarding client cannot cancel B.
        let (other_gate, other_endpoint, _other_proxy) = storage_gate().await;
        let first_endpoint =
            std::mem::replace(&mut fixture.storage_endpoint, other_endpoint.clone());
        let mut peer = fixture.start(&fixture.second).await;
        fixture.storage_endpoint = first_endpoint;
        for (round, coordinator, survivor, gate) in [
            (0, a, b, &gate),
            (1, b, a, &other_gate),
            (2, a, b, &gate),
            (3, b, a, &other_gate),
        ] {
            let grouped = round == 1;
            if round > 0 {
                owner = if round == 2 {
                    // B must still go through its own gate when it takes
                    // over the final ordered merge.
                    fixture.storage_endpoint = other_endpoint.clone();
                    fixture.start(&fixture.second).await
                } else {
                    if round == 3 {
                        fixture.storage_endpoint = gate.upstream.clone();
                    }
                    fixture.start(&fixture.first).await
                };
                std::mem::swap(&mut owner, &mut peer);
            }
            let sql = if grouped {
                "SELECT id, count(*) AS n FROM t GROUP BY id"
            } else {
                "SELECT count(*) AS n FROM t"
            };
            let build = |origin: &str, id: Uuid, table: &str, sql: &str| {
                request(
                    &fixture.client,
                    a,
                    &cookie,
                    &session,
                    Method::POST,
                    &format!("{REPOSITORY}/tables/query"),
                )
                .header(header::HOST, a.strip_prefix("http://").unwrap())
                .header("x-crab-repository-id", repository)
                .json(&json!({"request_id":id,"rev":"dev","sql":sql,
                "inputs":[{"alias":"t","namespace":["recovery"],"table":table}]}))
                .build()
                .map(|mut req| {
                    *req.url_mut() = format!("{origin}{REPOSITORY}/tables/query")
                        .parse()
                        .unwrap();
                    req
                })
                .unwrap()
            };
            let submit = |origin: &str, id: Uuid| build(origin, id, "query_rows", sql);
            let ready = tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    let reply = fixture
                        .client
                        .execute(submit(coordinator, Uuid::now_v7()))
                        .await
                        .unwrap();
                    if reply.status().is_success() {
                        let inputs: Value = serde_json::from_slice(
                            reply.headers()["x-crab-table-inputs"].as_bytes(),
                        )
                        .unwrap();
                        if inputs[0]["scan"]["remote_tasks"] == 1 {
                            break reply.headers()["x-crab-commit"].clone();
                        }
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            })
            .await
            .expect("the live peer did not accept a query partition");
            // Publish through the durable queue. The next owner must serve
            // the exact sealed IPC stream after the writer process is gone.
            let read = |origin: &str, suffix: &str| {
                fixture
                    .client
                    .get(format!("{origin}{REPOSITORY}/tables/queries{suffix}"))
                    .header(header::HOST, a.strip_prefix("http://").unwrap())
                    .header(header::COOKIE, &cookie)
            };
            let export = async |origin: &str, run: &str| {
                let reply = read(origin, &format!("?result={run}"))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                assert_eq!(reply.headers()["x-crab-commit"], ready);
                reply.bytes().await.unwrap()
            };
            if round == 0 {
                let ordered = build(
                    coordinator,
                    Uuid::now_v7(),
                    "export_rows",
                    "SELECT id FROM t ORDER BY id DESC LIMIT 3",
                );
                let reply = fixture
                    .client
                    .execute(ordered)
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                assert_eq!(reply.headers()["x-crab-commit"], ready);
                let inputs: Value =
                    serde_json::from_slice(reply.headers()["x-crab-table-inputs"].as_bytes())
                        .unwrap();
                assert_eq!(inputs[0]["scan"]["remote_tasks"], 1, "{inputs}");
                let bytes = reply.bytes().await.unwrap();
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
                assert_eq!(ids, [300000, 299999, 299998]);
            }
            let mut large = build(
                coordinator,
                Uuid::now_v7(),
                "export_rows",
                if round == 3 {
                    "SELECT id, id AS b, id AS c, id AS d, id AS e, id AS f, id AS g, id AS h FROM t ORDER BY id DESC"
                } else {
                    "SELECT id, id AS b, id AS c, id AS d, id AS e, id AS f, id AS g, count(*) AS n FROM t GROUP BY id"
                },
            );
            if round >= 2 {
                gate.pause.store(DURING_EXPORT, Ordering::Release);
                large
                    .url_mut()
                    .set_query(Some("background=true&recover=true"));
                let ack = fixture.client.execute(large).await.unwrap();
                assert_eq!(ack.status(), StatusCode::ACCEPTED);
                let job = ack.json::<Value>().await.unwrap();
                let run = job["id"].as_str().unwrap();
                tokio::time::timeout(Duration::from_secs(120), gate.hit.notified())
                    .await
                    .expect("second SQL result chunk");
                let path = format!("/{run}");
                let partial = read(coordinator, &path)
                    .send()
                    .await
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap();
                assert_eq!(partial["state"], "running", "{partial}");
                assert!(
                    !read(coordinator, &format!("?result={run}"))
                        .send()
                        .await
                        .unwrap()
                        .status()
                        .is_success()
                );
                owner.kill().await.unwrap();
                // No client retry or polling while the survivor adopts the
                // reader and rebuilds the encrypted result under its own lease.
                tokio::time::sleep(Duration::from_secs(115)).await;
                let completed = read(survivor, &path)
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap();
                assert_eq!(completed["state"], "completed", "{completed}");
                let inputs: Value =
                    serde_json::from_str(completed["inputs"].as_str().unwrap()).unwrap();
                assert_eq!(inputs[0]["scan"]["reused_tasks"], 2, "{inputs}");
                let bytes = export(survivor, run).await;
                assert_eq!(
                    bytes.len() as u64,
                    completed["result_bytes"].as_u64().unwrap()
                );
                let mut ids = Vec::new();
                for batch in StreamReader::try_new(bytes.as_ref(), None).unwrap() {
                    let batch = batch.unwrap();
                    ids.extend_from_slice(
                        batch
                            .column(0)
                            .as_any()
                            .downcast_ref::<Int64Array>()
                            .unwrap()
                            .values(),
                    );
                }
                if round == 3 {
                    assert!(ids.into_iter().eq((0..300_001).rev()));
                    break;
                }
                ids.sort_unstable();
                assert!(ids.into_iter().eq(0..300_001));
                continue;
            }
            let mut results = Vec::new();
            for mut background in [submit(coordinator, Uuid::now_v7()), large] {
                background
                    .url_mut()
                    .set_query(Some("background=true&recover=true"));
                let accepted = fixture.client.execute(background).await.unwrap();
                assert_eq!(accepted.status(), StatusCode::ACCEPTED);
                let job = accepted.json::<Value>().await.unwrap();
                let run = job["id"].as_str().unwrap();
                tokio::time::timeout(Duration::from_secs(90), async {
                    loop {
                        let status = read(coordinator, &format!("/{run}"))
                            .send()
                            .await
                            .unwrap()
                            .error_for_status()
                            .unwrap()
                            .json::<Value>()
                            .await
                            .unwrap();
                        match status["state"].as_str() {
                            Some("queued" | "running") => {
                                tokio::time::sleep(Duration::from_secs(2)).await
                            }
                            _ => {
                                assert_eq!(status["state"], "completed", "{status}");
                                break;
                            }
                        }
                    }
                })
                .await
                .unwrap();
                let sealed = export(coordinator, run).await;
                assert!(!sealed.is_empty());
                if !results.is_empty() {
                    assert!(sealed.len() > 16 << 20);
                    let response = read(coordinator, &format!("/{run}"))
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap()
                        .json::<Value>()
                        .await
                        .unwrap();
                    let inputs: Value =
                        serde_json::from_str(response["inputs"].as_str().unwrap()).unwrap();
                    assert_eq!(inputs[0]["scan"]["remote_reducers"], 1, "{inputs}");
                }
                results.push((run.to_owned(), sealed));
            }
            let id = Uuid::now_v7();
            gate.pause.store(DURING_SCAN, Ordering::Release);
            let http = fixture.client.clone();
            let interrupted_request = submit(coordinator, id);
            let interrupted = tokio::spawn(async move { http.execute(interrupted_request).await });
            tokio::time::timeout(Duration::from_secs(30), gate.hit.notified())
                .await
                .expect("missing coordinator read");
            owner.kill().await.unwrap();
            assert!(interrupted.await.unwrap().is_err());
            // Do not send a client retry during recovery. Both completion slots
            // must already exist when the first request reaches the surviving peer.
            tokio::time::sleep(Duration::from_secs(115)).await;
            let reply = fixture.client.execute(submit(survivor, id)).await.unwrap();
            assert_eq!(reply.status(), StatusCode::OK);
            assert_eq!(reply.headers()["x-crab-commit"], ready);
            let inputs: Value =
                serde_json::from_slice(reply.headers()["x-crab-table-inputs"].as_bytes()).unwrap();
            assert_eq!(inputs[0]["scan"]["reused_tasks"], 2, "{inputs}");
            let bytes = reply.bytes().await.unwrap();
            for (run, sealed) in results {
                assert_eq!(export(survivor, &run).await, sealed);
            }
            use datafusion::arrow::{array::Int64Array, ipc::reader::StreamReader};
            let rows = StreamReader::try_new(bytes.as_ref(), None).unwrap();
            let mut values = Vec::new();
            for row in rows {
                let row = row.unwrap();
                let column = |index| {
                    row.column(index)
                        .as_any()
                        .downcast_ref::<Int64Array>()
                        .unwrap()
                };
                for i in 0..row.num_rows() {
                    values.push((
                        if grouped { column(0).value(i) } else { 0 },
                        column(usize::from(grouped)).value(i),
                    ));
                }
            }
            values.sort_unstable();
            if grouped {
                assert_eq!(values, (1..=6).map(|id| (id, 1)).collect::<Vec<_>>());
            } else {
                assert_eq!(values, [(0, 6)]);
            }
            eprintln!("Recovered both scan slots after coordinator loss, grouped={grouped}");
        }
        stop(peer).await;
        return;
    }
    fixture.storage_endpoint = endpoint;
    if matches!(scenario, Gate::Recovery) {
        transaction_recovery(&fixture, &gate, &key, prefix, token).await;
        return;
    }
    let mut first = fixture.start(&fixture.first).await;
    let mut second = fixture.start(&fixture.second).await;

    // The provider has seen no visibility PUT when the first process dies.
    let before = Uuid::now_v7().to_string();
    let before_body = br#"{"name":"before_visibility","schema":{"type":"struct","fields":[{"id":1,"name":"id","type":"long","required":true}]}}"#;
    let lost = hold_publication(
        &gate,
        table_request(&fixture.client, &key, a, prefix, &before, before_body),
        BEFORE_PUBLISH,
    )
    .await;
    first.kill().await.unwrap();
    assert!(lost.await.unwrap().is_err());
    let published = retry_table(&fixture.client, &key, b, prefix, &before, before_body).await;
    assert!(published["metadata"]["table-uuid"].is_string());
    eprintln!("A peer recovered the table creation interrupted before publication");

    // The provider accepts the visibility PUT, then the owner dies before it
    // learns the result or answers the caller.
    let after = Uuid::now_v7().to_string();
    let after_body = br#"{"name":"after_visibility","schema":{"type":"struct","fields":[{"id":1,"name":"id","type":"long","required":true}]}}"#;
    let lost = hold_publication(
        &gate,
        table_request(&fixture.client, &key, b, prefix, &after, after_body),
        AFTER_PUBLISH,
    )
    .await;
    // Keep a live peer through the second owner loss so startup never depends
    // on reclaiming all catalog partitions from two stopped servers at once.
    first = fixture.start(&fixture.first).await;
    second.kill().await.unwrap();
    assert!(lost.await.unwrap().is_err());
    let replayed = retry_table(&fixture.client, &key, a, prefix, &after, after_body).await;
    assert!(replayed["metadata"]["table-uuid"].is_string());
    assert_eq!(
        retry_table(&fixture.client, &key, a, prefix, &after, after_body).await,
        replayed
    );
    assert_eq!(
        retry_table(&fixture.client, &key, a, prefix, &before, before_body).await,
        published
    );
    let dev = fixture.local.path().join("dev-checkout");
    run(git_authenticated(token)
        .args(["clone", "--branch", "dev", &remote(a)])
        .arg(&dev))
    .await;
    assert_eq!(local_git(&dev, &["rev-list", "--count", "HEAD"]).await, "4");
    eprintln!("Receipt replay preserved both results and one Git commit per creation");

    // Only the first replica is running. Pin the two original files before
    // letting its scheduler publish a replacement through the storage gate.
    engine_phase(&fixture, &key, a, &s3_a, &s3_b, "prepare-maintenance").await;
    let branch = "refs/heads/maintenance";
    run(git_authenticated(token)
        .current_dir(&source)
        .args(["fetch", &remote(a), branch]))
    .await;
    let original = local_git(&source, &["rev-parse", "FETCH_HEAD"]).await;
    run(git_authenticated(token).current_dir(&source).args([
        "push",
        &remote(a),
        "FETCH_HEAD:refs/tags/maintenance-before",
    ]))
    .await;
    let maintenance = format!("{REPOSITORY}/tables/maintenance");
    gate.pause.store(AFTER_PUBLISH, Ordering::Release);
    request(
        &fixture.client,
        a,
        &cookie,
        &session,
        Method::PUT,
        &maintenance,
    )
    .header("x-crab-repository-id", repository)
    .json(&json!({"reference":branch, "compact":true}))
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    tokio::time::timeout(Duration::from_secs(150), gate.hit.notified())
        .await
        .unwrap();
    // Engines connect to both replicas through one public authority in a
    // deployment. Preserve that signed Host while dialing either local port.
    let second_config = std::fs::read_to_string(&fixture.second.config).unwrap();
    let public_url = format!("public_url = \"{a}\"");
    std::fs::write(
        &fixture.second.config,
        second_config.replace(&format!("public_url = \"{b}\""), &public_url),
    )
    .unwrap();
    fixture.storage_endpoint = gate.upstream.clone();
    second = fixture.start(&fixture.second).await;
    first.kill().await.unwrap();
    // Keep the original owner down through lease expiry. A new run would
    // see one file, so only receipt replay can report two compacted files.
    let interrupted = wait_for_maintenance(&fixture, &cookie, repository, b, 0, 90).await;
    assert!(interrupted["running_since_ms"].is_i64(), "{interrupted}");
    let finished = wait_for_maintenance(&fixture, &cookie, repository, b, 1, 300).await;
    let recovered = &finished["history"][0];
    assert_eq!(recovered["started_ms"], interrupted["running_since_ms"]);
    assert!(recovered["finished_ms"].as_i64().unwrap() >= interrupted["due_ms"].as_i64().unwrap());
    assert_eq!(recovered["reference"], branch);
    assert_eq!(recovered["compacted_files"], 2, "{recovered}");
    first = fixture.start(&fixture.first).await;
    run(git_authenticated(token)
        .current_dir(&source)
        .args(["fetch", &remote(a), branch]))
    .await;
    assert_eq!(
        local_git(&source, &["show", "-s", "--format=%P", "FETCH_HEAD"]).await,
        original
    );
    eprintln!("A peer recovered one compaction commit after publication");
    engine_phase(&fixture, &key, a, &s3_a, &s3_b, "engines").await;
    // Exercise the browser data boundary with the deletion vector written
    // by Spark, using the browser session instead of the catalog credential.
    let preview_params = [
        ("rev", "dev"),
        ("namespace", "qualification"),
        ("table", "v3_events"),
    ];
    let view: Value = fixture
        .client
        .get(format!("{a}{REPOSITORY}/tables"))
        .header(header::COOKIE, &cookie)
        .query(&preview_params)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let commit = view["commit"].as_str().unwrap();
    let response = fixture
        .client
        .get(format!("{a}{REPOSITORY}/tables/rows"))
        .header(header::COOKIE, &cookie)
        .query(&[
            ("rev", commit),
            ("namespace", "qualification"),
            ("table", "v3_events"),
        ])
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.bytes().await.unwrap();
    assert!(
        status.is_success(),
        "{status}: {}",
        String::from_utf8_lossy(&body)
    );
    let mut reader = body.as_ref();
    let schema_len = u32::from_le_bytes(reader[..4].try_into().unwrap()) as usize;
    let schema: Value = serde_json::from_slice(&reader[4..4 + schema_len]).unwrap();
    assert_eq!(schema["fields"][1]["initial-default"], "previous");
    assert_eq!(schema["fields"][1]["write-default"], "new");
    reader = &reader[4 + schema_len..];
    let mut live_ids = Vec::new();
    let mut deleted_ids = Vec::new();
    while !reader.is_empty() {
        let size = u32::from_le_bytes(reader[..4].try_into().unwrap()) as usize;
        let deletes = u32::from_le_bytes(reader[4..8].try_into().unwrap()) as usize;
        let (positions, content) = reader[8..].split_at(deletes * 4);
        let (data, rest) = content.split_at(size);
        let data =
            parquet::file::reader::SerializedFileReader::new(bytes::Bytes::copy_from_slice(data))
                .unwrap();
        use parquet::{file::reader::FileReader, record::Field};
        let (positions, remainder) = positions.as_chunks::<4>();
        assert!(remainder.is_empty());
        let positions: std::collections::BTreeSet<_> = positions
            .iter()
            .map(|bytes| u32::from_le_bytes(*bytes) as usize)
            .collect();
        for (position, row) in data.get_row_iter(None).unwrap().enumerate() {
            let row = row.unwrap();
            let id = row
                .get_column_iter()
                .find_map(|(name, field)| match (name.as_str(), field) {
                    ("id", Field::Long(id)) => Some(*id),
                    _ => None,
                })
                .unwrap();
            if positions.contains(&position) {
                deleted_ids.push(id);
            } else {
                live_ids.push(id);
            }
        }
        reader = rest;
    }
    live_ids.sort_unstable();
    assert_eq!(live_ids, [0, 2, 3, 4, 5]);
    assert_eq!(deleted_ids, [1]);
    run(git_authenticated(token)
        .current_dir(&dev)
        .args(["fetch", &remote(a), "refs/heads/dev"]))
    .await;
    run(git_authenticated(token).current_dir(&dev).args([
        "push",
        &remote(a),
        "FETCH_HEAD:refs/tags/iceberg-before",
    ]))
    .await;
    local_git(&dev, &["reset", "--hard", "FETCH_HEAD"]).await;
    let pointer = dev.join(".iceberg/qualification/events.json");
    let mut wrong: Value = serde_json::from_slice(&std::fs::read(&pointer).unwrap()).unwrap();
    let location = wrong["metadata-location"].as_str().unwrap();
    let rest = location
        .strip_prefix("s3://")
        .unwrap()
        .split_once('/')
        .unwrap()
        .1;
    wrong["metadata-location"] = json!(format!("s3://{}--tables/{rest}", Uuid::now_v7().simple()));
    std::fs::write(&pointer, serde_json::to_vec(&wrong).unwrap()).unwrap();
    local_git(&dev, &["add", ".iceberg/qualification/events.json"]).await;
    local_git(
        &dev,
        &["commit", "-m", "Attempt to promote a foreign table"],
    )
    .await;
    let output = git_authenticated(token)
        .current_dir(&dev)
        .args(["push", &remote(a), "HEAD:refs/heads/foreign-table"])
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("another repository's table storage"));
    engine_phase(&fixture, &key, a, &s3_a, &s3_b, "advance").await;
    let cookie = login(&fixture.client, a, "/team/private").await;
    let session = get_session(&fixture.client, a, &cookie).await;
    let write = |method, path: &str| {
        request(&fixture.client, a, &cookie, &session, method, path)
            .header("x-crab-repository-id", repository)
    };
    let pulls = format!("{REPOSITORY}/pulls");
    write(Method::POST, &pulls)
        .json(
            &json!({"request_id":Uuid::now_v7(),"title":"Promote Iceberg data","body":"",
            "base_ref":"refs/heads/main","head_ref":"refs/heads/dev"}),
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let pull_url = format!("{pulls}/1");
    let pull: Value = write(Method::GET, &pull_url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let members = format!("{REPOSITORY}/members");
    let mut membership: Value = write(Method::GET, &members)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    for member in membership["members"].as_array_mut().unwrap() {
        if member["subject"] == "bob-id" {
            member["access"] = json!("write");
        }
    }
    write(Method::PUT, &members)
        .json(&json!({"expected_revision":membership["revision"],"members":membership["members"],"groups":membership["groups"]}))
        .send().await.unwrap().error_for_status().unwrap();
    *fixture.provider.mode.lock().await = "member".into();
    let bob = login(&fixture.client, a, "/team/private").await;
    let bob_session = get_session(&fixture.client, a, &bob).await;
    request(&fixture.client, a, &bob, &bob_session, Method::POST, &format!("{pull_url}/reviews"))
        .header("x-crab-repository-id", repository)
        .json(&json!({"request_id":Uuid::now_v7(),"body":"","state":"approved","commit_oid":pull["head_oid"]}))
        .send().await.unwrap().error_for_status().unwrap();
    let pull: Value = write(Method::GET, &pull_url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    write(Method::POST, &format!("{pull_url}/merge"))
        .json(
            &json!({"request_id":Uuid::now_v7(),"method":"fast_forward","version":pull["version"],
            "base_oid":pull["base_oid"],"head_oid":pull["head_oid"]}),
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    engine_phase(&fixture, &key, b, &s3_b, &s3_a, "merged").await;
    write(Method::PUT, &maintenance)
        .json(&json!({"retention":{"min_snapshots":1,"max_snapshot_age_hours":1}}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let status = wait_for_maintenance(&fixture, &cookie, repository, b, 2, 60).await;
    assert_eq!(&status["history"][1], recovered);
    let retained = &status["history"][0];
    assert_eq!(retained["expired_snapshots"], 0, "{retained}");
    assert_eq!(retained["reference"], "refs/heads/main");
    stop(first).await;
    stop(second).await;
    qualify_restore(&fixture, &key, &s3_a).await;
}
