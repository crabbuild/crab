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

async fn source(client: &CellClient, identities: Vec<IdentityKey>) -> (Vec<Uuid>, Input) {
    let accounts = write::<RegisterAccounts>(client, identities).await;
    let input = Input {
        connection: Uuid::now_v7(),
        connection_version: 1,
        client: ClientConfig::Oidc {
            issuer: "https://source.test".into(),
            client_id: "crab".into(),
            client_secret_file: None,
        },
        actor: accounts[0],
        reason: "Preserve retained account UUIDs".into(),
    };
    write::<connections::platform::SetDraft>(
        client,
        connections::platform::Change {
            actor: input.actor,
            connection: input.connection,
            expected_version: 0,
            name: "Retained source".into(),
            client: input.client.clone(),
            reason: input.reason.clone(),
        },
    )
    .await;
    (accounts, input)
}

fn identity(subject: &str) -> IdentityKey {
    IdentityKey {
        issuer: "https://source.test".into(),
        subject: subject.into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_identity_preparation_is_bounded_restartable_and_fences_new_source_accounts() {
    let local = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let started = runtime::test_node(local.path(), address).await;
    started.client.initialize(Address::Directory).await.unwrap();
    let origins = (0..51)
        .map(|index| identity(&format!("user-{index}")))
        .collect::<Vec<_>>();
    let (accounts, input) = source(&started.client, origins.clone()).await;
    let unrelated = write::<RegisterAccounts>(
        &started.client,
        vec![IdentityKey {
            issuer: "https://other.test".into(),
            subject: "other".into(),
        }],
    )
    .await;
    let request = mutation_identity().unwrap();
    let first = started
        .client
        .command::<Prepare>(Address::Directory, request, input.clone())
        .await
        .unwrap();
    let Outcome::Applied(first_progress) = &first.output else {
        panic!("First batch was not applied")
    };
    assert_eq!(
        (first_progress.copied, first_progress.complete),
        (50, false)
    );
    let denied = started
        .client
        .command::<RegisterAccounts>(
            Address::Directory,
            mutation_identity().unwrap(),
            vec![identity("new")],
        )
        .await;
    assert!(denied.is_err());
    assert_eq!(
        write::<RegisterAccounts>(&started.client, vec![origins[0].clone()]).await,
        vec![accounts[0]]
    );
    let mut replacement = input.client.clone();
    let ClientConfig::Oidc { client_id, .. } = &mut replacement else {
        unreachable!()
    };
    *client_id = "replacement".into();
    let denied = started
        .client
        .command::<connections::platform::SetDraft>(
            Address::Directory,
            mutation_identity().unwrap(),
            connections::platform::Change {
                actor: input.actor,
                connection: input.connection,
                expected_version: 1,
                name: "Replacement".into(),
                client: replacement,
                reason: "Must not replace the source".into(),
            },
        )
        .await;
    assert!(denied.is_err());
    runtime::finish_shutdown(
        started
            .node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
    let restored = runtime::test_node(local.path(), address).await;
    assert_eq!(
        restored
            .client
            .command::<Prepare>(Address::Directory, request, input.clone())
            .await
            .unwrap(),
        first
    );
    let completed = write::<Prepare>(&restored.client, input.clone()).await;
    let Outcome::Applied(complete) = &completed else {
        panic!("Final batch was not applied")
    };
    assert_eq!((complete.copied, complete.complete), (51, true));
    assert_eq!(write::<Prepare>(&restored.client, input).await, completed);
    for (account, origin) in accounts.into_iter().zip(origins) {
        let binding = restored
            .client
            .query::<LookupIdentity>(
                Address::Directory,
                None,
                Identity {
                    connection: complete.connection,
                    identity: origin,
                },
            )
            .await
            .unwrap()
            .output
            .unwrap();
        assert_eq!(
            (binding.account, binding.active, binding.incarnation),
            (account, true, 1)
        );
    }
    assert!(
        restored
            .client
            .query::<LookupIdentity>(
                Address::Directory,
                None,
                Identity {
                    connection: complete.connection,
                    identity: IdentityKey {
                        issuer: "https://other.test".into(),
                        subject: "other".into()
                    },
                }
            )
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert_eq!(
        write::<RegisterAccounts>(
            &restored.client,
            vec![IdentityKey {
                issuer: "https://other.test".into(),
                subject: "other".into(),
            }]
        )
        .await,
        unrelated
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
async fn conflicting_retained_binding_rolls_back_the_entire_preparation_batch() {
    let local = tempfile::tempdir().unwrap();
    let started = runtime::test_node(local.path(), "127.0.0.1:8788".parse().unwrap()).await;
    started.client.initialize(Address::Directory).await.unwrap();
    let origins = vec![identity("first"), identity("second")];
    let (accounts, input) = source(&started.client, origins.clone()).await;
    let mut ordered = accounts.iter().copied().zip(origins).collect::<Vec<_>>();
    ordered.sort_by_key(|(id, _)| *id);
    write::<OperatorSetBinding>(
        &started.client,
        OperatorChange {
            actor: input.actor,
            connection_version: 1,
            account: ordered[0].0,
            identity: Identity {
                connection: input.connection,
                identity: ordered[1].1.clone(),
            },
            expected_version: 0,
            active: true,
            reason: "Existing explicit mapping conflicts with retained provenance".into(),
        },
    )
    .await;
    assert_eq!(
        started
            .client
            .command::<Prepare>(
                Address::Directory,
                mutation_identity().unwrap(),
                input.clone()
            )
            .await
            .unwrap()
            .output,
        Outcome::BindingConflict
    );
    assert!(
        started
            .client
            .query::<Status>(Address::Directory, None, ())
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert!(
        started
            .client
            .query::<LookupIdentity>(
                Address::Directory,
                None,
                Identity {
                    connection: input.connection,
                    identity: ordered[0].1.clone(),
                }
            )
            .await
            .unwrap()
            .output
            .is_none()
    );
    // A rolled-back preparation cannot accidentally leave account creation fenced.
    assert_eq!(
        write::<RegisterAccounts>(&started.client, vec![identity("third")])
            .await
            .len(),
        1
    );
    runtime::finish_shutdown(
        started
            .node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}
