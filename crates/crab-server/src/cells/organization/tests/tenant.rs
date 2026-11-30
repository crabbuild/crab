use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn tenant_binding_is_immutable_audited_and_survives_restart() {
    let local = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let started = runtime::test_node(local.path(), address).await;
    let organization = Uuid::now_v7();
    let owner = Uuid::now_v7();
    bootstrap(&started.client, organization, owner).await;
    let target = Address::Organization(organization);
    assert!(
        started
            .client
            .query::<super::super::tenant::GetBinding>(target, None, ())
            .await
            .unwrap()
            .output
            .is_none()
    );
    let request = identity();
    let input = super::super::tenant::BindInput {
        actor: owner,
        tenant: Uuid::now_v7(),
    };
    let committed = started
        .client
        .command::<super::super::tenant::Bind>(target, request, input.clone())
        .await
        .unwrap();
    assert!(matches!(committed.output, ChangeOutcome::Applied(_)));
    stop(started.node).await;
    let restored = runtime::test_node(local.path(), address).await;
    let replay = restored
        .client
        .command::<super::super::tenant::Bind>(target, request, input.clone())
        .await
        .unwrap();
    assert_eq!(replay, committed);
    let read = restored
        .client
        .query::<super::super::tenant::GetBinding>(target, Some(replay.receipt), ())
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(read.tenant, input.tenant);
    assert!(matches!(
        write::<super::super::tenant::Bind>(
            &restored.client,
            organization,
            super::super::tenant::BindInput {
                actor: owner,
                tenant: Uuid::now_v7()
            }
        )
        .await,
        ChangeOutcome::Conflict
    ));
    let activity = restored
        .client
        .query::<ListActivity>(
            target,
            None,
            ActivityQuery {
                actor: owner,
                before: None,
                limit: 10,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(
        activity
            .items
            .iter()
            .filter(|event| matches!(event.action, Action::TenantBound { .. }))
            .count(),
        1
    );
    let successor = Uuid::now_v7();
    join(
        &restored.client,
        organization,
        owner,
        successor,
        Role::Owner,
        0,
    )
    .await;
    write::<ChangeMember>(
        &restored.client,
        organization,
        MemberChange {
            actor: successor,
            member: owner,
            version: 1,
            role: None,
        },
    )
    .await;
    assert!(matches!(
        restored
            .client
            .command::<super::super::tenant::Bind>(target, request, input)
            .await,
        Err(Error::AccessDenied)
    ));
    stop(restored.node).await;
}
