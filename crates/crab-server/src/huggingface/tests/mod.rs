//! The Hugging Face Hub surface through a real listener.

use axum::http::{StatusCode, header};
use base64::Engine as _;
use reqwest::Method;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::tests::http::Harness;

#[cfg(unix)]
mod hub_clients;

/// A Hub listener for one harness, stopped when dropped.
struct Listener {
    endpoint: String,
    stop: CancellationToken,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn serve(h: &Harness) -> Listener {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let stop = CancellationToken::new();
    let app = super::router(
        h.server.clone(),
        crate::server::http::router(h.server.clone()),
    );
    tokio::spawn(super::serve(app, listener, stop.clone().cancelled_owned()));
    Listener { endpoint, stop }
}

/// Signs alice in and issues her a personal access token.
async fn alice(h: &Harness) -> String {
    let cookie = h.login().await;
    h.choose_username(&cookie, "alice").await;
    let session = h.json("/api/session", &cookie).await;
    let response = h
        .write(
            Method::POST,
            "/api/personal-access-tokens",
            &cookie,
            json!({"name": "Hub client", "scopes": ["repo"], "expires_in_days": 7, "request_id": uuid::Uuid::now_v7(), "expected_sign_in_id": session["sign_in_id"]}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let result: Value = response.json().await.unwrap();
    result["credential"]["token"].as_str().unwrap().to_owned()
}

struct Client<'a> {
    h: &'a Harness,
    endpoint: &'a str,
    token: &'a str,
}

impl Client<'_> {
    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.h
            .http
            .request(method, format!("{}{path}", self.endpoint))
            .bearer_auth(self.token)
    }

