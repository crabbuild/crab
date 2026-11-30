use super::*;
use crate::{
    app::mutation_identity,
    auth::connections::{EffectiveEndpoints, OidcTokenAuth, ProtocolCapabilities},
    cells::{
        Address, CellClient,
        directory::connections::{ClaimConnection, ClaimOutcome, ConnectionClaim, Owner},
        runtime,
    },
};

async fn bootstrap(client: &CellClient, tenant: Uuid, actor: Uuid) {
    client.initialize(Address::Tenant(tenant)).await.unwrap();
    assert!(matches!(
        client
            .command::<Bootstrap>(
                Address::Tenant(tenant),
                mutation_identity().unwrap(),
                BootstrapInput {
                    actor,
                    name: "Tenant".into(),
                },
            )
            .await
            .unwrap()
            .output,
        Change::Applied(_)
    ));
}

fn client_config() -> ClientConfig {
    ClientConfig::Oidc {
        issuer: "https://identity.test".into(),
        client_id: "tenant-client".into(),
        client_secret_file: Some(std::env::temp_dir().join("tenant-qualification-secret")),
    }
}

async fn candidate(
    client: &CellClient,
    tenant: Uuid,
    actor: Uuid,
    connection: Uuid,
) -> TestCandidate {
    client
        .query::<GetTestCandidate>(
            Address::Tenant(tenant),
            None,
            DraftKey { actor, connection },
        )
        .await
        .unwrap()
        .output
        .unwrap()
}

async fn current(client: &CellClient, tenant: Uuid, actor: Uuid, connection: Uuid) -> Status {
    client
        .query::<GetStatus>(
            Address::Tenant(tenant),
            None,
            DraftKey { actor, connection },
        )
        .await
        .unwrap()
        .output
        .unwrap()
}

