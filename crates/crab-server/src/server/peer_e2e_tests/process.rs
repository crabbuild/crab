use std::{
    net::{SocketAddr, TcpListener},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use axum::http::{StatusCode, header};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{Client, RequestBuilder, Response};
use serde_json::{Value, json};
use tokio::process::{Child, Command};
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;

use crate::tests::{
    http::{Provider, TEST_SCIM_TOKEN, cookie_pair, start_provider},
    tls::IdentityFiles,
};

pub(super) const PUBLIC_ORIGIN: &str = "http://localhost";

pub(super) struct Replica {
    pub(super) config: PathBuf,
    pub(super) data: PathBuf,
    pub(super) origin: String,
    management: SocketAddr,
    api: SocketAddr,
}

impl Replica {
    pub(super) fn public_client(&self) -> Client {
        client_builder()
            .resolve("localhost", self.api)
            .build()
            .unwrap()
    }
}

fn client_builder() -> reqwest::ClientBuilder {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(Duration::from_secs(15))
}

pub(super) struct ProcessFixture {
    pub(super) binary: PathBuf,
    pub(super) storage_endpoint: String,
    pub(super) local: tempfile::TempDir,
    pub(super) provider: Arc<Provider>,
    pub(super) client: Client,
    pub(super) first: Replica,
    pub(super) second: Replica,
    tls: IdentityFiles,
    _issuer_task: AbortOnDropHandle<()>,
}

impl ProcessFixture {
    pub(super) async fn new(scenario: &str) -> Self {
        Self::with_endpoint(scenario, &std::env::var("AWS_ENDPOINT_URL_S3").unwrap()).await
    }

    pub(super) async fn with_endpoint(scenario: &str, storage_endpoint: &str) -> Self {
        Self::configure(scenario, storage_endpoint, None).await
    }

    pub(super) async fn with_shared_origin(scenario: &str) -> Self {
        let endpoint = std::env::var("AWS_ENDPOINT_URL_S3").unwrap();
        Self::configure(scenario, &endpoint, Some(PUBLIC_ORIGIN)).await
    }

    async fn configure(
        scenario: &str,
        storage_endpoint: &str,
        public_origin: Option<&str>,
    ) -> Self {
        let required = |name| std::env::var(name).unwrap_or_else(|_| panic!("missing {name}"));
        let binary = std::path::PathBuf::from(required("CRAB_HTTP_CELL_TEST_BINARY"));
        let bucket = required("CRAB_HTTP_CELL_TEST_BUCKET");
        let prefix = required("CRAB_HTTP_CELL_TEST_PREFIX");
        let endpoint = url::Url::parse(storage_endpoint).unwrap();
        let loopback = endpoint.host_str() == Some("127.0.0.1") && endpoint.scheme() == "http";
        let hub_backend = scenario == "huggingface"
            && endpoint.scheme() == "https"
            && endpoint.host_str().is_some()
            && endpoint.username().is_empty()
            && endpoint.password().is_none()
            && endpoint.query().is_none()
            && endpoint.fragment().is_none();
        assert!(
            loopback || hub_backend,
            "expected loopback RustFS or a credential-free HTTPS Hub test endpoint"
        );
        assert!(!prefix.trim_matches('/').is_empty());
        let storage = format!("s3://{bucket}/{prefix}/{scenario}-{}", Uuid::now_v7());
        let local = tempfile::tempdir_in(binary.parent().unwrap()).unwrap();
        let files = IdentityFiles::generate();
        let (provider, issuer_task) = start_provider(0).await;
        let state_key = local.path().join("state-key");
        let scim_key = local.path().join("scim-token");
        std::fs::write(&state_key, [42_u8; 32]).unwrap();
        std::fs::write(&scim_key, TEST_SCIM_TOKEN).unwrap();
        let members = local.path().join("members.toml");
        std::fs::write(
            &members,
            r#"
[[members]]
subject = "alice-id"
name = "Alice"
access = "admin"
[[members]]
subject = "bob-id"
name = "Bob"
access = "read"
"#,
        )
        .unwrap();

        let listeners: [TcpListener; 4] =
            std::array::from_fn(|_| TcpListener::bind("127.0.0.1:0").unwrap());
        let [api_a, management_a, api_b, management_b] =
            listeners.each_ref().map(|s| s.local_addr().unwrap());
        let [origin_a, origin_b] = [api_a, api_b].map(|a| format!("http://{a}"));
        let config = |name: &str, api, management, origin: &str| {
            let cells = files.config(format!("https://{management}").parse().unwrap());
            let config = local.path().join(format!("{name}.toml"));
            let data = local.path().join(name);
            // Owner forwarding retains the authority from the public request.
            let public_url = public_origin.unwrap_or(origin);
            std::fs::write(
                &config,
                format!(
                    r#"listen = "{api}"
management_listen = "{management}"
[storage]
url = "{storage}"
[cells]
data_dir = {:?}
local_disk_limit_bytes = 34359738368
peer_advertise = "{endpoint}"
peer_tls_server_name = "localhost"
peer_certificate = {:?}
peer_private_key = {:?}
peer_ca = {:?}
durability = "bucket"
[auth]
issuer = "{}"
client_id = "crab-browser"
public_url = "{public_url}"
state_key_file = {state_key:?}
scim_token_file = {scim_key:?}
"#,
                    data,
                    cells.peer_certificate,
                    cells.peer_private_key,
                    cells.peer_ca,
                    provider.issuer,
                    endpoint = cells.peer_advertise
                ),
            )
            .unwrap();
            Replica {
                config,
                data,
                origin: origin.into(),
                management,
                api,
            }
        };
        let first = config("first", api_a, management_a, &origin_a);
        let second = config("second", api_b, management_b, &origin_b);
        drop(listeners);

        run(server_command(&binary, &first.config)
            .env("AWS_ENDPOINT_URL_S3", storage_endpoint)
            .args([
                "repository",
                "create",
                "--owner",
                "team",
                "--name",
                "private",
                "--prefix",
                "team/private",
                "--members-file",
            ])
            .arg(&members))
        .await;
        let client = client_builder().build().unwrap();
        Self {
            binary,
            storage_endpoint: storage_endpoint.to_owned(),
            local,
            provider,
            client,
            first,
            second,
            tls: files,
            _issuer_task: AbortOnDropHandle::new(issuer_task),
        }
    }

    pub(super) fn command(&self, replica: &Replica) -> Command {
        let mut command = server_command(&self.binary, &replica.config);
        command.env("AWS_ENDPOINT_URL_S3", &self.storage_endpoint);
        command
    }

    pub(super) async fn start(&self, replica: &Replica) -> Child {
        start(
            &self.binary,
            &replica.config,
            &self.client,
            &replica.origin,
            &self.storage_endpoint,
        )
        .await
    }

    pub(super) async fn prepare_account_audit(&self, replica: &Replica) {
        run(self
            .command(replica)
            .args(["cells", "prepare-security-audit"]))
        .await;
        run(self
            .command(replica)
            .args(["accounts", "prepare-security-audit"]))
        .await;
    }

    fn management_client(&self, replica: &Replica) -> Client {
        let endpoint = format!("https://{}", replica.management).parse().unwrap();
        let tls = self.tls.config(endpoint);
        let mut pem = std::fs::read(tls.peer_certificate).unwrap();
        pem.extend(std::fs::read(tls.peer_private_key).unwrap());
        let identity = reqwest::Identity::from_pem(&pem).unwrap();
        let ca = reqwest::Certificate::from_pem(&std::fs::read(tls.peer_ca).unwrap()).unwrap();
        Client::builder()
            .use_rustls_tls()
            .no_proxy()
            .tls_built_in_root_certs(false)
            .identity(identity)
            .add_root_certificate(ca)
            .resolve("localhost", replica.management)
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap()
    }

    pub(super) fn management_request(
        &self,
        replica: &Replica,
        method: reqwest::Method,
        path: &str,
    ) -> RequestBuilder {
        let port = replica.management.port();
        self.management_client(replica)
            .request(method, format!("https://localhost:{port}{path}"))
    }

    pub(super) async fn handoff(&self, replica: &Replica, process: Child) {
        let response = self
            .management_request(
                replica,
                reqwest::Method::POST,
                "/internal/cells/v1/scale-down",
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        wait(process).await;
    }
}

fn server_command(binary: &Path, config: &Path) -> Command {
    let mut command = Command::new(binary);
    // The protocol test runner enlarges its own stacks. The executable must
    // prove its defaults, or CI can hide a crashing receive path.
    command
        .arg("--config")
        .arg(config)
        .env_remove("RUST_MIN_STACK")
        .kill_on_drop(true);
    command
}

pub(super) async fn run(command: &mut Command) -> String {
    let output = command.output().await.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

async fn start(
    binary: &Path,
    config: &Path,
    client: &Client,
    origin: &str,
    storage_endpoint: &str,
) -> Child {
    let document: toml::Value = std::fs::read_to_string(config).unwrap().parse().unwrap();
    let public_url: url::Url = document
        .get("auth")
        .and_then(|auth| auth.get("public_url"))
        .and_then(toml::Value::as_str)
        .unwrap_or(origin)
        .parse()
        .unwrap();
    let log_path = config.with_extension("log");
    let log = std::fs::File::create(&log_path).unwrap();
    let mut process = server_command(binary, config)
        .env("AWS_ENDPOINT_URL_S3", storage_endpoint)
        .arg("serve")
        .stdout(Stdio::from(log.try_clone().unwrap()))
        .stderr(Stdio::from(log))
        .spawn()
        .unwrap();
    let started = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if process.try_wait().unwrap().is_some() {
                return false;
            }
            if client
                .get(format!("{origin}/api/session"))
                .header(header::HOST, public_url.authority())
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    assert_eq!(
        started.ok(),
        Some(true),
        "Crab replica did not become ready\n{}",
        std::fs::read_to_string(log_path).unwrap_or_default()
    );
    process
}

pub(super) async fn stop(process: Child) {
    run(Command::new("kill").args(["-TERM", &process.id().unwrap().to_string()])).await;
    wait(process).await;
}

async fn wait(mut process: Child) {
    assert!(
        tokio::time::timeout(Duration::from_secs(60), process.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

pub(super) async fn issue_git_token(request: RequestBuilder) -> Value {
    // This rejection occurs before static child creation. Do not retry a lost
    // reply, transport error, or any other status: issuance is not idempotent.
    tokio::time::timeout(Duration::from_secs(30), async {
        for _ in 0..30 {
            let response = request.try_clone().unwrap().send().await.unwrap();
            if response.status() != StatusCode::SERVICE_UNAVAILABLE {
                assert_eq!(response.status(), StatusCode::OK);
                return response.json().await.unwrap();
            }
            let seconds = response
                .headers()
                .get(header::RETRY_AFTER)
                .unwrap()
                .to_str()
                .unwrap()
                .parse::<u64>()
                .unwrap();
            let rejection: Value = response.json().await.unwrap();
            assert_eq!(rejection["error"]["code"], "security_audit_pending");
            assert!((1..=30).contains(&seconds));
            tokio::time::sleep(Duration::from_secs(seconds)).await;
        }
        panic!("Git credential audit backpressure did not clear");
    })
    .await
    .expect("Git credential audit delivery exceeded its fixture deadline")
}

pub(super) async fn scim_response(request: RequestBuilder) -> Response {
    scim_response_with_retry(request).await.0
}

pub(super) async fn scim_response_with_retry(request: RequestBuilder) -> (Response, bool) {
    // Retry the same frozen request only on SCIM's explicit unavailable response.
    tokio::time::timeout(Duration::from_secs(60), async {
        for attempt in 0..8 {
            let response = request.try_clone().unwrap().send().await.unwrap();
            if response.status() != StatusCode::SERVICE_UNAVAILABLE || attempt == 7 {
                return (response, attempt != 0);
            }
            let seconds = response
                .headers()
                .get(header::RETRY_AFTER)
                .unwrap()
                .to_str()
                .unwrap()
                .parse::<u64>()
                .unwrap();
            tokio::time::sleep(Duration::from_secs(seconds)).await;
        }
        unreachable!("bounded SCIM retry returned its final response")
    })
    .await
    .unwrap()
}

pub(super) async fn provision(client: &Client, origin: &str, subject: &str) -> String {
    let request = client
        .post(format!("{origin}/scim/v2/Users"))
        .bearer_auth(TEST_SCIM_TOKEN)
        .header(header::CONTENT_TYPE, "application/scim+json")
        .json(&json!({
            "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
            "externalId": subject, "userName": format!("{subject}@example.test"),
        }));
    let user: Value = scim_response(request)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    user["id"].as_str().unwrap().to_owned()
}

pub(super) async fn get_session(client: &Client, origin: &str, cookie: &str) -> Value {
    client
        .get(format!("{origin}/api/session"))
        .header(header::COOKIE, cookie)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

pub(super) async fn login(client: &Client, origin: &str, return_to: &str) -> String {
    let flow = client
        .get(format!("{origin}/auth/login"))
        .query(&[("return_to", return_to)])
        .send()
        .await
        .unwrap();
    assert_eq!(flow.status(), StatusCode::SEE_OTHER);
    let authorize = client
        .get(flow.headers()[header::LOCATION].to_str().unwrap())
        .send()
        .await
        .unwrap();
    let callback = client
        .get(authorize.headers()[header::LOCATION].to_str().unwrap())
        .header(header::COOKIE, cookie_pair(&flow, "crab_login"))
        .send()
        .await
        .unwrap();
    assert_eq!(callback.headers()[header::LOCATION], return_to);
    cookie_pair(&callback, "crab_session")
}

pub(super) fn git() -> Command {
    let mut command = Command::new("git");
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .kill_on_drop(true);
    command
}

pub(super) fn git_replica(token: &str) -> Command {
    let mut command = git_authenticated(token);
    command.args(["-c", "http.extraHeader=Host: localhost"]);
    command
}

pub(super) fn git_authenticated(token: &str) -> Command {
    let mut command = git();
    command
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "http.extraHeader")
        .env(
            "GIT_CONFIG_VALUE_0",
            format!(
                "Authorization: Basic {}",
                STANDARD.encode(format!("crab:{token}"))
            ),
        );
    command
}
