use super::*;

#[tokio::test]
async fn discovery_requires_repo_scope_and_keeps_work_cursors_bound_to_the_query() {
    let h = rooted().await;
    let (cookie, key) = alice(&h).await;
    let limited = token(&h, &cookie, &["read:org"]).await;
    for path in [
        "/crab/search/repos",
        "/crab/search/issues?q=report",
        "/crab/search/prs?q=report",
        "/crab/search/code?q=report",
        "/crab/status",
        "/crab/repos/alice/project/browse/tree",
    ] {
        assert_eq!(
            rest(&h, &limited, Method::GET, path, None).await.status(),
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }
    for (path, input) in [
        ("/user/repos", json!({"name":"project","private":true})),
        (
            "/repos/alice/project/issues",
            json!({"title":"First report"}),
        ),
        (
            "/repos/alice/project/issues",
            json!({"title":"Second report"}),
        ),
    ] {
        rest(&h, &key, Method::POST, path, Some(input))
            .await
            .error_for_status()
            .unwrap();
    }
    let first = rest(
        &h,
        &key,
        Method::GET,
        "/crab/status?kind=issue&limit=1",
        None,
    )
    .await
    .error_for_status()
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    assert_eq!(first["items"][0]["repository"]["name"], "project");
    let cursor = first["next"].as_str().unwrap();
    let changed = format!("/crab/status?kind=issue&limit=1&relation=assigned&after={cursor}");
    assert!(
        rest(&h, &key, Method::GET, &changed, None)
            .await
            .status()
            .is_client_error()
    );
    for path in [
        "/crab/search/secrets",
        "/crab/repos/alice/project/browse/settings",
    ] {
        assert_eq!(
            rest(&h, &key, Method::GET, path, None).await.status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    h.close().await;
}
