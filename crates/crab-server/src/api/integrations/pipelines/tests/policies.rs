use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn a_green_runner_cannot_override_an_immutable_policy_failure() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let alice = h.login().await;
    let (_source, _write, head, _base) = open_pull(&h, &alice).await;
    let id = Uuid::now_v7();
    let path = format!("{SETTINGS}/configure");
    let mut setup = json!({"id":id,"name":"Release policy","configuration":{
        "job":{"provider":"external","label":"Trusted runner","endpoint":endpoint,"job":"checks","revision":"v1"},
        "secret":"fixture-token","policies":["snyk","cosign"]}});
    for invalid in [json!(["unknown"]), json!(["snyk", "snyk"])] {
        let mut bad = setup.clone();
        bad["configuration"]["policies"] = invalid;
        assert!(
            h.write(Method::POST, &path, &alice, bad)
                .await
                .status()
                .is_client_error()
        );
    }
    let response: Value = h
        .write(Method::POST, &path, &alice, setup.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = response["ci_token"].as_str().unwrap().to_owned();
    setup["configuration"]["policies"] = json!([]);
    assert_eq!(
        h.write(Method::POST, &path, &alice, setup).await.status(),
        StatusCode::CONFLICT
    );
    require(&h, &alice, id, false).await;
    let origin = h.origin.clone();
    let dispatch = move |Json(body): Json<Value>| async move {
        let env = &body["inputs"];
        let run = env["CRAB_RUN_URL"].as_str().unwrap();
        let sha = env["CRAB_HEAD_SHA"].as_str().unwrap();
        assert_eq!(fetch(run, &token, sha).await, sha);
        let pass = json!({"provider":"cosign","state":"success"});
        let fail = json!({"provider":"snyk","state":"failure"});
        let send = async |results: Value| {
            reqwest::Client::new()
                .post(format!("{run}/confirm"))
                .bearer_auth(&token)
                .json(&json!({"sha":sha,"results":results}))
                .send()
                .await
                .unwrap()
                .status()
        };
        for invalid in [
            json!([]),
            json!([pass]),
            json!([pass, pass]),
            json!([pass, fail, pass]),
        ] {
            assert_eq!(send(invalid).await, StatusCode::CONFLICT);
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("results.json");
        std::fs::write(&path, json!({"sha":sha,"results":[fail,pass]}).to_string()).unwrap();
        let status = tokio::process::Command::new(if cfg!(windows) { "python" } else { "python3" })
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/examples/ci/crab_ci.py"
            ))
            .args(["confirm", "--results"])
            .arg(path)
            .env("CRAB_ORIGIN", origin)
            .env("CRAB_RUN_URL", run)
            .env("CRAB_HEAD_SHA", sha)
            .env("CRAB_CI_TOKEN", &token)
            .kill_on_drop(true)
            .status()
            .await
            .unwrap();
        assert!(status.success());
        assert_eq!(send(json!([pass, fail])).await, StatusCode::NO_CONTENT);
        assert_eq!(
            send(json!([pass,{"provider":"snyk","state":"success"}])).await,
            StatusCode::CONFLICT
        );
        Json(
            json!({"dispatch_id":body["dispatch_id"],"job":"checks","revision":"v1","run_id":"job-1","status":"completed","conclusion":"success"}),
        )
    };
    let api = Router::new().route("/v1/runs", post(dispatch));
    let task = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    sweep(&h.server, &h.server.repositories.values()[0], None)
        .await
        .unwrap();
    assert_eq!(required_check(&h, &alice).await["state"], "failure");
    let checks = format!("{ROOT}/commits/{head}/check-runs");
    let number = h.json(&format!("{checks}?pull=1"), &alice).await["items"][0]["id"]
        .as_u64()
        .unwrap();
    let detail = h.json(&format!("{checks}/{number}?pull=1"), &alice).await;
    let steps = &detail["output"]["steps"];
    assert_eq!(steps[0]["name"], "Cosign");
    assert_eq!(steps[0]["conclusion"], "success");
    assert_eq!(steps[1]["name"], "Snyk");
    assert_eq!(steps[1]["conclusion"], "failure");
    task.abort();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sonar_gate_uses_the_matching_revision_and_never_the_latest_gate() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/sonar", listener.local_addr().unwrap());
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let alice = h.login().await;
    let (_source, _write, head, base) = open_pull(&h, &alice).await;
    let id = Uuid::now_v7();
    let make = |url: &str| {
        json!({"id":id,"name":"Quality gate","configuration":{
        "job":{"provider":"sonarqube","endpoint":url,"project":"team:work","branch":"main"},
        "secret":"fixture-token"}})
    };
    let path = format!("{SETTINGS}/configure");
    assert!(
        h.write(
            Method::POST,
            &path,
            &alice,
            make(&format!("{endpoint}?q=1"))
        )
        .await
        .status()
        .is_client_error()
    );
    let reply = h
        .write(Method::POST, &path, &alice, make(&endpoint))
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(reply, json!({"attached":true}));
    require(&h, &alice, id, false).await;
    let analyses = move |headers: HeaderMap, Query(query): Query<BTreeMap<String, String>>| async move {
        assert!(headers["authorization"] == "Bearer fixture-token");
        assert_eq!(query["project"], "team:work");
        assert_eq!(query["branch"], "main");
        Json(
            json!({"analyses":[{"key":"latest","revision":base},{"key":"matched","revision":head}]}),
        )
    };
    let gate = move |Query(query): Query<BTreeMap<String, String>>| async move {
        assert_eq!(query["analysisId"], "matched");
        Json(json!({"projectStatus":{"status":"OK"}}))
    };
    let api = Router::new()
        .route("/sonar/api/project_analyses/search", get(analyses))
        .route("/sonar/api/qualitygates/project_status", get(gate));
    let task = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    sweep(&h.server, &h.server.repositories.values()[0], None)
        .await
        .unwrap();
    assert_eq!(required_check(&h, &alice).await["state"], "success");
    task.abort();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retrieval_confirmation_requires_live_pins_and_replays_only_the_same_verdict() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let alice = h.login().await;
    let (_source, _write, head, base) = open_pull(&h, &alice).await;
    let id = Uuid::now_v7();
    let repository = h.server.repositories.values()[0].id;
    let setup = json!({"id":id,"name":"Search quality","configuration":{
        "job":{"provider":"external","label":"Trusted runner","endpoint":endpoint,"job":"checks","revision":"v1"},
        "secret":"fixture-token","policies":["retrieval"]}});
    let response: Value = h
        .write(
            Method::POST,
            &format!("{SETTINGS}/configure"),
            &alice,
            setup,
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = response["ci_token"].as_str().unwrap().to_owned();
    require(&h, &alice, id, false).await;
    let dispatch = move |Json(body): Json<Value>| async move {
        let env = &body["inputs"];
        let run = env["CRAB_RUN_URL"].as_str().unwrap();
        let sha = env["CRAB_HEAD_SHA"].as_str().unwrap();
        assert_eq!(env["CRAB_BASE_SHA"], base);
        let hash = "c".repeat(64);
        let mut report = json!({
            "repository":repository,"base":base,"candidate":sha,
            "base_spec":hash,"candidate_spec":hash,"policy_sha256":hash,
            "runner_sha256":hash,"report_sha256":hash,"config":"default",
            "split":"train","k":1,"passed":true,
            "queries":[{"id":"survey","slice":"all","scores":[1000000,1000000],"hits":[[1,2],[1,3]]}]
        });
        let send = async |evidence: Value| {
            let result = json!({"provider":"retrieval","state":"success","retrieval":evidence});
            reqwest::Client::new()
                .post(format!("{run}/confirm"))
                .bearer_auth(&token)
                .json(&json!({"sha":sha,"results":[result]}))
                .send()
                .await
                .unwrap()
                .status()
        };
        for (field, wrong) in [
            ("repository", json!(Uuid::now_v7())),
            ("candidate", json!(base)),
            ("base", json!(sha)),
        ] {
            let mut stale = report.clone();
            stale[field] = wrong;
            assert_eq!(send(stale).await, StatusCode::CONFLICT);
        }
        assert_eq!(send(report.clone()).await, StatusCode::NO_CONTENT);
        assert_eq!(send(report.clone()).await, StatusCode::NO_CONTENT);
        report["policy_sha256"] = json!("a".repeat(64));
        assert_eq!(send(report).await, StatusCode::CONFLICT);
        Json(
            json!({"dispatch_id":body["dispatch_id"],"job":"checks","revision":"v1","run_id":"job-1","status":"completed","conclusion":"success"}),
        )
    };
    let api = Router::new().route("/v1/runs", post(dispatch));
    let task = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    sweep(&h.server, &h.server.repositories.values()[0], None)
        .await
        .unwrap();
    assert_eq!(required_check(&h, &alice).await["state"], "success");
    let checks = format!("{ROOT}/commits/{head}/check-runs");
    let number = h.json(&format!("{checks}?pull=1"), &alice).await["items"][0]["id"]
        .as_u64()
        .unwrap();
    let detail = h.json(&format!("{checks}/{number}?pull=1"), &alice).await;
    assert_eq!(detail["output"]["steps"][0]["name"], "Retrieval quality");
    task.abort();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the Lance reader, Python with LanceDB, pyarrow and requests"]
async fn private_lance_release_requires_verified_promotion_and_rollback() {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let cookie = h.login().await;
    let repo = &h.server.repositories.values()[0];
    let scratch = tempfile::tempdir().unwrap();
    let mut client = tokio::process::Command::new("python")
        .arg("-B")
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../crab/scripts/e2e/qualify_lance_release.py"),
        )
        .current_dir(scratch.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", scratch.path())
        .env("TMPDIR", scratch.path())
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let setup = json!({"origin": h.origin, "repository":repo.id, "cookie":cookie});
    client
        .stdin
        .take()
        .unwrap()
        .write_all(setup.to_string().as_bytes())
        .await
        .unwrap();
    // The harness doesn't start the production pipeline worker.
    let status = tokio::time::timeout(Duration::from_secs(180), async {
        loop {
            tokio::select! {
                status = client.wait() => break status.unwrap(),
                _ = tokio::time::sleep(Duration::from_millis(300)) => {
                    sweep(&h.server,repo,None).await.unwrap();
                }
            }
        }
    })
    .await;
    h.close().await;
    assert!(status.unwrap().success());
}
