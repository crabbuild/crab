use super::*;

#[tokio::test]
async fn result_connections_never_issue_runner_credentials_or_accept_reviewers() {
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let alice = h.login().await;
    let path = format!("{SETTINGS}/configure");
    for job in [
        json!({"provider":"github_checks","repository":"team/mirror","app_id":7,"check_name":"Policy"}),
        json!({"provider":"gitlab_status","project_id":42,"author_id":11,"status_name":"Coverage"}),
    ] {
        let id = Uuid::now_v7();
        let mut setup = json!({"id":id,"name":job["provider"],"configuration":{"job":job,"secret":"fixture-key"},"reviewer":"clippy"});
        assert!(
            h.write(Method::POST, &path, &alice, setup.clone())
                .await
                .status()
                .is_client_error()
        );
        setup["reviewer"] = Value::Null;
        let saved: Value = h
            .write(Method::POST, &path, &alice, setup)
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved, json!({"attached":true}));
        let rotate = json!({"kind":"rotate","id":id,"expected":id,"credential":Uuid::now_v7()});
        assert_eq!(
            h.write(Method::POST, SETTINGS, &alice, rotate)
                .await
                .status(),
            StatusCode::CONFLICT
        );
    }
    let list = h.json(SETTINGS, &alice).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 2);
    assert!(!list.to_string().contains("fixture-key"));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn trusted_report_step_posts_changed_file_annotations_under_the_selected_reviewer() {
    let fake = Fake::default();
    let (h, provider) = fake.serve().await;
    let alice = h.login().await;
    let (_source, _write, head, _) = open_pull(&h, &alice).await;
    let repo = &h.server.repositories.values()[0];
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("report.json");
    let python = if cfg!(windows) { "python" } else { "python3" };
    let diagnostics = json!({"diagnostics":[{
        "message":"Typo","location":{"path":"README.md","range":{"start":{"line":2}}}
    }]});
    let clippy = json!({"reason":"compiler-message","message":{
        "message":"Style","level":"warning",
        "spans":[{"file_name":"README.md","line_start":2,"line_end":2,"is_primary":true}]
    }});
    let done = json!({"reason":"build-finished","success":true});
    let reports = [
        ("reviewdog", diagnostics.to_string()),
        ("clippy", format!("{clippy}\n{done}")),
    ];
    for (index, (name, document)) in reports.into_iter().enumerate() {
        let id = Uuid::now_v7();
        let connected = connect(&h, &alice, id, Some(name)).await;
        *fake.token.lock().await = Some(connected["ci_token"].as_str().unwrap().into());
        sweep(&h.server, repo, None).await.unwrap();
        let env = fake.request(index).await["env"].clone();
        assert_eq!(env["CRAB_REVIEW"], name);
        std::fs::write(&report, document).unwrap();
        let status = tokio::process::Command::new(python)
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/examples/ci/crab_ci.py"
            ))
            .arg("review")
            .arg("--report")
            .arg(&report)
            .envs(
                env.as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k, v.as_str().unwrap())),
            )
            .env("CRAB_ORIGIN", &h.origin)
            .env("CRAB_CI_TOKEN", connected["ci_token"].as_str().unwrap())
            .env(
                "CRAB_REVIEW_TOKEN",
                connected["review_token"].as_str().unwrap(),
            )
            .kill_on_drop(true)
            .status()
            .await
            .unwrap();
        assert!(status.success());
        let runs = h
            .json(&format!("{ROOT}/commits/{head}/check-runs?pull=1"), &alice)
            .await;
        let review = runs["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|run| run["provider"] == name)
            .unwrap();
        assert_eq!(review["conclusion"], "neutral");
        let number = review["id"].as_u64().unwrap();
        let detail = h
            .json(
                &format!("{ROOT}/commits/{head}/check-runs/{number}?pull=1"),
                &alice,
            )
            .await;
        assert_eq!(detail["output"]["annotations"][0]["path"], "README.md");
        h.write(
            Method::POST,
            SETTINGS,
            &alice,
            json!({"kind":"disconnect","id":id,"expected":id}),
        )
        .await
        .error_for_status()
        .unwrap();
    }
    provider.abort();
    h.close().await;
}

#[tokio::test]
async fn organization_issues_review_credentials_only_for_dispatching_jobs() {
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let (org, _, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let alice = h.login().await;
    let path = format!("/api/organizations/{org}/integrations");
    let input = json!({"id":Uuid::now_v7(),"name":"Static review","reviewer":"reviewdog",
        "configuration":{"job":{"provider":"gitlab","project_id":17,"branch":"main","commit":CONTROL_SHA},"secret":"private-fixture"}});
    let saved = h
        .write(Method::POST, &path, &alice, input)
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let review = saved["review_token"].as_str().unwrap();
    assert_ne!(review, saved["ci_token"].as_str().unwrap());
    let input = json!({"id":Uuid::now_v7(),"name":"Security policy",
        "configuration":{"job":{"provider":"github_checks","repository":"team/ci","app_id":11,"check_name":"Policy"},"secret":""}});
    let saved = h
        .write(Method::POST, &path, &alice, input)
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(saved, json!({"attached":true}));
    let list = h.json(&path, &alice).await;
    assert_eq!(list["items"][0]["reviewer"], "reviewdog");
    assert!(!list.to_string().contains(review));
    h.close().await;
}
