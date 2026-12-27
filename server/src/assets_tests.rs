use super::*;
use http_body_util::BodyExt;

#[tokio::test]
async fn repository_deep_links_allow_dots_but_unknown_assets_are_not_html() {
    for (path, expected) in [
        ("/team/repo.name", StatusCode::OK),
        ("/team/repo.name/tree/main/src", StatusCode::OK),
        (
            "/team/repo.name/blob/feature%2Fx/src/main.rs",
            StatusCode::OK,
        ),
        ("/team/repo.name/commits/main/src", StatusCode::OK),
        (
            "/team/repo.name/commit/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            StatusCode::OK,
        ),
        ("/team/repo.name/issues/1", StatusCode::OK),
        ("/team/repo.name/agents", StatusCode::OK),
        (
            "/team/repo.name/agents/01941d40-a8b2-74ee-b639-8d0671d97033",
            StatusCode::OK,
        ),
        ("/team/repo.name/agents/invalid", StatusCode::NOT_FOUND),
        (
            "/team/repo.name/agents/01941d40-a8b2-74ee-b639-8d0671d97033/changes",
            StatusCode::NOT_FOUND,
        ),
        ("/team/repo.name/actions", StatusCode::OK),
        (
            "/team/repo.name/actions/runs/01941d40-a8b2-74ee-b639-8d0671d97033",
            StatusCode::OK,
        ),
        ("/team/repo.name/actions/runs", StatusCode::NOT_FOUND),
        (
            "/team/repo.name/actions/runs/invalid",
            StatusCode::NOT_FOUND,
        ),
        (
            "/team/repo.name/actions/runs/01941d40a8b274eeb6398d0671d97033",
            StatusCode::NOT_FOUND,
        ),
        (
            "/team/repo.name/actions/runs/01941d40-a8b2-74ee-b639-8d0671d97033/logs",
            StatusCode::NOT_FOUND,
        ),
        ("/api/repos/actions", StatusCode::NOT_FOUND),
        ("/team/repo.name/milestones/1", StatusCode::OK),
        ("/team/repo.name/milestones/new", StatusCode::OK),
        ("/team/repo.name/pull/2/files", StatusCode::OK),
        ("/team/repo.name/compare/main...feature%2Fx", StatusCode::OK),
        ("/team/repo.name/releases/tag/v1.0.0", StatusCode::OK),
        ("/team/repo.name/settings/access", StatusCode::OK),
        ("/team/repo.name/code-search", StatusCode::OK),
        ("/team/repo.name/datasets", StatusCode::OK),
        ("/team/repo.name/datasets/feature%2Fx", StatusCode::OK),
        ("/team/repo.name/tables", StatusCode::OK),
        (
            "/team/repo.name/tables/main?namespace=analytics&table=orders",
            StatusCode::OK,
        ),
        ("/team/repo.name/tables/refs%2Ftags%2Fv1", StatusCode::OK),
        ("/team/repo.name/tables/main/unknown", StatusCode::NOT_FOUND),
        (
            "/team/repo.name/datasets/main/unknown",
            StatusCode::NOT_FOUND,
        ),
        ("/team/repo.name/projects", StatusCode::OK),
        (
            "/team/repo.name/projects/01900000-0000-7000-8000-000000000001",
            StatusCode::OK,
        ),
        ("/team/repo.name/projects/unknown", StatusCode::NOT_FOUND),
        (
            "/team/repo.name/projects/00000000-0000-0000-0000-000000000000",
            StatusCode::NOT_FOUND,
        ),
        (
            "/team/repo.name/projects/01900000-0000-7000-8000-000000000001/unknown",
            StatusCode::NOT_FOUND,
        ),
        ("/team/repo.name/settings/properties", StatusCode::OK),
        ("/team/repo.name/rulesets", StatusCode::OK),
        ("/team/repo.name/properties", StatusCode::NOT_FOUND),
        ("/team/repo.name/properties/unknown", StatusCode::NOT_FOUND),
        ("/crabbuild", StatusCode::OK),
        ("/bad--handle", StatusCode::NOT_FOUND),
        ("/team/repo.name/forks", StatusCode::OK),
        ("/team/repo.name/forks/unknown", StatusCode::NOT_FOUND),
        ("/team/repo.name/fork-compare", StatusCode::OK),
        ("/team/repo.name/fork-compare/feature%2Fx", StatusCode::OK),
        (
            "/team/repo.name/fork-compare/feature%2Fx/unknown",
            StatusCode::NOT_FOUND,
        ),
        (
            "/team/repo.name/settings/security?branch=main",
            StatusCode::OK,
        ),
        ("/team/repo.name/settings/activity", StatusCode::OK),
        ("/team/repo.name/activity", StatusCode::NOT_FOUND),
        ("/team/repo.name/activity/unknown", StatusCode::NOT_FOUND),
        ("/team/repo.name/security", StatusCode::NOT_FOUND),
        ("/team/repo.name/security/unknown", StatusCode::NOT_FOUND),
        ("/team/repo.name/results", StatusCode::OK),
        (
            "/team/repo.name/results?report=ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            StatusCode::OK,
        ),
        ("/-/profile", StatusCode::OK),
        ("/-/code-search", StatusCode::OK),
        ("/-/datasets", StatusCode::OK),
        (
            "/-/code-search?organization=01900000-0000-7000-8000-000000000001&q=match",
            StatusCode::OK,
        ),
        ("/-/code-search/unknown", StatusCode::NOT_FOUND),
        ("/-/work?kind=issue&state=closed", StatusCode::OK),
        ("/-/work/unknown", StatusCode::NOT_FOUND),
        (
            "/-/discussion-search?q=release&scope=team%2Frepo",
            StatusCode::OK,
        ),
        ("/-/discussion-search/unknown", StatusCode::NOT_FOUND),
        ("/-/settings", StatusCode::OK),
        ("/-/settings/profile", StatusCode::OK),
        ("/-/settings/account", StatusCode::OK),
        ("/-/settings/appearance", StatusCode::OK),
        ("/-/settings/notifications", StatusCode::OK),
        ("/-/settings/git-access", StatusCode::OK),
        ("/-/settings/organizations", StatusCode::OK),
        ("/-/settings/repositories", StatusCode::OK),
        ("/-/settings/saved-replies", StatusCode::OK),
        ("/-/settings/review-availability", StatusCode::OK),
        ("/-/settings/unknown", StatusCode::NOT_FOUND),
        (
            "/-/settings/review-availability/unknown",
            StatusCode::NOT_FOUND,
        ),
        ("/-/notifications", StatusCode::OK),
        ("/-/notifications/watched", StatusCode::OK),
        ("/-/notifications/subscriptions", StatusCode::OK),
        (
            "/-/users/01900000-0000-7000-8000-000000000001",
            StatusCode::OK,
        ),
        ("/-/repositories", StatusCode::OK),
        ("/-/repositories?q=crab", StatusCode::OK),
        ("/-/repositories/personal", StatusCode::OK),
        ("/-/repositories/new", StatusCode::OK),
        (
            "/-/repositories/new?organization=01900000-0000-7000-8000-000000000001",
            StatusCode::OK,
        ),
        ("/-/repositories/new/unknown", StatusCode::NOT_FOUND),
        ("/-/repositories/import", StatusCode::OK),
        (
            "/-/repositories/import?organization=01900000-0000-7000-8000-000000000001",
            StatusCode::OK,
        ),
        ("/-/repositories/import/unknown", StatusCode::NOT_FOUND),
        ("/-/repositories/unknown", StatusCode::NOT_FOUND),
        ("/-/public?q=open-library", StatusCode::OK),
        ("/-/public/unknown", StatusCode::NOT_FOUND),
        ("/-/organizations", StatusCode::OK),
        ("/-/new", StatusCode::OK),
        (
            "/-/new?organization=01900000-0000-7000-8000-000000000001",
            StatusCode::OK,
        ),
        ("/-/new/unknown", StatusCode::NOT_FOUND),
        ("/-/import", StatusCode::OK),
        (
            "/-/import?organization=01900000-0000-7000-8000-000000000001",
            StatusCode::OK,
        ),
        ("/-/import/unknown", StatusCode::NOT_FOUND),
        ("/-/organizations/new", StatusCode::OK),
        ("/-/organizations/new/unknown", StatusCode::NOT_FOUND),
        (
            "/-/users/01900000-0000-7000-8000-000000000001/repositories",
            StatusCode::OK,
        ),
        (
            "/-/organizations/crab-engineering--01900000-0000-7000-8000-000000000001/invitation",
            StatusCode::OK,
        ),
        (
            "/-/organizations/crab-engineering--00000000-0000-0000-0000-000000000000",
            StatusCode::NOT_FOUND,
        ),
        (
            "/-/organizations/01900000-0000-7000-8000-000000000001",
            StatusCode::OK,
        ),
        (
            "/-/organizations/01900000-0000-7000-8000-000000000001/invitation",
            StatusCode::OK,
        ),
        (
            "/-/organizations/01900000-0000-7000-8000-000000000001/projects",
            StatusCode::OK,
        ),
        (
            "/-/organizations/01900000-0000-7000-8000-000000000001/projects/01900000-0000-7000-8000-000000000002",
            StatusCode::OK,
        ),
        (
            "/-/organizations/not-a-uuid/projects",
            StatusCode::NOT_FOUND,
        ),
        (
            "/-/organizations/01900000-0000-7000-8000-000000000001/projects/not-a-uuid",
            StatusCode::NOT_FOUND,
        ),
        (
            "/-/organizations/01900000-0000-7000-8000-000000000001/projects/00000000-0000-0000-0000-000000000000",
            StatusCode::NOT_FOUND,
        ),
        ("/-/organizations/not-a-uuid", StatusCode::NOT_FOUND),
        (
            "/-/organizations/00000000-0000-0000-0000-000000000000",
            StatusCode::NOT_FOUND,
        ),
        (
            "/-/organizations/01900000-0000-7000-8000-000000000001/unknown",
            StatusCode::NOT_FOUND,
        ),
        ("/-/unknown", StatusCode::NOT_FOUND),
        ("/team/repo.name/unknown.js", StatusCode::NOT_FOUND),
        ("/assets/missing.js", StatusCode::NOT_FOUND),
        ("/assets/repo/blob/main/missing.js", StatusCode::NOT_FOUND),
        ("/api/missing", StatusCode::NOT_FOUND),
        ("/api/repos/team/blob/main/missing", StatusCode::NOT_FOUND),
        ("/auth/repo/issues/1", StatusCode::NOT_FOUND),
        ("/git/repo/tree/main", StatusCode::NOT_FOUND),
        ("/healthz", StatusCode::NOT_FOUND),
        ("/readyz", StatusCode::NOT_FOUND),
        ("/integrityz", StatusCode::NOT_FOUND),
        ("/livez", StatusCode::NOT_FOUND),
        ("/unknown--handle", StatusCode::NOT_FOUND),
        ("/-unknown", StatusCode::NOT_FOUND),
        ("/unknown", StatusCode::OK),
    ] {
        let response = serve(Request::builder().uri(path).body(Body::empty()).unwrap()).await;
        assert_eq!(response.status(), expected, "{path}");
    }
}

#[tokio::test]
async fn head_returns_representation_headers_without_a_body() {
    let response = serve(
        Request::builder()
            .method(Method::HEAD)
            .uri("/")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert!(
        response.headers()["content-length"]
            .to_str()
            .unwrap()
            .parse::<usize>()
            .unwrap()
            > 0
    );
    assert!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .is_empty()
    );
}

#[tokio::test]
async fn executable_assets_receive_browser_media_types() {
    for (extension, content_type) in [
        (".mjs", "text/javascript; charset=utf-8"),
        (".wasm", "application/wasm"),
    ] {
        let path = ASSETS
            .iter()
            .map(|(name, _)| *name)
            .find(|name| name.ends_with(extension))
            .expect("the repository bundle includes this executable asset");
        let response = serve(
            Request::builder()
                .uri(format!("/{path}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.headers()["content-type"], content_type);
    }
}
