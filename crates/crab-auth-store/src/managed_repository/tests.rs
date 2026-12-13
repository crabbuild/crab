use std::collections::BTreeMap;

use crab_auth::{ApiError, ServiceProfileLocatorError};

use super::*;

fn service_error(status: u16) -> ManagedApiError {
    ManagedApiError::Service {
        status,
        retry_after: None,
        error: Box::new(ApiError {
            code: "test_error".to_owned(),
            message: "provider secret-bucket/private-prefix token-secret".to_owned(),
            request_id: "request-1".to_owned(),
            retryable: status >= 500,
            details: BTreeMap::new(),
        }),
    }
}

fn api_error(source: ManagedApiError) -> ManagedRepositoryError {
    ManagedRepositoryError::Api {
        canonical_url: "crab://crab.build/acme/models".to_owned(),
        source,
    }
}

#[test]
fn diagnostic_classes_cover_managed_failure_contract() {
    let malformed = ManagedRepositoryError::Locator(ServiceProfileLocatorError::Url(
        crab_git::CrabUrl::parse("crab://bad").unwrap_err(),
    ));
    let cases = [
        (malformed.diagnostic(), "malformed_locator"),
        (
            ManagedRepositoryError::Locator(ServiceProfileLocatorError::Profile {
                authority: "crab.build".to_owned(),
                source: crab_auth::error::AuthError::InvalidManagedContract(
                    "secret-bucket/private-prefix".to_owned(),
                ),
            })
            .diagnostic(),
            "invalid_profile",
        ),
        (
            ManagedRepositoryError::Auth {
                authority: "crab.build".to_owned(),
                source: crab_auth::error::AuthError::ManagedProfileNotFound {
                    authority: "crab.build".to_owned(),
                },
            }
            .diagnostic(),
            "missing_profile",
        ),
        (
            ManagedRepositoryError::Auth {
                authority: "crab.build".to_owned(),
                source: crab_auth::error::AuthError::ManagedDiscoveryRejected {
                    endpoint: "https://crab.build/.well-known/crab".to_owned(),
                    status: 404,
                },
            }
            .diagnostic(),
            "discovery_failed",
        ),
        (
            ManagedRepositoryError::Auth {
                authority: "crab.build".to_owned(),
                source: crab_auth::error::AuthError::UnsupportedManagedApiVersion {
                    supported: vec![1],
                    advertised: vec![2],
                },
            }
            .diagnostic(),
            "incompatible_api",
        ),
        (
            ManagedRepositoryError::Auth {
                authority: "crab.build".to_owned(),
                source: crab_auth::error::AuthError::CredentialsExpired("token-secret".to_owned()),
            }
            .diagnostic(),
            "login_required",
        ),
        (api_error(service_error(404)).diagnostic(), "not_found"),
        (api_error(service_error(403)).diagnostic(), "forbidden"),
        (
            api_error(ManagedApiError::ExpiredGrant).diagnostic(),
            "expired_grant",
        ),
        (
            api_error(service_error(503)).diagnostic(),
            "service_unavailable",
        ),
    ];

    for (diagnostic, expected) in cases {
        assert_eq!(diagnostic.kind(), expected);
    }
}

#[test]
fn diagnostic_output_excludes_service_and_credential_secrets() {
    let diagnostic = api_error(service_error(403)).diagnostic();
    let rendered = format!("{diagnostic:?} {diagnostic}");

    assert!(rendered.contains("crab://crab.build/acme/models"));
    assert!(!rendered.contains("secret-bucket"));
    assert!(!rendered.contains("private-prefix"));
    assert!(!rendered.contains("token-secret"));
}

#[test]
fn malformed_locator_diagnostic_does_not_echo_userinfo() {
    let source = crab_git::RepositoryLocator::parse(
        "crab://user:token-secret@crab.build/acme/models",
        |_| false,
    )
    .unwrap_err();
    let diagnostic =
        ManagedRepositoryError::Locator(ServiceProfileLocatorError::Url(source)).diagnostic();
    let rendered = format!("{diagnostic:?} {diagnostic}");

    assert_eq!(diagnostic.kind(), "malformed_locator");
    assert!(!rendered.contains("user"));
    assert!(!rendered.contains("token-secret"));
}
