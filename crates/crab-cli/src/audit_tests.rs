use super::*;
use std::sync::Arc;

use object_store::memory::InMemory;
use object_store::{ObjectStore, ObjectStoreExt};

#[test]
fn event_digest_detects_tampering() {
    let mut event = AuditEvent::new(NewAuditEvent {
        operation: "release.publish".to_owned(),
        outcome: AuditOutcome::Success,
        actor: Some("alice".to_owned()),
        repository: Some("crab://bucket/repo".to_owned()),
        details: serde_json::json!({"release": "v1"}),
    });

    assert!(event.digest_valid());
    event.operation = "gc.delete".to_owned();
    assert!(!event.digest_valid());
}

#[test]
fn append_read_verify_and_filter_events() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("audit/events.jsonl");
    let first = AuditEvent::new(NewAuditEvent {
        operation: "release.publish".to_owned(),
        outcome: AuditOutcome::Success,
        actor: None,
        repository: None,
        details: serde_json::json!({"release": "v1"}),
    });
    let second = AuditEvent::new(NewAuditEvent {
        operation: "recover.apply".to_owned(),
        outcome: AuditOutcome::Failure,
        actor: None,
        repository: None,
        details: serde_json::json!({"items": 1}),
    });

    append_event(&path, &first).expect("append first");
    append_event(&path, &second).expect("append second");

    let events = read_events(&path).expect("read events");
    assert_eq!(events.len(), 2);

    let verify = verify_log(&path).expect("verify");
    assert_eq!(verify.checked, 2);
    assert_eq!(verify.invalid, 0);

    let filtered = filter_events(events, Some("recover.apply"));
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].operation, "recover.apply");
}

#[test]
fn verify_reports_invalid_digest() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    let mut event = AuditEvent::new(NewAuditEvent {
        operation: "release.publish".to_owned(),
        outcome: AuditOutcome::Success,
        actor: None,
        repository: None,
        details: serde_json::json!({}),
    });
    event.digest = "bad".to_owned();
    append_event(&path, &event).expect("append");

    let verify = verify_log(&path).expect("verify");
    assert_eq!(verify.checked, 1);
    assert_eq!(verify.valid, 0);
    assert_eq!(verify.invalid, 1);
    assert_eq!(verify.issues[0].reason, "digest mismatch");
}

#[test]
fn verify_reports_duplicate_event_ids() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    let event = AuditEvent::new(NewAuditEvent {
        operation: "release.publish".to_owned(),
        outcome: AuditOutcome::Success,
        actor: None,
        repository: None,
        details: serde_json::json!({}),
    });

    append_event(&path, &event).expect("append first");
    append_event(&path, &event).expect("append duplicate");

    let verify = verify_log(&path).expect("verify");
    assert_eq!(verify.checked, 2);
    assert_eq!(verify.valid, 1);
    assert_eq!(verify.invalid, 1);
    assert!(verify.issues[0].reason.contains("duplicate event id"));
}

#[test]
fn verify_reports_timestamp_regression() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    let mut first = AuditEvent::new(NewAuditEvent {
        operation: "release.publish".to_owned(),
        outcome: AuditOutcome::Success,
        actor: None,
        repository: None,
        details: serde_json::json!({}),
    });
    first.timestamp_unix = 10;
    first.digest = first.compute_digest();
    let mut second = AuditEvent::new(NewAuditEvent {
        operation: "recover.apply".to_owned(),
        outcome: AuditOutcome::Success,
        actor: None,
        repository: None,
        details: serde_json::json!({}),
    });
    second.timestamp_unix = 5;
    second.digest = second.compute_digest();

    append_event(&path, &first).expect("append first");
    append_event(&path, &second).expect("append second");

    let verify = verify_log(&path).expect("verify");
    assert_eq!(verify.checked, 2);
    assert_eq!(verify.valid, 1);
    assert_eq!(verify.invalid, 1);
    assert_eq!(verify.issues[0].reason, "timestamp regressed from 10 to 5");
}

#[test]
fn new_event_redacts_sensitive_detail_keys_before_digest() {
    let event = AuditEvent::new(NewAuditEvent {
        operation: "auth.grant".to_owned(),
        outcome: AuditOutcome::Success,
        actor: None,
        repository: None,
        details: serde_json::json!({
            "provider": "aws-oidc",
            "grant_type": "refresh_token",
            "access_token": "live-token",
            "nested": {
                "password": "secret",
                "safe": "visible"
            }
        }),
    });

    assert_eq!(event.operation, "auth.grant");
    assert_eq!(event.details["provider"], "aws-oidc");
    assert_eq!(event.details["grant_type"], "refresh_token");
    assert_eq!(event.details["access_token"], "[REDACTED]");
    assert_eq!(event.details["nested"]["password"], "[REDACTED]");
    assert_eq!(event.details["nested"]["safe"], "visible");
    assert!(event.digest_valid());
}

#[test]
fn remote_event_object_path_uses_repo_audit_namespace() {
    let mut event = AuditEvent::new(NewAuditEvent {
        operation: "release.publish".to_owned(),
        outcome: AuditOutcome::Success,
        actor: None,
        repository: None,
        details: serde_json::json!({}),
    });
    event.timestamp_unix = 42;
    event.event_id = "event/with space".to_owned();

    let path = remote_event_object_path("/repos/demo/", &event);
    assert_eq!(
        path.as_ref(),
        "repos/demo/.crab/audit/events/42-event_with_space.json"
    );
}

#[tokio::test]
async fn publish_remote_event_uses_create_if_absent() {
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(Arc::clone(&inner));
    let event = AuditEvent::new(NewAuditEvent {
        operation: "release.publish".to_owned(),
        outcome: AuditOutcome::Success,
        actor: Some("alice".to_owned()),
        repository: Some("crab://bucket/repo".to_owned()),
        details: serde_json::json!({"release": "v1"}),
    });

    let payload = publish_remote_event(&store, "repo", &event)
        .await
        .expect("remote audit publish");
    assert_eq!(payload.event_id, event.event_id);
    assert_eq!(payload.digest, event.digest);

    let path = ObjectPath::from(payload.path.clone());
    let bytes = inner
        .get(&path)
        .await
        .expect("remote audit object")
        .bytes()
        .await
        .expect("remote audit bytes");
    let stored: AuditEvent = serde_json::from_slice(bytes.as_ref()).expect("audit JSON");
    assert_eq!(stored.event_id, event.event_id);
    assert!(stored.digest_valid());

    let err = publish_remote_event(&store, "repo", &event)
        .await
        .expect_err("second publish must conflict");
    assert!(
        matches!(err, CrabError::CasConflict { .. }),
        "expected CasConflict, got {err:?}"
    );
}
