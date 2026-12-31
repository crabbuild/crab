use super::*;
use crate::cells::organization::membership;

#[tokio::test(flavor = "multi_thread")]
async fn finalization_receipt_binds_the_entire_original_native_decision() {
    let f = fixture().await;
    let client = f.server.cells().unwrap();
    let person = Uuid::now_v7();
    let team = create(&f, f.owner, "Receipt", Visibility::Closed).await;
    let input = link(&f, team, Enrollment::EnrollMembers, vec![person]);
    let membership::CheckOutcome::Ready(decision) =
        read::<membership::Check>(&client, f.organization, input.clone()).await
    else {
        panic!("initial projection missing")
    };
    let decision = *decision;
    let applied = write::<membership::Finalize>(&client, f.organization, decision.clone()).await;
    let replay = write::<membership::Finalize>(&client, f.organization, decision.clone()).await;
    let mut changes = Vec::new();
    let mut wrong_org = decision.clone();
    wrong_org.organization = Uuid::now_v7();
    changes.push(wrong_org);
    let mut wrong_member = decision.clone();
    let owner = wrong_member
        .people
        .iter_mut()
        .find(|entry| entry.actor == f.owner)
        .unwrap();
    owner.before.as_mut().unwrap().version += 1;
    owner.after.as_mut().unwrap().version += 1;
    changes.push(wrong_member);
    let mut results = Vec::new();
    for change in changes {
        let structurally_valid = change.valid();
        let rejected = client
            .command::<membership::Finalize>(
                Address::Organization(f.organization),
                crate::app::mutation_identity().unwrap(),
                change,
            )
            .await
            .is_err();
        results.push((structurally_valid, rejected));
    }
    let unchanged = member_state(&f, person).await;
    fixtures::close(&f.server).await;
    assert_eq!(applied, replay);
    assert!(results.iter().all(|result| *result == (true, true)));
    assert!(unchanged.is_some_and(|member| member.active && member.version == 1));
}

pub(in crate::cells::organization) struct MaximumTeamVersion;

