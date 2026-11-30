use super::{
    super::*,
    fixture::{DAY, Fixture, read_at},
};
use crate::{app::mutation_identity, cells::Address};

fn change(f: &Fixture, version: u64) -> policy::SetPolicyInput {
    policy::SetPolicyInput {
        actor: f.alice,
        expected_version: version,
        expected_operator_version: 1,
        expected_operator_incarnation: 1,
        personal_tokens: Some(policy::Rule {
            max_lifetime_secs: 90 * DAY,
            ceiling: RepositoryAccess::Admin,
        }),
        s3_keys: None,
        reason: "Set explicit bounded personal credential policy".into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn absent_and_explicitly_disabled_personal_families_never_create_approval_authority() {
    let f = Fixture::without_policy().await;
    let token = f.capture(PersonalCredential::PersonalToken { id: Uuid::now_v7() });
    let key = f.capture(PersonalCredential::S3Key { id: Uuid::now_v7() });
    assert!(
        read_at::<policy::GetPersonalPolicy>(
            &f.client,
            Address::Tenant(f.tenant),
            Caller { actor: f.alice }
        )
        .await
        .is_none()
    );
    for capture in [token.clone(), key.clone()] {
        assert!(
            read_at::<GetCredentialCandidate>(
                &f.client,
                Address::Tenant(f.tenant),
                f.candidate_input(capture, RepositoryAccess::Read, Fixture::now() + DAY)
            )
            .await
            .is_none()
        );
    }
    assert!(f.selected(token.clone()).await.is_none());
    let explicit = serde_json::to_value(change(&f, 0)).unwrap();
    assert!(explicit["s3_keys"].is_null());
    assert!(serde_json::from_value::<policy::SetPolicyInput>(explicit.clone()).is_ok());
    for field in ["personal_tokens", "s3_keys"] {
        let mut missing = explicit.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(serde_json::from_value::<policy::SetPolicyInput>(missing).is_err());
        let mut stored = serde_json::json!({"tenant":f.tenant,"revision":1,"personal_tokens":null,"s3_keys":null});
        stored.as_object_mut().unwrap().remove(field);
        assert!(serde_json::from_value::<policy::Policy>(stored).is_err());
    }
    let mut input = change(&f, 0);
    input.personal_tokens = None;
    assert!(matches!(
        f.write::<policy::SetPersonalPolicy>(input).await,
        Change::Applied(_)
    ));
    for capture in [token.clone(), key.clone()] {
        assert!(
            read_at::<GetCredentialCandidate>(
                &f.client,
                Address::Tenant(f.tenant),
                f.candidate_input(capture, RepositoryAccess::Read, Fixture::now() + DAY)
            )
            .await
            .is_none()
        );
    }
    assert!(matches!(
        f.write::<policy::SetPersonalPolicy>(change(&f, 1)).await,
        Change::Applied(_)
    ));
    let candidate = f
        .candidate(token.clone(), RepositoryAccess::Read, Fixture::now() + DAY)
        .await;
    f.authorize(candidate).await;
    assert!(f.selected(token).await.is_some());
    assert!(
        read_at::<GetCredentialCandidate>(
            &f.client,
            Address::Tenant(f.tenant),
            f.candidate_input(key, RepositoryAccess::Read, Fixture::now() + DAY)
        )
        .await
        .is_none()
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn all_six_repository_roles_obey_both_ceilings_and_organization_read_is_independent() {
    let f = Fixture::new().await;
    let mut input = change(&f, 1);
    input.personal_tokens.as_mut().unwrap().ceiling = RepositoryAccess::Moderate;
    assert!(matches!(
        f.write::<policy::SetPersonalPolicy>(input).await,
        Change::Applied(_)
    ));
    let roles = [
        RepositoryAccess::Read,
        RepositoryAccess::Triage,
        RepositoryAccess::Moderate,
        RepositoryAccess::Write,
        RepositoryAccess::Maintain,
        RepositoryAccess::Admin,
    ];
    for intrinsic in roles {
        let mut capture = f.capture(PersonalCredential::PersonalToken { id: Uuid::now_v7() });
        capture.repository_ceiling = Some(intrinsic);
        for requested in roles {
            let before = f.selected(capture.clone()).await;
            let result = f
                .client
                .query::<GetCredentialCandidate>(
                    Address::Tenant(f.tenant),
                    None,
                    f.candidate_input(capture.clone(), requested, Fixture::now() + DAY),
                )
                .await;
            if requested <= intrinsic.min(RepositoryAccess::Moderate) {
                let candidate = result.unwrap().output.unwrap();
                f.authorize(candidate).await;
                let selected = f.selected(capture.clone()).await.unwrap();
                assert_eq!(selected.repository_ceiling, Some(requested));
                assert!(selected.organization_read);
            } else {
                assert!(
                    result.unwrap().output.is_none(),
                    "intrinsic={intrinsic:?}, requested={requested:?}"
                );
                assert!(f.selected(capture.clone()).await == before);
            }
        }
    }
    let mut org_only = f.capture(PersonalCredential::PersonalToken { id: Uuid::now_v7() });
    org_only.repository_ceiling = None;
    let candidate = f
        .candidate(
            org_only.clone(),
            RepositoryAccess::Read,
            Fixture::now() + DAY,
        )
        .await;
    f.authorize(candidate).await;
    let selected = f.selected(org_only.clone()).await.unwrap();
    assert_eq!(
        (selected.repository_ceiling, selected.organization_read),
        (None, true)
    );
    org_only.organization_read = false;
    assert!(
        f.client
            .query::<GetCredentialCandidate>(
                Address::Tenant(f.tenant),
                None,
                f.candidate_input(org_only, RepositoryAccess::Read, Fixture::now() + DAY)
            )
            .await
            .unwrap()
            .output
            .is_none()
    );
    let mut repository_only = f.capture(PersonalCredential::PersonalToken { id: Uuid::now_v7() });
    repository_only.organization_read = false;
    let candidate = f
        .candidate(
            repository_only.clone(),
            RepositoryAccess::Read,
            Fixture::now() + DAY,
        )
        .await;
    f.authorize(candidate).await;
    assert!(!f.selected(repository_only).await.unwrap().organization_read);
    let mut s3 = f.capture(PersonalCredential::S3Key { id: Uuid::now_v7() });
    s3.organization_read = true;
    assert!(
        f.client
            .query::<GetCredentialCandidate>(
                Address::Tenant(f.tenant),
                None,
                f.candidate_input(s3, RepositoryAccess::Read, Fixture::now() + DAY)
            )
            .await
            .is_err()
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn expiry_is_bounded_by_record_and_policy_without_overflow_or_a_browser_lifetime_cap() {
    let f = Fixture::new().await;
    let mut input = change(&f, 1);
    input.personal_tokens.as_mut().unwrap().max_lifetime_secs = 600;
    assert!(matches!(
        f.write::<policy::SetPersonalPolicy>(input).await,
        Change::Applied(_)
    ));
    let capture = f.capture(PersonalCredential::PersonalToken { id: Uuid::now_v7() });
    let now = Fixture::now();
    let mut short = capture.clone();
    short.expires_at = now + 100;
    let mut huge = capture.clone();
    huge.expires_at = u64::MAX;
    let unchanged = read_at::<Get>(
        &f.client,
        Address::Tenant(f.tenant),
        Caller { actor: f.alice },
    )
    .await;
    for (capture, expiry) in [
        (capture.clone(), now - 1),
        (capture.clone(), now),
        (capture.clone(), now + 1200),
        (short, now + 101),
        (huge, u64::MAX),
    ] {
        assert!(
            f.client
                .query::<GetCredentialCandidate>(
                    Address::Tenant(f.tenant),
                    None,
                    f.candidate_input(capture, RepositoryAccess::Read, expiry)
                )
                .await
                .unwrap()
                .output
                .is_none()
        );
    }
    assert_eq!(
        read_at::<Get>(
            &f.client,
            Address::Tenant(f.tenant),
            Caller { actor: f.alice }
        )
        .await,
        unchanged
    );
    let candidate = f
        .candidate(capture.clone(), RepositoryAccess::Read, now + 600)
        .await;
    assert!(candidate.expires_at - candidate.requested_at <= 600);
    f.authorize(candidate).await;
    assert_eq!(f.selected(capture).await.unwrap().expires_at, now + 600);
    let valid = f
        .candidate(
            f.capture(PersonalCredential::PersonalToken { id: Uuid::now_v7() }),
            RepositoryAccess::Read,
            Fixture::now() + 300,
        )
        .await;
    let mut malformed = valid.clone();
    malformed.personal_policy.revision = 0;
    assert!(
        f.client
            .query::<ValidateCredentialCandidate>(
                Address::Tenant(f.tenant),
                None,
                CandidateCheck {
                    actor: f.alice,
                    candidate: malformed
                }
            )
            .await
            .is_err()
    );
    let mut broken_capture = valid.credential;
    broken_capture.authority = [0; 32];
    assert!(
        f.client
            .query::<GetCredentialCandidate>(
                Address::Tenant(f.tenant),
                None,
                f.candidate_input(broken_capture, RepositoryAccess::Read, Fixture::now() + 300)
            )
            .await
            .is_err()
    );
    let before = f.policy().await;
    let mut invalid = change(&f, 2);
    invalid.personal_tokens.as_mut().unwrap().max_lifetime_secs = 0;
    assert!(
        f.client
            .command::<policy::SetPersonalPolicy>(
                Address::Tenant(f.tenant),
                mutation_identity().unwrap(),
                invalid
            )
            .await
            .is_err()
    );
    let mut overflow = change(&f, u64::MAX);
    overflow.s3_keys = Some(policy::Rule {
        max_lifetime_secs: 1,
        ceiling: RepositoryAccess::Read,
    });
    assert!(
        f.client
            .command::<policy::SetPersonalPolicy>(
                Address::Tenant(f.tenant),
                mutation_identity().unwrap(),
                overflow
            )
            .await
            .is_err()
    );
    assert_eq!(f.policy().await, before);
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn current_admin_and_operator_pins_are_checked_before_exact_transport_receipt_replay() {
    let f = Fixture::new().await;
    let input = change(&f, 1);
    let wrong_incarnation = policy::SetPolicyInput {
        expected_operator_incarnation: 2,
        ..input.clone()
    };
    assert!(
        f.client
            .command::<policy::SetPersonalPolicy>(
                Address::Tenant(f.tenant),
                mutation_identity().unwrap(),
                wrong_incarnation
            )
            .await
            .is_err()
    );
    assert_eq!(f.policy().await.revision, 1);
    let identity = mutation_identity().unwrap();
    let saved = f
        .client
        .command::<policy::SetPersonalPolicy>(
            Address::Tenant(f.tenant),
            identity.clone(),
            input.clone(),
        )
        .await
        .unwrap();
    assert!(matches!(saved.output, Change::Applied(_)));
    f.write::<SetAccount>(AccountChange {
        actor: f.alice,
        account: f.bob,
        expected_version: 1,
        active: true,
        administrator: true,
    })
    .await;
    f.write::<SetAccount>(AccountChange {
        actor: f.bob,
        account: f.alice,
        expected_version: 1,
        active: true,
        administrator: false,
    })
    .await;
    assert!(
        f.client
            .command::<policy::SetPersonalPolicy>(
                Address::Tenant(f.tenant),
                identity.clone(),
                input.clone()
            )
            .await
            .is_err()
    );
    assert!(
        f.client
            .query::<policy::GetPersonalPolicy>(
                Address::Tenant(f.tenant),
                None,
                Caller { actor: f.alice }
            )
            .await
            .is_err()
    );
    f.write::<SetAccount>(AccountChange {
        actor: f.bob,
        account: f.alice,
        expected_version: 2,
        active: true,
        administrator: true,
    })
    .await;
    assert!(
        f.client
            .command::<policy::SetPersonalPolicy>(Address::Tenant(f.tenant), identity, input)
            .await
            .is_err()
    );
    let current = f.policy().await;
    assert_eq!(current.revision, 2);
    let mut fresh = change(&f, 2);
    fresh.expected_operator_version = 3;
    fresh.personal_tokens.as_mut().unwrap().max_lifetime_secs = DAY;
    assert!(matches!(
        f.write::<policy::SetPersonalPolicy>(fresh).await,
        Change::Applied(_)
    ));
    assert_eq!(f.policy().await.revision, 3);
    f.close().await;
}
