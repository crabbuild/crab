use super::*;
use crate::cells::organization::{
    GetMember, MemberKey as OrganizationMemberKey, membership::Enrollment,
};

#[tokio::test(flavor = "multi_thread")]
async fn consented_group_enrolls_an_outsider_as_member() {
    let f = fixture().await;
    let client = f.server.cells().unwrap();
    let outsider = Uuid::now_v7();
    let team = create(&f, f.owner, "Managed", Visibility::Closed).await;
    let outcome = write::<sync::SyncGroup>(
        &client,
        f.organization,
        sync::SyncInput {
            team,
            binding: sync::Binding {
                group: Uuid::now_v7(),
                generation: Uuid::now_v7(),
                revision: 1,
                name: "Managed".into(),
                enrollment: Enrollment::EnrollMembers,
            },
            members: vec![outsider],
            action: sync::SyncAction::Link {
                actor: f.owner,
                version: 1,
            },
            origin: owner_origin(f.owner),
            after: None,
        },
    )
    .await;
    let enrolled = read::<GetMember>(
        &client,
        f.organization,
        OrganizationMemberKey {
            actor: f.owner,
            member: outsider,
        },
    )
    .await;
    fixtures::close(&f.server).await;
    assert_eq!(outcome.outcome, sync::SyncOutcome::Applied);
    assert!(
        enrolled.is_some_and(|member| member.active && member.role == OrganizationRole::Member)
    );
}

async fn member_state(f: &Fixture, person: Uuid) -> Option<crate::cells::organization::Member> {
    read::<GetMember>(
        &f.server.cells().unwrap(),
        f.organization,
        OrganizationMemberKey {
            actor: f.owner,
            member: person,
        },
    )
    .await
}

async fn sync_all(
    f: &Fixture,
    mut input: sync::SyncInput,
) -> Vec<crate::cells::organization::membership::Progress> {
    let mut results = Vec::new();
    loop {
        let progress =
            write::<sync::SyncGroup>(&f.server.cells().unwrap(), f.organization, input.clone())
                .await;
        let next = progress.next;
        results.push(progress);
        match next {
            Some(next) => input.after = Some(next),
            None => return results,
        }
    }
}

fn link(f: &Fixture, team: Uuid, enrollment: Enrollment, members: Vec<Uuid>) -> sync::SyncInput {
    sync::SyncInput {
        team,
        binding: sync::Binding {
            group: Uuid::now_v7(),
            generation: Uuid::now_v7(),
            revision: 1,
            name: "Managed".into(),
            enrollment,
        },
        members,
        action: sync::SyncAction::Link {
            actor: f.owner,
            version: 1,
        },
        origin: owner_origin(f.owner),
        after: None,
    }
}

fn owner_origin(actor: Uuid) -> crate::cells::organization::membership::ProjectionOrigin {
    use crate::cells::{
        directory::IdentityKey,
        organization::membership::{OwnerConsent, ProjectionOrigin},
    };
    ProjectionOrigin::Owner {
        issuer: "https://provider.example".into(),
        consent: Box::new(OwnerConsent {
            request_id: Uuid::now_v7(),
            actor,
            identity: IdentityKey {
                issuer: "https://identity.example".into(),
                subject: "owner".into(),
            },
            member_version: 1,
            membership_epoch: 1,
            account_revision: 0,
        }),
    }
}

