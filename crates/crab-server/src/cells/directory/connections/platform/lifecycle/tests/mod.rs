use super::*;
use crate::{
    app::mutation_identity,
    auth::connections::{ClientConfig, EffectiveEndpoints, ProtocolCapabilities},
    cells::{Address, CellClient, runtime},
};
use std::sync::Arc;

async fn initialize(client: &Arc<CellClient>) -> (Uuid, Uuid, ClientConfig) {
    client.initialize(Address::Directory).await.unwrap();
    let actor = client
        .command::<RegisterAccounts>(
            Address::Directory,
            mutation_identity().unwrap(),
            vec![IdentityKey {
                issuer: "https://original.example".into(),
                subject: "operator".into(),
            }],
        )
        .await
        .unwrap()
        .output[0];
    let connection = Uuid::now_v7();
    let client_config = ClientConfig::Oidc {
        issuer: "https://login.example".into(),
        client_id: "crab".into(),
        client_secret_file: None,
    };
    client
        .command::<super::super::SetDraft>(
            Address::Directory,
            mutation_identity().unwrap(),
            super::super::Change {
                actor,
                connection,
                expected_version: 0,
                name: "Platform sign-in".into(),
                client: client_config.clone(),
                reason: "Create original registration".into(),
            },
        )
        .await
        .unwrap();
    (actor, connection, client_config)
}

fn evidence(connection: Uuid, client: ClientConfig) -> TestEvidence {
    TestEvidence {
        client,
        callback: format!("https://crab.example/auth/connections/{connection}/callback"),
        secret_version: None,
        endpoints: EffectiveEndpoints::Oidc {
            authorization_url: "https://login.example/authorize".into(),
            token_url: "https://login.example/token".into(),
            jwks_url: "https://login.example/jwks".into(),
        },
        capabilities: ProtocolCapabilities::Oidc {
            token_auth: crate::auth::connections::OidcTokenAuth::None,
            groups_scope: true,
            can_sign_up: true,
            authorization_response_iss_parameter_supported: false,
        },
        network_evidence: [9; 32],
    }
}

fn tested(
    actor: Uuid,
    connection: Uuid,
    client: ClientConfig,
    version: u64,
    draft_version: u64,
) -> RecordTestInput {
    RecordTestInput {
        actor,
        connection,
        expected_version: version,
        expected_draft_version: draft_version,
        test: Uuid::now_v7(),
        evidence: evidence(connection, client),
        reason: "Record trusted-driver fixture evidence".into(),
    }
}

fn activation(actor: Uuid, connection: Uuid, version: u64, test: Uuid) -> ActivateInput {
    ActivateInput {
        actor,
        connection,
        expected_version: version,
        test,
        reason: "Activate exact tested registration".into(),
    }
}

fn applied(outcome: Outcome) -> State {
    let Outcome::Applied(state) = outcome else {
        panic!("expected applied lifecycle transition");
    };
    state
}

