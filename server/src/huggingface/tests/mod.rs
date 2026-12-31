//! The Hugging Face Hub surface through a real listener.

use axum::http::{StatusCode, header};
use base64::Engine as _;
use reqwest::Method;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::tests::http::Harness;

mod convert;
#[cfg(unix)]
mod hub_clients;
mod listing;
mod parity;
mod refs;
mod viewer;
mod viewer_croissant;
mod viewer_parquet;
mod viewer_rows;
mod viewer_search;
mod viewer_size;
mod viewer_splits;
mod viewer_statistics;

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
    personal_token(h, &cookie).await
}

async fn personal_token(h: &Harness, cookie: &str) -> String {
    let session = h.json("/api/session", cookie).await;
    let response = h
        .write(
            Method::POST,
            "/api/personal-access-tokens",
            cookie,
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
async fn hub_retries_a_durable_personal_reservation_before_the_cell_exists() {
    use crate::catalog::{
        BrowserCreation, BrowserNamespace, MembershipActor, RepositoryApplicationState,
        visibility::Visibility,
    };

    let h = Harness::with_ci_key("huggingface").await;
    let token = alice(&h).await;
    let listener = serve(&h).await;
    let hub = Client {
        h: &h,
        endpoint: &listener.endpoint,
        token: &token,
    };
    let catalog = h.server.catalog().unwrap();
    let actor = MembershipActor {
        issuer: h.provider.issuer.clone(),
        subject: "alice-id".into(),
    };
    let pending = catalog
        .reserve_browser_repository(
            BrowserNamespace::ManagedPersonal {
                owner: "alice".into(),
                actor: actor.clone(),
            },
            BrowserCreation {
                request_id: uuid::Uuid::now_v7(),
                name: "interrupted".into(),
                description: String::new(),
                visibility: Visibility::Private,
                properties: Default::default(),
                add_readme: false,
                gitignore_template: None,
                license_template: None,
            },
            actor,
            vec![crate::RepositoryMember {
                subject: "alice-id".into(),
                name: "Alice".into(),
                access: crate::RepositoryAccess::Admin,
            }],
            true,
        )
        .await
        .unwrap();

    let create = |visibility| {
        hub.json(
            Method::POST,
            "/api/repos/create",
            json!({"name":"interrupted","type":"dataset","visibility":visibility}),
        )
    };
    assert_eq!(create("public").await.0, StatusCode::CONFLICT);
    let (status, response) = create("private").await;
    assert_eq!(status, StatusCode::OK, "{response}");

    let (snapshot, _) = catalog.load().await.unwrap();
    let recovered = snapshot.repository_by_id(pending.id).unwrap();
    assert_eq!(recovered.application, RepositoryApplicationState::CellReady);
    let (status, info) = hub
        .json(Method::GET, "/api/datasets/alice/interrupted", Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["sha"].as_str().unwrap().len(), 40);
    h.close().await;
}

#[tokio::test]
async fn hub_retries_an_organization_reservation_on_its_original_branch() {
    use crate::{
        catalog::{BrowserCreation, BrowserNamespace, MembershipActor, visibility::Visibility},
        cells::{
            Address,
            organization::repositories::{AuthorizeCreation, Creation, CreationOutcome},
        },
    };
    use uuid::Uuid;

    let h = Harness::with_ci_key("huggingface").await;
    let token = alice(&h).await;
    let (organization, actor, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let owner = format!("eng-{}", organization.simple());
    let cookie = h.login().await;
    let policy = format!("/api/organizations/{organization}/repository-policy");
    let configure = |version, branch| {
        h.write(
            Method::PUT,
            &policy,
            &cookie,
            json!({"version": version, "member_creation": false, "member_transfer": false,
                   "baseline": null, "default_branch": branch}),
        )
    };
    configure(0, "trunk").await.error_for_status().unwrap();
    let request_id = Uuid::now_v7();
    let created = h
        .server
        .cells()
        .unwrap()
        .command::<AuthorizeCreation>(
            Address::Organization(organization),
            crate::app::mutation_identity().unwrap(),
            Creation {
                actor,
                request_id,
                name: "interrupted".into(),
                description: String::new(),
                visibility: Visibility::Private,
                properties: Default::default(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(
        matches!(created, CreationOutcome::Accepted { default_branch, .. } if default_branch == "trunk")
    );
    let catalog = h.server.catalog().unwrap();
    let pending = catalog
        .reserve_browser_repository(
            BrowserNamespace::Organization {
                id: organization,
                owner: owner.clone(),
            },
            BrowserCreation {
                request_id,
                name: "interrupted".into(),
                description: String::new(),
                visibility: Visibility::Private,
                properties: Default::default(),
                add_readme: false,
                gitignore_template: None,
                license_template: None,
            },
            MembershipActor {
                issuer: h.provider.issuer.clone(),
                subject: "alice-id".into(),
            },
            Vec::new(),
            true,
        )
        .await
        .unwrap();
    configure(1, "develop").await.error_for_status().unwrap();

    let listener = serve(&h).await;
    let hub = Client {
        h: &h,
        endpoint: &listener.endpoint,
        token: &token,
    };
    let (status, _) = hub.json(Method::POST, "/api/repos/create", json!({
        "name": "interrupted", "type": "model", "organization": owner, "visibility": "private",
    })).await;
    assert_eq!(status, StatusCode::OK);
    let (snapshot, _) = catalog.load().await.unwrap();
    assert!(snapshot.repository_by_id(pending.id).is_some());
    let endpoint = format!("/api/models/{owner}/interrupted/revision");
    assert_eq!(
        hub.json(Method::GET, &format!("{endpoint}/trunk"), Value::Null)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        hub.json(Method::GET, &format!("{endpoint}/develop"), Value::Null)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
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

#[tokio::test]
async fn hub_commit_history_continues_from_the_original_head_after_a_branch_moves() {
    let h = Harness::with_ci_key("huggingface").await;
    let token = alice(&h).await;
    let listener = serve(&h).await;
    let hub = Client {
        h: &h,
        endpoint: &listener.endpoint,
        token: &token,
    };
    assert_eq!(
        hub.json(
            Method::POST,
            "/api/repos/create",
            json!({"name": "history"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let history = crate::tests::git::history(102);
    let tip = history.oids.last().unwrap();
    let command = format!(
        "{} {tip} refs/heads/walk\0report-status atomic\n",
        "0".repeat(40)
    );
    let mut body = format!("{:04x}{command}0000", command.len() + 4).into_bytes();
    body.extend_from_slice(history.pack.pack_bytes());
    let pushed = h
        .http
        .post(format!("{}/alice/history.git/git-receive-pack", h.origin))
        .basic_auth("alice", Some(&token))
        .header(
            header::CONTENT_TYPE,
            "application/x-git-receive-pack-request",
        )
        .body(body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(pushed.contains("ok refs/heads/walk"), "{pushed}");

    let page = hub
        .request(
            Method::GET,
            "/api/models/alice/history/commits/walk?expand%5B%5D=formatted",
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let link = page.headers()[header::LINK].to_str().unwrap();
    let (url, _) = link.strip_prefix('<').unwrap().split_once('>').unwrap();
    assert!(url.starts_with(&listener.endpoint));
    let next = url.to_owned();
    let first: Vec<Value> = page.json().await.unwrap();
    assert_eq!(first.len(), 100);
    assert_eq!(first[0]["id"], history.oids[101]);
    assert_eq!(first[99]["id"], history.oids[2]);

    let response = hub
        .request(Method::POST, "/api/models/alice/history/commit/walk")
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .body(format!(
            "{}\n{}\n",
            header("Advance history"),
            file("new.txt", b"advance")
        ))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let moved: Value = response.json().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_ne!(moved["commitOid"], first[0]["id"]);
    let page = h
        .http
        .get(next)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(page.headers().get(header::LINK).is_none());
    let final_items: Vec<Value> = page.json().await.unwrap();
    assert_eq!(final_items.len(), 2);
    assert_eq!(final_items[0]["id"], history.oids[1]);
    assert_eq!(final_items[1]["id"], history.oids[0]);
    assert_eq!(final_items[1]["formatted"]["title"], "commit 0");
    h.close().await;
}
