use super::*;
use crate::{
    app::mutation_identity,
    cells::{Address, runtime},
};

#[derive(Serialize, Deserialize)]
pub(in crate::cells::tenant) struct RetainedInput {
    actor: Uuid,
    malformed: bool,
}

pub(in crate::cells::tenant) struct SeedRetained;

impl Mutation for SeedRetained {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_530;
    type Input = RetainedInput;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<MutationResult<()>> {
        if input.malformed {
            context.put_document(KEY, &serde_json::json!({"enabled":true,"revision":0}))?;
        } else {
            context.delete_document(KEY)?;
        }
        Ok(MutationResult::Success(()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_one_tenant_is_audited_recoverable_and_does_not_change_another() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let client = &runtime.client;
    let first = Uuid::now_v7();
    let second = Uuid::now_v7();
    let alice = Uuid::now_v7();
    let bob = Uuid::now_v7();
    super::super::tests::bootstrap(client, first, alice).await;
    super::super::tests::bootstrap(client, second, bob).await;
    let target = Address::Tenant(first);
    let stop = ChangeAvailability {
        actor: alice,
        expected_revision: 1,
        enabled: false,
        reason: "Investigating tenant compromise".into(),
    };
    let identity = mutation_identity().unwrap();
    let stopped = client
        .command::<Set>(target, identity, stop.clone())
        .await
        .unwrap()
        .output;
    assert!(
        matches!(&stopped, Change::Applied(value) if value.revision == 2 && value.availability.as_ref().is_some_and(|v| !v.enabled && v.revision == 2))
    );
    assert_eq!(
        client
            .command::<Set>(target, identity, stop.clone())
            .await
            .unwrap()
            .output,
        stopped
    );
    assert_eq!(
        client
            .command::<Set>(target, mutation_identity().unwrap(), stop.clone())
            .await
            .unwrap()
            .output,
        stopped
    );
    assert!(!client.query::<Get>(target, None, ()).await.unwrap().output);
    assert!(
        !client
            .query::<GetEligibility>(target, None, Caller { actor: alice })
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
    let stale = ChangeAvailability {
        enabled: true,
        reason: "Stale concurrent request".into(),
        ..stop.clone()
    };
    assert_eq!(
        client
            .command::<Set>(target, mutation_identity().unwrap(), stale)
            .await
            .unwrap()
            .output,
        Change::Conflict
    );
    let resumed = client
        .command::<Set>(
            target,
            mutation_identity().unwrap(),
            ChangeAvailability {
                expected_revision: 2,
                enabled: true,
                reason: "Investigation complete".into(),
                ..stop.clone()
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(resumed, Change::Applied(value) if value.revision == 3));
    // Recover the old decision, without applying its stop effect again.
    assert_eq!(
        client
            .command::<Set>(target, mutation_identity().unwrap(), stop.clone())
            .await
            .unwrap()
            .output,
        stopped
    );
    assert!(client.query::<Get>(target, None, ()).await.unwrap().output);
    let audit = client
        .query::<ListAudit>(
            target,
            None,
            AuditQuery {
                actor: alice,
                after: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(audit.items.len(), 3);
    assert!(
        matches!(&audit.items[1].action, Action::AvailabilityChanged { previous: Some(previous), current, reason } if previous.enabled && !current.enabled && reason == &stop.reason)
    );
    client
        .command::<SetAccount>(
            target,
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
    assert_eq!(
        client
            .command::<Set>(
                target,
                mutation_identity().unwrap(),
                ChangeAvailability {
                    actor: alice,
                    expected_revision: 3,
                    enabled: false,
                    reason: "Account changes invalidate stale status".into()
                }
            )
            .await
            .unwrap()
            .output,
        Change::Conflict
    );
    client
        .command::<SetAccount>(
            target,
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
        client.command::<Set>(target, identity, stop.clone()).await,
        Err(Error::AccessDenied)
    ));
    assert!(matches!(
        client
            .command::<Set>(target, mutation_identity().unwrap(), stop)
            .await,
        Err(Error::AccessDenied)
    ));
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn availability_and_exact_intent_recovery_survive_native_restart() {
    let local = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let started = runtime::test_node(local.path(), address).await;
    let id = Uuid::now_v7();
    let actor = Uuid::now_v7();
    let target = Address::Tenant(id);
    super::super::tests::bootstrap(&started.client, id, actor).await;
    let input = ChangeAvailability {
        actor,
        expected_revision: 1,
        enabled: false,
        reason: "Persist administrative stop".into(),
    };
    let original = started
        .client
        .command::<Set>(target, mutation_identity().unwrap(), input.clone())
        .await
        .unwrap()
        .output;
    let outcome = started
        .node
        .shutdown(cellule::sdk::ShutdownMode::Preserve)
        .await
        .unwrap();
    runtime::finish_shutdown(outcome).unwrap();
    let restored = runtime::test_node(local.path(), address).await;
    assert!(
        !restored
            .client
            .query::<Get>(target, None, ())
            .await
            .unwrap()
            .output
    );
    assert_eq!(
        restored
            .client
            .command::<Set>(target, mutation_identity().unwrap(), input)
            .await
            .unwrap()
            .output,
        original
    );
    let audit = restored
        .client
        .query::<ListAudit>(target, None, AuditQuery { actor, after: None })
        .await
        .unwrap()
        .output;
    assert_eq!(audit.items.len(), 2);
    let outcome = restored
        .node
        .shutdown(cellule::sdk::ShutdownMode::Preserve)
        .await
        .unwrap();
    runtime::finish_shutdown(outcome).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_tenant_availability_requires_explicit_preparation_and_rejects_malformed_state() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let client = &runtime.client;
    let id = Uuid::now_v7();
    let actor = Uuid::now_v7();
    let target = Address::Tenant(id);
    super::super::tests::bootstrap(client, id, actor).await;
    client
        .command::<SeedRetained>(
            target,
            mutation_identity().unwrap(),
            RetainedInput {
                actor,
                malformed: false,
            },
        )
        .await
        .unwrap();
    assert!(
        client
            .query::<super::super::Get>(target, None, Caller { actor })
            .await
            .unwrap()
            .output
            .unwrap()
            .availability
            .is_none()
    );
    assert!(matches!(
        client.query::<Get>(target, None, ()).await,
        Err(Error::SchemaUnavailable)
    ));
    assert!(matches!(
        client
            .query::<GetEligibility>(target, None, Caller { actor })
            .await,
        Err(Error::SchemaUnavailable)
    ));
    let prepare = ChangeAvailability {
        actor,
        expected_revision: 1,
        enabled: true,
        reason: "Explicitly prepare retained tenant".into(),
    };
    let prepared = client
        .command::<Set>(target, mutation_identity().unwrap(), prepare)
        .await
        .unwrap()
        .output;
    assert!(
        matches!(prepared, Change::Applied(value) if value.availability.as_ref().is_some_and(|value| value.enabled && value.revision == 2))
    );
    client
        .command::<SeedRetained>(
            target,
            mutation_identity().unwrap(),
            RetainedInput {
                actor,
                malformed: true,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        client.query::<Get>(target, None, ()).await,
        Err(Error::SchemaUnavailable)
    ));
    assert!(matches!(
        client
            .command::<Set>(
                target,
                mutation_identity().unwrap(),
                ChangeAvailability {
                    actor,
                    expected_revision: 2,
                    enabled: true,
                    reason: "Cannot silently repair malformed state".into()
                }
            )
            .await,
        Err(Error::SchemaUnavailable)
    ));
    runtime.shutdown().await.unwrap();
}
