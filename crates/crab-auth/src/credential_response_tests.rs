use std::time::{Duration, SystemTime};

use super::*;

#[test]
fn parse_credential_response_accepts_aws() {
    let json = r#"{
            "provider": "aws",
            "credentials": {
                "access_key_id": "ASIAXXXXXXXXXXX",
                "secret_access_key": "wJalrXUtnFEMI/K7MDENG",
                "session_token": "FwoGZXIvYXdzEBY",
                "region": "us-west-2"
            },
            "expires_at": "2026-04-24T18:00:00Z",
            "permissions": ["read", "write"]
        }"#;

    let response = parse_credential_response(json).unwrap();

    assert_eq!(response.provider, "aws");
    assert_eq!(response.expires_at, "2026-04-24T18:00:00Z");
    assert_eq!(response.permissions, vec!["read", "write"]);
    assert!(response.storage_scope.is_none());
}

#[test]
fn parse_credential_response_rejects_malformed_json() {
    let err = parse_credential_response("not json").unwrap_err();

    assert!(matches!(err, AuthError::ParseCredentialResponse { .. }));
}

#[test]
fn parse_credential_response_accepts_storage_scope() {
    let scope_hash = "c".repeat(64);
    let json = format!(
        r#"{{
                "provider": "gcp",
                "credentials": {{
                    "access_token": "ya29.test"
                }},
                "expires_at": "2026-04-24T18:00:00Z",
                "permissions": ["read"],
                "storage_scope": {{
                    "repo_prefix": "repo/acl-views/v1/{scope_hash}/7-deadbeef",
                    "global_prefix": "repo/acl-views/v1/{scope_hash}/7-deadbeef/.crab",
                    "source_repo": "repo",
                    "scope_hash": "{}"
                }}
            }}"#,
        scope_hash.to_ascii_uppercase()
    );

    let response = parse_credential_response(&json).unwrap();
    let scope = response.storage_scope.unwrap();

    assert_eq!(
        scope.repo_prefix,
        format!("repo/acl-views/v1/{}/7-deadbeef", "c".repeat(64))
    );
    assert_eq!(
        scope.global_prefix,
        format!("repo/acl-views/v1/{}/7-deadbeef/.crab", "c".repeat(64))
    );
    assert_eq!(scope.source_repo, "repo");
    assert_eq!(scope.scope_hash, "c".repeat(64));
}

#[test]
fn parse_credential_response_rejects_storage_scope_outside_view() {
    let json = format!(
        r#"{{
                "provider": "gcp",
                "credentials": {{
                    "access_token": "ya29.test"
                }},
                "expires_at": "2026-04-24T18:00:00Z",
                "permissions": ["read"],
                "storage_scope": {{
                    "repo_prefix": "repo/acl-views/v1/view/7-deadbeef",
                    "global_prefix": ".crab",
                    "source_repo": "repo",
                    "scope_hash": "{}"
                }}
            }}"#,
        "d".repeat(64)
    );

    let err = parse_credential_response(&json).unwrap_err();

    assert!(matches!(err, AuthError::InvalidCredentialResponse(_)));
    assert!(err.to_string().contains("global_prefix"));
}

#[test]
fn parse_credential_response_rejects_unknown_storage_scope_fields() {
    let json = format!(
        r#"{{
                "provider": "gcp",
                "credentials": {{
                    "access_token": "ya29.test"
                }},
                "expires_at": "2026-04-24T18:00:00Z",
                "permissions": ["read"],
                "storage_scope": {{
                    "repo_prefix": "repo/acl-views/v1/{scope_hash}/7-deadbeef",
                    "global_prefix": "repo/acl-views/v1/{scope_hash}/7-deadbeef/.crab",
                    "source_repo": "repo",
                    "scope_hash": "{scope_hash}",
                    "extra": true
                }}
            }}"#,
        scope_hash = "e".repeat(64)
    );

    let err = parse_credential_response(&json).unwrap_err();

    assert!(matches!(err, AuthError::ParseCredentialResponse { .. }));
}

