use super::*;
use crate::{
    catalog::membership_changes::{NativeAuthorityCommand, NativeAuthorityEdit},
    cells::organization::{ChangeMember, GetMember, MemberChange},
};

async fn member(f: &Fixture) -> Member {
    f.server
        .cells()
        .unwrap()
        .query::<GetMember>(
            Address::Organization(f.organization),
            None,
            MemberKey {
                actor: f.owner,
                member: f.person,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn authority_marker_recovers_member_commit_and_permanent_ack_after_restart() {
    let mut f = Fixture::new().await;
    let first = MemberChange {
        request_id: Uuid::now_v7(),
        actor: f.owner,
        member: f.person,
        version: 1,
        role: Some(Role::Owner),
    };
    let edit = NativeAuthorityEdit {
        organization: f.organization,
        command: NativeAuthorityCommand::Member(first.clone()),
    };
    let revision = f.catalog.load().await.unwrap().0.version;
    f.catalog
        .prepare_native_authority(
            f.organization,
            revision,
            edit.clone(),
            &f.server.cancellation,
        )
        .await
        .unwrap();
    let original = f.write::<ChangeMember>(first.clone()).await;
    let pending_after_ack = f
        .catalog
        .load()
        .await
        .unwrap()
        .0
        .pending_membership_changes
        .contains_key(&f.organization);
    f.restart().await;
    recover(&f.server, f.organization).await.unwrap();
    let after_recovery = member(&f).await;
    let next = MemberChange {
        request_id: Uuid::now_v7(),
        actor: f.owner,
        member: f.person,
        version: after_recovery.version,
        role: Some(Role::Member),
    };
    let second = NativeAuthorityEdit {
        organization: f.organization,
        command: NativeAuthorityCommand::Member(next.clone()),
    };
    let revision = f.catalog.load().await.unwrap().0.version;
    f.catalog
        .prepare_native_authority(
            f.organization,
            revision,
            second.clone(),
            &f.server.cancellation,
        )
        .await
        .unwrap();
    super::super::native_authority::finish(&f.server, &second)
        .await
        .unwrap();
    let before_replay = member(&f).await;
    let replay = f.write::<ChangeMember>(first).await;
    let after_replay = member(&f).await;
    let settled = !f
        .catalog
        .load()
        .await
        .unwrap()
        .0
        .pending_membership_changes
        .contains_key(&f.organization);
    f.close().await;
    assert!(pending_after_ack && settled);
    assert_eq!(original, replay);
    assert_eq!(after_recovery.role, Role::Owner);
    assert_eq!(before_replay.role, Role::Member);
    assert_eq!(before_replay, after_replay);
}

#[tokio::test(flavor = "multi_thread")]
async fn authority_recovery_can_settle_an_owners_committed_self_demotion() {
    let mut f = Fixture::new().await;
    let person = member(&f).await;
    f.write::<ChangeMember>(MemberChange {
        request_id: Uuid::now_v7(),
        actor: f.owner,
        member: person.actor,
        version: person.version,
        role: Some(Role::Owner),
    })
    .await;
    let request = MemberChange {
        request_id: Uuid::now_v7(),
        actor: f.owner,
        member: f.owner,
        version: 1,
        role: Some(Role::Member),
    };
    let edit = NativeAuthorityEdit {
        organization: f.organization,
        command: NativeAuthorityCommand::Member(request.clone()),
    };
    let revision = f.catalog.load().await.unwrap().0.version;
    f.catalog
        .prepare_native_authority(f.organization, revision, edit, &f.server.cancellation)
        .await
        .unwrap();
    assert!(matches!(
        f.write::<ChangeMember>(request).await,
        ChangeOutcome::Applied(Member {
            role: Role::Member,
            ..
        })
    ));
    f.restart().await;
    recover(&f.server, f.organization).await.unwrap();
    let settled = !f
        .catalog
        .load()
        .await
        .unwrap()
        .0
        .pending_membership_changes
        .contains_key(&f.organization);
    let demoted = f
        .server
        .cells()
        .unwrap()
        .query::<GetMember>(
            Address::Organization(f.organization),
            None,
            MemberKey {
                actor: person.actor,
                member: f.owner,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    f.close().await;
    assert!(settled);
    assert_eq!((demoted.role, demoted.version), (Role::Member, 2));
}

#[tokio::test(flavor = "multi_thread")]
async fn invitation_marker_recovers_long_subject_first_join_and_team_only_reinstatement() {
    use crate::cells::organization::teams;
    let mut f = Fixture::new().await;
    let person = f
        .server
        .cells()
        .unwrap()
        .command::<RegisterAccounts>(
            Address::Directory,
            app::mutation_identity().unwrap(),
            vec![IdentityKey {
                issuer: Fixture::identity("owner").issuer,
                subject: "s".repeat(1024),
            }],
        )
        .await
        .unwrap()
        .output[0];
    let mut version = 0;
    let mut invite_version = 0;
    let team = Uuid::now_v7();
    for reinstate in [false, true] {
        let ChangeOutcome::Applied(offer) = f
            .write::<Invite>(InviteInput {
                actor: f.owner,
                recipient: person,
                role: Role::Member,
                version: invite_version,
                reinstate_version: reinstate.then_some(version),
            })
            .await
        else {
            panic!("invitation missing")
        };
        let decision = Decision {
            actor: person,
            version: offer.version,
            accept: true,
        };
        let edit = NativeAuthorityEdit {
            organization: f.organization,
            command: NativeAuthorityCommand::Invitation {
                decision: decision.clone(),
                member_version: version,
                reinstates: reinstate,
            },
        };
        let document = f.catalog.load().await.unwrap().0;
        assert!(document.former_grants(f.organization, person).is_none());
        f.catalog
            .prepare_native_authority(
                f.organization,
                document.version,
                edit,
                &f.server.cancellation,
            )
            .await
            .unwrap();
        // Ignore the committed native response before Finish. Recovery uses the
        // exact versioned offer without constructing a human archive identity.
        let applied = f.write::<DecideInvitation>(decision).await;
        assert!(matches!(applied, ChangeOutcome::Applied(_)));
        f.restart().await;
        recover(&f.server, f.organization).await.unwrap();
        let accepted = invitation_view(
            &f.server.cells().unwrap(),
            Address::Organization(f.organization),
            person,
        )
        .await
        .unwrap()
        .and_then(|view| view.invitation)
        .unwrap();
        assert_eq!(accepted.state, InvitationState::Accepted);
        assert_eq!(accepted.version, offer.version + 1);
        version += 1;
        if !reinstate {
            let outcome = f
                .write::<teams::Change>(teams::Request {
                    actor: f.owner,
                    request_id: team,
                    command: teams::Command::Create {
                        name: "Restored".into(),
                        description: String::new(),
                        visibility: teams::Visibility::Closed,
                        parent: None,
                    },
                })
                .await;
            assert_eq!(outcome, teams::Outcome::Applied { id: team });
            let outcome = f
                .write::<teams::Change>(teams::Request {
                    actor: f.owner,
                    request_id: Uuid::now_v7(),
                    command: teams::Command::Member {
                        team,
                        member: person,
                        version: 0,
                        role: Some(teams::Role::Member),
                    },
                })
                .await;
            assert_eq!(outcome, teams::Outcome::Applied { id: team });
            let removed = f
                .write::<FinalizeDeparture>(Departure {
                    owner: f.owner,
                    members: vec![DepartureMember {
                        actor: person,
                        version,
                    }],
                    mode: DepartureMode::Remove,
                })
                .await;
            assert!(matches!(removed, ChangeOutcome::Applied(_)));
            version += 1;
            invite_version = accepted.version;
        }
    }
    let restored = f
        .server
        .cells()
        .unwrap()
        .query::<teams::GetMembership>(
            Address::Organization(f.organization),
            None,
            teams::MemberKey {
                actor: f.owner,
                team,
                member: person,
            },
        )
        .await
        .unwrap()
        .output;
    let document = f.catalog.load().await.unwrap().0;
    let pending = document
        .pending_membership_changes
        .contains_key(&f.organization);
    f.close().await;
    assert_eq!(restored.role, Some(teams::Role::Member));
    assert!(!pending);
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_admitted_invitation_closes_permanently_before_catalog_finish() {
    use crate::{
        cells::organization::{ActivityQuery, ListActivity, teams},
        tests::organization_sources::{InvitationDeadline, SetInvitationDeadline},
    };
    let f = Fixture::new().await;
    let person = Uuid::now_v7();
    let team = Uuid::now_v7();
    let created = f
        .write::<teams::Change>(teams::Request {
            actor: f.owner,
            request_id: team,
            command: teams::Command::Create {
                name: "Expiry".into(),
                description: String::new(),
                visibility: teams::Visibility::Closed,
                parent: None,
            },
        })
        .await;
    assert_eq!(created, teams::Outcome::Applied { id: team });
    let ChangeOutcome::Applied(offer) = f
        .write::<Invite>(InviteInput {
            actor: f.owner,
            recipient: person,
            role: Role::Member,
            version: 0,
            reinstate_version: None,
        })
        .await
    else {
        panic!("offer missing")
    };
    let decision = Decision {
        actor: person,
        version: offer.version,
        accept: true,
    };
    let edit = NativeAuthorityEdit {
        organization: f.organization,
        command: NativeAuthorityCommand::Invitation {
            decision: decision.clone(),
            member_version: 0,
            reinstates: false,
        },
    };
    let before = f.catalog.load().await.unwrap().0;
    f.catalog
        .prepare_native_authority(f.organization, before.version, edit, &f.server.cancellation)
        .await
        .unwrap();
    f.write::<SetInvitationDeadline>(InvitationDeadline {
        actor: f.owner,
        recipient: person,
        expires_at_ms: 1,
    })
    .await;
    recover(&f.server, f.organization).await.unwrap();
    let closed = invitation_view(
        &f.server.cells().unwrap(),
        Address::Organization(f.organization),
        person,
    )
    .await
    .unwrap()
    .and_then(|view| view.invitation)
    .unwrap();
    // Reopen the deadline window to model a rollback after the expiry decision.
    // The persisted closed version, rather than time, must fence the late RPC.
    f.write::<SetInvitationDeadline>(InvitationDeadline {
        actor: f.owner,
        recipient: person,
        expires_at_ms: offer.expires_at_ms,
    })
    .await;
    let late = f.write::<DecideInvitation>(decision.clone()).await;
    let replay = f.write::<DecideInvitation>(decision).await;
    recover(&f.server, f.organization).await.unwrap();
    let cells = f.server.cells().unwrap();
    let member = cells
        .query::<GetMember>(
            Address::Organization(f.organization),
            None,
            MemberKey {
                actor: f.owner,
                member: person,
            },
        )
        .await
        .unwrap()
        .output;
    let team = cells
        .query::<teams::Get>(
            Address::Organization(f.organization),
            None,
            teams::Key {
                actor: f.owner,
                team,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let events = cells
        .query::<ListActivity>(
            Address::Organization(f.organization),
            None,
            ActivityQuery {
                actor: f.owner,
                before: None,
                limit: 50,
            },
        )
        .await
        .unwrap()
        .output;
    let expiry: Vec<_> = events.items.iter().filter(|event| matches!(event.action, crate::cells::organization::Action::Invitation { recipient, state: InvitationState::Expired, .. } if recipient == person)).collect();
    let after = f.catalog.load().await.unwrap().0;
    let one_system_event = expiry.len() == 1 && expiry[0].actor.is_none();
    let no_archive = before.former_grants(f.organization, person).is_none()
        && after.former_grants(f.organization, person).is_none();
    let settled = !after
        .pending_membership_changes
        .contains_key(&f.organization);
    f.close().await;
    assert_eq!(
        (closed.state, closed.version),
        (InvitationState::Cancelled, offer.version + 1)
    );
    assert_eq!(late, ChangeOutcome::Conflict);
    assert_eq!(replay, late);
    assert!(
        member.is_none() && team.team.version == 1 && no_archive && settled && one_system_event
    );
}
