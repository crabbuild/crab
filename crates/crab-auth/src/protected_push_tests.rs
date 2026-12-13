use super::*;

#[test]
fn push_ref_update_round_trips() {
    let update = PushRefUpdate {
        ref_name: "refs/heads/main".to_owned(),
        old_oid: Some("0000000000000000000000000000000000000000".to_owned()),
        new_oid: "1111111111111111111111111111111111111111".to_owned(),
    };

    let json = serde_json::to_string(&update).unwrap();
    let decoded: PushRefUpdate = serde_json::from_str(&json).unwrap();

    assert_eq!(decoded, update);
}

#[test]
fn push_ref_update_rejects_unknown_fields() {
    let json = r#"{
            "ref_name": "refs/heads/main",
            "old_oid": null,
            "new_oid": "1111111111111111111111111111111111111111",
            "extra": true
        }"#;

    let err = serde_json::from_str::<PushRefUpdate>(json).unwrap_err();

    assert!(err.to_string().contains("unknown field"));
}

#[test]
fn push_prepare_response_rejects_unknown_fields() {
    let err = serde_json::from_str::<PushPrepareResponse>(
        r#"{
                "provider": "aws",
                "credentials": {
                    "access_key_id": "AKIA",
                    "secret_access_key": "secret",
                    "session_token": "token"
                },
                "expires_at": "2026-04-24T18:00:00Z",
                "permissions": ["immutable-write"],
                "push_id": "0123456789abcdef0123456789abcdef",
                "upload_prefix": "team/repo/staging/0123456789abcdef0123456789abcdef",
                "extra": true
            }"#,
    )
    .unwrap_err();

    assert!(err.to_string().contains("unknown field"));
}

#[test]
fn validate_push_prepare_response_accepts_exact_staging_prefix() {
    let response = valid_prepare_response();

    validate_push_prepare_response("/team/repo/", &response).unwrap();
}

#[test]
fn validate_push_prepare_response_rejects_invalid_push_id() {
    let mut response = valid_prepare_response();
    response.push_id = "0123456789ABCDEF0123456789abcdef".to_owned();
    response.upload_prefix = "team/repo/staging/0123456789ABCDEF0123456789abcdef".to_owned();

    let err = validate_push_prepare_response("team/repo", &response).unwrap_err();

    assert!(matches!(
        err,
        AuthError::InvalidProtectedPushPrepareResponse(_)
    ));
    assert!(err.to_string().contains("invalid push_id"));
}

#[test]
fn validate_push_prepare_response_rejects_empty_repo_prefix() {
    let mut response = valid_prepare_response();
    response.upload_prefix = "staging/0123456789abcdef0123456789abcdef".to_owned();

    let err = validate_push_prepare_response("", &response).unwrap_err();

    assert!(matches!(
        err,
        AuthError::InvalidProtectedPushPrepareResponse(_)
    ));
    assert!(err.to_string().contains("non-empty repo prefix"));
}

#[test]
fn validate_push_prepare_response_rejects_mismatched_upload_prefix() {
    let mut response = valid_prepare_response();
    response.upload_prefix = "team/other/staging/0123456789abcdef0123456789abcdef".to_owned();

    let err = validate_push_prepare_response("team/repo", &response).unwrap_err();

    assert!(matches!(
        err,
        AuthError::InvalidProtectedPushPrepareResponse(_)
    ));
    assert!(err.to_string().contains("protected staging prefix"));
}

#[test]
fn validate_push_prepare_response_rejects_read_with_immutable_write() {
    let mut response = valid_prepare_response();
    response.permissions = vec!["read".to_owned(), "immutable-write".to_owned()];

    let err = validate_push_prepare_response("team/repo", &response).unwrap_err();

    assert!(err.to_string().contains("read permission"));
}

#[test]
fn validate_push_prepare_response_accepts_staging_only_immutable_write() {
    let mut response = valid_prepare_response();
    response.permissions = vec!["immutable-write".to_owned()];

    validate_push_prepare_response("team/repo", &response).unwrap();
}

#[test]
fn validate_push_prepare_response_rejects_canonical_write() {
    let mut response = valid_prepare_response();
    response.permissions = vec!["write".to_owned(), "immutable-write".to_owned()];

    let err = validate_push_prepare_response("team/repo", &response).unwrap_err();

    assert!(matches!(
        err,
        AuthError::InvalidProtectedPushPrepareResponse(_)
    ));
    assert!(err.to_string().contains("canonical write"));
}

#[test]
fn validate_push_prepare_response_requires_immutable_write() {
    let mut response = valid_prepare_response();
    response.permissions = Vec::new();

    let err = validate_push_prepare_response("team/repo", &response).unwrap_err();

    assert!(matches!(
        err,
        AuthError::InvalidProtectedPushPrepareResponse(_)
    ));
    assert!(err.to_string().contains("immutable-write"));
}

