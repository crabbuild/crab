use super::*;
use crate::{
    app,
    cells::{repository::dataset_jobs::Split, runtime},
};
use cellule::sdk::ShutdownMode;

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
        schema: None,
        actor: actor.clone(),
        local: false,
        count: 1,
        view: None,
        offset: 0,
        target: Target {
            scope,
            split: Split {
                search: None,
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
    assert!(!jobs[0].due(job.created, true));
    assert!(jobs[0].due(job.expires, true));
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn independent_partition_leases_publish_only_after_all_parts_finish() {
    let local = tempfile::tempdir().unwrap();
    let node = runtime::test_node(local.path(), "127.0.0.1:8788".parse().unwrap()).await;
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
    let plan = Plan {
        schema: None,
        actor: actor.clone(),
        local: false,
        offset: 0,
        count: 150001,
        view: Some(View {
            format: Format::Jsonl,
            partitioned: true,
            columns: None,
            query: None,
            conditions: None,
            sort: None,
            descending: None,
        }),
        target: Target {
            scope,
            split: Split {
                search: None,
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
    let leases = [
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    ];
    for (i, lease) in leases.iter().enumerate().take(3) {
        let Outcome::Task(job) = send(Action::Claim(*lease)).await.unwrap().output else {
            panic!("expected a partition")
        };
        assert_eq!(job.partition(*lease), Some(i));
        if i == 0 {
            let mut split = job.clone();
            assert!(matches!(
                split.split(*lease, split.created),
                Outcome::Accepted
            ));
            assert!(matches!(
                split.split(*lease, split.created),
                Outcome::Unavailable
            ));
            let ranges: Vec<_> = split.order().into_iter().map(|i| split.range(i)).collect();
            assert_eq!(
                ranges,
                [
                    0..25000,
                    25000..50000,
                    50000..100000,
                    100000..150000,
                    150000..150001
                ]
            );
            let mut retry = *job;
            let now = retry.created + LEASE_MS + 1000;
            let fresh = Uuid::now_v7();
            assert!(matches!(retry.split(*lease, now), Outcome::Unavailable));
            retry.claim(fresh, now, true);
            assert_eq!(retry.partition(fresh), Some(0));
            assert!(matches!(
                retry.finish_part(*lease, now, None).unwrap(),
                Outcome::Unavailable
            ));
        }
    }
    assert!(matches!(
        send(Action::Claim(leases[3])).await.unwrap().output,
        Outcome::Unavailable
    ));
    for i in [2, 3, 0, 1] {
        assert!(matches!(
            send(Action::Release(actor.clone())).await.unwrap().output,
            Outcome::Unavailable
        ));
        let artifact = Artifact {
            bytes: 40 << 20,
            digest: [i as u8; 32],
        };
        let finish = Action::Finish(leases[i], Some((artifact, if i == 3 { 1 } else { 50000 })));
        assert!(matches!(
            send(finish).await.unwrap().output,
            Outcome::Accepted
        ));
        if i == 2 {
            assert!(matches!(
                send(Action::Claim(leases[3])).await.unwrap().output,
                Outcome::Task(_)
            ));
        }
    }
    assert!(matches!(
        send(Action::Release(actor.clone())).await.unwrap().output,
        Outcome::Accepted
    ));
    let mut plan = node
        .client
        .query::<Inspect>(repository, None, (scope, actor))
        .await
        .unwrap()
        .output
        .remove(0)
        .plan;
    plan.count = 2_000_000;
    let large = Uuid::now_v7();
    let send = |action| {
        node.client.command::<Change>(
            repository,
            app::mutation_identity().unwrap(),
            (scope, large, action),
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
        panic!("expected a large export")
    };
    assert_eq!(job.range(39), 1_950_000..2_000_000);
    let mut retained = *job;
    let padding = 4096 - serde_json::to_vec(&retained.plan).unwrap().len();
    retained.plan.actor.name.push_str(&"x".repeat(padding));
    retained.parts = vec![
        Part {
            artifact: Some(Artifact {
                digest: [255; 32],
                bytes: VIEW_BYTES
            }),
            matched: PART_ROWS,
            attempts: 3,
            range: Some(1_950_000..2_000_000),
            lease: None,
        };
        MAX_PARTS
    ];
    retained.matched = Some(PARTITIONED_ROWS);
    retained.releases = u32::MAX;
    retained.last_release = Some(i64::MAX);
    retained.revoked = Some(i64::MAX);
    let mut history = vec![retained.clone(); 4];
    retained.parts.clear();
    history.resize(HISTORY, retained);
    assert!(
        serde_json::to_vec(&history).unwrap().len() < crate::cells::application::MAX_DOCUMENT_BYTES
    );
    assert!(matches!(
        send(Action::Split(lease)).await.unwrap().output,
        Outcome::Accepted
    ));
    assert!(matches!(
        send(Action::Split(lease)).await.unwrap().output,
        Outcome::Unavailable
    ));
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
}
