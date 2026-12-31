use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn shared_job_confirms_a_real_checkout_and_revocation_invalidates_its_check() {
    shared_job(&[]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn attached_policy_job_requires_every_decision_and_revocation_invalidates_its_check() {
    shared_job(&["cargo_deny", "slsa"]).await;
}

async fn shared_job(policies: &[&str]) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    h.server
        .catalog()
        .unwrap()
        .mark_cell_ready(h.server.repositories.values()[0].id)
        .await
        .unwrap();
    let (org, _, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let alice = h.login().await;
    let path = format!("/api/organizations/{org}/integrations");
    let binding = Uuid::now_v7();
    let mut setup = json!({"id":binding,"name":"Shared CI","configuration":{"job":{
        "provider":"external","label":"Test runner","endpoint":endpoint,"job":"checks","revision":"v1"},"secret":"fixture-secret"}});
    if !policies.is_empty() {
        setup["configuration"]["policies"] = json!(policies);
    }
    let save = async |cookie: &str| h.write(Method::POST, &path, cookie, setup.clone()).await;
    let response: Value = save(&alice)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = response["ci_token"].as_str().unwrap().to_owned();
    assert!(response == save(&alice).await.json::<Value>().await.unwrap());
    let list = h.json(&path, &alice).await;
    assert_eq!(list["items"][0]["id"], json!(binding));
    assert!(!list.to_string().contains("fixture-secret") && !list.to_string().contains(&token));
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    assert!(save(&bob).await.status().is_client_error());
    assert!(status(&h, &path, &bob).await.is_client_error());

    let connection = Uuid::now_v7();
    let attach = json!({"id":connection,"binding":binding});
    assert_eq!(
        h.write(
            Method::POST,
            &format!("{SETTINGS}/attach"),
            &alice,
            attach.clone()
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    let created = h
        .write(
            Method::POST,
            &format!("/api/organizations/{org}/repositories/creation"),
            &alice,
            json!({"request_id":Uuid::now_v7(),"name":"work","description":""}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    let owner = created["owner"].as_str().unwrap();
    let root = format!("/api/repos/{owner}/work");
    let settings = format!("{root}/settings/integrations");
    let session = h.json("/api/session", &alice).await;
    let write = async |method: Method, path: &str, body: Value| {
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
    };
    let shared = h.json(&settings, &alice).await;
    assert_eq!(shared["shared"][0]["id"], list["items"][0]["id"]);
    assert!(shared["shared"][0].get("authorization").is_none());
    let account = &list["accounts"][0];
    assert_eq!(account["id"], list["items"][0]["authorization"]);
    let mut different = setup.clone();
    different["id"] = json!(Uuid::now_v7());
    different["name"] = json!("Other");
    different["configuration"]["secret"] = json!({"id":account["id"],"version":0});
    different["configuration"]["job"]["endpoint"] = json!(format!("{endpoint}/other"));
    assert_eq!(
        h.write(Method::POST, &path, &alice, different)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let reply = write(Method::POST, &format!("{settings}/attach"), attach)
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(reply, json!({"attached":true}));
    assert_eq!(
        write(
            Method::POST,
            &settings,
            json!({"kind":"rotate","id":connection,"expected":connection,"credential":connection})
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    let git_token = h
        .write(
            Method::POST,
            "/api/git-token",
            &alice,
            json!({"owner":owner,"repository":"work","access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let mut remote = url::Url::parse(&format!("{}/git/{owner}/work.git", h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote.set_password(git_token["token"].as_str()).unwrap();
    let source = tempfile::tempdir().unwrap();
    let head = git::push_review_branches(source.path(), remote.as_str()).await;
    write(Method::POST,&format!("{root}/pulls"),json!({"request_id":Uuid::now_v7(),"title":"Pipeline","body":"","base_ref":"refs/heads/main","head_ref":"refs/heads/feature"}))
    .await.error_for_status().unwrap();
    write(Method::PUT,&format!("{root}/settings/branch-protections"),json!({"expected_version":0,"rules":[{"branch":"main","required_approvals":0,"required_integrations":[connection]}]}))
    .await.error_for_status().unwrap();

    let results = policies
        .iter()
        .map(|provider| json!({"provider":provider,"state":"success"}))
        .collect::<Vec<_>>();
    let dispatch = move |headers: HeaderMap, Json(body): Json<Value>| async move {
        assert!(headers["authorization"] == "Bearer fixture-secret");
        let run = body["inputs"]["CRAB_RUN_URL"].as_str().unwrap();
        let sha = body["inputs"]["CRAB_HEAD_SHA"].as_str().unwrap();
        assert_eq!(sha, head);
        assert_eq!(fetch(run, &token, sha).await, sha);
        let client = reqwest::Client::new();
        let confirm = |document: &Value| {
            client
                .post(format!("{run}/confirm"))
                .bearer_auth(&token)
                .json(document)
        };
        let mut document = json!({"sha":sha});
        if !results.is_empty() {
            assert_eq!(
                confirm(&document).send().await.unwrap().status(),
                StatusCode::CONFLICT
            );
            document["results"] = json!(results);
        }
        confirm(&document)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        Json(
            json!({"dispatch_id":body["dispatch_id"],"job":"checks","revision":"v1","run_id":"test-1","status":"completed","conclusion":"success"}),
        )
    };
    let api = Router::new().route("/v1/runs", post(dispatch));
    let task = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    let repo = h.server.repositories.by_id(id).unwrap();
    sweep(&h.server, &repo, None).await.unwrap();
    let pull = format!("{root}/pulls/1");
    let check =
        async || h.json(&pull, &alice).await["merge_requirements"]["checks"][0]["state"].clone();
    assert_eq!(check().await, "success");
    let remove = format!("{path}/{binding}");
    assert!(
        h.write(Method::DELETE, &remove, &bob, json!({}))
            .await
            .status()
            .is_client_error()
    );
    if policies.is_empty() {
        h.write(Method::DELETE, &remove, &alice, json!({}))
            .await
            .error_for_status()
            .unwrap();
    } else {
        let revoke = json!({"action":"revoke","id":account["id"],"expected":0,"jobs":[binding]});
        h.write(Method::POST, &format!("{path}/connections"), &alice, revoke)
            .await
            .error_for_status()
            .unwrap();
    }
    assert_ne!(check().await, "success");
    assert_eq!(save(&alice).await.status(), StatusCode::CONFLICT);
    let settings = h.json(&settings, &alice).await;
    assert_eq!(settings["shared"], json!([]));
    assert!(settings["items"][0]["pipeline"]["label"].is_null());
    task.abort();
    h.close().await;
}