#[test]
fn validate_push_prepare_response_rejects_unknown_permission() {
    let mut response = valid_prepare_response();
    response.permissions = vec!["immutable-write".to_owned(), "admin".to_owned()];

    let err = validate_push_prepare_response("team/repo", &response).unwrap_err();

    assert!(matches!(
        err,
        AuthError::InvalidProtectedPushPrepareResponse(_)
    ));
    assert!(err.to_string().contains("unsupported permission"));
}

#[test]
fn push_prepare_response_cloud_credentials_uses_provider_payload() {
    let response = valid_prepare_response();
    let expires_at = SystemTime::UNIX_EPOCH;

    let credentials = response.cloud_credentials(expires_at).unwrap();

    match credentials {
        CloudCredentials::Aws {
            access_key_id,
            secret_access_key,
            session_token,
            expires_at: actual_expires_at,
            region,
        } => {
            assert_eq!(access_key_id, "AKIA");
            assert_eq!(secret_access_key, "secret");
            assert_eq!(session_token.as_deref(), Some("token"));
            assert_eq!(actual_expires_at, expires_at);
            assert_eq!(region, "us-east-1");
        }
        other => panic!("expected AWS credentials, got {other:?}"),
    }
}

#[test]
fn push_finalize_response_rejects_unknown_fields() {
    let err = serde_json::from_str::<PushFinalizeResponse>(
        r#"{
                "status": "updated",
                "ref_updates": [{
                    "ref_name": "refs/heads/main",
                    "old_oid": null,
                    "new_oid": "1111111111111111111111111111111111111111"
                }],
                "extra": true
            }"#,
    )
    .unwrap_err();

    assert!(err.to_string().contains("unknown field"));
}

#[test]
fn validate_push_finalize_response_accepts_updated_branch_ref() {
    let response = valid_finalize_response();

    validate_push_finalize_response(&response).unwrap();
}

#[test]
fn validate_push_finalize_response_accepts_active_active_metadata() {
    let mut response = valid_finalize_response();
    response.operation_id = Some("op-123".to_owned());
    response.coordinator_epoch = Some(7);
    response.writer_region = Some("us-west-2".to_owned());
    response.manifest_generation = Some(42);
    response.commit_state = Some(PushTransactionState::Materialized);

    validate_push_finalize_response(&response).unwrap();
}

#[test]
fn push_finalize_response_updated_has_no_active_active_metadata() {
    let response = PushFinalizeResponse::updated(vec![valid_ref_update()]);

    assert_eq!(response.status, "updated");
    assert_eq!(response.operation_id, None);
    assert_eq!(response.coordinator_epoch, None);
    assert_eq!(response.writer_region, None);
    assert_eq!(response.manifest_generation, None);
    assert_eq!(response.commit_state, None);
    validate_push_finalize_response(&response).unwrap();
}

#[test]
fn push_finalize_response_updated_with_commit_outcome_sets_metadata() {
    let outcome = CommitOutcome {
        operation_id: "op-123".to_owned(),
        coordinator_epoch: 7,
        writer: "writer-a".to_owned(),
        region: "us-west-2".to_owned(),
        commit_sequence: 42,
        state: PushTransactionState::Materialized,
    };

    let response =
        PushFinalizeResponse::updated_with_commit_outcome(vec![valid_ref_update()], Some(&outcome));

    assert_eq!(response.operation_id.as_deref(), Some("op-123"));
    assert_eq!(response.coordinator_epoch, Some(7));
    assert_eq!(response.writer_region.as_deref(), Some("us-west-2"));
    assert_eq!(response.manifest_generation, Some(0));
    assert_eq!(
        response.commit_state,
        Some(PushTransactionState::Materialized)
    );
    validate_push_finalize_response(&response).unwrap();
}

#[test]
fn validate_push_finalize_response_rejects_partial_active_active_metadata() {
    let mut response = valid_finalize_response();
    response.operation_id = Some("op-123".to_owned());

    let err = validate_push_finalize_response(&response).unwrap_err();

    assert!(err.to_string().contains("partial active-active"));
}

#[test]
fn finalize_success_requires_committed_coordinator_state() {
    for state in [
        PushTransactionState::Pending,
        PushTransactionState::ObjectsUploaded,
        PushTransactionState::Committed,
        PushTransactionState::Materialized,
        PushTransactionState::Aborted,
    ] {
        let outcome = CommitOutcome {
            operation_id: "operation".to_owned(),
            coordinator_epoch: 1,
            writer: "writer".to_owned(),
            region: "region".to_owned(),
            commit_sequence: 1,
            state,
        };
        let response = PushFinalizeResponse::updated_with_commit_outcome(
            vec![valid_ref_update()],
            Some(&outcome),
        );
        assert_eq!(
            validate_push_finalize_response(&response).is_ok(),
            matches!(
                state,
                PushTransactionState::Committed | PushTransactionState::Materialized
            ),
            "state={state:?}",
        );
    }
}