#[test]
fn parse_credential_response_rejects_invalid_scope_component() {
    let json = format!(
        r#"{{
                "provider": "gcp",
                "credentials": {{
                    "access_token": "ya29.test"
                }},
                "expires_at": "2026-04-24T18:00:00Z",
                "permissions": ["read"],
                "storage_scope": {{
                    "repo_prefix": "repo//view",
                    "global_prefix": "repo//view/.crab",
                    "source_repo": "repo",
                    "scope_hash": "{}"
                }}
            }}"#,
        "f".repeat(64)
    );

    let err = parse_credential_response(&json).unwrap_err();

    assert!(matches!(err, AuthError::InvalidCredentialResponse(_)));
    assert!(err.to_string().contains("repo_prefix"));
}

#[test]
fn credential_response_constructs_cloud_credentials() {
    let json = r#"{
            "provider": "azure",
            "credentials": {
                "storage_account": "acct",
                "sas_token": "sv=2024-11-04&ss=b&srt=sco&sp=rl"
            },
            "expires_at": "2026-04-24T18:00:00Z",
            "permissions": ["read"]
        }"#;
    let response = parse_credential_response(json).unwrap();

    let creds = response.cloud_credentials(SystemTime::now()).unwrap();

    assert!(matches!(
        creds,
        CloudCredentials::Azure {
            token: AzureToken::Sas(_),
            ..
        }
    ));
}

#[test]
fn aws_credentials_include_session_token() {
    let creds_json = serde_json::json!({
        "access_key_id": "ASIAXXXXXXXXXXX",
        "secret_access_key": "wJalrXUtnFEMI/K7MDENG",
        "session_token": "FwoGZXIvYXdzEBY",
        "region": "us-west-2"
    });
    let creds = credentials_from_response(
        "aws",
        &creds_json,
        SystemTime::now() + Duration::from_secs(3600),
    )
    .unwrap();

    match creds {
        CloudCredentials::Aws {
            access_key_id,
            secret_access_key,
            session_token,
            region,
            ..
        } => {
            assert_eq!(access_key_id, "ASIAXXXXXXXXXXX");
            assert_eq!(secret_access_key, "wJalrXUtnFEMI/K7MDENG");
            assert_eq!(session_token.as_deref(), Some("FwoGZXIvYXdzEBY"));
            assert_eq!(region, "us-west-2");
        }
        _ => panic!("expected Aws variant"),
    }
}

#[test]
fn s3_credentials_allow_static_key_without_session_token() {
    let creds_json = serde_json::json!({
        "access_key_id": "crab",
        "secret_access_key": "crab"
    });
    let creds = credentials_from_response("s3", &creds_json, SystemTime::now()).unwrap();

    assert!(matches!(
        creds,
        CloudCredentials::Aws {
            session_token: None,
            region,
            ..
        } if region == "us-east-1"
    ));
}

#[test]
fn aws_credentials_require_session_token() {
    let creds_json = serde_json::json!({
        "access_key_id": "AKIA",
        "secret_access_key": "secret"
    });
    let err = credentials_from_response("aws", &creds_json, SystemTime::now()).unwrap_err();

    assert!(matches!(err, AuthError::InvalidCredentialResponse(_)));
}

#[test]
fn gcp_credentials_require_access_token() {
    let err =
        credentials_from_response("gcp", &serde_json::json!({}), SystemTime::now()).unwrap_err();

    assert!(matches!(err, AuthError::InvalidCredentialResponse(_)));
}

#[test]
fn azure_sas_credentials_include_storage_account() {
    let creds_json = serde_json::json!({
        "storage_account": "acct",
        "sas_token": "sv=2024-11-04&ss=b&srt=sco&sp=rl"
    });
    let creds = credentials_from_response("azure", &creds_json, SystemTime::now()).unwrap();

    match creds {
        CloudCredentials::Azure { account, token, .. } => {
            assert_eq!(account, "acct");
            assert!(matches!(token, AzureToken::Sas(ref s) if s.starts_with("sv=")));
        }
        _ => panic!("expected Azure variant"),
    }
}

#[test]
fn azure_bearer_credentials_include_storage_account() {
    let creds_json = serde_json::json!({
        "storage_account": "acct",
        "bearer_token": "eyJhbGciOiJSUzI1NiIs.test.token"
    });
    let creds = credentials_from_response("azure", &creds_json, SystemTime::now()).unwrap();

    match creds {
        CloudCredentials::Azure { account, token, .. } => {
            assert_eq!(account, "acct");
            assert!(matches!(token, AzureToken::Bearer(ref s) if s.contains("test.token")));
        }
        _ => panic!("expected Azure variant"),
    }
}

