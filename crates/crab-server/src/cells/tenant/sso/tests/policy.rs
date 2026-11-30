use super::{super::*, fixture::Fixture};
use crate::cells::{Address, tenant::sso::policy::EvidenceError};

#[test]
fn assurance_policy_requires_explicit_bounded_age_and_one_exact_acr_value() {
    let ceiling = crate::auth::SESSION_LIFETIME.as_secs();
    for (age, valid) in [(0, false), (1, true), (ceiling, true), (ceiling + 1, false)] {
        let policy = AssurancePolicy {
            max_auth_age_secs: age,
            requirement: AssuranceRequirement::SignedAuthentication,
        };
        assert_eq!(policy.validate().is_ok(), valid, "age={age}");
    }
    for value in [
        String::new(),
        "urn:example:one urn:example:two".into(),
        "urn:example:\n".into(),
        "x".repeat(513),
    ] {
        assert_eq!(
            AssurancePolicy {
                max_auth_age_secs: 600,
                requirement: AssuranceRequirement::ExactAcr { value }
            }
            .validate(),
            Err(EvidenceError::InvalidPolicy)
        );
    }
    let policy = AssurancePolicy {
        max_auth_age_secs: 600,
        requirement: AssuranceRequirement::ExactAcr {
            value: "urn:example:required".into(),
        },
    };
    let mut evidence = SsoEvidence {
        auth_time: 950,
        verified_at: 1000,
        expires_at: 1500,
        acr: None,
        sid: None,
    };
    for acr in [
        None,
        Some("urn:example:Required".into()),
        Some("urn:example:other".into()),
    ] {
        evidence.acr = acr;
        assert_eq!(
            policy.validate_evidence(&evidence, 1000, 1000),
            Err(EvidenceError::AssuranceRequired)
        );
    }
    evidence.acr = Some("urn:example:required".into());
    assert_eq!(policy.validate_evidence(&evidence, 1000, 1000), Ok(()));
}

