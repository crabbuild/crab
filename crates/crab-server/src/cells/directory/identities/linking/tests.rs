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
        client_id: "crab".into(),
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

struct Fixture {
    runtime: std::sync::Arc<runtime::TestRuntime>,
    operator: Uuid,
    source: RuntimeSnapshot,
    target: RuntimeSnapshot,
    parent: Binding,
}
async fn fixture() -> Fixture {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let (operator, source, target, parent) = setup(&runtime.client).await;
    Fixture {
        runtime,
        operator,
        source,
        target,
        parent,
    }
}
async fn setup(client: &CellClient) -> (Uuid, RuntimeSnapshot, RuntimeSnapshot, Binding) {
    client.initialize(Address::Directory).await.unwrap();
    let operator = write::<RegisterAccounts>(
        client,
        vec![IdentityKey {
            issuer: "https://login.example".into(),
            subject: "operator".into(),
        }],
    )
    .await[0];
    let source = activate(client, operator).await;
    prepare(client, operator, &source).await;
    let parent = client
        .query::<LookupIdentity>(
            Address::Directory,
            None,
            Identity {
                connection: source.connection,
                identity: IdentityKey {
                    issuer: source.evidence.client.issuer().into(),
                    subject: "operator".into(),
                },
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let target = activate(client, operator).await;
    (operator, source, target, parent)
}
async fn input(f: &Fixture) -> Input {
    input_for(&f.runtime.client, &f.source, &f.target, &f.parent).await
}
async fn input_for(
    client: &CellClient,
    source: &RuntimeSnapshot,
    target: &RuntimeSnapshot,
    parent: &Binding,
) -> Input {
    let progress = client
        .query::<preparation::Status>(Address::Directory, None, ())
        .await
        .unwrap()
        .output
        .unwrap();
    let now = u64::try_from(crate::cells::unix_now_ms().unwrap()).unwrap() / 1000;
    Input {
        request: Uuid::now_v7(),
        initiator: ExistingIdentity {
            binding: parent.clone(),
            connection: source.digest().unwrap(),
        },
        step_up: ExistingIdentity {
            binding: parent.clone(),
            connection: source.digest().unwrap(),
        },
        target: Identity {
            connection: target.connection,
            identity: IdentityKey {
                issuer: target.evidence.client.issuer().into(),
                subject: "added-identity".into(),
            },
        },
        target_connection: target.digest().unwrap(),
        preparation: progress.completed_digest().unwrap(),
        auth_time: now,
        source_requested_at: now,
        source_fence: SourceFence {
            account: parent.account,
            connection: parent.identity.connection,
            binding: parent.id,
            generation: Uuid::now_v7(),
            revision: 0,
        },
        source_verified_at: now,
        target_verified_at: now,
        proof: [9; 32],
    }
}
async fn audit(f: &Fixture) -> Vec<Event> {
    f.runtime
        .client
        .query::<ReadLinkAudit>(
            Address::Directory,
            None,
            AuditQuery {
                account: f.operator,
                after: None,
            },
        )
        .await
        .unwrap()
        .output
        .items
}

#[tokio::test(flavor = "multi_thread")]
async fn linking_preserves_the_initiating_account_and_exact_intent_and_writes_one_user_audit() {
    let f = fixture().await;
    let input = input(&f).await;
    let client = &f.runtime.client;
    let request = mutation_identity().unwrap();
    let committed = client
        .command::<LinkVerified>(Address::Directory, request, input.clone())
        .await
        .unwrap();
    let Outcome::Applied {
        binding,
        created: true,
    } = committed.output.clone()
    else {
        panic!("link refused")
    };
    assert_eq!(binding.account, f.operator);
    assert_eq!(
        client
            .command::<LinkVerified>(Address::Directory, request, input.clone())
            .await
            .unwrap()
            .output,
        committed.output
    );
    assert_eq!(
        write::<LinkVerified>(client, input.clone()).await,
        committed.output
    );
    assert_eq!(audit(&f).await.len(), 1);
    assert_eq!(audit(&f).await[0].input, input);
    assert_eq!(
        client
            .query::<LookupAccounts>(
                Address::Directory,
                None,
                vec![input.target.identity.clone()]
            )
            .await
            .unwrap()
            .output,
        vec![None]
    );
    let page = client
        .query::<ListAccountBindings>(
            Address::Directory,
            None,
            AccountQuery {
                account: f.operator,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(page.items.len(), 2);
    let mut changed = input.clone();
    changed.target.identity.subject = "another-identity".into();
    assert!(matches!(
        client
            .command::<LinkVerified>(
                Address::Directory,
                mutation_identity().unwrap(),
                changed.clone()
            )
            .await,
        Err(Error::RequestConflict)
    ));
    assert!(
        client
            .query::<LookupIdentity>(Address::Directory, None, changed.target)
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert_eq!(audit(&f).await.len(), 1);
    f.runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn active_other_accounts_and_retired_same_account_reservations_cannot_be_reassigned_or_reactivated()
 {
    for retired in [false, true] {
        let f = fixture().await;
        let input = input(&f).await;
        let client = &f.runtime.client;
        let binding = if retired {
            let Outcome::Applied { binding, .. } =
                write::<LinkVerified>(client, input.clone()).await
            else {
                panic!("link refused")
            };
            let crate::cells::directory::identities::Outcome::Applied(retired) =
                write::<OperatorSetBinding>(
                    client,
                    OperatorChange {
                        actor: f.operator,
                        connection_version: f.target.draft_version,
                        account: f.operator,
                        identity: input.target.clone(),
                        expected_version: binding.version,
                        active: false,
                        reason: "Retire an exact account login method".into(),
                    },
                )
                .await
            else {
                panic!("retirement refused")
            };
            retired
        } else {
            let login::Outcome::Applied(binding) = write::<login::RegisterVerified>(
                client,
                login::Input {
                    identity: input.target.clone(),
                    expected_connection: f.target.digest().unwrap(),
                },
            )
            .await
            else {
                panic!("registration refused")
            };
            binding
        };
        let before = audit(&f).await;
        let mut fresh = input.clone();
        fresh.request = Uuid::now_v7();
        assert_eq!(
            write::<LinkVerified>(client, fresh).await,
            Outcome::IdentityUnavailable
        );
        assert_eq!(
            client
                .query::<LookupIdentity>(Address::Directory, None, input.target)
                .await
                .unwrap()
                .output,
            Some(binding)
        );
        assert_eq!(audit(&f).await, before);
        f.runtime.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn old_proof_and_held_or_reactivated_bindings_cannot_replay_a_successful_link() {
    let f = fixture().await;
    let mut captured = input(&f).await;
    let client = &f.runtime.client;
    let mut stale = captured.clone();
    stale.auth_time = stale.auth_time.saturating_sub(MAX_AUTH_AGE + 1);
    assert!(matches!(
        client
            .command::<LinkVerified>(Address::Directory, mutation_identity().unwrap(), stale)
            .await,
        Err(Error::AccessDenied)
    ));
    assert!(audit(&f).await.is_empty());
    let request = mutation_identity().unwrap();
    client
        .command::<LinkVerified>(Address::Directory, request, captured.clone())
        .await
        .unwrap();
    let crate::cells::directory::identities::Outcome::Applied(held) = write::<OperatorSetBinding>(
        client,
        OperatorChange {
            actor: f.operator,
            connection_version: f.source.draft_version,
            account: f.operator,
            identity: f.parent.identity.clone(),
            expected_version: f.parent.version,
            active: false,
            reason: "Stop initiating login during pending response".into(),
        },
    )
    .await
    else {
        panic!("stop refused")
    };
    assert!(matches!(
        client
            .command::<LinkVerified>(Address::Directory, request, captured.clone())
            .await,
        Err(Error::AccessDenied)
    ));
    write::<OperatorSetBinding>(
        client,
        OperatorChange {
            actor: f.operator,
            connection_version: f.source.draft_version,
            account: f.operator,
            identity: f.parent.identity.clone(),
            expected_version: held.version,
            active: true,
            reason: "Require new proof after initiating login retirement".into(),
        },
    )
    .await;
    assert!(matches!(
        client
            .command::<LinkVerified>(Address::Directory, request, captured.clone())
            .await,
        Err(Error::AccessDenied)
    ));
    assert_eq!(audit(&f).await.len(), 1);
    captured.request = Uuid::now_v7();
    assert!(matches!(
        client
            .command::<LinkVerified>(Address::Directory, mutation_identity().unwrap(), captured)
            .await,
        Err(Error::AccessDenied)
    ));
    f.runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn disable_and_reenable_changes_the_target_generation_before_saved_result_replay() {
    use connections::platform::lifecycle;
    let f = fixture().await;
    let captured = input(&f).await;
    let client = &f.runtime.client;
    let request = mutation_identity().unwrap();
    client
        .command::<LinkVerified>(Address::Directory, request, captured.clone())
        .await
        .unwrap();
    write::<lifecycle::Disable>(
        client,
        lifecycle::DisableInput {
            actor: f.operator,
            connection: f.target.connection,
            expected_version: 2,
            reason: "Stop target before reply recovery".into(),
        },
    )
    .await;
    assert!(matches!(
        client
            .command::<LinkVerified>(Address::Directory, request, captured.clone())
            .await,
        Err(Error::AccessDenied)
    ));
    write::<lifecycle::Activate>(
        client,
        lifecycle::ActivateInput {
            actor: f.operator,
            connection: f.target.connection,
            expected_version: 3,
            test: f.target.test,
            reason: "Reenable only with a new generation".into(),
        },
    )
    .await;
    assert!(matches!(
        client
            .command::<LinkVerified>(Address::Directory, request, captured)
            .await,
        Err(Error::AccessDenied)
    ));
    assert_eq!(audit(&f).await.len(), 1);
    f.runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unobserved_committed_result_recovers_after_native_restart_without_another_binding_or_audit()
 {
    let directory = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let started = runtime::test_node(directory.path(), address).await;
    let (account, source, target, parent) = setup(&started.client).await;
    let captured = input_for(&started.client, &source, &target, &parent).await;
    let request = mutation_identity().unwrap();
    started
        .client
        .command::<LinkVerified>(Address::Directory, request, captured.clone())
        .await
        .unwrap();
    // The caller lost the reply; recover the exact durable intent, not a new proof.
    runtime::finish_shutdown(
        started
            .node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
    let restored = runtime::test_node(directory.path(), address).await;
    let Outcome::Applied {
        binding,
        created: true,
    } = restored
        .client
        .command::<LinkVerified>(Address::Directory, request, captured.clone())
        .await
        .unwrap()
        .output
    else {
        panic!("saved link result was not recovered")
    };
    assert_eq!(binding.account, account);
    assert_eq!(
        restored
            .client
            .query::<LookupIdentity>(Address::Directory, None, captured.target)
            .await
            .unwrap()
            .output,
        Some(binding)
    );
    assert_eq!(
        restored
            .client
            .query::<ReadLinkAudit>(
                Address::Directory,
                None,
                AuditQuery {
                    account,
                    after: None
                }
            )
            .await
            .unwrap()
            .output
            .items
            .len(),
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
async fn read_only_link_results_survive_proof_retirement_and_chosen_request_ids_are_account_scoped()
{
    let f = fixture().await;
    let first = input(&f).await;
    let client = &f.runtime.client;
    let one = write::<LinkVerified>(client, first.clone()).await;
    let other_identity = Identity {
        connection: f.target.connection,
        identity: IdentityKey {
            issuer: f.target.evidence.client.issuer().into(),
            subject: "different-account".into(),
        },
    };
    let login::Outcome::Applied(other) = write::<login::RegisterVerified>(
        client,
        login::Input {
            identity: other_identity,
            expected_connection: f.target.digest().unwrap(),
        },
    )
    .await
    else {
        panic!("other account registration refused")
    };
    let mut second = first.clone();
    second.initiator = ExistingIdentity {
        binding: other.clone(),
        connection: f.target.digest().unwrap(),
    };
    second.step_up = second.initiator.clone();
    second.target = Identity {
        connection: f.source.connection,
        identity: IdentityKey {
            issuer: f.source.evidence.client.issuer().into(),
            subject: "other-added-identity".into(),
        },
    };
    second.target_connection = f.source.digest().unwrap();
    let two = write::<LinkVerified>(client, second.clone()).await;
    let Outcome::Applied { binding, .. } = &two else {
        panic!("other account link refused")
    };
    assert_eq!(binding.account, other.account);
    for (account, expected) in [(f.operator, one.clone()), (other.account, two)] {
        assert_eq!(
            client
                .query::<ReadLinkResult>(
                    Address::Directory,
                    None,
                    ResultQuery {
                        account,
                        request: first.request
                    }
                )
                .await
                .unwrap()
                .output,
            Some(expected)
        );
    }
    write::<OperatorSetBinding>(
        client,
        OperatorChange {
            actor: f.operator,
            connection_version: f.source.draft_version,
            account: f.operator,
            identity: f.parent.identity.clone(),
            expected_version: f.parent.version,
            active: false,
            reason: "Retire proof after domain commit".into(),
        },
    )
    .await;
    assert!(matches!(
        client
            .command::<LinkVerified>(
                Address::Directory,
                mutation_identity().unwrap(),
                first.clone()
            )
            .await,
        Err(Error::AccessDenied)
    ));
    assert_eq!(
        client
            .query::<ReadLinkResult>(
                Address::Directory,
                None,
                ResultQuery {
                    account: f.operator,
                    request: first.request
                }
            )
            .await
            .unwrap()
            .output,
        Some(one)
    );
    f.runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_but_recent_token_does_not_satisfy_a_new_active_reauthentication_request() {
    let f = fixture().await;
    let mut captured = input(&f).await;
    captured.auth_time = captured.source_requested_at.saturating_sub(120);
    assert!(matches!(
        f.runtime
            .client
            .command::<LinkVerified>(Address::Directory, mutation_identity().unwrap(), captured)
            .await,
        Err(Error::AccessDenied)
    ));
    assert!(audit(&f).await.is_empty());
    f.runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn source_fence_scope_is_part_of_the_exact_native_intent() {
    let f = fixture().await;
    let original = input(&f).await;
    for field in 0..4 {
        let mut changed = original.clone();
        match field {
            0 => changed.source_fence.account = Uuid::now_v7(),
            1 => changed.source_fence.connection = Uuid::now_v7(),
            2 => changed.source_fence.binding = Uuid::now_v7(),
            _ => changed.source_fence.generation = Uuid::nil(),
        }
        assert!(matches!(
            f.runtime
                .client
                .command::<LinkVerified>(Address::Directory, mutation_identity().unwrap(), changed)
                .await,
            Err(Error::AccessDenied)
        ));
    }
    write::<LinkVerified>(&f.runtime.client, original.clone()).await;
    let mut changed = original;
    changed.source_fence.revision += 1;
    assert!(matches!(
        f.runtime
            .client
            .command::<LinkVerified>(Address::Directory, mutation_identity().unwrap(), changed)
            .await,
        Err(Error::RequestConflict)
    ));
    assert_eq!(audit(&f).await.len(), 1);
    f.runtime.shutdown().await.unwrap();
}
