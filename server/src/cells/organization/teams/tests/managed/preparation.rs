use super::*;

pub(in crate::cells::organization) struct WithoutSources;

impl Mutation for WithoutSources {
    const CLASS: &'static str = crate::cells::organization::CLASS;
    const ID: u32 = 65_503;
    type Input = Key;
    type Output = (Uuid, Uuid);

    fn execute(context: &mut Transaction<'_>, input: Key) -> Result<MutationResult<Self::Output>> {
        let binding = sync::binding(context, input.team)?.unwrap();
        context.put_document(&format!("organization/v1/team-groups/{}", input.team), &serde_json::json!({
            "group": binding.group, "generation": binding.generation, "revision": binding.revision, "name": binding.name,
        }))?;
        // Historical team deletion left its binding document behind. This fixture
        // reproduces that exact old-owner state without a production old writer.
        context.query(
            "UPDATE organization_teams SET deleted_at_ms=updated_at_ms WHERE id=?",
            &[blob(input.team)],
        )?;
        context.install_schema("DROP TABLE organization_membership_sources; DROP TABLE organization_membership_projection_receipts; DROP TABLE organization_membership_bindings; DROP TABLE organization_membership_control;")?;
        context.delete_document("organization/membership/v1/state")?;
        Ok(MutationResult::Success((binding.group, binding.generation)))
    }
}

pub(in crate::cells::organization) struct FailedSourceStep;

impl Mutation for FailedSourceStep {
    const CLASS: &'static str = crate::cells::organization::CLASS;
    const ID: u32 = 65_504;
    type Input = crate::cells::organization::membership::PrepareInput;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<MutationResult<()>> {
        crate::cells::organization::membership::Prepare::execute(context, input)?;
        Err(Error::Invalid("source preparation interrupted"))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn preparation_preserves_manual_epochs_human_holds_and_deleted_binding_generation() {
    use crate::cells::organization::membership::{
        self, OrganizationMembershipState, PrepareInput, Step,
    };
    let f = fixture().await;
    let client = f.server.cells().unwrap();
    for _ in 0..9 {
        join(&client, f.organization, f.owner, Uuid::now_v7(), 0).await;
    }
    let team = create(&f, f.owner, "Old bound", Visibility::Closed).await;
    let input = link(&f, team, Enrollment::ExistingMembers, vec![f.bob]);
    sync_all(&f, input).await;
    write::<ChangeMember>(
        &client,
        f.organization,
        MemberChange {
            request_id: uuid::Uuid::now_v7(),
            actor: f.owner,
            member: f.bob,
            version: 1,
            role: None,
        },
    )
    .await;
    let original = write::<WithoutSources>(
        &client,
        f.organization,
        Key {
            actor: f.owner,
            team,
        },
    )
    .await;
    let missing =
        read::<membership::GetPreparation>(&client, f.organization, Caller { actor: f.owner })
            .await;
    let start = write::<membership::Prepare>(
        &client,
        f.organization,
        PrepareInput {
            actor: f.owner,
            step: Step::Begin,
        },
    )
    .await;
    let interrupted = client
        .command::<FailedSourceStep>(
            Address::Organization(f.organization),
            crate::app::mutation_identity().unwrap(),
            PrepareInput {
                actor: f.owner,
                step: Step::Step { version: 1 },
            },
        )
        .await;
    let after_failure =
        read::<membership::GetPreparation>(&client, f.organization, Caller { actor: f.owner })
            .await;
    let first = write::<membership::Prepare>(
        &client,
        f.organization,
        PrepareInput {
            actor: f.owner,
            step: Step::Step { version: 1 },
        },
    )
    .await;
    let mut progress = first.clone();
    while let OrganizationMembershipState::Building { version, .. } = progress {
        progress = write::<membership::Prepare>(
            &client,
            f.organization,
            PrepareInput {
                actor: f.owner,
                step: Step::Step { version },
            },
        )
        .await;
    }
    let held = read::<membership::InspectSources>(
        &client,
        f.organization,
        membership::SourceQuery {
            actor: f.owner,
            member: f.bob,
            after: None,
        },
    )
    .await;
    let owner = read::<membership::InspectSources>(
        &client,
        f.organization,
        membership::SourceQuery {
            actor: f.owner,
            member: f.owner,
            after: None,
        },
    )
    .await;
    let replacement = create(&f, f.owner, "Replacement", Visibility::Closed).await;
    let mut attempt = link(
        &f,
        replacement,
        Enrollment::EnrollMembers,
        vec![Uuid::now_v7()],
    );
    attempt.binding.group = original.0;
    attempt.binding.generation = original.1;
    let reused = write::<sync::SyncGroup>(&client, f.organization, attempt).await;
    fixtures::close(&f.server).await;
    assert_eq!(missing, OrganizationMembershipState::Missing);
    assert!(interrupted.is_err());
    assert_eq!(after_failure, start);
    assert!(matches!(
        first,
        OrganizationMembershipState::Building { processed: 8, .. }
    ));
    assert_eq!(progress, OrganizationMembershipState::Ready);
    let membership::SourcePage::Page(held) = held else {
        panic!("source snapshot changed")
    };
    let membership::SourcePage::Page(owner) = owner else {
        panic!("source snapshot changed")
    };
    assert_eq!(held.removed_version, Some(2));
    assert!(owner.manual);
    assert_eq!(reused.outcome, sync::SyncOutcome::Stale);
}