#[test]
fn validate_push_finalize_response_rejects_unexpected_status() {
    let response = PushFinalizeResponse {
        status: "accepted".to_owned(),
        ..valid_finalize_response()
    };

    let err = validate_push_finalize_response(&response).unwrap_err();

    assert!(err.to_string().contains("unexpected status"));
}

#[test]
fn validate_push_finalize_response_rejects_empty_ref_updates() {
    let mut response = valid_finalize_response();
    response.ref_updates = Vec::new();

    let err = validate_push_finalize_response(&response).unwrap_err();

    assert!(err.to_string().contains("no ref updates"));
}

#[test]
fn validate_push_finalize_response_rejects_duplicate_ref_updates() {
    let mut response = valid_finalize_response();
    response.ref_updates.push(PushRefUpdate {
        ref_name: "refs/heads/main".to_owned(),
        old_oid: Some(oid('2')),
        new_oid: oid('3'),
    });

    let err = validate_push_finalize_response(&response).unwrap_err();

    assert!(err.to_string().contains("duplicate"));
}

#[test]
fn validate_push_ref_update_accepts_branch_update() {
    let update = PushRefUpdate {
        ref_name: "refs/heads/feature".to_owned(),
        old_oid: Some(oid('1')),
        new_oid: oid('2'),
    };

    validate_push_ref_update(&update).unwrap();
}

#[test]
fn validate_push_ref_update_rejects_invalid_refs() {
    for ref_name in [
        "heads/feature",
        "refs/tags/v1.0",
        "refs/heads/",
        "refs/heads/.hidden",
        "refs/heads/main.lock",
        "refs/heads/main/",
        "refs/heads/main@{1}",
        "refs/heads/main~1",
        "refs/heads/main:other",
        "refs//heads/main",
    ] {
        let update = PushRefUpdate {
            ref_name: ref_name.to_owned(),
            old_oid: Some(oid('1')),
            new_oid: oid('2'),
        };

        assert!(
            validate_push_ref_update(&update).is_err(),
            "expected {ref_name} to be rejected"
        );
    }
}

#[test]
fn validate_push_ref_update_rejects_invalid_oid() {
    let update = PushRefUpdate {
        ref_name: "refs/heads/main".to_owned(),
        old_oid: Some(oid('1')),
        new_oid: "not-a-sha".to_owned(),
    };

    let err = validate_push_ref_update(&update).unwrap_err();

    assert!(err.to_string().contains("invalid new_oid"));
}

#[test]
fn validate_push_ref_update_rejects_deletion() {
    let update = PushRefUpdate {
        ref_name: "refs/heads/main".to_owned(),
        old_oid: Some(oid('1')),
        new_oid: ZERO_OID.to_owned(),
    };

    let err = validate_push_ref_update(&update).unwrap_err();

    assert!(err.to_string().contains("ref deletion"));
}

#[test]
fn validate_push_ref_update_rejects_case_insensitive_noop() {
    let update = PushRefUpdate {
        ref_name: "refs/heads/main".to_owned(),
        old_oid: Some(oid('a').to_ascii_uppercase()),
        new_oid: oid('a'),
    };

    let err = validate_push_ref_update(&update).unwrap_err();

    assert!(err.to_string().contains("no-op ref updates"));
}

#[test]
fn validate_push_ref_updates_rejects_duplicates() {
    let updates = vec![
        PushRefUpdate {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: Some(oid('1')),
            new_oid: oid('2'),
        },
        PushRefUpdate {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: Some(oid('2')),
            new_oid: oid('3'),
        },
    ];

    let err = validate_push_ref_updates(&updates).unwrap_err();

    assert!(err.to_string().contains("duplicate"));
}

#[test]
fn normalize_optional_oid_treats_empty_and_zero_as_none() {
    assert_eq!(normalize_optional_oid(None), None);
    assert_eq!(normalize_optional_oid(Some("")), None);
    assert_eq!(normalize_optional_oid(Some(ZERO_OID)), None);
    assert_eq!(normalize_optional_oid(Some(&oid('A'))), Some(oid('a')));
}

fn oid(ch: char) -> String {
    ch.to_string().repeat(40)
}

fn valid_finalize_response() -> PushFinalizeResponse {
    PushFinalizeResponse::updated(vec![valid_ref_update()])
}

fn valid_ref_update() -> PushRefUpdate {
    PushRefUpdate {
        ref_name: "refs/heads/main".to_owned(),
        old_oid: Some(oid('1')),
        new_oid: oid('2'),
    }
}

fn valid_prepare_response() -> PushPrepareResponse {
    PushPrepareResponse {
        provider: "aws".to_owned(),
        credentials: serde_json::json!({
            "access_key_id": "AKIA",
            "secret_access_key": "secret",
            "session_token": "token"
        }),
        expires_at: "2026-04-24T18:00:00Z".to_owned(),
        permissions: vec!["immutable-write".to_owned()],
        push_id: "0123456789abcdef0123456789abcdef".to_owned(),
        upload_prefix: "team/repo/staging/0123456789abcdef0123456789abcdef".to_owned(),
    }
}
