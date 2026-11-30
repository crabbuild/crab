use super::*;
use crate::{
    app::mutation_identity,
    auth::connections::{ClientConfig, EffectiveEndpoints, ProtocolCapabilities, TestEvidence},
    cells::{Address, CellClient, runtime},
};

async fn write<M: Mutation>(client: &CellClient, input: M::Input) -> M::Output {
    client
        .command::<M>(Address::Directory, mutation_identity().unwrap(), input)
        .await
        .unwrap()
        .output
}

struct Source {
    operator: Uuid,
    connection: Uuid,
    client: ClientConfig,
    accounts: Vec<Uuid>,
}

async fn source(client: &CellClient, retained: &[&str]) -> Source {
    client.initialize(Address::Directory).await.unwrap();
    let mut identities = vec![IdentityKey {
        issuer: "https://operator.example".into(),
        subject: "operator".into(),
    }];
    identities.extend(retained.iter().map(|subject| IdentityKey {
        issuer: "https://provision.example".into(),
        subject: (*subject).into(),
    }));
    let accounts = write::<RegisterAccounts>(client, identities).await;
    let source = Source {
        operator: accounts[0],
        connection: Uuid::now_v7(),
        client: ClientConfig::Oidc {
            issuer: "https://provision.example".into(),
            client_id: "crab".into(),
            client_secret_file: None,
        },
        accounts,
    };
    assert!(matches!(
        write::<connections::platform::SetDraft>(
            client,
            connections::platform::Change {
                actor: source.operator,
                connection: source.connection,
                expected_version: 0,
                name: "Original provisioning".into(),
                client: source.client.clone(),
                reason: "Install original connector fixture".into(),
            },
        )
        .await,
        connections::platform::Outcome::Applied(_)
    ));
    source
}

async fn prepare(client: &CellClient, source: &Source) -> preparation::Progress {
    let preparation::Outcome::Applied(progress) = write::<preparation::Prepare>(
        client,
        preparation::Input {
            connection: source.connection,
            connection_version: 1,
            client: source.client.clone(),
            actor: source.operator,
            reason: "Qualify original connector fixture".into(),
        },
    )
    .await
    else {
        panic!("source preparation failed")
    };
    *progress
}

fn input(source: &Source, progress: &preparation::Progress, subject: &str) -> ProvisioningInput {
    ProvisioningInput {
        identity: Identity {
            connection: source.connection,
            identity: IdentityKey {
                issuer: source.client.issuer().into(),
                subject: subject.into(),
            },
        },
        expected_preparation: progress.completed_digest().unwrap(),
    }
}

async fn binding(client: &CellClient, id: Uuid) -> Binding {
    client
        .query::<GetBinding>(Address::Directory, None, id)
        .await
        .unwrap()
        .output
        .unwrap()
}

async fn revision(client: &CellClient) -> u64 {
    client
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output
}

