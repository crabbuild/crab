use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::Write as _,
    net::TcpListener,
    os::unix::process::ExitStatusExt as _,
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};

use axum::http::{StatusCode, header};
use reqwest::{Client, Method, RequestBuilder};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::{
    process::{Child, Command},
    sync::watch,
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::process::{ProcessFixture, Replica, get_session, login, provision, run, stop};

struct Browser<'a> {
    client: &'a Client,
    origin: &'a str,
    cookie: String,
}

impl Browser<'_> {
    async fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let session = get_session(self.client, self.origin, &self.cookie).await;
        self.client
            .request(method, format!("{}{path}", self.origin))
            .header(header::ORIGIN, self.origin)
            .header(header::COOKIE, &self.cookie)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
    }

    async fn token(&self) -> (String, String) {
        let session = get_session(self.client, self.origin, &self.cookie).await;
        let response = self
            .request(Method::POST, "/api/personal-access-tokens")
            .await
            .json(
                &json!({"name":"Hub qualification","scopes":["repo"],"expires_in_days":1,
                "request_id":Uuid::now_v7(),"expected_sign_in_id":session["sign_in_id"]}),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let value: Value = response.json().await.unwrap();
        let credential = &value["credential"];
        (
            credential["id"].as_str().unwrap().into(),
            credential["token"].as_str().unwrap().into(),
        )
    }
}

async fn client_phase(
    phase: &str,
    endpoint: &str,
    token: &str,
    ca: &Path,
    work: &Path,
) -> Result<(), String> {
    let executable = if phase == "legacy" {
        "CRAB_HF_LEGACY_PYTHON"
    } else {
        "CRAB_HF_PYTHON"
    };
    let log = work.join(format!("hub-{phase}.log"));
    let output = Command::new(std::env::var_os(executable).unwrap())
        .args(["-I", "-u"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/huggingface/tests/qualification.py"))
        .args([phase, "alice"])
        .arg(work)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("TMPDIR", std::env::temp_dir())
        .env("HOME", work)
        .env(
            "HF_HOME",
            work.join(if phase.starts_with("dedup-") {
                phase
            } else {
                "cache"
            }),
        )
        .env("HF_ENDPOINT", endpoint)
        .env("HF_TOKEN", token)
        .env("SSL_CERT_FILE", ca)
        .env("REQUESTS_CA_BUNDLE", ca)
        .env("HF_HUB_DISABLE_TELEMETRY", "1")
        .env("HF_HUB_DISABLE_PROGRESS_BARS", "1")
        .stdout(Stdio::from(File::create(&log).unwrap()))
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
        .wait_with_output()
        .await
        .unwrap();
    let log = std::fs::read_to_string(log)
        .unwrap()
        .replace(token, "[token]");
    if !output.status.success() {
        return Err(format!(
            "{phase} failed:\n{log}\n{}",
            String::from_utf8_lossy(&output.stderr).replace(token, "[token]")
        ));
    }
    eprint!("{phase} passed\n{log}");
    Ok(())
}

fn commit(
    client: &Client,
    endpoint: &str,
    repo: &str,
    token: &str,
    header: Value,
    path: &str,
) -> RequestBuilder {
    let operation =
        json!({"key":"file", "value":{"path":path, "encoding":"base64", "content":"aGk="}});
    client
        .post(format!("{endpoint}/api/models/{repo}/commit/main"))
        .bearer_auth(token)
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .body(format!(
            "{}\n{operation}\n",
            json!({"key":"header", "value":header})
        ))
}

// Hub clients use their platform verifier, so ingress has its own RSA test CA.
async fn ingress_certificate(
    work: &Path,
) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let ca = work.join("hub-ca.pem");
    let ca_key = work.join("hub-ca-key.pem");
    let certificate = work.join("hub.pem");
    let private_key = work.join("hub-key.pem");
    let request = work.join("hub.csr");
    let extensions = work.join("hub.ext");
    std::fs::write(&extensions,
        "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost\n").unwrap();
    run(Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-sha256",
            "-days",
            "1",
            "-subj",
            "/CN=Crab Hub Test CA",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-out",
        ])
        .arg(&ca)
        .arg("-keyout")
        .arg(&ca_key))
    .await;
    run(Command::new("openssl")
        .args([
            "req",
            "-new",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-subj",
            "/CN=localhost",
            "-out",
        ])
        .arg(&request)
        .arg("-keyout")
        .arg(&private_key))
    .await;
    run(Command::new("openssl")
        .args([
            "x509",
            "-req",
            "-sha256",
            "-days",
            "1",
            "-CAcreateserial",
            "-in",
        ])
        .arg(request)
        .arg("-CA")
        .arg(&ca)
        .arg("-CAkey")
        .arg(ca_key)
        .arg("-extfile")
        .arg(extensions)
        .arg("-out")
        .arg(&certificate))
    .await;
    (ca, certificate, private_key)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires crab-server, isolated S3-compatible storage, Caddy, and pinned Hub Python environments"]
