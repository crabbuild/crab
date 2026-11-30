use super::{super::*, fixture::Fixture};
use crate::{
    app::mutation_identity,
    cells::{
        Address,
        directory::{GetDirectoryRevision, identities},
    },
};
use authorizations::{
    AuthorizeSession, AuthorizeSessionInput, CheckSessionAuthorization, Decision,
    GetAuthorizationResult, Outcome, ResultQuery, RevokeAuthorization, RevokeAuthorizationInput,
    SessionAuthorization,
};

async fn checked(f: &Fixture, input: &AuthorizeSessionInput) -> Decision {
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
async fn validate(f: &Fixture, candidate: &SsoCandidate) -> bool {
    f.client
        .query::<ValidateCandidate>(
            Address::Tenant(f.tenant),
            None,
            CandidateCheck {
                actor: candidate.parent.account,
                candidate: candidate.clone(),
            },
        )
        .await
        .unwrap()
        .output
}

#[tokio::test(flavor = "multi_thread")]
async fn captured_clock_and_exact_authorization_survive_restart_without_session_adoption() {
    let mut f = Fixture::new().await;
    let target = Address::Tenant(f.tenant);
    let candidate = f.candidate().await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert!(validate(&f, &candidate).await);
    assert!(f.candidate().await.requested_at > candidate.requested_at);
    let input = f.input(candidate);
    let directory_revision = f
        .client
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    let identity = mutation_identity().unwrap();
    let committed = f
        .client
        .command::<AuthorizeSession>(target, identity, input.clone())
        .await
        .unwrap();
    let Outcome::Applied(summary) = &committed.output else {
        panic!("SSO authorization was not issued")
    };
    assert_eq!(
        summary.expires_at,
        input
            .candidate
            .parent
            .expires_at
            .min(input.evidence.expires_at)
            .min(input.evidence.auth_time + input.candidate.policy.max_auth_age_secs)
    );
    assert!(validate(&f, &input.candidate).await);
    assert!(
        matches!(checked(&f, &input).await, Decision::Authorized { authorization, .. } if authorization == summary.id)
    );
    let mut other_parent = input.candidate.parent.clone();
    other_parent.key = [31; 32];
    other_parent.digest = [32; 32];
    assert_eq!(
        f.client
            .query::<CheckSessionAuthorization>(
                target,
                None,
                SessionAuthorization {
                    actor: f.alice,
                    parent: other_parent,
                    authorization: summary.id,
                }
            )
            .await
            .unwrap()
            .output,
        Decision::SsoRequired
    );
    let before = f
        .client
        .query::<Get>(target, None, Caller { actor: f.alice })
        .await
        .unwrap()
        .output;
    f.restart().await;
    assert_eq!(
        f.client
            .command::<AuthorizeSession>(target, identity, input.clone())
            .await
            .unwrap(),
        committed
    );
    assert_eq!(
        f.write::<AuthorizeSession>(input.clone()).await,
        committed.output
    );
    assert_eq!(
        f.client
            .query::<Get>(target, None, Caller { actor: f.alice })
            .await
            .unwrap()
            .output,
        before
    );
    assert_eq!(
        f.client
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        directory_revision
    );
    let result = f
        .client
        .query::<GetAuthorizationResult>(
            target,
            None,
            ResultQuery {
                actor: f.alice,
                account: f.alice,
                request: input.candidate.request,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(&result, summary);
    let bytes = serde_json::to_value(result).unwrap();
    for private in ["parent", "binding", "proof", "evidence", "sid", "candidate"] {
        assert!(bytes.get(private).is_none(), "{private}");
    }
    let mut altered = input.clone();
    altered.proof = [44; 32];
    assert!(matches!(
        f.client
            .command::<AuthorizeSession>(target, mutation_identity().unwrap(), altered)
            .await,
        Err(Error::RequestConflict)
    ));
    assert_eq!(
        f.client
            .query::<Get>(target, None, Caller { actor: f.alice })
            .await
            .unwrap()
            .output,
        before
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn superseded_and_revoked_authorizations_cannot_replay_but_owned_results_remain_facts() {
    let mut f = Fixture::new().await;
    let target = Address::Tenant(f.tenant);
    let first = f.input(f.candidate().await);
    let first_request = mutation_identity().unwrap();
    f.client
        .command::<AuthorizeSession>(target, first_request, first.clone())
        .await
        .unwrap();
    let second = f.input(f.candidate().await);
    let second_request = mutation_identity().unwrap();
    let issued = f
        .client
        .command::<AuthorizeSession>(target, second_request, second.clone())
        .await
        .unwrap();
    assert!(matches!(issued.output, Outcome::Applied(ref summary) if summary.revision == 2));
    assert_eq!(checked(&f, &first).await, Decision::SsoRequired);
    assert!(matches!(
        checked(&f, &second).await,
        Decision::Authorized { .. }
    ));
    assert!(matches!(
        f.client
            .command::<AuthorizeSession>(target, first_request, first.clone())
            .await,
        Err(Error::AccessDenied)
    ));
    let revoke = RevokeAuthorizationInput {
        actor: f.alice,
        authorization: second.candidate.authorization,
        expected_version: 1,
        reason: "Remove only this browser's tenant proof".into(),
    };
    let revoke_request = mutation_identity().unwrap();
    let revoked = f
        .client
        .command::<RevokeAuthorization>(target, revoke_request, revoke.clone())
        .await
        .unwrap();
    assert!(
        matches!(revoked.output, Change::Applied(ref state) if state.revoked && state.revision == 2)
    );
    assert_eq!(
        f.client
            .command::<RevokeAuthorization>(target, revoke_request, revoke.clone())
            .await
            .unwrap(),
        revoked
    );
    assert_eq!(f.write::<RevokeAuthorization>(revoke).await, revoked.output);
    assert_eq!(checked(&f, &second).await, Decision::SsoRequired);
    assert!(matches!(
        f.client
            .command::<AuthorizeSession>(target, second_request, second.clone())
            .await,
        Err(Error::AccessDenied)
    ));
    assert!(
        f.client
            .query::<GetEligibility>(target, None, Caller { actor: f.alice })
            .await
            .unwrap()
            .output
    );
    let summary = f
        .client
        .query::<GetAuthorizationResult>(
            target,
            None,
            ResultQuery {
                actor: f.alice,
                account: f.alice,
                request: second.candidate.request,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(summary.revoked);
    assert_eq!(summary.revocation_revision, 2);
    assert!(matches!(
        f.client
            .query::<GetAuthorizationResult>(
                target,
                None,
                ResultQuery {
                    actor: f.bob,
                    account: f.alice,
                    request: second.candidate.request
                }
            )
            .await,
        Err(Error::AccessDenied)
    ));
    let fresh = f.input(f.candidate().await);
    assert!(matches!(
        f.write::<AuthorizeSession>(fresh.clone()).await,
        Outcome::Applied(_)
    ));
    assert!(matches!(
        checked(&f, &fresh).await,
        Decision::Authorized { .. }
    ));
    assert_eq!(checked(&f, &second).await, Decision::SsoRequired);
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fixed_account_and_request_scope_do_not_borrow_matching_claims_or_another_session() {
    let mut f = Fixture::new().await;
    let target = Address::Tenant(f.tenant);
    let first = f.input(f.candidate().await);
    f.write::<AuthorizeSession>(first.clone()).await;
    let mut wrong_parent = first.clone();
    wrong_parent.candidate.parent.account = f.bob;
    wrong_parent.actor = f.bob;
    assert!(
        f.client
            .command::<AuthorizeSession>(target, mutation_identity().unwrap(), wrong_parent)
            .await
            .is_err()
    );
    let platform_connection = f.parent.identity.connection.connection;
    let platform = f
        .client
        .query::<crate::cells::directory::connections::platform::lifecycle::GetRuntime>(
            Address::Directory,
            None,
            platform_connection,
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let bob_binding = f
        .client
        .query::<identities::LookupIdentity>(
            Address::Directory,
            None,
            identities::Identity {
                connection: platform_connection,
                identity: IdentityKey {
                    issuer: platform.evidence.client.issuer().into(),
                    subject: "bob".into(),
                },
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let change = identities::OperatorChange {
        actor: f.alice,
        connection_version: 1,
        account: f.bob,
        identity: identities::Identity {
            connection: f.connection,
            identity: IdentityKey {
                issuer: f.binding.identity.identity.issuer.clone(),
                subject: "bob-at-work".into(),
            },
        },
        expected_version: 0,
        active: true,
        reason: "Explicitly bind the second existing account".into(),
    };
    let identities::Outcome::Applied(binding) = f
        .client
        .command::<identities::OperatorSetBinding>(
            Address::Directory,
            mutation_identity().unwrap(),
            change,
        )
        .await
        .unwrap()
        .output
    else {
        panic!("Bob's binding was not created")
    };
    let mut parent = f.parent.clone();
    parent.account = f.bob;
    parent.key = [61; 32];
    parent.digest = [62; 32];
    parent.identity =
        IdentityContext::new(&platform, f.parent.identity.source.clone(), &bob_binding).unwrap();
    let bob = f
        .client
        .query::<GetSsoCandidate>(
            target,
            None,
            CandidateInput {
                actor: f.bob,
                request: first.candidate.request,
                authorization: Uuid::now_v7(),
                connection: f.connection,
                parent,
                binding,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let input = AuthorizeSessionInput {
        actor: f.bob,
        candidate: bob,
        evidence: first.evidence.clone(),
        proof: [71; 32],
    };
    assert!(matches!(
        f.write::<AuthorizeSession>(input.clone()).await,
        Outcome::Applied(_)
    ));
    assert!(matches!(
        checked(&f, &input).await,
        Decision::Authorized { .. }
    ));
    assert!(matches!(
        checked(&f, &first).await,
        Decision::Authorized { .. }
    ));
    let own = f
        .client
        .query::<GetAuthorizationResult>(
            target,
            None,
            ResultQuery {
                actor: f.bob,
                account: f.bob,
                request: first.candidate.request,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(own.id, input.candidate.authorization);
    assert_ne!(own.id, first.candidate.authorization);
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_current_proof_also_fences_its_captured_pending_successor() {
    let mut f = Fixture::new().await;
    let target = Address::Tenant(f.tenant);
    let current = f.input(f.candidate().await);
    let transport = mutation_identity().unwrap();
    f.client
        .command::<AuthorizeSession>(target, transport, current.clone())
        .await
        .unwrap();
    let pending = f.input(f.candidate().await);
    let pending_transport = mutation_identity().unwrap();
    assert_eq!(pending.candidate.authorization_revision, 1);
    f.write::<RevokeAuthorization>(RevokeAuthorizationInput {
        actor: f.alice,
        authorization: current.candidate.authorization,
        expected_version: 1,
        reason: "Cancel this proof and all work captured under its pointer".into(),
    })
    .await;
    assert!(!validate(&f, &pending.candidate).await);
    for _ in 0..2 {
        assert!(matches!(
            f.client
                .command::<AuthorizeSession>(target, pending_transport, pending.clone())
                .await,
            Err(Error::AccessDenied)
        ));
    }
    assert!(matches!(
        f.client
            .command::<AuthorizeSession>(target, transport, current.clone())
            .await,
        Err(Error::AccessDenied)
    ));
    let fresh = f.input(f.candidate().await);
    assert_eq!(fresh.candidate.authorization_revision, 2);
    assert!(
        matches!(f.write::<AuthorizeSession>(fresh.clone()).await, Outcome::Applied(ref summary) if summary.revision == 3)
    );
    assert!(matches!(
        checked(&f, &fresh).await,
        Decision::Authorized { .. }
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
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_a_superseded_proof_preserves_the_current_and_its_pending_successor() {
    let mut f = Fixture::new().await;
    let first = f.input(f.candidate().await);
    f.write::<AuthorizeSession>(first.clone()).await;
    let second = f.input(f.candidate().await);
    f.write::<AuthorizeSession>(second.clone()).await;
    let pending = f.input(f.candidate().await);
    assert_eq!(pending.candidate.authorization_revision, 2);
    f.write::<RevokeAuthorization>(RevokeAuthorizationInput {
        actor: f.alice,
        authorization: first.candidate.authorization,
        expected_version: 1,
        reason: "Retire only the superseded proof".into(),
    })
    .await;
    assert!(matches!(
        checked(&f, &second).await,
        Decision::Authorized { .. }
    ));
    assert!(validate(&f, &pending.candidate).await);
    assert!(
        matches!(f.write::<AuthorizeSession>(pending.clone()).await, Outcome::Applied(ref summary) if summary.revision == 3)
    );
    assert!(matches!(
        checked(&f, &pending).await,
        Decision::Authorized { .. }
    ));
    f.close().await;
}
