use super::*;
use crate::{
    app::mutation_identity,
    cells::{Address, runtime},
};

pub(super) async fn bootstrap(client: &super::super::CellClient, tenant: Uuid, actor: Uuid) {
    client.initialize(Address::Tenant(tenant)).await.unwrap();
    let output = client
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
        .output;
    assert!(matches!(output, Change::Applied(_)));
}

#[tokio::test(flavor = "multi_thread")]
async fn ordinary_account_eligibility_does_not_grant_administrative_reads_or_cross_tenant_revocation()
 {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let client = &runtime.client;
    let first = Uuid::now_v7();
    let second = Uuid::now_v7();
    let alice = Uuid::now_v7();
    let bob = Uuid::now_v7();
    bootstrap(client, first, alice).await;
    bootstrap(client, second, bob).await;
    let connection = Uuid::now_v7();
    let draft = client
        .command::<connections::SetDraft>(
            Address::Tenant(first),
            mutation_identity().unwrap(),
            connections::ChangeDraft {
                actor: alice,
                connection,
                expected_version: 0,
                name: "Tenant SSO".into(),
                client: crate::auth::connections::ClientConfig::Oidc {
                    issuer: "https://identity.test".into(),
                    client_id: "crab".into(),
                    client_secret_file: Some(std::env::temp_dir().join("tenant-oidc-secret")),
                },
            },
        )
        .await
        .unwrap()
        .output;
    client
        .command::<SetAccount>(
            Address::Tenant(first),
            mutation_identity().unwrap(),
            AccountChange {
                actor: alice,
                account: bob,
                expected_version: 0,
                active: true,
                administrator: false,
            },
        )
        .await
        .unwrap();
    assert!(
        client
            .query::<GetEligibility>(Address::Tenant(first), None, Caller { actor: bob })
            .await
            .unwrap()
            .output
    );
    assert!(matches!(
        client
            .query::<GetAccount>(
                Address::Tenant(first),
                None,
                AccountKey {
                    actor: bob,
                    account: alice
                }
            )
            .await,
        Err(Error::AccessDenied)
    ));
    assert!(matches!(
        client
            .query::<connections::GetDraft>(
                Address::Tenant(first),
                None,
                connections::DraftKey {
                    actor: bob,
                    connection,
                },
            )
            .await,
        Err(Error::AccessDenied)
    ));
    let current = client
        .query::<connections::GetDraft>(
            Address::Tenant(first),
            None,
            connections::DraftKey {
                actor: alice,
                connection,
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(draft, Change::Applied(expected) if current.as_ref() == Some(&expected)));
    client
        .command::<SetAccount>(
            Address::Tenant(first),
            mutation_identity().unwrap(),
            AccountChange {
                actor: alice,
                account: bob,
                expected_version: 1,
                active: false,
                administrator: false,
            },
        )
        .await
        .unwrap();
    assert!(
        !client
            .query::<GetEligibility>(Address::Tenant(first), None, Caller { actor: bob })
            .await
            .unwrap()
            .output
    );
    assert!(
        client
            .query::<GetEligibility>(Address::Tenant(second), None, Caller { actor: bob })
            .await
            .unwrap()
            .output
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn eligibility_for_an_unknown_account_does_not_enroll_it_or_advance_tenant_state() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let client = &runtime.client;
    let tenant = Uuid::now_v7();
    let alice = Uuid::now_v7();
    let unknown = Uuid::now_v7();
    bootstrap(client, tenant, alice).await;
    let before = client
        .query::<Get>(Address::Tenant(tenant), None, Caller { actor: alice })
        .await
        .unwrap()
        .output;
    assert!(
        !client
            .query::<GetEligibility>(Address::Tenant(tenant), None, Caller { actor: unknown })
            .await
            .unwrap()
            .output
    );
    assert!(
        client
            .query::<GetAccount>(
                Address::Tenant(tenant),
                None,
                AccountKey {
                    actor: alice,
                    account: unknown
                }
            )
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert_eq!(
        client
            .query::<Get>(Address::Tenant(tenant), None, Caller { actor: alice })
            .await
            .unwrap()
            .output,
        before
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn current_tenant_administration_precedes_privileged_receipt_replay() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let client = &runtime.client;
    let tenant = Uuid::now_v7();
    let other = Uuid::now_v7();
    let alice = Uuid::now_v7();
    let bob = Uuid::now_v7();
    bootstrap(client, tenant, alice).await;
    bootstrap(client, other, bob).await;
    let request = mutation_identity().unwrap();
    let input = AccountChange {
        actor: alice,
        account: bob,
        expected_version: 0,
        active: true,
        administrator: true,
    };
    let issued = client
        .command::<SetAccount>(Address::Tenant(tenant), request, input.clone())
        .await
        .unwrap();
    let replay = client
        .command::<SetAccount>(Address::Tenant(tenant), request, input.clone())
        .await
        .unwrap();
    assert_eq!(issued, replay);
    assert!(matches!(
        client
            .query::<Get>(Address::Tenant(other), None, Caller { actor: alice })
            .await,
        Err(Error::AccessDenied)
    ));
    client
        .command::<SetAccount>(
            Address::Tenant(tenant),
            mutation_identity().unwrap(),
            AccountChange {
                actor: bob,
                account: alice,
                expected_version: 1,
                active: false,
                administrator: false,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        client
            .command::<SetAccount>(Address::Tenant(tenant), request, input)
            .await,
        Err(Error::AccessDenied)
    ));
    let audit = client
        .query::<ListAudit>(
            Address::Tenant(tenant),
            None,
            AuditQuery {
                actor: bob,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(audit.items.len(), 3);
    let other = client
        .query::<GetAccount>(
            Address::Tenant(other),
            None,
            AccountKey {
                actor: bob,
                account: bob,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(
        (other.active, other.version, other.incarnation),
        (true, 1, 1)
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_self_demotions_preserve_a_current_administrator() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let client = &runtime.client;
    let tenant = Uuid::now_v7();
    let alice = Uuid::now_v7();
    let bob = Uuid::now_v7();
    bootstrap(client, tenant, alice).await;
    client
        .command::<SetAccount>(
            Address::Tenant(tenant),
            mutation_identity().unwrap(),
            AccountChange {
                actor: alice,
                account: bob,
                expected_version: 0,
                active: true,
                administrator: true,
            },
        )
        .await
        .unwrap();
    let change = |actor| AccountChange {
        actor,
        account: actor,
        expected_version: 1,
        active: true,
        administrator: false,
    };
    let (first, second) = tokio::join!(
        client.command::<SetAccount>(
            Address::Tenant(tenant),
            mutation_identity().unwrap(),
            change(alice)
        ),
        client.command::<SetAccount>(
            Address::Tenant(tenant),
            mutation_identity().unwrap(),
            change(bob)
        ),
    );
    let outcomes = [first.unwrap().output, second.unwrap().output];
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| matches!(outcome, Change::LastAdministrator))
            .count(),
        1
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn tenant_membership_incarnation_and_audit_survive_native_restart() {
    let local = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let started = runtime::test_node(local.path(), address).await;
    let tenant = Uuid::now_v7();
    let alice = Uuid::now_v7();
    let bob = Uuid::now_v7();
    bootstrap(&started.client, tenant, alice).await;
    for (expected_version, active) in [(0, true), (1, false), (2, true)] {
        started
            .client
            .command::<SetAccount>(
                Address::Tenant(tenant),
                mutation_identity().unwrap(),
                AccountChange {
                    actor: alice,
                    account: bob,
                    expected_version,
                    active,
                    administrator: false,
                },
            )
            .await
            .unwrap();
    }
    let outcome = started
        .node
        .shutdown(cellar::sdk::ShutdownMode::Preserve)
        .await
        .unwrap();
    runtime::finish_shutdown(outcome).unwrap();
    let restored = runtime::test_node(local.path(), address).await;
    let account = restored
        .client
        .query::<GetAccount>(
            Address::Tenant(tenant),
            None,
            AccountKey {
                actor: alice,
                account: bob,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(
        (account.active, account.version, account.incarnation),
        (true, 3, 2)
    );
    let audit = restored
        .client
        .query::<ListAudit>(
            Address::Tenant(tenant),
            None,
            AuditQuery {
                actor: alice,
                after: Some(1),
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(audit.items.len(), 3);
    let outcome = restored
        .node
        .shutdown(cellar::sdk::ShutdownMode::Preserve)
        .await
        .unwrap();
    runtime::finish_shutdown(outcome).unwrap();
}