#[tokio::test(flavor = "multi_thread")]
async fn activation_requires_current_test_and_disable_fences_replayed_activation() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let (actor, connection, client) = initialize(&runtime.client).await;
    assert_eq!(
        runtime
            .client
            .command::<Activate>(
                Address::Directory,
                mutation_identity().unwrap(),
                activation(actor, connection, 0, Uuid::now_v7())
            )
            .await
            .unwrap()
            .output,
        Outcome::TestRequired
    );
    let candidate = runtime
        .client
        .query::<GetTestCandidate>(Address::Directory, None, connection)
        .await
        .unwrap()
        .output
        .unwrap();
    let stopped = applied(
        runtime
            .client
            .command::<Disable>(
                Address::Directory,
                mutation_identity().unwrap(),
                DisableInput {
                    actor,
                    connection,
                    expected_version: candidate.lifecycle_version,
                    reason: "Cancel an in-flight candidate test".into(),
                },
            )
            .await
            .unwrap()
            .output,
    );
    assert_eq!(
        runtime
            .client
            .command::<RecordTest>(
                Address::Directory,
                mutation_identity().unwrap(),
                tested(
                    actor,
                    connection,
                    client.clone(),
                    candidate.lifecycle_version,
                    candidate.draft.version
                )
            )
            .await
            .unwrap()
            .output,
        Outcome::Conflict
    );
    let first = tested(actor, connection, client.clone(), stopped.version, 1);
    let state = applied(
        runtime
            .client
            .command::<RecordTest>(
                Address::Directory,
                mutation_identity().unwrap(),
                first.clone(),
            )
            .await
            .unwrap()
            .output,
    );
    let activation_request = mutation_identity().unwrap();
    let activate = activation(actor, connection, state.version, first.test);
    let activated = runtime
        .client
        .command::<Activate>(Address::Directory, activation_request, activate.clone())
        .await
        .unwrap();
    let active = runtime
        .client
        .query::<GetRuntime>(Address::Directory, None, connection)
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(active.evidence, first.evidence);
    assert_eq!(active.owner, Owner::Platform);
    assert!(active.evidence.capabilities.can_sign_up());
    assert!(active.evidence.capabilities.groups_scope());

    let state = applied(activated.output.clone());
    let mut second = tested(actor, connection, client, state.version, 1);
    second.evidence.network_evidence = [8; 32];
    second.evidence.capabilities = ProtocolCapabilities::Oidc {
        token_auth: crate::auth::connections::OidcTokenAuth::None,
        groups_scope: false,
        can_sign_up: false,
        authorization_response_iss_parameter_supported: false,
    };
    let state = applied(
        runtime
            .client
            .command::<RecordTest>(
                Address::Directory,
                mutation_identity().unwrap(),
                second.clone(),
            )
            .await
            .unwrap()
            .output,
    );
    assert_eq!(
        runtime
            .client
            .query::<GetRuntime>(Address::Directory, None, connection)
            .await
            .unwrap()
            .output,
        Some(active.clone())
    );
    let disabled = applied(
        runtime
            .client
            .command::<Disable>(
                Address::Directory,
                mutation_identity().unwrap(),
                DisableInput {
                    actor,
                    connection,
                    expected_version: state.version,
                    reason: "Stop platform sign-in".into(),
                },
            )
            .await
            .unwrap()
            .output,
    );
    assert!(
        runtime
            .client
            .query::<GetRuntime>(Address::Directory, None, connection)
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert_eq!(
        runtime
            .client
            .command::<Activate>(Address::Directory, activation_request, activate)
            .await
            .unwrap(),
        activated
    );
    assert!(
        runtime
            .client
            .query::<GetRuntime>(Address::Directory, None, connection)
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert_eq!(
        runtime
            .client
            .command::<Activate>(
                Address::Directory,
                mutation_identity().unwrap(),
                activation(actor, connection, disabled.version, first.test)
            )
            .await
            .unwrap()
            .output,
        Outcome::TestRequired
    );
    runtime
        .client
        .command::<Activate>(
            Address::Directory,
            mutation_identity().unwrap(),
            activation(actor, connection, disabled.version, second.test),
        )
        .await
        .unwrap();
    let replacement = runtime
        .client
        .query::<GetRuntime>(Address::Directory, None, connection)
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(replacement.generation > active.generation);
    assert!(!replacement.evidence.capabilities.can_sign_up());
    assert!(!replacement.evidence.capabilities.groups_scope());
    assert_ne!(replacement.digest().unwrap(), active.digest().unwrap());
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn draft_replacement_atomically_clears_test_and_active_generation() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let (actor, connection, client) = initialize(&runtime.client).await;
    let initial = tested(actor, connection, client.clone(), 0, 1);
    let state = applied(
        runtime
            .client
            .command::<RecordTest>(
                Address::Directory,
                mutation_identity().unwrap(),
                initial.clone(),
            )
            .await
            .unwrap()
            .output,
    );
    runtime
        .client
        .command::<Activate>(
            Address::Directory,
            mutation_identity().unwrap(),
            activation(actor, connection, state.version, initial.test),
        )
        .await
        .unwrap();
    let before = runtime
        .client
        .query::<GetRuntime>(Address::Directory, None, connection)
        .await
        .unwrap()
        .output
        .unwrap();
    let original_test = runtime
        .client
        .query::<GetTestReceipt>(
            Address::Directory,
            None,
            TestKey {
                connection,
                test: initial.test,
            },
        )
        .await
        .unwrap()
        .output;
    let mut next_client = client;
    let ClientConfig::Oidc { client_id, .. } = &mut next_client else {
        panic!("OIDC fixture");
    };
    *client_id = "replacement-registration".into();
    runtime
        .client
        .command::<super::super::SetDraft>(
            Address::Directory,
            mutation_identity().unwrap(),
            super::super::Change {
                actor,
                connection,
                expected_version: 1,
                name: "Replacement".into(),
                client: next_client.clone(),
                reason: "Replace registration".into(),
            },
        )
        .await
        .unwrap();
    let cleared = runtime
        .client
        .query::<GetLifecycle>(Address::Directory, None, connection)
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(cleared.active.is_none() && cleared.tested.is_none());
    assert_eq!(
        runtime
            .client
            .query::<GetTestReceipt>(
                Address::Directory,
                None,
                TestKey {
                    connection,
                    test: initial.test
                }
            )
            .await
            .unwrap()
            .output,
        original_test
    );
    assert!(
        runtime
            .client
            .query::<GetRuntime>(Address::Directory, None, connection)
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert_eq!(
        runtime
            .client
            .command::<Activate>(
                Address::Directory,
                mutation_identity().unwrap(),
                activation(actor, connection, cleared.version, initial.test)
            )
            .await
            .unwrap()
            .output,
        Outcome::TestRequired
    );
    let stale = tested(actor, connection, next_client.clone(), cleared.version, 1);
    assert_eq!(
        runtime
            .client
            .command::<RecordTest>(Address::Directory, mutation_identity().unwrap(), stale)
            .await
            .unwrap()
            .output,
        Outcome::Conflict
    );
    let replacement = tested(actor, connection, next_client, cleared.version, 2);
    let state = applied(
        runtime
            .client
            .command::<RecordTest>(
                Address::Directory,
                mutation_identity().unwrap(),
                replacement.clone(),
            )
            .await
            .unwrap()
            .output,
    );
    runtime
        .client
        .command::<Activate>(
            Address::Directory,
            mutation_identity().unwrap(),
            activation(actor, connection, state.version, replacement.test),
        )
        .await
        .unwrap();
    let after = runtime
        .client
        .query::<GetRuntime>(Address::Directory, None, connection)
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(after.draft_version, 2);
    assert!(after.generation > before.generation);
    let audit = runtime
        .client
        .query::<ReadLifecycleAudit>(
            Address::Directory,
            None,
            AuditQuery {
                connection,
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
            .filter(|event| event.action == Action::ConfigurationChanged)
            .count(),
        1
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn substituted_callback_registration_secret_or_protocol_cannot_be_recorded_as_a_test() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let (actor, connection, client) = initialize(&runtime.client).await;
    let input = tested(actor, connection, client, 0, 1);
    let before = runtime
        .client
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    let mut bad_callback = input.clone();
    bad_callback.evidence.callback = format!(
        "https://crab.example/auth/connections/{}/callback",
        Uuid::now_v7()
    );
    let mut bad_secret = input.clone();
    bad_secret.evidence.secret_version = Some([3; 32]);
    let mut bad_protocol = input.clone();
    bad_protocol.evidence.endpoints = EffectiveEndpoints::GitHub {
        authorize_url: "https://github.com/login/oauth/authorize".into(),
        token_url: "https://github.com/login/oauth/access_token".into(),
        api_url: "https://api.github.com/".into(),
    };
    let mut bad_capabilities = input.clone();
    bad_capabilities.evidence.capabilities = ProtocolCapabilities::GitHub;
    for invalid in [bad_callback, bad_secret, bad_protocol, bad_capabilities] {
        assert!(
            runtime
                .client
                .command::<RecordTest>(Address::Directory, mutation_identity().unwrap(), invalid)
                .await
                .is_err()
        );
    }
    let mut bad_registration = input;
    let ClientConfig::Oidc { client_id, .. } = &mut bad_registration.evidence.client else {
        panic!("OIDC fixture");
    };
    *client_id = "another-client".into();
    assert_eq!(
        runtime
            .client
            .command::<RecordTest>(
                Address::Directory,
                mutation_identity().unwrap(),
                bad_registration
            )
            .await
            .unwrap()
            .output,
        Outcome::Conflict
    );
    assert_eq!(
        runtime
            .client
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        before
    );
    assert!(
        runtime
            .client
            .query::<GetLifecycle>(Address::Directory, None, connection)
            .await
            .unwrap()
            .output
            .is_none()
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn tested_active_snapshot_and_exact_command_receipts_survive_native_restart() {
    let directory = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let started = runtime::test_node(directory.path(), address).await;
    let (actor, connection, client) = initialize(&started.client).await;
    let input = tested(actor, connection, client, 0, 1);
    let request = mutation_identity().unwrap();
    let saved = started
        .client
        .command::<RecordTest>(Address::Directory, request, input.clone())
        .await
        .unwrap();
    let state = applied(saved.output.clone());
    started
        .client
        .command::<Activate>(
            Address::Directory,
            mutation_identity().unwrap(),
            activation(actor, connection, state.version, input.test),
        )
        .await
        .unwrap();
    let active = started
        .client
        .query::<GetRuntime>(Address::Directory, None, connection)
        .await
        .unwrap()
        .output;
    runtime::finish_shutdown(
        started
            .node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
    let restarted = runtime::test_node(directory.path(), address).await;
    assert_eq!(
        restarted
            .client
            .command::<RecordTest>(Address::Directory, request, input)
            .await
            .unwrap(),
        saved
    );
    assert_eq!(
        restarted
            .client
            .query::<GetRuntime>(Address::Directory, None, connection)
            .await
            .unwrap()
            .output,
        active
    );
    let audit = restarted
        .client
        .query::<ReadLifecycleAudit>(
            Address::Directory,
            None,
            AuditQuery {
                connection,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(audit.items.len(), 2);
    runtime::finish_shutdown(
        restarted
            .node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn github_activation_binds_exact_endpoints_and_opaque_mounted_secret_version() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let (actor, _, _) = initialize(&runtime.client).await;
    // Protocol is immutable per UUID; this provider needs a separate draft.
    let connection = Uuid::now_v7();
    let endpoints = crate::GitHubConfig::default();
    let client = ClientConfig::GitHub {
        issuer: "https://github.com".into(),
        client_id: "crab-github".into(),
        client_secret_file: "/run/secrets/crab/github".into(),
        endpoints: endpoints.clone(),
    };
    runtime
        .client
        .command::<super::super::SetDraft>(
            Address::Directory,
            mutation_identity().unwrap(),
            super::super::Change {
                actor,
                connection,
                expected_version: 0,
                name: "Platform GitHub".into(),
                client: client.clone(),
                reason: "Test GitHub registration".into(),
            },
        )
        .await
        .unwrap();
    let mut input = tested(actor, connection, client, 0, 1);
    input.evidence.secret_version = Some([7; 32]);
    input.evidence.capabilities = ProtocolCapabilities::GitHub;
    input.evidence.endpoints = EffectiveEndpoints::GitHub {
        authorize_url: endpoints.authorize_url,
        token_url: endpoints.token_url,
        api_url: endpoints.api_url,
    };
    let mut substituted = input.clone();
    let EffectiveEndpoints::GitHub { api_url, .. } = &mut substituted.evidence.endpoints else {
        panic!("GitHub fixture");
    };
    *api_url = "https://other.example/api/".into();
    assert!(
        runtime
            .client
            .command::<RecordTest>(
                Address::Directory,
                mutation_identity().unwrap(),
                substituted
            )
            .await
            .is_err()
    );
    assert!(
        runtime
            .client
            .query::<GetLifecycle>(Address::Directory, None, connection)
            .await
            .unwrap()
            .output
            .is_none()
    );
    let state = applied(
        runtime
            .client
            .command::<RecordTest>(
                Address::Directory,
                mutation_identity().unwrap(),
                input.clone(),
            )
            .await
            .unwrap()
            .output,
    );
    runtime
        .client
        .command::<Activate>(
            Address::Directory,
            mutation_identity().unwrap(),
            activation(actor, connection, state.version, input.test),
        )
        .await
        .unwrap();
    let active = runtime
        .client
        .query::<GetRuntime>(Address::Directory, None, connection)
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(active.evidence, input.evidence);
    runtime.shutdown().await.unwrap();
}

mod listing;