impl Mutation for MaximumTeamVersion {
    const CLASS: &'static str = crate::cells::organization::CLASS;
    const ID: u32 = 65_505;
    type Input = Key;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, input: Key) -> Result<MutationResult<()>> {
        context.query(
            "UPDATE organization_teams SET version=9007199254740991 WHERE id=?",
            &[blob(input.team)],
        )?;
        Ok(MutationResult::Success(()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn exhausted_team_version_refuses_projection_without_any_authority_or_binding_effect() {
    let f = fixture().await;
    let client = f.server.cells().unwrap();
    let person = Uuid::now_v7();
    let team = create(&f, f.owner, "Exhausted", Visibility::Closed).await;
    write::<MaximumTeamVersion>(
        &client,
        f.organization,
        Key {
            actor: f.owner,
            team,
        },
    )
    .await;
    let mut input = link(&f, team, Enrollment::EnrollMembers, vec![person]);
    input.action = sync::SyncAction::Link {
        actor: f.owner,
        version: crate::cells::organization::MAX_VERSION,
    };
    let result = client
        .command::<sync::SyncGroup>(
            Address::Organization(f.organization),
            crate::app::mutation_identity().unwrap(),
            input,
        )
        .await;
    let after = member_state(&f, person).await;
    let binding = read::<sync::GetSync>(
        &client,
        f.organization,
        Key {
            actor: f.owner,
            team,
        },
    )
    .await
    .unwrap()
    .binding;
    fixtures::close(&f.server).await;
    assert!(result.is_err());
    assert!(after.is_none());
    assert!(binding.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_projection_is_rejected_before_creating_native_authority() {
    let f = fixture().await;
    let client = f.server.cells().unwrap();
    let person = Uuid::now_v7();
    let team = create(&f, f.owner, "Budget", Visibility::Closed).await;
    let mut input = link(&f, team, Enrollment::EnrollMembers, vec![person]);
    input.binding.name = "x".repeat(128 * 1024);
    let result = client
        .query::<membership::Check>(Address::Organization(f.organization), None, input)
        .await;
    let after = member_state(&f, person).await;
    let binding = read::<sync::GetSync>(
        &client,
        f.organization,
        Key {
            actor: f.owner,
            team,
        },
    )
    .await
    .unwrap()
    .binding;
    fixtures::close(&f.server).await;
    assert!(result.is_err());
    assert!(after.is_none());
    assert!(binding.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_only_consent_upgrade_has_a_new_generation_and_old_receipts_cannot_broaden_it() {
    let f = fixture().await;
    let client = f.server.cells().unwrap();
    let person = Uuid::now_v7();
    let team = create(&f, f.owner, "Upgrade", Visibility::Closed).await;
    let narrow = link(&f, team, Enrollment::ExistingMembers, vec![person]);
    sync_all(&f, narrow.clone()).await;
    let version = read::<Get>(
        &client,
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
    let mut broad = narrow.clone();
    broad.binding.generation = Uuid::now_v7();
    broad.binding.enrollment = Enrollment::EnrollMembers;
    broad.action = sync::SyncAction::Link {
        actor: f.owner,
        version,
    };
    broad.origin = owner_origin(f.owner);
    sync_all(&f, broad.clone()).await;
    let old_replay = write::<sync::SyncGroup>(&client, f.organization, narrow.clone()).await;
    let mut forged = narrow;
    forged.binding.enrollment = Enrollment::EnrollMembers;
    let rejected = client
        .command::<sync::SyncGroup>(
            Address::Organization(f.organization),
            crate::app::mutation_identity().unwrap(),
            forged,
        )
        .await
        .is_err();
    let state = member_state(&f, person).await;
    let current = read::<sync::GetSync>(
        &client,
        f.organization,
        Key {
            actor: f.owner,
            team,
        },
    )
    .await
    .unwrap()
    .binding;
    fixtures::close(&f.server).await;
    assert_eq!(old_replay.outcome, sync::SyncOutcome::Applied);
    assert!(rejected);
    assert!(state.is_some_and(|member| member.active && member.version == 1));
    assert_eq!(current.unwrap().generation, broad.binding.generation);
}

#[tokio::test(flavor = "multi_thread")]
async fn owner_promotion_adds_manual_provenance_and_managed_retirement_cannot_remove_it() {
    let f = fixture().await;
    let person = Uuid::now_v7();
    let team = create(&f, f.owner, "Owner", Visibility::Closed).await;
    let input = link(&f, team, Enrollment::EnrollMembers, vec![person]);
    sync_all(&f, input.clone()).await;
    write::<ChangeMember>(
        &f.server.cells().unwrap(),
        f.organization,
        MemberChange {
            request_id: uuid::Uuid::now_v7(),
            actor: f.owner,
            member: person,
            version: 1,
            role: Some(OrganizationRole::Owner),
        },
    )
    .await;
    sync_all(&f, refresh(&input, 2, Vec::new())).await;
    let state = member_state(&f, person).await;
    let sources = read::<membership::InspectSources>(
        &f.server.cells().unwrap(),
        f.organization,
        membership::SourceQuery {
            actor: f.owner,
            member: person,
            after: None,
        },
    )
    .await;
    fixtures::close(&f.server).await;
    assert!(state.is_some_and(|member| member.active && member.role == OrganizationRole::Owner));
    let membership::SourcePage::Page(sources) = sources else {
        panic!("source snapshot changed")
    };
    assert!(sources.manual);
}

#[tokio::test(flavor = "multi_thread")]
async fn bound_subtree_deletion_is_atomic_and_only_succeeds_after_unlink() {
    let f = fixture().await;
    let client = f.server.cells().unwrap();
    let parent = create(&f, f.owner, "Parent", Visibility::Closed).await;
    let child = create(&f, f.owner, "Child", Visibility::Closed).await;
    write::<Change>(
        &client,
        f.organization,
        request(
            f.owner,
            Command::Reparent {
                team: child,
                version: 1,
                parent: Some(parent),
            },
        ),
    )
    .await;
    let child_version = read::<Get>(
        &client,
        f.organization,
        Key {
            actor: f.owner,
            team: child,
        },
    )
    .await
    .unwrap()
    .team
    .version;
    let mut input = link(&f, child, Enrollment::ExistingMembers, vec![f.bob]);
    input.action = sync::SyncAction::Link {
        actor: f.owner,
        version: child_version,
    };
    sync_all(&f, input.clone()).await;
    let before = read::<GetOrganization>(&client, f.organization, Caller { actor: f.owner })
        .await
        .unwrap();
    let parent_version = read::<Get>(
        &client,
        f.organization,
        Key {
            actor: f.owner,
            team: parent,
        },
    )
    .await
    .unwrap()
    .team
    .version;
    let deletion = request(
        f.owner,
        Command::Delete {
            team: parent,
            version: parent_version,
            hierarchy_version: Some(before.organization.version),
        },
    );
    let denied = client
        .command::<Change>(
            Address::Organization(f.organization),
            crate::app::mutation_identity().unwrap(),
            deletion,
        )
        .await
        .unwrap()
        .output;
    let unchanged =
        read::<GetOrganization>(&client, f.organization, Caller { actor: f.owner }).await;
    let child_version = read::<Get>(
        &client,
        f.organization,
        Key {
            actor: f.owner,
            team: child,
        },
    )
    .await
    .unwrap()
    .team
    .version;
    let mut unlink = refresh(&input, 2, Vec::new());
    unlink.action = sync::SyncAction::Unlink {
        actor: f.owner,
        version: child_version,
    };
    unlink.origin = owner_origin(f.owner);
    sync_all(&f, unlink).await;
    let current = read::<GetOrganization>(&client, f.organization, Caller { actor: f.owner })
        .await
        .unwrap();
    let result = write::<Change>(
        &client,
        f.organization,
        request(
            f.owner,
            Command::Delete {
                team: parent,
                version: parent_version,
                hierarchy_version: Some(current.organization.version),
            },
        ),
    )
    .await;
    fixtures::close(&f.server).await;
    assert_eq!(denied, Outcome::BoundGroup);
    assert_eq!(unchanged, Some(before));
    assert_eq!(result, Outcome::Applied { id: parent });
}

#[tokio::test(flavor = "multi_thread")]
async fn held_source_only_frame_advances_inspection_revision_without_effective_grant_changes() {
    use crate::cells::organization::{
        Departure, DepartureMember, DepartureMode, FinalizeDeparture,
    };
    let f = fixture().await;
    let client = f.server.cells().unwrap();
    let person = Uuid::now_v7();
    let team = create(&f, f.owner, "Held history", Visibility::Closed).await;
    for _ in 0..51 {
        let historical = Uuid::now_v7();
        join(&client, f.organization, f.owner, historical, 0).await;
        change_member(&f, f.owner, team, historical, 0, Some(Role::Member)).await;
    }
    let version = read::<Get>(
        &client,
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
    let mut input = link(&f, team, Enrollment::EnrollMembers, vec![person]);
    input.action = sync::SyncAction::Link {
        actor: f.owner,
        version,
    };
    sync_all(&f, input.clone()).await;
    write::<FinalizeDeparture>(
        &client,
        f.organization,
        Departure {
            owner: f.owner,
            members: vec![DepartureMember {
                actor: person,
                version: 1,
            }],
            mode: DepartureMode::Remove,
        },
    )
    .await;
    sync_all(&f, refresh(&input, 2, vec![person])).await;
    let before = read::<membership::InspectSources>(
        &client,
        f.organization,
        membership::SourceQuery {
            actor: f.owner,
            member: person,
            after: None,
        },
    )
    .await;
    let membership::SourcePage::Page(before) = before else {
        panic!("source snapshot changed")
    };
    let mut removal = refresh(&input, 3, Vec::new());
    let first = write::<sync::SyncGroup>(&client, f.organization, removal.clone()).await;
    let after = read::<membership::InspectSources>(
        &client,
        f.organization,
        membership::SourceQuery {
            actor: f.owner,
            member: person,
            after: None,
        },
    )
    .await;
    let stale = read::<membership::InspectSources>(
        &client,
        f.organization,
        membership::SourceQuery {
            actor: f.owner,
            member: person,
            after: Some(membership::SourceCursor {
                organization: f.organization,
                member: person,
                revision: before.revision,
                after: input.binding.generation,
            }),
        },
    )
    .await;
    removal.after = first.next;
    sync_all(&f, removal).await;
    fixtures::close(&f.server).await;
    let membership::SourcePage::Page(after) = after else {
        panic!("source snapshot changed")
    };
    assert!(first.next.is_some());
    assert_eq!(before.sources.len(), 1);
    assert!(after.sources.is_empty() && after.revision > before.revision);
    assert!(matches!(stale, membership::SourcePage::Changed));
}
