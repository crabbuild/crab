use serde::Serialize;

use super::*;

#[derive(Serialize)]
struct Status<'a> {
    status: &'a str,
}

#[test]
fn success_renders_json_stdout_and_zero_exit() {
    let rendered = render_json_result(HelperOutputPolicy::Receive, Ok(Status { status: "ok" }));

    assert_eq!(rendered.stdout.as_deref(), Some(r#"{"status":"ok"}"#));
    assert_eq!(rendered.stderr, None);
    assert_eq!(rendered.exit_code, 0);
}

#[test]
fn receive_conflict_uses_conflict_prefix_and_exit_two() {
    let rendered = render_json_result::<Status<'_>>(
        HelperOutputPolicy::Receive,
        Err(AuthServerError::CasConflict {
            path: "manifest.json".to_owned(),
            expected_etag: Some("etag".to_owned()),
        }),
    );

    assert_eq!(
        rendered.stderr.as_deref(),
        Some("conflict: CAS conflict at manifest.json")
    );
    assert_eq!(rendered.exit_code, 2);
}

#[test]
fn receive_configuration_uses_invalid_prefix_and_exit_one() {
    let rendered = render_json_result::<Status<'_>>(
        HelperOutputPolicy::Receive,
        Err(AuthServerError::Configuration {
            key: "repo_url".to_owned(),
            origin: "missing bucket".to_owned(),
        }),
    );

    assert_eq!(
        rendered.stderr.as_deref(),
        Some("invalid: configuration error in missing bucket: repo_url")
    );
    assert_eq!(rendered.exit_code, 1);
}

#[test]
fn view_errors_keep_plain_error_prefix() {
    let rendered = render_json_result::<Status<'_>>(
        HelperOutputPolicy::View,
        Err(AuthServerError::Configuration {
            key: "repo_url".to_owned(),
            origin: "missing bucket".to_owned(),
        }),
    );

    assert_eq!(
        rendered.stderr.as_deref(),
        Some("error: configuration error in missing bucket: repo_url")
    );
    assert_eq!(rendered.exit_code, 1);
}

#[test]
fn view_retention_distinguishes_conflicts_and_redacts_backend_details() {
    let expired = crab_coordination::CoordinationError::ReadRetentionLost {
        path: "private claim path".into(),
    };
    for (error, code, kind) in [
        (
            AuthServerError::from(crab_read::ReadError::from(expired)),
            2,
            "conflict",
        ),
        (
            AuthServerError::Internal("private backend diagnostic".into()),
            1,
            "error",
        ),
    ] {
        let reply = render_json_result::<Status<'_>>(HelperOutputPolicy::ViewRetention, Err(error));
        assert_eq!(reply.exit_code, code);
        assert!(reply.stdout.is_none());
        assert_eq!(
            reply.stderr,
            Some(format!("{kind}: view retention request failed"))
        );
    }
}
