use super::{super::*, fixture::Fixture};
use crate::{
    app::mutation_identity,
    cells::{Address, directory::GetDirectoryRevision},
};
use authorizations::{
    AuthorizeSession, CheckSessionAuthorization, Decision, GetAuthorizationResult, Outcome,
    ResultQuery, SessionAuthorization,
};
use source::{LogoutTarget, RevokeSource, RevokeSourceInput};

async fn checked(f: &Fixture, input: &authorizations::AuthorizeSessionInput) -> Decision {
    f.client
        .query::<CheckSessionAuthorization>(
            Address::Tenant(f.tenant),
            None,
            SessionAuthorization {
                actor: input.actor,
                parent: input.candidate.parent.clone(),
                authorization: input.candidate.authorization,
            },
        )
        .await
        .unwrap()
        .output
}
fn logout(candidate: &SsoCandidate, target: LogoutTarget, id: u8) -> RevokeSourceInput {
    RevokeSourceInput {
        connection: candidate.runtime.connection,
        expected_runtime: candidate.runtime.digest().unwrap(),
        replay: [id; 32],
        token_digest: [id + 1; 32],
        issued_at: Fixture::now(),
        expires_at: Fixture::now() + 600,
        target,
    }
}
async fn other_session(f: &Fixture, id: u8) -> SsoCandidate {
    let mut parent = f.parent.clone();
    parent.key = [id; 32];
    parent.digest = [id + 1; 32];
    f.client
        .query::<GetSsoCandidate>(
            Address::Tenant(f.tenant),
            None,
            CandidateInput {
                actor: f.alice,
                request: Uuid::now_v7(),
                authorization: Uuid::now_v7(),
                connection: f.connection,
                parent,
                binding: f.binding.clone(),
            },
        )
        .await
        .unwrap()
        .output
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn subject_logout_fences_pending_and_current_proof_without_replaying_revocation() {
    let mut f = Fixture::new().await;
    let target = Address::Tenant(f.tenant);
    let first = f.input(f.candidate().await);
    f.write::<AuthorizeSession>(first.clone()).await;
    let pending = f.input(f.candidate().await);
    let input = logout(
        &first.candidate,
        LogoutTarget::Subject {
            identity: f.binding.identity.identity.clone(),
        },
        11,
    );
    let identity = mutation_identity().unwrap();
    let event = f
        .client
        .command::<RevokeSource>(target, identity, input.clone())
        .await
        .unwrap();
    assert_eq!(checked(&f, &first).await, Decision::SsoRequired);
    assert!(
        !f.client
            .query::<ValidateCandidate>(
                target,
                None,
                CandidateCheck {
                    actor: f.alice,
                    candidate: pending.candidate.clone()
                }
            )
            .await
            .unwrap()
            .output
    );
    assert!(matches!(
        f.client
            .command::<AuthorizeSession>(target, mutation_identity().unwrap(), pending)
            .await,
        Err(Error::AccessDenied)
    ));
    let fresh = f.input(f.candidate().await);
    assert_eq!(
        fresh.candidate.source_revision,
        first.candidate.source_revision + 1
    );
    assert!(matches!(
        f.write::<AuthorizeSession>(fresh.clone()).await,
        Outcome::Applied(_)
    ));
    assert_eq!(
        f.client
            .command::<RevokeSource>(target, identity, input.clone())
            .await
            .unwrap(),
        event
    );
    assert_eq!(f.write::<RevokeSource>(input.clone()).await, event.output);
    assert!(matches!(
        checked(&f, &fresh).await,
        Decision::Authorized { .. }
    ));
    let mut conflict = input;
    conflict.token_digest = [99; 32];
    assert!(matches!(
        f.client
            .command::<RevokeSource>(target, mutation_identity().unwrap(), conflict)
            .await,
        Err(Error::RequestConflict)
    ));
    assert!(matches!(
        checked(&f, &fresh).await,
        Decision::Authorized { .. }
    ));
    assert!(
        f.client
            .query::<GetEligibility>(target, None, Caller { actor: f.alice })
            .await
            .unwrap()
            .output
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sid_retirement_is_session_selective_and_sub_sid_matches_only_the_intersection() {
    let mut f = Fixture::new().await;
    let target = Address::Tenant(f.tenant);
    let mut first = f.input(f.candidate().await);
    first.evidence.sid = Some([41; 32]);
    let first_transport = mutation_identity().unwrap();
    f.client
        .command::<AuthorizeSession>(target, first_transport, first.clone())
        .await
        .unwrap();
    let mut second = f.input(other_session(&f, 51).await);
    second.evidence.sid = Some([42; 32]);
    f.write::<AuthorizeSession>(second.clone()).await;
    let directory = f
        .client
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    let human = f
        .client
        .query::<ListAudit>(
            target,
            None,
            AuditQuery {
                actor: f.alice,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    let unknown_identity = IdentityKey {
        issuer: f.binding.identity.identity.issuer.clone(),
        subject: "another-subject".into(),
    };
    f.write::<RevokeSource>(logout(
        &first.candidate,
        LogoutTarget::Sid {
            sid: [41; 32],
            identity: Some(unknown_identity),
        },
        21,
    ))
    .await;
    assert!(matches!(
        checked(&f, &first).await,
        Decision::Authorized { .. }
    ));
    f.write::<RevokeSource>(logout(
        &first.candidate,
        LogoutTarget::Sid {
            sid: [41; 32],
            identity: Some(f.binding.identity.identity.clone()),
        },
        23,
    ))
    .await;
    assert_eq!(checked(&f, &first).await, Decision::SsoRequired);
    assert!(matches!(
        checked(&f, &second).await,
        Decision::Authorized { .. }
    ));
    assert!(matches!(
        f.client
            .command::<AuthorizeSession>(target, first_transport, first.clone())
            .await,
        Err(Error::AccessDenied)
    ));
    f.write::<RevokeSource>(logout(
        &second.candidate,
        LogoutTarget::Sid {
            sid: [42; 32],
            identity: None,
        },
        25,
    ))
    .await;
    assert_eq!(checked(&f, &second).await, Decision::SsoRequired);
    assert_eq!(
        f.client
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        directory
    );
    assert_eq!(
        f.client
            .query::<ListAudit>(
                target,
                None,
                AuditQuery {
                    actor: f.alice,
                    after: None
                }
            )
            .await
            .unwrap()
            .output
            .items,
        human.items
    );
    let audit = f
        .client
        .query::<source::ListSourceAudit>(
            target,
            None,
            source::AuditQuery {
                actor: f.alice,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(audit.items.len(), 3);
    assert!(
        audit
            .items
            .windows(2)
            .all(|pair| pair[0].revision < pair[1].revision)
    );
    let value = serde_json::to_value(&audit.items[0]).unwrap();
    assert!(value.get("actor").is_none());
    assert!(matches!(
        f.client
            .query::<source::ListSourceAudit>(
                target,
                None,
                source::AuditQuery {
                    actor: f.bob,
                    after: None
                }
            )
            .await,
        Err(Error::AccessDenied)
    ));
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unseen_sid_cannot_adopt_a_post_exchange_fence_or_reappear_after_restart() {
    let mut f = Fixture::new().await;
    let target = Address::Tenant(f.tenant);
    let mut pending = f.input(f.candidate().await);
    pending.evidence.sid = Some([81; 32]);
    f.write::<RevokeSource>(logout(
        &pending.candidate,
        LogoutTarget::Sid {
            sid: [81; 32],
            identity: None,
        },
        31,
    ))
    .await;
    // The sid was unknown at capture. Authority remains otherwise unchanged;
    // issuance must inspect the permanent session tombstone, never refresh it.
    assert!(
        f.client
            .query::<ValidateCandidate>(
                target,
                None,
                CandidateCheck {
                    actor: f.alice,
                    candidate: pending.candidate.clone()
                }
            )
            .await
            .unwrap()
            .output
    );
    assert!(matches!(
        f.client
            .command::<AuthorizeSession>(target, mutation_identity().unwrap(), pending.clone())
            .await,
        Err(Error::AccessDenied)
    ));
    assert!(
        f.client
            .query::<GetAuthorizationResult>(
                target,
                None,
                ResultQuery {
                    actor: f.alice,
                    account: f.alice,
                    request: pending.candidate.request
                }
            )
            .await
            .unwrap()
            .output
            .is_none()
    );
    f.restart().await;
    let mut repeated = f.input(f.candidate().await);
    repeated.evidence.sid = Some([81; 32]);
    assert!(matches!(
        f.client
            .command::<AuthorizeSession>(target, mutation_identity().unwrap(), repeated.clone())
            .await,
        Err(Error::AccessDenied)
    ));
    repeated.evidence.sid = Some([82; 32]);
    assert!(matches!(
        f.write::<AuthorizeSession>(repeated.clone()).await,
        Outcome::Applied(_)
    ));
    assert!(matches!(
        checked(&f, &repeated).await,
        Decision::Authorized { .. }
    ));
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_account_and_claims_keep_independent_authority_in_another_tenant() {
    use crate::cells::directory::{
        connections::{ClaimConnection, ClaimOutcome, ConnectionClaim},
        identities,
    };
    let mut f = Fixture::new().await;
    let first = f.input(f.candidate().await);
    let tenant = Uuid::now_v7();
    let connection = Uuid::now_v7();
    let target = Address::Tenant(tenant);
    f.client.initialize(target).await.unwrap();
    f.client
        .command::<Bootstrap>(
            target,
            mutation_identity().unwrap(),
            BootstrapInput {
                actor: f.alice,
                name: "Independent tenant".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        f.client
            .command::<ClaimConnection>(
                Address::Directory,
                mutation_identity().unwrap(),
                ConnectionClaim {
                    connection,
                    owner: Owner::Tenant { tenant }
                }
            )
            .await
            .unwrap()
            .output,
        ClaimOutcome::Created
    );
    let client = first.candidate.runtime.evidence.client.clone();
    f.client
        .command::<connections::SetDraft>(
            target,
            mutation_identity().unwrap(),
            connections::ChangeDraft {
                actor: f.alice,
                connection,
                expected_version: 0,
                name: "Same provider, separate owner".into(),
                client: client.clone(),
            },
        )
        .await
        .unwrap();
    let candidate = f
        .client
        .query::<connections::qualification::GetTestCandidate>(
            target,
            None,
            connections::DraftKey {
                actor: f.alice,
                connection,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let test = Uuid::now_v7();
    let connections::qualification::Outcome::Applied(tested) = f
        .client
        .command::<connections::qualification::RecordTest>(
            target,
            mutation_identity().unwrap(),
            connections::qualification::RecordTestInput {
                actor: f.alice,
                connection,
                expected_version: candidate.qualification_version,
                expected_draft_version: candidate.draft.version,
                expected_operator_version: candidate.operator_version,
                expected_operator_incarnation: candidate.operator_incarnation,
                test,
                evidence: super::fixture::evidence(client, connection),
                reason: "Independently qualify the second tenant".into(),
            },
        )
        .await
        .unwrap()
        .output
    else {
        panic!("Independent tenant test failed")
    };
    f.client
        .command::<connections::runtime::ApproveConnection>(
            target,
            mutation_identity().unwrap(),
            connections::runtime::ApproveInput {
                actor: f.alice,
                connection,
                expected_version: tested.version,
                expected_draft_version: 1,
                expected_operator_version: 1,
                expected_operator_incarnation: 1,
                test,
                reason: "Approve only the second tenant runtime".into(),
            },
        )
        .await
        .unwrap();
    f.client
        .command::<policy::SetPolicy>(
            target,
            mutation_identity().unwrap(),
            policy::SetPolicyInput {
                actor: f.alice,
                expected_version: 0,
                expected_operator_version: 1,
                expected_operator_incarnation: 1,
                max_auth_age_secs: 600,
                connections: vec![policy::ConnectionRule {
                    connection,
                    test,
                    requirement: AssuranceRequirement::SignedAuthentication,
                }],
                reason: "Independent tenant assurance approval".into(),
            },
        )
        .await
        .unwrap();
    let identities::Outcome::Applied(binding) = f
        .client
        .command::<identities::OperatorSetBinding>(
            Address::Directory,
            mutation_identity().unwrap(),
            identities::OperatorChange {
                actor: f.alice,
                connection_version: 1,
                account: f.alice,
                identity: identities::Identity {
                    connection,
                    identity: f.binding.identity.identity.clone(),
                },
                expected_version: 0,
                active: true,
                reason: "Explicitly map the same existing account in the other tenant".into(),
            },
        )
        .await
        .unwrap()
        .output
    else {
        panic!("Independent fixed binding failed")
    };
    assert_ne!(binding.id, f.binding.id);
    assert_eq!(binding.account, f.binding.account);
    let candidate = f
        .client
        .query::<GetSsoCandidate>(
            target,
            None,
            CandidateInput {
                actor: f.alice,
                request: first.candidate.request,
                authorization: Uuid::now_v7(),
                connection,
                parent: f.parent.clone(),
                binding,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let second = f.input(candidate);
    assert!(matches!(
        f.write::<AuthorizeSession>(first.clone()).await,
        Outcome::Applied(_)
    ));
    assert!(matches!(
        f.client
            .command::<AuthorizeSession>(target, mutation_identity().unwrap(), second.clone())
            .await
            .unwrap()
            .output,
        Outcome::Applied(_)
    ));
    let directory = f
        .client
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    f.write::<RevokeSource>(logout(
        &first.candidate,
        LogoutTarget::Subject {
            identity: f.binding.identity.identity.clone(),
        },
        41,
    ))
    .await;
    assert_eq!(checked(&f, &first).await, Decision::SsoRequired);
    assert!(matches!(
        f.client
            .query::<CheckSessionAuthorization>(
                target,
                None,
                SessionAuthorization {
                    actor: f.alice,
                    parent: f.parent.clone(),
                    authorization: second.candidate.authorization,
                }
            )
            .await
            .unwrap()
            .output,
        Decision::Authorized { .. }
    ));
    assert!(
        f.client
            .query::<source::ListSourceAudit>(
                target,
                None,
                source::AuditQuery {
                    actor: f.alice,
                    after: None
                }
            )
            .await
            .unwrap()
            .output
            .items
            .is_empty()
    );
    assert_eq!(
        f.client
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        directory
    );
    assert!(
        f.client
            .query::<connections::runtime::GetRuntime>(Address::Tenant(f.tenant), None, connection)
            .await
            .unwrap()
            .output
            .is_none()
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn completed_logout_reverified_after_runtime_reapproval_cannot_revoke_new_proof() {
    let mut f = Fixture::new().await;
    let target = Address::Tenant(f.tenant);
    let candidate = f.candidate().await;
    let original = logout(
        &candidate,
        LogoutTarget::Subject {
            identity: f.binding.identity.identity.clone(),
        },
        51,
    );
    let completed = f.write::<RevokeSource>(original.clone()).await;
    let state = f.lifecycle().await;
    let connections::runtime::Outcome::Applied(stopped) = f
        .write::<connections::runtime::DisableConnection>(connections::runtime::DisableInput {
            actor: f.alice,
            connection: f.connection,
            expected_version: state.version,
            expected_operator_version: 1,
            expected_operator_incarnation: 1,
            reason: "Stop and explicitly reapprove the same registration".into(),
        })
        .await
    else {
        panic!("Runtime did not stop")
    };
    f.write::<connections::runtime::ApproveConnection>(connections::runtime::ApproveInput {
        actor: f.alice,
        connection: f.connection,
        expected_version: stopped.version,
        expected_draft_version: 1,
        expected_operator_version: 1,
        expected_operator_incarnation: 1,
        test: state.active.unwrap(),
        reason: "Explicitly reapprove the same earned test".into(),
    })
    .await;
    let fresh = f.input(f.candidate().await);
    assert_ne!(
        fresh.candidate.runtime.generation,
        candidate.runtime.generation
    );
    assert!(matches!(
        f.write::<AuthorizeSession>(fresh.clone()).await,
        Outcome::Applied(_)
    ));
    let mut reverified = original.clone();
    reverified.expected_runtime = fresh.candidate.runtime.digest().unwrap();
    assert!(matches!(
        f.client
            .command::<RevokeSource>(target, mutation_identity().unwrap(), original)
            .await,
        Err(Error::AccessDenied)
    ));
    assert_eq!(f.write::<RevokeSource>(reverified).await, completed);
    assert!(matches!(
        checked(&f, &fresh).await,
        Decision::Authorized { .. }
    ));
    assert_eq!(
        f.client
            .query::<source::ListSourceAudit>(
                target,
                None,
                source::AuditQuery {
                    actor: f.alice,
                    after: None
                }
            )
            .await
            .unwrap()
            .output
            .items
            .len(),
        1
    );
    f.close().await;
}