async fn activate(
    client: &CellClient,
    source: &Source,
    connection: Uuid,
) -> crate::auth::connections::RuntimeSnapshot {
    use connections::platform::lifecycle;
    let draft = client
        .query::<connections::platform::GetDraft>(Address::Directory, None, connection)
        .await
        .unwrap()
        .output
        .unwrap();
    let test = Uuid::now_v7();
    // These native tests supply the trusted driver's already verified receipt;
    // provider code exchange remains covered by separate HTTP qualification.
    assert!(matches!(
        write::<lifecycle::RecordTest>(
            client,
            lifecycle::RecordTestInput {
                actor: source.operator,
                connection,
                expected_version: 0,
                expected_draft_version: 1,
                test,
                evidence: TestEvidence {
                    client: draft.client,
                    callback: format!(
                        "https://crab.example/auth/connections/{connection}/callback"
                    ),
                    secret_version: None,
                    endpoints: EffectiveEndpoints::Oidc {
                        authorization_url: "https://provision.example/authorize".into(),
                        token_url: "https://provision.example/token".into(),
                        jwks_url: "https://provision.example/jwks".into(),
                    },
                    capabilities: ProtocolCapabilities::Oidc {
                        token_auth: crate::auth::connections::OidcTokenAuth::None,
                        groups_scope: false,
                        can_sign_up: false,
                        authorization_response_iss_parameter_supported: false,
                    },
                    network_evidence: [9; 32],
                },
                reason: "Record trusted test driver fixture".into(),
            },
        )
        .await,
        lifecycle::Outcome::Applied(_)
    ));
    write::<lifecycle::Activate>(
        client,
        lifecycle::ActivateInput {
            actor: source.operator,
            connection,
            expected_version: 1,
            test,
            reason: "Activate fixture browser login".into(),
        },
    )
    .await;
    client
        .query::<lifecycle::GetRuntime>(Address::Directory, None, connection)
        .await
        .unwrap()
        .output
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn original_provisioning_enrolls_before_login_and_reuses_zero_origin_binding_after_restart() {
    use connections::platform::lifecycle::GetRuntime;
    let local = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let started = runtime::test_node(local.path(), address).await;
    let source = source(&started.client, &[]).await;
    let progress = prepare(&started.client, &source).await;
    assert!(
        started
            .client
            .query::<GetRuntime>(Address::Directory, None, source.connection)
            .await
            .unwrap()
            .output
            .is_none()
    );
    let input = input(&source, &progress, "before-first-login");
    let request = mutation_identity().unwrap();
    let saved = started
        .client
        .command::<RegisterProvisioned>(Address::Directory, request, input.clone())
        .await
        .unwrap();
    let ProvisioningOutcome::Applied(first) = &saved.output else {
        panic!("pre-login enrollment failed")
    };
    let previous = revision(&started.client).await;
    assert_eq!(
        write::<RegisterProvisioned>(&started.client, input.clone()).await,
        ProvisioningOutcome::Applied(first.clone())
    );
    assert_eq!(revision(&started.client).await, previous);
    assert_eq!(
        started
            .client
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
    assert_eq!(
        started
            .client
            .query::<ListAccountBindings>(
                Address::Directory,
                None,
                AccountQuery {
                    account: first.account,
                    after: None
                }
            )
            .await
            .unwrap()
            .output
            .items
            .as_slice(),
        std::slice::from_ref(first)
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
    assert_eq!(binding(&restored.client, first.id).await, *first);
    assert_eq!(
        write::<RegisterProvisioned>(&restored.client, input.clone()).await,
        ProvisioningOutcome::Applied(first.clone())
    );
    assert_eq!(
        restored
            .client
            .command::<RegisterProvisioned>(Address::Directory, request, input)
            .await
            .unwrap(),
        saved
    );
    assert_eq!(revision(&restored.client).await, previous);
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
async fn stopped_login_still_provisions_without_reactivating_a_retired_binding() {
    use connections::platform::lifecycle;
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let source = source(&runtime.client, &[]).await;
    let progress = prepare(&runtime.client, &source).await;
    let snapshot = activate(&runtime.client, &source, source.connection).await;
    write::<lifecycle::Disable>(
        &runtime.client,
        lifecycle::DisableInput {
            actor: source.operator,
            connection: source.connection,
            expected_version: 2,
            reason: "Stop login while connector stays managed".into(),
        },
    )
    .await;
    assert!(
        runtime
            .client
            .query::<lifecycle::GetRuntime>(Address::Directory, None, source.connection)
            .await
            .unwrap()
            .output
            .is_none()
    );
    let input = input(&source, &progress, "stopped-login-user");
    let request = mutation_identity().unwrap();
    let saved = runtime
        .client
        .command::<RegisterProvisioned>(Address::Directory, request, input.clone())
        .await
        .unwrap();
    let ProvisioningOutcome::Applied(first) = &saved.output else {
        panic!("stopped login enrollment failed")
    };
    let Outcome::Applied(retired) = write::<OperatorSetBinding>(
        &runtime.client,
        OperatorChange {
            actor: source.operator,
            connection_version: 1,
            account: first.account,
            identity: input.identity.clone(),
            expected_version: first.version,
            active: false,
            reason: "Retire binding independently of SCIM managed state".into(),
        },
    )
    .await
    else {
        panic!("retirement failed")
    };
    let previous = revision(&runtime.client).await;
    assert!(!retired.active);
    assert_eq!(
        write::<RegisterProvisioned>(&runtime.client, input.clone()).await,
        ProvisioningOutcome::Applied(retired.clone())
    );
    // A historical transport receipt is not permission to reactivate its binding.
    assert_eq!(
        runtime
            .client
            .command::<RegisterProvisioned>(Address::Directory, request, input.clone())
            .await
            .unwrap(),
        saved
    );
    assert_eq!(binding(&runtime.client, first.id).await, retired);
    assert_eq!(revision(&runtime.client).await, previous);
    assert_eq!(
        write::<login::RegisterVerified>(
            &runtime.client,
            login::Input {
                identity: input.identity.clone(),
                expected_connection: snapshot.digest().unwrap()
            }
        )
        .await,
        login::Outcome::ConnectionChanged
    );
    write::<lifecycle::Activate>(
        &runtime.client,
        lifecycle::ActivateInput {
            actor: source.operator,
            connection: source.connection,
            expected_version: 3,
            test: snapshot.test,
            reason: "Resume login without reviving retired identities".into(),
        },
    )
    .await;
    let current = runtime
        .client
        .query::<lifecycle::GetRuntime>(Address::Directory, None, source.connection)
        .await
        .unwrap()
        .output
        .unwrap();
    let previous = revision(&runtime.client).await;
    assert_eq!(
        write::<login::RegisterVerified>(
            &runtime.client,
            login::Input {
                identity: input.identity.clone(),
                expected_connection: current.digest().unwrap()
            },
        )
        .await,
        login::Outcome::Inactive
    );
    assert_eq!(
        write::<RegisterProvisioned>(&runtime.client, input).await,
        ProvisioningOutcome::Applied(retired.clone())
    );
    assert_eq!(binding(&runtime.client, first.id).await, retired);
    assert_eq!(revision(&runtime.client).await, previous);
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn provisioning_rejects_colliding_connection_claims_and_preserves_original_account() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let source = source(&runtime.client, &["collision"]).await;
    let other = Uuid::now_v7();
    let mut independent_client = source.client.clone();
    let ClientConfig::Oidc { client_id, .. } = &mut independent_client else {
        panic!("independent OIDC app expected")
    };
    *client_id = format!("independent-{other}");
    write::<connections::platform::SetDraft>(
        &runtime.client,
        connections::platform::Change {
            actor: source.operator,
            connection: other,
            expected_version: 0,
            name: "Independent login".into(),
            client: independent_client,
            reason: "Create separate same-claims registration".into(),
        },
    )
    .await;
    let progress = prepare(&runtime.client, &source).await;
    let original = input(&source, &progress, "collision");
    let ProvisioningOutcome::Applied(first) =
        write::<RegisterProvisioned>(&runtime.client, original.clone()).await
    else {
        panic!("retained binding was not resolved")
    };
    assert_eq!(first.account, source.accounts[1]);
    let snapshot = activate(&runtime.client, &source, other).await;
    let mut independent = original.identity.clone();
    independent.connection = other;
    let login::Outcome::Applied(second) = write::<login::RegisterVerified>(
        &runtime.client,
        login::Input {
            identity: independent.clone(),
            expected_connection: snapshot.digest().unwrap(),
        },
    )
    .await
    else {
        panic!("independent login was refused")
    };
    assert_ne!(first.account, second.account);
    let previous = revision(&runtime.client).await;
    let mut wrong_connection = original.clone();
    wrong_connection.identity = independent.clone();
    let mut wrong_issuer = original.clone();
    wrong_issuer.identity.identity.issuer = "https://other.example".into();
    let mut wrong_digest = original.clone();
    wrong_digest.expected_preparation[0] ^= 1;
    for rejected in [wrong_connection, wrong_issuer, wrong_digest] {
        assert_eq!(
            write::<RegisterProvisioned>(&runtime.client, rejected).await,
            ProvisioningOutcome::SourceChanged
        );
    }
    assert_eq!(revision(&runtime.client).await, previous);
    assert_eq!(
        runtime
            .client
            .query::<LookupIdentity>(Address::Directory, None, independent)
            .await
            .unwrap()
            .output,
        Some(second)
    );
    assert_eq!(binding(&runtime.client, first.id).await, first);
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn provisioning_waits_for_the_full_bounded_original_inventory() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let subjects = (0..51).map(|n| format!("retained-{n}")).collect::<Vec<_>>();
    let borrowed = subjects.iter().map(String::as_str).collect::<Vec<_>>();
    let source = source(&runtime.client, &borrowed).await;
    let pending = ProvisioningInput {
        identity: Identity {
            connection: source.connection,
            identity: IdentityKey {
                issuer: source.client.issuer().into(),
                subject: "new-after-cutover".into(),
            },
        },
        expected_preparation: [1; 32],
    };
    assert_eq!(
        write::<RegisterProvisioned>(&runtime.client, pending.clone()).await,
        ProvisioningOutcome::SourceNotPrepared
    );
    let progress = prepare(&runtime.client, &source).await;
    assert!(!progress.complete);
    let previous = revision(&runtime.client).await;
    assert_eq!(
        write::<RegisterProvisioned>(&runtime.client, pending).await,
        ProvisioningOutcome::SourceNotPrepared
    );
    assert_eq!(revision(&runtime.client).await, previous);
    let progress = prepare(&runtime.client, &source).await;
    assert!(progress.complete);
    assert!(matches!(
        write::<RegisterProvisioned>(
            &runtime.client,
            input(&source, &progress, "new-after-cutover")
        )
        .await,
        ProvisioningOutcome::Applied(_)
    ));
    runtime.shutdown().await.unwrap();
}

#[test]
fn completed_source_digest_preserves_the_original_semantic_tuple() {
    let mut progress = preparation::Progress {
        connection: Uuid::from_u128(1),
        connection_version: 1,
        client: ClientConfig::Oidc {
            issuer: "https://provision.example".into(),
            client_id: "crab".into(),
            client_secret_file: None,
        },
        actor: Uuid::from_u128(2),
        reason: "Prepare fixture".into(),
        after: None,
        copied: 0,
        complete: true,
    };
    let expected=blake3::derive_key("crab prepared original identity source v1",br#"["00000000-0000-0000-0000-000000000001",1,{"protocol":"oidc","issuer":"https://provision.example","client_id":"crab","client_secret_file":null}]"#);
    assert_eq!(progress.completed_digest().unwrap(), expected);
    progress.actor = Uuid::from_u128(3);
    progress.reason = "Different operator audit attribution".into();
    progress.after = Some(Uuid::from_u128(4));
    progress.copied = 9;
    assert_eq!(progress.completed_digest().unwrap(), expected);
    progress.complete = false;
    assert!(progress.completed_digest().is_err());
    progress.complete = true;
    progress.connection = Uuid::nil();
    assert!(progress.completed_digest().is_err());
}
