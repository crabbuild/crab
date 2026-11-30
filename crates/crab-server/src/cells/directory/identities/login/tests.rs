use super::*;
use crate::{
    app::mutation_identity,
    auth::connections::{
        ClientConfig, EffectiveEndpoints, ProtocolCapabilities, RuntimeSnapshot, TestEvidence,
    },
    cells::{Address, CellClient, runtime},
};

async fn write<C: Mutation>(client: &CellClient, input: C::Input) -> C::Output {
    client
        .command::<C>(Address::Directory, mutation_identity().unwrap(), input)
        .await
        .unwrap()
        .output
}

async fn activate(client: &CellClient, operator: Uuid) -> RuntimeSnapshot {
    use connections::platform::{self, lifecycle};
    let connection = Uuid::now_v7();
    let config = ClientConfig::Oidc {
        issuer: "https://login.example".into(),
        client_id: format!("crab-{connection}"),
        client_secret_file: None,
    };
    write::<platform::SetDraft>(
        client,
        platform::Change {
            actor: operator,
            connection,
            expected_version: 0,
            name: "Platform login".into(),
            client: config.clone(),
            reason: "Install test platform connection".into(),
        },
    )
    .await;
    let test = Uuid::now_v7();
    // Native tests model the trusted driver's already verified result. Actual
    // OAuth proof belongs to the separate provider/HTTP qualification journey.
    write::<lifecycle::RecordTest>(
        client,
        lifecycle::RecordTestInput {
            actor: operator,
            connection,
            expected_version: 0,
            expected_draft_version: 1,
            test,
            evidence: TestEvidence {
                client: config,
                callback: format!("https://crab.example/auth/connections/{connection}/callback"),
                secret_version: None,
                endpoints: EffectiveEndpoints::Oidc {
                    authorization_url: "https://login.example/authorize".into(),
                    token_url: "https://login.example/token".into(),
                    jwks_url: "https://login.example/jwks".into(),
                },
                capabilities: ProtocolCapabilities::Oidc {
                    token_auth: crate::auth::connections::OidcTokenAuth::None,
                    groups_scope: false,
                    can_sign_up: false,
                    authorization_response_iss_parameter_supported: false,
                },
                network_evidence: [9; 32],
            },
            reason: "Record trusted-driver fixture evidence".into(),
        },
    )
    .await;
    write::<lifecycle::Activate>(
        client,
        lifecycle::ActivateInput {
            actor: operator,
            connection,
            expected_version: 1,
            test,
            reason: "Activate tested platform login".into(),
        },
    )
    .await;
    client
        .query::<GetRuntime>(Address::Directory, None, connection)
        .await
        .unwrap()
        .output
        .unwrap()
}

async fn prepare(client: &CellClient, operator: Uuid, connection: &RuntimeSnapshot) {
    let result = write::<preparation::Prepare>(
        client,
        preparation::Input {
            connection: connection.connection,
            connection_version: connection.draft_version,
            client: connection.evidence.client.clone(),
            actor: operator,
            reason: "Qualify original platform identity source".into(),
        },
    )
    .await;
    assert!(matches!(result, preparation::Outcome::Applied(progress) if progress.complete));
}

fn login(connection: &RuntimeSnapshot) -> Input {
    Input {
        identity: Identity {
            connection: connection.connection,
            identity: IdentityKey {
                issuer: connection.evidence.client.issuer().into(),
                subject: "same-subject".into(),
            },
        },
        expected_connection: connection.digest().unwrap(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn verified_login_keeps_colliding_connections_separate_and_receipts_cannot_reenable_a_disabled_connection()
 {
    use connections::platform::lifecycle;
    let local = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let started = runtime::test_node(local.path(), address).await;
    let client = &started.client;
    client.initialize(Address::Directory).await.unwrap();
    let operator = write::<RegisterAccounts>(
        client,
        vec![IdentityKey {
            issuer: "https://original.example".into(),
            subject: "operator".into(),
        }],
    )
    .await[0];
    let first = activate(client, operator).await;
    let second = activate(client, operator).await;
    let input = login(&first);
    assert_eq!(
        write::<RegisterVerified>(client, input.clone()).await,
        Outcome::SourceNotPrepared
    );
    assert!(
        client
            .query::<LookupIdentity>(Address::Directory, None, input.identity.clone())
            .await
            .unwrap()
            .output
            .is_none()
    );
    prepare(client, operator, &first).await;
    let request = mutation_identity().unwrap();
    let committed = client
        .command::<RegisterVerified>(Address::Directory, request, input.clone())
        .await
        .unwrap();
    let Outcome::Applied(binding) = &committed.output else {
        panic!("verified login was not registered")
    };
    assert_eq!(
        write::<RegisterVerified>(client, input.clone()).await,
        Outcome::Applied(binding.clone())
    );
    let Outcome::Applied(other) = write::<RegisterVerified>(client, login(&second)).await else {
        panic!("second connection was not registered")
    };
    assert_ne!(binding.account, other.account);
    assert_eq!(
        client
            .query::<LookupAccounts>(
                Address::Directory,
                None,
                vec![input.identity.identity.clone()]
            )
            .await
            .unwrap()
            .output,
        [None]
    );
    write::<lifecycle::Disable>(
        client,
        lifecycle::DisableInput {
            actor: operator,
            connection: first.connection,
            expected_version: 2,
            reason: "Stop original connection".into(),
        },
    )
    .await;
    assert_eq!(
        write::<RegisterVerified>(client, input.clone()).await,
        Outcome::ConnectionChanged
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
    let replay = restored
        .client
        .command::<RegisterVerified>(Address::Directory, request, input)
        .await
        .unwrap();
    assert_eq!(replay, committed);
    assert!(
        restored
            .client
            .query::<GetRuntime>(Address::Directory, None, first.connection)
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert_eq!(
        restored
            .client
            .query::<GetBinding>(Address::Directory, None, other.id)
            .await
            .unwrap()
            .output,
        Some(other)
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
async fn verified_login_does_not_reactivate_or_reassign_a_reserved_binding() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let client = &runtime.client;
    client.initialize(Address::Directory).await.unwrap();
    let operator = write::<RegisterAccounts>(
        client,
        vec![IdentityKey {
            issuer: "https://original.example".into(),
            subject: "operator".into(),
        }],
    )
    .await[0];
    let connection = activate(client, operator).await;
    prepare(client, operator, &connection).await;
    let input = login(&connection);
    let Outcome::Applied(binding) = write::<RegisterVerified>(client, input.clone()).await else {
        panic!("verified login was not registered")
    };
    write::<OperatorSetBinding>(
        client,
        OperatorChange {
            actor: operator,
            connection_version: connection.draft_version,
            account: binding.account,
            identity: input.identity.clone(),
            expected_version: binding.version,
            active: false,
            reason: "Retire login binding".into(),
        },
    )
    .await;
    let revision = client
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    assert_eq!(
        write::<RegisterVerified>(client, input.clone()).await,
        Outcome::Inactive
    );
    let mut wrong = input;
    wrong.identity.identity.issuer = "https://other.example".into();
    assert_eq!(
        write::<RegisterVerified>(client, wrong).await,
        Outcome::ConnectionChanged
    );
    assert_eq!(
        client
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        revision
    );
    let current = client
        .query::<GetBinding>(Address::Directory, None, binding.id)
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(
        (current.account, current.active, current.incarnation),
        (binding.account, false, binding.incarnation)
    );
    runtime.shutdown().await.unwrap();
}
