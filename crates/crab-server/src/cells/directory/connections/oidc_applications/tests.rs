use super::*;
use crate::{
    app::mutation_identity,
    auth::connections::{EffectiveEndpoints, OidcTokenAuth, ProtocolCapabilities, TestEvidence},
    cells::{Address, CellClient, runtime},
};
use platform::lifecycle;

pub(crate) struct ForgetReservation;
impl Mutation for ForgetReservation {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 66_641;
    type Input = ApplicationKey;
    type Output = ();
    fn execute(context: &mut Transaction<'_>, key: ApplicationKey) -> Result<MutationResult<()>> {
        // Model an active pre-registry snapshot without changing runtime,
        // earned receipts, leases or historical connection metadata.
        context.delete_document(&path(key))?;
        Ok(MutationResult::Success(()))
    }
}
async fn write<C: Mutation>(client: &CellClient, input: C::Input) -> C::Output {
    client
        .command::<C>(Address::Directory, mutation_identity().unwrap(), input)
        .await
        .unwrap()
        .output
}
fn client(id: &str) -> ClientConfig {
    ClientConfig::Oidc {
        issuer: "https://id.example/realm".into(),
        client_id: id.into(),
        client_secret_file: None,
    }
}
fn application(value: &ClientConfig) -> Application {
    Application::from_client(value).unwrap().unwrap()
}
async fn fixture() -> (std::sync::Arc<runtime::TestRuntime>, Uuid) {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    runtime.client.initialize(Address::Directory).await.unwrap();
    let actor = write::<RegisterAccounts>(
        &runtime.client,
        vec![IdentityKey {
            issuer: client("original").issuer().into(),
            subject: "operator".into(),
        }],
    )
    .await[0];
    (runtime, actor)
}
async fn draft(
    cells: &CellClient,
    actor: Uuid,
    connection: Uuid,
    version: u64,
    config: ClientConfig,
) {
    assert!(matches!(
        write::<platform::SetDraft>(
            cells,
            platform::Change {
                actor,
                connection,
                expected_version: version,
                name: "Reviewed app".into(),
                client: config,
                reason: "Review app audience ownership".into()
            }
        )
        .await,
        platform::Outcome::Applied(_)
    ));
}
fn evidence(connection: Uuid, config: ClientConfig) -> TestEvidence {
    // Native owner tests model trusted-driver receipt facts. Protocol tests
    // separately earn them via real authorization/code/token exchange.
    TestEvidence {
        client: config,
        callback: format!("https://crab.example/auth/connections/{connection}/callback"),
        secret_version: None,
        endpoints: EffectiveEndpoints::Oidc {
            authorization_url: "https://id.example/authorize".into(),
            token_url: "https://id.example/token".into(),
            jwks_url: "https://id.example/keys".into(),
        },
        capabilities: ProtocolCapabilities::Oidc {
            token_auth: OidcTokenAuth::None,
            groups_scope: false,
            can_sign_up: false,
            authorization_response_iss_parameter_supported: false,
        },
        network_evidence: [7; 32],
    }
}
async fn test(
    cells: &CellClient,
    actor: Uuid,
    connection: Uuid,
    version: u64,
    draft_version: u64,
    config: ClientConfig,
) -> (Uuid, lifecycle::State) {
    let test = Uuid::now_v7();
    let lifecycle::Outcome::Applied(state) = write::<lifecycle::RecordTest>(
        cells,
        lifecycle::RecordTestInput {
            actor,
            connection,
            expected_version: version,
            expected_draft_version: draft_version,
            test,
            evidence: evidence(connection, config),
            reason: "Trusted test of exact reviewed app".into(),
        },
    )
    .await
    else {
        panic!("test not recorded")
    };
    (test, state)
}
fn activate(
    actor: Uuid,
    connection: Uuid,
    state: &lifecycle::State,
    test: Uuid,
) -> lifecycle::ActivateInput {
    lifecycle::ActivateInput {
        actor,
        connection,
        expected_version: state.version,
        test,
        reason: "Approve exact earned app".into(),
    }
}
async fn owner(cells: &CellClient, app: &Application) -> Option<ConnectionClaim> {
    cells
        .query::<GetOwner>(Address::Directory, None, app.key().unwrap())
        .await
        .unwrap()
        .output
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_platform_and_tenant_reservation_has_one_immutable_audited_owner() {
    let (runtime, actor) = fixture().await;
    let cells = &runtime.client;
    let platform = Uuid::now_v7();
    let tenant_connection = Uuid::now_v7();
    let tenant = Uuid::now_v7();
    for (connection, owner) in [
        (platform, Owner::Platform),
        (tenant_connection, Owner::Tenant { tenant }),
    ] {
        write::<ClaimConnection>(cells, ConnectionClaim { connection, owner }).await;
    }
    let first = Input {
        actor,
        connection: platform,
        owner: Owner::Platform,
        application: application(&client("same-app")),
        reason: "First reviewed registration".into(),
    };
    let mut second = first.clone();
    second.connection = tenant_connection;
    second.owner = Owner::Tenant { tenant };
    second.reason = "Other reviewed registration".into();
    let revision = cells
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    let (a, b) = tokio::join!(
        write::<Reserve>(cells, first.clone()),
        write::<Reserve>(cells, second.clone())
    );
    let (saved, winning) = match (a, b) {
        (Outcome::Applied(saved), Outcome::Conflict) => (saved, first),
        (Outcome::Conflict, Outcome::Applied(saved)) => (saved, second),
        _ => panic!("application must have exactly one owner"),
    };
    assert_eq!(saved.actor, actor);
    assert_eq!(saved.reason, winning.reason);
    let replay = write::<Reserve>(cells, winning.clone()).await;
    assert_eq!(replay, Outcome::Applied(saved));
    let claim = owner(cells, &winning.application).await.unwrap();
    assert_eq!(
        (claim.connection, claim.owner),
        (winning.connection, winning.owner)
    );
    assert_eq!(
        cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        revision + 1
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_original_definition_blocks_other_app_owners_without_blocking_its_activation() {
    let (runtime, actor) = fixture().await;
    let cells = &runtime.client;
    write::<RegisterAccounts>(
        cells,
        (0..51)
            .map(|n| IdentityKey {
                issuer: client("original").issuer().into(),
                subject: format!("retained-{n}"),
            })
            .collect(),
    )
    .await;
    let connection = Uuid::now_v7();
    let config = client("original");
    draft(cells, actor, connection, 0, config.clone()).await;
    let prepared = write::<identities::preparation::Prepare>(
        cells,
        identities::preparation::Input {
            actor,
            connection,
            connection_version: 1,
            client: config.clone(),
            reason: "Review retained original accounts".into(),
        },
    )
    .await;
    let identities::preparation::Outcome::Applied(progress) = prepared else {
        panic!("source not selected")
    };
    assert!(!progress.complete);
    let other = Uuid::now_v7();
    let tenant = Uuid::now_v7();
    write::<ClaimConnection>(
        cells,
        ConnectionClaim {
            connection: other,
            owner: Owner::Tenant { tenant },
        },
    )
    .await;
    assert_eq!(
        write::<Reserve>(
            cells,
            Input {
                actor,
                connection: other,
                owner: Owner::Tenant { tenant },
                application: application(&config),
                reason: "Cannot steal selected original app".into()
            }
        )
        .await,
        Outcome::Conflict
    );
    assert!(owner(cells, &application(&config)).await.is_none());
    assert_eq!(
        cells
            .query::<identities::preparation::Status>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        Some(*progress)
    );
    let (test, state) = test(cells, actor, connection, 0, 1, config.clone()).await;
    assert!(matches!(
        write::<lifecycle::Activate>(cells, activate(actor, connection, &state, test)).await,
        lifecycle::Outcome::Applied(_)
    ));
    assert_eq!(
        owner(cells, &application(&config))
            .await
            .unwrap()
            .connection,
        connection
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn original_preparation_refuses_existing_foreign_app_before_fencing_source_accounts() {
    let (runtime, actor) = fixture().await;
    let cells = &runtime.client;
    let existing = Uuid::now_v7();
    let original = Uuid::now_v7();
    let config = client("app");
    write::<ClaimConnection>(
        cells,
        ConnectionClaim {
            connection: existing,
            owner: Owner::Platform,
        },
    )
    .await;
    write::<Reserve>(
        cells,
        Input {
            actor,
            connection: existing,
            owner: Owner::Platform,
            application: application(&config),
            reason: "Previously reviewed app owner".into(),
        },
    )
    .await;
    draft(cells, actor, original, 0, config.clone()).await;
    assert_eq!(
        write::<identities::preparation::Prepare>(
            cells,
            identities::preparation::Input {
                actor,
                connection: original,
                connection_version: 1,
                client: config.clone(),
                reason: "Do not strand an incompatible source".into()
            }
        )
        .await,
        identities::preparation::Outcome::SourceConflict
    );
    assert!(
        cells
            .query::<identities::preparation::Status>(Address::Directory, None, ())
            .await
            .unwrap()
            .output
            .is_none()
    );
    let ids = write::<RegisterAccounts>(
        cells,
        vec![IdentityKey {
            issuer: config.issuer().into(),
            subject: "not-fenced".into(),
        }],
    )
    .await;
    assert_eq!(ids.len(), 1);
    assert!(!ids[0].is_nil());
    assert_eq!(
        owner(cells, &application(&config))
            .await
            .unwrap()
            .connection,
        existing
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_active_runtime_requires_explicit_same_connection_preparation_and_keeps_old_apps_reserved()
 {
    let (runtime, actor) = fixture().await;
    let cells = &runtime.client;
    let connection = Uuid::now_v7();
    let config = client("old-app");
    let old_app = application(&config);
    draft(cells, actor, connection, 0, config.clone()).await;
    let (test, state) = test(cells, actor, connection, 0, 1, config.clone()).await;
    let mutation = mutation_identity().unwrap();
    let input = activate(actor, connection, &state, test);
    let lifecycle::Outcome::Applied(active) = cells
        .command::<lifecycle::Activate>(Address::Directory, mutation, input.clone())
        .await
        .unwrap()
        .output
    else {
        panic!("not active")
    };
    let original = cells
        .query::<lifecycle::GetRuntime>(Address::Directory, None, connection)
        .await
        .unwrap()
        .output
        .unwrap();
    write::<ForgetReservation>(cells, old_app.key().unwrap()).await;
    assert!(matches!(
        cells
            .query::<lifecycle::GetRuntime>(Address::Directory, None, connection)
            .await,
        Err(Error::SchemaUnavailable)
    ));
    // A retained transport receipt cannot perform a new preparation write.
    cells
        .command::<lifecycle::Activate>(Address::Directory, mutation, input)
        .await
        .unwrap();
    assert!(owner(cells, &old_app).await.is_none());
    let prepared =
        write::<lifecycle::Activate>(cells, activate(actor, connection, &active, test)).await;
    assert_eq!(prepared, lifecycle::Outcome::Applied(active.clone()));
    assert_eq!(
        cells
            .query::<lifecycle::GetRuntime>(Address::Directory, None, connection)
            .await
            .unwrap()
            .output,
        Some(original)
    );
    let replacement = client("new-app");
    draft(cells, actor, connection, 1, replacement.clone()).await;
    let state = cells
        .query::<lifecycle::GetLifecycle>(Address::Directory, None, connection)
        .await
        .unwrap()
        .output
        .unwrap();
    let (test, state) = self::test(
        cells,
        actor,
        connection,
        state.version,
        2,
        replacement.clone(),
    )
    .await;
    assert!(matches!(
        write::<lifecycle::Activate>(cells, activate(actor, connection, &state, test)).await,
        lifecycle::Outcome::Applied(_)
    ));
    assert_eq!(owner(cells, &old_app).await.unwrap().connection, connection);
    assert_eq!(
        owner(cells, &application(&replacement))
            .await
            .unwrap()
            .connection,
        connection
    );
    let other = Uuid::now_v7();
    write::<ClaimConnection>(
        cells,
        ConnectionClaim {
            connection: other,
            owner: Owner::Platform,
        },
    )
    .await;
    assert_eq!(
        write::<Reserve>(
            cells,
            Input {
                actor,
                connection: other,
                owner: Owner::Platform,
                application: old_app,
                reason: "Old app is permanently reserved".into()
            }
        )
        .await,
        Outcome::Conflict
    );
    runtime.shutdown().await.unwrap();
}

#[test]
fn app_key_binds_exact_issuer_and_client_but_not_secret_reference() {
    let first = client("app");
    let mut changed = first.clone();
    let ClientConfig::Oidc {
        client_secret_file, ..
    } = &mut changed
    else {
        unreachable!()
    };
    *client_secret_file = Some("/run/secrets/rotated".into());
    assert_eq!(
        application(&first).key().unwrap(),
        application(&changed).key().unwrap()
    );
    assert_ne!(
        application(&first).key().unwrap(),
        application(&client("different-app")).key().unwrap()
    );
    let ClientConfig::Oidc { issuer, .. } = &mut changed else {
        unreachable!()
    };
    *issuer = "https://other.example/realm".into();
    assert_ne!(
        application(&first).key().unwrap(),
        application(&changed).key().unwrap()
    );
}
