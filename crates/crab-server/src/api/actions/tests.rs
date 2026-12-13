use crate::tests::{git, http::Harness};
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};

const ROUTE: &str = "/api/repos/team/private/actions/workflows";

#[tokio::test(flavor = "multi_thread")]
async fn discovery_follows_the_authorized_default_branch_without_running_jobs() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let initial = h.json(ROUTE, &alice).await;
    assert_eq!(initial["workflows"], json!([]));
    h.write(
        Method::PUT,
        "/api/repos/team/private/settings/branch-protections",
        &alice,
        json!({"expected_version":0,"rules":[]}),
    )
    .await
    .error_for_status()
    .unwrap();
    let token: Value = h
        .write(
            Method::POST,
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
    let remote = format!("{}/git/team/private.git", h.origin);
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    let workflows = path.join(".github/workflows");
    std::fs::create_dir_all(workflows.join("nested")).unwrap();
    let definition = include_bytes!("../../../tests/actions/node.yml");
    std::fs::write(workflows.join("node.yml"), definition).unwrap();
    std::fs::write(workflows.join("nested/hidden.yaml"), definition).unwrap();
    std::fs::write(workflows.join("large.yaml"), vec![b'x'; 65537]).unwrap();
    std::fs::write(path.join("crab.yaml"), definition).unwrap();
    git::success(path, &["add", "."]).await;
    git::success(path, &["commit", "-m", "workflows"]).await;
    let commit = git::success(path, &["rev-parse", "HEAD"]).await;
    let blob = git::success(path, &["rev-parse", "HEAD:.github/workflows/node.yml"]).await;
    let push = async || {
        git::with_http_token(
            path,
            token["token"].as_str().unwrap(),
            &["push", &remote, "main"],
        )
        .await
    };
    assert!(push().await);
    let result = h.json(ROUTE, &alice).await;
    assert_eq!(result["commit"], commit);
    assert_eq!(result["execution_enabled"], false);
    assert_eq!(result["workflows"].as_array().unwrap().len(), 2);
    assert_eq!(result["workflows"][0]["diagnostic"], "workflow_too_large");
    assert_eq!(
        result["workflows"][1],
        json!({"path":".github/workflows/node.yml","oid":blob,"diagnostic":null})
    );
    let hidden = h
        .http
        .get(format!("{}{ROUTE}", h.origin))
        .send()
        .await
        .unwrap();
    assert_eq!(hidden.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(hidden.headers()[header::CACHE_CONTROL], "no-store");
    std::fs::remove_file(workflows.join("node.yml")).unwrap();
    git::success(path, &["commit", "-am", "remove workflow"]).await;
    assert!(push().await);
    let changed = h.json(ROUTE, &alice).await;
    assert_ne!(changed["commit"], commit);
    assert_eq!(changed["workflows"].as_array().unwrap().len(), 1);
    h.close().await;
}