fn refresh(input: &sync::SyncInput, revision: u64, members: Vec<Uuid>) -> sync::SyncInput {
    let mut input = input.clone();
    input.binding.revision = revision;
    input.members = members;
    input.action = sync::SyncAction::Refresh;
    input.origin = crate::cells::organization::membership::ProjectionOrigin::Automatic {
        issuer: input.origin.issuer().into(),
    };
    input.after = None;
    input
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_only_never_enrolls_and_independent_sources_retire_only_the_last_membership() {
    let f = fixture().await;
    let person = Uuid::now_v7();
    let first = create(&f, f.owner, "First", Visibility::Closed).await;
    let second = create(&f, f.owner, "Second", Visibility::Closed).await;
    let sync_only = create(&f, f.owner, "Sync only", Visibility::Closed).await;
    let narrow = link(&f, sync_only, Enrollment::ExistingMembers, vec![person]);
    sync_all(&f, narrow.clone()).await;
    let before = member_state(&f, person).await;
    let a = link(
        &f,
        first,
        Enrollment::EnrollMembers,
        vec![person, f.bob, f.owner],
    );
    let b = link(&f, second, Enrollment::EnrollMembers, vec![person]);
    sync_all(&f, a.clone()).await;
    sync_all(&f, b.clone()).await;
    sync_all(&f, refresh(&narrow, 2, vec![person])).await;
    sync_all(&f, refresh(&a, 2, Vec::new())).await;
    let retained = member_state(&f, person).await;
    sync_all(&f, refresh(&b, 2, Vec::new())).await;
    let retired = member_state(&f, person).await;
    let manual = member_state(&f, f.bob).await;
    let owner = member_state(&f, f.owner).await;
    sync_all(&f, refresh(&a, 3, vec![person])).await;
    let fresh = member_state(&f, person).await;
    let dormant = read::<GetMembership>(
        &f.server.cells().unwrap(),
        f.organization,
        super::super::MemberKey {
            actor: f.owner,
            team: sync_only,
            member: person,
        },
    )
    .await;
    fixtures::close(&f.server).await;
    assert!(before.is_none());
    assert!(retained.is_some_and(|member| member.active));
    assert!(retired.is_some_and(|member| !member.active && member.version == 2));
    assert!(fresh.is_some_and(|member| member.active && member.version == 3));
    assert!(manual.is_some_and(|member| member.active));
    assert!(owner.is_some_and(|member| member.active && member.role == OrganizationRole::Owner));
    assert_eq!(dormant.role, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_retention_and_human_removal_hold_survive_managed_refresh() {
    use crate::cells::organization::{
        Departure, DepartureMember, DepartureMode, FinalizeDeparture,
    };
    let f = fixture().await;
    let person = Uuid::now_v7();
    let held = Uuid::now_v7();
    let team = create(&f, f.owner, "Managed", Visibility::Closed).await;
    let input = link(&f, team, Enrollment::EnrollMembers, vec![person, held]);
    sync_all(&f, input.clone()).await;
    write::<ChangeMember>(
        &f.server.cells().unwrap(),
        f.organization,
        MemberChange {
            request_id: uuid::Uuid::now_v7(),
            actor: f.owner,
            member: person,
            version: 1,
            role: Some(OrganizationRole::Member),
        },
    )
    .await;
    write::<FinalizeDeparture>(
        &f.server.cells().unwrap(),
        f.organization,
        Departure {
            owner: f.owner,
            members: vec![DepartureMember {
                actor: held,
                version: 1,
            }],
            mode: DepartureMode::Remove,
        },
    )
    .await;
    sync_all(&f, refresh(&input, 2, vec![held])).await;
    let manual = member_state(&f, person).await;
    let removed = member_state(&f, held).await;
    let sources = read::<crate::cells::organization::membership::InspectSources>(
        &f.server.cells().unwrap(),
        f.organization,
        crate::cells::organization::membership::SourceQuery {
            actor: f.owner,
            member: held,
            after: None,
        },
    )
    .await;
    fixtures::close(&f.server).await;
    assert!(manual.is_some_and(|member| member.active && member.version == 2));
    assert!(removed.is_some_and(|member| !member.active && member.version == 2));
    let crate::cells::organization::membership::SourcePage::Page(sources) = sources else {
        panic!("source snapshot changed")
    };
    assert_eq!(sources.removed_version, Some(2));
    assert!(sources.sources.iter().all(|source| !source.effective));
}

#[tokio::test(flavor = "multi_thread")]
async fn first_link_pages_the_previous_manual_roster_and_exact_retry_does_not_advance_twice() {
    let f = fixture().await;
    let team = create(&f, f.owner, "Many manual", Visibility::Closed).await;
    let mut people = Vec::new();
    for _ in 0..51 {
        let person = Uuid::now_v7();
        join(
            &f.server.cells().unwrap(),
            f.organization,
            f.owner,
            person,
            0,
        )
        .await;
        change_member(&f, f.owner, team, person, 0, Some(Role::Member)).await;
        people.push(person);
    }
    let input = link(&f, team, Enrollment::ExistingMembers, Vec::new());
    // Manual roster commands advanced the team version before owner consent.
    let mut input = input;
    let version = read::<Get>(
        &f.server.cells().unwrap(),
        f.organization,
        Key {
            actor: f.owner,
            team,
        },
    )
    .await
    .unwrap()
    .team
    .version;
    input.action = sync::SyncAction::Link {
        actor: f.owner,
        version,
    };
    let first =
        write::<sync::SyncGroup>(&f.server.cells().unwrap(), f.organization, input.clone()).await;
    let replay =
        write::<sync::SyncGroup>(&f.server.cells().unwrap(), f.organization, input.clone()).await;
    let mut continuation = input;
    continuation.after = first.next;
    sync_all(&f, continuation).await;
    let mut roles = Vec::new();
    for person in people {
        let row = read::<GetMembership>(
            &f.server.cells().unwrap(),
            f.organization,
            super::super::MemberKey {
                actor: f.owner,
                team,
                member: person,
            },
        )
        .await;
        roles.push(row.role);
    }
    fixtures::close(&f.server).await;
    assert!(first.next.is_some());
    assert_eq!(first, replay);
    assert!(roles.iter().all(Option::is_none));
}

#[tokio::test(flavor = "multi_thread")]
async fn unlink_keeps_enrollment_authority_until_each_bounded_retirement_frame_commits() {
    let f = fixture().await;
    let team = create(&f, f.owner, "Many managed", Visibility::Closed).await;
    let people = (0..51).map(|_| Uuid::now_v7()).collect::<Vec<_>>();
    let input = link(&f, team, Enrollment::EnrollMembers, people.clone());
    sync_all(&f, input.clone()).await;
    let version = read::<Get>(
        &f.server.cells().unwrap(),
        f.organization,
        Key {
            actor: f.owner,
            team,
        },
    )
    .await
    .unwrap()
    .team
    .version;
    let mut unlink = refresh(&input, 2, Vec::new());
    unlink.action = sync::SyncAction::Unlink {
        actor: f.owner,
        version,
    };
    unlink.origin = owner_origin(f.owner);
    let first =
        write::<sync::SyncGroup>(&f.server.cells().unwrap(), f.organization, unlink.clone()).await;
    let still_bound = read::<sync::GetSync>(
        &f.server.cells().unwrap(),
        f.organization,
        Key {
            actor: f.owner,
            team,
        },
    )
    .await
    .unwrap()
    .binding;
    let mut remaining = Vec::new();
    for person in &people {
        if member_state(&f, *person).await.unwrap().active {
            remaining.push(*person);
        }
    }
    let source = read::<crate::cells::organization::membership::InspectSources>(
        &f.server.cells().unwrap(),
        f.organization,
        crate::cells::organization::membership::SourceQuery {
            actor: f.owner,
            member: *remaining.last().unwrap(),
            after: None,
        },
    )
    .await;
    unlink.after = first.next;
    sync_all(&f, unlink).await;
    let unbound = read::<sync::GetSync>(
        &f.server.cells().unwrap(),
        f.organization,
        Key {
            actor: f.owner,
            team,
        },
    )
    .await
    .unwrap()
    .binding;
    let mut active = 0;
    for person in people {
        active += usize::from(member_state(&f, person).await.unwrap().active);
    }
    fixtures::close(&f.server).await;
    assert!(first.next.is_some());
    assert!(still_bound.is_some());
    assert!(!remaining.is_empty() && remaining.len() <= 50);
    let crate::cells::organization::membership::SourcePage::Page(source) = source else {
        panic!("source snapshot changed")
    };
    assert!(source.sources.iter().any(|source| source.effective));
    assert!(unbound.is_none());
    assert_eq!(active, 0);
}

mod authority;
mod consent;
mod preparation;
pub(in crate::cells::organization) use authority::MaximumTeamVersion;
pub(in crate::cells::organization) use preparation::{FailedSourceStep, WithoutSources};