async fn create(client: &CellClient, tenant: Uuid, actor: Uuid) -> Uuid {
    let connection = Uuid::now_v7();
    let claimed = client
        .command::<ClaimConnection>(
            Address::Directory,
            mutation_identity().unwrap(),
            ConnectionClaim {
                connection,
                owner: Owner::Tenant { tenant },
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(claimed, ClaimOutcome::Created));
    let draft = client
        .command::<SetDraft>(
            Address::Tenant(tenant),
            mutation_identity().unwrap(),
            ChangeDraft {
                actor,
                connection,
                expected_version: 0,
                name: "Work SSO".into(),
                client: client_config(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(draft, Change::Applied(_)));
    connection
}

fn input(candidate: &TestCandidate, actor: Uuid) -> RecordTestInput {
    RecordTestInput {
        actor,
        connection: candidate.draft.id,
        expected_version: candidate.qualification_version,
        expected_draft_version: candidate.draft.version,
        expected_operator_version: candidate.operator_version,
        expected_operator_incarnation: candidate.operator_incarnation,
        test: Uuid::now_v7(),
        // Native storage consumes trusted-driver facts; provider exchange and
        // mounted-file verification belong to the separate HTTP driver tests.
        evidence: TestEvidence {
            client: candidate.draft.client.clone(),
            callback: format!(
                "https://crab.test/auth/connections/{}/callback",
                candidate.draft.id
            ),
            secret_version: Some([7; 32]),
            endpoints: EffectiveEndpoints::Oidc {
                authorization_url: "https://identity.test/authorize".into(),
                token_url: "https://identity.test/token".into(),
                jwks_url: "https://identity.test/keys".into(),
            },
            capabilities: ProtocolCapabilities::Oidc {
                token_auth: OidcTokenAuth::Basic,
                groups_scope: false,
                can_sign_up: false,
                authorization_response_iss_parameter_supported: true,
            },
            network_evidence: [8; 32],
        },
        reason: "Verify customer SSO registration".into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tested_draft_and_immutable_result_survive_restart_without_reactivating_changed_configuration()
 {
    let local = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let started = runtime::test_node(local.path(), address).await;
    let tenant = Uuid::now_v7();
    let actor = Uuid::now_v7();
    let target = Address::Tenant(tenant);
    bootstrap(&started.client, tenant, actor).await;
    started.client.initialize(Address::Directory).await.unwrap();
    let connection = create(&started.client, tenant, actor).await;
    let initial = candidate(&started.client, tenant, actor, connection).await;
    assert_eq!(initial.tenant, tenant);
    assert_eq!(initial.qualification_version, 1);
    assert!(
        !current(&started.client, tenant, actor, connection)
            .await
            .matches_current
    );
    let mut input = input(&initial, actor);
    // Management accepts 512 characters and surrounding whitespace. Recording
    // the earned result must apply that same policy after the provider exchange.
    input.reason = format!(" {} ", "x".repeat(510));
    let identity = mutation_identity().unwrap();
    let recorded = started
        .client
        .command::<RecordTest>(target, identity, input.clone())
        .await
        .unwrap();
    assert!(
        matches!(&recorded.output, Outcome::Applied(status) if status.matches_current && status.tested == Some(input.test))
    );
    let historical = started
        .client
        .query::<GetTestReceipt>(
            target,
            Some(recorded.receipt),
            TestKey {
                actor,
                connection,
                test: input.test,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let historical_bytes = serde_json::to_vec(&historical).unwrap();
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
            .command::<RecordTest>(target, identity, input.clone())
            .await
            .unwrap(),
        recorded
    );
    assert_eq!(
        restored
            .client
            .command::<RecordTest>(target, mutation_identity().unwrap(), input.clone())
            .await
            .unwrap()
            .output,
        recorded.output
    );
    let before_rename = current(&restored.client, tenant, actor, connection).await;
    restored
        .client
        .command::<SetDraft>(
            target,
            mutation_identity().unwrap(),
            ChangeDraft {
                actor,
                connection,
                expected_version: 1,
                name: "Renamed SSO".into(),
                client: initial.draft.client.clone(),
            },
        )
        .await
        .unwrap();
    let renamed = current(&restored.client, tenant, actor, connection).await;
    assert!(renamed.matches_current);
    assert_eq!(renamed.version, before_rename.version);
    assert_eq!(renamed.tested_draft_version, Some(1));
    assert_eq!(renamed.draft_version, 2);
    // A pending test captured before a name edit is still a stale draft.
    let mut pending = input.clone();
    pending.test = Uuid::now_v7();
    pending.expected_version = renamed.version;
    assert_eq!(
        restored
            .client
            .command::<RecordTest>(target, mutation_identity().unwrap(), pending)
            .await
            .unwrap()
            .output,
        Outcome::Conflict
    );
    let mut client = initial.draft.client.clone();
    if let ClientConfig::Oidc { client_id, .. } = &mut client {
        *client_id = "replacement-client".into();
    }
    restored
        .client
        .command::<SetDraft>(
            target,
            mutation_identity().unwrap(),
            ChangeDraft {
                actor,
                connection,
                expected_version: 2,
                name: "Renamed SSO".into(),
                client,
            },
        )
        .await
        .unwrap();
    let changed = current(&restored.client, tenant, actor, connection).await;
    assert!(!changed.matches_current);
    assert_eq!(changed.tested, None);
    assert_eq!(changed.version, renamed.version + 1);
    assert_eq!(
        restored
            .client
            .command::<RecordTest>(target, mutation_identity().unwrap(), input.clone())
            .await
            .unwrap()
            .output,
        recorded.output
    );
    assert_eq!(
        current(&restored.client, tenant, actor, connection).await,
        changed
    );
    let saved = restored
        .client
        .query::<GetTestReceipt>(
            target,
            None,
            TestKey {
                actor,
                connection,
                test: input.test,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(serde_json::to_vec(&saved).unwrap(), historical_bytes);
    let mut collision = input.clone();
    collision.reason = "Different intent under the same test ID".into();
    assert_eq!(
        restored
            .client
            .command::<RecordTest>(target, mutation_identity().unwrap(), collision)
            .await
            .unwrap()
            .output,
        Outcome::Conflict
    );
    let audit = restored
        .client
        .query::<ListAudit>(target, None, AuditQuery { actor, after: None })
        .await
        .unwrap()
        .output;
    assert_eq!(
        audit
            .items
            .iter()
            .filter(|event| matches!(event.action, Action::ConnectionTested { .. }))
            .count(),
        1
    );
    let redacted = serde_json::to_value(changed).unwrap();
    assert_eq!(redacted.as_object().unwrap().len(), 7);
    assert!(redacted.get("evidence").is_none());
    assert!(redacted.get("client").is_none());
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
async fn administrator_revision_fences_precede_old_transport_and_domain_receipts() {
    let started = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let client = &started.client;
    let tenant = Uuid::now_v7();
    let actor = Uuid::now_v7();
    let replacement = Uuid::now_v7();
    let target = Address::Tenant(tenant);
    bootstrap(client, tenant, actor).await;
    client.initialize(Address::Directory).await.unwrap();
    let connection = create(client, tenant, actor).await;
    let first = candidate(client, tenant, actor, connection).await;
    let captured = input(&first, actor);
    let identity = mutation_identity().unwrap();
    client
        .command::<RecordTest>(target, identity, captured.clone())
        .await
        .unwrap();
    for change in [
        AccountChange {
            actor,
            account: replacement,
            expected_version: 0,
            active: true,
            administrator: true,
        },
        AccountChange {
            actor: replacement,
            account: actor,
            expected_version: 1,
            active: false,
            administrator: false,
        },
    ] {
        assert!(matches!(
            client
                .command::<SetAccount>(target, mutation_identity().unwrap(), change)
                .await
                .unwrap()
                .output,
            Change::Applied(_)
        ));
    }
    assert!(matches!(
        client
            .command::<RecordTest>(target, identity, captured.clone())
            .await,
        Err(Error::AccessDenied)
    ));
    assert!(matches!(
        client
            .query::<GetTestReceipt>(
                target,
                None,
                TestKey {
                    actor,
                    connection,
                    test: captured.test
                }
            )
            .await,
        Err(Error::AccessDenied)
    ));
    client
        .command::<SetAccount>(
            target,
            mutation_identity().unwrap(),
            AccountChange {
                actor: replacement,
                account: actor,
                expected_version: 2,
                active: true,
                administrator: true,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        client
            .command::<RecordTest>(target, identity, captured.clone())
            .await,
        Err(Error::AccessDenied)
    ));
    assert!(matches!(
        client
            .command::<RecordTest>(target, mutation_identity().unwrap(), captured.clone())
            .await,
        Err(Error::AccessDenied)
    ));
    let fresh = candidate(client, tenant, actor, connection).await;
    assert_eq!(fresh.operator_version, 3);
    assert_eq!(fresh.operator_incarnation, first.operator_incarnation + 1);
    // Historical results are facts visible to any current administrator, but
    // reading one cannot revive the authority of its original operator.
    let historical = client
        .query::<GetTestReceipt>(
            target,
            None,
            TestKey {
                actor: replacement,
                connection,
                test: captured.test,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(historical.actor, actor);
    let result = client
        .command::<RecordTest>(target, mutation_identity().unwrap(), input(&fresh, actor))
        .await
        .unwrap()
        .output;
    assert!(matches!(result, Outcome::Applied(_)));
    let pending = input(&candidate(client, tenant, actor, connection).await, actor);
    for (expected_version, administrator) in [(3, false), (4, true)] {
        client
            .command::<SetAccount>(
                target,
                mutation_identity().unwrap(),
                AccountChange {
                    actor: replacement,
                    account: actor,
                    expected_version,
                    active: true,
                    administrator,
                },
            )
            .await
            .unwrap();
    }
    let reapproved = candidate(client, tenant, actor, connection).await;
    assert_eq!(reapproved.operator_version, 5);
    assert_eq!(reapproved.operator_incarnation, fresh.operator_incarnation);
    assert!(matches!(
        client
            .command::<RecordTest>(target, mutation_identity().unwrap(), pending)
            .await,
        Err(Error::AccessDenied)
    ));
    started.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_proof_and_cross_tenant_authority_cannot_record_or_expose_a_test() {
    let started = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let client = &started.client;
    let tenant = Uuid::now_v7();
    let other = Uuid::now_v7();
    let actor = Uuid::now_v7();
    let stranger = Uuid::now_v7();
    let target = Address::Tenant(tenant);
    bootstrap(client, tenant, actor).await;
    bootstrap(client, other, stranger).await;
    client.initialize(Address::Directory).await.unwrap();
    let connection = create(client, tenant, actor).await;
    let captured = input(&candidate(client, tenant, actor, connection).await, actor);
    let before = client
        .query::<Get>(target, None, Caller { actor })
        .await
        .unwrap()
        .output;
    let mut stale = captured.clone();
    stale.expected_version += 1;
    assert_eq!(
        client
            .command::<RecordTest>(target, mutation_identity().unwrap(), stale)
            .await
            .unwrap()
            .output,
        Outcome::Conflict
    );
    let mut wrong_client = captured.clone();
    if let ClientConfig::Oidc { client_id, .. } = &mut wrong_client.evidence.client {
        *client_id = "wrong-client".into();
    }
    assert_eq!(
        client
            .command::<RecordTest>(target, mutation_identity().unwrap(), wrong_client)
            .await
            .unwrap()
            .output,
        Outcome::Conflict
    );
    let mut secret = captured.clone();
    secret.evidence.secret_version = None;
    assert!(matches!(
        client
            .command::<RecordTest>(target, mutation_identity().unwrap(), secret)
            .await,
        Err(Error::Invalid(_))
    ));
    let mut github = captured.clone();
    github.evidence.client = ClientConfig::GitHub {
        issuer: "https://github.com".into(),
        client_id: "github-client".into(),
        client_secret_file: std::env::temp_dir().join("github-secret"),
        endpoints: crate::GitHubConfig::default(),
    };
    github.evidence.capabilities = ProtocolCapabilities::GitHub;
    assert!(matches!(
        client
            .command::<RecordTest>(target, mutation_identity().unwrap(), github)
            .await,
        Err(Error::Invalid(_))
    ));
    let mut callback = captured.clone();
    callback.evidence.callback = format!(
        "https://crab.test/auth/connections/{}/callback",
        Uuid::now_v7()
    );
    assert!(matches!(
        client
            .command::<RecordTest>(target, mutation_identity().unwrap(), callback)
            .await,
        Err(Error::Invalid(_))
    ));
    let mut foreign = captured.clone();
    foreign.actor = stranger;
    assert!(matches!(
        client
            .command::<RecordTest>(target, mutation_identity().unwrap(), foreign.clone())
            .await,
        Err(Error::AccessDenied)
    ));
    assert_eq!(
        client
            .command::<RecordTest>(
                Address::Tenant(other),
                mutation_identity().unwrap(),
                foreign
            )
            .await
            .unwrap()
            .output,
        Outcome::UnknownConnection
    );
    assert!(matches!(
        client
            .query::<GetStatus>(
                target,
                None,
                DraftKey {
                    actor: stranger,
                    connection
                }
            )
            .await,
        Err(Error::AccessDenied)
    ));
    let claimed = client
        .command::<ClaimConnection>(
            Address::Directory,
            mutation_identity().unwrap(),
            ConnectionClaim {
                connection,
                owner: Owner::Platform,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(claimed, ClaimOutcome::Conflict);
    assert_eq!(
        client
            .query::<Get>(target, None, Caller { actor })
            .await
            .unwrap()
            .output,
        before
    );
    assert!(
        !current(client, tenant, actor, connection)
            .await
            .matches_current
    );
    assert!(
        client
            .query::<GetTestReceipt>(
                target,
                None,
                TestKey {
                    actor,
                    connection,
                    test: captured.test
                }
            )
            .await
            .unwrap()
            .output
            .is_none()
    );
    started.shutdown().await.unwrap();
}