#[test]
fn azure_scoped_credentials_parse_read_scopes() {
    let creds_json = serde_json::json!({
        "storage_account": "acct",
        "read_sas_tokens": [
            {
                "prefix": "team/repo/manifest",
                "sas_token": "sv=2024&sp=r"
            },
            {
                "prefix": "team/repo/packs",
                "sas_token": "sv=2024&sp=rl"
            }
        ],
        "write_sas_token": "sv=2024&sp=acw",
        "write_prefix": "team/repo/staging/0123456789abcdef0123456789abcdef"
    });
    let creds = credentials_from_response("azure", &creds_json, SystemTime::now()).unwrap();

    match creds {
        CloudCredentials::AzureScoped {
            account,
            read_scopes,
            write_token,
            write_prefix,
            ..
        } => {
            assert_eq!(account, "acct");
            assert_eq!(read_scopes.len(), 2);
            assert_eq!(read_scopes[0].prefix, "team/repo/manifest");
            assert!(matches!(read_scopes[0].token, AzureToken::Sas(ref s) if s.contains("sp=r")));
            assert_eq!(read_scopes[1].prefix, "team/repo/packs");
            assert!(matches!(read_scopes[1].token, AzureToken::Sas(ref s) if s.contains("sp=rl")));
            assert!(matches!(write_token, AzureToken::Sas(ref s) if s.contains("sp=acw")));
            assert_eq!(
                write_prefix,
                "team/repo/staging/0123456789abcdef0123456789abcdef"
            );
        }
        _ => panic!("expected AzureScoped variant"),
    }
}

#[test]
fn azure_scoped_credentials_allow_staging_only_token() {
    let creds_json = serde_json::json!({
        "storage_account": "acct",
        "write_sas_token": "sv=2024&sp=acw",
        "write_prefix": "team/repo/staging/0123456789abcdef0123456789abcdef"
    });
    let creds = credentials_from_response("azure", &creds_json, SystemTime::now()).unwrap();

    match creds {
        CloudCredentials::AzureScoped {
            account,
            read_scopes,
            write_token,
            write_prefix,
            ..
        } => {
            assert_eq!(account, "acct");
            assert!(read_scopes.is_empty());
            assert!(matches!(write_token, AzureToken::Sas(ref s) if s.contains("sp=acw")));
            assert_eq!(
                write_prefix,
                "team/repo/staging/0123456789abcdef0123456789abcdef"
            );
        }
        _ => panic!("expected AzureScoped variant"),
    }
}

#[test]
fn azure_sas_takes_precedence() {
    let creds_json = serde_json::json!({
        "storage_account": "acct",
        "sas_token": "sv=2024&ss=b",
        "bearer_token": "eyJ.test"
    });
    let creds = credentials_from_response("azure", &creds_json, SystemTime::now()).unwrap();

    assert!(matches!(
        creds,
        CloudCredentials::Azure {
            token: AzureToken::Sas(_),
            ..
        }
    ));
}

#[test]
fn azure_credentials_require_storage_account() {
    let creds_json = serde_json::json!({
        "sas_token": "sv=2024&ss=b"
    });
    let err = credentials_from_response("azure", &creds_json, SystemTime::now()).unwrap_err();

    assert!(matches!(err, AuthError::InvalidCredentialResponse(_)));
}

#[test]
fn azure_credentials_require_token() {
    let creds_json = serde_json::json!({
        "storage_account": "acct",
        "sas_token": "",
        "bearer_token": ""
    });
    let err = credentials_from_response("azure", &creds_json, SystemTime::now()).unwrap_err();

    assert!(matches!(err, AuthError::InvalidCredentialResponse(_)));
}

#[test]
fn unsupported_provider_is_rejected() {
    let err =
        credentials_from_response("oracle", &serde_json::json!({}), SystemTime::now()).unwrap_err();

    assert!(matches!(err, AuthError::InvalidCredentialResponse(_)));
}
