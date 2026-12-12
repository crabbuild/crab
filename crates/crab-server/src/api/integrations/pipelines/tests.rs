use std::collections::VecDeque;

use super::*;
use crate::tests::{
    git,
    http::{Harness, browser::Browser},
};
use axum::{
    extract::{Query, State},
    response::IntoResponse,
    routing::post,
};
use reqwest::Method;
use tokio::sync::Mutex;

pub(super) const SETTINGS: &str = "/api/repos/team/private/settings/integrations";
const ROOT: &str = "/api/repos/team/private";
pub(super) const PULL: &str = "/api/repos/team/private/pulls/1";
const CONTROL_SHA: &str = "013daa72080c3ab4c97781608257c9055ebf78f1";
const BINDING: Uuid = Uuid::from_u128(0x100);
const PIPELINE: Uuid = Uuid::from_u128(0x200);

/// A Buildkite API double. Builds take queued states, `passed` by default.
/// With the CI token, the trusted step confirms a passing checkout before the
/// build reports success, after Crab claimed the run.
#[derive(Clone, Default)]
struct Fake {
    requests: Arc<Mutex<Vec<Value>>>,
    token: Arc<Mutex<Option<String>>>,
    states: Arc<Mutex<VecDeque<(&'static str, bool)>>>,
    lose_create_reply: bool,
}

async fn create(State(fake): State<Fake>, Json(request): Json<Value>) -> impl IntoResponse {
    let (state, blocked) = fake
        .states
        .lock()
        .await
        .pop_front()
        .unwrap_or(("passed", false));
    let token = fake.token.lock().await.clone();
    if let Some(token) = token.filter(|_| state == "passed") {
        let run = request["env"]["CRAB_RUN_URL"].as_str().unwrap();
        let confirmed = reqwest::Client::new()
            .post(format!("{run}/confirm"))
            .bearer_auth(token)
            .json(&json!({"sha":request["env"]["CRAB_HEAD_SHA"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(confirmed.status(), StatusCode::NO_CONTENT);
    }
    let mut requests = fake.requests.lock().await;
    let number = requests.len() + 1;
    let build = build(number, &request, state, blocked);
    requests.push(request);
    if fake.lose_create_reply {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    Json(build).into_response()
}

async fn find(
    State(fake): State<Fake>,
    Query(query): Query<BTreeMap<String, String>>,
) -> Json<Vec<Value>> {
    let dispatch = &query["meta_data[crab-dispatch]"];
    Json(
        fake.requests
            .lock()
            .await
            .iter()
            .enumerate()
            .filter(|(_, request)| request["meta_data"]["crab-dispatch"] == dispatch.as_str())
            .map(|(index, request)| build(index + 1, request, "scheduled", false))
            .collect(),
    )
}

fn build(number: usize, request: &Value, state: &str, blocked: bool) -> Value {
    json!({
        "number":number,"source":"api","state":state,"blocked":blocked,"pipeline":{"id":PIPELINE},
        "commit":CONTROL_SHA,"branch":"main","meta_data":request["meta_data"],
    })
}

impl Fake {
    /// A server whose `team/private` administrators may connect this pipeline.
    async fn serve(&self) -> (Harness, tokio::task::JoinHandle<()>) {
        self.serve_for(None).await
    }

    /// Binds the pipeline to `repository` instead of `team/private`.
    async fn serve_for(&self, repository: Option<Uuid>) -> (Harness, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let builds = format!("http://{}/builds", listener.local_addr().unwrap());
        let router = Router::new()
            .route("/builds", post(create).get(find))
            .with_state(self.clone());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let h = Harness::with_pipelines(move |fixture| async move {
            let repo = repository.unwrap_or(fixture);
            let config = crate::BuildkiteBinding {
                id: BINDING,
                crab_repository: repo,
                organization: "org".into(),
                pipeline: "ci".into(),
                pipeline_id: PIPELINE,
                branch: "main".into(),
                commit: CONTROL_SHA.into(),
                token_file: Default::default(),
            };
            Pipelines {
                bindings: vec![Binding {
                    id: BINDING,
                    repository: repo,
                    revision: [42; 32],
                    adapter: Box::new(buildkite::Buildkite::fixture(config, builds)),
                }],
            }
        })
        .await;
        (h, task)
    }

    async fn request(&self, index: usize) -> Value {
        self.requests.lock().await[index].clone()
    }
}

/// Connects the fake pipeline as `CI` and returns the reply with its tokens.
async fn connect(h: &Harness, session: &str, id: Uuid, reviewer: Option<&str>) -> Value {
    h.write(
        Method::POST,
        SETTINGS,
        session,
        json!({"kind":"connect","id":id,"name":"CI",
            "pipeline":{"provider":"buildkite","binding":BINDING,"reviewer":reviewer}}),
    )
    .await
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap()
}

/// Pushes `main` and `feature` and opens pull 1. Returns the source checkout,
/// a write token, and the head and base commits.
pub(super) async fn open_pull(
    h: &Harness,
    session: &str,
) -> (tempfile::TempDir, String, String, String) {
    let write: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            session,
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = write["token"].as_str().unwrap().to_owned();
    let mut remote = url::Url::parse(&format!("{}/git/team/private.git", h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote.set_password(Some(&token)).unwrap();
    let source = tempfile::tempdir().unwrap();
    let head = git::push_review_branches(source.path(), remote.as_str()).await;
    let base = git::success(source.path(), &["rev-parse", "main"]).await;
    h.write(Method::POST, &format!("{ROOT}/pulls"), session,
        json!({"request_id":Uuid::now_v7(),"title":"Pipeline","body":"","base_ref":"refs/heads/main","head_ref":"refs/heads/feature"}))
        .await.error_for_status().unwrap();
    (source, token, head, base)
}

/// Requires the connection for merges into `main`.
pub(super) async fn require(h: &Harness, session: &str, id: Uuid, queue: bool) {
    h.write(
        Method::PUT,
        &format!("{ROOT}/settings/branch-protections"),
        session,
        json!({"expected_version":0,"rules":[{"branch":"main","required_approvals":0,
            "require_merge_queue":queue,"required_integrations":[id]}]}),
    )
    .await
    .error_for_status()
    .unwrap();
}

/// Fetches `commit` through a run's checkout with the CI token.
pub(super) async fn fetch(run_url: &str, token: &str, commit: &str) -> String {
    let checkout = tempfile::tempdir().unwrap();
    git::success(checkout.path(), &["init"]).await;
    let mut url = url::Url::parse(&format!("{run_url}/head.git")).unwrap();
    url.set_username("crab-ci").unwrap();
    url.set_password(Some(token)).unwrap();
    git::success(
        checkout.path(),
        &["-c", "protocol.version=2", "fetch", url.as_str(), commit],
    )
    .await;
    git::success(checkout.path(), &["rev-parse", "FETCH_HEAD"]).await
}

pub(super) async fn required_check(h: &Harness, session: &str) -> Value {
    h.json(PULL, session).await["merge_requirements"]["checks"][0].clone()
}

async fn status(h: &Harness, path: &str, session: &str) -> StatusCode {
    h.http
        .get(format!("{}{path}", h.origin))
        .header(reqwest::header::COOKIE, session)
        .send()
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn buildkite_runs_the_crab_head_and_reports_an_advisory_review() {
    let fake = Fake::default();
    let (h, provider) = fake.serve().await;
    let alice = h.login().await;
    let id = Uuid::now_v7();
    // The provider must match the operator binding, and only a reviewer can review.
    for (provider, reviewer) in [("github_actions", "coderabbit"), ("buildkite", "buildkite")] {
        let refused = json!({"kind":"connect","id":id,"name":"CI",
            "pipeline":{"provider":provider,"binding":BINDING,"reviewer":reviewer}});
        let refused = h.write(Method::POST, SETTINGS, &alice, refused).await;
        assert!(refused.status().is_client_error(), "{provider} {reviewer}");
    }
    let connected = connect(&h, &alice, id, Some("coderabbit")).await;
    let ci_token = connected["ci_token"].as_str().unwrap();
    *fake.token.lock().await = Some(ci_token.into());
    let (source, write, head, base) = open_pull(&h, &alice).await;
    require(&h, &alice, id, true).await;
    let repo = &h.server.repositories.values()[0];
    sweep(&h.server, repo, None).await.unwrap();
    let request = fake.request(0).await;
    assert_eq!(request["commit"], CONTROL_SHA);
    assert_eq!(request["env"]["CRAB_HEAD_SHA"], head);
    assert_eq!(request["env"]["CRAB_BASE_SHA"], base);
    assert_eq!(request["env"]["CRAB_REVIEW"], "1");
    let run_url = request["env"]["CRAB_RUN_URL"].as_str().unwrap();
    assert_eq!(fetch(run_url, ci_token, &head).await, head);
    let check = required_check(&h, &alice).await;
    assert_eq!(check["provider"], "buildkite");
    assert_eq!(check["state"], "success");

    let review_url = &format!("{run_url}/review");
    let client = reqwest::Client::new();
    let report = json!({"head_sha":head,"base_sha":base,"complete":true,
    "output":{"title":"CodeRabbit review","summary":"One finding.","annotations":[
        {"path":"README.md","start_line":1,"end_line":1,"level":"notice","message":"Clarify this change."}
    ]}});
    let rejected = client
        .post(review_url)
        .bearer_auth(ci_token)
        .json(&report)
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::NOT_FOUND);
    // Only the CI token confirms, only for the run's commit, and replays agree.
    let review_token = connected["review_token"].as_str().unwrap();
    for (token, sha, status) in [
        (review_token, &head, StatusCode::NOT_FOUND),
        (ci_token, &base, StatusCode::CONFLICT),
        (ci_token, &head, StatusCode::NO_CONTENT),
    ] {
        let confirmed = client
            .post(format!("{run_url}/confirm"))
            .bearer_auth(token)
            .json(&json!({"sha":sha}))
            .send()
            .await
            .unwrap();
        assert_eq!(confirmed.status(), status);
    }
    for _ in 0..2 {
        let posted = client
            .post(review_url)
            .bearer_auth(review_token)
            .json(&report)
            .send()
            .await
            .unwrap();
        assert_eq!(posted.status(), StatusCode::NO_CONTENT);
    }
    let runs = h
        .json(&format!("{ROOT}/commits/{head}/check-runs?pull=1"), &alice)
        .await;
    assert_eq!(
        runs["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|run| run["provider"] == "coderabbit")
            .count(),
        1
    );
    assert_eq!(fake.requests.lock().await.len(), 1);
    h.write(
        Method::PUT,
        &format!("{ROOT}/rulesets"),
        &alice,
        json!({
            "expected_version":0,
            "rulesets":[{"id":Uuid::now_v7(),"name":"Allow rewrites on the review branch",
                "target":"branch","enforcement":"active","include":["feature"],"exclude":[],
                "restrict_creations":false,"restrict_deletions":false,"require_pull_request":false,
                "required_approvals":0,"required_code_owner_reviews":false,"required_checks":[],
                "required_integrations":[],"force_pushes":"allow"}],
        }),
    )
    .await
    .error_for_status()
    .unwrap();
    std::fs::write(source.path().join("README.md"), "base\nrevised feature\n").unwrap();
    git::success(source.path(), &["commit", "--amend", "-am", "revised"]).await;
    let new_head = git::success(source.path(), &["rev-parse", "HEAD"]).await;
    let lease = format!("--force-with-lease=refs/heads/feature:{head}");
    assert!(
        git::with_http_token(
            source.path(),
            &write,
            &[
                "push",
                &lease,
                &format!("{}/git/team/private.git", h.origin),
                "feature"
            ]
        )
        .await
    );
    let waiting = h.json(PULL, &alice).await;
    assert_eq!(waiting["head_oid"], new_head);
    assert!(waiting["merge_requirements"]["checks"][0]["state"].is_null());
    let stale = client
        .post(review_url)
        .bearer_auth(review_token)
        .json(&report)
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    sweep(&h.server, repo, None).await.unwrap();
    let result = h.json(PULL, &alice).await;
    assert_eq!(
        result["merge_requirements"]["checks"][0]["state"],
        "success"
    );
    h.write(
        Method::PUT,
        &format!("{PULL}/auto-merge"),
        &alice,
        json!({"request_id":Uuid::now_v7(),"version":result["version"],"base_oid":base,
            "head_oid":new_head,"method":"merge_commit","queue":true}),
    )
    .await
    .error_for_status()
    .unwrap();
    let worker = tokio::spawn(crate::api::auto_merge::run(Arc::clone(&h.server)));
    let actual = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let result = h.json(PULL, &alice).await;
            if result["state"] == "merged" {
                break result;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    let candidate = fake.request(2).await;
    let tested = candidate["env"]["CRAB_HEAD_SHA"].as_str().unwrap();
    assert_ne!(tested, new_head);
    assert_eq!(candidate["env"]["CRAB_REVIEW"], "");
    assert_eq!(actual["merge"]["commit_oid"], tested);
    assert_eq!(
        repo.ref_oid("refs/heads/main").await.unwrap().as_deref(),
        Some(tested)
    );
    h.close().await;
    worker.await.unwrap().unwrap();
    provider.abort();
}

#[tokio::test]
async fn a_confirmed_buildkite_run_waiting_at_a_block_step_cannot_pass() {
    let fake = Fake::default();
    fake.states.lock().await.push_back(("passed", true));
    let (h, provider) = fake.serve().await;
    let alice = h.login().await;
    let id = Uuid::now_v7();
    let connected = connect(&h, &alice, id, None).await;
    *fake.token.lock().await = Some(connected["ci_token"].as_str().unwrap().into());
    let (_source, _write, _head, _base) = open_pull(&h, &alice).await;
    require(&h, &alice, id, false).await;

    sweep(&h.server, &h.server.repositories.values()[0], None)
        .await
        .unwrap();

    assert_eq!(required_check(&h, &alice).await["state"], "pending");
    h.close().await;
    provider.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_links_the_queued_build_without_dispatching_twice() {
    let fake = Fake {
        lose_create_reply: true,
        ..Default::default()
    };
    let (h, provider) = fake.serve().await;
    let alice = h.login().await;
    let id = Uuid::now_v7();
    connect(&h, &alice, id, None).await;
    let (_source, _write, _head, _base) = open_pull(&h, &alice).await;
    require(&h, &alice, id, false).await;
    let repo = &h.server.repositories.values()[0];
    let history = format!("{SETTINGS}/{id}/runs");
    sweep(&h.server, repo, None).await.unwrap();
    let unknown = h.json(&history, &alice).await;
    assert_eq!(unknown[0]["status"], "queued");
    assert!(unknown[0]["details_url"].is_null());

    tokio::time::sleep(Duration::from_millis(cell::LEASE_MS)).await;
    sweep(&h.server, repo, None).await.unwrap();

    let recovered = h.json(&history, &alice).await;
    assert_eq!(recovered[0]["id"], unknown[0]["id"]);
    assert_eq!(recovered[0]["status"], "queued");
    assert_eq!(
        recovered[0]["details_url"],
        "https://buildkite.com/org/ci/builds/1"
    );
    assert_eq!(fake.requests.lock().await.len(), 1);
    h.close().await;
    provider.abort();
}

#[tokio::test]
async fn connections_retry_rotate_and_disconnect_without_trusting_names() {
    let fake = Fake::default();
    fake.states.lock().await.push_back(("failed", false));
    let (h, provider) = fake.serve().await;
    let alice = h.login().await;
    let id = Uuid::now_v7();
    let connected = connect(&h, &alice, id, None).await;
    // A lost setup reply recovers the same credential.
    assert_eq!(connect(&h, &alice, id, None).await, connected);
    assert!(connected["review_token"].is_null());
    let token = connected["ci_token"].as_str().unwrap().to_owned();
    *fake.token.lock().await = Some(token.clone());
    let history = format!("{SETTINGS}/{id}/runs");
    assert_eq!(h.json(&history, &alice).await, json!([]));
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    assert_eq!(status(&h, &history, &bob).await, StatusCode::NOT_FOUND);
    *h.provider.mode.lock().await = "admin".into();

    let (_source, _write, head, _base) = open_pull(&h, &alice).await;
    require(&h, &alice, id, false).await;
    // A manual report under the connection's name cannot satisfy it.
    h.write(
        Method::POST,
        &format!("{ROOT}/check-runs"),
        &alice,
        json!({"request_id":Uuid::now_v7(),"head_sha":head,"name":"CI","status":"completed",
            "conclusion":"success","details_url":null,
            "output":{"title":"Manual report","summary":"Same name.","text":null}}),
    )
    .await
    .error_for_status()
    .unwrap();
    let waiting = required_check(&h, &alice).await;
    assert!(waiting["state"].is_null());
    assert_eq!(waiting["integration_id"], json!(id));

    let repo = &h.server.repositories.values()[0];
    sweep(&h.server, repo, None).await.unwrap();
    let failed = h.json(&history, &alice).await;
    assert_eq!(failed[0]["oid"], head);
    assert_eq!(failed[0]["conclusion"], "failure");
    assert_eq!(failed[0]["can_retry"], true);
    assert_eq!(required_check(&h, &alice).await["state"], "failure");
    let retry = format!("{history}/{}/retry", failed[0]["id"].as_str().unwrap());
    let request = json!({"request_id":Uuid::now_v7()});
    for _ in 0..2 {
        h.write(Method::POST, &retry, &alice, request.clone())
            .await
            .error_for_status()
            .unwrap();
    }
    sweep(&h.server, repo, None).await.unwrap();
    let passed = h.json(&history, &alice).await;
    assert_eq!(passed[0]["id"], request["request_id"]);
    assert_eq!(passed[0]["conclusion"], "success");
    assert!(passed[1].get("can_retry").is_none());
    assert_eq!(required_check(&h, &alice).await["state"], "success");

    let rotated: Value = h
        .write(
            Method::POST,
            SETTINGS,
            &alice,
            json!({"kind":"rotate","id":id,"expected":id,"credential":Uuid::now_v7()}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let rotated_token = rotated["ci_token"].as_str().unwrap();
    assert_ne!(rotated_token, token);
    // Runs and results under the old credential no longer count.
    assert!(required_check(&h, &alice).await["state"].is_null());
    let run_url = fake.request(1).await["env"]["CRAB_RUN_URL"]
        .as_str()
        .unwrap()
        .to_owned();
    let revoked = reqwest::Client::new()
        .post(format!("{run_url}/confirm"))
        .bearer_auth(&token)
        .json(&json!({"sha":head}))
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::NOT_FOUND);
    *fake.token.lock().await = Some(rotated_token.into());
    sweep(&h.server, repo, None).await.unwrap();
    assert_eq!(required_check(&h, &alice).await["state"], "success");

    h.write(
        Method::POST,
        SETTINGS,
        &alice,
        json!({"kind":"disconnect","id":id,"expected":rotated["connection"]["credential_version"]}),
    )
    .await
    .error_for_status()
    .unwrap();
    assert_eq!(status(&h, &history, &alice).await, StatusCode::NOT_FOUND);
    let reconnect = json!({"kind":"connect","id":id,"name":"CI",
        "pipeline":{"provider":"buildkite","binding":BINDING,"reviewer":null}});
    assert_eq!(
        h.write(Method::POST, SETTINGS, &alice, reconnect)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(required_check(&h, &alice).await["provider"], "integration");
    h.close().await;
    provider.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn pipelines_test_a_candidate_prepared_outside_the_queue() {
    let fake = Fake::default();
    let (h, provider) = fake.serve().await;
    let alice = h.login().await;
    let id = Uuid::now_v7();
    let token = connect(&h, &alice, id, None).await["ci_token"]
        .as_str()
        .unwrap()
        .to_owned();
    *fake.token.lock().await = Some(token.clone());
    let (_source, _write, head, base) = open_pull(&h, &alice).await;
    require(&h, &alice, id, false).await;
    let repo = &h.server.repositories.values()[0];
    sweep(&h.server, repo, None).await.unwrap();
    assert_eq!(fake.requests.lock().await.len(), 1);

    let route = format!("{PULL}/merge-candidate");
    let preview = h.json(&route, &alice).await["preview"].clone();
    let prepared: Value = h
        .write(Method::POST, &route, &alice, preview)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let commit = prepared["commit"].as_str().unwrap();
    assert_eq!(
        h.json(&route, &alice).await["candidate"]["promotion"],
        "checks_pending"
    );
    for _ in 0..2 {
        sweep(&h.server, repo, None).await.unwrap();
    }
    assert_eq!(fake.requests.lock().await.len(), 2);
    let request = fake.request(1).await;
    assert_eq!(request["env"]["CRAB_HEAD_SHA"], commit);
    assert_eq!(request["env"]["CRAB_BASE_SHA"], "");
    let run_url = request["env"]["CRAB_RUN_URL"].as_str().unwrap();
    assert_eq!(fetch(run_url, &token, commit).await, commit);
    let candidate = h.json(&route, &alice).await["candidate"].clone();
    assert_eq!(candidate["required_checks"][0]["state"], "success");
    assert_eq!(candidate["promotion"], "ready");

    let version = h.json(PULL, &alice).await["version"].clone();
    h.write(
        Method::POST,
        &format!("{PULL}/merge"),
        &alice,
        json!({"request_id":Uuid::now_v7(),"method":"merge_commit","version":version,
            "base_oid":base,"head_oid":head,"tested_candidate_oid":commit}),
    )
    .await
    .error_for_status()
    .unwrap();
    assert_eq!(
        repo.ref_oid("refs/heads/main").await.unwrap().as_deref(),
        Some(commit)
    );
    h.close().await;
    provider.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn pipelines_fetch_a_private_fork_head_through_the_upstream_run() {
    use crate::catalog::{
        BrowserNamespace, GitImportReservation, MembershipActor, RepositoryApplicationState,
        visibility::Visibility,
    };
    use crate::tests::http::organizations;

    let fake = Fake::default();
    let id = Uuid::now_v7();
    let (h, provider) = fake.serve_for(Some(id)).await;
    let catalog = h.server.catalog().unwrap();
    catalog
        .mark_cell_ready(h.server.repositories.values()[0].id)
        .await
        .unwrap();
    let (organization, _, _) = organizations::bootstrap(&h).await;
    let alice = h.login().await;
    organizations::set_private_forks(&h, organization, &alice, true).await;
    let owner = h
        .json(&format!("/api/organizations/{organization}"), &alice)
        .await["organization"]["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    let record = catalog
        .reserve_git_import(
            BrowserNamespace::Organization {
                id: organization,
                owner: owner.clone(),
            },
            GitImportReservation {
                id,
                name: "upstream".into(),
                description: String::new(),
                visibility: Visibility::Private,
                forked_from: None,
                mirror: None,
            },
            MembershipActor {
                issuer: h.provider.issuer.clone(),
                subject: "alice-id".into(),
            },
            vec![],
        )
        .await
        .unwrap();
    catalog.initialize_git(&record, "main", true).await.unwrap();
    h.server
        .initialize_catalog_repository(id, RepositoryApplicationState::GitImportPending)
        .await
        .unwrap();
    h.server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();

    let root = format!("/api/repos/{owner}/upstream");
    // Organization repositories bind browser writes to their own ID.
    let write = async |method: Method, path: String, body: Value| -> Value {
        let session = h.json("/api/session", &alice).await;
        h.http
            .request(method, format!("{}{path}", h.origin))
            .header(reqwest::header::COOKIE, &alice)
            .header(reqwest::header::ORIGIN, &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header("x-crab-repository-id", id.to_string())
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap_or(Value::Null)
    };
    let remote = async |name: &str| {
        let token: Value = h
            .write(
                Method::POST,
                "/api/git-token",
                &alice,
                json!({"owner":owner,"repository":name,"access":"write"}),
            )
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let mut url = url::Url::parse(&format!("{}/git/{owner}/{name}.git", h.origin)).unwrap();
        url.set_username("crab").unwrap();
        url.set_password(token["token"].as_str()).unwrap();
        url
    };
    let source = tempfile::tempdir().unwrap();
    git::push_review_branches(source.path(), remote("upstream").await.as_str()).await;
    let base = git::success(source.path(), &["rev-parse", "main"]).await;
    let request = Uuid::now_v7();
    write(
        Method::POST,
        format!("{root}/forks"),
        json!({"request_id":request,"name":"fork"}),
    )
    .await;
    let job = format!("/api/organizations/{organization}/repositories/imports/git/{request}");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match h.json(&job, &alice).await["state"].as_str() {
                Some("succeeded") => break,
                Some("queued" | "running") => tokio::time::sleep(Duration::from_millis(100)).await,
                state => panic!("Fork import ended as {state:?}"),
            }
        }
    })
    .await
    .unwrap();
    // The head exists only in the fork, so the run must serve it from there.
    git::success(
        source.path(),
        &["commit", "--allow-empty", "-m", "Change in the fork"],
    )
    .await;
    let head = git::success(source.path(), &["rev-parse", "HEAD"]).await;
    git::success(
        source.path(),
        &[
            "push",
            remote("fork").await.as_str(),
            "HEAD:refs/heads/feature",
        ],
    )
    .await;
    let fork = h
        .server
        .repositories
        .get(&(owner.clone(), "fork".into()))
        .unwrap();
    write(
        Method::POST,
        format!("{root}/pulls"),
        json!({"request_id":Uuid::now_v7(),"title":"Fork change","body":"",
        "base_ref":"refs/heads/main","head_ref":"refs/heads/feature","head_repository":fork.id,
        "expected":{"base_oid":base,"head_oid":head}}),
    )
    .await;
    let connection = Uuid::now_v7();
    let connected = write(Method::POST, format!("{root}/settings/integrations"), json!({"kind":"connect",
        "id":connection,"name":"CI","pipeline":{"provider":"buildkite","binding":BINDING,"reviewer":null}}))
        .await;
    let token = connected["ci_token"].as_str().unwrap().to_owned();
    *fake.token.lock().await = Some(token.clone());
    write(
        Method::PUT,
        format!("{root}/settings/branch-protections"),
        json!({"expected_version":0,"rules":[{"branch":"main","required_approvals":0,
            "required_integrations":[connection]}]}),
    )
    .await;

    let upstream = h.server.repositories.by_id(id).unwrap();
    assert_ne!(
        upstream
            .ref_oid("refs/heads/feature")
            .await
            .unwrap()
            .as_deref(),
        Some(head.as_str())
    );
    sweep(&h.server, &upstream, None).await.unwrap();
    let started = fake.request(0).await;
    assert_eq!(started["env"]["CRAB_HEAD_SHA"], head);
    assert_eq!(started["env"]["CRAB_BASE_SHA"], base);
    let run_url = started["env"]["CRAB_RUN_URL"].as_str().unwrap();
    assert_eq!(fetch(run_url, &token, &head).await, head);
    let pull = h.json(&format!("{root}/pulls/1"), &alice).await;
    assert_eq!(pull["merge_requirements"]["checks"][0]["state"], "success");
    h.close().await;
    provider.abort();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires agent-browser and the built embedded UI against the native repository Cell"]
async fn native_browser_shows_a_new_pipeline_run_after_refresh() {
    let fake = Fake::default();
    let (h, provider) = fake.serve().await;
    let alice = h.login().await;
    connect(&h, &alice, Uuid::now_v7(), None).await;
    let (_source, _write, head, _base) = open_pull(&h, &alice).await;

    let browser = Browser::new("ci-runs");
    browser
        .run(&[
            "open",
            &format!("{}/team/private/settings/integrations", h.origin),
        ])
        .await;
    browser.sign_in().await;
    browser.run(&["wait", "--text", "Recent runs"]).await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Recent runs for CI",
        ])
        .await;
    browser.run(&["wait", "--text", "No runs yet."]).await;

    let repo = &h.server.repositories.values()[0];
    sweep(&h.server, repo, None).await.unwrap();
    browser
        .run(&["find", "role", "button", "click", "--name", "Refresh runs"])
        .await;
    browser.run(&["wait", "--text", "Open Buildkite run"]).await;
    assert!(browser.run(&["snapshot"]).await.contains(&head));
    browser.run(&["close"]).await;
    h.close().await;
    provider.abort();
}

#[test]
fn only_a_confirmed_exact_checkout_can_pass() {
    const LINK: &str = "https://ci.example/builds/3";
    let run = |build: Option<u64>, attempts: u8, confirmed: bool| -> cell::Run {
        // A run with a build has a check that links it.
        let check = build.map(|_| {
            json!({"number":1, "create_submission_id":([0_u8; 16]),
                "author":{"issuer":"urn:test", "subject":"ci", "name":"CI"},
                "oid":"a".repeat(40), "name":"CI", "status":0, "conclusion":null,
                "details_url":LINK, "output_title":"CI", "version":1, "started_at_ms":null,
                "completed_at_ms":null, "created_at_ms":0, "updated_at_ms":0})
        });
        serde_json::from_value(json!({
            "id":Uuid::nil(), "credential":Uuid::nil(), "created_at":0, "action_at":0,
            "target":{"connection":Uuid::nil(), "pull":1, "oid":"a".repeat(40), "base":null},
            "build":build, "attempts":attempts, "confirmed":confirmed, "check":check,
            "review_digest":null,
        }))
        .unwrap()
    };
    let observed = |conclusion| -> std::result::Result<_, ProviderError> {
        Ok(Observed {
            id: BuildId::Number(7),
            url: Some("https://ci.example/builds/7".into()),
            status: CheckStatus::Completed,
            conclusion: Some(conclusion),
        })
    };
    let started = Some("https://ci.example/builds/7");
    use CheckConclusion::*;
    for (run, observed, expected) in [
        (
            run(None, 1, true),
            observed(Success),
            (Some(7), started, Some(Success)),
        ),
        (
            run(None, 1, false),
            observed(Success),
            (Some(7), started, Some(ActionRequired)),
        ),
        (
            run(None, 1, false),
            observed(Failure),
            (Some(7), started, Some(Failure)),
        ),
        (
            run(Some(3), 1, true),
            Err(ProviderError::Rejected),
            (Some(3), Some(LINK), Some(ActionRequired)),
        ),
        (
            run(None, MAX_UNCONFIRMED, false),
            Err(ProviderError::Unconfirmed),
            (None, None, Some(ActionRequired)),
        ),
        (
            run(Some(3), MAX_UNCONFIRMED, false),
            Err(ProviderError::Unconfirmed),
            (Some(3), Some(LINK), None),
        ),
        (
            run(None, 1, false),
            Err(ProviderError::Unconfirmed),
            (None, None, None),
        ),
    ] {
        let outcome = outcome(Provider::Buildkite, &run, observed);
        assert_eq!(
            (outcome.build, outcome.url.as_deref(), outcome.conclusion),
            (expected.0.map(BuildId::Number), expected.1, expected.2),
            "{}",
            outcome.summary
        );
    }
}