    async fn json(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let response = self.request(method, path).json(&body).send().await.unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn commit(&self, repository: &str, lines: &[Value]) -> (StatusCode, Value) {
        let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
        let response = self
            .request(
                Method::POST,
                &format!("/api/models/{repository}/commit/main"),
            )
            .header(header::CONTENT_TYPE, "application/x-ndjson")
            .body(body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }
}

fn file(path: &str, content: &[u8]) -> Value {
    let content = base64::engine::general_purpose::STANDARD.encode(content);
    json!({"key": "file", "value": {"path": path, "content": content, "encoding": "base64"}})
}

fn header(summary: &str) -> Value {
    json!({"key": "header", "value": {"summary": summary, "description": ""}})
}

#[tokio::test]
async fn hub_clients_create_repositories_and_read_back_their_commits() {
    let h = Harness::with_ci_key("huggingface").await;
    let token = alice(&h).await;
    let listener = serve(&h).await;
    let hub = Client {
        h: &h,
        endpoint: &listener.endpoint,
        token: &token,
    };

    let (status, whoami) = hub.json(Method::GET, "/api/whoami-v2", Value::Null).await;
    assert_eq!(
        (status, whoami["name"].as_str()),
        (StatusCode::OK, Some("alice"))
    );
    let (status, created) = hub
        .json(Method::POST, "/api/repos/create", json!({"name": "model"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let url = format!("{}/alice/model", listener.endpoint);
    assert_eq!(created["url"], url);
    let (status, initial) = hub
        .json(
            Method::GET,
            "/api/models/alice/model/revision/main",
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    assert_eq!(initial["sha"].as_str().unwrap().len(), 40);
    // `exist_ok` clients read the URL from the conflict.
    let (status, again) = hub
        .json(Method::POST, "/api/repos/create", json!({"name": "model"}))
        .await;
    assert_eq!((status, &again["url"]), (StatusCode::CONFLICT, &json!(url)));

    let (status, modes) = hub
        .json(
            Method::POST,
            "/api/models/alice/model/preupload/main",
            json!({"files": [
                {"path": "config.json", "sample": "e30=", "size": 2},
                {"path": "weights.bin", "sample": "", "size": 2_000_000},
                {"path": "data/tiny.parquet", "sample": "", "size": 400},
            ]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{modes}");
    let modes: Vec<_> = modes["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["uploadMode"].as_str().unwrap())
        .collect();
    assert_eq!(modes, ["regular", "lfs", "lfs"]);

    let (status, committed) = hub
        .commit(
            "alice/model",
            &[
                header("Add config"),
                file("config.json", b"{}"),
                file("docs/README.md", b"# Model\n"),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{committed}");
    let commit = committed["commitOid"].as_str().unwrap().to_owned();
    assert_eq!(committed["commitUrl"], format!("{url}/commit/{commit}"));

    let (_, info) = hub
        .json(Method::GET, "/api/models/alice/model", Value::Null)
        .await;
    assert_eq!(info["sha"], commit.as_str());
    assert_eq!(
        info["siblings"],
        json!([{"rfilename": ".gitattributes"}, {"rfilename": "config.json"}, {"rfilename": "docs/README.md"}])
    );
    let resolved = hub
        .request(Method::GET, "/alice/model/resolve/main/docs/README.md")
        .send()
        .await
        .unwrap();
    assert_eq!(resolved.headers()["x-repo-commit"], commit.as_str());
    assert_eq!(resolved.bytes().await.unwrap().as_ref(), b"# Model\n");
    let ranged = hub
        .request(Method::GET, "/alice/model/resolve/main/docs/README.md")
        .header(header::RANGE, "bytes=2-6")
        .send()
        .await
        .unwrap();
    assert_eq!(ranged.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(ranged.bytes().await.unwrap().as_ref(), b"Model");

    let (_, tree) = hub
        .json(
            Method::GET,
            "/api/models/alice/model/tree/main?recursive=true",
            Value::Null,
        )
        .await;
    let listed: Vec<_> = tree
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["type"].as_str().unwrap(),
                entry["path"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("file", ".gitattributes"),
            ("file", "config.json"),
            ("directory", "docs"),
            ("file", "docs/README.md")
        ]
    );

    // An unchanged regular file reports the oid clients compare to skip it.
    let (_, modes) = hub
        .json(
            Method::POST,
            "/api/models/alice/model/preupload/main",
            json!({"files": [{"path": "config.json", "sample": "e30=", "size": 2}]}),
        )
        .await;
    let blob = crab_remote::objects::object_id(gix_object::Kind::Blob, b"{}").unwrap();
    assert_eq!(modes["files"][0]["oid"], blob.to_string());

    let (status, deleted) = hub
        .commit(
            "alice/model",
            &[
                header("Remove docs"),
                json!({"key": "deletedFolder", "value": {"path": "docs/"}}),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    let (_, info) = hub
        .json(Method::GET, "/api/models/alice/model", Value::Null)
        .await;
    assert_eq!(
        info["siblings"],
        json!([{"rfilename": ".gitattributes"}, {"rfilename": "config.json"}])
    );
    h.close().await;
}

#[tokio::test]
async fn hub_errors_name_the_missing_repository_revision_or_file() {
    let h = Harness::with_ci_key("huggingface").await;
    let token = alice(&h).await;
    let listener = serve(&h).await;
    let hub = Client {
        h: &h,
        endpoint: &listener.endpoint,
        token: &token,
    };
    hub.json(Method::POST, "/api/repos/create", json!({"name": "model"}))
        .await;
    hub.commit("alice/model", &[header("Add"), file("a.txt", b"a")])
        .await;

    for (path, code) in [
        ("/api/models/alice/missing", "RepoNotFound"),
        ("/api/models/alice/model/revision/nope", "RevisionNotFound"),
        ("/alice/model/resolve/main/missing.txt", "EntryNotFound"),
    ] {
        let response = hub.request(Method::GET, path).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(response.headers()["x-error-code"], code, "{path}");
    }
    let (status, _) = hub
        .json(
            Method::POST,
            "/api/models/alice/model/branch/dev",
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = hub
        .json(
            Method::POST,
            "/api/models/alice/model/branch/dev",
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let anonymous = h
        .http
        .get(format!("{}/api/models/alice/model", listener.endpoint))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.headers()["x-error-code"], "RepoNotFound");
    h.close().await;
}

#[tokio::test]
async fn hub_recovers_native_empty_datasets_and_accepts_the_client_batch_limit() {
    let h = Harness::with_ci_key("huggingface").await;
    let token = alice(&h).await;
    let cookie = h.login().await;
    let browser_create = h
        .write(
            Method::POST,
            "/api/repos/creation",
            &cookie,
            json!({"request_id":uuid::Uuid::now_v7(),"name":"existing","description":"","visibility":"private"}),
        )
        .await;
    assert_eq!(browser_create.status(), StatusCode::CREATED);
    let listener = serve(&h).await;
    let hub = Client {
        h: &h,
        endpoint: &listener.endpoint,
        token: &token,
    };
    let info = "/api/datasets/alice/existing";
    let (status, _) = hub.json(Method::GET, info, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = hub
        .json(
            Method::POST,
            "/api/repos/create",
            json!({"name":"existing","type":"dataset"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, current) = hub.json(Method::GET, info, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(current["sha"].as_str().unwrap().len(), 40);

    let (status, _) = hub
        .commit(
            "alice/existing",
            &[
                header("Use native attributes"),
                file(".gitattributes", b"*.bin filter=lfs\n"),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, mode) = hub
        .json(
            Method::POST,
            "/api/datasets/alice/existing/preupload/main",
            json!({"files":[{"path":"data/tiny.parquet","size":12,"sample":""}]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mode["files"][0]["uploadMode"], "lfs");

    let path = "/datasets/alice/existing.git/info/lfs/objects/batch";
    let object = json!({"oid":"a".repeat(64),"size":2});
    let request = |count| {
        json!({
            "operation":"upload","transfers":["xet"],"objects":vec![object.clone();count]
        })
    };
    let (status, result) = hub.json(Method::POST, path, request(256)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["transfer"], "xet");
    assert_eq!(result["objects"].as_array().unwrap().len(), 256);
    assert_eq!(
        hub.json(Method::POST, path, request(257)).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );

    for repo in ["existing", "missing"] {
        let path = format!("/datasets/alice/{repo}.git/info/lfs/objects/invalid?size=1");
        let response = h
            .http
            .get(format!("{}{path}", listener.endpoint))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    h.close().await;
}
