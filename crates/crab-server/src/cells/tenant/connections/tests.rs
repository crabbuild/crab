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

#[tokio::test(flavor = "multi_thread")]
async fn tenant_protocol_is_fixed_without_losing_metadata_edits_or_safe_receipt_recovery() {
    let started = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let client = &started.client;
    let tenant = Uuid::now_v7();
    let actor = Uuid::now_v7();
    super::super::tests::bootstrap(client, tenant, actor).await;
    client.initialize(Address::Directory).await.unwrap();
    let target = Address::Tenant(tenant);
    let oidc = ClientConfig::Oidc {
        issuer: "https://identity.test".into(),
        client_id: "browser".into(),
        client_secret_file: None,
    };
    let github = ClientConfig::GitHub {
        issuer: "https://identity.test".into(),
        client_id: "browser".into(),
        client_secret_file: "/run/secrets/provider".into(),
        endpoints: Default::default(),
    };
    for (original, opposite) in [(oidc.clone(), github.clone()), (github, oidc)] {
        let connection = Uuid::now_v7();
        client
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
            actor,
            connection,
            expected_version: 0,
            name: "Fixed protocol".into(),
            client: original,
        };
        let created = client
            .command::<SetDraft>(target, request, input.clone())
            .await
            .unwrap();
        let mut edit = input.clone();
        edit.expected_version = 1;
        edit.name = "Updated registration".into();
        match &mut edit.client {
            ClientConfig::Oidc { client_id, .. } | ClientConfig::GitHub { client_id, .. } => {
                *client_id = "replacement-client".into()
            }
        }
        let Change::Applied(updated) = client
            .command::<SetDraft>(target, mutation_identity().unwrap(), edit.clone())
            .await
            .unwrap()
            .output
        else {
            panic!("Same-protocol metadata edit refused")
        };
        assert_eq!(updated.version, 2);
        let before = client
            .query::<super::super::Get>(target, None, Caller { actor })
            .await
            .unwrap()
            .output
            .unwrap();
        let audit = client
            .query::<ListAudit>(target, None, AuditQuery { actor, after: None })
            .await
            .unwrap()
            .output
            .items;
        let mut swap = edit;
        swap.expected_version = 2;
        swap.client = opposite;
        assert!(matches!(
            client
                .command::<SetDraft>(target, mutation_identity().unwrap(), swap.clone())
                .await,
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            client.command::<SetDraft>(target, request, swap).await,
            Err(Error::RequestConflict)
        ));
        assert_eq!(
            client
                .command::<SetDraft>(target, request, input)
                .await
                .unwrap(),
            created
        );
        assert_eq!(
            client
                .query::<GetDraft>(target, None, DraftKey { actor, connection })
                .await
                .unwrap()
                .output,
            Some(updated)
        );
        assert_eq!(
            client
                .query::<GetConnectionOwner>(Address::Directory, None, connection)
                .await
                .unwrap()
                .output,
            Some(Owner::Tenant { tenant })
        );
        assert_eq!(
            client
                .query::<super::super::Get>(target, None, Caller { actor })
                .await
                .unwrap()
                .output
                .unwrap(),
            before
        );
        assert_eq!(
            client
                .query::<ListAudit>(target, None, AuditQuery { actor, after: None })
                .await
                .unwrap()
                .output
                .items,
            audit
        );
    }
    started.shutdown().await.unwrap();
}
