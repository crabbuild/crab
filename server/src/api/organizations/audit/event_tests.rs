use super::*;
use crate::catalog::{MembershipActor, membership_changes::ProvisioningInitiator};

#[test]
fn system_invitation_expiry_is_not_an_offline_operator() {
    let recipient = Uuid::now_v7();
    for actor in [None, Some(Uuid::now_v7())] {
        let raw = RawEvent::from(organization::Event {
            revision: 8,
            actor,
            created_at_ms: 42,
            action: organization::Action::Invitation {
                recipient,
                role: organization::Role::Member,
                version: 2,
                state: organization::InvitationState::Expired,
                reinstates: false,
            },
        });
        assert_eq!(raw.event.actor, actor);
        assert!(!raw.event.operator && raw.identity.is_none());
        assert_eq!(raw.event.action, AuditAction::OrganizationInvitation);
        assert_eq!(raw.event.account, Some(recipient));
    }
}

#[test]
fn provisioning_fork_only_audit_has_source_facts_without_human_or_operator_identity() {
    let source = ProvisioningInitiator {
        issuer: "https://private-issuer.fixture.invalid".into(),
        group: Uuid::now_v7(),
        generation: Uuid::now_v7(),
        projection_revision: 7,
    };
    let raw = RawEvent::from(audit::Entry {
        position: audit::Position {
            revision: 12,
            id: Uuid::now_v7(),
        },
        previous: None,
        action: audit::Action::MemberGrantsRevoked,
        repository: None,
        outside_grants: Some(audit::OutsideGrantChange {
            collaborators: 1,
            repositories: 0,
            grants: 0,
        }),
        initiator: MembershipInitiator::Provisioning(source.clone()),
        retired_forks: 1,
        occurred_at_ms: 1,
        lifecycle: Vec::new(),
    });
    let expected = format!(
        "Provisioning group {} / {} revision 7 · 1 personal forks retired · Direct grants revoked · 0 grants · 0 repositories",
        source.group, source.generation
    );
    assert!(raw.identity.is_none() && raw.event.actor.is_none() && !raw.event.operator);
    assert_eq!(raw.event.action, AuditAction::OrganizationMembership);
    assert_eq!(raw.event.detail.as_deref(), Some(expected.as_str()));
    assert!(
        !serde_json::to_string(&raw.event)
            .unwrap()
            .contains(&source.issuer)
    );
}

#[test]
fn human_catalog_audit_keeps_existing_account_and_offline_operator_attribution() {
    for issuer in ["https://issuer.fixture.invalid", "urn:crab:local"] {
        let raw = RawEvent::from(audit::Entry {
            position: audit::Position {
                revision: 1,
                id: Uuid::now_v7(),
            },
            previous: None,
            action: audit::Action::AccessChanged,
            repository: None,
            outside_grants: None,
            initiator: MembershipInitiator::Human(MembershipActor {
                issuer: issuer.into(),
                subject: "owner".into(),
            }),
            retired_forks: 0,
            occurred_at_ms: 1,
            lifecycle: Vec::new(),
        });
        assert_eq!(raw.event.operator, issuer == "urn:crab:local");
        assert_eq!(
            raw.identity,
            (issuer != "urn:crab:local").then(|| IdentityKey {
                issuer: issuer.into(),
                subject: "owner".into()
            })
        );
    }
}
