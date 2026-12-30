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
async fn retrieval_regression_blocks_merge_until_repaired_head_is_confirmed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let alice = h.login().await;
    let (source, write, head, base) = open_pull(&h, &alice).await;
    let id = Uuid::now_v7();
    let repository = h.server.repositories.values()[0].id;
    let setup = json!({"id":id,"name":"Search quality",
        "retrieval":{"policy_sha256":"c".repeat(64),"runner_sha256":"c".repeat(64),
            "roster_sha256":"b9bfa4c427a699e3e7e30cc46e6bbc3d23ab634c9c0bf727d68cf99f80f96827",
            "min_score_ppm":900000,"max_drop_ppm":20000},
        "configuration":{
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
    let original = head.clone();
    let baseline = base.clone();
    let dispatch = move |Json(body): Json<Value>| async move {
        let env = &body["inputs"];
        let run = env["CRAB_RUN_URL"].as_str().unwrap();
        let sha = env["CRAB_HEAD_SHA"].as_str().unwrap();
        assert_eq!(env["CRAB_BASE_SHA"], base);
        let regression = sha == original;
        let hash = "c".repeat(64);
        let mut report = json!({
            "repository":repository,"base":base,"candidate":sha,
            "base_spec":"b".repeat(64),"candidate_spec":hash,"policy_sha256":hash,
            "runner_sha256":hash,"report_sha256":hash,"config":"default",
            "split":"train","k":1,"passed":true,
            "queries":[{"id":"survey","slice":"all","scores":[1000000,1000000],"hits":[[1,2],[1,3]]}]
        });
        let send = async |evidence: Value| {
            let state = if evidence["passed"] == true {
                "success"
            } else {
                "failure"
            };
            let result = json!({"provider":"retrieval","state":state,"retrieval":evidence});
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
            ("base_spec", json!(hash)),
            ("runner_sha256", json!("d".repeat(64))),
            ("policy_sha256", json!("e".repeat(64))),
            ("passed", json!(false)),
        ] {
            let mut stale = report.clone();
            stale[field] = wrong;
            assert_eq!(send(stale).await, StatusCode::CONFLICT);
        }
        if regression {
            report["queries"][0]["scores"][1] = json!(0);
            report["queries"][0]["hits"][1] = Value::Null;
            assert_eq!(send(report.clone()).await, StatusCode::CONFLICT);
            report["passed"] = json!(false);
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
    assert_eq!(required_check(&h, &alice).await["state"], "failure");
    let merge = async |oid: &str| {
        let version = h.json(PULL, &alice).await["version"].clone();
        h.write(
            Method::POST,
            &format!("{PULL}/merge"),
            &alice,
            json!({"request_id":Uuid::now_v7(),"method":"merge_commit","version":version,
                "base_oid":baseline,"head_oid":oid}),
        )
        .await
    };
    assert!(merge(&head).await.status().is_client_error());
    assert_eq!(h.json(PULL, &alice).await["state"], "open");
    std::fs::write(source.path().join("README.md"), "repaired ranking\n").unwrap();
    git::success(source.path(), &["commit", "-am", "repair"]).await;
    let head = git::success(source.path(), &["rev-parse", "HEAD"]).await;
    assert!(
        git::with_http_token(
            source.path(),
            &write,
            &[
                "push",
                &format!("{}/git/team/private.git", h.origin),
                "feature"
            ]
        )
        .await
    );
    assert!(required_check(&h, &alice).await["state"].is_null());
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
    merge(&head).await.error_for_status().unwrap();
    assert_eq!(h.json(PULL, &alice).await["state"], "merged");
    task.abort();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the sandboxed Lance reader and Python qualification environment"]
async fn private_lance_retrieval_release_cycle() {
    qualify_release("qualify_lance_releases.py").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the Lance reader, Python with LanceDB, pyarrow and requests"]
async fn private_lance_release_requires_verified_promotion_and_rollback() {
    qualify_release("qualify_lance_release.py").await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the sandboxed Lance reader and Python qualification environment"]
async fn three_nodes_serve_lance_releases() {
    let rustfs = std::env::var_os("CRAB_HTTP_CELL_TEST_BUCKET").is_some();
    let store = if rustfs {
        crate::tests::http::rustfs_store("lance-replicas")
    } else {
        crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()))
    };
    crate::server::peer_e2e_tests::query_cluster_on(
        &[2 << 30; 2],
        store,
        rustfs,
        async |h, hosts| {
            let origins: Vec<_> = hosts.iter().map(|host| host.origin.clone()).collect();
            exercise_release(h, "qualify_lance_releases.py", &origins, None).await;
        },
    )
    .await;
}

async fn qualify_release(script: &str) {
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    exercise_release(h, script, &[], None).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires disposable RustFS, OpenSSL 3, Lance reader and Python qualification environment"]
async fn lance_release_survives_owner_loss_in_separate_processes() {
    crate::server::peer_e2e_tests::lance_fleet::run(async |h, origins, crash| {
        exercise_release(h, "qualify_lance_releases.py", &origins, Some(crash)).await;
    })
    .await
}

async fn exercise_release(
    h: Harness,
    script: &str,
    replicas: &[String],
    mut crash: Option<tokio::sync::oneshot::Sender<tokio::sync::oneshot::Sender<()>>>,
) {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let cookie = h.login().await;
    let repo = &h.server.repositories.values()[0];
    let scratch = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new("python")
        .arg("-B")
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../crab/scripts/e2e")
                .join(script),
        )
        .current_dir(scratch.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", scratch.path())
        .env("TMPDIR", scratch.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut commands = BufReader::new(child.stdout.take().unwrap()).lines();
    let session = json!({"origin": h.origin, "cookie": cookie, "repository": repo.id, "replicas": replicas,"crash_owner":crash.is_some()});
    input
        .write_all(format!("{session}\n").as_bytes())
        .await
        .unwrap();
    // This harness has no background workers. Drain audit and drive jobs at
    // the same boundaries as the clients, before issuing dependent requests.
    let mut missing = None;
    let status = tokio::time::timeout(Duration::from_secs(240), async {
        while let Some(command) = commands.next_line().await.unwrap() {
            match command.as_str() {
                "crash" => {
                    let (done, wait) = tokio::sync::oneshot::channel();
                    crash.take().unwrap().send(done).unwrap();
                    wait.await.unwrap();
                }
                "prepare" => {
                    while crate::api::datasets::prepare_due(&h.server, repo)
                        .await
                        .unwrap()
                    {}
                }
                // Remove a warmed root from this disposable store only. The
                // owner must prove shared availability again before rollback.
                "remove_root" => {
                    let digest = commands.next_line().await.unwrap().unwrap();
                    let digest = blake3::Hash::from_hex(digest).unwrap();
                    let path = repo.layout.repo_path(&format!(
                        "v2/derived/dataset-shards-v1/{}/objects/{digest}",
                        repo.id
                    ));
                    let bytes = repo
                        .store
                        .get_immutable_bounded(&path, 2 << 20)
                        .await
                        .unwrap();
                    repo.store.delete(&path).await.unwrap();
                    missing = Some((path, bytes));
                }
                "restore_root" => {
                    let (path, bytes) = missing.take().unwrap();
                    repo.store.create_strict(&path, bytes).await.unwrap();
                }
                "audit" => h.drain_account_audit().await,
                "sweep" => {
                    sweep(&h.server, repo, None).await.unwrap();
                }
                _ => panic!("unexpected qualification command"),
            }
            input.write_all(b"ok\n").await.unwrap();
        }
        child.wait().await.unwrap()
    })
    .await;
    h.close().await;
    assert!(status.unwrap().success());
}
