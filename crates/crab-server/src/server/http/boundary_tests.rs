use std::time::Duration;

use super::*;

#[test]
fn public_transport_admits_code_and_fetch_without_write_or_private_controls() {
    use axum::http::Method;
    for (method, path, expected) in [
        (Method::GET, "/api/repos", true),
        (Method::HEAD, "/api/repos/org/library/file", true),
        (Method::GET, "/api/repos/org/library/code-search", true),
        (Method::GET, "/api/repos/org/library/properties", true),
        (Method::GET, "/api/repos/org/library/star", true),
        (Method::PUT, "/api/repos/org/library/star", false),
        (Method::PUT, "/api/repos/org/library/properties", false),
        (Method::GET, "/api/repos/org/library/issues", true),
        (
            Method::GET,
            "/api/repos/org/library/pulls/1/conversation",
            true,
        ),
        (
            Method::GET,
            "/api/repos/org/library/milestones/1/items",
            true,
        ),
        (
            Method::GET,
            "/api/repos/org/library/pulls/1/pending-review",
            false,
        ),
        (
            Method::POST,
            "/api/repos/org/library/issues/1/comments",
            false,
        ),
        (
            Method::GET,
            "/api/repos/org/library/settings/integrations",
            false,
        ),
        (Method::GET, "/api/repos/org/library/members", false),
        (Method::POST, "/api/repos/org/library/file", false),
        (
            Method::GET,
            "/git/org/library.git/info/refs?service=git-upload-pack",
            true,
        ),
        (
            Method::GET,
            "/git/org/library.git/info/refs?service=git-receive-pack",
            false,
        ),
        (Method::POST, "/git/org/library.git/git-upload-pack", true),
        (Method::POST, "/git/org/library.git/git-receive-pack", false),
        (
            Method::POST,
            "/git/org/library.git/info/lfs/objects/batch",
            false,
        ),
    ] {
        assert_eq!(
            public_read_route(&method, &path.parse().unwrap()),
            expected,
            "{method} {path}"
        );
    }
}

#[test]
fn repository_tokens_are_only_considered_on_exact_integration_routes() {
    assert!(integration_api_path(
        "/api/repos/team/repo/statuses/0123456789012345678901234567890123456789"
    ));
    assert!(integration_api_path(
        "/api/repos/team/repo/commits/0123456789012345678901234567890123456789/status"
    ));
    assert!(integration_api_path("/api/repos/team/repo/check-runs"));
    assert!(integration_api_path(
        "/api/repos/team/repo/check-runs/sarif"
    ));
    assert!(integration_api_path(
        "/api/repos/team/repo/commits/0123456789012345678901234567890123456789/check-runs"
    ));
    assert!(integration_api_path(
        "/api/repos/team/repo/commits/0123456789012345678901234567890123456789/check-runs/1"
    ));
    for path in [
        "/api/repos/team/repo/pulls/1",
        "/api/repos/team/repo/check-runs/1",
        "/api/repos/team/repo/check-runs/sarif/extra",
        "/api/repos/team/repo/statuses/oid/extra",
        "/api/repos/team/repo/commits/oid/statuses",
        "/api/repos/team/repo/commits/oid/check-runs/1/extra",
        "/api/repos/team/repo/commits/oid/check-runs/",
        "/api/repos//repo/commits/oid/statuses",
        "/api/repos/team/repo/commits//statuses",
    ] {
        assert!(!integration_api_path(path), "{path}");
    }
}

#[tokio::test]
async fn a_refusal_does_not_wait_for_what_runs_beside_its_check() {
    let check = async {
        tokio::task::yield_now().await;
        Err::<(), _>("refused")
    };
    let refused = beside(check, Result::is_err, std::future::pending());
    let refused = tokio::time::timeout(Duration::from_secs(10), refused).await;
    assert_eq!(refused, Ok(Err("refused")));
}
