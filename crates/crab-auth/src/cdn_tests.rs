use super::*;
use crate::credential_response::parse_credential_response;
use serde_json::json;

fn viewer_response() -> serde_json::Value {
    json!({
        "provider": "aws",
        "credentials": {},
        "expires_at": "2026-12-01T00:00:00Z",
        "permissions": ["read"],
        "cdn": {
            "provider": "cloudfront",
            "origin": "s3://bucket",
            "base_url": "https://downloads.example.com",
            "repo_prefix": "org/repo",
            "global_prefix": null,
            "expires_at": 110,
            "grants": [{
                "prefix": "org/repo/v2/pack-layers/",
                "credential": "CloudFront-Policy=opaque123; CloudFront-Signature=456; CloudFront-Key-Pair-Id=AB1; CloudFront-Hash-Algorithm=SHA256"
            }]
        }
    })
}

#[test]
fn credential_response_validates_binding_scope_and_expiry() {
    let response = parse_credential_response(&viewer_response().to_string()).unwrap();
    let grant = response.cdn.unwrap();
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
    let parent_expiry = now + Duration::from_secs(30);
    grant
        .validate_binding(
            "s3://bucket",
            "https://downloads.example.com",
            "org/repo",
            None,
            parent_expiry,
            now,
        )
        .unwrap();
    assert!(
        grant
            .viewer_for_object("org/repo/v2/pack-layers/ab/hash", now)
            .is_some()
    );
    assert!(
        grant
            .viewer_for_object("org/repo/v2/pack-layers-neighbor/ab/hash", now)
            .is_none()
    );
    assert!(
        grant
            .viewer_for_object(".crab/xorbs/ab/hash", now)
            .is_none()
    );
    assert!(
        grant
            .viewer_for_object("org/repo/v2/pack-layers/ab/hash", parent_expiry)
            .is_none()
    );
    assert!(
        grant
            .validate_binding(
                "s3://different-bucket",
                "https://downloads.example.com",
                "org/repo",
                None,
                parent_expiry,
                now,
            )
            .is_err()
    );
    assert!(
        grant
            .validate_binding(
                "s3://bucket",
                "https://other.example.com",
                "org/repo",
                None,
                parent_expiry,
                now,
            )
            .is_err()
    );
    assert!(
        grant
            .validate_binding(
                "s3://bucket",
                "https://downloads.example.com",
                "org/repo",
                None,
                now,
                now,
            )
            .is_err()
    );
    assert!(!format!("{grant:?}").contains("opaque123"));
}

#[test]
fn credential_response_rejects_grants_that_widen_view() {
    let mut response = viewer_response();
    let repo = "org/repo/acl-views/v2/view";
    response["storage_scope"] = json!({
        "repo_prefix": repo,
        "source_repo": "org/repo",
        "global_prefix": format!("{repo}/.crab"),
        "scope_hash": "ab".repeat(32),
    });
    assert!(parse_credential_response(&response.to_string()).is_err());

    response["cdn"]["repo_prefix"] = json!(repo);
    response["cdn"]["global_prefix"] = json!(format!("{repo}/.crab"));
    response["cdn"]["grants"][0]["prefix"] = json!(format!("{repo}/.crab/xorbs/"));
    assert!(parse_credential_response(&response.to_string()).is_ok());

    response["cdn"]["grants"][0]["prefix"] = json!(".crab/xorbs/");
    assert!(parse_credential_response(&response.to_string()).is_err());
}
