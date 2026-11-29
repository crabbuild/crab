use super::*;
use crate::{
    app::mutation_identity,
    cells::{
        Address,
        directory::connections::{
            ClaimConnection, ClaimOutcome, ConnectionClaim, GetConnectionOwner, Owner,
        },
        runtime,
    },
};

#[tokio::test(flavor = "multi_thread")]
async fn draft_and_immutable_connection_owner_survive_restart_without_replaying_removed_authority()
{
    let local = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let started = runtime::test_node(local.path(), address).await;
    let tenant = Uuid::now_v7();
    let alice = Uuid::now_v7();
    let bob = Uuid::now_v7();
    let connection = Uuid::now_v7();
    let target = Address::Tenant(tenant);
    super::super::tests::bootstrap(&started.client, tenant, alice).await;
    started.client.initialize(Address::Directory).await.unwrap();
    started
        .client
        .command::<ClaimConnection>(
            Address::Directory,
            mutation_identity().unwrap(),
            ConnectionClaim {
                connection,
                owner: Owner::Tenant { tenant },
            },
        )
        .await
        .unwrap();
    let request = mutation_identity().unwrap();
    let input = ChangeDraft {
        actor: alice,
        connection,
        expected_version: 0,
        name: "Work SSO".into(),
        client: ClientConfig::Oidc {
            issuer: "https://identity.test".into(),
            client_id: "crab".into(),
            client_secret_file: None,
        },
    };
    let created = started
        .client
        .command::<SetDraft>(target, request, input.clone())
        .await
        .unwrap();
    runtime::finish_shutdown(
        started
            .node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
    let restored = runtime::test_node(local.path(), address).await;
    let read = restored
        .client
        .query::<GetDraft>(
            target,
            Some(created.receipt),
            DraftKey {
                actor: alice,
                connection,
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(&created.output, Change::Applied(draft) if read.output.as_ref() == Some(draft))
    );
    let replay = restored
        .client
        .command::<SetDraft>(target, request, input.clone())
        .await
        .unwrap();
    assert_eq!(replay, created);
    let owner = restored
        .client
        .query::<GetConnectionOwner>(Address::Directory, None, connection)
        .await
        .unwrap();
    assert_eq!(owner.output, Some(Owner::Tenant { tenant }));
    let competing = restored
        .client
        .command::<ClaimConnection>(
            Address::Directory,
            mutation_identity().unwrap(),
            ConnectionClaim {
                connection,
                owner: Owner::Tenant {
                    tenant: Uuid::now_v7(),
                },
            },
        )
        .await
        .unwrap();
    assert_eq!(competing.output, ClaimOutcome::Conflict);
    for (actor, account, expected_version, active) in
        [(alice, bob, 0, true), (bob, alice, 1, false)]
    {
        restored
            .client
            .command::<SetAccount>(
                target,
                mutation_identity().unwrap(),
                AccountChange {
                    actor,
                    account,
                    expected_version,
                    active,
                    administrator: active,
                },
            )
            .await
            .unwrap();
    }
    assert!(matches!(
        restored
            .client
            .command::<SetDraft>(target, request, input)
            .await,
        Err(Error::AccessDenied)
    ));
    let events = restored
        .client
        .query::<ListAudit>(
            target,
            None,
            AuditQuery {
                actor: bob,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(
        events
            .items
            .iter()
            .filter(|event| matches!(event.action, Action::ConnectionDraftChanged { .. }))
            .count(),
        1
    );
    runtime::finish_shutdown(
        restored
            .node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}
