use super::*;
use crate::{
    app::mutation_identity,
    cells::{Address, CellClient, runtime},
};

async fn write<C: Mutation>(client: &CellClient, input: C::Input) -> C::Output {
    client
        .command::<C>(Address::Directory, mutation_identity().unwrap(), input)
        .await
        .unwrap()
        .output
}

#[tokio::test(flavor = "multi_thread")]
async fn qualified_identity_keeps_account_ownership_and_reactivation_incarnation_across_restart() {
    let local = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let started = runtime::test_node(local.path(), address).await;
    started.client.initialize(Address::Directory).await.unwrap();
    let client = &started.client;
    let accounts = write::<RegisterAccounts>(
        client,
        vec![
            IdentityKey {
                issuer: "https://old.test".into(),
                subject: "alice".into(),
            },
            IdentityKey {
                issuer: "https://old.test".into(),
                subject: "bob".into(),
            },
        ],
    )
    .await;
    let first = Uuid::now_v7();
    let second = Uuid::now_v7();
    for connection in [first, second] {
        write::<connections::ClaimConnection>(
            client,
            connections::ConnectionClaim {
                connection,
                owner: connections::Owner::Tenant {
                    tenant: Uuid::now_v7(),
                },
            },
        )
        .await;
    }
    let identity = IdentityKey {
        issuer: "https://new.test".into(),
        subject: "same-subject".into(),
    };
    let input = OperatorChange {
        actor: accounts[0],
        connection_version: 1,
        account: accounts[0],
        identity: Identity {
            connection: first,
            identity: identity.clone(),
        },
        expected_version: 0,
        active: true,
        reason: "Explicit retained-account mapping".into(),
    };
    let request = mutation_identity().unwrap();
    let committed = client
        .command::<OperatorSetBinding>(Address::Directory, request, input.clone())
        .await
        .unwrap();
    let Outcome::Applied(binding) = &committed.output else {
        panic!("binding was not applied")
    };
    let id = binding.id;
    let mut other = input.clone();
    other.account = accounts[1];
    other.identity.connection = second;
    let Outcome::Applied(other) = write::<OperatorSetBinding>(client, other).await else {
        panic!("second binding was not applied")
    };
    assert_eq!((binding.account, other.account), (accounts[0], accounts[1]));
    let mut change = input.clone();
    change.expected_version = 1;
    change.active = false;
    assert!(matches!(
        write::<OperatorSetBinding>(client, change.clone()).await,
        Outcome::Applied(Binding {
            version: 2,
            incarnation: 1,
            active: false,
            ..
        })
    ));
    change.expected_version = 2;
    change.account = accounts[1];
    change.active = true;
    assert_eq!(
        write::<OperatorSetBinding>(client, change.clone()).await,
        Outcome::Conflict
    );
    change.account = accounts[0];
    let reactivated = client
        .command::<OperatorSetBinding>(Address::Directory, mutation_identity().unwrap(), change)
        .await
        .unwrap();
    assert!(
        matches!(&reactivated.output, Outcome::Applied(Binding { id: current, version: 3, incarnation: 2, active: true, .. }) if *current == id)
    );
    runtime::finish_shutdown(
        started
            .node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
    let restored = runtime::test_node(local.path(), address).await;
    let recovered = restored
        .client
        .query::<GetBinding>(Address::Directory, Some(reactivated.receipt), id)
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(matches!(reactivated.output, Outcome::Applied(ref binding) if binding == &recovered));
    let replay = restored
        .client
        .command::<OperatorSetBinding>(Address::Directory, request, input)
        .await
        .unwrap();
    assert_eq!(replay, committed);
    let unchanged = restored
        .client
        .query::<LookupIdentity>(Address::Directory, None, other.identity.clone())
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(unchanged, other);
    let audit = restored
        .client
        .query::<ReadAudit>(
            Address::Directory,
            None,
            AuditQuery {
                binding: id,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(
        audit
            .items
            .iter()
            .map(|event| (
                event.binding.version,
                event.binding.incarnation,
                event.binding.active
            ))
            .collect::<Vec<_>>(),
        vec![(1, 1, true), (2, 1, false), (3, 2, true)]
    );
    let page = restored
        .client
        .query::<ListAccountBindings>(
            Address::Directory,
            None,
            AccountQuery {
                account: accounts[0],
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(page.items, vec![recovered]);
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
async fn account_binding_pages_are_bounded_and_do_not_include_another_account() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let client = &runtime.client;
    client.initialize(Address::Directory).await.unwrap();
    let accounts = write::<RegisterAccounts>(
        client,
        vec![
            IdentityKey {
                issuer: "https://old.test".into(),
                subject: "alice".into(),
            },
            IdentityKey {
                issuer: "https://old.test".into(),
                subject: "bob".into(),
            },
        ],
    )
    .await;
    let connection = Uuid::now_v7();
    write::<connections::ClaimConnection>(
        client,
        connections::ConnectionClaim {
            connection,
            owner: connections::Owner::Tenant {
                tenant: Uuid::now_v7(),
            },
        },
    )
    .await;
    let mut expected = std::collections::BTreeSet::new();
    for index in 0..52 {
        let account = accounts[usize::from(index == 51)];
        let outcome = write::<OperatorSetBinding>(
            client,
            OperatorChange {
                actor: accounts[0],
                connection_version: 1,
                account,
                identity: Identity {
                    connection,
                    identity: IdentityKey {
                        issuer: "https://new.test".into(),
                        subject: format!("subject-{index}"),
                    },
                },
                expected_version: 0,
                active: true,
                reason: "Explicit account mapping".into(),
            },
        )
        .await;
        let Outcome::Applied(binding) = outcome else {
            panic!("binding was not applied")
        };
        if index < 51 {
            expected.insert(binding.id);
        }
    }
    let first = client
        .query::<ListAccountBindings>(
            Address::Directory,
            None,
            AccountQuery {
                account: accounts[0],
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(first.items.len(), 50);
    let second = client
        .query::<ListAccountBindings>(
            Address::Directory,
            None,
            AccountQuery {
                account: accounts[0],
                after: first.next,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(second.items.len(), 1);
    let actual = first
        .items
        .into_iter()
        .chain(second.items)
        .map(|binding| binding.id)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(actual, expected);
    runtime.shutdown().await.unwrap();
}
