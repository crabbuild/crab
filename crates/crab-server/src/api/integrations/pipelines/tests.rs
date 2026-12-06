use super::*;
use crate::tests::{git, http::Harness};
use axum::{extract::State, routing::post};
use tokio::sync::Mutex;

const SETTINGS: &str = "/api/repos/team/private/settings/integrations";
const ROOT: &str = "/api/repos/team/private";
const CONTROL_SHA: &str = "013daa72080c3ab4c97781608257c9055ebf78f19";
const BINDING: Uuid = Uuid::from_u128(0x100);
const PIPELINE: Uuid = Uuid::from_u128(0x200);

#[tokio::test]
async fn buildkite_runs_the_crab_head_and_reports_an_advisory_review() {
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let provider = Router::new().route("/builds", post(
        |State(requests): State<Arc<Mutex<Vec<Value>>>>, Json(request): Json<Value>| async move {
            let revision = request["env"]["CRAB_HEAD_SHA"].clone();
            let dispatch = request["meta_data"]["crab-dispatch"].clone();
            let mut requests = requests.lock().await;
            let number = requests.len() + 1;
            requests.push(request);
            Json(json!({
                "number":number,"source":"api","state":"passed","pipeline":{"id":PIPELINE},
                "commit":CONTROL_SHA,"branch":"main",
                "meta_data":{"crab-dispatch":dispatch,"crab-tested-sha":revision},
            }))
        },
    )).with_state(Arc::clone(&requests));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let builds = format!("http://{}/builds", listener.local_addr().unwrap());
    let provider_task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let h = Harness::with_pipelines(Box::new(move |repo| {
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
    }))
    .await;
    let alice = h.login().await;
    let id = Uuid::now_v7();
    // The provider must match the operator binding, and only a reviewer can review.
    for (provider, reviewer) in [("github_actions", "coderabbit"), ("buildkite", "buildkite")] {
        let refused = json!({"kind":"connect_pipeline","id":id,"name":"CI",
            "pipeline":{"provider":provider,"binding":BINDING,"reviewer":reviewer}});
        let refused = h
            .write(reqwest::Method::POST, SETTINGS, &alice, refused)
            .await;
        assert!(refused.status().is_client_error(), "{provider} {reviewer}");
    }
    let data = json!({"kind":"connect_pipeline","id":id,"name":"CI",
        "pipeline":{"provider":"buildkite","binding":BINDING,"reviewer":"coderabbit"}});
    let connected: Value = h
        .write(reqwest::Method::POST, SETTINGS, &alice, data)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let write: Value = h
        .write(
            reqwest::Method::POST,
            "/api/git-token",
            &alice,
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut remote = url::Url::parse(&format!("{}/git/team/private.git", h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote.set_password(write["token"].as_str()).unwrap();
    let source = tempfile::tempdir().unwrap();
    let head = git::push_review_branches(source.path(), remote.as_str()).await;
    let base = git::success(source.path(), &["rev-parse", "main"]).await;
    h.write(reqwest::Method::POST, &format!("{ROOT}/pulls"), &alice,
        json!({"request_id":Uuid::now_v7(),"title":"Buildkite","body":"","base_ref":"refs/heads/main","head_ref":"refs/heads/feature"}))
        .await.error_for_status().unwrap();
    h.write(reqwest::Method::PUT, &format!("{ROOT}/settings/branch-protections"), &alice,
        json!({"expected_version":0,"rules":[{"branch":"main","required_approvals":0,"require_merge_queue":true,"required_integrations":[id]}]}))
        .await.error_for_status().unwrap();
    let repo = &h.server.repositories.values()[0];
    sweep(&h.server, repo, None).await.unwrap();
    let request = requests.lock().await.first().unwrap().clone();
    assert_eq!(request["commit"], CONTROL_SHA);
    assert_eq!(request["env"]["CRAB_HEAD_SHA"], head);
    assert_eq!(request["env"]["CRAB_BASE_SHA"], base);

    let checkout = tempfile::tempdir().unwrap();
    git::success(checkout.path(), &["init"]).await;
    let mut url = url::Url::parse(request["env"]["CRAB_HEAD_URL"].as_str().unwrap()).unwrap();
    url.set_username("crab-ci").unwrap();
    url.set_password(connected["fetch_token"].as_str()).unwrap();
    git::success(
        checkout.path(),
        &["-c", "protocol.version=2", "fetch", url.as_str(), &head],
    )
    .await;
    assert_eq!(
        git::success(checkout.path(), &["rev-parse", "FETCH_HEAD"]).await,
        head
    );
    let pull = format!("{ROOT}/pulls/1");
    let result = h.json(&pull, &alice).await;
    assert_eq!(
        result["merge_requirements"]["checks"][0]["provider"],
        "buildkite"
    );
    assert_eq!(
        result["merge_requirements"]["checks"][0]["state"],
        "success"
    );

    let review_url = request["env"]["CRAB_REVIEW_URL"].as_str().unwrap();
    let client = reqwest::Client::new();
    let report = json!({"head_sha":head,"base_sha":base,"complete":true,
    "output":{"title":"CodeRabbit review","summary":"One finding.","annotations":[
        {"path":"README.md","start_line":1,"end_line":1,"level":"notice","message":"Clarify this change."}
    ]}});
    let rejected = client
        .post(review_url)
        .bearer_auth(connected["fetch_token"].as_str().unwrap())
        .json(&report)
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::NOT_FOUND);
    for _ in 0..2 {
        let posted = client
            .post(review_url)
            .bearer_auth(connected["review_token"].as_str().unwrap())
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
    assert_eq!(requests.lock().await.len(), 1);
    h.write(
        reqwest::Method::PUT,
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
            write["token"].as_str().unwrap(),
            &[
                "push",
                &lease,
                &format!("{}/git/team/private.git", h.origin),
                "feature"
            ]
        )
        .await
    );
    let waiting = h.json(&pull, &alice).await;
    assert_eq!(waiting["head_oid"], new_head);
    assert!(waiting["merge_requirements"]["checks"][0]["state"].is_null());
    let stale = client
        .post(review_url)
        .bearer_auth(connected["review_token"].as_str().unwrap())
        .json(&report)
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    sweep(&h.server, repo, None).await.unwrap();
    let result = h.json(&pull, &alice).await;
    assert_eq!(
        result["merge_requirements"]["checks"][0]["state"],
        "success"
    );
    h.write(
        reqwest::Method::PUT,
        &format!("{pull}/auto-merge"),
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
            let result = h.json(&pull, &alice).await;
            if result["state"] == "merged" {
                break result;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    let candidate = requests.lock().await.get(2).unwrap().clone();
    let tested = candidate["env"]["CRAB_HEAD_SHA"].as_str().unwrap();
    assert_ne!(tested, new_head);
    assert_eq!(candidate["env"]["CRAB_REVIEW_URL"], "");
    assert_eq!(actual["merge"]["commit_oid"], tested);
    assert_eq!(
        repo.ref_oid("refs/heads/main").await.unwrap().as_deref(),
        Some(tested)
    );
    h.close().await;
    worker.await.unwrap().unwrap();
    provider_task.abort();
}

#[test]
fn only_a_confirmed_exact_checkout_can_pass() {
    let head = "a".repeat(40);
    let run = |build: Option<u64>, attempts: u8| -> cell::Run {
        serde_json::from_value(json!({
            "id":Uuid::nil(), "credential":Uuid::nil(), "created_at":0, "action_at":0,
            "target":{"connection":Uuid::nil(), "pull":1, "oid":head, "base":null},
            "build":build, "attempts":attempts, "check":null, "review_digest":null,
        }))
        .unwrap()
    };
    let other = "b".repeat(40);
    let observed = |conclusion, tested: Option<&str>| -> std::result::Result<_, ProviderError> {
        Ok(Observed {
            number: 7,
            status: CheckStatus::Completed,
            conclusion: Some(conclusion),
            tested: tested.map(str::to_owned),
        })
    };
    use CheckConclusion::*;
    for (run, observed, expected) in [
        (
            run(None, 1),
            observed(Success, Some(head.as_str())),
            (Some(7), Some(Success)),
        ),
        (
            run(None, 1),
            observed(Success, Some(other.as_str())),
            (Some(7), Some(ActionRequired)),
        ),
        (
            run(None, 1),
            observed(Success, None),
            (Some(7), Some(ActionRequired)),
        ),
        (
            run(None, 1),
            observed(Failure, None),
            (Some(7), Some(Failure)),
        ),
        (
            run(Some(3), 1),
            Err(ProviderError::Rejected),
            (Some(3), Some(ActionRequired)),
        ),
        (
            run(None, MAX_UNCONFIRMED),
            Err(ProviderError::Unconfirmed),
            (None, Some(ActionRequired)),
        ),
        (
            run(Some(3), MAX_UNCONFIRMED),
            Err(ProviderError::Unconfirmed),
            (Some(3), None),
        ),
        (run(None, 1), Err(ProviderError::Unconfirmed), (None, None)),
    ] {
        let outcome = outcome(Provider::Buildkite, &run, observed);
        assert_eq!(
            (outcome.build, outcome.conclusion),
            expected,
            "{}",
            outcome.summary
        );
    }
}
