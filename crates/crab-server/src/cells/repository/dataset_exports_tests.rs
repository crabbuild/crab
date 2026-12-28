use super::*;
use crate::{
    app,
    cells::{repository::dataset_jobs::Split, runtime},
};
use cellar::sdk::ShutdownMode;

#[tokio::test(flavor = "multi_thread")]
async fn export_ledger_is_private_and_fences_revoked_leases_after_restart() {
    let local = tempfile::tempdir().unwrap();
    let address = "127.0.0.1:8788".parse().unwrap();
    let node = runtime::test_node(local.path(), address).await;
    let repository = Uuid::now_v7();
    node.client.initialize(repository).await.unwrap();
    let scope = Scope {
        repository,
        ownership_epoch: 1,
        placement_generation: 1,
    };
    let actor = Identity {
        issuer: "test".into(),
        subject: "owner".into(),
        name: "Owner".into(),
    };
    let other = Identity {
        issuer: "other".into(),
        ..actor.clone()
    };
    let plan = Plan {
        actor: actor.clone(),
        local: false,
        count: 1,
        view: None,
        offset: 0,
        target: Target {
            scope,
            split: Split {
                commit: "a".repeat(40),
                config: "default".into(),
                split: "train".into(),
            },
        },
    };
    let id = Uuid::now_v7();
    let send = |action| {
        node.client.command::<Change>(
            repository,
            app::mutation_identity().unwrap(),
            (scope, id, action),
        )
    };
    assert!(matches!(
        send(Action::Submit(Box::new(plan), Uuid::now_v7()))
            .await
            .unwrap()
            .output,
        Outcome::Accepted
    ));
    let lease = Uuid::now_v7();
    let Outcome::Task(job) = send(Action::Claim(lease)).await.unwrap().output else {
        panic!("missing export")
    };
    assert_eq!(job.expires - job.created, 86_400_000);
    assert!(
        node.client
            .query::<Inspect>(repository, None, (scope, other.clone()))
            .await
            .unwrap()
            .output
            .is_empty()
    );
    assert!(matches!(
        send(Action::Revoke(other)).await.unwrap().output,
        Outcome::Unavailable
    ));
    assert!(matches!(
        send(Action::Revoke(actor.clone())).await.unwrap().output,
        Outcome::Accepted
    ));
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
    let node = runtime::test_node(local.path(), address).await;
    let late = Action::Finish(
        lease,
        Some((
            Artifact {
                bytes: 42,
                digest: [1; 32],
            },
            1,
        )),
    );
    let result = node
        .client
        .command::<Change>(
            repository,
            app::mutation_identity().unwrap(),
            (scope, id, late),
        )
        .await
        .unwrap();
    assert!(matches!(result.output, Outcome::Unavailable));
    let jobs = node
        .client
        .query::<Inspect>(repository, None, (scope, actor))
        .await
        .unwrap()
        .output;
    assert!(matches!(jobs[0].state, State::Revoked));
    assert!(jobs[0].artifact.is_none());
    assert!(!jobs[0].due(job.created));
    assert!(jobs[0].due(job.expires));
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
}
