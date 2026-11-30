use super::{
    super::*,
    fixture::{Fixture, evidence},
};
use crate::{app::mutation_identity, cells::Address};

async fn snapshot(f: &Fixture) -> Option<RuntimeSnapshot> {
    f.client
        .query::<connections::runtime::GetRuntime>(Address::Tenant(f.tenant), None, f.connection)
        .await
        .unwrap()
        .output
}

async fn valid(f: &Fixture, candidate: &SsoCandidate) -> bool {
    f.client
        .query::<ValidateCandidate>(
            Address::Tenant(f.tenant),
            None,
            CandidateCheck {
                actor: f.alice,
                candidate: candidate.clone(),
            },
        )
        .await
        .unwrap()
        .output
}

fn approve(
    f: &Fixture,
    receipt: &connections::qualification::TestReceipt,
    version: u64,
) -> connections::runtime::ApproveInput {
    connections::runtime::ApproveInput {
        actor: f.alice,
        connection: f.connection,
        expected_version: version,
        expected_draft_version: receipt.draft.version,
        expected_operator_version: 1,
        expected_operator_incarnation: 1,
        test: receipt.id,
        reason: "Explicitly approve the newly earned SSO receipt".into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cosmetic_edits_and_retesting_preserve_active_authority_until_explicit_approval_and_policy_change()
 {
    let mut f = Fixture::new().await;
    let old = snapshot(&f).await.unwrap();
    let captured = f.candidate().await;
    let pending_test = f
        .client
        .query::<connections::qualification::GetTestCandidate>(
            Address::Tenant(f.tenant),
            None,
            connections::DraftKey {
                actor: f.alice,
                connection: f.connection,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(matches!(
        f.write::<connections::SetDraft>(connections::ChangeDraft {
            actor: f.alice,
            connection: f.connection,
            expected_version: pending_test.draft.version,
            name: "Renamed SSO display".into(),
            client: pending_test.draft.client.clone(),
        })
        .await,
        Change::Applied(_)
    ));
    assert_eq!(snapshot(&f).await, Some(old.clone()));
    assert!(valid(&f, &captured).await);
    let rejected = f
        .write::<connections::qualification::RecordTest>(
            connections::qualification::RecordTestInput {
                actor: f.alice,
                connection: f.connection,
                expected_version: pending_test.qualification_version,
                expected_draft_version: pending_test.draft.version,
                expected_operator_version: pending_test.operator_version,
                expected_operator_incarnation: pending_test.operator_incarnation,
                test: Uuid::now_v7(),
                evidence: evidence(pending_test.draft.client, f.connection),
                reason: "Do not complete a test captured before the rename".into(),
            },
        )
        .await;
    assert_eq!(rejected, connections::qualification::Outcome::Conflict);
    let receipt = f.record_test().await;
    let tested = f.lifecycle().await;
    assert_eq!(
        (tested.tested, tested.active),
        (Some(receipt.id), Some(old.test))
    );
    assert_eq!(snapshot(&f).await, Some(old));
    assert!(valid(&f, &captured).await);
    assert!(matches!(
        f.write::<connections::runtime::ApproveConnection>(approve(&f, &receipt, tested.version))
            .await,
        connections::runtime::Outcome::Applied(_)
    ));
    let approved = snapshot(&f).await.unwrap();
    assert_eq!(approved.test, receipt.id);
    assert_eq!(approved.generation, captured.runtime.generation + 1);
    assert!(!valid(&f, &captured).await);
    let unavailable = f
        .client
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
            },
        )
        .await
        .unwrap()
        .output;
    assert!(
        unavailable.is_none(),
        "an old policy must not approve a new test implicitly"
    );
    let policy = f.policy().await;
    assert!(matches!(
        f.write::<policy::SetPolicy>(policy::SetPolicyInput {
            actor: f.alice,
            expected_version: policy.revision,
            expected_operator_version: 1,
            expected_operator_incarnation: 1,
            max_auth_age_secs: policy.max_auth_age_secs,
            connections: vec![policy::ConnectionRule {
                connection: f.connection,
                test: receipt.id,
                requirement: AssuranceRequirement::SignedAuthentication,
            }],
            reason: "Explicit policy approval for the replacement test".into(),
        })
        .await,
        Change::Applied(_)
    ));
    assert_eq!(f.candidate().await.runtime, approved);
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn disabling_sso_fences_captured_candidates_and_cannot_be_undone_by_old_approval_receipts() {
    let mut f = Fixture::new().await;
    let receipt = f.record_test().await;
    let state = f.lifecycle().await;
    let input = approve(&f, &receipt, state.version);
    let request = mutation_identity().unwrap();
    let approved = f
        .client
        .command::<connections::runtime::ApproveConnection>(
            Address::Tenant(f.tenant),
            request,
            input.clone(),
        )
        .await
        .unwrap();
    let policy = f.policy().await;
    assert!(matches!(
        f.write::<policy::SetPolicy>(policy::SetPolicyInput {
            actor: f.alice,
            expected_version: policy.revision,
            expected_operator_version: 1,
            expected_operator_incarnation: 1,
            max_auth_age_secs: policy.max_auth_age_secs,
            connections: vec![policy::ConnectionRule {
                connection: f.connection,
                test: receipt.id,
                requirement: AssuranceRequirement::SignedAuthentication,
            }],
            reason: "Approve the new test before capturing SSO".into(),
        })
        .await,
        Change::Applied(_)
    ));
    let captured = f.candidate().await;
    let current = f.lifecycle().await;
    let connections::runtime::Outcome::Applied(disabled) = f
        .write::<connections::runtime::DisableConnection>(connections::runtime::DisableInput {
            actor: f.alice,
            connection: f.connection,
            expected_version: current.version,
            expected_operator_version: 1,
            expected_operator_incarnation: 1,
            reason: "Stop captured SSO authority".into(),
        })
        .await
    else {
        panic!("SSO disable was not applied")
    };
    assert_eq!(
        (disabled.generation, disabled.active, disabled.tested),
        (current.generation + 1, None, Some(receipt.id))
    );
    assert!(snapshot(&f).await.is_none());
    assert!(!valid(&f, &captured).await);
    // Recovering the historical transport answer must never repeat its effect.
    // A successful old response is only a fact; current runtime remains disabled.
    let replay = f
        .client
        .command::<connections::runtime::ApproveConnection>(
            Address::Tenant(f.tenant),
            request,
            input.clone(),
        )
        .await
        .unwrap();
    assert_eq!(replay, approved);
    assert_eq!(
        f.write::<connections::runtime::ApproveConnection>(input)
            .await,
        connections::runtime::Outcome::Conflict
    );
    assert_eq!(f.lifecycle().await, disabled);
    assert!(snapshot(&f).await.is_none());
    assert!(!valid(&f, &captured).await);
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn changing_client_identity_clears_active_and_tested_without_rewriting_earned_evidence() {
    let mut f = Fixture::new().await;
    let captured = f.candidate().await;
    let previous = f.lifecycle().await;
    let test = previous.active.unwrap();
    let historical = f
        .client
        .query::<connections::qualification::GetTestReceipt>(
            Address::Tenant(f.tenant),
            None,
            connections::qualification::TestKey {
                actor: f.alice,
                connection: f.connection,
                test,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let bytes = serde_json::to_vec(&historical).unwrap();
    let mut client = historical.draft.client.clone();
    let crate::auth::connections::ClientConfig::Oidc { client_id, .. } = &mut client else {
        panic!("expected OIDC")
    };
    *client_id = "replacement-client".into();
    assert!(matches!(
        f.write::<connections::SetDraft>(connections::ChangeDraft {
            actor: f.alice,
            connection: f.connection,
            expected_version: historical.draft.version,
            name: historical.draft.name.clone(),
            client,
        })
        .await,
        Change::Applied(_)
    ));
    let changed = f.lifecycle().await;
    assert_eq!(
        (
            changed.version,
            changed.generation,
            changed.active,
            changed.tested
        ),
        (previous.version + 1, previous.generation + 1, None, None)
    );
    assert!(snapshot(&f).await.is_none());
    assert!(!valid(&f, &captured).await);
    let retained = f
        .client
        .query::<connections::qualification::GetTestReceipt>(
            Address::Tenant(f.tenant),
            None,
            connections::qualification::TestKey {
                actor: f.alice,
                connection: f.connection,
                test,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(serde_json::to_vec(&retained).unwrap(), bytes);
    assert_eq!(
        f.write::<connections::runtime::ApproveConnection>(approve(&f, &retained, changed.version))
            .await,
        connections::runtime::Outcome::Conflict
    );
    assert_eq!(f.lifecycle().await, changed);
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reapproved_administrators_cannot_replay_approval_or_policy_under_old_incarnation_pins() {
    let mut f = Fixture::new().await;
    let test = f.record_test().await;
    let state = f.lifecycle().await;
    let input = approve(&f, &test, state.version);
    let request = mutation_identity().unwrap();
    assert!(matches!(
        f.client
            .command::<connections::runtime::ApproveConnection>(
                Address::Tenant(f.tenant),
                request,
                input.clone(),
            )
            .await
            .unwrap()
            .output,
        connections::runtime::Outcome::Applied(_)
    ));
    let policy = f.policy().await;
    let change = policy::SetPolicyInput {
        actor: f.alice,
        expected_version: policy.revision,
        expected_operator_version: 1,
        expected_operator_incarnation: 1,
        max_auth_age_secs: 300,
        connections: vec![policy::ConnectionRule {
            connection: f.connection,
            test: test.id,
            requirement: AssuranceRequirement::SignedAuthentication,
        }],
        reason: "Audit a shorter SSO age window".into(),
    };
    let policy_request = mutation_identity().unwrap();
    assert!(matches!(
        f.client
            .command::<policy::SetPolicy>(Address::Tenant(f.tenant), policy_request, change.clone())
            .await
            .unwrap()
            .output,
        Change::Applied(_)
    ));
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
    for (version, active) in [(1, false), (2, true)] {
        assert!(matches!(
            f.write::<SetAccount>(AccountChange {
                actor: f.bob,
                account: f.alice,
                expected_version: version,
                active,
                administrator: active
            })
            .await,
            Change::Applied(_)
        ));
    }
    let before = f.lifecycle().await;
    let policy_before = f.policy().await;
    assert!(matches!(
        f.client
            .command::<connections::runtime::ApproveConnection>(
                Address::Tenant(f.tenant),
                request,
                input
            )
            .await,
        Err(Error::AccessDenied)
    ));
    assert!(matches!(
        f.client
            .command::<policy::SetPolicy>(Address::Tenant(f.tenant), policy_request, change)
            .await,
        Err(Error::AccessDenied)
    ));
    assert_eq!(f.lifecycle().await, before);
    assert_eq!(f.policy().await, policy_before);
    f.close().await;
}
