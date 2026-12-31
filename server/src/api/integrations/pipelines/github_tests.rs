use std::sync::atomic::{AtomicBool, Ordering};

use axum::{extract::State, response::IntoResponse};
use jsonwebtoken::{DecodingKey, Validation, decode};

use super::*;
use crate::tests::http::Harness;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const RUN: u64 = 9001;

/// A GitHub API double for one App installation and workflow.
#[derive(Clone)]
struct GitHub {
    verifier: Arc<DecodingKey>,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
    runs: Arc<Mutex<Vec<Value>>>,
    expire_token: Arc<AtomicBool>,
}

async fn handle(
    State(github): State<GitHub>,
    request: axum::extract::Request,
) -> axum::response::Response {
    let (parts, body) = request.into_parts();
    assert_eq!(parts.headers["x-github-api-version"], API_VERSION);
    let token = parts.headers["authorization"]
        .to_str()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap()
        .to_owned();
    let body = axum::body::to_bytes(body, 4096).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let path = parts.uri.path().to_owned();
    github
        .requests
        .lock()
        .await
        .push((format!("{} {path}", parts.method), body.clone()));
    if path.starts_with("/app") {
        let claims = decode::<Value>(&token, &github.verifier, &Validation::new(Algorithm::RS256))
            .unwrap()
            .claims;
        assert_eq!(claims["iss"], "7");
    } else {
        assert_eq!(token, "installation-token");
        if github.expire_token.swap(false, Ordering::SeqCst) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    let runs = github.runs.lock().await.clone();
    let reply = match (parts.method.as_str(), path.as_str()) {
        ("GET", "/app") => json!({"id":7,"slug":"crab-ci"}),
        ("POST", "/app/installations/42/access_tokens") => {
            assert_eq!(
                body,
                json!({"repository_ids":[123],"permissions":{"actions":"write"}})
            );
            json!({"token":"installation-token"})
        }
        ("POST", "/repos/example/ci/actions/workflows/456/dispatches") => {
            json!({"workflow_run_id":RUN})
        }
        ("GET", "/repos/example/ci/actions/workflows/456/runs") => {
            assert_eq!(
                parts.uri.query(),
                Some("event=workflow_dispatch&branch=main&actor=crab-ci%5Bbot%5D&per_page=100")
            );
            json!({"total_count":runs.len(),"workflow_runs":runs})
        }
        ("GET", "/repos/example/ci/actions/runs/9001") if !runs.is_empty() => runs[0].clone(),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(reply).into_response()
}

async fn fixture() -> (
    GitHubActions,
    GitHub,
    tokio::task::JoinHandle<()>,
    tempfile::TempDir,
) {
    let directory = tempfile::tempdir().unwrap();
    let key = directory.path().join("app.pem");
    let path = key.to_str().unwrap();
    let openssl = |args: &[&str]| {
        let output = std::process::Command::new("openssl")
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "Could not generate a GitHub App fixture key"
        );
        output.stdout
    };
    openssl(&["genpkey", "-algorithm", "RSA", "-out", path]);
    let verifier =
        Arc::new(DecodingKey::from_rsa_pem(&openssl(&["pkey", "-in", path, "-pubout"])).unwrap());
    let config = crate::GitHubActionsBinding {
        id: Uuid::from_u128(1),
        crab_repository: Uuid::from_u128(2),
        private_key_file: key.clone(),
        settings: crate::config::GitHubActionsJob {
            app_id: 7,
            installation: 42,
            repository: "example/ci".into(),
            repository_id: 123,
            workflow: 456,
            branch: "main".into(),
            commit: COMMIT.into(),
        },
    };
    // The operator's key file loads. Requests go to the API double instead.
    let loaded = GitHubActions::load(&config).await.unwrap();
    let github = GitHub {
        verifier,
        requests: Default::default(),
        runs: Default::default(),
        expire_token: Default::default(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let router = Router::new().fallback(handle).with_state(github.clone());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (GitHubActions { api, ..loaded }, github, task, directory)
}

fn run(dispatch: Uuid, status: &str, conclusion: Option<&str>) -> Value {
    json!({"id":RUN,"workflow_id":456,"display_title":title(dispatch),"event":"workflow_dispatch",
        "head_branch":"main","head_sha":COMMIT,"status":status,"conclusion":conclusion,
        "actor":{"login":"crab-ci[bot]"},"repository":{"id":123}})
}

#[tokio::test(flavor = "multi_thread")]
async fn github_actions_runs_and_confirms_a_required_crab_checkout() {
    use super::super::tests::{SETTINGS, fetch, open_pull, require, required_check};

    let (adapter, github, task, _key) = fixture().await;
    let binding = Uuid::from_u128(1);
    let h = Harness::with_pipelines(move |repository| async move {
        Pipelines {
            bindings: vec![Binding {
                id: binding,
                repository,
                revision: adapter.revision(),
                adapter: Box::new(adapter),
            }],
        }
    })
    .await;
    let alice = h.login().await;
    let connection = Uuid::now_v7();
    let connected: Value = h
        .write(
            reqwest::Method::POST,
            SETTINGS,
            &alice,
            json!({
                "kind":"connect", "id":connection, "name":"GitHub CI",
                "pipeline":{"provider":"github_actions", "binding":binding, "reviewer":null},
            }),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = connected["ci_token"].as_str().unwrap();
    let (_source, _write, head, base) = open_pull(&h, &alice).await;
    require(&h, &alice, connection, false).await;
    let repo = &h.server.repositories.values()[0];
    sweep(&h.server, repo, None).await.unwrap();
    assert_eq!(required_check(&h, &alice).await["state"], "pending");

    let inputs = github
        .requests
        .lock()
        .await
        .iter()
        .find(|(route, _)| route.ends_with("/dispatches"))
        .unwrap()
        .1["inputs"]
        .clone();
    assert_eq!(inputs["crab_base_sha"], base);
    assert_eq!(inputs["crab_head_sha"], head);
    let run_url = inputs["crab_run_url"].as_str().unwrap();
    let dispatch = Uuid::parse_str(inputs["crab_dispatch"].as_str().unwrap()).unwrap();
    assert_eq!(fetch(run_url, token, &head).await, head);
    let confirmation = h
        .http
        .post(format!("{run_url}/confirm"))
        .bearer_auth(token)
        .json(&json!({"sha":head}))
        .send()
        .await
        .unwrap();
    assert_eq!(confirmation.status(), StatusCode::NO_CONTENT);

    *github.runs.lock().await = vec![run(dispatch, "completed", Some("success"))];
    tokio::time::sleep(Duration::from_millis(cell::LEASE_MS)).await;
    sweep(&h.server, repo, None).await.unwrap();
    let check = required_check(&h, &alice).await;
    assert_eq!(check["provider"], "github_actions");
    assert_eq!(check["state"], "success");
    h.close().await;
    task.abort();
}

#[tokio::test]
async fn github_actions_dispatches_the_run_contract_and_accepts_only_its_runs() {
    let (adapter, github, task, _key) = fixture().await;
    let dispatch = Uuid::now_v7();
    let request = Request {
        dispatch,
        message: "Crab PR #1".into(),
        env: BTreeMap::from([
            (
                "CRAB_RUN_URL",
                "https://crab.example/ci/runs/r/d".to_owned(),
            ),
            ("CRAB_HEAD_SHA", "a".repeat(40)),
            ("CRAB_BASE_SHA", String::new()),
            ("CRAB_REVIEW", String::new()),
        ]),
    };
    let started = adapter.start(&request).await.ok().unwrap();
    assert_eq!(
        (started.id, started.url.as_deref(), started.status),
        (
            BuildId::Number(RUN),
            Some("https://github.com/example/ci/actions/runs/9001"),
            CheckStatus::Queued
        )
    );
    let dispatched = github
        .requests
        .lock()
        .await
        .iter()
        .find(|(route, _)| route.ends_with("/dispatches"))
        .unwrap()
        .1
        .clone();
    assert_eq!(
        dispatched,
        json!({"ref":"main","inputs":{"crab_dispatch":dispatch,
            "crab_run_url":"https://crab.example/ci/runs/r/d","crab_head_sha":"a".repeat(40),
            "crab_base_sha":"","crab_review":""}})
    );

    let observe = async |run: Value| {
        *github.runs.lock().await = vec![run];
        adapter
            .read(dispatch, &BuildId::Number(RUN))
            .await
            .map(|observed| (observed.status, observed.conclusion))
            .map_err(|error| matches!(error, ProviderError::Rejected))
    };
    use CheckConclusion::*;
    for (status, conclusion, expected) in [
        ("waiting", None, (CheckStatus::Queued, None)),
        ("in_progress", None, (CheckStatus::InProgress, None)),
        (
            "completed",
            Some("success"),
            (CheckStatus::Completed, Some(Success)),
        ),
        // Unknown terminal outcomes never satisfy a protected branch.
        (
            "completed",
            Some("startup_failure"),
            (CheckStatus::Completed, Some(Failure)),
        ),
    ] {
        assert_eq!(
            observe(run(dispatch, status, conclusion)).await,
            Ok(expected),
            "{status}"
        );
    }
    // Only App-dispatched runs of the pinned commit for this dispatch count.
    let passed = run(dispatch, "completed", Some("success"));
    for (field, value) in [
        ("head_sha", json!("f".repeat(40))),
        ("head_branch", json!("other")),
        ("display_title", json!(title(Uuid::now_v7()))),
        ("actor", json!({"login":"someone"})),
        ("repository", json!({"id":999})),
    ] {
        let mut changed = passed.clone();
        changed[field] = value;
        assert_eq!(observe(changed).await, Err(true), "{field}");
    }

    let minted = async || {
        github
            .requests
            .lock()
            .await
            .iter()
            .filter(|(route, _)| route.ends_with("/access_tokens"))
            .count()
    };
    assert_eq!(minted().await, 1);
    // A token that lapses early is replaced on the next request.
    *github.runs.lock().await = vec![passed.clone()];
    github.expire_token.store(true, Ordering::SeqCst);
    assert!(matches!(
        adapter.read(dispatch, &BuildId::Number(RUN)).await,
        Err(ProviderError::Unconfirmed)
    ));
    assert!(adapter.read(dispatch, &BuildId::Number(RUN)).await.is_ok());
    assert_eq!(minted().await, 2);

    // A lost dispatch reply recovers the run by its title, never a twin.
    let mut other = passed.clone();
    other["id"] = json!(RUN + 1);
    other["display_title"] = json!(title(Uuid::now_v7()));
    let mut twin = passed.clone();
    twin["id"] = json!(RUN + 2);
    *github.runs.lock().await = vec![other.clone(), passed.clone()];
    assert_eq!(
        adapter
            .find(dispatch)
            .await
            .ok()
            .flatten()
            .map(|observed| observed.id),
        Some(BuildId::Number(RUN))
    );
    *github.runs.lock().await = vec![other];
    assert!(matches!(adapter.find(dispatch).await, Ok(None)));
    *github.runs.lock().await = vec![passed, twin];
    assert!(matches!(
        adapter.find(dispatch).await,
        Err(ProviderError::Rejected)
    ));
    task.abort();
}
