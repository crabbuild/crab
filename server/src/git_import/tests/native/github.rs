use super::*;
use axum::{Json, Router, extract::Query, http::HeaderMap, routing::get};
use serde_json::Value;
use tokio::sync::Notify;

fn item(number: u64) -> Value {
    json!({
        "number": number, "title": format!("Historical item {number}"),
        "user": {"id": 42, "login": "writer"}, "body": "Description",
        "created_at": "2024-01-01T00:00:00Z", "updated_at": "2024-02-01T00:00:00Z",
        "labels":[{"id":18}], "assignees":[{"id":55, "login":"maintainer"}],
        "state": "closed", "closed_at": "2024-02-01T00:00:00Z"
    })
}

async fn history(h: &Harness, cookie: &str, path: &str, expected: &str) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let job = h.json(path, cookie).await;
            assert_eq!(job["state"], "succeeded", "{job}");
            if job["github"]["state"] == expected {
                return job;
            }
            assert_ne!(job["github"]["state"], "failed", "{job}");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn github_history_resumes_after_git_is_readable_without_refetching_git() {
    let h = harness("github-history").await;
    let cookie = h.login().await;
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("source");
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "--initial-branch=main", "."]).await;
    commit(&source, "file.txt", "hello", "First").await;
    let host = GitHost::serve(sources.path()).await;
    let gate = Arc::new(Notify::new());
    let waiting = Arc::clone(&gate);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let routes = Router::new()
        .route("/repos/org/source/labels", get(|headers: HeaderMap| async move {
            assert_eq!(headers["user-agent"], "crab-server");
            Json(json!([
                {"id":17,"name":"BUG","color":"aaaaaa","description":null},
                {"id":18,"name":"release","color":"EFAB01","description":"Ship it"}
            ]))
        }))
        .route("/repos/org/source/issues/comments", get(|| async {
            let mut issue = item(2);
            issue["id"] = json!(77);
            issue["body"] = json!("Issue reply");
            issue["issue_url"] = json!("https://api.github.com/repos/org/source/issues/2");
            let mut pull = issue.clone();
            pull["id"] = json!(78);
            pull["body"] = json!("PR reply");
            pull["issue_url"] = json!("https://api.github.com/repos/org/source/issues/3");
            Json(vec![issue.clone(), issue, pull])
        }))
        .route("/repos/org/source/pulls/comments", get(|| async {
            let mut inline = item(3);
            inline["id"] = json!(77);
            inline["pull_request_url"] = json!("https://api.github.com/repos/org/source/pulls/3");
            inline["path"] = json!("file.txt");
            inline["original_line"] = json!(2);
            inline["body"] = json!("Inline feedback");
            Json(vec![inline])
        }))
        .route("/repos/org/source/pulls/3/reviews", get(|headers: HeaderMap| async move {
            // Retrying PR 4 must not start the review scan over.
            assert_eq!(headers["authorization"], "Bearer retry");
            let review = json!({"id":77,"user":{"id":62,"login":"reader"},"state":"CHANGES_REQUESTED",
                "body":"Please revise","commit_id":"b".repeat(40),"submitted_at":"2024-01-05T00:00:00Z"});
            Json(json!([review, review, {"id":78,"state":"PENDING","body":"private draft"}]))
        }))
        .route("/repos/org/source/pulls/4/reviews", get(|headers: HeaderMap| async move {
            if headers["authorization"] != "Bearer final" {
                return Err(StatusCode::TOO_MANY_REQUESTS);
            }
            Ok(Json(json!([{"id":79,"user":{"id":62,"login":"reader"},"state":"APPROVED",
                "body":"","commit_id":"b".repeat(40),"submitted_at":"2024-01-05T00:00:00Z"}])))
        }))
        .route(
            "/repos/org/source/issues",
            get(move |Query(params): Query<BTreeMap<String, String>>| {
                let waiting = Arc::clone(&waiting);
                async move {
                    assert_eq!(params["state"], "all");
                    assert_eq!(params["direction"], "asc");
                    if params["page"] == "2" {
                        // A repeated source item must not overwrite or double-count the first page.
                        return Json(vec![item(2)]);
                    }
                    assert_eq!(params["page"], "1");
                    waiting.notified().await;
                    let mut issue = item(2);
                    issue["state_reason"] = json!("completed");
                    let mut stub = item(3);
                    stub["pull_request"] = json!({});
                    let mut page = vec![stub; 99];
                    page.push(issue);
                    Json(page)
                }
            }),
        )
        .route(
            "/repos/org/source/pulls",
            get(|headers: HeaderMap| async move {
                if headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    != Some("Bearer retry")
                {
                    return Err(StatusCode::FORBIDDEN);
                }
                let mut pull = item(3);
                pull["merged_at"] = pull["closed_at"].clone();
                pull["base"] = json!({"ref":"main","sha":"a".repeat(40),"repo":{"id":1}});
                pull["head"] = json!({"ref":"main","sha":"b".repeat(40),"repo":{"id":2}});
                let mut draft = pull.clone();
                draft["number"] = json!(4);
                draft["state"] = json!("open");
                draft["closed_at"] = Value::Null;
                draft["merged_at"] = Value::Null;
                draft["draft"] = json!(true);
                Ok(Json(vec![pull, draft]))
            }),
        );
    let task = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let context = h.server.git_import.as_ref().unwrap();
    context
        .github_fixture
        .set((host.url("source"), api))
        .unwrap();
    let id = Uuid::now_v7();
    let request = json!({"request_id":id, "owner":"team","name":"imported","source":"org/source","include_issues_and_pulls":true});
    h.write(Method::POST, "/api/imports/git", &cookie, request.clone())
        .await
        .error_for_status()
        .unwrap();
    let path = format!("/api/imports/git/{id}");
    wait_for_state(&h, &cookie, &path, "succeeded").await;
    let ready = history(&h, &cookie, &path, "running").await;
    assert_eq!(ready["repository"]["name"], "imported");
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "imported".into()))
        .unwrap();
    assert_eq!(
        repo.open_ref_view().await.unwrap().refs(),
        &branches_and_tags(&source).await
    );
    gate.notify_one();
    let failed = history(&h, &cookie, &path, "failed").await;
    assert_eq!(failed["resumable"], true);
    assert_eq!(failed["github"]["stage"], "pulls");
    assert_eq!(failed["github"]["issues"], 1);
    let issue = h.json("/api/repos/team/imported/issues/2", &cookie).await;
    assert_eq!(issue["author"]["name"], "writer (GitHub)");
    assert_eq!(issue["state_reason"], "completed");
    assert_eq!(issue["labels"][0]["name"], "release");
    assert_eq!(issue["labels"][0]["color"], "efab01");
    assert_eq!(issue["assignees"][0]["name"], "maintainer (GitHub)");
    assert!(issue["assignees"][0]["profile"].is_null());
    host.deny_advertisement();
    let retry = h
        .write(
            Method::POST,
            &format!("{path}/resume"),
            &cookie,
            json!({"token":"retry"}),
        )
        .await;
    assert_eq!(retry.status(), StatusCode::ACCEPTED);
    let paused = history(&h, &cookie, &path, "failed").await;
    assert_eq!(paused["github"]["stage"], "reviews", "{paused}");
    assert_eq!(paused["github"]["reviewed_pulls"], 1);
    assert_eq!(paused["github"]["reviews"], 1);
    h.write(
        Method::POST,
        &format!("{path}/resume"),
        &cookie,
        json!({"token":"final"}),
    )
    .await
    .error_for_status()
    .unwrap();
    let done = history(&h, &cookie, &path, "succeeded").await;
    assert_eq!(done["github"]["pulls"], 2);
    assert_eq!(done["github"]["issues"], 1);
    assert_eq!(done["github"]["comments"], 3);
    assert_eq!(done["github"]["reviews"], 2);
    assert_eq!(done["github"]["labels"], 2);
    assert_eq!(done["github"]["assignments"], 3);
    assert_eq!(done["github"]["skipped"], 0);
    assert_eq!(host.fetches(), 1);
    let issue_comments = h
        .json("/api/repos/team/imported/issues/2/comments", &cookie)
        .await;
    assert_eq!(issue_comments["items"][0]["body"], "Issue reply");
    let comments = h
        .json("/api/repos/team/imported/pulls/3/comments", &cookie)
        .await;
    assert_eq!(
        comments["items"][0]["body"],
        "GitHub review on `file.txt:2`\n\nInline feedback"
    );
    assert_eq!(comments["items"][1]["body"], "PR reply");
    let reviews = h
        .json("/api/repos/team/imported/pulls/3/reviews", &cookie)
        .await;
    assert_eq!(reviews["items"].as_array().unwrap().len(), 1);
    assert_eq!(reviews["items"][0]["state"], "changes_requested");
    assert_eq!(reviews["items"][0]["author"]["name"], "reader (GitHub)");
    let approvals = h
        .json("/api/repos/team/imported/pulls/4/reviews", &cookie)
        .await;
    assert_eq!(approvals["items"][0]["state"], "approved");
    assert_eq!(approvals["items"][0]["can_dismiss"], false);
    let pull = h.json("/api/repos/team/imported/pulls/3", &cookie).await;
    assert_eq!(pull["state"], "merged");
    assert_eq!(pull["labels"], issue["labels"]);
    assert_eq!(pull["assignees"], issue["assignees"]);
    assert_eq!(pull["merged_at"], issue["closed_at"]);
    let draft = h.json("/api/repos/team/imported/pulls/4", &cookie).await;
    assert_eq!(draft["draft"], true);
    assert_eq!(draft["merge_requirements"]["approvals"], 0);
    assert_eq!(draft["branches_available"], false);
    let mut changed = request;
    changed["include_issues_and_pulls"] = json!(false);
    assert_eq!(
        h.write(Method::POST, "/api/imports/git", &cookie, changed)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    task.abort();
    h.close().await;
}