#[test]
fn signed_time_age_and_token_expiry_are_checked_without_substituting_request_or_verification_time()
{
    let policy = AssurancePolicy {
        max_auth_age_secs: 600,
        requirement: AssuranceRequirement::SignedAuthentication,
    };
    let evidence = SsoEvidence {
        auth_time: 501,
        verified_at: 1000,
        expires_at: 1500,
        acr: None,
        sid: None,
    };
    assert_eq!(
        policy.validate_evidence(&evidence, 1000, 1100),
        Ok(()),
        "IdP authentication may precede this age-window request"
    );
    for (name, changed, expected) in [
        (
            "age-boundary",
            SsoEvidence {
                auth_time: 500,
                ..evidence.clone()
            },
            EvidenceError::Expired,
        ),
        (
            "missing-auth-time",
            SsoEvidence {
                auth_time: 0,
                ..evidence.clone()
            },
            EvidenceError::InvalidTime,
        ),
        (
            "missing-verification-time",
            SsoEvidence {
                verified_at: 0,
                ..evidence.clone()
            },
            EvidenceError::InvalidTime,
        ),
        (
            "future-auth-time",
            SsoEvidence {
                auth_time: 1061,
                ..evidence.clone()
            },
            EvidenceError::InvalidTime,
        ),
        (
            "verification-before-request",
            SsoEvidence {
                verified_at: 939,
                ..evidence.clone()
            },
            EvidenceError::InvalidTime,
        ),
        (
            "expired-token",
            SsoEvidence {
                expires_at: 1100,
                ..evidence.clone()
            },
            EvidenceError::Expired,
        ),
    ] {
        assert_eq!(
            policy.validate_evidence(&changed, 1000, 1100),
            Err(expected),
            "{name}"
        );
    }
    let near_limit = SsoEvidence {
        auth_time: u64::MAX - 30,
        verified_at: u64::MAX - 30,
        expires_at: u64::MAX,
        acr: None,
        sid: None,
    };
    assert_eq!(
        policy.validate_evidence(&near_limit, u64::MAX - 30, u64::MAX - 30),
        Err(EvidenceError::Expired)
    );
    let invalid = AssurancePolicy {
        max_auth_age_secs: 0,
        ..policy
    };
    assert_eq!(
        invalid.validate_evidence(&evidence, 1000, 1100),
        Err(EvidenceError::InvalidPolicy)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn policy_changes_invalidate_captured_proof_while_identical_content_keeps_its_revision() {
    let mut f = Fixture::new().await;
    let captured = f.candidate().await;
    let previous = f.policy().await;
    let input = policy::SetPolicyInput {
        actor: f.alice,
        expected_version: previous.revision,
        expected_operator_version: 1,
        expected_operator_incarnation: 1,
        max_auth_age_secs: previous.max_auth_age_secs,
        connections: previous.connections.clone(),
        reason: "Confirm the current explicit policy".into(),
    };
    let unchanged = f.write::<policy::SetPolicy>(input.clone()).await;
    assert_eq!(unchanged, Change::Applied(previous.clone()));
    assert!(
        f.client
            .query::<ValidateCandidate>(
                Address::Tenant(f.tenant),
                None,
                CandidateCheck {
                    actor: f.alice,
                    candidate: captured.clone()
                }
            )
            .await
            .unwrap()
            .output
    );
    let Change::Applied(updated) = f
        .write::<policy::SetPolicy>(policy::SetPolicyInput {
            max_auth_age_secs: 300,
            reason: "Reduce the accepted age window".into(),
            ..input
        })
        .await
    else {
        panic!("policy update was not applied")
    };
    assert_eq!(updated.revision, previous.revision + 1);
    assert!(
        !f.client
            .query::<ValidateCandidate>(
                Address::Tenant(f.tenant),
                None,
                CandidateCheck {
                    actor: f.alice,
                    candidate: captured
                }
            )
            .await
            .unwrap()
            .output
    );
    let next = f.candidate().await;
    assert_eq!(
        (next.policy_revision, next.policy.max_auth_age_secs),
        (updated.revision, 300)
    );
    let Change::Applied(denied) = f
        .write::<policy::SetPolicy>(policy::SetPolicyInput {
            actor: f.alice,
            expected_version: updated.revision,
            expected_operator_version: 1,
            expected_operator_incarnation: 1,
            max_auth_age_secs: 300,
            connections: vec![],
            reason: "Explicitly deny new SSO candidates".into(),
        })
        .await
    else {
        panic!("deny policy was not applied")
    };
    assert!(denied.connections.is_empty());
    assert!(
        f.client
            .query::<GetSsoCandidate>(
                Address::Tenant(f.tenant),
                None,
                CandidateInput {
                    actor: f.alice,
                    request: Uuid::now_v7(),
                    authorization: Uuid::now_v7(),
                    connection: f.connection,
                    parent: f.parent.clone(),
                    binding: f.binding.clone(),
                }
            )
            .await
            .unwrap()
            .output
            .is_none()
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn policy_cannot_adopt_unknown_tests_connections_or_duplicate_rules() {
    let mut f = Fixture::new().await;
    let previous = f.policy().await;
    let input = policy::SetPolicyInput {
        actor: f.alice,
        expected_version: previous.revision,
        expected_operator_version: 1,
        expected_operator_incarnation: 1,
        max_auth_age_secs: previous.max_auth_age_secs,
        connections: previous.connections.clone(),
        reason: "Only exact earned Tenant receipts may be approved".into(),
    };
    for replace_connection in [false, true] {
        let mut unknown = input.clone();
        if replace_connection {
            unknown.connections[0].connection = Uuid::now_v7();
        } else {
            unknown.connections[0].test = Uuid::now_v7();
        }
        assert_eq!(
            f.write::<policy::SetPolicy>(unknown).await,
            Change::Conflict
        );
        assert_eq!(f.policy().await, previous);
    }
    let mut duplicate = input.clone();
    duplicate.connections.push(duplicate.connections[0].clone());
    let mut invalid_age = input;
    invalid_age.max_auth_age_secs = 0;
    for invalid in [duplicate, invalid_age] {
        assert!(matches!(
            f.client
                .command::<policy::SetPolicy>(
                    Address::Tenant(f.tenant),
                    crate::app::mutation_identity().unwrap(),
                    invalid
                )
                .await,
            Err(Error::Invalid(_))
        ));
        assert_eq!(f.policy().await, previous);
    }
    f.close().await;
}
