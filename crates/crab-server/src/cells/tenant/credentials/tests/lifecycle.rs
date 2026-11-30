use super::{
    super::*,
    fixture::{DAY, Fixture, read_at, write_at},
};
use crate::{app::mutation_identity, cells::Address};

#[tokio::test(flavor = "multi_thread")]
async fn durable_approval_outlives_captured_parent_and_sso_expiry_but_new_creation_does_not() {
    let f = Fixture::with_parent_lifetime(5).await;
    let capture = f.capture(PersonalCredential::PersonalToken { id: Uuid::now_v7() });
    let expires_at = Fixture::now() + 7 * DAY;
    let candidate = f
        .candidate(capture.clone(), RepositoryAccess::Write, expires_at)
        .await;
    let approved = f.authorize(candidate).await;
    let pending = f
        .candidate(capture.clone(), RepositoryAccess::Read, expires_at)
        .await;
    assert!(approved.expires_at > f.parent.expires_at);
    assert!(approved.expires_at > Fixture::now() + crate::auth::SESSION_LIFETIME.as_secs());
    let before = f.selected(capture.clone()).await.unwrap();
    let remaining = f.parent.expires_at.saturating_sub(Fixture::now()) + 1;
    tokio::time::sleep(std::time::Duration::from_secs(remaining)).await;
    assert!(
        read_at::<sso::authorizations::GetSessionAuthorization>(
            &f.client,
            Address::Tenant(f.tenant),
            sso::authorizations::SessionKey {
                actor: f.alice,
                parent: f.parent.clone()
            }
        )
        .await
        .is_none()
    );
    assert_eq!(f.selected(capture.clone()).await, Some(before));
    assert!(
        read_at::<GetCredentialCandidate>(
            &f.client,
            Address::Tenant(f.tenant),
            f.candidate_input(capture, RepositoryAccess::Read, expires_at)
        )
        .await
        .is_none()
    );
    assert!(
        f.client
            .command::<personal::AuthorizeCredential>(
                Address::Tenant(f.tenant),
                mutation_identity().unwrap(),
                personal::AuthorizeInput {
                    actor: f.alice,
                    candidate: pending,
                    reason: "Expired creation proof must not issue a successor".into()
                }
            )
            .await
            .is_err()
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn subject_and_sid_logout_retire_new_creation_without_retiring_durable_personal_approval() {
    let f = Fixture::new().await;
    let capture = f.capture(PersonalCredential::S3Key { id: Uuid::now_v7() });
    let candidate = f
        .candidate(
            capture.clone(),
            RepositoryAccess::Write,
            Fixture::now() + 7 * DAY,
        )
        .await;
    f.authorize(candidate).await;
    let pending = f
        .candidate(
            capture.clone(),
            RepositoryAccess::Read,
            Fixture::now() + DAY,
        )
        .await;
    let selected = f.selected(capture.clone()).await.unwrap();
    let runtime = read_at::<connections::runtime::GetRuntime>(
        &f.client,
        Address::Tenant(f.tenant),
        f.connection,
    )
    .await
    .unwrap();
    for (number, target) in [
        sso::source::LogoutTarget::Subject {
            identity: f.binding.identity.identity.clone(),
        },
        sso::source::LogoutTarget::Sid {
            sid: [9; 32],
            identity: Some(f.binding.identity.identity.clone()),
        },
    ]
    .into_iter()
    .enumerate()
    {
        let now = Fixture::now();
        let event = f
            .write::<sso::source::RevokeSource>(sso::source::RevokeSourceInput {
                connection: f.connection,
                expected_runtime: runtime.digest().unwrap(),
                replay: [number as u8 + 1; 32],
                token_digest: [number as u8 + 3; 32],
                issued_at: now,
                expires_at: now + 300,
                target: target.clone(),
            })
            .await;
        assert_eq!(event.target, target);
        assert!(
            read_at::<sso::authorizations::GetSessionAuthorization>(
                &f.client,
                Address::Tenant(f.tenant),
                sso::authorizations::SessionKey {
                    actor: f.alice,
                    parent: f.parent.clone()
                }
            )
            .await
            .is_none()
        );
        assert_eq!(f.selected(capture.clone()).await, Some(selected.clone()));
        assert!(
            read_at::<GetCredentialCandidate>(
                &f.client,
                Address::Tenant(f.tenant),
                f.candidate_input(
                    capture.clone(),
                    RepositoryAccess::Read,
                    Fixture::now() + DAY
                )
            )
            .await
            .is_none()
        );
    }
    assert!(
        f.client
            .command::<personal::AuthorizeCredential>(
                Address::Tenant(f.tenant),
                mutation_identity().unwrap(),
                personal::AuthorizeInput {
                    actor: f.alice,
                    candidate: pending,
                    reason: "Retired source cannot publish a captured successor".into()
                }
            )
            .await
            .is_err()
    );
    assert_eq!(f.selected(capture).await, Some(selected));
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_credentials_tenant_approvals_and_revocation_are_independent_without_cross_scope_adoption()
 {
    let f = Fixture::new().await;
    let other = f.add_tenant().await;
    let capture = f.capture(PersonalCredential::PersonalToken { id: Uuid::now_v7() });
    let candidate = f
        .candidate(
            capture.clone(),
            RepositoryAccess::Write,
            Fixture::now() + 7 * DAY,
        )
        .await;
    let first_input = personal::AuthorizeInput {
        actor: f.alice,
        candidate: candidate.clone(),
        reason: "Approve only in the first Tenant".into(),
    };
    let first = f.authorize(candidate).await;
    let input = CandidateInput {
        parent: other.parent.clone(),
        sso: other.sso.clone(),
        ..f.candidate_input(
            capture.clone(),
            RepositoryAccess::Read,
            Fixture::now() + DAY,
        )
    };
    let candidate =
        read_at::<GetCredentialCandidate>(&f.client, Address::Tenant(other.tenant), input)
            .await
            .unwrap();
    let personal::Outcome::Applied(second) = write_at::<personal::AuthorizeCredential>(
        &f.client,
        Address::Tenant(other.tenant),
        personal::AuthorizeInput {
            actor: f.alice,
            candidate,
            reason: "Independent explicit second-Tenant approval".into(),
        },
    )
    .await
    else {
        panic!("second-Tenant approval failed")
    };
    let second_ref = read_at::<personal::GetCredentialAuthorization>(
        &f.client,
        Address::Tenant(other.tenant),
        personal::UseInput {
            actor: f.alice,
            credential: capture.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(second_ref.authorization, second.id);
    assert_ne!(first.id, second.id);
    assert!(
        f.client
            .command::<personal::AuthorizeCredential>(
                Address::Tenant(other.tenant),
                mutation_identity().unwrap(),
                first_input
            )
            .await
            .is_err()
    );
    assert!(
        read_at::<personal::CheckCredentialAuthorization>(
            &f.client,
            Address::Tenant(other.tenant),
            personal::ExactCheck {
                actor: f.alice,
                credential: capture.clone(),
                authorization: first.id
            }
        )
        .await
        .is_none()
    );
    assert!(matches!(
        f.write::<personal::RevokeCredentialAuthorization>(personal::RevokeInput {
            actor: f.alice,
            authorization: first.id,
            expected_version: 1,
            reason: "Remove my approval in only the first Tenant".into()
        })
        .await,
        Change::Applied(_)
    ));
    assert!(f.selected(capture.clone()).await.is_none());
    assert_eq!(
        read_at::<personal::GetCredentialAuthorization>(
            &f.client,
            Address::Tenant(other.tenant),
            personal::UseInput {
                actor: f.alice,
                credential: capture
            }
        )
        .await,
        Some(second_ref)
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn membership_and_availability_roundtrips_cannot_revive_an_old_approval_or_pending_creation()
{
    for member_change in [false, true] {
        let f = Fixture::new().await;
        let capture = f.capture(PersonalCredential::PersonalToken { id: Uuid::now_v7() });
        let candidate = f
            .candidate(
                capture.clone(),
                RepositoryAccess::Read,
                Fixture::now() + DAY,
            )
            .await;
        let approved = f.authorize(candidate).await;
        let pending = f
            .candidate(
                capture.clone(),
                RepositoryAccess::Read,
                Fixture::now() + DAY,
            )
            .await;
        if member_change {
            assert!(matches!(
                f.write::<SetAccount>(AccountChange {
                    actor: f.alice,
                    account: f.bob,
                    expected_version: 1,
                    active: true,
                    administrator: true
                })
                .await,
                Change::Applied(_)
            ));
            assert!(matches!(
                f.write::<SetAccount>(AccountChange {
                    actor: f.bob,
                    account: f.alice,
                    expected_version: 1,
                    active: false,
                    administrator: false
                })
                .await,
                Change::Applied(_)
            ));
        } else {
            let current = read_at::<Get>(
                &f.client,
                Address::Tenant(f.tenant),
                Caller { actor: f.alice },
            )
            .await
            .unwrap();
            assert!(matches!(
                f.write::<availability::Set>(availability::ChangeAvailability {
                    actor: f.alice,
                    expected_revision: current.revision,
                    enabled: false,
                    reason: "Stop this Tenant's credential use".into()
                })
                .await,
                Change::Applied(_)
            ));
        }
        assert!(f.selected(capture.clone()).await.is_none());
        if member_change {
            assert!(matches!(
                f.write::<SetAccount>(AccountChange {
                    actor: f.bob,
                    account: f.alice,
                    expected_version: 2,
                    active: true,
                    administrator: true
                })
                .await,
                Change::Applied(_)
            ));
        } else {
            let current = read_at::<Get>(
                &f.client,
                Address::Tenant(f.tenant),
                Caller { actor: f.alice },
            )
            .await
            .unwrap();
            assert!(matches!(
                f.write::<availability::Set>(availability::ChangeAvailability {
                    actor: f.alice,
                    expected_revision: current.revision,
                    enabled: true,
                    reason: "Explicitly reopen without reviving captured approval".into()
                })
                .await,
                Change::Applied(_)
            ));
        }
        assert!(f.selected(capture.clone()).await.is_none());
        assert!(
            read_at::<personal::CheckCredentialAuthorization>(
                &f.client,
                Address::Tenant(f.tenant),
                personal::ExactCheck {
                    actor: f.alice,
                    credential: capture,
                    authorization: approved.id
                }
            )
            .await
            .is_none()
        );
        assert!(
            f.client
                .command::<personal::AuthorizeCredential>(
                    Address::Tenant(f.tenant),
                    mutation_identity().unwrap(),
                    personal::AuthorizeInput {
                        actor: f.alice,
                        candidate: pending,
                        reason: "Old captured membership or availability must stay fenced".into()
                    }
                )
                .await
                .is_err()
        );
        let facts = read_at::<personal::GetCredentialAuthorizationResult>(
            &f.client,
            Address::Tenant(f.tenant),
            personal::ResultQuery {
                actor: f.alice,
                account: f.alice,
                request: approved.request,
            },
        )
        .await
        .unwrap();
        assert_eq!((facts.id, facts.revoked), (approved.id, false));
        f.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn personal_policy_sso_policy_and_runtime_changes_retire_use_without_a_new_current_pointer() {
    for change in 0..3 {
        let f = Fixture::new().await;
        let capture = f.capture(PersonalCredential::S3Key { id: Uuid::now_v7() });
        let candidate = f
            .candidate(
                capture.clone(),
                RepositoryAccess::Write,
                Fixture::now() + DAY,
            )
            .await;
        let approved = f.authorize(candidate).await;
        match change {
            0 => {
                let old = f.policy().await;
                let input = policy::SetPolicyInput {
                    actor: f.alice,
                    expected_version: old.revision,
                    expected_operator_version: 1,
                    expected_operator_incarnation: 1,
                    personal_tokens: old.personal_tokens,
                    s3_keys: Some(policy::Rule {
                        max_lifetime_secs: 89 * DAY,
                        ceiling: RepositoryAccess::Admin,
                    }),
                    reason: "Change governing personal policy".into(),
                };
                assert!(matches!(
                    f.write::<policy::SetPersonalPolicy>(input).await,
                    Change::Applied(_)
                ));
            }
            1 => {
                let old = read_at::<sso::policy::GetPolicy>(
                    &f.client,
                    Address::Tenant(f.tenant),
                    Caller { actor: f.alice },
                )
                .await
                .unwrap();
                assert!(matches!(
                    f.write::<sso::policy::SetPolicy>(sso::policy::SetPolicyInput {
                        actor: f.alice,
                        expected_version: old.revision,
                        expected_operator_version: 1,
                        expected_operator_incarnation: 1,
                        max_auth_age_secs: 300,
                        connections: old.connections,
                        reason: "Change governing SSO policy".into()
                    })
                    .await,
                    Change::Applied(_)
                ));
            }
            _ => {
                let state = read_at::<connections::runtime::GetConnectionLifecycle>(
                    &f.client,
                    Address::Tenant(f.tenant),
                    connections::DraftKey {
                        actor: f.alice,
                        connection: f.connection,
                    },
                )
                .await
                .unwrap();
                assert!(matches!(
                    f.write::<connections::runtime::DisableConnection>(
                        connections::runtime::DisableInput {
                            actor: f.alice,
                            connection: f.connection,
                            expected_version: state.version,
                            expected_operator_version: 1,
                            expected_operator_incarnation: 1,
                            reason: "Stop governing Tenant registration".into()
                        }
                    )
                    .await,
                    connections::runtime::Outcome::Applied(_)
                ));
            }
        }
        assert!(f.selected(capture.clone()).await.is_none());
        assert!(
            read_at::<personal::CheckCredentialAuthorization>(
                &f.client,
                Address::Tenant(f.tenant),
                personal::ExactCheck {
                    actor: f.alice,
                    credential: capture,
                    authorization: approved.id
                }
            )
            .await
            .is_none()
        );
        let facts = read_at::<personal::GetCredentialAuthorizationResult>(
            &f.client,
            Address::Tenant(f.tenant),
            personal::ResultQuery {
                actor: f.alice,
                account: f.alice,
                request: approved.request,
            },
        )
        .await
        .unwrap();
        assert_eq!((facts.id, facts.revoked), (approved.id, false));
        f.close().await;
    }
}