async fn rustfs_hub_clients_operate_through_https_and_repository_handoff() {
    let fixture = ProcessFixture::new("huggingface").await;
    let (ca, certificate, private_key) = ingress_certificate(fixture.local.path()).await;
    let config = fixture.local.path().join("Caddyfile");
    let ports: [TcpListener; 5] =
        std::array::from_fn(|_| TcpListener::bind("127.0.0.1:0").unwrap());
    let [http_a, https_a, http_b, https_b, ingress] =
        ports.each_ref().map(|port| port.local_addr().unwrap());
    let a = format!("https://localhost:{}", https_a.port());
    let b = format!("https://localhost:{}", https_b.port());
    let endpoint = format!("https://localhost:{}", ingress.port());
    use std::fmt::Write as _;
    let mut caddyfile = String::from("{\n admin off\n auto_https disable_redirects\n}\n");
    for (replica, backend, public) in [(&fixture.first, http_a, &a), (&fixture.second, http_b, &b)]
    {
        writeln!(
            OpenOptions::new()
                .append(true)
                .open(&replica.config)
                .unwrap(),
            "\n[huggingface]\nlisten = \"{backend}\"\nurl = \"{endpoint}\""
        )
        .unwrap();
        writeln!(
            &mut caddyfile,
            "{public} {{\n bind 127.0.0.1\n tls {:?} {:?}\n reverse_proxy {backend}\n}}",
            certificate, private_key
        )
        .unwrap();
    }
    // The direct TLS probes select an ingress replica. The stock clients and
    // all advertised URLs use the same load-balanced public authority.
    writeln!(
        &mut caddyfile,
        "{endpoint} {{\n bind 127.0.0.1\n tls {:?} {:?}\n reverse_proxy {http_a} {http_b} {{\n lb_policy round_robin\n lb_try_duration 3s\n health_uri /livez\n health_interval 1s\n health_timeout 1s\n fail_duration 5s\n }}\n}}",
        certificate, private_key
    ).unwrap();
    std::fs::write(&config, caddyfile).unwrap();
    drop(ports);
    let mut proxy = Command::new("caddy")
        .args(["run", "--adapter", "caddyfile", "--config"])
        .arg(config)
        .env("XDG_DATA_HOME", fixture.local.path().join("caddy-data"))
        .env("XDG_CONFIG_HOME", fixture.local.path().join("caddy-config"))
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(fixture.local.path().join("caddy.log")).unwrap(),
        ))
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let root = reqwest::Certificate::from_pem(&std::fs::read(&ca).unwrap()).unwrap();
    let client = Client::builder()
        .use_rustls_tls()
        .add_root_certificate(root)
        .no_proxy()
        .timeout(Duration::from_secs(45))
        .build()
        .unwrap();
    let large = match std::env::var("CRAB_HF_TEST_LARGE").as_deref() {
        Ok("warm") => Some(LargeRun::Warm),
        Ok("1") => Some(LargeRun::OwnerStop),
        _ => None,
    };
    let mut first = fixture.start(&fixture.first).await;
    let public = &fixture.first.origin;
    run(fixture
        .command(&fixture.first)
        .args(["cells", "initialize-directory"]))
    .await;
    fixture.prepare_account_audit(&fixture.first).await;
    run(fixture
        .command(&fixture.first)
        .args(["accounts", "prepare-credentials"]))
    .await;
    for subject in ["alice-id", "bob-id"] {
        provision(&fixture.client, public, subject).await;
    }
    let alice = Browser {
        client: &fixture.client,
        origin: public,
        cookie: login(&fixture.client, public, "/").await,
    };
    alice
        .request(Method::POST, "/api/profile")
        .await
        .json(&json!({"request_id":Uuid::now_v7(),"handle":"alice","name":"Alice"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let (id, token) = alice.token().await;
    *fixture.provider.mode.lock().await = "member".into();
    let bob = Browser {
        client: &fixture.client,
        origin: public,
        cookie: login(&fixture.client, public, "/").await,
    };
    let (_, read_token) = bob.token().await;
    let organization_id = Uuid::now_v7();
    alice
        .request(Method::POST, "/api/organizations")
        .await
        .json(&json!({"id":organization_id,"handle":"hf-team","name":"HF qualification"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    alice
        .request(
            Method::PUT,
            &format!("/api/organizations/{organization_id}/repository-policy"),
        )
        .await
        .json(
            &json!({"version":0,"member_creation":false,"member_transfer":false,
            "baseline":null,"default_branch":"trunk"}),
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let org = "hf-team/private";
    client
        .post(format!("{a}/api/repos/create"))
        .bearer_auth(&token)
        .json(&json!({"name":"private","organization":"hf-team","visibility":"private"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .post(format!("{a}/api/repos/create"))
        .bearer_auth(&token)
        .json(&json!({"name":"chunk-dedup","visibility":"private"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let dedup_repo = repository_cell(&fixture, &fixture.first, "alice/chunk-dedup").await;
    let mut large_repositories = Vec::new();
    if large.is_some() {
        // The serving replica is alone when it initializes both Repository Cells.
        for (name, kind) in [("large-checkpoint", "model"), ("large-parquet", "dataset")] {
            client
                .post(format!("{a}/api/repos/create"))
                .bearer_auth(&token)
                .json(&json!({"name":name,"type":kind,"visibility":"private"}))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            large_repositories
                .push(repository_cell(&fixture, &fixture.first, &format!("alice/{name}")).await);
        }
    }
    let mut second = fixture.start(&fixture.second).await;

    let info = format!("{b}/api/models/{org}");
    let current: Value = client
        .get(&info)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(current["sha"].is_string());
    let implicit: Value = client
        .get(format!("{info}/revision/main"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let configured: Value = client
        .get(format!("{info}/revision/trunk"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(implicit["sha"], configured["sha"]);
    assert_eq!(
        client.get(&info).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .get(&info)
            .bearer_auth(&read_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let repository = repository_cell(&fixture, &fixture.first, org).await;
    let members = format!("/api/repos/{org}/members");
    let access: Value = alice
        .request(Method::GET, &members)
        .await
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    alice
        .request(Method::PUT, &members)
        .await
        .header("x-crab-repository-id", repository.to_string())
        .json(
            &json!({"expected_revision": access["revision"], "groups": [],
            "members": [{"subject": "bob-id", "name": "Bob", "access": "read"}]}),
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .get(&info)
        .bearer_auth(&read_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        commit(
            &client,
            &b,
            org,
            &read_token,
            json!({"summary":"denied"}),
            "denied.txt"
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::FORBIDDEN
    );

    let expected = json!({"summary":"Concurrent write", "parentCommit":current["sha"]});
    let (one, two) = tokio::join!(
        commit(&client, &a, org, &token, expected.clone(), "one.txt").send(),
        commit(&client, &b, org, &token, expected, "two.txt").send()
    );
    let mut statuses = [one.unwrap().status(), two.unwrap().status()];
    statuses.sort_unstable();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::PRECONDITION_FAILED]);
    // Once a real main exists, default metadata and implicit writes select it.
    client
        .post(format!("{a}/api/models/{org}/branch/main"))
        .bearer_auth(&token)
        .json(&json!({"startingPoint":current["sha"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let with_main: Value = client
        .get(&info)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(with_main["sha"], current["sha"]);

    // A partial native LFS transfer must leave the object available for retry.
    let payload = b"completed body";
    let oid = format!("{:x}", Sha256::digest(payload));
    let batch_url = format!("{b}/{org}.git/info/lfs/objects/batch");
    let batch = json!({"operation":"upload","objects":[{"oid":oid,"size":payload.len()}],"transfers":["basic"]});
    let plan: Value = client
        .post(&batch_url)
        .bearer_auth(&token)
        .json(&batch)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let object = plan["objects"][0]["actions"]["upload"]["href"]
        .as_str()
        .unwrap();
    let stream = futures_util::stream::iter([
        Ok(bytes::Bytes::from_static(b"partial")),
        Err(std::io::Error::other("simulated interrupted input")),
    ]);
    let interrupted = client
        .put(object)
        .header(header::CONTENT_LENGTH, payload.len())
        .body(reqwest::Body::wrap_stream(stream))
        .send()
        .await;
    assert!(!interrupted.is_ok_and(|response| response.status().is_success()));
    let retry: Value = client
        .post(&batch_url)
        .bearer_auth(&token)
        .json(&batch)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let retry = retry["objects"][0]["actions"]["upload"]["href"]
        .as_str()
        .unwrap();
    assert_eq!(
        url::Url::parse(retry).unwrap().path(),
        url::Url::parse(object).unwrap().path()
    );
    client
        .put(retry)
        .body(payload.as_slice())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    client_phase("legacy", &endpoint, &token, &ca, fixture.local.path())
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    client_phase("applications", &endpoint, &token, &ca, fixture.local.path())
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let work = fixture.local.path();
    client_phase("dedup-seed", &endpoint, &token, &ca, work)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let config: crate::Config =
        toml::from_str(&std::fs::read_to_string(&fixture.second.config).unwrap()).unwrap();
    let storage = crate::storage_root::StorageRoot::build(&config.storage).unwrap();
    let baseline = crate::huggingface::staged_xorb_bytes(&storage, dedup_repo).await;
    assert!(baseline >= 16 * 1024 * 1024, "seed xorb bytes {baseline}");
    let prefix = (0..16_384u32)
        .flat_map(|index| Sha256::digest(index.to_le_bytes()))
        .collect::<Vec<_>>();
    let hit = crab_xet::chunker::GearChunker::new().feed(&prefix)[0]
        .hash
        .hex();
    dedup_probe(&client, &a, &token, &hit, "owner").await;
    if let Some(mode) = large {
        large_under_load(
            &fixture,
            ProbeLoad {
                client: &client,
                endpoint: &endpoint,
                token: &token,
                hash: &hit,
            },
            &ca,
            &mut first,
            &mut second,
            large_repositories.try_into().unwrap(),
            mode,
        )
        .await;
        if mode == LargeRun::OwnerStop {
            first = fixture.start(&fixture.first).await;
        }
    }

    let refresh = format!("/api/models/{org}/xet-read-token/main");
    let before: Value = client
        .get(format!("{a}{refresh}"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    fixture.handoff(&fixture.first, first).await;
    let after: Value = client
        .get(format!("{b}{refresh}"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(after["exp"].as_u64().unwrap() > before["exp"].as_u64().unwrap());
    assert_ne!(after["accessToken"], before["accessToken"]);
    dedup_probe(&client, &b, &token, &hit, "replacement").await;
    // Probe both round-robin slots so the ingress can exclude the drained
    // backend before the stock client sends its first post-handoff write.
    for _ in 0..2 {
        let live: Value = client
            .get(format!("{endpoint}/livez"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(live, json!({"status": "ok"}));
    }
    client_phase("dedup-reuse", &endpoint, &token, &ca, work)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let reused = crate::huggingface::staged_xorb_bytes(&storage, dedup_repo).await - baseline;
    assert!(
        reused > 0 && reused < baseline / 2,
        "cold client staged {reused} bytes after a {baseline} byte seed"
    );
    eprintln!(
        "Hub dedup staged {baseline} bytes for the seed and {reused} bytes for the revised file after handoff"
    );
    let restarted = fixture.start(&fixture.first).await;
    client
        .get(format!("{a}{refresh}"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let legacy = "alice/legacy";
    let stored = client
        .head(format!("{b}/{legacy}/resolve/main/legacy.bin"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let hash = stored.headers()["x-xet-hash"].to_str().unwrap();
    let grant: Value = client
        .get(format!("{b}/api/models/{legacy}/xet-read-token/main"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let cas = grant["casUrl"].as_str().unwrap();
    let bearer = grant["accessToken"].as_str().unwrap();
    let cas_url = format!("{cas}/v1/reconstructions/{hash}");
    let reconstruction: Value = client
        .get(&cas_url)
        .bearer_auth(bearer)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let signed = reconstruction["fetch_info"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()[0]["url"]
        .as_str()
        .unwrap();
    let chunk = client
        .get(signed)
        .send()
        .await
        .map_err(reqwest::Error::without_url)
        .unwrap()
        .error_for_status()
        .map_err(reqwest::Error::without_url)
        .unwrap();
    assert!(
        !chunk
            .bytes()
            .await
            .map_err(reqwest::Error::without_url)
            .unwrap()
            .is_empty()
    );

    let v2_cas_url = format!("{cas}/v2/reconstructions/{hash}");
    let v2: Value = client
        .get(&v2_cas_url)
        .bearer_auth(bearer)
        .header(header::RANGE, "bytes=1-4096")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v2["offset_into_first_range"], 1);
    let fetch = &v2["xorbs"].as_object().unwrap().values().next().unwrap()[0];
    let v2_signed = fetch["url"].as_str().unwrap();
    let start = fetch["ranges"][0]["bytes"]["start"].as_u64().unwrap();
    let end = fetch["ranges"][0]["bytes"]["end"].as_u64().unwrap();
    let v2_fetch = client
        .get(v2_signed)
        .header(header::RANGE, format!("bytes={start}-{end}"));
    let partial = v2_fetch
        .try_clone()
        .unwrap()
        .send()
        .await
        .map_err(reqwest::Error::without_url)
        .unwrap();
    assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
    assert!(
        partial.headers()[header::CONTENT_RANGE]
            .to_str()
            .unwrap()
            .starts_with(&format!("bytes {start}-{end}/"))
    );
    assert_eq!(
        partial
            .bytes()
            .await
            .map_err(reqwest::Error::without_url)
            .unwrap()
            .len() as u64,
        end - start + 1
    );
    assert_eq!(
        client
            .get(v2_signed)
            .header(header::RANGE, format!("bytes={start}-{}", end + 1))
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    let second_browser = Browser {
        client: &fixture.client,
        origin: &fixture.second.origin,
        cookie: alice.cookie,
    };
    let response = second_browser
        .request(Method::DELETE, &format!("/api/personal-access-tokens/{id}"))
        .await
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        client
            .get(format!("{b}{refresh}"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        commit(
            &client,
            &b,
            org,
            &token,
            json!({"summary":"revoked"}),
            "revoked.txt"
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(format!("{a}{refresh}"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(&cas_url)
            .bearer_auth(bearer)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(signed)
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        v2_fetch
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    stop(second).await;
    stop(restarted).await;
    proxy.kill().await.unwrap();
}

async fn dedup_grant(
    client: &Client,
    listener: &str,
    token: &str,
) -> Result<Value, reqwest::Error> {
    client
        .get(format!(
            "{listener}/api/models/alice/chunk-dedup/xet-write-token/main"
        ))
        .bearer_auth(token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await
}

async fn dedup_probe(client: &Client, listener: &str, token: &str, hash: &str, replica: &str) {
    let grant = dedup_grant(client, listener, token).await.unwrap();
    let cas = url::Url::parse(grant["casUrl"].as_str().unwrap()).unwrap();
    let base = format!("{listener}{}/v1/chunks/default", cas.path());
    let credential = grant["accessToken"].as_str().unwrap();
    let request = client.get(format!("{base}/{hash}")).bearer_auth(credential);
    let cold = Instant::now();
    let mut cold_misses = 0;
    let body = loop {
        let response = request.try_clone().unwrap().send().await.unwrap();
        if response.status() != StatusCode::NOT_FOUND {
            break response.error_for_status().unwrap().bytes().await.unwrap();
        }
        // The Hub can return an advisory miss while the durable projection builds.
        cold_misses += 1;
        assert!(
            cold.elapsed() < Duration::from_secs(30),
            "Hub dedup {replica} stayed cold after {cold_misses} misses"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let cold = cold.elapsed();
    let digest = crab_xet::hash::compute_data_hash(&body);
    let shard = crab_xet::shard::ShardReader::from_bytes(body, digest);
    assert!(
        shard
            .shard_info_public()
            .unwrap()
            .chunk_hmac_key()
            .is_some()
    );
    let mut samples = Vec::new();
    for _ in 0..32 {
        let started = Instant::now();
        let body = request
            .try_clone()
            .unwrap()
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert!(!body.is_empty());
        samples.push(started.elapsed());
    }
    samples.sort_unstable();
    assert_eq!(
        client
            .get(format!("{base}/{}", "0".repeat(64)))
            .bearer_auth(credential)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .get(format!("{base}/{hash}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    eprintln!(
        "Hub dedup {replica} HTTPS latency first_hit={}us cold_misses={cold_misses} warm p50={}us p95={}us (32 hits)",
        cold.as_micros(),
        samples[15].as_micros(),
        samples[30].as_micros()
    );
}

async fn repository_cell(fixture: &ProcessFixture, replica: &Replica, repo: &str) -> Uuid {
    let status: Value = fixture
        .management_request(
            replica,
            Method::GET,
            &format!("/internal/repositories/{repo}/cell"),
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    serde_json::from_value(status["repository"].clone()).unwrap()
}

struct Pressure {
    rss: u64,
    reserved: u64,
    budget: u64,
    confirmed: bool,
}

fn metrics_request(fixture: &ProcessFixture, replica: &Replica) -> RequestBuilder {
    fixture
        .management_request(replica, Method::GET, "/metrics")
        .timeout(Duration::from_secs(3))
}

async fn pressure(request: &RequestBuilder) -> reqwest::Result<Pressure> {
    let body = request
        .try_clone()
        .unwrap()
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let metric = |name| {
        body.lines()
            .find_map(|line| {
                let (key, value) = line.split_once(' ')?;
                (key == name).then(|| value.parse::<u64>().unwrap())
            })
            .unwrap_or_else(|| panic!("missing metrics sample {name}"))
    };
    let sample = Pressure {
        rss: metric("crab_cellar_rss_bytes"),
        reserved: metric("crab_server_hub_write_memory_reserved_bytes"),
        budget: metric("crab_server_hub_write_memory_capacity_bytes"),
        confirmed: metric("crab_cellar_ownership_confirmed") == 1,
    };
    assert!(sample.rss > 0 && sample.reserved <= sample.budget);
    Ok(sample)
}

#[derive(Clone, Copy)]
struct ProbePhase {
    interval: u64,
    stopped: Option<Instant>,
    stages: [&'static str; 2],
}

impl Default for ProbePhase {
    fn default() -> Self {
        Self {
            interval: 0,
            stopped: None,
            stages: ["prepare"; 2],
        }
    }
}

fn transfer_stages(work: &Path) -> [&'static str; 2] {
    let mut stages = ["prepare"; 2];
    if let Ok(log) = std::fs::read_to_string(work.join("hub-large.log")) {
        for line in log
            .lines()
            .filter_map(|line| line.strip_prefix("Hub load "))
        {
            let Some((kind, phase)) = line.split_once(' ') else {
                continue;
            };
            let index = match kind {
                "model" => 0,
                "dataset" => 1,
                _ => continue,
            };
            stages[index] = match phase {
                "upload" => "upload",
                "rebuild" => "rebuild",
                "download" => "download",
                "verify" => "verify",
                _ => continue,
            };
        }
    }
    stages
}

#[derive(Clone, Copy)]
struct ProbeLoad<'a> {
    client: &'a Client,
    endpoint: &'a str,
    token: &'a str,
    hash: &'a str,
}

struct ProbeSample {
    phase: ProbePhase,
    began: Instant,
    ended: Instant,
    status: Option<StatusCode>,
}

impl ProbeLoad<'_> {
    async fn run(
        self,
        phases: watch::Receiver<ProbePhase>,
        stop: CancellationToken,
    ) -> Vec<ProbeSample> {
        let mut workers = JoinSet::new();
        for _ in 0..4 {
            let phases = phases.clone();
            let stop = stop.clone();
            let client = self.client.clone();
            let endpoint = self.endpoint.to_owned();
            let token = self.token.to_owned();
            let hash = self.hash.to_owned();
            workers.spawn(async move {
                let mut samples = Vec::new();
                while let Some(grant) = stop
                    .run_until_cancelled(dedup_grant(&client, &endpoint, &token))
                    .await
                {
                    let Ok(grant) = grant else {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    };
                    let url = format!(
                        "{}/v1/chunks/default/{hash}",
                        grant["casUrl"].as_str().unwrap()
                    );
                    let request = client
                        .get(url)
                        .bearer_auth(grant["accessToken"].as_str().unwrap())
                        .timeout(Duration::from_secs(10));
                    let refresh = Instant::now() + Duration::from_secs(120);
                    while !stop.is_cancelled() && Instant::now() < refresh {
                        let phase = *phases.borrow();
                        let began = Instant::now();
                        let fetch = async {
                            let response = request.try_clone().unwrap().send().await?;
                            let status = response.status();
                            let body = response.bytes().await?;
                            assert!(status != StatusCode::OK || !body.is_empty());
                            Ok::<_, reqwest::Error>(status)
                        };
                        let Some(status) = stop.run_until_cancelled(fetch).await else {
                            break;
                        };
                        samples.push(ProbeSample {
                            phase,
                            began,
                            ended: Instant::now(),
                            status: status.ok(),
                        });
                    }
                }
                samples
            });
        }
        workers.join_all().await.into_iter().flatten().collect()
    }
}

fn report_probes(samples: Vec<ProbeSample>, mode: LargeRun, transferred: bool) {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for sample in &samples {
        groups
            .entry((
                sample.phase.interval,
                sample.phase.stopped.is_some(),
                sample.phase.stages,
            ))
            .or_default()
            .push(sample);
    }
    for ((interval, replacement, [model, dataset]), group) in groups {
        let began = group.iter().map(|sample| sample.began).min().unwrap();
        let ended = group.iter().map(|sample| sample.ended).max().unwrap();
        let elapsed = (ended - began).as_secs_f64();
        let mut hits: Vec<_> = group
            .iter()
            .filter(|sample| sample.status == Some(StatusCode::OK))
            .map(|sample| sample.ended - sample.began)
            .collect();
        hits.sort_unstable();
        let percentile = |percent: usize| {
            hits.get((hits.len() * percent).div_ceil(100).saturating_sub(1))
                .map(|latency| latency.as_micros())
        };
        let misses = group
            .iter()
            .filter(|sample| sample.status == Some(StatusCode::NOT_FOUND))
            .count();
        eprintln!(
            "Hub dedup load workers=4 interval={interval} replacement={replacement} model={model} dataset={dataset} elapsed_s={elapsed:.2} probes={} probes_per_second={:.1} hits={} misses={misses} errors={} hit_p50_us={:?} hit_p95_us={:?} hit_p99_us={:?}",
            group.len(),
            group.len() as f64 / elapsed,
            hits.len(),
            group.len() - hits.len() - misses,
            percentile(50),
            percentile(95),
            percentile(99),
        );
    }
    let recovered = samples
        .iter()
        .filter(|sample| sample.status == Some(StatusCode::OK))
        .filter_map(|sample| {
            sample.phase.stopped.map(|stop| {
                (
                    sample.ended,
                    sample.ended.duration_since(stop),
                    sample.ended - sample.began,
                )
            })
        })
        .min_by_key(|sample| sample.0);
    if let Some((_, first_hit, latency)) = recovered {
        eprintln!(
            "Hub dedup SIGKILL recovery first_hit_after_ms={} first_hit_latency_us={}",
            first_hit.as_millis(),
            latency.as_micros(),
        );
    }
    if !transferred {
        return;
    }
    assert!(
        mode == LargeRun::Warm || recovered.is_some(),
        "the cold replacement owner must serve a successful lookup under load"
    );
    for phase in ["upload", "rebuild", "download"] {
        assert!(
            samples
                .iter()
                .any(|sample| sample.status == Some(StatusCode::OK)
                    && sample.phase.stopped.is_some() == (mode == LargeRun::OwnerStop)
                    && sample.phase.stages.contains(&phase)),
            "no successful dedup probes during {phase}"
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LargeRun {
    Warm,
    OwnerStop,
}

async fn large_under_load(
    fixture: &ProcessFixture,
    load: ProbeLoad<'_>,
    ca: &Path,
    owner: &mut Child,
    survivor: &mut Child,
    repositories: [Uuid; 2],
    mode: LargeRun,
) {
    let work = fixture.local.path();
    let config: crate::Config =
        toml::from_str(&std::fs::read_to_string(&fixture.second.config).unwrap()).unwrap();
    let storage = crate::storage_root::StorageRoot::build(&config.storage).unwrap();
    let mut staged = [false; 2];
    let mut next_probe = Instant::now();
    let survivor_metrics = metrics_request(fixture, &fixture.second);
    let owner_metrics = metrics_request(fixture, &fixture.first);
    let mut surviving_peak = 0;
    let mut owner_peak = 0;
    let mut surviving_reserved = 0;
    let mut owner_reserved = 0;
    let mut unconfirmed_samples = 0;
    let mut survivor_budget = None;
    let mut survivor_samples_after_stop = 0;
    let mut unavailable_samples = 0;
    let started = Instant::now();
    let transfers = client_phase("large", load.endpoint, load.token, ca, work);
    tokio::pin!(transfers);
    let stop_probes = CancellationToken::new();
    let (activity, phases) = watch::channel(ProbePhase::default());
    let probes = load.run(phases, stop_probes.clone());
    let observe = async {
        let mut killed = false;
        loop {
            tokio::select! {
                result = &mut transfers => {
                    if result.is_ok() && mode == LargeRun::OwnerStop && !killed {
                        return Err("both transfers completed before the owner stop".into());
                    }
                    return result;
                }
                result = survivor.wait() => {
                    let status = result.map_err(|error| format!("observing the replacement: {error}"))?;
                    return Err(format!("the replacement replica exited during qualification: {status}"));
                }
                () = tokio::time::sleep(Duration::from_millis(150)) => {}
            }
            activity.send_if_modified(|phase| {
                let stages = transfer_stages(work);
                if phase.stages == stages {
                    return false;
                }
                phase.stages = stages;
                phase.interval += 1;
                true
            });
            match pressure(&survivor_metrics).await {
                Ok(survivor) => {
                    survivor_budget = Some(survivor.budget);
                    surviving_peak = surviving_peak.max(survivor.rss);
                    surviving_reserved = surviving_reserved.max(survivor.reserved);
                    unconfirmed_samples += usize::from(!survivor.confirmed);
                    survivor_samples_after_stop += usize::from(killed);
                }
                Err(_) => unavailable_samples += 1,
            }
            if !killed && let Ok(owner_load) = pressure(&owner_metrics).await {
                owner_peak = owner_peak.max(owner_load.rss);
                owner_reserved = owner_reserved.max(owner_load.reserved);
                if mode == LargeRun::Warm {
                    continue;
                }
                if owner_load.reserved > 0 && Instant::now() >= next_probe {
                    for (id, seen) in repositories.into_iter().zip(&mut staged) {
                        if !*seen {
                            *seen = crate::huggingface::has_staged_xorb(&storage, id).await;
                        }
                    }
                    next_probe = Instant::now() + Duration::from_secs(1);
                }
                // Both uploads must have durably reached CAS. A proxy replica
                // may use no Hub reservation because writes run on the owner.
                if owner_load.reserved > 0
                    && staged == [true, true]
                    && let Some(survivor_budget) = survivor_budget
                {
                    assert!(owner.try_wait().unwrap().is_none());
                    let stopping = Instant::now();
                    owner.kill().await.unwrap();
                    assert!(owner.wait().await.unwrap().signal().is_some());
                    activity.send_modify(|phase| {
                        phase.stopped = Some(stopping);
                        phase.interval += 1;
                    });
                    eprintln!(
                        "Hub write capacity bytes={} (owner) {survivor_budget} (survivor)",
                        owner_load.budget
                    );
                    eprintln!(
                        "Stopped the Repository Cell owner after both transfers staged Xet data at {} ms",
                        started.elapsed().as_millis(),
                    );
                    killed = true;
                }
            }
        }
    };
    let run = async {
        let result = tokio::time::timeout(Duration::from_secs(30 * 60), observe).await;
        stop_probes.cancel();
        result
    };
    let (transfer_result, samples) = tokio::join!(run, probes);
    let transferred = transfer_result.as_ref().is_ok_and(Result::is_ok);
    report_probes(samples, mode, transferred);
    for replica in [&fixture.first, &fixture.second] {
        if let Ok(log) = std::fs::read_to_string(replica.config.with_extension("log")) {
            for line in log.lines().filter(|line| {
                line.contains("Hub Xet reconstruction storage reads")
                    || line.contains("Hub Xet upload body verified")
            }) {
                eprintln!("{line}");
            }
        }
    }

    eprintln!(
        "Hub qualification elapsed_ms={} surviving_peak_rss_bytes={surviving_peak} owner_peak_rss_bytes={owner_peak} surviving_peak_reserved_bytes={surviving_reserved} owner_peak_reserved_bytes={owner_reserved} surviving_unconfirmed_ownership_samples={unconfirmed_samples} surviving_samples_after_stop={survivor_samples_after_stop} unavailable_survivor_samples={unavailable_samples}",
        started.elapsed().as_millis()
    );
    transfer_result
        .expect("concurrent Hub transfers must recover within the qualification deadline")
        .unwrap_or_else(|error| panic!("{error}"));

    assert!(
        mode == LargeRun::Warm || survivor_samples_after_stop > 0,
        "no replacement metrics sample after the owner stopped"
    );
    assert_eq!(
        unconfirmed_samples, 0,
        "the surviving node lost ownership confirmation during Hub transfers"
    );
}
