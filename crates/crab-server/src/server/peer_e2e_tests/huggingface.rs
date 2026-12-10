use std::{
    fs::OpenOptions, io::Write as _, net::TcpListener, path::Path, process::Stdio, time::Duration,
};

use axum::http::{StatusCode, header};
use reqwest::{Client, Method, RequestBuilder};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::process::Command;
use uuid::Uuid;

use super::process::{ProcessFixture, get_session, login, provision, run, stop};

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

async fn client_phase(phase: &str, endpoint: &str, token: &str, ca: &Path, work: &Path) {
    let executable = if phase == "legacy" {
        "CRAB_HF_LEGACY_PYTHON"
    } else {
        "CRAB_HF_PYTHON"
    };
    let output = Command::new(std::env::var_os(executable).unwrap())
        .args(["-I", "-u"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/huggingface/tests/qualification.py"))
        .args([phase, "alice"])
        .arg(work)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("TMPDIR", std::env::temp_dir())
        .env("HOME", work)
        .env("HF_HOME", work.join("cache"))
        .env("HF_ENDPOINT", endpoint)
        .env("HF_TOKEN", token)
        .env("SSL_CERT_FILE", ca)
        .env("REQUESTS_CA_BUNDLE", ca)
        .env("HF_HUB_DISABLE_TELEMETRY", "1")
        .env("HF_HUB_DISABLE_PROGRESS_BARS", "1")
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{phase} failed:\n{}",
        String::from_utf8_lossy(&output.stderr).replace(token, "[token]")
    );
    eprint!(
        "{phase} passed\n{}",
        String::from_utf8_lossy(&output.stdout).replace(token, "[token]")
    );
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
#[ignore = "requires crab-server, loopback RustFS, Caddy, and pinned Hub Python environments"]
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
        "{endpoint} {{\n bind 127.0.0.1\n tls {:?} {:?}\n reverse_proxy {http_a} {http_b} {{\n lb_policy round_robin\n lb_try_duration 3s\n }}\n}}",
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
    let first = fixture.start(&fixture.first).await;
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
    let second = fixture.start(&fixture.second).await;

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
    assert_eq!(
        commit(
            &client,
            &b,
            "team/private",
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

    client_phase("legacy", &endpoint, &token, &ca, fixture.local.path()).await;
    client_phase("applications", &endpoint, &token, &ca, fixture.local.path()).await;
    if std::env::var_os("CRAB_HF_TEST_LARGE").is_some() {
        client_phase("large", &endpoint, &token, &ca, fixture.local.path()).await;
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
    stop(restarted).await;
    stop(second).await;
    proxy.kill().await.unwrap();
}
