use crate::server::http::router;
use crate::tests::git;
use crate::tests::server as fixtures;
use axum::extract::Request;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use axum::http::StatusCode;
use serde_json::{Value, json};
use tower::ServiceExt;

mod auto_merge;
mod branch_restore;
mod branch_update;
mod candidate;
mod check_history;
mod last_push;
mod merged_comparison;
mod open_comparison;
mod recent_pushes;
mod retarget;
mod stacked;
mod strict_head;
mod templates;

async fn json_request(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    body: Value,
) -> (StatusCode, Value) {
    let response = client
        .request(method, url)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    (status, value)
}

#[tokio::test(flavor = "multi_thread")]
async fn pull_preview_matches_git_and_creation_keeps_the_inspected_tips() {
    let server = fixtures::fixture().await;
    server
        .cells()
        .unwrap()
        .initialize(crate::cells::Address::Directory)
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let app = router(Arc::clone(&server));
    let http = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stopped.cancelled_owned())
            .await
            .unwrap();
    });
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    let git_url = format!("http://127.0.0.1:{port}/git/team/repo.git");
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    for _ in 0..5 {
        git::success(path, &["commit", "--allow-empty", "-m", "Shared history"]).await;
    }
    git::success(path, &["commit", "--allow-empty", "-m", "common"]).await;
    let common = git::success(path, &["rev-parse", "HEAD"]).await;
    git::success(path, &["branch", "topic"]).await;
    for (branch, file) in [("main", "base-only.txt"), ("topic", "topic-only.txt")] {
        git::success(path, &["checkout", branch]).await;
        std::fs::write(path.join(file), "content\n").unwrap();
        git::success(path, &["add", file]).await;
        git::success(path, &["commit", "-m", file]).await;
        git::success(path, &["push", &git_url, branch]).await;
    }
    {
        use crab_remote_git::{OperationKind, OperationLimits, RepositoryOptions, Revision};
        let repo = server.repositories.values()[0]
            .open_current(&server, RepositoryOptions::default(), &server.cancellation)
            .await
            .unwrap();
        let limits = OperationLimits {
            max_history_commits: 3,
            ..OperationLimits::default()
        };
        let operation = repo
            .operation_with_limits(OperationKind::Compare, &server.cancellation, limits)
            .await
            .unwrap();
        let base = repo
            .snapshot(&Revision::parse("refs/heads/main").unwrap(), &operation)
            .await
            .unwrap();
        let head = repo
            .snapshot(&Revision::parse("refs/heads/topic").unwrap(), &operation)
            .await
            .unwrap();
        let bases = head.merge_bases(&base, &operation).await;
        let bases = operation.finish(bases).await.unwrap();
        assert_eq!(
            bases,
            vec![gix_hash::ObjectId::from_hex(common.as_bytes()).unwrap()]
        );
    }
    let root = format!("http://127.0.0.1:{port}/api/repos/team/repo");
    let client = reqwest::Client::builder()
        .default_headers(reqwest::header::HeaderMap::from_iter([(
            reqwest::header::HeaderName::from_static("x-crab-repository-id"),
            server.repositories.values()[0]
                .id
                .to_string()
                .parse()
                .unwrap(),
        )]))
        .build()
        .unwrap();
    let preview_url =
        format!("{root}/changes?rev=refs/heads/topic&base=refs/heads/main&merge_base=true");
    let preview: Value = client
        .get(&preview_url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let paths = preview["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        paths.join("\n"),
        git::success(path, &["diff", "--name-only", "main...topic"]).await
    );
    assert_eq!(preview["base"], common);
    assert_eq!(
        preview["base_tip"],
        git::success(path, &["rev-parse", "main"]).await
    );

    let pulls = format!("{root}/pulls");
    let mut input = json!({
        "request_id": uuid::Uuid::now_v7(), "title":"Exact comparison", "body":"",
        "base_ref":"refs/heads/main", "head_ref":"refs/heads/topic",
        "expected": {"base_oid":preview["base_tip"], "head_oid":preview["commit"]},
    });
    let repo = &server.repositories.values()[0];
    for reference in ["refs/heads/main", "refs/heads/topic"] {
        let (status, body) =
            crab_remote::publication::with_leases::<_, crab_remote::publication::Error, _, _>(
                &repo.store,
                &repo.layout,
                [reference.to_owned()],
                std::time::Duration::from_secs(30),
                &server.cancellation,
                |_, _| async {
                    Ok(json_request(&client, reqwest::Method::POST, &pulls, input.clone()).await)
                },
            )
            .await
            .unwrap();
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{reference}: {body}");
    }
    git::success(path, &["commit", "--allow-empty", "-m", "topic moves"]).await;
    let updated = git::success(path, &["rev-parse", "HEAD"]).await;
    git::success(path, &["push", &git_url, "topic"]).await;
    let (status, body) = json_request(&client, reqwest::Method::POST, &pulls, input.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "comparison_changed");
    assert_eq!(
        json_request(&client, reqwest::Method::POST, &pulls, input.clone())
            .await
            .1,
        body
    );

    input["request_id"] = json!(uuid::Uuid::now_v7());
    input["expected"]["head_oid"] = json!(updated);
    let (status, pull) = json_request(&client, reqwest::Method::POST, &pulls, input.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{pull}");
    assert_eq!(pull["number"], 1);
    assert_eq!(pull["original_head_oid"], updated);
    git::success(
        path,
        &["commit", "--allow-empty", "-m", "topic moves again"],
    )
    .await;
    git::success(path, &["push", &git_url, "topic"]).await;
    let (status, replay) = json_request(&client, reqwest::Method::POST, &pulls, input).await;
    assert_eq!(status, StatusCode::CREATED, "{replay}");
    assert_eq!(replay["number"], 1);
    assert_eq!(replay["original_head_oid"], updated);

    stop.cancel();
    http.await.unwrap();
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pull_requests_follow_live_branches_and_persist_discussion_state() {
    let server = fixtures::fixture().await;
    server
        .cells()
        .unwrap()
        .initialize(crate::cells::Address::Directory)
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let app = router(Arc::clone(&server));
    let http = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stopped.cancelled_owned())
            .await
            .unwrap();
    });
    let source = tempfile::tempdir().unwrap();
    let source_path = source.path();
    let git_url = format!("http://127.0.0.1:{port}/git/team/repo.git");
    git::success(
        source_path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    std::fs::write(source_path.join("README.md"), "base\n").unwrap();
    git::success(source_path, &["add", "README.md"]).await;
    git::success(source_path, &["commit", "-m", "base"]).await;
    git::success(source_path, &["push", &git_url, "main"]).await;
    let feature_source = tempfile::tempdir().unwrap();
    git::success(
        feature_source.path(),
        &["clone", "--depth=1", "--branch", "main", &git_url, "."],
    )
    .await;
    let path = feature_source.path();
    assert!(path.join(".git/shallow").is_file());
    git::success(path, &["checkout", "-b", "feature"]).await;
    std::fs::write(path.join("README.md"), "base\nfeature one\n").unwrap();
    git::success(path, &["commit", "-am", "feature one"]).await;
    let first_head = git::success(path, &["rev-parse", "HEAD"]).await;
    git::success(path, &["push", &git_url, "feature"]).await;

    let client = reqwest::Client::builder()
        .default_headers(reqwest::header::HeaderMap::from_iter([(
            reqwest::header::HeaderName::from_static("x-crab-repository-id"),
            server.repositories.values()[0]
                .id
                .to_string()
                .parse()
                .unwrap(),
        )]))
        .build()
        .unwrap();
    let root = format!("http://127.0.0.1:{port}/api/repos/team/repo/pulls");
    let input = json!({
        "request_id":"00000000-0000-4000-8000-000000000001",
        "title":"Improve the README",
        "body":"Please review **this change**.",
        "base_ref":"refs/heads/main",
        "head_ref":"refs/heads/feature"
    });
    let (status, pull) = json_request(&client, reqwest::Method::POST, &root, input.clone()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(pull["number"], 1);
    assert_eq!(pull["head_oid"], first_head);
    assert_eq!(pull["branches_available"], true);
    assert_eq!(pull["can_decide"], false);
    let pull_url = format!("{root}/1");
    let compare = client
        .get(format!(
            "http://127.0.0.1:{port}/api/repos/team/repo/changes?rev={}&base={}",
            pull["head_oid"].as_str().unwrap(),
            pull["base_oid"].as_str().unwrap()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(compare.status(), StatusCode::OK);
    let compare: Value = serde_json::from_slice(&compare.bytes().await.unwrap()).unwrap();
    assert_eq!(compare["changes"][0]["path"], "README.md");

    let comment = json!({
        "request_id":"00000000-0000-4000-8000-000000000002",
        "body":"The exact diff looks good."
    });
    assert_eq!(
        json_request(
            &client,
            reqwest::Method::POST,
            &format!("{pull_url}/comments"),
            comment.clone(),
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        json_request(
            &client,
            reqwest::Method::POST,
            &format!("{pull_url}/comments"),
            comment,
        )
        .await
        .1["number"],
        1
    );
    assert_eq!(
        json_request(
            &client,
            reqwest::Method::POST,
            &format!("{pull_url}/comments"),
            json!({
                "request_id":"00000000-0000-4000-8000-000000000005",
                "body":"A second comment verifies Cell pagination."
            }),
        )
        .await
        .1["number"],
        2
    );
    let first_page: Value = serde_json::from_slice(
        &client
            .get(format!("{pull_url}/comments?limit=1"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(first_page["items"][0]["number"], 2);
    assert_eq!(first_page["next"], 2);
    let second_page: Value = serde_json::from_slice(
        &client
            .get(format!("{pull_url}/comments?limit=1&before=2"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(second_page["items"][0]["number"], 1);

    let review = json!({
        "request_id":"00000000-0000-4000-8000-000000000003",
        "body":"I left notes without deciding on my own change.",
        "state":"commented", "commit_oid":first_head
    });
    let review_url = format!("{pull_url}/reviews");
    for (commit, expected) in [
        (None, StatusCode::UNPROCESSABLE_ENTITY),
        (Some("0".repeat(40)), StatusCode::BAD_REQUEST),
        (Some("A".repeat(40)), StatusCode::BAD_REQUEST),
        (Some("g".repeat(40)), StatusCode::BAD_REQUEST),
        (Some("a".repeat(39)), StatusCode::BAD_REQUEST),
    ] {
        let mut invalid = review.clone();
        if let Some(commit) = commit {
            invalid["commit_oid"] = json!(commit);
        } else {
            invalid.as_object_mut().unwrap().remove("commit_oid");
        }
        let response = json_request(&client, reqwest::Method::POST, &review_url, invalid).await;
        assert_eq!(response.0, expected);
    }
    let created_review =
        json_request(&client, reqwest::Method::POST, &review_url, review.clone()).await;
    assert_eq!(created_review.0, StatusCode::CREATED);
    assert_eq!(created_review.1["commit_oid"], first_head);
    assert_eq!(created_review.1["current"], true);
    assert_eq!(
        json_request(
            &client,
            reqwest::Method::POST,
            &review_url,
            json!({
                "request_id":"00000000-0000-4000-8000-000000000004",
                "body":"Self approval is forbidden.",
                "state":"approved", "commit_oid":first_head
            }),
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    std::fs::write(path.join("README.md"), "base\nfeature one\nfeature two\n").unwrap();
    git::success(path, &["commit", "-am", "feature two"]).await;
    let second_head = git::success(path, &["rev-parse", "HEAD"]).await;
    git::success(path, &["push", &git_url, "feature"]).await;
    let replay = json_request(&client, reqwest::Method::POST, &root, input).await;
    assert_eq!(replay.0, StatusCode::CREATED);
    assert_eq!(replay.1["number"], 1);
    assert_eq!(replay.1["original_head_oid"], first_head);
    assert_eq!(replay.1["head_oid"], second_head);
    let reviews: Value = serde_json::from_slice(
        &client
            .get(&review_url)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(reviews["items"][0]["commit_oid"], first_head);
    assert_eq!(reviews["items"][0]["current"], false);
    assert_eq!(reviews["head_oid"], second_head);

    assert_eq!(
        json_request(
            &client,
            reqwest::Method::PATCH,
            &pull_url,
            json!({"version":0,"state":"closed"}),
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let closed = json_request(
        &client,
        reqwest::Method::PATCH,
        &pull_url,
        json!({"version":1,"state":"closed"}),
    )
    .await;
    assert_eq!(closed.0, StatusCode::OK);
    assert_eq!(closed.1["state"], "closed");
    assert_eq!(closed.1["closed_at"], closed.1["updated_at"]);
    assert_eq!(closed.1["merged_at"], Value::Null);
    let recovered_review = json_request(&client, reqwest::Method::POST, &review_url, review).await;
    assert_eq!(recovered_review.0, StatusCode::CREATED);
    assert_eq!(recovered_review.1["number"], 1);
    assert_eq!(recovered_review.1["current"], false);
    let closed_list: Value = serde_json::from_slice(
        &client
            .get(format!("{root}?q=is:closed"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(closed_list["items"][0]["number"], 1);
    assert_eq!(closed_list["items"][0]["closed_at"], closed.1["closed_at"]);
    let searched: Value = serde_json::from_slice(
        &client
            .get(format!("{root}?q=is:closed%20PLEASE%20REVIEW"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(searched["items"][0]["number"], 1);
    for (query, expected) in [
        (
            "is:closed (readme OR missing) AND \"Please review\" no:label",
            1,
        ),
        ("is:pr is:closed -is:merged draft:false", 1),
        ("is:closed (is:issue OR draft:true)", 0),
    ] {
        let response = client
            .get(&root)
            .query(&[("q", query)])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let response: Value = response.json().await.unwrap();
        assert_eq!(
            response["items"].as_array().unwrap().len(),
            expected,
            "{query}"
        );
    }

    git::success(path, &["checkout", "main"]).await;
    git::success(path, &["push", &git_url, ":refs/heads/feature"]).await;
    feature_source.close().unwrap();
    source.close().unwrap();
    let detail: Value = serde_json::from_slice(
        &client
            .get(&pull_url)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(detail["branches_available"], false);
    assert_eq!(detail["original_head_oid"], first_head);

    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    assert!(
        repo.store
            .list_prefix(&repo.layout.repo_path("app/v1/pulls"))
            .await
            .unwrap()
            .is_empty()
    );
    server.cancellation.cancel();
    stop.cancel();
    http.await.unwrap();
    server.receives.close();
    server.receives.wait().await;
    server.finish_maintenance().await.unwrap();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test]
async fn pull_creation_rejects_invalid_branch_pairs_before_writing_app_state() {
    let server = fixtures::fixture().await;
    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    for (base, head) in [
        ("refs/heads/main", "refs/heads/main"),
        ("main", "refs/heads/feature"),
        ("refs/heads/main", "refs/tags/v1"),
    ] {
        let response = router(Arc::clone(&server))
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/repos/team/repo/pulls")
                    .header("host", "localhost:8788")
                    .header("x-crab-repository-id", repo.id.to_string())
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(
                        json!({
                            "request_id":"00000000-0000-4000-8000-000000000001",
                            "title":"Title",
                            "body":"",
                            "base_ref":base,
                            "head_ref":head,
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    assert!(
        repo.store
            .list_prefix(&repo.layout.repo_path("app/v1/pulls"))
            .await
            .unwrap()
            .is_empty()
    );
    server.cancellation.cancel();
    server.shutdown_runtimes().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pull_request_merge_methods_use_canonical_ref_publication() {
    let mut server = fixtures::fixture().await;
    server
        .cells()
        .unwrap()
        .initialize(crate::cells::Address::Directory)
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mutable = Arc::get_mut(&mut server).unwrap();
    let repository = mutable
        .repositories
        .get_mut(&("team".into(), "repo".into()))
        .unwrap();
    repository.config.protected_branches = vec![crate::BranchProtection {
        branch: "main".into(),
        required_approvals: 0,
        required_code_owner_reviews: false,
        require_last_push_approval: false,
        require_conversation_resolution: false,
        require_up_to_date: false,
        require_merge_queue: false,
        require_linear_history: false,
        allow_deletions: false,
        required_checks: vec![],
        required_integrations: vec![],
        required_workflows: Vec::new(),
    }];
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let app = router(Arc::clone(&server));
    let http = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stopped.cancelled_owned())
            .await
            .unwrap();
    });
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    let git_url = format!("http://127.0.0.1:{port}/git/team/repo.git");
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    std::fs::write(path.join("README.md"), "base\n").unwrap();
    git::success(path, &["add", "README.md"]).await;
    git::success(path, &["commit", "-m", "base"]).await;
    let base = git::success(path, &["rev-parse", "HEAD"]).await;
    git::success(path, &["push", &git_url, "main"]).await;
    git::success(path, &["checkout", "-b", "feature"]).await;
    std::fs::write(path.join("FEATURE.md"), "merged through Crab\n").unwrap();
    git::success(path, &["add", "FEATURE.md"]).await;
    git::success(path, &["commit", "-m", "feature"]).await;
    let head = git::success(path, &["rev-parse", "HEAD"]).await;
    git::success(path, &["push", &git_url, "feature"]).await;

    let direct = git::git(
        path,
        &[
            "push",
            "--atomic",
            &git_url,
            "feature:main",
            "feature:protected-batch-side",
        ],
    )
    .await;
    assert!(!direct.status.success());
    assert!(
        String::from_utf8_lossy(&direct.stderr)
            .contains("protected branch requires a pull request")
    );
    let protected_refs = git::success(
        path,
        &[
            "ls-remote",
            &git_url,
            "refs/heads/main",
            "refs/heads/protected-batch-side",
        ],
    )
    .await;
    assert_eq!(protected_refs, format!("{base}\trefs/heads/main"));

    let catalog: Value = serde_json::from_slice(
        &reqwest::get(format!("http://127.0.0.1:{port}/api/repos"))
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        catalog["repositories"][0]["protected_branches"][0]["branch"],
        "main"
    );

    let client = reqwest::Client::builder()
        .default_headers(reqwest::header::HeaderMap::from_iter([(
            reqwest::header::HeaderName::from_static("x-crab-repository-id"),
            server.repositories.values()[0]
                .id
                .to_string()
                .parse()
                .unwrap(),
        )]))
        .build()
        .unwrap();
    let root = format!("http://127.0.0.1:{port}/api/repos/team/repo/pulls");
    let created = json_request(
        &client,
        reqwest::Method::POST,
        &root,
        json!({
            "request_id":"00000000-0000-4000-8000-000000000030",
            "title":"Merge the feature",
            "body":"Use the existing verified commits.",
            "base_ref":"refs/heads/main",
            "head_ref":"refs/heads/feature"
        }),
    )
    .await;
    assert_eq!(created.0, StatusCode::CREATED);
    let merge_input = json!({
        "request_id":"00000000-0000-4000-8000-000000000031",
        "version":created.1["version"],
        "method":"fast_forward",
        "base_oid":created.1["base_oid"],
        "head_oid":created.1["head_oid"]
    });
    let busy = Arc::clone(&server.transfer_admission.local)
        .acquire_many_owned(4)
        .await
        .unwrap();
    assert_eq!(
        json_request(
            &client,
            reqwest::Method::POST,
            &format!("{root}/1/merge"),
            merge_input.clone(),
        )
        .await
        .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    let pending: Value = serde_json::from_slice(
        &client
            .get(format!("{root}/1"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        pending["merge_pending"]["request_id"],
        "00000000-0000-4000-8000-000000000031"
    );
    assert_eq!(pending["can_manage"], false);
    assert_eq!(
        json_request(
            &client,
            reqwest::Method::PATCH,
            &format!("{root}/1"),
            json!({"version":pending["version"],"state":"closed"}),
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    drop(busy);
    let merged = json_request(
        &client,
        reqwest::Method::POST,
        &format!("{root}/1/merge"),
        merge_input.clone(),
    )
    .await;
    assert_eq!(merged.0, StatusCode::OK);
    assert_eq!(merged.1["state"], "merged");
    assert_eq!(merged.1["closed_at"], merged.1["updated_at"]);
    assert_eq!(merged.1["merged_at"], merged.1["closed_at"]);
    assert_eq!(merged.1["base_oid"], base);
    assert_eq!(merged.1["head_oid"], head);
    assert_eq!(merged.1["merge"]["commit_oid"], head);
    assert_eq!(merged.1["can_merge"], false);
    assert_eq!(
        json_request(
            &client,
            reqwest::Method::POST,
            &format!("{root}/1/merge"),
            merge_input,
        )
        .await
        .1["version"],
        merged.1["version"]
    );
    assert_eq!(
        json_request(
            &client,
            reqwest::Method::PATCH,
            &format!("{root}/1"),
            json!({"version":merged.1["version"],"state":"open"}),
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let refs: Value = serde_json::from_slice(
        &client
            .get(format!("http://127.0.0.1:{port}/api/repos/team/repo/refs"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(
        refs["refs"].as_array().unwrap().iter().any(|reference| {
            reference["name"] == "refs/heads/main" && reference["oid"] == head
        })
    );
    let compare = client
        .get(format!(
            "http://127.0.0.1:{port}/api/repos/team/repo/changes?rev={head}&base={base}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(compare.status(), StatusCode::OK);
    let compare: Value = serde_json::from_slice(&compare.bytes().await.unwrap()).unwrap();
    assert_eq!(compare["changes"][0]["path"], "FEATURE.md");
    git::success(path, &["push", &git_url, ":refs/heads/feature"]).await;
    let detail: Value = serde_json::from_slice(
        &client
            .get(format!("{root}/1"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(detail["branches_available"], true);
    assert_eq!(detail["base_oid"], base);
    assert_eq!(detail["head_oid"], head);

    git::success(path, &["checkout", "-b", "conflict", &base]).await;
    std::fs::write(path.join("CONFLICT.md"), "diverged\n").unwrap();
    git::success(path, &["add", "CONFLICT.md"]).await;
    git::success(path, &["commit", "-m", "diverged"]).await;
    let conflict_head = git::success(path, &["rev-parse", "HEAD"]).await;
    git::success(path, &["push", &git_url, "conflict"]).await;
    let second = json_request(
        &client,
        reqwest::Method::POST,
        &root,
        json!({
            "request_id":"00000000-0000-4000-8000-000000000032",
            "title":"Diverged change",
            "body":"This needs a merge commit.",
            "base_ref":"refs/heads/main",
            "head_ref":"refs/heads/conflict"
        }),
    )
    .await;
    assert_eq!(second.0, StatusCode::CREATED);
    let review = json_request(
        &client,
        reqwest::Method::POST,
        &format!("{root}/2/reviews"),
        json!({
            "request_id":uuid::Uuid::now_v7(),
            "body":"Reviewed source head",
            "state":"commented",
            "commit_oid":conflict_head
        }),
    )
    .await;
    assert_eq!(review.0, StatusCode::CREATED);
    let merge_commit = json_request(
        &client,
        reqwest::Method::POST,
        &format!("{root}/2/merge"),
        json!({
            "request_id":"00000000-0000-4000-8000-000000000033",
            "version":second.1["version"],
            "method":"merge_commit",
            "base_oid":second.1["base_oid"],
            "head_oid":second.1["head_oid"],
            "message":"Merge the diverged change"
        }),
    )
    .await;
    assert_eq!(merge_commit.0, StatusCode::OK, "{}", merge_commit.1);
    assert_eq!(merge_commit.1["merge"]["method"], "merge_commit");
    let reviews: Value = client
        .get(format!("{root}/2/reviews"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reviews["head_oid"], conflict_head);
    assert_eq!(reviews["items"][0]["commit_oid"], conflict_head);
    assert_eq!(reviews["items"][0]["current"], true);
    let participants: Value = client
        .get(format!("{root}/2/reviewers"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(participants["items"][0]["review"]["current"], true);
    assert_eq!(participants["head_oid"], conflict_head);
    let conversation: Value = client
        .get(format!("{root}/2/conversation?focus=review:1"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(conversation["head_oid"], conflict_head);
    assert_eq!(conversation["items"][0]["value"]["current"], true);
    assert_eq!(
        merge_commit.1["merge"]["message"],
        "Merge the diverged change"
    );
    let merge_oid = merge_commit.1["merge"]["commit_oid"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(merge_oid, head);
    assert_ne!(merge_oid, conflict_head);
    git::success(path, &["fetch", "--force", &git_url, "main"]).await;
    assert_eq!(
        git::success(path, &["rev-parse", "FETCH_HEAD^1"]).await,
        head
    );
    assert_eq!(
        git::success(path, &["rev-parse", "FETCH_HEAD^2"]).await,
        conflict_head
    );
    assert_eq!(
        git::success(path, &["show", "-s", "--format=%s", "FETCH_HEAD"]).await,
        "Merge the diverged change"
    );
    let merged_tree = git::success(path, &["ls-tree", "--name-only", "FETCH_HEAD"]).await;
    assert!(merged_tree.lines().any(|name| name == "FEATURE.md"));
    assert!(merged_tree.lines().any(|name| name == "CONFLICT.md"));

    git::success(path, &["checkout", "-B", "head-conflict", &merge_oid]).await;
    std::fs::write(path.join("README.md"), "changed by head\n").unwrap();
    git::success(path, &["add", "README.md"]).await;
    git::success(path, &["commit", "-m", "head conflict"]).await;
    git::success(path, &["push", &git_url, "head-conflict"]).await;
    let third = json_request(
        &client,
        reqwest::Method::POST,
        &root,
        json!({
            "request_id":"00000000-0000-4000-8000-000000000034",
            "title":"Conflicting head change",
            "body":"The base will change after this opens.",
            "base_ref":"refs/heads/main",
            "head_ref":"refs/heads/head-conflict"
        }),
    )
    .await;
    assert_eq!(third.0, StatusCode::CREATED);

    git::success(path, &["checkout", "-B", "base-change", &merge_oid]).await;
    std::fs::write(path.join("README.md"), "changed by base\n").unwrap();
    git::success(path, &["add", "README.md"]).await;
    git::success(path, &["commit", "-m", "base conflict"]).await;
    let advanced_base = git::success(path, &["rev-parse", "HEAD"]).await;
    git::success(path, &["push", &git_url, "base-change"]).await;
    let fourth = json_request(
        &client,
        reqwest::Method::POST,
        &root,
        json!({
            "request_id":"00000000-0000-4000-8000-000000000035",
            "title":"Advance the base",
            "body":"Publish the competing base change.",
            "base_ref":"refs/heads/main",
            "head_ref":"refs/heads/base-change"
        }),
    )
    .await;
    assert_eq!(fourth.0, StatusCode::CREATED);
    assert_eq!(
        json_request(
            &client,
            reqwest::Method::POST,
            &format!("{root}/4/merge"),
            json!({
                "request_id":"00000000-0000-4000-8000-000000000036",
                "version":fourth.1["version"],
                "method":"fast_forward",
                "base_oid":fourth.1["base_oid"],
                "head_oid":fourth.1["head_oid"]
            }),
        )
        .await
        .0,
        StatusCode::OK
    );
    let third_current: Value = serde_json::from_slice(
        &client
            .get(format!("{root}/3"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(third_current["base_oid"], advanced_base);
    let conflict = json_request(
        &client,
        reqwest::Method::POST,
        &format!("{root}/3/merge"),
        json!({
            "request_id":"00000000-0000-4000-8000-000000000037",
            "version":third_current["version"],
            "method":"merge_commit",
            "base_oid":third_current["base_oid"],
            "head_oid":third_current["head_oid"],
            "message":"This must conflict"
        }),
    )
    .await;
    assert_eq!(conflict.0, StatusCode::CONFLICT);
    assert_eq!(
        git::success(path, &["ls-remote", &git_url, "refs/heads/main"]).await,
        format!("{advanced_base}\trefs/heads/main")
    );

    source.close().unwrap();
    server.cancellation.cancel();
    stop.cancel();
    http.await.unwrap();
    server.receives.close();
    server.receives.wait().await;
    server.finish_maintenance().await.unwrap();
    server.shutdown_runtimes().await.unwrap();
}

mod http;
mod large_comparison;
mod merge_methods;
mod real_comparison;
